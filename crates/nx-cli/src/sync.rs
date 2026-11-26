//! `nx sync`: gives every deployed image (booted, staged, rollback) a
//! generation that matches the manifest (design invariants 5 and 6).
//!
//! An update staged by `bootc upgrade` is re-resolved before the reboot, so
//! the host tier is waiting when it boots; the rollback image keeps one so
//! `bootc rollback` finds its host tier. Only the booted image's generation
//! is made live. The others are built from the image's own tree under
//! `/sysroot`, which is readable without root.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use nx_core::select;
use nx_core::{Deployment, Fallback, Generation};
use nx_nix::Nix;
use nx_rpm::Refresh;

use crate::host::{self, Machine, Role};
use crate::session::{Session, Unresolvable};
use crate::ui::{self, Problem, Ui};

/// Which matching generations `nx sync` builds again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rebuild {
    /// Those an nx older than [`select::REBUILD_BEFORE`] built.
    Outdated,
    /// Every deployed image's (`nx sync --rebuild`).
    All,
}

/// `nx sync [--refresh] [--rebuild]`. The refresh timer's run also collects
/// `nix`'s store.
pub fn run(
    ui: &mut Ui,
    machine: &Machine,
    nix: &dyn Nix,
    refresh: Refresh,
    rebuild: Rebuild,
) -> Result<()> {
    if refresh != Refresh::IfMissing {
        // The refresh timer: fill the cache first, so what follows (and the
        // next `nx add`) answers from it.
        let current = Generation::current(&host::state()).ok().flatten();
        let manifest = current
            .as_ref()
            .map(|g| g.manifest.clone())
            .unwrap_or_default();
        let universe = host::load(ui, machine, refresh, &manifest)?;
        // For `nx add`'s completion, which can't load the repos.
        if let Err(e) = host::cache_dir_for(&host::state())
            .and_then(|cache| crate::complete::write_names(&cache, &universe.names()))
        {
            ui.warn_error("nx add completes no RPM names until the next refresh", &e);
        }
        // The tool tier's next release, ahead of the commands that need it.
        if nix.available() && !manifest.tool.packages.is_empty() {
            let pinned = current.as_ref().and_then(|g| g.lock.tool.as_ref());
            let fetched = host::cache_dir_for(&host::state()).and_then(|cache| {
                crate::tool::prefetch(ui, &nx_rpm::Ureq::new(), nix, &cache.join("nix"), pinned)
            });
            if let Err(e) = fetched {
                ui.warn_error("the next nixpkgs release isn't fetched ahead", &e);
            }
        }
    }
    let state = host::state();
    if let Some(current) = Generation::current(&state).ok().flatten() {
        let missing = missing_chroots(ui, machine, &current.manifest, &nx_rpm::Ureq::new());
        select::record_missing_chroots(&state, &missing);
    }
    let done = deployed(ui, machine, &state, refresh, rebuild)?;
    for &(role, number) in &done.built {
        let mut line = if role == Role::Booted {
            "the booted image's host tier is live".to_owned()
        } else {
            format!("{} has its host tier", role.image())
        };
        if ui.verbose() {
            line.push_str(&format!(" · generation {number}"));
        }
        ui.done(line);
    }
    if !done.unbuilt.is_empty() {
        return Err(done.failed().unwrap_or_default().into());
    }
    // Generations nothing deployed needs any more (an image that is gone,
    // older staged ones). Only after every image has its own: a failure
    // above returned already; an image whose rebuild failed still has its
    // generation. The refresh timer collects the Nix store too.
    let nix = (refresh != Refresh::IfMissing).then_some(nix);
    let removed = crate::gc::collect(ui, machine, nix)?;
    if let Some(problem) = done.failed() {
        return Err(problem.into());
    }
    if done.built.is_empty() && removed == 0 {
        ui.done("every deployed image has a host tier that matches the manifest");
    }
    Ok(())
}

/// What a deployed image needs: its role and the deployment. Only the
/// booted image's generation is made live.
fn wanted(machine: &Machine) -> Vec<(Role, Deployment)> {
    let Some(deployments) = machine.deployments() else {
        return Vec::new();
    };
    let mut out: Vec<(Role, Deployment)> = Vec::new();
    for (role, d) in [
        (Role::Booted, deployments.booted()),
        (Role::Staged, deployments.staged()),
        (Role::Rollback, deployments.rollback()),
    ] {
        let Some(d) = d else { continue };
        // A digest shared by two deployments needs one generation.
        if d.image_digest.is_some()
            && !out
                .iter()
                .any(|(_, other)| other.image_digest == d.image_digest)
        {
            out.push((role, d.clone()));
        }
    }
    out
}

