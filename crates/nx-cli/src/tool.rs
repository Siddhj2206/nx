//! The tool tier as the commands drive it (design, *Tool tier*): the
//! pinned nixpkgs release and its catalog, store paths by evaluation
//! (ADR-0009), the plan from the binary caches, realising through the
//! daemon, which commands a generation exposes, its shim and GC roots.

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use nx_core::{
    Bin, Fallback, Generation, Journal, LockedTool, Manifest, State, ToolOutput, ToolPackage,
};
use nx_nix::eval::{self, Evaluated};
use nx_nix::log::Note;
use nx_nix::narinfo::{self, Caches, Sum};
use nx_nix::{Catalog, Http, Nix, Release};

use crate::host;
use crate::ui::{self, Problem, Ui};

/// Whether the image has Nix: without `/nix/store` the tool tier is off.
/// Nix's name for the platform: `x86_64-linux`.
pub fn system(arch: &str) -> String {
    format!("{arch}-linux")
}

/// The release a lock is pinned to.
pub fn pinned(tool: &LockedTool) -> Release {
    Release {
        rev: tool.rev.clone(),
        name: tool.release.clone(),
        url: tool.url.clone(),
    }
}

/// The release, the catalog (loaded when first needed) and the means to
/// evaluate and realise.
pub struct Tier {
    /// Where the catalog is kept.
    cache: PathBuf,
    pub release: Release,
    catalog: Option<Catalog>,
}

impl Tier {
    /// The tool tier at `pinned`'s release, or at the channel's current one
    /// when nothing is pinned yet or `latest` asks to move the pin. The
    /// catalog is kept under `cache`.
    pub fn open(
        ui: &mut Ui,
        http: &dyn Http,
        cache: PathBuf,
        pinned_to: Option<&LockedTool>,
        latest: bool,
    ) -> Result<Self> {
        let release = match pinned_to {
            Some(t) if !latest && !t.rev.is_empty() => pinned(t),
            _ => {
                ui.step("asking the nixpkgs channel for its current release");
                nx_nix::channel::latest(http).context("finding the current nixpkgs release")?
            }
        };
        Ok(Self {
            cache,
            release,
            catalog: None,
        })
    }

    /// The release's package list, built once per release.
    pub fn catalog(&mut self, ui: &mut Ui, http: &dyn Http) -> Result<&Catalog> {
        if self.catalog.is_none() {
            let version = self.release.version().to_owned();
            let err = &mut ui.err;
            let catalog = Catalog::ensure(http, &self.cache, &self.release, &mut || {
                err.fetched(&format!("nixpkgs {version} package list"), "");
            })
            .context("loading the nixpkgs package list")?;
            self.catalog = Some(catalog);
        }
        self.catalog
            .as_ref()
            .context("the nixpkgs package list didn't load")
    }

    /// The tool tier `manifest` asks for at this release. A package
    /// `previous` locked at the same release is kept as it is; the others
    /// are evaluated, all in one `nix eval`.
    pub fn resolve(
        &self,
        ui: &mut Ui,
        nix: &dyn Nix,
        manifest: &Manifest,
        previous: Option<&LockedTool>,
        system: &str,
    ) -> Result<LockedTool> {
        self.resolve_holding(ui, nix, manifest, previous, None, system)
            .map(|(locked, _)| locked)
    }

    /// [`Tier::resolve`] for an upgrade: a package this release no longer
    /// has (or refuses) keeps its build from `held` instead of failing the
    /// whole upgrade. Returns the attributes kept that way.
    pub fn resolve_holding(
        &self,
        ui: &mut Ui,
        nix: &dyn Nix,
        manifest: &Manifest,
        previous: Option<&LockedTool>,
        held: Option<&LockedTool>,
        system: &str,
    ) -> Result<(LockedTool, Vec<String>)> {
        let same_pin = previous.filter(|p| p.rev == self.release.rev);
        let kept = |attr: &str| same_pin.and_then(|p| p.package(attr));
        let new: Vec<String> = manifest
            .tool
            .packages
            .iter()
            .filter(|a| kept(a).is_none())
            .cloned()
            .collect();
        let evaluated = self.evaluate(ui, nix, &new, system)?;
        let (packages, holding) = lock(
            manifest,
            &evaluated,
            &|attr| kept(attr),
            held,
            self.release.version(),
        )?;
        let locked = LockedTool {
            rev: self.release.rev.clone(),
            release: self.release.name.clone(),
            url: self.release.url.clone(),
            packages,
        };
        Ok((locked, holding))
    }

    fn evaluate(
        &self,
        ui: &mut Ui,
        nix: &dyn Nix,
        attrs: &[String],
        system: &str,
    ) -> Result<BTreeMap<String, Evaluated>> {
        if attrs.is_empty() {
            return Ok(BTreeMap::new());
        }
        ui.step(format_args!(
            "evaluating {} at nixpkgs {}",
            attrs.join(", "),
            self.release.version()
        ));
        let source = source_of(nix, &self.cache, &self.release);
        eval::evaluate(nix, &source, system, attrs).context("evaluating nixpkgs")
    }

