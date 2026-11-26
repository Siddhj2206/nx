//! `nx try <package> [-- command args…]`: runs a nixpkgs tool without
//! installing it. The package is evaluated at the pinned release (or the
//! channel's current one), realised through the daemon and run from the
//! store: no generation, no manifest change, nothing on `PATH`. Nix
//! collects it when nothing else roots it. A host-tier package can't be
//! tried: it needs a merge over `/usr`.

use std::os::unix::process::CommandExt;

use anyhow::Result;
use nx_core::{CliTools, Generation, Journal, LockedTool, Manifest};
use nx_nix::Nix;

use crate::host::{self, Machine};
use crate::route::{self, Forced, Found, Route};
use crate::tool::{self, Tier};
use crate::ui::{Problem, Ui};

pub fn run(ui: &mut Ui, machine: &Machine, spec: &str, command: &[String]) -> Result<()> {
    let nix = nx_nix::System;
    let http = nx_rpm::Ureq::new();
    let state = host::state();
    let current = host::readable(ui, &state)?;
    let (locked, main) = resolve(ui, machine, &http, &nix, current.as_ref(), spec)?;
    let Some(package) = locked.packages.first() else {
        anyhow::bail!("{spec} evaluated to nothing");
    };
    let bins: Vec<nx_core::Bin> = package
        .paths()
        .flat_map(|out| tool::commands(&nix, out))
        .collect();
    // `-- --version` is arguments for the main program, not a command.
    let (wanted, args) = match command.split_first() {
        Some((cmd, args)) if !cmd.starts_with('-') => (cmd.clone(), args),
        _ => (default_command(package, &main, &bins), command),
    };
    let Some(bin) = bins.iter().find(|b| b.name == wanted) else {
        let names: Vec<&str> = bins.iter().map(|b| b.name.as_str()).collect();
        let mut p = Problem::new(format!("{} has no command {wanted}", package.attr));
        if !names.is_empty() {
            p = p.reason(format!("it has {}", names.join(", "))).fix(
                "Run one of them",
                format!("nx try {spec} -- {} …", names[0]),
            );
        }
        return Err(p.into());
    };
    ui.clear_status();
    let err = std::process::Command::new(nix.on_disk(&bin.path))
        .arg0(&bin.name)
        .args(args)
        .exec();
    Err(anyhow::Error::new(err).context(format!("running {}", bin.path)))
}

/// The tool tier `spec` alone would be, realised, and the catalog's main
/// program for it.
fn resolve(
    ui: &mut Ui,
    machine: &Machine,
    http: &dyn nx_nix::Http,
    nix: &dyn Nix,
    current: Option<&Generation>,
    spec: &str,
) -> Result<(LockedTool, String)> {
    if route::host_only(spec) {
        return Err(Problem::new(format!(
            "nx try runs nixpkgs tools, and {spec} can only be an RPM"
        ))
        .reason("a Fedora package needs a merge over /usr: nx add installs it")
        .fix("Add it", format!("nx add {spec}"))
        .into());
    }
    if !nix.available() {
        return Err(Problem::new("nx try needs Nix in the image")
            .reason(format!("{} is missing", nx_nix::STORE))
            .into());
    }
    let pinned = current.and_then(|g| g.lock.tool.as_ref());
    let cache = host::cache_dir_for(&host::state())?.join("nix");
    let mut tier = Tier::open(ui, http, cache, pinned, false)?;
    let routing = current
        .map(|g| g.manifest.routing.clone())
        .unwrap_or_default();
    let toolchains = route::toolchains(&routing);
    let catalog = tier.catalog(ui, http)?;
    let main = catalog
        .find(spec)
        .map(|p| p.main_program.clone())
        .unwrap_or_default();
    let found = Found {
        nix: catalog
            .find(spec)
            .map(|p| route::Nixpkg::new(p, &toolchains)),
        similar: catalog.similar(spec, 3),
        ..Found::default()
    };
    let attr = match route::decide(spec, Some(Forced::Tool), CliTools::Nix, &found) {
        Route::Tool { attr, .. } => attr,
        Route::Refuse(why) => {
            let mut p = Problem::new(format!("can't try {spec}")).reason(why);
            if found.nix.is_none() {
                p = p.reason("a Fedora package needs a merge over /usr: nx add installs it");
            }
            return Err(p.fix("Look for it", format!("nx search {spec}")).into());
        }
        Route::Host(why) => {
            return Err(Problem::new(format!("can't try {spec}: {why}")).into());
        }
    };
    let mut manifest = Manifest::default();
    manifest.add_tool(&[attr]);
    let system = tool::system(&machine.arch);
    let locked = tier.resolve(ui, nix, &manifest, pinned, &system)?;
    let plan = tier.plan(http, nix, &locked)?;
    tier.realise(ui, nix, &Journal::system("nx"), &locked, &plan, &system)?;
    Ok((locked, main))
}

/// What runs when no command is given: the package's main program, else
/// its only command, else one named like it.
fn default_command(package: &nx_core::ToolPackage, main: &str, bins: &[nx_core::Bin]) -> String {
    if !main.is_empty() {
        return main.to_owned();
    }
    if let [only] = bins {
        return only.name.clone();
    }
    let pname = package
        .name
        .strip_suffix(&format!("-{}", package.version))
        .unwrap_or(&package.name);
    bins.iter()
        .find(|b| b.name == package.attr || b.name == pname)
        .map_or_else(|| pname.to_owned(), |b| b.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nx_core::{Bin, ToolPackage};

    fn bin(name: &str) -> Bin {
        Bin {
            name: name.into(),
            path: format!("/nix/store/x/bin/{name}"),
        }
    }

    fn package(attr: &str, name: &str) -> ToolPackage {
        ToolPackage {
            attr: attr.into(),
            name: name.into(),
            version: "1.0".into(),
            drv: String::new(),
            outputs: Vec::new(),
            bins: Vec::new(),
        }
    }

    #[test]
    fn runs_the_only_command_or_the_one_named_like_the_package() {
        let rg = package("ripgrep", "ripgrep-1.0");
        assert_eq!(default_command(&rg, "", &[bin("rg")]), "rg");
        let node = package("nodejs", "nodejs-1.0");
        assert_eq!(
            default_command(&node, "node", &[bin("node"), bin("npm")]),
            "node"
        );
        let jq = package("jq", "jq-1.0");
        assert_eq!(
            default_command(&jq, "", &[bin("jq"), bin("jq-helper")]),
            "jq"
        );
        let nameless = package("python3Packages.black", "black-1.0");
        assert_eq!(
            default_command(&nameless, "", &[bin("black"), bin("blackd")]),
            "black"
        );
    }
}
