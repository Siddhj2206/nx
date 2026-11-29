//! The protocol between `nx` and the builder (`nx-build@.service`, running
//! as `nx`): the client sends one [`BuildRequest`], the command line it was
//! given and how its terminal draws, and the builder runs that command,
//! streaming what it prints as [`Event`]s, one JSON line each, and ends with
//! [`Event::Exit`]. The client prints them where they belong and exits with
//! that code. Everything that changes nx's state runs there, so every file
//! under `/var/lib/nx` is `nx`'s (design, *The builder*).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Error, Result, write_line};

/// Where the builder listens (`nx-build.socket`).
pub const SOCKET: &str = "/run/nx-build.sock";

/// The polkit action for changing nx's packages.
pub const ACTION: &str = "org.nx.build";

/// How the client's terminal draws, so the builder's output looks as it
/// would have run there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    /// Colour on stdout.
    pub color_out: bool,
    /// Colour on stderr.
    pub color_err: bool,
    /// Steps share one status line on stderr.
    pub live: bool,
    /// Its width, for the status line.
    pub width: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildRequest {
    /// The arguments after `nx`.
    pub args: Vec<String>,
    pub term: Term,
    /// Files the command names, by argument index, read by the client:
    /// the builder can't read the caller's home (`nx apply ~/m.toml`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<(usize, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// Text for stdout.
    Out(String),
    /// Text for stderr.
    Err(String),
    /// The command ended with this exit code.
    Exit(u8),
}

/// The most a request may hold: a manifest file or two.
const MAX_REQUEST: u64 = 4 << 20;

/// Reads the client's request.
pub fn read_request(input: &mut impl BufRead) -> Result<BuildRequest> {
    let mut line = String::new();
    let n = input.by_ref().take(MAX_REQUEST + 1).read_line(&mut line)?;
    if n == 0 || n as u64 > MAX_REQUEST || !line.ends_with('\n') {
        return Err(Error::BadFraming);
    }
    Ok(serde_json::from_str(&line)?)
}

/// Sends `request` to the builder at `socket` and hands each event to
/// `event` until the exit code, which it returns. The connection closing
/// first is an error.
pub fn run(socket: &Path, request: &BuildRequest, event: &mut dyn FnMut(&Event)) -> Result<u8> {
    let mut stream = UnixStream::connect(socket).map_err(|source| Error::Unavailable {
        path: socket.display().to_string(),
        source,
    })?;
    write_line(&mut stream, request)?;
    let mut lines = BufReader::new(&stream);
    loop {
        let mut line = String::new();
        if lines.read_line(&mut line)? == 0 || !line.ends_with('\n') {
            return Err(Error::BadFraming);
        }
        let e: Event = serde_json::from_str(&line)?;
        if let Event::Exit(code) = e {
            return Ok(code);
        }
        event(&e);
    }
}

/// Writes one event; a client that went away (Ctrl-C) is an error the
/// builder ignores: the command runs to the end under the state lock.
pub fn send(mut out: &mut dyn Write, event: &Event) -> Result<()> {
    write_line(&mut out, event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_streams_events_until_its_exit() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-build-proto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let socket = dir.join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let server = std::thread::spawn(move || -> Result<BuildRequest> {
            let (mut stream, _) = listener.accept()?;
            let request = read_request(&mut BufReader::new(&stream))?;
            send(&mut stream, &Event::Err("  › resolving\n".into()))?;
            send(&mut stream, &Event::Out("  + jq  1.8\n".into()))?;
            send(&mut stream, &Event::Exit(0))?;
            Ok(request)
        });
        let request = BuildRequest {
            args: vec!["add".into(), "jq".into()],
            term: Term {
                width: 80,
                ..Term::default()
            },
            files: Vec::new(),
        };
        let mut seen = Vec::new();
        let code = run(&socket, &request, &mut |e| seen.push(e.clone()))?;
        let got = server.join().map_err(|_| Error::BadFraming)??;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(got, request);
        assert_eq!(
            seen,
            [
                Event::Err("  › resolving\n".into()),
                Event::Out("  + jq  1.8\n".into())
            ]
        );
        Ok(())
    }
}