    /// What realising `tool` takes: the closure of what isn't in the store
    /// yet, from cache.nixos.org.
    pub fn plan(&self, http: &dyn Http, nix: &dyn Nix, tool: &LockedTool) -> Result<Plan> {
        let roots: Vec<String> = tool
            .packages
            .iter()
            .flat_map(ToolPackage::paths)
            .filter(|p| !nix.has(p))
            .map(str::to_owned)
            .collect();
        if roots.is_empty() {
            return Ok(Plan::default());
        }
        let lookup = Caches {
            http,
            urls: vec![nx_nix::CACHE.to_owned()],
        };
        // The walk runs on several threads; `Nix` isn't `Sync`, its root is.
        let root = nix.root().to_owned();
        let closure = narinfo::closure(&lookup, &roots, &|p| {
            root.join(p.trim_start_matches('/')).exists()
        })
        .context("reading the binary cache")?;
        Ok(plan_from(tool, &closure, &|p| nix.has(p)))
    }

    /// Realises what `plan` lists through the daemon, drawing each fetch
    /// and build. A derivation the store no longer has (collected since it
    /// was evaluated) is evaluated again first.
    pub fn realise(
        &self,
        ui: &mut Ui,
        nix: &dyn Nix,
        journal: &Journal,
        tool: &LockedTool,
        plan: &Plan,
        system: &str,
    ) -> Result<()> {
        if plan.is_empty() {
            return Ok(());
        }
        let lost: Vec<String> = tool
            .packages
            .iter()
            .filter(|p| plan.build.contains(&p.attr) && !nix.has(&p.drv))
            .map(|p| p.attr.clone())
            .collect();
        self.evaluate(ui, nix, &lost, system)?;
        if plan.sum.paths > plan.sum.unbuilt {
            ui.step(format_args!(
                "fetching {} from the Nix caches · {} ({} unpacked)",
                ui::plural(plan.sum.paths - plan.sum.unbuilt, "store path"),
                ui::size(plan.sum.download),
                ui::size(plan.sum.unpacked)
            ));
        }
        if !plan.build.is_empty() {
            ui.step(format_args!(
                "building {}: no binary cache has it",
                plan.build.join(", ")
            ));
        }
        let realised = nx_nix::nix::realise(nix, &plan.installables, &mut |note| {
            draw(ui, note);
        });
        if !plan.build.is_empty() {
            journal.fallback(
                Fallback::LocalBuild,
                &format!(
                    "{} {} from its derivation at nixpkgs {}: no binary cache has it",
                    if realised.is_ok() {
                        "built"
                    } else {
                        "failed to build"
                    },
                    plan.build.join(", "),
                    tool.rev
                ),
            );
        }
        realised.with_context(|| realise_failed(&plan.build))
    }
}

/// The manifest's tool packages at a release: one `kept` from the same pin
/// as it was, the rest from `evaluated`. One the release lacks or refuses
/// takes its build from `held` when there is one (returned by attribute),
/// and is a problem otherwise.
fn lock<'a>(
    manifest: &Manifest,
    evaluated: &BTreeMap<String, Evaluated>,
    kept: &dyn Fn(&str) -> Option<&'a ToolPackage>,
    held: Option<&LockedTool>,
    version: &str,
) -> Result<(Vec<ToolPackage>, Vec<String>)> {
    let mut packages = Vec::new();
    let mut problems = Vec::new();
    let mut failed = Vec::new();
    let mut holding = Vec::new();
    for attr in &manifest.tool.packages {
        if let Some(p) = kept(attr) {
            packages.push(p.clone());
            continue;
        }
        let found = matches!(evaluated.get(attr), Some(Evaluated::Found { .. }));
        if let Some(p) = held.and_then(|h| h.package(attr)).filter(|_| !found) {
            packages.push(p.clone());
            holding.push(attr.clone());
            continue;
        }
        match evaluated.get(attr) {
            Some(Evaluated::Found {
                name,
                version,
                drv,
                outputs,
            }) => packages.push(ToolPackage {
                attr: attr.clone(),
                name: name.clone(),
                version: version.clone(),
                drv: drv.clone(),
                outputs: outputs
                    .iter()
                    .map(|o| ToolOutput {
                        name: o.name.clone(),
                        path: o.path.clone(),
                    })
                    .collect(),
                bins: Vec::new(),
            }),
            Some(Evaluated::Refused {
                unfree,
                broken,
                insecure,
            }) => {
                failed.push(attr.as_str());
                problems.push(refused(attr, *unfree, *broken, *insecure));
            }
            Some(Evaluated::Missing) | None => {
                failed.push(attr.as_str());
                problems.push(format!("nixpkgs {version} has no package {attr}"));
            }
        }
    }
    if !problems.is_empty() {
        return Err(
            Problem::new(format!("can't use {} from nixpkgs", failed.join(", ")))
                .reasons(problems)
                .into(),
        );
    }
    Ok((packages, holding))
}

