//! A call to systemd-sysext over Varlink (`/run/systemd/io.systemd.sysext`):
//! one JSON object each way, each ended by a NUL byte. The merge then
//! happens in systemd's own process and mount namespace, not nxd's, so nxd
//! can run in a namespace of its own (design, *nxd*).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The socket systemd-sysext.socket listens on.
pub const SOCKET: &str = "/run/systemd/io.systemd.sysext";

/// What a call answered: its parameters, or the error's name and
/// parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Ok(serde_json::Value),
    Error(String, serde_json::Value),
}

/// Calls `method` with `parameters` on the service at `socket`.
pub fn call(socket: &Path, method: &str, parameters: serde_json::Value) -> std::io::Result<Reply> {
    let mut stream = UnixStream::connect(socket)?;
    let mut request = serde_json::to_vec(&serde_json::json!({
        "method": method,
        "parameters": parameters,
    }))
    .map_err(std::io::Error::other)?;
    request.push(0);
    stream.write_all(&request)?;
    let mut answer = Vec::new();
    BufReader::new(stream).read_until(0, &mut answer)?;
    if answer.pop() != Some(0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the connection closed before the reply ended",
        ));
    }
    parse(&answer)
}

fn parse(answer: &[u8]) -> std::io::Result<Reply> {
    let value: serde_json::Value = serde_json::from_slice(answer).map_err(std::io::Error::other)?;
    let parameters = value
        .get("parameters")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    Ok(match value.get("error").and_then(|e| e.as_str()) {
        Some(error) => Reply::Error(error.to_owned(), parameters),
        None => Reply::Ok(parameters),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn talks_varlink_to_a_socket() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-varlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let socket = dir.join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let server = std::thread::spawn(move || -> std::io::Result<String> {
            let (stream, _) = listener.accept()?;
            let mut request = Vec::new();
            BufReader::new(&stream).read_until(0, &mut request)?;
            (&stream).write_all(
                b"{\"error\":\"io.systemd.sysext.NoImagesFound\",\"parameters\":{}}\0",
            )?;
            Ok(String::from_utf8_lossy(&request).into_owned())
        });
        let reply = call(
            &socket,
            "io.systemd.sysext.Refresh",
            serde_json::json!({"class": "sysext"}),
        )?;
        let request = server
            .join()
            .map_err(|_| std::io::Error::other("server panicked"))??;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            request,
            "{\"method\":\"io.systemd.sysext.Refresh\",\"parameters\":{\"class\":\"sysext\"}}\0"
        );
        assert_eq!(
            reply,
            Reply::Error(
                "io.systemd.sysext.NoImagesFound".into(),
                serde_json::json!({})
            )
        );
        assert_eq!(
            parse(b"{\"parameters\":{}}")?,
            Reply::Ok(serde_json::json!({}))
        );
        Ok(())
    }
}
