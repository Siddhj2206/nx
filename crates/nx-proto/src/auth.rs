//! Who is on the other end of a connection, and whether polkit lets them do
//! an action. nxd asks for `org.nx.activate`, the builder for `org.nx.build`.

use std::os::unix::net::UnixStream;

/// The caller, from `SO_PEERCRED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    pub pid: i32,
    pub uid: u32,
}

/// The process at the other end of `stream`.
pub fn peer(stream: &UnixStream) -> std::io::Result<Peer> {
    let cred = rustix::net::sockopt::socket_peercred(stream)?;
    Ok(Peer {
        pid: cred.pid.as_raw_nonzero().get(),
        uid: cred.uid.as_raw(),
    })
}

/// Asks polkit through `pkcheck`, which lets the session's agent prompt
/// when the rule doesn't already allow it. Root is always allowed. A
/// checker that isn't root may ask only about an action it owns (the
/// action's `org.freedesktop.policykit.owner`). `Err` says why not.
pub fn pkcheck(peer: Peer, action: &str) -> Result<(), String> {
    if peer.uid == 0 {
        return Ok(());
    }
    // pid alone can be reused; the start time pins the process.
    let start = start_time(peer.pid).ok_or("can't identify the calling process")?;
    let subject = format!("{},{start},{}", peer.pid, peer.uid);
    let out = std::process::Command::new("pkcheck")
        .args(["--action-id", action, "--process", &subject])
        .arg("--allow-user-interaction")
        .output()
        .map_err(|e| format!("can't run pkcheck: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.trim();
    Err(if said.is_empty() {
        "not authorized".to_owned()
    } else {
        format!("not authorized: {said}")
    })
}

/// Field 22 of `/proc/<pid>/stat`: when the process started, in ticks.
fn start_time(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_start_time(&stat)
}

fn parse_start_time(stat: &str) -> Option<u64> {
    // The command name is in parentheses and may hold spaces and
    // parentheses; everything after the last `)` is plain fields, the
    // first of which (state) is field 3.
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_start_time_past_odd_command_names() {
        let stat = "123 (my (odd) cmd) S 1 123 123 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 987654 \
                    1000 100 18446744073709551615";
        assert_eq!(parse_start_time(stat), Some(987_654));
        assert_eq!(parse_start_time("garbage"), None);
    }
}