/// What a failed realise says: a package no cache has was built here.
fn realise_failed(built: &[String]) -> String {
    if built.is_empty() {
        return "realising the tool tier".to_owned();
    }
    format!(
        "realising the tool tier, which builds {} here since cache.nixos.org has {}",
        built.join(", "),
        if built.len() == 1 {
            "no build of it"
        } else {
            "no build of them"
        }
    )
}

/// Where `release`'s nixpkgs is evaluated from: the store path `nx sync
/// --refresh` fetched it to ([`prefetch`]) while the store has it, else
/// its `nixexprs.tar.xz`, which Nix downloads first.
pub fn source_of(nix: &dyn Nix, cache: &Path, release: &Release) -> String {
    std::fs::read_link(nixexprs_link(cache, release))
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .filter(|p| nx_nix::is_store_path(p) && nix.has(p))
        .unwrap_or_else(|| release.nixexprs())
}

/// The GC root of `release`'s prefetched nixpkgs, beside its catalog.
fn nixexprs_link(cache: &Path, release: &Release) -> PathBuf {
    cache.join(format!("nixexprs-{}", release.rev))
}

/// What the refresh timer does for the tool tier (plan 1.1, 7.8): the
/// channel's current release's catalog (for `nx outdated` and search), and
/// the pinned and current releases' nixpkgs in the store, rooted under
/// `cache`, so the first `nx add` after the pin moves doesn't wait on a
/// 40 MB download. Other releases' catalogs and roots go.
pub fn prefetch(
    ui: &mut Ui,
    http: &dyn Http,
    nix: &dyn Nix,
    cache: &Path,
    pinned_to: Option<&LockedTool>,
) -> Result<()> {
    ui.step("asking the nixpkgs channel for its current release");
    let latest = nx_nix::channel::latest(http).context("finding the current nixpkgs release")?;
    let version = latest.version().to_owned();
    let err = &mut ui.err;
    Catalog::ensure(http, cache, &latest, &mut || {
        err.fetched(&format!("nixpkgs {version} package list"), "");
    })
    .context("loading the nixpkgs package list")?;
    let mut keep = vec![latest];
    if let Some(t) = pinned_to.filter(|t| !t.rev.is_empty() && t.rev != keep[0].rev) {
        keep.push(pinned(t));
    }
    for release in &keep {
        let link = nixexprs_link(cache, release);
        if source_of(nix, cache, release) != release.nixexprs() {
            continue;
        }
        ui.err
            .fetched(&format!("nixpkgs {}", release.version()), "nixexprs.tar.xz");
        let path = eval::prefetch(nix, &release.nixexprs())
            .with_context(|| format!("fetching nixpkgs {}", release.version()))?;
        let _ = std::fs::remove_file(&link);
        nx_nix::nix::add_roots(nix, &[path], &link)
            .with_context(|| format!("rooting nixpkgs {}", release.version()))?;
    }
    prune(cache, &keep);
    Ok(())
}

/// Removes the catalogs and nixpkgs roots of releases not in `keep`.
fn prune(cache: &Path, keep: &[Release]) {
    let Ok(entries) = std::fs::read_dir(cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rev = name
            .strip_prefix("catalog-")
            .or_else(|| name.strip_prefix("nixexprs-"));
        if let Some(rev) = rev
            && !keep.iter().any(|r| r.rev == rev)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The catalog for a command that only reads (search, info): at the pinned
/// release, or the channel's current one. Missing it isn't fatal: those
/// commands still answer from the repos, with a warning.
pub fn catalog_to_read(
    ui: &mut Ui,
    http: &dyn Http,
    nix: &dyn Nix,
    pinned_to: Option<&LockedTool>,
) -> Option<Catalog> {
    if !nix.available() {
        return None;
    }
    let loaded = host::cache_dir()
        .and_then(|cache| Tier::open(ui, http, cache.join("nix"), pinned_to, false))
        .and_then(|mut t| {
            t.catalog(ui, http)?;
            Ok(t.catalog.take())
        });
    match loaded {
        Ok(c) => c,
        Err(e) => {
            ui.warn_error("leaving nixpkgs out", &e);
            None
        }
    }
}

/// What a refused evaluation means for the user.
fn refused(attr: &str, unfree: bool, broken: bool, insecure: bool) -> String {
    if unfree {
        crate::route::unfree(attr)
    } else if broken {
        format!("{attr} is marked broken in nixpkgs")
    } else if insecure {
        format!("{attr} is marked insecure in nixpkgs; nx doesn't install it")
    } else {
        format!("nixpkgs refused to evaluate {attr}")
    }
}

fn draw(ui: &mut Ui, note: Note) {
    match note {
        Note::Fetched { name, size } => ui.err.fetched(&name, &ui::size(size)),
        Note::Building { name } => ui.building(format_args!("building {name}")),
        Note::Retry { what, why } => ui.warn(format_args!("{why}; retrying {what}")),
        Note::Warning(w) => ui.warn(w),
        // The failed run's error carries it.
        Note::Built { .. } | Note::Error(_) | Note::Raw(_) => {}
    }
}

/// What to realise.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Store paths to substitute, and `<drv>^<outputs>` to build.
    pub installables: Vec<String>,
    /// What isn't local yet.
    pub sum: Sum,
    /// Attributes no cache has: built from their derivation.
    pub build: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.installables.is_empty()
    }
}

