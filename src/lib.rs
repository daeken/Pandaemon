pub mod protocol;

use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};

pub fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(hex::encode(hash.finalize()))
}

pub mod auth;
mod child;
pub mod local;
pub mod marten;
pub mod native;
pub mod provider;
pub mod releases;
pub mod runner;
pub mod runtime;
pub mod self_deploy;
mod snapshot;
pub mod supervisor;

/// Never copy Marten's credential store into a release, worktree or backup.
pub fn marten_secrets() -> Result<std::path::PathBuf> {
    use std::path::PathBuf;
    let base = std::env::var_os("MARTEN_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".marten")))
        .ok_or_else(|| anyhow::anyhow!("set MARTEN_HOME or HOME"))?;
    Ok(base.join("secrets"))
}