/// The added COPRs with no builds yet for a staged or rollback image on
/// another Fedora release than the booted one, by digest, as
/// [`select::missing_chroots`] records them. Packages from them would be
/// left out after the reboot; the user hears now.
fn missing_chroots(
    ui: &mut Ui,
    machine: &Machine,
    manifest: &nx_core::Manifest,
    http: &dyn nx_rpm::Http,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if !manifest.repos.iter().any(|r| r.name.starts_with("copr:")) {
        return out;
    }
    let booted = machine.vars().releasever;
    for (role, d) in wanted(machine) {
        let Some(digest) = d.image_digest.clone() else {
            continue;
        };
        let Ok(target) = machine.targeting(&d) else {
            continue;
        };
        let vars = target.vars();
        if role == Role::Booted || vars.releasever == booted {
            continue;
        }
        let missing = crate::repo::missing_chroots(http, manifest, &vars);
        if missing.is_empty() {
            continue;
        }
        ui.warn(format_args!(
            "{} moves to Fedora {}, which {} {} no builds for yet: what nx adds from {} is left out",
            role.image(),
            vars.releasever,
            missing.join(", "),
            ui::agree(missing.len(), "has", "have"),
            ui::agree(missing.len(), "it", "them"),
        ));
        out.insert(digest, format!("{} {}", vars.releasever, missing.join(" ")));
    }
    out
}

/// What [`deployed`] did.
#[derive(Debug, Default)]
pub struct Deployed {
    /// Generations built: for which image, and its number.
    pub built: Vec<(Role, u32)>,
    /// Images still without a host tier: which image, and why. The caller
    /// reports them, once.
    pub unbuilt: Vec<Problem>,
    /// Images that keep a generation that was to be rebuilt, because the
    /// rebuild failed: which image, which generation, and why.
    pub not_rebuilt: Vec<Problem>,
}

impl Deployed {
    /// Every image that failed, as one problem.
    pub fn failed(&self) -> Option<Problem> {
        let all: Vec<&Problem> = self.unbuilt.iter().chain(&self.not_rebuilt).collect();
        match all.as_slice() {
            [] => None,
            [one] => Some((*one).clone()),
            many => Some(
                Problem::new(format!(
                    "{} deployed images have no up-to-date host tier",
                    many.len()
                ))
                .reasons(many.iter().map(|p| match p.reasons.first() {
                    Some(why) => format!("{}: {why}", p.headline),
                    None => p.headline.clone(),
                }))
                .fix("Try again", "nx sync"),
            ),
        }
    }
}

/// Why building for an image failed, under `headline`.
fn image_problem(headline: String, e: &anyhow::Error) -> Problem {
    let why = Problem::from_error(e);
    let mut p = Problem::new(headline)
        .reason(why.headline)
        .reasons(why.reasons)
        .more(why.more);
    p.fixes = why.fixes;
    p.fix("Try again", "nx sync")
}

/// Builds a generation for each deployed image that lacks one for the
/// current manifest, or whose one an nx older than
/// [`select::REBUILD_BEFORE`] built (every one with `rebuild`). Every image
/// is tried: one that fails is in [`Deployed::unbuilt`], not an error; one
/// that fails to rebuild keeps the generation it has and is in
/// [`Deployed::not_rebuilt`]. Both are recorded for `nx status`.
pub fn deployed(
    ui: &mut Ui,
    machine: &Machine,
    state: &nx_core::State,
    refresh: Refresh,
    rebuild: Rebuild,
) -> Result<Deployed> {
    let current = match Generation::current(state) {
        Ok(Some(g)) => g,
        // Nothing added yet: nothing to carry across images.
        Ok(None) => return Ok(Deployed::default()),
        Err(e) => return Err(anyhow::Error::new(e).context("reading the current generation")),
    };
    let mut out = Deployed::default();
    let (mut failures, mut rebuild_failures) = (BTreeMap::new(), BTreeMap::new());
    for (role, d) in wanted(machine) {
        let Some(digest) = d.image_digest.as_deref() else {
            continue;
        };
        let replacing = match fit(state, digest, &current, refresh, rebuild)? {
            Fit::Matches => continue,
            Fit::Unbuilt => None,
            Fit::Outdated { number, reason } => {
                ui.step(format_args!(
                    "rebuilding generation {number} for the {role} image: {reason}"
                ));
                Some(number)
            }
        };
        let e = match build(ui, machine, role, &d, refresh, replacing) {
            Ok(Some(number)) => {
                out.built.push((role, number));
                continue;
            }
            Ok(None) => continue,
            Err(e) => e,
        };
        let image = format!("the {role} image ({})", crate::ui::short_digest(digest));
        match replacing {
            // The image still has a host tier, only one to be replaced.
            Some(number) => {
                out.not_rebuilt.push(image_problem(
                    format!("{image} keeps generation {number}, which nx meant to rebuild"),
                    &e,
                ));
                rebuild_failures.insert(
                    digest.to_owned(),
                    format!("keeps generation {number}: {}", first_line(&e)),
                );
            }
            None => {
                out.unbuilt
                    .push(image_problem(format!("no host tier for {image}"), &e));
                failures.insert(digest.to_owned(), first_line(&e));
            }
        }
    }
    // Only this run's failures stand: an image that now has a host tier, or
    // is no longer deployed, drops out.
    select::record_failures(state, &failures);
    select::record_rebuild_failures(state, &rebuild_failures);
    Ok(out)
}

