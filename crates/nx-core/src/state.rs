//! nx's state directory (`/var/lib/nx`): the package store, generations,
//! `current`, and the lock that serializes changes.
//!
//! ```text
//! store/rpm/<sha256>/      one unpacked package file, named by its SHA-256
//! generations/<N>/         sysext/, manifest.toml, lock.toml
//! current -> generations/<N>
//! lock                     held by any command that changes state
//! ```
//!
//! Everything is written beside its final name, flushed to disk, and only
//! then renamed into place, so a crash leaves either the old state or the
//! new one, never a name over half-written data.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// The default state directory.
pub const DEFAULT_ROOT: &str = "/var/lib/nx";

/// A state directory.
#[derive(Debug, Clone)]
pub struct State {
    root: PathBuf,
}

/// Held while a command changes state; a second one waits.
#[derive(Debug)]
pub struct Lock {
    _file: File,
}

impl State {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Takes the state lock, creating the directory layout on first use.
    /// Read-only commands don't take it.
    pub fn lock(&self) -> Result<Lock> {
        for dir in [self.store_dir(), self.generations_dir()] {
            create_dir(&dir)?;
        }
        let path = self.root.join("lock");
        let file = match File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
        {
            Ok(f) => f,
            Err(source) => {
                return Err(Error::Write {
                    path: path.clone(),
                    source,
                });
            }
        };
        file.lock()
            .map_err(|source| Error::Write { path, source })?;
        Ok(Lock { _file: file })
    }

    /// The cache the builder keeps (repo metadata, `.solv` files,
    /// downloads), `<state>/cache`, when this user may write it or can make
    /// it. Anyone else, and any machine without a writable state
    /// directory, has no shared cache and keeps their own.
    ///
    /// Anything in it is checked again before it is trusted: metadata
    /// against the checksums its repo's `repomd.xml` names, packages against
    /// their signatures. Only `nx` (the builder) writes it; anyone else who
    /// reads without the builder (search, info, dry runs) keeps their own.
    pub fn shared_cache(&self) -> Option<PathBuf> {
        use rustix::fs::{Access, access};
        let dir = self.root.join("cache");
        if dir.is_dir() {
            return access(&dir, Access::WRITE_OK | Access::EXEC_OK)
                .is_ok()
                .then_some(dir);
        }
        (access(&self.root, Access::WRITE_OK).is_ok() && std::fs::create_dir(&dir).is_ok())
            .then_some(dir)
    }

    pub fn store(&self) -> Store {
        Store {
            dir: self.store_dir(),
        }
    }

    fn store_dir(&self) -> PathBuf {
        self.root.join("store/rpm")
    }

    pub(crate) fn generations_dir(&self) -> PathBuf {
        self.root.join("generations")
    }

    /// Generation `number`'s directory.
    pub fn generation_dir(&self, number: u32) -> PathBuf {
        self.generations_dir().join(number.to_string())
    }

    pub(crate) fn current_link(&self) -> PathBuf {
        self.root.join("current")
    }

    /// Points `current` at generation `number` with one rename. The caller
    /// serializes: a command holds the state [`Lock`]; nxd handles one
    /// request at a time.
    pub fn set_current(&self, number: u32) -> Result<()> {
        if !self.generations_dir().join(number.to_string()).is_dir() {
            return Err(Error::Invalid(format!("there is no generation {number}")));
        }
        let link = self.current_link();
        let tmp = link.with_file_name(".current.part");
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(format!("generations/{number}"), &tmp).map_err(|source| {
            Error::Write {
                path: tmp.clone(),
                source,
            }
        })?;
        rename(&tmp, &link)?;
        sync_dir(&self.root)
    }

    /// Removes `current`, so the next merge carries no host tier. For a boot
    /// that can't tell which generation fits the image (fail closed).
    pub fn clear_current(&self) -> Result<()> {
        let link = self.current_link();
        match std::fs::remove_file(&link) {
            Ok(()) => sync_dir(&self.root),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(Error::Write { path: link, source }),
        }
    }

