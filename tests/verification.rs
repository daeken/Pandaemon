// Test the prototype without registering it in the production library or runner.
#[path = "../src/verification.rs"]
pub mod verification;

use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use verification::{VerificationError, VerificationRequest, verify};

const OID: &str = "0123456789abcdef0123456789abcdef01234567";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("panda-verify-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn unavailable_takes_precedence_over_a_missing_checkout() {
    let scratch = Scratch::new();
    let repo = scratch.0.join("not-created");
    let request = VerificationRequest {
        integration_repo: &repo,
        integration_oid: OID,
    };

    assert_eq!(
        verify(&request).unwrap_err(),
        VerificationError::Unavailable
    );
    assert!(!repo.exists());
}

#[test]
fn unavailable_leaves_dummy_checkout_untouched() {
    let scratch = Scratch::new();
    let manifest = scratch.0.join("Cargo.toml");
    // Data only: there is no project code or valid Cargo manifest to execute.
    let canary = b"not a TOML manifest: disposable test canary\n";
    fs::write(&manifest, canary).unwrap();
    let request = VerificationRequest {
        integration_repo: &scratch.0,
        integration_oid: OID,
    };

    let error = verify(&request).unwrap_err();
    assert_eq!(error, VerificationError::Unavailable);
    assert!(error.to_string().contains("verification was not run"));
    assert_eq!(fs::read(manifest).unwrap(), canary);
    let mut entries = fs::read_dir(&scratch.0).unwrap();
    assert_eq!(entries.next().unwrap().unwrap().file_name(), "Cargo.toml");
    assert!(entries.next().is_none());
}
