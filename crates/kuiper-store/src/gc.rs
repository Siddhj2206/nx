use crate::{Result, STORE_DIR, nar::unseal, store_name, valid_name};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(crate) const MANAGED: &str = ".kuiper-managed";

/// The closure in each lockfile was computed from verified narinfos on install.
/// Only collect paths kuiper created, leaving any pre-existing store content alone.
pub fn unreachable(
    store: &Path,
    closures: impl IntoIterator<Item = BTreeSet<String>>,
) -> Result<BTreeSet<String>> {
    let reachable: BTreeSet<_> = closures.into_iter().flatten().collect();
    let entries = match fs::read_dir(store.join(MANAGED)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e.into()),
    };
    let mut dead = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str().filter(|n| valid_name(n))
        {
            let path = format!("{STORE_DIR}/{name}");
            if !reachable.contains(&path) {
                dead.insert(path);
            }
        }
    }
    Ok(dead)
}

pub fn remove(store: &Path, dead: &BTreeSet<String>) -> Result<()> {
    for path in dead {
        let name = store_name(path)?;
        let target = store.join(name);
        match target.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                unseal(&target)?;
                fs::remove_dir_all(&target)?;
            }
            Ok(_) => fs::remove_file(&target)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        fs::remove_file(store.join(MANAGED).join(name))?;
    }
    Ok(())
}
