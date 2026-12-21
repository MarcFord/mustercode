//! Connection to the daemon. Starts it when it is not running.

use std::{
    os::unix::{net::UnixStream, process::CommandExt},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use proto::{FromDaemon, ToDaemon};

#[derive(Clone)]
pub struct Daemon(Arc<Mutex<UnixStream>>);

impl Daemon {
    pub fn connect() -> Result<(Self, smol::channel::Receiver<FromDaemon>)> {
        let stream = match UnixStream::connect(proto::socket()?) {
            Ok(stream) => stream,
            Err(_) => start()?,
        };
        let (sender, receiver) = smol::channel::unbounded();
        let reader = stream.try_clone()?;
        std::thread::spawn(move || {
            let _ = proto::receive(reader, |message| sender.send_blocking(message).is_ok());
        });
        Ok((Self(Arc::new(Mutex::new(stream))), receiver))
    }

    pub fn send(&self, message: ToDaemon) {
        if let Err(error) = proto::send(&mut self.0.lock().unwrap(), &message) {
            eprintln!("daemon: {error:#}");
        }
    }
}

fn start() -> Result<UnixStream> {
    let exe = std::env::current_exe()?.with_file_name("stage0-daemon");
    let mut command = Command::new(&exe);
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Its own process group, so signals sent to the window do not reach it.
    command.process_group(0);
    command
        .spawn()
        .with_context(|| format!("could not start {}", exe.display()))?;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(20));
        if let Ok(stream) = UnixStream::connect(proto::socket()?) {
            return Ok(stream);
        }
    }
    anyhow::bail!("the daemon did not start")
}
