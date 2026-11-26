//! Shell completion and man pages, both from clap's definitions. The shell
//! asks `nx` itself for completions (`COMPLETE=fish nx`, clap_complete's
//! dynamic engine), so values are live: what is installed for `remove`,
//! the pinned release's nixpkgs attributes and the RPM names the refresh
//! timer listed for `add`, the added repos for `repo remove`. Each reads
//! files; none loads the repos.

use std::ffi::OsStr;
use std::path::Path;

use anyhow::{Context, Result};
use clap::CommandFactory;
use clap_complete::CompletionCandidate;
use nx_core::{Generation, Manifest};

use crate::Cli;

/// Answers the shell when `COMPLETE` is set, and exits; otherwise returns.
pub fn answer() {
    // The registration script calls `nx` from PATH, not the path it was
    // generated with (the release build writes it from its own tree).
    clap_complete::CompleteEnv::with_factory(Cli::command)
        .completer("nx")
        .complete();
}

fn manifest() -> Manifest {
    Generation::readable(&crate::host::state())
        .ok()
        .and_then(|s| s.generation)
        .map(|g| g.manifest)
        .unwrap_or_default()
}

fn candidates(items: impl IntoIterator<Item = String>) -> Vec<CompletionCandidate> {
    items.into_iter().map(CompletionCandidate::new).collect()
}

/// `nx remove`: what `nx list` shows, as it was added.
pub fn installed() -> Vec<CompletionCandidate> {
    let m = manifest();
    candidates(m.host.packages.into_iter().chain(m.tool.packages))
}

/// `nx repo remove`: the repos nx added.
pub fn repos() -> Vec<CompletionCandidate> {
    candidates(manifest().repos.into_iter().map(|r| r.name))
}

/// The RPM names `nx add` completes, written by the refresh timer: the
/// repos are too slow to load for a key press.
const NAMES: &str = "rpm-names";

/// Writes the RPM names (`Universe::names`) into `cache`.
pub fn write_names(cache: &Path, names: &[String]) -> Result<()> {
    let path = cache.join(NAMES);
    let tmp = cache.join(format!(".{NAMES}.{}", std::process::id()));
    let mut text = names.join("\n");
    text.push('\n');
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .with_context(|| format!("writing {}", path.display()))
}

/// `nx add`: the RPM names the refresh timer listed and the attributes of
/// the pinned release's catalog that start with what is typed (two
/// characters at least; package sets only once a `.` is typed).
pub fn packages(typed: &OsStr) -> Vec<CompletionCandidate> {
    let Some(typed) = typed.to_str().filter(|t| t.len() >= 2) else {
        return Vec::new();
    };
    let Ok(cache) = crate::host::cache_dir() else {
        return Vec::new();
    };
    // The timer's list is in the shared cache, which anyone can read even
    // when their own cache is elsewhere.
    let shared = crate::host::state().root().join("cache").join(NAMES);
    let names = std::fs::read_to_string(shared)
        .or_else(|_| std::fs::read_to_string(cache.join(NAMES)))
        .unwrap_or_default();
    let tool = Generation::readable(&crate::host::state())
        .ok()
        .and_then(|s| s.generation)
        .and_then(|g| g.lock.tool);
    let catalog = tool.and_then(|tool| {
        let path = nx_nix::catalog::path(&cache.join("nix"), &crate::tool::pinned(&tool));
        nx_nix::Catalog::load(&path).ok()
    });
    let mut out = catalog.map(|c| matching(&c, typed)).unwrap_or_default();
    for name in rpm_matching(&names, typed) {
        if !out.iter().any(|c| c.get_value() == name) {
            out.push(CompletionCandidate::new(name));
        }
    }
    out
}

/// The listed RPM names that start with `typed`, at most 200.
fn rpm_matching<'a>(names: &'a str, typed: &str) -> Vec<&'a str> {
    names
        .lines()
        .filter(|n| n.starts_with(typed))
        .take(200)
        .collect()
}

fn matching(catalog: &nx_nix::Catalog, typed: &str) -> Vec<CompletionCandidate> {
    let nested = typed.contains('.');
    catalog
        .packages
        .iter()
        .filter(|p| p.attr.starts_with(typed) && (nested || !p.nested()))
        .take(200)
        .map(|p| CompletionCandidate::new(&p.attr).help(Some(p.description.clone().into())))
        .collect()
}

/// `nx manpages <dir>` (hidden; the release build runs it): `nx.1` and one
/// page per visible command.
pub fn manpages(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // clap's `help` subcommands would each get a page; `nx help` is ours.
    fn no_help(cmd: clap::Command) -> clap::Command {
        cmd.disable_help_subcommand(true).mut_subcommands(no_help)
    }
    let mut cmd = no_help(Cli::command());
    cmd.build();
    clap_mangen::generate_to(cmd, dir).with_context(|| format!("writing to {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_top_level_attributes_by_prefix() {
        let package = |attr: &str| nx_nix::catalog::Package {
            attr: attr.into(),
            ..Default::default()
        };
        let catalog = nx_nix::Catalog {
            packages: vec![
                package("python3Packages.ripgrep"),
                package("ripgrep"),
                package("ripgrep-all"),
                package("rsync"),
            ],
            ..Default::default()
        };
        let names = |typed: &str| -> Vec<String> {
            matching(&catalog, typed)
                .iter()
                .map(|c| c.get_value().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names("rip"), ["ripgrep", "ripgrep-all"]);
        assert_eq!(names("python3Packages."), ["python3Packages.ripgrep"]);
    }

    #[test]
    fn completes_rpm_names_the_refresh_listed() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let names = ["libxml2-devel", "libxslt", "ripgrep"].map(String::from);
        write_names(&dir, &names)?;
        let text = std::fs::read_to_string(dir.join(NAMES))?;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(rpm_matching(&text, "libx"), ["libxml2-devel", "libxslt"]);
        assert!(rpm_matching(&text, "zz").is_empty());
        Ok(())
    }

    #[test]
    fn writes_a_page_per_visible_command() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-man-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        manpages(&dir)?;
        let exists = |name: &str| dir.join(name).exists();
        let (top, add, repo_add) = (exists("nx.1"), exists("nx-add.1"), exists("nx-repo-add.1"));
        let (select, help) = (exists("nx-select.1"), exists("nx-help.1"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(top && add && repo_add, "nx.1, nx-add.1 and nx-repo-add.1");
        assert!(
            !select && !help,
            "no page for a hidden command or clap's help"
        );
        Ok(())
    }
}