/// A package whose outputs a cache has is substituted by store path; one
/// whose outputs no cache has is built.
fn plan_from(
    tool: &LockedTool,
    closure: &BTreeMap<String, narinfo::Info>,
    local: &dyn Fn(&str) -> bool,
) -> Plan {
    let mut plan = Plan {
        sum: narinfo::total(closure),
        ..Plan::default()
    };
    for p in &tool.packages {
        let wanted: Vec<&ToolOutput> = p.outputs.iter().filter(|o| !local(&o.path)).collect();
        if wanted.is_empty() {
            continue;
        }
        let uncached = wanted
            .iter()
            .any(|o| closure.get(&o.path).is_none_or(|i| i.missing));
        if uncached {
            plan.installables.push(from_drv(p));
            plan.build.push(p.attr.clone());
        } else {
            plan.installables
                .extend(wanted.iter().map(|o| o.path.clone()));
        }
    }
    plan
}

/// `<drv>^<outputs>`: what Nix builds a package's outputs from when no
/// cache has them.
fn from_drv(p: &ToolPackage) -> String {
    let names: Vec<&str> = p.outputs.iter().map(|o| o.name.as_str()).collect();
    format!("{}^{}", p.drv, names.join(","))
}

/// The commands an output has: the executables in its `bin/`, without
/// the dot-files wrappers keep their originals in.
pub fn commands(nix: &dyn Nix, out: &str) -> Vec<Bin> {
    let Ok(entries) = std::fs::read_dir(nix.on_disk(out).join("bin")) else {
        return Vec::new();
    };
    let mut bins: Vec<Bin> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = std::fs::metadata(e.path()).ok()?;
            (!name.starts_with('.') && meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .then(|| Bin {
                    path: format!("{out}/bin/{name}"),
                    name,
                })
        })
        .collect();
    bins.sort_by(|a, b| a.name.cmp(&b.name));
    bins
}

/// The man pages and shell completions of the tool tier's packages that
/// expose a command (plan 1.1, 7.6), as [`nx_core::generation::Spec`]'s
/// `share`: every man page of their outputs, and the completions named for
/// a command they expose. The first package to have a path keeps it.
pub fn share(nix: &dyn Nix, tool: &LockedTool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |rel: String, target: String| {
        if !out.iter().any(|(r, _)| *r == rel) {
            out.push((rel, target));
        }
    };
    for p in tool.packages.iter().filter(|p| !p.bins.is_empty()) {
        let names: Vec<&str> = p.bins.iter().map(|b| b.name.as_str()).collect();
        for o in &p.outputs {
            let base = format!("{}/share", o.path);
            for section in entries(nix, &format!("{base}/man")) {
                if !section.starts_with("man") {
                    continue;
                }
                for page in entries(nix, &format!("{base}/man/{section}")) {
                    add(
                        format!("man/{section}/{page}"),
                        format!("{base}/man/{section}/{page}"),
                    );
                }
            }
            for (dir, name_of) in COMPLETIONS {
                for file in entries(nix, &format!("{base}/{dir}")) {
                    if name_of(&file).is_some_and(|n| names.contains(&n)) {
                        add(format!("{dir}/{file}"), format!("{base}/{dir}/{file}"));
                    }
                }
            }
        }
    }
    out
}

/// Where each shell keeps completions under `share/`, and the command a
/// file there completes.
type CompletionName = fn(&str) -> Option<&str>;
const COMPLETIONS: &[(&str, CompletionName)] = &[
    ("bash-completion/completions", |f| {
        Some(f.strip_suffix(".bash").unwrap_or(f))
    }),
    ("fish/vendor_completions.d", |f| f.strip_suffix(".fish")),
    ("zsh/site-functions", |f| f.strip_prefix('_')),
];

/// The names in a store directory, sorted; none when it isn't there.
fn entries(nix: &dyn Nix, dir: &str) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(nix.on_disk(dir)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// Which names a generation's tool tier leaves out.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Exposure {
    /// A command the image or the host tier has (they come first on
    /// `PATH`): `(name, attr, owner)`. Not exposed.
    pub hidden: Vec<(String, String, String)>,
    /// A command two tool packages have and no override settles:
    /// `(name, the attr that keeps it, the attr refused it)`.
    pub clashes: Vec<(String, String, String)>,
}