    /// Generation numbers on disk, oldest first.
    pub fn generations(&self) -> Result<Vec<u32>> {
        let dir = self.generations_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(Error::Read { path: dir, source }),
        };
        let mut numbers: Vec<u32> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect();
        numbers.sort_unstable();
        Ok(numbers)
    }

    /// The generation `current` points at, if any.
    pub fn current_number(&self) -> Result<Option<u32>> {
        let link = self.current_link();
        match std::fs::read_link(&link) {
            Ok(target) => target
                .file_name()
                .and_then(|n| n.to_str()?.parse().ok())
                .map(Some)
                .ok_or_else(|| {
                    Error::Invalid(format!("{} points at {}", link.display(), target.display()))
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(Error::Read { path: link, source }),
        }
    }
}

/// Unpacked package files, one directory each, named by the file's SHA-256.
/// A directory is complete once it has its final name.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn path(&self, sha256: &str) -> PathBuf {
        self.dir.join(sha256)
    }

    pub fn contains(&self, sha256: &str) -> bool {
        self.path(sha256).is_dir()
    }

    /// The SHA-256 of every complete entry (staging directories start
    /// with a dot).
    pub fn entries(&self) -> Result<Vec<String>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(Error::Read {
                    path: self.dir.clone(),
                    source,
                });
            }
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort_unstable();
        Ok(names)
    }

    /// Removes an entry nothing references. Needs the state lock.
    pub fn remove(&self, _lock: &Lock, sha256: &str) -> Result<()> {
        let valid = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid {
            return Err(Error::Invalid(format!("not a SHA-256: {sha256:?}")));
        }
        remove_tree(&self.path(sha256))
    }

    /// What the package's signed header said about its scriptlets and
    /// files outside `/usr`, recorded when it was unpacked. `None` for an
    /// entry unpacked before nx read them.
    pub fn meta(&self, sha256: &str) -> Result<Option<nx_scriptlet::PackageMeta>> {
        let path = self.path(sha256).join(META_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| Error::Toml {
                    path,
                    message: e.to_string(),
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(Error::Read { path, source }),
        }
    }

    /// Unpacks a package beside the store: `fill` writes its tree into an
    /// empty directory, which [`Store::commit`] later moves in. `None` when
    /// the store has it already. Needs the state lock.
    pub fn stage<E>(
        &self,
        _lock: &Lock,
        sha256: &str,
        fill: impl FnOnce(&Path) -> Result<(), E>,
    ) -> Result<Option<Staged>, E>
    where
        E: From<Error>,
    {
        let valid = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid {
            return Err(Error::Invalid(format!("not a SHA-256: {sha256:?}")).into());
        }
        let dest = self.path(sha256);
        if dest.is_dir() {
            return Ok(None);
        }
        let tmp = self.dir.join(format!(".{sha256}.part"));
        remove_tree(&tmp)?;
        create_dir(&tmp)?;
        if let Err(e) = fill(&tmp) {
            let _ = remove_tree(&tmp);
            return Err(e);
        }
        Ok(Some(Staged { tmp, dest }))
    }

    /// Moves staged packages into the store, once their data is on disk:
    /// one filesystem sync for all of them, then a rename each.
    pub fn commit(&self, _lock: &Lock, staged: Vec<Staged>) -> Result<()> {
        if staged.is_empty() {
            return Ok(());
        }
        sync_fs(&self.dir)?;
        for s in staged {
            rename(&s.tmp, &s.dest)?;
        }
        sync_dir(&self.dir)
    }

    /// [`Store::stage`] and [`Store::commit`] for one package.
    pub fn insert<E>(
        &self,
        lock: &Lock,
        sha256: &str,
        fill: impl FnOnce(&Path) -> Result<(), E>,
    ) -> Result<PathBuf, E>
    where
        E: From<Error>,
    {
        let staged = self.stage(lock, sha256, fill)?;
        self.commit(lock, staged.into_iter().collect())?;
        Ok(self.path(sha256))
    }
}

/// Where a store entry keeps its package record, beside the payload's top
/// level. A package that ships a file of this name fails to unpack, since
/// the record is created exclusively.
pub const META_FILE: &str = ".nx-meta.json";

/// Records `meta` in the store entry (or staging directory) `dir`.
pub fn write_meta(dir: &Path, meta: &nx_scriptlet::PackageMeta) -> Result<()> {
    use std::io::Write;
    let path = dir.join(META_FILE);
    let text = serde_json::to_string(meta).map_err(|e| Error::Serialize {
        what: "package record",
        message: e.to_string(),
    })?;
    File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|source| Error::Write { path, source })
}

