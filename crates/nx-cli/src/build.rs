//! The builder (design, *The builder*): every command that changes nx's
//! state runs in `nx-build@.service`, as `nx`, so everything under
//! `/var/lib/nx` is `nx`'s and root's services never read what an
//! administrator wrote. The CLI sends its command line there
//! ([`forward`]) and prints what comes back; the builder ([`serve`]) asks
//! polkit about the caller, runs the command with a [`Ui`] that streams to
//! them, and ends with its exit code.
//!
//! Reads, dry runs and `nx try` stay in the CLI. So does every command
//! when there is no builder to ask (`NX_STATE_DIR`, a system without
//! `nx-build.socket`), and in the builder itself, and in the timers, which
//! run as `nx` already.

use std::cell::RefCell;
use std::io::{BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;

use clap::Parser;
use nx_proto::build::{self, BuildRequest, Event};

use crate::ui::{Problem, Ui};
use crate::{Cli, Command, RepoAction};

/// Whether `command` changes nx's state: those are the builder's.
pub fn changes_state(command: &Command) -> bool {
    match command {
        Command::Add { dry_run, .. }
        | Command::Remove { dry_run, .. }
        | Command::Upgrade { dry_run, .. }
        | Command::Apply { dry_run, .. }
        | Command::Rollback { dry_run, .. }
        | Command::Gc { dry_run } => !dry_run,
        Command::Repo { action } => match action {
            RepoAction::Add { dry_run, .. } | RepoAction::Remove { dry_run, .. } => !dry_run,
            RepoAction::List => false,
        },
        Command::Sync { .. } => true,
        _ => false,
    }
}

/// Whether to send `command` to the builder: it changes state, there is a
/// builder, and this isn't it (or a timer, which runs as the state
/// directory's owner, `nx`).
fn wanted(command: &Command) -> bool {
    if !changes_state(command) || crate::host::state_overridden() {
        return false;
    }
    if !Path::new(build::SOCKET).exists() {
        return false;
    }
    let state = crate::host::state();
    let owner = std::fs::metadata(state.root()).map(|m| m.uid()).ok();
    owner.is_some_and(|owner| owner != euid())
}

fn euid() -> u32 {
    // The effective uid, as the kernel sees it: `/proc/self` is owned by it.
    std::fs::metadata("/proc/self").map_or(u32::MAX, |m| m.uid())
}

/// Sends the command line to the builder and prints what it prints, if
/// `command` is the builder's; `None` runs it here.
pub fn forward(ui: &mut Ui, command: &Command) -> Option<ExitCode> {
    if !wanted(command) {
        return None;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut files = Vec::new();
    if let Command::Apply {
        file: Some(file), ..
    } = command
    {
        // The builder can't read the caller's home: the client reads it.
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) => {
                ui.problem(
                    &Problem::new(format!("can't read {}", file.display())).reason(e.to_string()),
                );
                return Some(ExitCode::from(crate::EXIT_FAILED));
            }
        };
        let given = file.as_os_str().to_string_lossy();
        if let Some(i) = args.iter().position(|a| *a == given) {
            files.push((i, text));
        }
    }
    let request = BuildRequest {
        args,
        term: ui.term(),
        files,
    };
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let code = build::run(Path::new(build::SOCKET), &request, &mut |e| {
        let _ = match e {
            Event::Out(text) => out.write_all(text.as_bytes()).and_then(|()| out.flush()),
            Event::Err(text) => err.write_all(text.as_bytes()).and_then(|()| err.flush()),
            Event::Exit(_) => Ok(()),
        };
    });
    Some(match code {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            ui.problem(
                &Problem::new("the builder didn't finish")
                    .reason(e.to_string())
                    .fix("See what it did", "journalctl -u 'nx-build@*'"),
            );
            ExitCode::from(crate::EXIT_FAILED)
        }
    })
}

