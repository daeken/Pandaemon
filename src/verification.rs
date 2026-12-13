//! Fail-closed entry point for fixed-command verification of an integration revision.
//!
//! There is no executable backend yet. Cargo can execute code in build scripts,
//! proc macros, and tests even with `--locked --offline`. A clean worktree, a
//! scrubbed environment, or a temporary HOME is not an isolation boundary: child
//! processes can still use absolute paths, including external profile roots.
//! Cargo's offline flag does not stop those processes from using the network.
//! This module does not fall back to host execution or to `sandbox-exec`:
//! the latter is deprecated, and no profile has been qualified here as a
//! hostile-code boundary across the host's filesystem, IPC, and network.
//!
//! # Minimum gate for enabling a backend
//!
//! - The operator must designate a dedicated macOS VM configuration, a pinned
//!   clean guest image, and a trusted Rust toolchain plus the offline dependencies
//!   for the lockfile. Do not reuse a developer's Cargo home, credentials, or VM.
//!   Missing or mismatched inputs must stop the run, not enable fetching.
//! - Export the tracked tree for the exact full integration commit from the
//!   operator-controlled repository. Do not copy the working directory or use its
//!   filters, hooks, submodule fetches, or local Cargo settings. Reject any export
//!   that cannot preserve the committed tree or contain its paths. Verify the
//!   revision and snapshot identity, then start from a clean writable guest copy.
//! - Run only `cargo test --workspace --locked --offline` via a trusted guest
//!   supervisor with a fixed toolchain, environment, and working directory. Give
//!   the project no host share, network device, clipboard, agent, or guest-to-host
//!   service. Use read-only input media; keep all run-writable backing storage in
//!   disposable host temp. Confine project writes within guest scratch as well;
//!   no project file may modify the supervisor, toolchain, or offline cache.
//!   The supervisor owns the result; guest project output is untrusted data.
//! - Before enabling runs, qualify the exact image and launcher configuration
//!   with dummy-only probes: confirm the probes run, but cannot read host files
//!   (including a dummy external profile), write outside scratch, or connect to
//!   host or external endpoints. Check that the source matches the requested
//!   commit despite dirty host checkout contents. Check cold/offline cache failure,
//!   startup failure, timeout, and teardown with a surviving child; trace loss or
//!   uncertain cleanup must not produce a passing result. Record the revision,
//!   snapshot and backend identities, command, exit status, and confirmed teardown
//!   through the trusted controller, not by interpreting project stdout as a verdict.
//!   Requalify after changes to the boundary. Canary tests alone are not proof of
//!   isolation; review the actual launcher and guest configuration too.
//!
//! Until that gate is met, keep verification pending or blocked. An operator
//! can instead verify and record the exact revision on a dedicated, disposable,
//! disconnected test machine with no user data or credentials; do not treat a
//! passing host run on the development Mac as an isolated result.

use std::{fmt, path::Path};

/// Values supplied by the trusted integration controller, not model commands.
/// `integration_oid` names the full commit ID, not a branch or abbreviated ID.
/// The disabled backend does not access or validate either value.
#[derive(Debug)]
pub struct VerificationRequest<'a> {
    pub integration_repo: &'a Path,
    pub integration_oid: &'a str,
}

/// Intentionally uninhabited until a qualified backend can produce evidence.
#[derive(Debug)]
pub enum VerificationReport {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationError {
    /// Verification did not run. This is neither a pass nor a test failure.
    Unavailable,
}

impl fmt::Display for VerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str(
                "no qualified isolated macOS verification backend; verification was not run",
            ),
        }
    }
}

impl std::error::Error for VerificationError {}

/// Returns `Unavailable` before touching the repository, filesystem, or process
/// environment. Does not spawn any subprocess or probe host VM configuration.
pub fn verify(_request: &VerificationRequest<'_>) -> Result<VerificationReport, VerificationError> {
    Err(VerificationError::Unavailable)
}