/// A package unpacked beside the store, waiting for [`Store::commit`].
#[derive(Debug)]
pub struct Staged {
    tmp: PathBuf,
    dest: PathBuf,
}

/// Bytes free to an unprivileged writer on the filesystem holding `path`
/// (or its nearest existing parent).
pub fn free_space(path: &Path) -> Result<u64> {
    let mut at = path;
    while !at.exists() {
        match at.parent() {
            Some(p) => at = p,
            None => break,
        }
    }
    let st = rustix::fs::statvfs(at).map_err(|e| Error::Read {
        path: at.to_owned(),
        source: e.into(),
    })?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

/// Whether two existing paths are on the same filesystem.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// Flushes everything written to the filesystem holding `dir`. One
/// `syncfs` costs far less than an `fsync` per unpacked file.
pub(crate) fn sync_fs(dir: &Path) -> Result<()> {
    let f = File::open(dir).map_err(|source| Error::Read {
        path: dir.to_owned(),
        source,
    })?;
    rustix::fs::syncfs(&f).map_err(|e| Error::Write {
        path: dir.to_owned(),
        source: e.into(),
    })
}

/// Makes renames inside `dir` durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|source| Error::Write {
            path: dir.to_owned(),
            source,
        })
}

pub(crate) fn rename(from: &Path, to: &Path) -> Result<()> {
    std::fs::rename(from, to).map_err(|source| Error::Write {
        path: to.to_owned(),
        source,
    })
}

pub(crate) fn create_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|source| Error::Write {
        path: dir.to_owned(),
        source,
    })
}

/// The extended attributes that hold a POSIX ACL.
const ACLS: [&str; 2] = ["system.posix_acl_access", "system.posix_acl_default"];

fn has_acl(path: &Path) -> bool {
    // An empty buffer asks only for the size; a missing ACL is ENODATA.
    let mut buf = [0u8; 0];
    ACLS.iter()
        .any(|name| rustix::fs::lgetxattr(path, *name, &mut buf).is_ok())
}

impl State {
    /// Whether the state directory still has nx 1.0's shared ownership:
    /// setgid or an ACL on it, or something in its top two levels that
    /// belongs to neither its owner nor root (a generation or a package an
    /// administrator built), or a directory of root's (one root's `nx sync`
    /// built), which the builder couldn't write. Root's files are fine: nxd
    /// and `nx select` replace `current` as root (design, *The builder*).
    pub fn needs_adopting(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(&self.root) else {
            return false;
        };
        if meta.mode() & 0o2000 != 0 || has_acl(&self.root) {
            return true;
        }
        let owner = meta.uid();
        let foreign = |p: &Path| {
            std::fs::symlink_metadata(p)
                .is_ok_and(|m| m.uid() != owner && (m.uid() != 0 || m.is_dir()))
        };
        let children = |dir: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .map(|e| e.flatten().map(|e| e.path()).collect())
                .unwrap_or_default()
        };
        children(&self.root).iter().any(|child| {
            foreign(child)
                || (std::fs::symlink_metadata(child).is_ok_and(|m| m.is_dir())
                    && children(child).iter().any(|p| foreign(p)))
        })
    }

    /// Gives everything under the state directory to its owner (`nx`) and
    /// group, and drops what 1.0's sharing added: ACLs, setgid directories,
    /// group write. Run as root, once, at boot (`nx select`). Symlinks are
    /// changed themselves, never followed. Returns how many entries changed.
    pub fn adopt(&self) -> Result<usize> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(&self.root).map_err(|source| Error::Read {
            path: self.root.clone(),
            source,
        })?;
        let owner = (meta.uid(), meta.gid());
        let mut changed = 0;
        adopt_tree(&self.root, owner, &mut changed)?;
        Ok(changed)
    }
}

