//! Runs a program of the user's, such as git, and returns what it prints.

use std::{
    io::{Read, Write as _},
    process::{Command, Stdio},
    sync::mpsc::{RecvTimeoutError, channel},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};

use crate::platform;

const MAX_ERROR: usize = 2000;

/// How much of a long output to keep.
#[derive(Clone, Copy)]
pub enum Keep {
    Start(usize),
    End(usize),
}

pub struct Answer {
    pub ok: bool,
    pub output: Vec<u8>,
    /// The output was longer than what we keep.
    pub cut: bool,
    /// It can quote private things, so it never goes to the log.
    pub error: String,
}

pub fn run(
    mut command: Command,
    input: &str,
    keep: Keep,
    limit: Option<Duration>,
) -> Result<Answer> {
    platform::own_group(&mut command);
    let name = command.get_program().to_string_lossy().into_owned();
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().with_context(|| format!("could not run {name}"))?;
    let id = child.id();
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (mut output, mut cut) = (Vec::new(), false);
    let mut error = Vec::new();
    let mut late = false;
    std::thread::scope(|scope| {
        let (finished, finish) = channel::<()>();
        // It fails when the program does not read it all, which its status tells.
        scope.spawn(|| stdin.map(|mut stdin| stdin.write_all(input.as_bytes())));
        scope.spawn(|| stderr.map(|mut stderr| stderr.read_to_end(&mut error)));
        if let Some(limit) = limit {
            let late = &mut late;
            scope.spawn(move || {
                if finish.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) {
                    *late = true;
                    platform::kill(id);
                }
            });
        }
        if let Some(stdout) = stdout {
            (output, cut) = read(stdout, keep);
        }
        drop(finished);
    });
    let status = child.wait()?;
    if late {
        bail!("{name} gave no answer in time");
    }
    // Stopped by us, because it had printed enough.
    let enough = cut && matches!(keep, Keep::Start(_));
    let error = String::from_utf8_lossy(&error).trim().chars().take(MAX_ERROR).collect();
    Ok(Answer { ok: status.success() || enough, output, cut, error })
}

fn read(mut from: impl Read, keep: Keep) -> (Vec<u8>, bool) {
    let mut output = Vec::new();
    match keep {
        Keep::Start(most) => {
            let _ = from.take(most as u64 + 1).read_to_end(&mut output);
            let cut = output.len() > most;
            (output, cut)
        }
        Keep::End(most) => {
            let mut buffer = vec![0; 32 * 1024];
            let mut cut = false;
            while let Ok(count @ 1..) = from.read(&mut buffer) {
                output.extend_from_slice(&buffer[..count]);
                if output.len() > 2 * most {
                    output.drain(..output.len() - most);
                    cut = true;
                }
            }
            if output.len() > most {
                output.drain(..output.len() - most);
                cut = true;
            }
            (output, cut)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_one_end_of_a_long_output() {
        let text: Vec<u8> = (0..100_000u32).flat_map(u32::to_le_bytes).collect();
        assert_eq!(read(&text[..], Keep::End(10)), (text[text.len() - 10..].to_vec(), true));
        assert_eq!(read(&text[..], Keep::Start(10)), (text[..11].to_vec(), true));
        assert_eq!(read(&text[..9], Keep::End(10)), (text[..9].to_vec(), false));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_hangs_is_stopped() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 60"]);
        let result = run(command, "", Keep::Start(10), Some(Duration::from_millis(50)));
        assert!(result.err().unwrap().to_string().contains("in time"));
    }
}