/// Fills each package's `bins`: every command of its outputs that nothing
/// else owns. Between tool packages the first in the manifest keeps a
/// name, unless it is in `overrides`, when the later one takes it.
pub fn expose(
    tool: &mut LockedTool,
    owner: &dyn Fn(&str) -> Option<String>,
    overrides: &[String],
    commands: &dyn Fn(&str) -> Vec<Bin>,
) -> Exposure {
    let mut exposure = Exposure::default();
    let mut bins: Vec<Vec<Bin>> = vec![Vec::new(); tool.packages.len()];
    let mut taken: BTreeMap<String, usize> = BTreeMap::new();
    for (i, p) in tool.packages.iter().enumerate() {
        let mut seen = HashSet::new();
        for b in p.outputs.iter().flat_map(|o| commands(&o.path)) {
            if !seen.insert(b.name.clone()) {
                continue;
            }
            if let Some(who) = owner(&b.name) {
                exposure.hidden.push((b.name, p.attr.clone(), who));
                continue;
            }
            match taken.get(&b.name).copied() {
                Some(j) if overrides.contains(&b.name) => {
                    bins[j].retain(|x| x.name != b.name);
                    taken.insert(b.name.clone(), i);
                    bins[i].push(b);
                }
                Some(j) => {
                    exposure
                        .clashes
                        .push((b.name, tool.packages[j].attr.clone(), p.attr.clone()))
                }
                None => {
                    taken.insert(b.name.clone(), i);
                    bins[i].push(b);
                }
            }
        }
    }
    for (p, b) in tool.packages.iter_mut().zip(bins) {
        p.bins = b;
    }
    exposure
}

/// Refuses what a change would expose badly, and warns about the rest:
/// a package just added (`fresh`) must not lose a command to another tool
/// package without `--override`, nor one the image or the host tier has
/// unless it is in `without` (`--without`), and must expose something.
pub fn check(
    ui: &mut Ui,
    tool: &LockedTool,
    exposure: &Exposure,
    fresh: &[String],
    previous: Option<&LockedTool>,
    without: &[String],
) -> Result<()> {
    let mut problem = Problem::default();
    let mut failed: Vec<&str> = Vec::new();
    for (name, kept, refused) in &exposure.clashes {
        if fresh.contains(refused) {
            failed.push(refused);
            problem = problem
                .reason(format!(
                    "{refused} has the command {name}, which {kept} exposes"
                ))
                .fix(
                    format!("Let {refused} have it"),
                    format!("nx add {refused} --override {name}"),
                );
        } else {
            ui.warn(format_args!(
                "{refused} and {kept} both have {name}; {kept}'s is exposed"
            ));
        }
    }
    // A new package whose command the image or the host tier has is
    // refused (design, *Name ownership*) unless every such name is in
    // `without`: then it is added without them, since what comes first on
    // PATH would run anyway.
    for attr in fresh {
        let Some(package) = tool.package(attr) else {
            continue;
        };
        let hidden: Vec<&str> = exposure
            .hidden
            .iter()
            .filter(|(_, a, _)| a == attr)
            .map(|(n, _, _)| n.as_str())
            .collect();
        let owned: Vec<&str> = hidden
            .iter()
            .copied()
            .filter(|n| !without.iter().any(|o| o == n))
            .collect();
        // The tool tier exposes commands and nothing else.
        let lost = exposure.clashes.iter().any(|(_, _, r)| r == attr);
        if package.bins.is_empty() && !lost {
            failed.push(attr);
            problem = problem.reason(match hidden.len() {
                0 => format!("{attr} has no commands, and the tool tier exposes only commands"),
                1 => format!("{} already exists on this system", hidden[0]),
                _ => format!("{} already exist on this system", hidden.join(", ")),
            });
            continue;
        }
        if hidden.is_empty() {
            continue;
        }
        if owned.is_empty() {
            ui.warn(format_args!(
                "{attr}: {} not exposed; the image or the host tier has {}, as you allowed",
                hidden.join(", "),
                crate::ui::agree(hidden.len(), "it", "them")
            ));
        } else {
            failed.push(attr);
            let them = crate::ui::agree(owned.len(), "it", "them");
            problem = problem
                .reason(format!(
                    "{attr} has {}, which the image or the host tier has first on PATH",
                    owned.join(", "),
                ))
                .fix(
                    format!("Add {attr} without {them}"),
                    format!("nx add {attr} --without {}", owned.join(" --without ")),
                );
        }
    }
    // A command the image took over since the last generation.
    if let Some(prev) = previous {
        for (name, attr, who) in &exposure.hidden {
            let was = prev
                .package(attr)
                .is_some_and(|p| p.bins.iter().any(|b| &b.name == name));
            if was && !fresh.contains(attr) {
                ui.warn(format_args!(
                    "{name} is {who}'s now; {attr}'s is no longer exposed"
                ));
            }
        }
    }
    if problem.reasons.is_empty() {
        return Ok(());
    }
    failed.dedup();
    problem.headline = format!("can't add {}", failed.join(", "));
    Err(problem.into())
}

