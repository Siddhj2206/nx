use crate::{profile, ui::Ui};
use anyhow::{Context, Result, bail};
use kuiper_store::catalog::Package;
use kuiper_store::fetch::{self, Fetcher};
use kuiper_store::gc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Installed {
    pub package: Package,
    pub force: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Lock {
    pub packages: BTreeMap<String, Installed>,
    closure: BTreeSet<String>,
    store: PathBuf,
}

#[derive(Serialize)]
struct Manifest<'a> {
    packages: Vec<&'a String>,
}

pub fn data_dir() -> Result<PathBuf> {
    for (var, suffix) in [
        ("KUIPER_DATA_DIR", ""),
        ("XDG_DATA_HOME", "kuiper"),
        ("HOME", ".local/share/kuiper"),
    ] {
        if let Some(root) = std::env::var_os(var).filter(|s| !s.is_empty()) {
            let root = PathBuf::from(root);
            return Ok(if suffix.is_empty() {
                root
            } else {
                root.join(suffix)
            });
        }
    }
    bail!("Set KUIPER_DATA_DIR, XDG_DATA_HOME, or HOME");
}

pub fn directory_lock(dir: &Path, create: bool) -> Result<Option<File>> {
    if create {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let file = match File::open(dir) {
        Ok(file) => file,
        Err(e) if !create && e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("opening {}", dir.display())),
    };
    file.lock()
        .with_context(|| format!("locking {}", dir.display()))?;
    Ok(Some(file))
}

pub fn current(data: &Path) -> Result<Option<u64>> {
    match fs::read_link(data.join("current")) {
        Ok(target) => {
            let number = target
                .strip_prefix("generations")
                .ok()
                .and_then(|path| path.to_str())
                .and_then(|name| name.parse::<u64>().ok())
                .filter(|n| target == Path::new("generations").join(n.to_string()))
                .context("invalid current generation link")?;
            Ok(Some(number))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn generations(data: &Path) -> Result<BTreeSet<u64>> {
    let dir = data.join("generations");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e.into()),
    };
    let mut numbers = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Some(name) = entry.file_name().to_str()
            && let Ok(n) = name.parse::<u64>()
            && n.to_string() == name
        {
            numbers.insert(n);
        }
    }
    Ok(numbers)
}

pub fn read_lock(data: &Path, n: u64) -> Result<Lock> {
    let path = data.join(format!("generations/{n}/lock.toml"));
    let lock = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&lock).with_context(|| format!("parsing {}", path.display()))
}

pub fn switch(data: &Path, n: u64) -> Result<()> {
    read_lock(data, n)?;
    let tmp = tempfile::tempdir_in(data)?;
    let staged = tmp.path().join("current");
    symlink(format!("generations/{n}"), &staged)?;
    fs::rename(staged, data.join("current"))?;
    Ok(())
}

