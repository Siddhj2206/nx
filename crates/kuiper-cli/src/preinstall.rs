use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

pub const VENDOR_DIR: &str = "/usr/share/kuiper/preinstall.d";
pub const ETC_DIR: &str = "/etc/kuiper/preinstall.d";
pub const STATE_FILE: &str = "preinstall.toml";

#[derive(Default, Deserialize)]
struct ListFile {
    #[serde(default)]
    packages: Vec<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct AppliedState {
    #[serde(default)]
    applied: BTreeSet<String>,
}

/// Read declared preinstall packages from `override_dir`, `KUIPER_PREINSTALL_DIR`,
/// or the default system directories (`/usr/share/kuiper/preinstall.d` and
/// `/etc/kuiper/preinstall.d`).
pub fn declared(override_dir: Option<&Path>) -> Result<Vec<String>> {
    if let Some(dir) = override_dir {
        return declared_from_dirs(&[dir]);
    }
    if let Some(dir) = std::env::var_os("KUIPER_PREINSTALL_DIR").filter(|s| !s.is_empty()) {
        return declared_from_dirs(&[Path::new(&dir)]);
    }
    declared_from_dirs(&[Path::new(VENDOR_DIR), Path::new(ETC_DIR)])
}

pub(crate) fn declared_from_dirs(dirs: &[&Path]) -> Result<Vec<String>> {
    let mut files: BTreeMap<OsString, PathBuf> = BTreeMap::new();
    for dir in dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        };
        for entry in entries {
            let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                files.insert(entry.file_name(), path);
            }
        }
    }

    let mut packages = BTreeSet::new();
    for path in files.values() {
        if fs::read_link(path).is_ok_and(|target| target == Path::new("/dev/null")) {
            continue;
        }
        let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
        if meta.file_type().is_char_device() || (meta.is_file() && meta.len() == 0) {
            continue;
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let list: ListFile =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for raw in list.packages {
            let pkg = raw.trim();
            if pkg.is_empty() {
                bail!("{} contains an empty package entry", path.display());
            }
            packages.insert(pkg.to_owned());
        }
    }
    Ok(packages.into_iter().collect())
}

pub fn read_applied(data: &Path) -> Result<BTreeSet<String>> {
    let path = data.join(STATE_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let state: AppliedState =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(state.applied)
}

pub fn write_applied(data: &Path, applied: &BTreeSet<String>) -> Result<()> {
    fs::create_dir_all(data).with_context(|| format!("creating {}", data.display()))?;
    let body = toml::to_string(&AppliedState {
        applied: applied.clone(),
    })?;
    let mut file = tempfile::NamedTempFile::new_in(data)
        .with_context(|| format!("staging {}", data.join(STATE_FILE).display()))?;
    std::io::Write::write_all(file.as_file_mut(), body.as_bytes())?;
    file.persist(data.join(STATE_FILE))
        .map_err(|e| e.error)
        .with_context(|| format!("writing {}", data.join(STATE_FILE).display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn missing_directories_yield_empty_list() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        assert!(declared_from_dirs(&[&tmp.path().join("missing")]).is_ok_and(|v| v.is_empty()));
        Ok(())
    }

    #[test]
    fn merges_and_overrides_with_masking() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let vendor = tmp.path().join("vendor");
        let etc = tmp.path().join("etc");
        fs::create_dir_all(&vendor)?;
        fs::create_dir_all(&etc)?;

        fs::write(
            vendor.join("base.toml"),
            "packages = [\"starship\", \"atuin\"]\n",
        )?;
        fs::write(vendor.join("extra.toml"), "packages = [\"zoxide\"]\n")?;
        fs::write(vendor.join("masked.toml"), "packages = [\"bat\"]\n")?;
        fs::write(vendor.join("ignored.txt"), "not a toml file\n")?;

        // Override extra.toml, mask base.toml via /dev/null symlink, mask masked.toml via empty file.
        fs::write(
            etc.join("extra.toml"),
            "packages = [\"eza\", \"zoxide\", \"starship\"]\n",
        )?;
        symlink("/dev/null", etc.join("base.toml"))?;
        fs::write(etc.join("masked.toml"), "")?;

        let pkgs = declared_from_dirs(&[&vendor, &etc])?;
        assert_eq!(pkgs, vec!["eza", "starship", "zoxide"]);
        Ok(())
    }

    #[test]
    fn rejects_invalid_toml_and_empty_entries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let bad_toml = tmp.path().join("bad");
        fs::create_dir_all(&bad_toml)?;
        fs::write(bad_toml.join("broken.toml"), "packages = [")?;
        assert!(declared_from_dirs(&[&bad_toml]).is_err());

        let empty_pkg = tmp.path().join("empty");
        fs::create_dir_all(&empty_pkg)?;
        fs::write(empty_pkg.join("empty.toml"), "packages = [\"  \"]\n")?;
        assert!(declared_from_dirs(&[&empty_pkg]).is_err());
        Ok(())
    }

    #[test]
    fn applied_state_round_trips_atomically() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let data = tmp.path().join("kuiper-data");
        assert!(read_applied(&data)?.is_empty());

        let applied = BTreeSet::from(["atuin".to_owned(), "starship".to_owned()]);
        write_applied(&data, &applied)?;
        assert_eq!(read_applied(&data)?, applied);
        Ok(())
    }
}