/// Whether two locks hold the same tool tier: the same release and
/// packages with the same store paths.
pub fn same(a: Option<&LockedTool>, b: Option<&LockedTool>) -> bool {
    let key = |t: Option<&LockedTool>| {
        t.filter(|t| !t.packages.is_empty()).map(|t| {
            (
                t.rev.clone(),
                t.packages
                    .iter()
                    .map(|p| (p.attr.clone(), p.outputs.clone()))
                    .collect::<Vec<_>>(),
            )
        })
    };
    key(a) == key(b)
}

/// The shim every exposed command is a hard link to, copied into the
/// state directory once per build of it, so generations can link to it
/// (`NX_SHIM` names another, for a VM test).
pub fn shim(state: &State) -> Result<PathBuf> {
    shim_from(state, &find_shim()?)
}

/// [`shim`] with `source` as the shim.
pub fn shim_from(state: &State, source: &Path) -> Result<PathBuf> {
    let source = source.to_owned();
    let sha = nx_rpm::packages::sha256_file(&source)
        .with_context(|| format!("reading {}", source.display()))?;
    let dir = state.root().join("store/shim");
    let dest = dir.join(&sha);
    if dest.is_file() {
        return Ok(dest);
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".{sha}.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(&source, &tmp).with_context(|| format!("copying {}", source.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
        .and_then(|()| std::fs::File::open(&tmp)?.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &dest))
        .with_context(|| format!("installing {}", dest.display()))?;
    Ok(dest)
}

