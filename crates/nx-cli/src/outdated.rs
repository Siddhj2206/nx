//! `nx outdated`: what `nx upgrade` would move, without the network. The
//! host tier is `nx upgrade --host --dry-run` against the cached repo
//! metadata; the tool tier compares the locked versions with the newest
//! nixpkgs catalog in the cache, which `nx sync --refresh` (the refresh
//! timer) keeps current.

use std::path::Path;

use anyhow::Result;
use nx_core::LockedTool;
use nx_nix::Catalog;
use nx_rpm::Refresh;

use crate::changes::{self, Change, Kind};
use crate::host::{self, Machine};
use crate::session::{How, Session};
use crate::ui::{self, Stream, Ui};

/// What an upgrade would move, by tier.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outdated {
    pub host: Vec<Change>,
    pub tools: Vec<Change>,
    /// The nixpkgs release the tool tier's versions come from.
    pub release: Option<String>,
}

impl Outdated {
    pub fn is_empty(&self) -> bool {
        self.host.is_empty() && self.tools.is_empty()
    }
}

pub fn run(ui: &mut Ui, machine: &Machine, json: bool) -> Result<()> {
    let found = find(ui, machine)?;
    if json {
        ui.out.json(&to_json(&found));
    } else {
        render(&mut ui.out, &found);
    }
    Ok(())
}

/// `nx outdated --json`: every package that would move, dependencies too.
fn to_json(found: &Outdated) -> serde_json::Value {
    let each = |changes: &[Change]| -> Vec<serde_json::Value> {
        changes
            .iter()
            .map(|c| serde_json::json!({ "name": c.name, "from": c.from, "to": c.to, "for": c.parent }))
            .collect()
    };
    serde_json::json!({
        "host": each(&found.host),
        "tools": each(&found.tools),
        "nixpkgs": found.release,
    })
}

/// Plans the host tier from the cache and reads the newest catalog.
pub fn find(ui: &mut Ui, machine: &Machine) -> Result<Outdated> {
    let mut session = Session::open(ui, machine, Refresh::Never, true, |_| Ok(()))?;
    let outcome = session.plan(
        ui,
        &How {
            newer_host: true,
            ..How::default()
        },
    )?;
    let host: Vec<Change> = outcome.changes.into_iter().filter(|c| !c.tool).collect();
    let pinned = session.current().and_then(|g| g.lock.tool.clone());
    let cache = host::cache_dir_for(session.state())?.join("nix");
    let (tools, release) = match (&pinned, newest_catalog(&cache)) {
        (Some(t), Some(catalog)) if catalog.rev != t.rev => {
            let release = release_version(&catalog);
            (tools(t, &catalog), Some(release))
        }
        _ => (Vec::new(), None),
    };
    Ok(Outdated {
        host,
        tools,
        release,
    })
}

/// The tool packages `catalog` has at another version than `pinned`. One
/// the release no longer has keeps its build on upgrade, so it isn't here.
pub fn tools(pinned: &LockedTool, catalog: &Catalog) -> Vec<Change> {
    pinned
        .packages
        .iter()
        .filter_map(|p| {
            let now = catalog.get(&p.attr)?;
            (now.version != p.version && !now.version.is_empty()).then(|| Change {
                kind: Kind::Upgraded,
                name: p.attr.clone(),
                from: Some(p.version.clone()),
                to: Some(now.version.clone()),
                tool: true,
                parent: None,
            })
        })
        .collect()
}

