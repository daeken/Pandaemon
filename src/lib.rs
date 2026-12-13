pub mod protocol;

use anyhow::Result;
use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};

pub fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(hex::encode(hash.finalize()))
}

pub mod releases;
pub mod supervisor;
mod child;
mod snapshot;
pub mod local;
pub mod runtime;
pub mod provider;
pub mod runner;
