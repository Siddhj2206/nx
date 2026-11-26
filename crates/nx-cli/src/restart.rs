//! Programs still running the files a host-tier change replaced (plan 1.1,
//! 7.5), as `dnf needs-restarting` finds them: a process whose memory maps
//! a file of a package the change upgraded or removed. Services are
//! nxd's to `try-restart`; this names the rest, from `/proc/<pid>/maps`
//! (only the caller's own processes are readable).
//!
//! The merge swaps the whole overlay, so an old file is not `(deleted)`:
//! `maps` names it from the detached mount's root (`/lib64/libfoo.so`).
//! Root's copy gives nx's own files new inodes on every merge, so inodes
//! don't tell either: the paths of the packages that changed do.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use nx_core::{LockedPackage, Store};

/// A process to restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    pub pid: u32,
    pub name: String,
}

/// The files (`/usr/lib64/libfoo.so.1`) of the packages in `before` that
/// `after` no longer has at that build: upgraded or removed.
pub fn replaced(
    store: &Store,
    before: &[LockedPackage],
    after: &[LockedPackage],
) -> HashSet<String> {
    let kept: HashSet<&str> = after.iter().map(|p| p.nevra.as_str()).collect();
    let mut files = HashSet::new();
    for p in before.iter().filter(|p| !kept.contains(p.nevra.as_str())) {
        walk(&store.path(&p.sha256), "", &mut files);
    }
    files
}

/// Every file under `dir`'s `usr/`, as the merged `/usr` shows it.
fn walk(dir: &Path, rel: &str, out: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir.join(rel)) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if !path.starts_with("usr") {
            continue;
        }
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(dir, &path, out),
            Ok(_) => {
                // Fedora's /usr/sbin is /usr/bin. A process that mapped the
                // file before the merge sees it on the old, detached overlay,
                // named from that mount's root: `/lib64/…`, without `/usr`.
                for p in [path.clone(), path.replacen("usr/sbin/", "usr/bin/", 1)] {
                    out.insert(format!("/{p}"));
                    if let Some(rest) = p.strip_prefix("usr") {
                        out.insert(rest.to_owned());
                    }
                }
            }
            Err(_) => {}
        }
    }
}

/// The processes under `proc` that map one of `files`, by pid.
pub fn stale(proc: &Path, files: &HashSet<String>) -> Vec<Stale> {
    if files.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    let mut found: BTreeMap<u32, Stale> = BTreeMap::new();
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        // Another user's process, or one that exited: not readable.
        let Ok(maps) = std::fs::read_to_string(e.path().join("maps")) else {
            continue;
        };
        if maps
            .lines()
            .filter_map(mapped_path)
            .any(|p| files.contains(p))
        {
            let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
            found.insert(
                pid,
                Stale {
                    pid,
                    name: name.trim().to_owned(),
                },
            );
        }
    }
    found.into_values().collect()
}

/// The file a `maps` line maps: the sixth field to the end of the line,
/// less a ` (deleted)` mark.
fn mapped_path(line: &str) -> Option<&str> {
    let mut rest = line;
    for _ in 0..5 {
        rest = rest.trim_start().split_once(' ')?.1;
    }
    let path = rest.trim_start();
    let path = path.strip_suffix(" (deleted)").unwrap_or(path);
    path.starts_with('/').then_some(path)
}

/// `firefox (4121), gnome-shell (2210)`, at most five and a count.
pub fn names(found: &[Stale]) -> String {
    let mut shown: Vec<String> = found
        .iter()
        .take(5)
        .map(|s| format!("{} ({})", s.name, s.pid))
        .collect();
    if found.len() > 5 {
        shown.push(format!("{} more", found.len() - 5));
    }
    shown.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_processes_mapping_a_replaced_file() -> std::io::Result<()> {
        let proc = std::env::temp_dir().join(format!("nx-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proc);
        let map = |pid: &str, name: &str, maps: &str| -> std::io::Result<()> {
            std::fs::create_dir_all(proc.join(pid))?;
            std::fs::write(proc.join(pid).join("maps"), maps)?;
            std::fs::write(proc.join(pid).join("comm"), format!("{name}\n"))
        };
        map(
            "4121",
            "cargo",
            "7f00-7f10 r-xp 00000000 00:29 18166 /usr/lib64/libxml2.so.2\n\
             7f10-7f20 r--p 00000000 00:29 18167 /usr/lib64/libc.so.6\n",
        )?;
        map(
            "19",
            "detached",
            "7f00-7f10 r-xp 00000000 00:60 3 /lib64/libxml2.so.2\n",
        )?;
        map(
            "17",
            "other",
            "7f00-7f10 r-xp 00000000 00:29 1 /usr/lib64/libc.so.6\n",
        )?;
        map(
            "18",
            "spaced",
            "7f00-7f10 r-xp 00000000 00:29 2 /usr/lib64/odd name.so (deleted)\n",
        )?;
        std::fs::create_dir_all(proc.join("self"))?;
        let store_dir = proc.join("store");
        for f in [
            "usr/lib64/libxml2.so.2",
            "usr/lib64/odd name.so",
            "usr/sbin/tool",
        ] {
            let path = store_dir.join(f);
            std::fs::create_dir_all(path.parent().unwrap_or(&store_dir))?;
            std::fs::write(path, "")?;
        }
        let mut files = HashSet::new();
        walk(&store_dir, "", &mut files);
        assert!(files.contains("/usr/bin/tool") && files.contains("/lib64/libxml2.so.2"));
        let found = stale(&proc, &files);
        let _ = std::fs::remove_dir_all(&proc);
        assert_eq!(names(&found), "spaced (18), detached (19), cargo (4121)");
        Ok(())
    }

    #[test]
    fn reads_the_path_of_a_maps_line() {
        assert_eq!(
            mapped_path("7f00-7f10 r-xp 00000000 00:29 18166      /usr/lib64/libc.so.6"),
            Some("/usr/lib64/libc.so.6")
        );
        assert_eq!(mapped_path("7ffd-7ffe rw-p 00000000 00:00 0 [stack]"), None);
        assert_eq!(mapped_path("7ffd-7ffe rw-p 00000000 00:00 0"), None);
    }
}
