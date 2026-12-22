//! Tells the user about an agent while they look at something else.
//!
//! The daemon does this, not the window, so it works with the window closed.
//! It uses programs that the systems come with instead of a large library.

use std::process::{Command, Stdio};

use crate::{environment::Environment, settings::Settings};

pub struct Notification {
    pub title: String,
    pub text: String,
}

pub fn show(notification: &Notification, settings: &Settings, environment: &Environment) {
    if !settings.notifications {
        return;
    }
    let Notification { title, text } = notification;
    let mut command = match settings.notify_command.split_first() {
        Some((program, arguments)) => {
            let mut command = Command::new(program);
            command.args(arguments).args([title, text]);
            command
        }
        None => system(title, text),
    };
    command.envs(environment);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(error) => crate::log(format_args!("could not show a notification: {error}")),
    }
}

/// The text comes from agents, so it must never be read as code or markup.
#[cfg(target_os = "macos")]
fn system(title: &str, text: &str) -> Command {
    let mut command = Command::new("osascript");
    command.args(["-e", "on run argv"]);
    command.args(["-e", "display notification (item 2 of argv) with title (item 1 of argv)"]);
    command.args(["-e", "end run", "--", title, text]);
    command
}

#[cfg(all(unix, not(target_os = "macos")))]
fn system(title: &str, text: &str) -> Command {
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut command = Command::new("notify-send");
    command.args(["--app-name=Mustercode", "--icon=utilities-terminal", "--", title, &text]);
    command
}

#[cfg(windows)]
fn system(title: &str, text: &str) -> Command {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SCRIPT: &str = "\
$null = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$kind = [Windows.UI.Notifications.ToastTemplateType]::ToastText02
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent($kind)
$texts = $xml.GetElementsByTagName('text')
$null = $texts.Item(0).AppendChild($xml.CreateTextNode($env:MUSTERCODE_TITLE))
$null = $texts.Item(1).AppendChild($xml.CreateTextNode($env:MUSTERCODE_TEXT))
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe'
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show($toast)";
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
    command.env("MUSTERCODE_TITLE", title).env("MUSTERCODE_TEXT", text);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}