pub fn publish(
    data: &Path,
    store: &Path,
    packages: BTreeMap<String, Installed>,
    fetcher: &impl Fetcher,
    key: &ed25519_dalek::VerifyingKey,
    ui: &mut Ui,
) -> Result<u64> {
    let _guard = directory_lock(store, true)?;
    let store = store.canonicalize()?;
    ensure_store(data, &store)?;
    register_profile(data, &store)?;

    let base = data.join("generations");
    fs::create_dir_all(&base)?;
    let last = generations(data)?.last().copied().unwrap_or(0);
    let n = last.checked_add(1).context("generation number overflow")?;
    let roots = packages.values().flat_map(|p| p.package.outputs().cloned());
    ui.err.fetched("Fetching the package closure", "");
    let closure = fetch::install(fetcher, key, &store, roots)?;
    let lock = Lock {
        packages,
        closure,
        store,
    };
    let tmp = tempfile::Builder::new().prefix(".tmp-").tempdir_in(base)?;
    let dest = tmp.path();
    let service = ui.err.style.cyan(crate::ui::SYM_SERVICE);
    ui.err
        .status(format_args!("{service} Building generation {n}"));
    profile::build(dest, &lock.store, &lock.packages, ui)?;
    let manifest = Manifest {
        packages: lock.packages.keys().collect(),
    };
    fs::write(dest.join("manifest.toml"), toml::to_string(&manifest)?)?;
    fs::write(dest.join("lock.toml"), toml::to_string(&lock)?)?;

    // Resolve both state files through the same atomic current link.
    let expected = Path::new("current/manifest.toml");
    let manifest = data.join("manifest.toml");
    match fs::read_link(&manifest) {
        Ok(target) if target == expected => {}
        Err(e) if e.kind() == ErrorKind::NotFound => symlink(expected, manifest)?,
        Ok(_) => bail!("{} has an unexpected target", manifest.display()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", manifest.display())),
    }

    let generation = data.join(format!("generations/{n}"));
    fs::rename(dest, &generation)?;
    if let Err(err) = switch(data, n) {
        fs::remove_dir_all(generation)?;
        return Err(err);
    }
    Ok(n)
}

fn ensure_store(data: &Path, store: &Path) -> Result<()> {
    if let Some(n) = current(data)? {
        let lock = read_lock(data, n)?;
        if lock.store != store {
            bail!("This profile uses {}", lock.store.display());
        }
    }
    Ok(())
}

/// Other kuiper profiles sharing this store are GC roots as well.
fn register_profile(data: &Path, store: &Path) -> Result<()> {
    let dir = store.join(".kuiper-profiles");
    fs::create_dir_all(&dir)?;
    let data = data.canonicalize()?;
    for entry in fs::read_dir(&dir)? {
        if fs::read_link(entry?.path()).is_ok_and(|path| path == data) {
            return Ok(());
        }
    }
    let slot = tempfile::tempdir_in(&dir)?;
    // Rename the temporary entry to publish a complete registration.
    let link = slot.path().join("profile");
    symlink(&data, &link)?;
    let name = slot
        .path()
        .file_name()
        .context("invalid profile registration name")?;
    fs::rename(
        &link,
        dir.join(format!("profile{}", name.to_string_lossy())),
    )?;
    Ok(())
}

pub fn collect(data: &Path, store: &Path, keep: usize, dry_run: bool, ui: &mut Ui) -> Result<()> {
    let _guard = directory_lock(store, false)?;
    if _guard.is_none() {
        if let Some(n) = current(data)? {
            let lock = read_lock(data, n)?;
            bail!(
                "Profile store {} is missing or inaccessible",
                lock.store.display()
            );
        }
        return Ok(());
    }
    let store = store.canonicalize()?;
    let data = if data.exists() {
        data.canonicalize()?
    } else {
        data.into()
    };
    ensure_store(&data, &store)?;
    let current = current(&data)?;
    let generations = generations(&data)?;
    let (kept, dead): (Vec<_>, Vec<_>) = generations
        .iter()
        .rev()
        .enumerate()
        .partition(|(i, n)| *i < keep || Some(**n) == current);
    let mut closures = Vec::new();
    for (_, n) in kept {
        closures.push(read_lock(&data, *n)?.closure);
    }
    match fs::read_dir(store.join(".kuiper-profiles")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if !entry.file_type()?.is_symlink() {
                    continue;
                }
                let profile = fs::read_link(entry.path())?;
                if profile != data {
                    for n in self::generations(&profile)? {
                        let lock = read_lock(&profile, n)?;
                        if lock.store == store {
                            closures.push(lock.closure);
                        }
                    }
                }
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let paths = gc::unreachable(&store, closures)?;
    let action = if dry_run { "Would remove" } else { "Removed" };
    for (_, n) in dead {
        if !dry_run {
            fs::remove_dir_all(data.join(format!("generations/{n}")))?;
        }
        ui.out.symbol(
            crate::ui::SYM_REMOVED,
            format_args!("{action} generation {n}"),
        );
    }
    if !dry_run {
        gc::remove(&store, &paths)?;
    }
    for path in &paths {
        ui.out
            .symbol(crate::ui::SYM_REMOVED, format_args!("{action} {path}"));
    }
    if paths.is_empty() {
        ui.done("No unreferenced store paths");
    }
    Ok(())
}