/// `nx build-serve` (hidden; `nx-build@.service`, the connection on
/// stdin): one request, answered.
pub fn serve() -> ExitCode {
    let Ok(fd) = std::io::stdin().as_fd().try_clone_to_owned() else {
        return ExitCode::FAILURE;
    };
    let stream = UnixStream::from(fd);
    let conn: Rc<RefCell<dyn Write>> = match stream.try_clone() {
        Ok(w) => Rc::new(RefCell::new(w)),
        Err(_) => return ExitCode::FAILURE,
    };
    let code = match answer(&stream, &conn) {
        Ok(code) => code,
        Err(problem) => {
            let mut ui = Ui::remote(Rc::clone(&conn), build::Term::default());
            ui.problem(&problem);
            crate::EXIT_FAILED
        }
    };
    let _ = build::send(&mut *conn.borrow_mut(), &Event::Exit(code));
    ExitCode::SUCCESS
}

/// Checks the caller and runs their command. `Err` is a refusal, drawn
/// plain: the request (and so the terminal) may not be known yet.
fn answer(stream: &UnixStream, conn: &Rc<RefCell<dyn Write>>) -> Result<u8, Problem> {
    let peer = nx_proto::auth::peer(stream)
        .map_err(|e| Problem::new("the builder can't tell who is asking").reason(e.to_string()))?;
    let request = build::read_request(&mut BufReader::new(stream)).map_err(|e| {
        Problem::new("the builder got no request it could read").reason(e.to_string())
    })?;
    nx_proto::auth::pkcheck(peer, build::ACTION).map_err(|why| {
        Problem::new("changing nx's packages needs an administrator")
            .reason(why)
            .fix("Ask one, or run it as one", "sudo nx …")
    })?;
    eprintln!(
        "nx-build: uid {} pid {}: nx {}",
        peer.uid,
        peer.pid,
        request.args.join(" ")
    );
    let mut args = request.args.clone();
    let tmp = std::env::temp_dir();
    for (i, text) in &request.files {
        let path = tmp.join(format!("nx-build-{}-{i}.toml", std::process::id()));
        std::fs::write(&path, text).map_err(|e| {
            Problem::new("the builder can't hold the file you named").reason(e.to_string())
        })?;
        if let Some(arg) = args.get_mut(*i) {
            *arg = path.display().to_string();
        }
    }
    let mut ui = Ui::remote(Rc::clone(conn), request.term);
    let cli = match Cli::try_parse_from(std::iter::once("nx".to_owned()).chain(args)) {
        Ok(cli) => cli,
        Err(e) => return Ok(crate::parse_error(&mut ui, &e, &request.args)),
    };
    ui.set_verbose(cli.verbose);
    // Only what changes state: anything else the client runs itself, and
    // the builder runs nothing it wasn't made for (`nx manpages <dir>`).
    let Some(command) = cli.command.filter(changes_state) else {
        return Err(Problem::new(
            "the builder only runs commands that change nx's packages",
        ));
    };
    let result = crate::dispatch(&mut ui, command);
    Ok(crate::finish(&mut ui, result))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::changes_state;
    use crate::Cli;

    fn builder(args: &[&str]) -> bool {
        let cli = Cli::try_parse_from(std::iter::once("nx").chain(args.iter().copied()));
        cli.ok()
            .and_then(|cli| cli.command)
            .is_some_and(|c| changes_state(&c))
    }

    #[test]
    fn what_changes_state_goes_to_the_builder() {
        assert!(builder(&["add", "jq"]));
        assert!(builder(&["remove", "jq"]));
        assert!(builder(&["gc"]));
        assert!(builder(&["repo", "add", "copr:a/b"]));
        assert!(builder(&["sync"]));
        assert!(!builder(&["add", "--dry-run", "jq"]));
        assert!(!builder(&["repo", "list"]));
        assert!(!builder(&["list"]));
        assert!(!builder(&["try", "jq"]));
        assert!(!builder(&["manpages", "/tmp"]));
        assert!(!builder(&["build-serve"]));
    }
}