/// How an image's newest generation fits the manifest, as `nx sync` sees it.
#[derive(Debug, PartialEq, Eq)]
enum Fit {
    /// Built from the manifest `current` has, by an nx at or above the floor.
    Matches,
    /// None, an empty placeholder, or one built from another manifest: a
    /// generation is to be built.
    Unbuilt,
    /// Built from the manifest, but to be built again; `reason` says why
    /// (an nx older than the floor built it, or `--rebuild`).
    Outdated { number: u32, reason: String },
}

/// How the newest generation for `digest` fits the manifest `current` has.
/// One that left packages out is tried again only when the metadata is
/// being refreshed: that is when they might resolve.
fn fit(
    state: &nx_core::State,
    digest: &str,
    current: &Generation,
    refresh: Refresh,
    rebuild: Rebuild,
) -> Result<Fit> {
    let Some(n) = select::newest_for(state, digest)? else {
        return Ok(Fit::Unbuilt);
    };
    // The empty generation `nx select` made at boot is a placeholder, not a
    // host tier.
    let lock = select::read_lock(state, n)?;
    if lock.pending
        || (!lock.skipped.is_empty() && matches!(refresh, Refresh::IfStale | Refresh::Always))
    {
        return Ok(Fit::Unbuilt);
    }
    if n != current.number {
        let g = Generation::read(state, n).with_context(|| format!("reading generation {n}"))?;
        if g.manifest != current.manifest
            || !crate::tool::same(g.lock.tool.as_ref(), current.lock.tool.as_ref())
        {
            return Ok(Fit::Unbuilt);
        }
    }
    let reason = if rebuild == Rebuild::All {
        "asked to".to_owned()
    } else if lock.built_before(select::REBUILD_BEFORE) {
        let builder = lock.builder.as_deref().unwrap_or("1.0");
        format!(
            "nx {builder} built it, older than {}",
            select::REBUILD_BEFORE
        )
    } else {
        return Ok(Fit::Matches);
    };
    Ok(Fit::Outdated { number: n, reason })
}

fn build(
    ui: &mut Ui,
    machine: &Machine,
    role: Role,
    d: &Deployment,
    refresh: Refresh,
    replacing: Option<u32>,
) -> Result<Option<u32>> {
    let digest = d.image_digest.as_deref().unwrap_or_default();
    let version = d.version.as_deref().unwrap_or("unknown version");
    ui.step(format_args!(
        "resolving the host tier for the {role} image {version} ({})",
        crate::ui::short_digest(digest)
    ));
    let booted = role == Role::Booted;
    let target;
    let machine = if booted {
        machine
    } else {
        target = machine.targeting(d)?;
        &target
    };
    let mut session = Session::open(ui, machine, refresh, false, |_| Ok(()))?;
    let was_current = session.current().map(|g| g.number);
    let manifest = session.manifest().clone();
    let (resolved, skipped) = resolve_what_fits(ui, &mut session, &manifest.host.packages)?;
    if !skipped.is_empty() {
        // A repeat of the last attempt (the refresh timer, with the same
        // repos still lacking them) would only add a generation like it.
        // A rebuild replaces it whatever it holds.
        if replacing.is_none()
            && let Some(n) = select::newest_for(session.state(), digest)?
            && same_as(
                session.state(),
                n,
                &manifest,
                &resolved.all,
                &skipped,
                session.tool(),
            )?
            && (!booted || session.state().current_number()? == Some(n))
        {
            ui.step(format_args!(
                "still nothing for {}; generation {n} stays",
                skipped.join(", ")
            ));
            return Ok(None);
        }
        session.leave_out(skipped);
    }
    let built = session.build(ui, &resolved.all)?;
    let number = built.generation.number;
    if booted {
        // The booted image had none (it was updated without nx noticing, or
        // the boot fell back to an older generation): this one replaces it.
        // The lock is gone by now, so a change made meanwhile (an `nx add`
        // that made its own generation current) wins: this one stays built
        // and the next sync sees the manifest differ.
        let state = host::state();
        if state.current_number()? != was_current {
            ui.warn(format_args!(
                "generation {number} is built, but the current generation changed meanwhile; not replacing it"
            ));
            return Ok(None);
        }
        crate::live::activate(ui, &state, number)?;
    }
    Ok(Some(number))
}

