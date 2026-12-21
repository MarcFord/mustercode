use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};

use anyhow::{Result, bail};
use serde::{Serialize, de::DeserializeOwned};

/// The daemon's socket. Windows 10 and later have Unix sockets too, so every
/// platform uses the same kind of connection and none opens a network port.
#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};
#[cfg(windows)]
pub use uds_windows::{UnixListener as Listener, UnixStream as Stream};

/// Longer messages are refused, so that a peer cannot exhaust memory.
const MAX_MESSAGE: u64 = 64 * 1024 * 1024;

pub fn connect(socket: &Path) -> io::Result<Stream> {
    Stream::connect(socket)
}

pub fn send(writer: &mut impl Write, message: &impl Serialize) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    Ok(())
}

/// Returns `None` when the peer has closed the connection.
pub fn receive<T: DeserializeOwned>(reader: &mut impl BufRead) -> Result<Option<T>> {
    let mut line = Vec::new();
    if reader.take(MAX_MESSAGE).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        bail!("the message is incomplete or too long");
    }
    Ok(Some(serde_json::from_slice(&line)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Call, Request};

    #[test]
    fn messages_survive_the_trip() {
        let call = Call {
            id: 7,
            request: Request::Prompt {
                session: 1,
                text: "a\nb".into(),
            },
        };
        let mut bytes = Vec::new();
        send(&mut bytes, &call).unwrap();
        assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
        let mut reader = bytes.as_slice();
        assert_eq!(receive::<Call>(&mut reader).unwrap(), Some(call));
        assert_eq!(receive::<Call>(&mut reader).unwrap(), None);
    }

    #[test]
    fn cut_off_messages_are_errors() {
        assert!(receive::<Call>(&mut &b"{\"id\":1"[..]).is_err());
    }
}
