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
pub mod board_chat;
pub mod card_work;
mod child;
pub mod hosted;
pub mod local;
pub mod marten;
pub mod native;
pub mod pipeline;
pub mod promotion;
pub mod provider;
pub mod releases;
pub mod repo_snapshot;
pub mod resume_integration;
pub mod runner;
pub mod runtime;
pub mod self_deploy;
mod snapshot;
pub mod spec_discovery;
pub mod spec_intake;
pub mod spec_markdown;
pub mod supervisor;
