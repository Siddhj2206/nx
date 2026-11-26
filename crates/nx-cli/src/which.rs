//! `nx which <command>`: the packages that would give you a command, from
//! either tier: an RPM with the file in a bin directory (`primary.xml`
//! lists those), a nixpkgs package whose `mainProgram` it is. Laid out like
//! `nx search`. `nx why` answers for a command you already have.

use nx_nix::Catalog;
use nx_rpm::{Package, Universe};

use crate::search::{self, Added};
use crate::ui::{self, Ui};

/// Where an RPM puts a command. Fedora 42 and later merge `/usr/sbin`
/// into `/usr/bin`, but packages still name both.
const BIN_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];

pub fn run(
    ui: &mut Ui,
    universe: &Universe,
    catalog: Option<&Catalog>,
    added: &Added,
    command: &str,
    json: bool,
) -> anyhow::Result<()> {
    if command.contains('/') {
        return Err(
            ui::Problem::new(format!("{command} is a path, not a command"))
                .fix("Ask who owns it", format!("nx why {command}"))
                .into(),
        );
    }
    let rpms = rpm_providers(universe, command)?;
    let nix = catalog.map(|c| c.providing(command)).unwrap_or_default();
    let hits = search::merge(command, &rpms, &nix, added);
    if json {
        ui.out.json(&search::to_json(&hits));
    } else if hits.is_empty() {
        let line = ui
            .out
            .style
            .dim(&format!("No package has {command} · nx search {command}"));
        ui.out.line(line);
    } else {
        search::render(&mut ui.out, &hits, ui::width());
    }
    Ok(())
}

/// The RPMs with `command` in a bin directory, each name once.
fn rpm_providers(universe: &Universe, command: &str) -> anyhow::Result<Vec<Package>> {
    let mut found: Vec<Package> = Vec::new();
    for dir in BIN_DIRS {
        for p in universe.providers(&format!("{dir}/{command}"))? {
            if !found.iter().any(|f| f.name == p.name) {
                found.push(p);
            }
        }
    }
    Ok(found)
}