/// The catalog written last under `cache` (`catalog-<rev>`), if any reads.
pub fn newest_catalog(cache: &Path) -> Option<Catalog> {
    let mut found: Vec<(std::time::SystemTime, std::path::PathBuf)> = std::fs::read_dir(cache)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("catalog-"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    found.sort();
    found
        .into_iter()
        .rev()
        .find_map(|(_, path)| Catalog::load(&path).ok())
}

/// `26.11pre1122334`, from the catalog's release name.
fn release_version(catalog: &Catalog) -> String {
    nx_nix::Release {
        rev: catalog.rev.clone(),
        name: catalog.release.clone(),
        url: String::new(),
    }
    .version()
    .to_owned()
}

pub fn render(out: &mut Stream, found: &Outdated) {
    if found.is_empty() {
        let sym = out.style.green(ui::SYM_DONE);
        out.symbol(&sym, "everything is up to date");
        return;
    }
    let all: Vec<Change> = found.host.iter().chain(&found.tools).cloned().collect();
    changes::table(out, &all);
    let heads = all.iter().filter(|c| c.parent.is_none()).count();
    let mut parts = vec![format!(
        "{} {}",
        ui::plural(heads, "package"),
        ui::agree(heads, "has a newer build", "have newer builds")
    )];
    if let Some(v) = &found.release {
        parts.push(format!("nixpkgs {v}"));
    }
    parts.push("nx upgrade moves them".to_owned());
    let line = out.style.dim(&parts.join(" · "));
    out.line(line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::SharedBuf;
    use nx_core::ToolPackage;

    fn locked(attr: &str, version: &str) -> ToolPackage {
        ToolPackage {
            attr: attr.into(),
            name: format!("{attr}-{version}"),
            version: version.into(),
            drv: String::new(),
            outputs: Vec::new(),
            bins: Vec::new(),
        }
    }

    fn catalog(packages: &[(&str, &str)]) -> Catalog {
        Catalog {
            rev: "new".into(),
            release: "nixpkgs-26.11pre2.new".into(),
            packages: packages
                .iter()
                .map(|(attr, version)| nx_nix::catalog::Package {
                    attr: (*attr).into(),
                    pname: (*attr).into(),
                    version: (*version).into(),
                    ..nx_nix::catalog::Package::default()
                })
                .collect(),
        }
    }

    #[test]
    fn tools_compare_the_lock_with_the_newest_catalog() {
        let pinned = LockedTool {
            rev: "old".into(),
            packages: vec![
                locked("ripgrep", "14.1.1"),
                locked("fd", "10.2.0"),
                locked("gone", "1"),
            ],
            ..LockedTool::default()
        };
        let c = catalog(&[("fd", "10.2.0"), ("ripgrep", "15.0.0")]);
        let found = tools(&pinned, &c);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "ripgrep");
        assert_eq!(found[0].to.as_deref(), Some("15.0.0"));
        assert_eq!(release_version(&c), "26.11pre2");
    }

    #[test]
    fn output() {
        let out = SharedBuf::default();
        let mut ui = Ui::plain(out.clone(), SharedBuf::default());
        let mut host = Change::added("libxml2-devel", "2.13.1-1.fc45");
        host.kind = Kind::Upgraded;
        host.from = Some("2.12.9-1.fc45".into());
        let mut tool = Change::added("ripgrep", "15.0.0").tool();
        tool.kind = Kind::Upgraded;
        tool.from = Some("14.1.1".into());
        render(
            &mut ui.out,
            &Outdated {
                host: vec![host],
                tools: vec![tool.clone()],
                release: Some("26.11pre2".into()),
            },
        );
        assert_eq!(
            out.text(),
            "  ↑ libxml2-devel  2.12.9-1.fc45 → 2.13.1-1.fc45\n\
             \x20 ↑ ripgrep        14.1.1 → 15.0.0                nixpkgs\n\
             \x20 2 packages have newer builds · nixpkgs 26.11pre2 · nx upgrade moves them\n"
        );
        let out = SharedBuf::default();
        let mut ui = Ui::plain(out.clone(), SharedBuf::default());
        render(&mut ui.out, &Outdated::default());
        assert_eq!(out.text(), "  ✓ everything is up to date\n");
        let json = to_json(&Outdated {
            tools: vec![tool],
            release: Some("26.11pre2".into()),
            ..Outdated::default()
        });
        assert_eq!(json["tools"][0]["from"], "14.1.1");
        assert_eq!(json["nixpkgs"], "26.11pre2");
    }
}