/// `nx-shim` beside `nx`, or in `../libexec/nx` from it.
fn find_shim() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("NX_SHIM").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().context("finding the nx binary")?;
    let dir = exe.parent().context("the nx binary has no directory")?;
    let candidates = [
        dir.join("nx-shim"),
        dir.join("../libexec/nx/nx-shim"),
        PathBuf::from("/usr/libexec/nx/nx-shim"),
    ];
    candidates
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .with_context(|| {
            format!(
                "nx-shim is missing (looked in {}); the tool tier needs it",
                candidates
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// Registers `g`'s tool-tier outputs as GC roots, in `gcroots/` under its
/// final name. A generation whose paths aren't rooted must not go live: a
/// plain `nix store gc` would delete what its commands run.
pub fn add_roots(nix: &dyn Nix, g: &Generation) -> Result<()> {
    let Some(tool) = g.lock.tool.as_ref().filter(|t| !t.packages.is_empty()) else {
        return Ok(());
    };
    root(nix, g, tool).with_context(|| {
        format!(
            "generation {} is built, but its Nix paths are not GC roots, so it was not made live",
            g.number
        )
    })
}

/// Whether some output of `tool` isn't in the store (collected since it
/// was realised); `has` says whether the store has a path.
pub fn incomplete(has: &dyn Fn(&str) -> bool, tool: &LockedTool) -> bool {
    tool.packages
        .iter()
        .flat_map(ToolPackage::paths)
        .any(|p| !has(p))
}

/// Realises again the outputs of `tool` the store lost: from their
/// derivation when it is still there (Nix substitutes what a cache has and
/// builds the rest), else by store path from the cache.
pub fn restore(ui: &mut Ui, nix: &dyn Nix, tool: &LockedTool) -> Result<()> {
    let mut installables = Vec::new();
    for p in &tool.packages {
        let lost: Vec<&ToolOutput> = p.outputs.iter().filter(|o| !nix.has(&o.path)).collect();
        if lost.is_empty() {
            continue;
        }
        if nix.has(&p.drv) {
            installables.push(from_drv(p));
        } else {
            installables.extend(lost.iter().map(|o| o.path.clone()));
        }
    }
    if installables.is_empty() {
        return Ok(());
    }
    ui.step("fetching tool-tier paths the Nix store no longer has");
    nx_nix::nix::realise(nix, &installables, &mut |note| draw(ui, note))
        .context("realising the tool tier again")
}

/// Roots `tool`'s outputs that are still in the store at `g`'s
/// `gcroots/root`.
pub fn root(nix: &dyn Nix, g: &Generation, tool: &LockedTool) -> Result<()> {
    let paths: Vec<String> = tool
        .packages
        .iter()
        .flat_map(ToolPackage::paths)
        .filter(|p| nix.has(p))
        .map(str::to_owned)
        .collect();
    let dir = g.gcroots();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    nx_nix::nix::add_roots(nix, &paths, &dir.join("root")).context("registering GC roots")
}

/// Whether `g` holds its roots already.
pub fn rooted(g: &Generation) -> bool {
    std::fs::symlink_metadata(g.gcroots().join("root")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store under a directory of its own.
    struct Store(PathBuf);

    impl Nix for Store {
        fn run(&self, _: &[String], _: &mut dyn FnMut(&str)) -> nx_nix::Result<String> {
            Ok(String::new())
        }

        fn root(&self) -> &Path {
            &self.0
        }
    }

    #[test]
    fn shares_man_pages_and_the_completions_of_exposed_commands() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("nx-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let out = "/nix/store/whbrk657qmih065xal60m4khwf6cb9pj-ripgrep-15.2.0";
        let base = root.join(out.trim_start_matches('/')).join("share");
        for f in [
            "man/man1/rg.1.gz",
            "man/de/man1/rg.1.gz",
            "bash-completion/completions/rg.bash",
            "bash-completion/completions/other",
            "fish/vendor_completions.d/rg.fish",
            "zsh/site-functions/_rg",
        ] {
            let path = base.join(f);
            std::fs::create_dir_all(path.parent().unwrap_or(&base))?;
            std::fs::write(path, "")?;
        }
        let mut rg = package("ripgrep", &[out]);
        rg.bins = vec![Bin {
            name: "rg".into(),
            path: format!("{out}/bin/rg"),
        }];
        let mut hidden = rg.clone();
        hidden.attr = "ripgrep-copy".into();
        hidden.bins.clear();
        let tool = LockedTool {
            packages: vec![rg, hidden],
            ..LockedTool::default()
        };
        let got: Vec<String> = share(&Store(root.clone()), &tool)
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            got,
            [
                "man/man1/rg.1.gz",
                "bash-completion/completions/rg.bash",
                "fish/vendor_completions.d/rg.fish",
                "zsh/site-functions/_rg",
            ]
        );
        Ok(())
    }

    fn package(attr: &str, outputs: &[&str]) -> ToolPackage {
        ToolPackage {
            attr: attr.into(),
            name: attr.into(),
            version: "1".into(),
            drv: format!("/nix/store/00000000000000000000000000000000-{attr}.drv"),
            outputs: outputs
                .iter()
                .map(|o| ToolOutput {
                    name: "out".into(),
                    path: (*o).into(),
                })
                .collect(),
            ..ToolPackage::default()
        }
    }

    fn bins(names: &[&str], out: &str) -> Vec<Bin> {
        names
            .iter()
            .map(|n| Bin {
                name: (*n).into(),
                path: format!("{out}/bin/{n}"),
            })
            .collect()
    }

    /// Three packages: ripgrep (`rg`), git (`git`, `scalar`; the image has
    /// `git`) and gitAndTools (`git`, `tig`).
    fn three() -> LockedTool {
        LockedTool {
            packages: vec![
                package("ripgrep", &["/nix/store/a-rg"]),
                package("gitFull", &["/nix/store/b-git"]),
                package("tig", &["/nix/store/c-tig"]),
            ],
            ..LockedTool::default()
        }
    }

    fn listing(out: &str) -> Vec<Bin> {
        match out {
            "/nix/store/a-rg" => bins(&["rg"], out),
            "/nix/store/b-git" => bins(&["git", "scalar"], out),
            "/nix/store/c-tig" => bins(&["scalar", "tig"], out),
            _ => Vec::new(),
        }
    }

    fn image(name: &str) -> Option<String> {
        (name == "git").then(|| "the image".to_owned())
    }

    #[test]
    fn exposes_what_nothing_else_owns() {
        let mut tool = three();
        let e = expose(&mut tool, &image, &[], &listing);
        let names = |t: &LockedTool, i: usize| -> Vec<String> {
            t.packages[i].bins.iter().map(|b| b.name.clone()).collect()
        };
        assert_eq!(names(&tool, 0), ["rg"]);
        assert_eq!(names(&tool, 1), ["scalar"]);
        assert_eq!(names(&tool, 2), ["tig"]);
        assert_eq!(
            e.hidden,
            [("git".into(), "gitFull".into(), "the image".into())]
        );
        assert_eq!(
            e.clashes,
            [("scalar".into(), "gitFull".into(), "tig".into())]
        );
        // An override hands the name to the later package.
        let e = expose(&mut tool, &image, &["scalar".into()], &listing);
        assert!(e.clashes.is_empty());
        assert_eq!(tool.packages[1].bins.len(), 0);
        assert_eq!(names(&tool, 2), ["scalar", "tig"]);
    }

    #[test]
    fn a_failed_build_names_what_was_built() {
        assert_eq!(realise_failed(&[]), "realising the tool tier");
        assert_eq!(
            realise_failed(&["neovim".into()]),
            "realising the tool tier, which builds neovim here since cache.nixos.org has no \
             build of it"
        );
    }

    #[test]
    fn a_new_package_may_not_take_or_lose_a_command() {
        let buf = crate::ui::SharedBuf::default();
        let mut ui = Ui::plain(crate::ui::SharedBuf::default(), buf.clone());
        let mut tool = three();
        let e = expose(&mut tool, &image, &[], &listing);
        let problem = |r: Result<()>| r.err().map(|e| Problem::from_error(&e)).unwrap_or_default();
        assert_eq!(
            problem(check(&mut ui, &tool, &e, &["tig".into()], None, &[])),
            Problem::new("can't add tig")
                .reason("tig has the command scalar, which gitFull exposes")
                .fix("Let tig have it", "nx add tig --override scalar")
        );
        // Added before: a warning only.
        check(&mut ui, &tool, &e, &[], None, &[]).ok();
        assert_eq!(
            buf.text(),
            "  ! tig and gitFull both have scalar; gitFull's is exposed\n"
        );
        // One of its commands is the image's: refused, unless --without.
        assert_eq!(
            problem(check(&mut ui, &tool, &e, &["gitFull".into()], None, &[])),
            Problem::new("can't add gitFull")
                .reason("gitFull has git, which the image or the host tier has first on PATH")
                .fix("Add gitFull without it", "nx add gitFull --without git")
        );
        assert!(
            check(
                &mut ui,
                &tool,
                &e,
                &["gitFull".into()],
                None,
                &["git".into()]
            )
            .is_ok()
        );
        // Everything it has, the image has.
        let mut tool = LockedTool {
            packages: vec![package("git", &["/nix/store/d-git"])],
            ..LockedTool::default()
        };
        let only_git = |out: &str| bins(&["git"], out);
        let e = expose(&mut tool, &image, &[], &only_git);
        for overrides in [vec![], vec!["git".to_owned()]] {
            let p = problem(check(&mut ui, &tool, &e, &["git".into()], None, &overrides));
            assert_eq!(p.reasons, ["git already exists on this system"]);
        }
        // Nothing to expose at all.
        let mut tool = LockedTool {
            packages: vec![package("requests", &["/nix/store/e-requests"])],
            ..LockedTool::default()
        };
        let e = expose(&mut tool, &image, &[], &|out: &str| bins(&[], out));
        let p = problem(check(&mut ui, &tool, &e, &["requests".into()], None, &[]));
        assert_eq!(
            p.reasons.join(""),
            "requests has no commands, and the tool tier exposes only commands"
        );
        assert!(check(&mut ui, &tool, &e, &[], None, &[]).is_ok());
    }

    #[test]
    fn substitutes_what_a_cache_has_and_builds_the_rest() {
        let tool = LockedTool {
            packages: vec![
                package(
                    "ripgrep",
                    &["/nix/store/11111111111111111111111111111111-rg"],
                ),
                package(
                    "ngrok",
                    &["/nix/store/22222222222222222222222222222222-ngrok"],
                ),
            ],
            ..LockedTool::default()
        };
        let mut closure = BTreeMap::new();
        closure.insert(
            "/nix/store/11111111111111111111111111111111-rg".to_owned(),
            narinfo::Info {
                file_size: 10,
                nar_size: 40,
                ..narinfo::Info::default()
            },
        );
        closure.insert(
            "/nix/store/22222222222222222222222222222222-ngrok".to_owned(),
            narinfo::Info {
                missing: true,
                ..narinfo::Info::default()
            },
        );
        let plan = plan_from(&tool, &closure, &|p| Path::new(p).exists());
        assert_eq!(
            plan.installables,
            [
                "/nix/store/11111111111111111111111111111111-rg",
                "/nix/store/00000000000000000000000000000000-ngrok.drv^out"
            ]
        );
        assert_eq!(plan.build, ["ngrok"]);
        assert_eq!(plan.sum.download, 10);
        assert_eq!(plan.sum.unbuilt, 1);
    }

    #[test]
    fn same_tier_ignores_what_is_exposed() {
        let a = three();
        let mut b = three();
        b.packages[0].bins = bins(&["rg"], "/nix/store/a-rg");
        assert!(same(Some(&a), Some(&b)));
        b.packages.pop();
        assert!(!same(Some(&a), Some(&b)));
        assert!(same(None, Some(&LockedTool::default())));
    }

    #[test]
    fn an_upgrade_keeps_a_package_the_release_dropped() {
        let mut manifest = Manifest::default();
        manifest.tool.packages = vec!["ripgrep".into(), "tig".into()];
        let evaluated = BTreeMap::from([
            (
                "ripgrep".to_owned(),
                Evaluated::Found {
                    name: "ripgrep".into(),
                    version: "15.2.0".into(),
                    drv: "/nix/store/x-ripgrep.drv".into(),
                    outputs: Vec::new(),
                },
            ),
            ("tig".to_owned(), Evaluated::Missing),
        ]);
        let none = |_: &str| None;
        let was = three();
        let (packages, held) = match lock(&manifest, &evaluated, &none, Some(&was), "26.11") {
            Ok(v) => v,
            Err(e) => panic!("{e:#}"),
        };
        assert_eq!(held, ["tig"]);
        assert_eq!(packages[0].version, "15.2.0");
        assert_eq!(packages[1], was.packages[2]);
        // Without a build to keep (nx add), it is an error.
        let err = lock(&manifest, &evaluated, &none, None, "26.11").map(|_| ());
        assert_eq!(
            err.map_err(|e| Problem::from_error(&e)),
            Err(Problem::new("can't use tig from nixpkgs")
                .reason("nixpkgs 26.11 has no package tig"))
        );
    }
}
