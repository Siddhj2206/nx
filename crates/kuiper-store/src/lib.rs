pub mod catalog;
pub mod fetch;
pub mod gc;
mod nar;
mod narinfo;

use std::io;

pub const STORE_DIR: &str = "/nix/store";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Http(#[from] Box<ureq::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn store_name(path: &str) -> Result<&str> {
    path.strip_prefix("/nix/store/")
        .filter(|name| valid_name(name))
        .ok_or_else(|| Error::Invalid(format!("invalid store path {path:?}")))
}

fn valid_name(name: &str) -> bool {
    let Some((hash, name)) = name.split_at_checked(32) else {
        return false;
    };
    hash.bytes().all(|b| nar::NIX32.contains(&b))
        && name.strip_prefix('-').is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-._?=".contains(&b))
        })
}
