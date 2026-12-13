// Test the prototype without registering it in the production library or runner.
#[path = "../src/verification.rs"]
pub mod verification;

use std::fs;
use verification::{VerificationError, VerificationRequest, verify};

const OID: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn unavailable_takes_precedence_over_a_missing_checkout() {
    let scratch = tempfile::tempdir().unwrap();
    let repo = scratch.path().join("not-created");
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
    let scratch = tempfile::tempdir().unwrap();
    let manifest = scratch.path().join("Cargo.toml");
    // Data only: there is no project code or valid Cargo manifest to execute.
    let canary = b"not a TOML manifest: disposable test canary\n";
    fs::write(&manifest, canary).unwrap();
    let request = VerificationRequest {
        integration_repo: scratch.path(),
        integration_oid: OID,
    };

    let error = verify(&request).unwrap_err();
    assert_eq!(error, VerificationError::Unavailable);
    assert!(error.to_string().contains("verification was not run"));
    assert_eq!(fs::read(manifest).unwrap(), canary);
    let mut entries = fs::read_dir(scratch.path()).unwrap();
    assert_eq!(entries.next().unwrap().unwrap().file_name(), "Cargo.toml");
    assert!(entries.next().is_none());
}
