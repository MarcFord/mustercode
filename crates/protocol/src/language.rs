//! What language servers know about a file. Questions and answers are those of
//! the Language Server Protocol, which the daemon passes on.
//! <https://microsoft.github.io/language-server-protocol>

use std::path::{Component, Path, PathBuf, Prefix};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What the user can expect for a file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Help {
    /// We know no server for this kind of file.
    Unknown,
    /// None of these programs is installed.
    Missing(Vec<String>),
    /// A server can run code of the project, which is from someone else here.
    NeedsTrust(String),
    /// The server's name and what it can do.
    Ready { server: String, capabilities: Value },
}

/// Replaces a part of a document, or all of it without a range. Positions are a
/// line and a column in UTF-16 units, both from zero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentEdit {
    pub range: Option<((u32, u32), (u32, u32))>,
    pub text: String,
}

/// The address of a file, for a language server.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for part in path.components() {
        match part {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    uri += &format!("/{}:", letter as char);
                }
                _ => encode(&prefix.as_os_str().to_string_lossy().replace('\\', "/"), &mut uri),
            },
            Component::RootDir => {}
            other => {
                uri.push('/');
                encode(&other.as_os_str().to_string_lossy(), &mut uri);
            }
        }
    }
    uri
}

fn encode(text: &str, uri: &mut String) {
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(byte as char);
            }
            _ => *uri += &format!("%{byte:02X}"),
        }
    }
}

/// The file at an address. `None` for anything that is not a local file.
pub fn uri_file(uri: &str) -> Option<PathBuf> {
    let text = uri.strip_prefix("file://")?;
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'%' => {
                let digits = [rest.next()?, rest.next()?];
                u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
            }
            other => other,
        });
    }
    let path = String::from_utf8(bytes).ok()?;
    // "/C:/x" is a path on Windows without the first slash.
    match path.as_bytes() {
        [b'/', letter, b':', ..] if letter.is_ascii_alphabetic() => {
            Some(format!("{}{}", letter.to_ascii_uppercase() as char, &path[2..]).into())
        }
        [b'/', ..] => Some(path.into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_name_files() {
        let (path, uri) = match cfg!(windows) {
            true => (r"C:\a b\ä#.go", "file:///C:/a%20b/%C3%A4%23.go"),
            false => ("/a b/ä#.go", "file:///a%20b/%C3%A4%23.go"),
        };
        assert_eq!(file_uri(Path::new(path)), uri);
        assert_eq!(uri_file(uri).unwrap(), Path::new(path));
        // How some servers write it.
        assert_eq!(uri_file("file:///c%3A/x").unwrap(), Path::new("C:/x"));
        for other in ["https://a/b", "file://host/x", "file:///%zz", "file:///%"] {
            assert_eq!(uri_file(other), None, "{other}");
        }
    }
}