fn adopt_tree(path: &Path, (uid, gid): (u32, u32), changed: &mut usize) -> Result<()> {
    use rustix::fs::{AtFlags, CWD, Gid, Mode, Uid, chmod, chownat};
    use std::os::unix::fs::MetadataExt;
    let write = |source: std::io::Error| Error::Write {
        path: path.to_owned(),
        source,
    };
    let meta = std::fs::symlink_metadata(path).map_err(write)?;
    let mut touched = false;
    if meta.uid() != uid || meta.gid() != gid {
        chownat(
            CWD,
            path,
            Some(Uid::from_raw(uid)),
            Some(Gid::from_raw(gid)),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(|e| write(e.into()))?;
        touched = true;
    }
    // Removing an ACL a file doesn't have succeeds on some filesystems
    // (tmpfs): ask first, so only real changes count.
    if !meta.file_type().is_symlink() {
        for name in ACLS.into_iter().filter(|_| has_acl(path)) {
            match rustix::fs::lremovexattr(path, name) {
                Ok(()) => touched = true,
                Err(rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP) => {}
                Err(e) => return Err(write(e.into())),
            }
        }
        // Read again: removing the access ACL leaves its mask as the group bits.
        let mode = std::fs::symlink_metadata(path).map_err(write)?.mode() & 0o7777;
        if mode & 0o2020 != 0 {
            chmod(path, Mode::from_raw_mode(mode & !0o2020)).map_err(|e| write(e.into()))?;
            touched = true;
        }
    }
    *changed += usize::from(touched);
    if meta.is_dir() {
        let entries = std::fs::read_dir(path).map_err(write)?;
        for e in entries.flatten() {
            adopt_tree(&e.path(), (uid, gid), changed)?;
        }
    }
    Ok(())
}

/// Removes a tree nx left half-built, read-only directories included.
pub fn remove_tree(dir: &Path) -> Result<()> {
    if std::fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    make_writable(dir);
    std::fs::remove_dir_all(dir).map_err(|source| Error::Write {
        path: dir.to_owned(),
        source,
    })
}

impl State {
    /// Removes what an interrupted build left, and the `.trash-` entries nx
    /// 1.0 renamed what it couldn't remove to: the `.N.part` and
    /// `.<sha256>.part` staging directories among the generations and in the
    /// store. Holding the state lock means no build is running, so no
    /// `.part` is in use. Returns how many are left.
    pub fn purge_leftovers(&self, _lock: &Lock) -> usize {
        let mut left = 0;
        for dir in [self.generations_dir(), self.store_dir()] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                if is_leftover(&e.file_name().to_string_lossy()) && remove_tree(&e.path()).is_err()
                {
                    left += 1;
                }
            }
        }
        left
    }
}

/// A name [`State::purge_leftovers`] removes: `.trash-…`, or `.N.part` and
/// `.<sha256>.part` (a generation's or a package's staging directory).
fn is_leftover(name: &str) -> bool {
    if name.starts_with(".trash-") {
        return true;
    }
    let Some(stem) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".part")) else {
        return false;
    };
    let number = !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit());
    let sha256 = stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit());
    number || sha256
}

fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode() | 0o700;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            make_writable(&e.path());
        }
    }
}

