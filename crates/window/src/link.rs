//! The connection to the daemon.
//!
//! One thread reads and one writes, so the window never waits for the daemon.
//! Few messages are kept here: when the window is behind, the reader stops and
//! the daemon sends only the latest state later.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    thread,
};

use anyhow::{Context as _, Result};
use gpui_kit::{App, Window};
use mustercode_protocol::{Call, Client, Request, Response, ServerMessage};

const WAITING_MESSAGES: usize = 16;

pub enum FromDaemon {
    Message(ServerMessage),
    /// The connection could not be made, or has ended.
    Lost(String),
}

pub type Messages = async_channel::Receiver<FromDaemon>;
/// Gets one answer, or the reason why there is none.
pub type Answer = async_channel::Receiver<Result<Response, String>>;
type Then = Box<dyn FnOnce(Response, &mut Window, &mut App)>;

pub struct Link {
    calls: mpsc::Sender<Call>,
    last_id: Cell<u64>,
    waiting: RefCell<HashMap<u64, Then>>,
    quiet: RefCell<HashMap<u64, async_channel::Sender<Result<Response, String>>>>,
}

impl Link {
    /// Connects in the background, starting the daemon if needed. Requests can
    /// be sent right away.
    pub fn connect() -> (Rc<Self>, Messages) {
        let (link, calls, sender, messages) = Self::unconnected();
        thread::spawn(move || {
            let error = run(calls, &sender).err();
            let reason =
                error.map_or("The daemon has stopped".into(), |error| format!("{error:#}"));
            let _ = sender.send_blocking(FromDaemon::Lost(reason));
        });
        (link, messages)
    }

    /// Also for tests, which take the daemon's place.
    pub fn unconnected()
    -> (Rc<Self>, mpsc::Receiver<Call>, async_channel::Sender<FromDaemon>, Messages) {
        let (calls, requests) = mpsc::channel();
        let (sender, messages) = async_channel::bounded(WAITING_MESSAGES);
        let link = Self {
            calls,
            last_id: Cell::new(0),
            waiting: RefCell::default(),
            quiet: RefCell::default(),
        };
        (Rc::new(link), requests, sender, messages)
    }

    /// Without a connection this does nothing. The window says so already.
    pub fn send(&self, request: Request) -> u64 {
        let id = self.last_id.get() + 1;
        self.last_id.set(id);
        let _ = self.calls.send(Call { id, request });
        id
    }

    /// Calls `then` with the answer, unless it is an error.
    pub fn ask(
        &self,
        request: Request,
        then: impl FnOnce(Response, &mut Window, &mut App) + 'static,
    ) {
        let id = self.send(request);
        self.waiting.borrow_mut().insert(id, Box::new(then));
    }

    /// For what the user need not hear about when it fails.
    pub fn quiet(&self, request: Request) -> Answer {
        let (sender, answer) = async_channel::bounded(1);
        self.quiet.borrow_mut().insert(self.send(request), sender);
        answer
    }

    /// Passes on the answer to a quiet request. Returns any other.
    pub fn pass_on(
        &self,
        id: u64,
        result: Result<Response, String>,
    ) -> Option<Result<Response, String>> {
        match self.quiet.borrow_mut().remove(&id) {
            Some(sender) => {
                // Nobody may wait for it any more.
                let _ = sender.try_send(result);
                None
            }
            None => Some(result),
        }
    }

    /// Nothing will be answered any more.
    pub fn end(&self) {
        self.quiet.borrow_mut().clear();
    }

    /// What to do with the answer to a request.
    pub fn answered(&self, id: u64) -> Option<Then> {
        self.waiting.borrow_mut().remove(&id)
    }
}

/// The command line tool is installed next to this program.
fn command_line_tool() -> Result<PathBuf> {
    let name = format!("mustercode{}", std::env::consts::EXE_SUFFIX);
    Ok(std::env::current_exe()?.parent().context("no program directory")?.join(name))
}

fn run(calls: mpsc::Receiver<Call>, messages: &async_channel::Sender<FromDaemon>) -> Result<()> {
    let Client { mut sender, mut receiver } = Client::connect_or_start(&command_line_tool()?)?;
    thread::spawn(move || {
        while let Ok(call) = calls.recv() {
            if sender.send_call(&call).is_err() {
                break;
            }
        }
    });
    loop {
        let message = receiver.message()?;
        if messages.send_blocking(FromDaemon::Message(message)).is_err() {
            return Ok(());
        }
    }
}