/// Resolves the manifest; if it won't resolve as a whole, resolves alone
/// each package the solver's problems involve and leaves out the ones that
/// fail, with a warning. Better that than no host tier for an image: the
/// others still come up. If no single package is at fault (two conflict),
/// the original error stands.
fn resolve_what_fits(
    ui: &mut Ui,
    session: &mut Session,
    specs: &[String],
) -> Result<(crate::session::Resolved, Vec<String>)> {
    let whole = match session.resolve(ui, specs) {
        Ok(resolved) => return Ok((resolved, Vec::new())),
        Err(e) => e,
    };
    let mut skipped: Vec<String> = Vec::new();
    let mut failure = whole;
    // Each round leaves out at least one package, or stops: a package that
    // matches nothing can hide the problems of the others until it is out.
    let resolved = loop {
        let involved = match failure.downcast_ref::<Unresolvable>() {
            // Only a problem with the packages themselves: not the network's.
            None => return Err(failure),
            Some(u) => u.involved.clone(),
        };
        let kept: Vec<String> = specs
            .iter()
            .filter(|s| !skipped.contains(s))
            .cloned()
            .collect();
        let before = skipped.len();
        for spec in suspects(&kept, &involved) {
            match session.resolve(ui, std::slice::from_ref(spec)) {
                Ok(_) => {}
                Err(e) if e.downcast_ref::<Unresolvable>().is_none() => return Err(e),
                Err(e) => {
                    ui.warn(format_args!("leaving out {spec}: {}", first_line(&e)));
                    skipped.push(spec.clone());
                }
            }
        }
        let kept: Vec<String> = kept.into_iter().filter(|s| !skipped.contains(s)).collect();
        // No one package to blame (two conflict), or none left.
        if skipped.len() == before || kept.is_empty() {
            return Err(failure);
        }
        match session.resolve(ui, &kept) {
            Ok(resolved) => break resolved,
            Err(e) => failure = e,
        }
    };
    session.journal().fallback(
        Fallback::PartialResolve,
        &format!(
            "the manifest didn't resolve as a whole; leaving out {}",
            skipped.join(", ")
        ),
    );
    Ok((resolved, skipped))
}

/// The specs to try alone after the whole manifest failed: the ones the
/// problems involve, or every one when the problems name none.
fn suspects<'a>(specs: &'a [String], involved: &[String]) -> Vec<&'a String> {
    let named: Vec<&String> = specs.iter().filter(|s| involved.contains(s)).collect();
    if named.is_empty() {
        specs.iter().collect()
    } else {
        named
    }
}

/// What `nx status` and `nx notify` say about a failure: its headline.
fn first_line(e: &anyhow::Error) -> String {
    Problem::from_error(e).headline
}