#[cfg(test)]
mod adopt_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn adopting_drops_setgid_and_group_write() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let gen_dir = dir.join("generations/1");
        std::fs::create_dir_all(&gen_dir).map_err(|source| Error::Write {
            path: gen_dir.clone(),
            source,
        })?;
        let io = |source| Error::Write {
            path: dir.clone(),
            source,
        };
        std::fs::write(gen_dir.join("lock.toml"), "").map_err(io)?;
        std::os::unix::fs::symlink("1", dir.join("generations/current")).map_err(io)?;
        let gens = dir.join("generations");
        for (p, mode) in [(&dir, 0o2775), (&gens, 0o755), (&gen_dir, 0o2775)] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(io)?;
        }
        std::fs::set_permissions(
            gen_dir.join("lock.toml"),
            std::fs::Permissions::from_mode(0o664),
        )
        .map_err(io)?;
        let state = State::new(&dir);
        assert!(state.needs_adopting());
        assert_eq!(state.adopt()?, 3);
        assert!(!state.needs_adopting());
        let mode = |p: &Path| {
            std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o7777)
                .ok()
        };
        assert_eq!(mode(&dir), Some(0o755));
        assert_eq!(mode(&gen_dir), Some(0o755));
        assert_eq!(mode(&gen_dir.join("lock.toml")), Some(0o644));
        assert_eq!(state.adopt()?, 0);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh directory under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("nx-core-{tag}-{}", std::process::id()));
            let _ = remove_tree(&dir);
            let _ = std::fs::create_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = remove_tree(&self.0);
        }
    }

    pub const SHA: &str = "834489e0eb7f4cb5a0addf9557f36ff592d295b130ba9121ec2868413abb9584";

    #[test]
    fn store_inserts_once() -> Result<()> {
        let tmp = TempDir::new("store");
        let state = State::new(&tmp.0);
        let lock = state.lock()?;
        let store = state.store();
        assert!(!store.contains(SHA));
        let path = store.insert(&lock, SHA, |dir| {
            std::fs::write(dir.join("f"), "x").map_err(|source| Error::Write {
                path: dir.to_owned(),
                source,
            })
        })?;
        assert!(store.contains(SHA) && path.join("f").is_file());
        // Present: fill is not called again.
        store.insert(&lock, SHA, |_| Err(Error::Invalid("called twice".into())))?;
        assert!(
            store
                .insert(&lock, "../x", |_| Ok::<(), Error>(()))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn leftovers_of_interrupted_builds_are_purged() -> Result<()> {
        let tmp = TempDir::new("leftovers");
        let state = State::new(&tmp.0);
        let lock = state.lock()?;
        let gens = state.generations_dir();
        let store = state.store_dir();
        for d in [
            gens.join(".65.part/sysext/usr"),
            gens.join(".trash-3-1-0"),
            gens.join("64"),
            store.join(format!(".{SHA}.part")),
            store.join(SHA),
            store.join(".cache.part"),
        ] {
            create_dir(&d)?;
        }
        assert_eq!(state.purge_leftovers(&lock), 0);
        assert!(!gens.join(".65.part").exists() && !gens.join(".trash-3-1-0").exists());
        assert!(!store.join(format!(".{SHA}.part")).exists());
        // Generations, entries and names nx doesn't stage stay.
        assert!(gens.join("64").is_dir() && store.join(SHA).is_dir());
        assert!(store.join(".cache.part").is_dir());
        Ok(())
    }

    #[test]
    fn current_is_recorded() -> Result<()> {
        let tmp = TempDir::new("current");
        let state = State::new(&tmp.0);
        let _lock = state.lock()?;
        assert!(state.set_current(1).is_err());
        create_dir(&state.generations_dir().join("1"))?;
        create_dir(&state.generations_dir().join("2"))?;
        state.set_current(1)?;
        state.set_current(2)?;
        assert_eq!(state.current_number()?, Some(2));
        Ok(())
    }

    #[test]
    fn staged_packages_appear_only_on_commit() -> Result<()> {
        let tmp = TempDir::new("stage");
        let state = State::new(&tmp.0);
        let lock = state.lock()?;
        let store = state.store();
        let staged = store.stage(&lock, SHA, |_| Ok::<(), Error>(()))?;
        assert!(staged.is_some() && !store.contains(SHA));
        store.commit(&lock, staged.into_iter().collect())?;
        assert!(store.contains(SHA));
        assert!(store.stage(&lock, SHA, |_| Ok::<(), Error>(()))?.is_none());
        assert!(free_space(&tmp.0.join("not/yet"))? > 0);
        Ok(())
    }

    #[test]
    fn the_shared_cache_is_made_where_the_state_is_writable() -> Result<()> {
        let tmp = TempDir::new("shared-cache");
        let state = State::new(tmp.0.join("state"));
        // No state directory yet: nothing to put a cache in.
        assert_eq!(state.shared_cache(), None);
        create_dir(state.root())?;
        let cache = state.shared_cache();
        assert_eq!(cache, Some(state.root().join("cache")));
        assert!(state.root().join("cache").is_dir());
        assert_eq!(state.shared_cache(), cache);
        Ok(())
    }

    #[test]
    fn a_failed_fill_leaves_nothing() -> Result<()> {
        let tmp = TempDir::new("fail");
        let state = State::new(&tmp.0);
        let lock = state.lock()?;
        let store = state.store();
        let r = store.insert(&lock, SHA, |_| Err(Error::Invalid("bad package".into())));
        assert!(r.is_err() && !store.contains(SHA));
        assert!(!store.dir.join(format!(".{SHA}.part")).exists());
        Ok(())
    }
}
