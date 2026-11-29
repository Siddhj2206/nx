//! nxd's logic, apart from the process around it: who is asking
//! ([`Peer`]), whether they may ([`Authorizer`], polkit in production), and
//! what a request does ([`serve`]).
//!
//! nxd never downloads, resolves or parses packages. It validates a
//! generation the unprivileged CLI wrote and makes it live.

pub mod serve;

use std::path::PathBuf;

use nx_activate::{Image, Layout, Runner, System};
use nx_core::{DeploymentSource, RpmOstree};
use nx_core::{Journal, State};

/// Why a request was not carried out.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// polkit (or nxd, unable to ask it) said no.
    #[error("{0}")]
    Denied(String),
    #[error("can't identify the caller: {0}")]
    Peer(std::io::Error),
    #[error(transparent)]
    Request(#[from] nx_proto::Error),
    #[error(transparent)]
    Activate(#[from] nx_activate::Error),
    #[error("{path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The polkit action for making a generation live.
pub const ACTION_ACTIVATE: &str = "org.nx.activate";

pub use nx_proto::auth::Peer;

/// Decides whether a peer may do an action.
pub trait Authorizer {
    /// `Ok` to allow; `Err(Error::Denied)` says what to tell the client.
    fn check(&self, peer: Peer, action: &str) -> Result<()>;
}

/// Asks polkit ([`nx_proto::auth::pkcheck`]). Root is always allowed.
pub struct Polkit;

impl Authorizer for Polkit {
    fn check(&self, peer: Peer, action: &str) -> Result<()> {
        nx_proto::auth::pkcheck(peer, action).map_err(Error::Denied)
    }
}

/// The booted deployment's tree under `/sysroot`, which no extension
/// overlays; `Image::None` off a bootc system (ostree's marker).
fn booted_image() -> Image {
    if !std::path::Path::new("/run/ostree-booted").exists() {
        return Image::None;
    }
    let root = RpmOstree
        .deployments()
        .map_err(|e| e.to_string())
        .and_then(|d| {
            d.booted()
                .map(|b| b.root(std::path::Path::new("/sysroot")))
                .ok_or_else(|| "rpm-ostree reports no booted deployment".to_owned())
        });
    match root {
        Ok(root) if root.join("usr").is_dir() => Image::Root(root),
        Ok(root) => Image::Unreadable(format!("{} has no /usr", root.display())),
        Err(e) => Image::Unreadable(e),
    }
}

/// What a request runs against.
pub struct Context {
    pub layout: Layout,
    pub runner: Box<dyn Runner>,
    pub authorizer: Box<dyn Authorizer>,
    /// Finds the booted image each time a request needs it (an image
    /// update changes it under a long-running `--serve`).
    pub image: Box<dyn Fn() -> Image>,
    /// Held while a request runs: with one process per connection, two
    /// activations must not interleave.
    pub lock: PathBuf,
    /// Where a failed merge is recorded (plan 1.1, 0.1).
    pub journal: Journal,
}

impl Context {
    /// The real machine around `state`.
    pub fn system(state: State) -> Self {
        Self {
            layout: Layout::system(state),
            runner: Box::new(System),
            authorizer: Box::new(Polkit),
            image: Box::new(booted_image),
            lock: PathBuf::from("/run/nxd.lock"),
            journal: Journal::system("nxd"),
        }
    }
}