/// Whether generation `n` is what building now would make: the same
/// manifest, packages and left-out ones.
fn same_as(
    state: &nx_core::State,
    n: u32,
    manifest: &nx_core::Manifest,
    all: &[nx_rpm::Planned],
    skipped: &[String],
    tool: Option<&nx_core::LockedTool>,
) -> Result<bool> {
    let lock = select::read_lock(state, n)?;
    let have: std::collections::BTreeSet<&str> =
        lock.host.iter().map(|p| p.nevra.as_str()).collect();
    let want: std::collections::BTreeSet<String> = all.iter().map(|p| p.package.nevra()).collect();
    // A manifest change that resolves to the same packages (a repo, a
    // scriptlet allowance) still makes a generation.
    let g = Generation::read(state, n)?;
    Ok(g.manifest == *manifest
        && crate::tool::same(g.lock.tool.as_ref(), tool)
        && lock.skipped == skipped
        && have.len() == want.len()
        && want.iter().all(|nevra| have.contains(nevra.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_involved_specs_are_tried_alone() {
        let specs: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(suspects(&specs, &["b".into()]), [&specs[1]]);
        // The problems name none of them: every one is a suspect.
        assert_eq!(suspects(&specs, &[]).len(), 3);
        assert_eq!(suspects(&specs, &["zzz".into()]).len(), 3);
    }
    use nx_core::Deployments;

    const STATUS: &str = include_str!("../../nx-core/tests/fixtures/rpm-ostree-status.json");

    #[test]
    fn every_deployed_image_is_wanted_once() -> Result<()> {
        let root = std::env::temp_dir().join(format!("nx-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("usr/lib"))?;
        std::fs::create_dir_all(root.join("run"))?;
        std::fs::write(root.join("run/ostree-booted"), "")?;
        std::fs::write(
            root.join("usr/lib/os-release"),
            "ID=fedora\nVERSION_ID=45\n",
        )?;
        let machine = Machine::read(&root, &Deployments::from_json(STATUS)?)?;
        let roles: Vec<Role> = wanted(&machine).iter().map(|(role, _)| *role).collect();
        assert_eq!(roles, [Role::Booted, Role::Rollback]);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn an_old_builders_generation_is_rebuilt() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-sync-builder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = nx_core::State::new(&dir);
        let mut lock = nx_core::Lock::new(Some("sha256:new".into()), "45", "x86_64");
        let current = Generation {
            number: 3,
            dir: Default::default(),
            manifest: nx_core::Manifest::default(),
            lock: lock.clone(),
            activation: Default::default(),
        };
        let write = |lock: &nx_core::Lock| -> Result<()> {
            let gen_dir = dir.join("generations/3");
            std::fs::create_dir_all(&gen_dir)?;
            std::fs::write(gen_dir.join("lock.toml"), lock.to_toml()?)?;
            Ok(())
        };
        let fit = |rebuild| fit(&state, "sha256:new", &current, Refresh::IfMissing, rebuild);
        write(&lock)?;
        assert_eq!(fit(Rebuild::Outdated)?, Fit::Matches);
        let outdated = |reason: &str| Fit::Outdated {
            number: 3,
            reason: reason.to_owned(),
        };
        assert_eq!(fit(Rebuild::All)?, outdated("asked to"));
        // The bootc hook ran 1.0.0's nx sync for an image that ships 1.0.1.
        lock.builder = Some("1.0.0".into());
        write(&lock)?;
        assert_eq!(
            fit(Rebuild::Outdated)?,
            outdated("nx 1.0.0 built it, older than 1.0.1")
        );
        // nx 1.0 didn't say.
        lock.builder = None;
        write(&lock)?;
        assert_eq!(
            fit(Rebuild::Outdated)?,
            outdated("nx 1.0 built it, older than 1.0.1")
        );
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn a_boot_placeholder_is_not_a_host_tier() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("nx-sync-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state = nx_core::State::new(&dir);
        let mut lock = nx_core::Lock::new(Some("sha256:new".into()), "45", "x86_64");
        let write = |n: u32, lock: &nx_core::Lock| -> Result<()> {
            let gen_dir = dir.join(format!("generations/{n}"));
            std::fs::create_dir_all(&gen_dir)?;
            std::fs::write(gen_dir.join("lock.toml"), lock.to_toml()?)?;
            Ok(())
        };
        let current = Generation {
            number: 2,
            dir: Default::default(),
            manifest: nx_core::Manifest::default(),
            lock: lock.clone(),
            activation: Default::default(),
        };
        lock.pending = true;
        write(2, &lock)?;
        // `nx select` made generation 2 current for the booted image, but it
        // is empty: sync must still resolve for the image.
        let fit = |refresh| fit(&state, "sha256:new", &current, refresh, Rebuild::Outdated);
        assert_eq!(fit(Refresh::IfMissing)?, Fit::Unbuilt);
        lock.pending = false;
        write(2, &lock)?;
        assert_eq!(fit(Refresh::IfMissing)?, Fit::Matches);
        // One that left a package out is retried when the metadata refreshes,
        // not on every sync.
        lock.skipped = vec!["copr-thing".into()];
        write(2, &lock)?;
        assert_eq!(fit(Refresh::IfMissing)?, Fit::Matches);
        assert_eq!(fit(Refresh::Always)?, Fit::Unbuilt);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
