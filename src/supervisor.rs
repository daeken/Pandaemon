//! One supervisor, one live writer. An interrupted deployment is never resumed
//! partway through. Only the atomic promotion record makes a trial permanent.
use crate::{
    child::Server,
    local,
    protocol::{Reply, Request},
    releases::{self, Journal, Outcome, Phase, Receipt, Release, change, lock_file},
    snapshot,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    thread::{self, sleep},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const POLL: Duration = Duration::from_millis(40);

#[cfg(test)]
#[path = "../tests/fixtures/transition_fault_hook.rs"]
mod transition_fault_hook;

#[derive(Clone, Copy)]
pub struct Timing {
    pub readiness: Duration,
    pub trial: Duration,
    pub probe: Duration,
}

struct Supervisor {
    home: PathBuf,
    timing: Timing,
    live: Option<Server>,
    next_probe: Instant,
    promote_after: Option<Instant>,
}

/// Only an advisory lock released by the actual server proves that the
/// previous writer is gone. Never kill a PID read back from the journal.
fn wait_for_writer(data: &Path, timeout: Duration) -> Result<File> {
    let lock = lock_file(&data.join("writer.lock"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => sleep(POLL),
            Err(e) => return Err(e).context("cannot establish exclusive writer ownership"),
        }
    }
}

fn diagnose(home: &Path, log: &str, reason: &str) {
    eprintln!("{reason}");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join(log))
    {
        let _ = writeln!(f, "{reason}");
        let _ = f.sync_all();
    }
}

fn restore_starting_trial(home: &Path, j: &Journal, timeout: Duration) -> Result<()> {
    let receipt = j
        .pending()
        .filter(|r| r.outcome == Outcome::Pending)
        .context("no pending receipt for pre-admission restore")?;
    snapshot::restore(home, &receipt.id, |owner| {
        wait_for_writer(owner, timeout).context("ownership uncertain")
    })
}

fn reconcile(home: &Path, initial: &Journal, restored: Option<Result<()>>) -> Result<()> {
    let mut reason = format!("supervisor interrupted during {:?}", initial.phase);
    let mut refuse = false;
    if let Some(restored) = restored {
        match restored {
            Ok(()) => reason.push_str("; restored the pre-admission backup"),
            Err(error) => {
                reason.push_str(&format!("; pre-admission restore refused: {error:#}"));
                refuse = true;
            }
        }
    }
    // Log the result before publishing the final disposition, as for a normal
    // trial failure. No process may launch in the middle of reconciliation.
    if let Some(receipt) = initial.pending().filter(|r| r.outcome == Outcome::Pending) {
        diagnose(home, &receipt.log, &reason);
    } else if refuse {
        diagnose(home, "logs/server.log", &reason);
    }
    change(home, |j| {
        if j.pending().is_some_and(|r| r.outcome == Outcome::Pending) {
            j.reject(reason.clone(), true);
        }
        j.pid = None;
        if refuse {
            j.phase = Phase::Recovery;
            j.restore_blocked = true;
            j.last_error = Some(reason);
        } else if j.phase != Phase::Recovery {
            j.phase = Phase::Idle;
        }
        Ok(())
    })
}

pub fn run(home: PathBuf, timing: Timing) -> Result<()> {
    ensure!(
        !timing.probe.is_zero() && !timing.readiness.is_zero() && !timing.trial.is_zero(),
        "durations must be positive"
    );
    let owner = lock_file(&home.join("supervisor.lock"))?;
    // Status readers briefly hold a shared lock to distinguish a live
    // supervisor from a stale journal. Give them time to drop the handle.
    let limit = Instant::now() + Duration::from_millis(500);
    loop {
        match owner.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < limit => {
                sleep(Duration::from_millis(5))
            }
            Err(err) => return Err(err).context("supervisor already running"),
        }
    }
    for dir in ["logs", "clients", "backups"] {
        fs::create_dir_all(home.join(dir))?;
    }
    let initial = releases::read(&home)?;
    // Do not manufacture a fresh data directory in the gap between the two
    // restore renames (or on restart after a failed restore).
    let restored = if initial.phase == Phase::StartingTrial {
        Some(restore_starting_trial(&home, &initial, timing.readiness))
    } else {
        if initial.phase != Phase::Recovery {
            fs::create_dir_all(home.join("data"))?;
        }
        None
    };
    reconcile(&home, &initial, restored)?;
    let mut supervisor = Supervisor {
        home,
        timing,
        live: None,
        next_probe: Instant::now(),
        promote_after: None,
    };
    supervisor.resume()?;
    loop {
        let state = releases::read(&supervisor.home)?;
        if let Some(receipt) = state.pending()
            && receipt.outcome == Outcome::Queued
        {
            if state.restore_blocked {
                let reason =
                    "deployment refused: pre-admission state requires operator reconciliation";
                diagnose(&supervisor.home, &receipt.log, reason);
                change(&supervisor.home, |j| {
                    let original = j.last_error.clone();
                    j.reject(reason.into(), false);
                    j.last_error = original;
                    Ok(())
                })?;
                continue;
            }
            supervisor.deploy(&state, receipt)?;
            continue;
        }

        if let Err(err) = supervisor.service(&state) {
            supervisor.live = None;
            supervisor.promote_after = None;
            let reason = format!("{:#}", err);
            if state.phase == Phase::Trial {
                supervisor.failed_trial(
                    state.pending().context("missing trial receipt")?,
                    reason,
                    true,
                    true,
                )?;
            } else {
                supervisor.crash(reason)?;
                supervisor.resume()?;
            }
        }
        sleep(POLL.min(timing.probe));
    }
}

impl Supervisor {
    fn service(&mut self, state: &Journal) -> Result<()> {
        if let Some(server) = self.live.as_mut() {
            server.check_exit()?;
            if state.phase == Phase::Running {
                for receipt in state.deployments.values() {
                    let Some(card) = receipt.card.as_deref().and_then(|s| s.parse::<i64>().ok())
                    else {
                        continue;
                    };
                    if state.imported.contains(&receipt.id)
                        || !matches!(receipt.outcome, Outcome::Confirmed | Outcome::Failed)
                    {
                        continue;
                    }
                    let result = server.exchange(
                        Request::ReleaseResult {
                            card,
                            deployment: receipt.id.clone(),
                            evidence: serde_json::to_value(receipt)?,
                        },
                        self.timing.readiness,
                    )?;
                    // A missing or mistyped card cannot bring down the scheduler.
                    if let Reply::Error(reason) = result {
                        diagnose(
                            &self.home,
                            &receipt.log,
                            &format!("release result import: {reason}"),
                        );
                    }
                    change(&self.home, |j| {
                        j.imported.insert(receipt.id.clone());
                        Ok(())
                    })?;
                }
            }
            if Instant::now() >= self.next_probe {
                // One outstanding probe at a time. A silent process gets three
                // intervals in total; stale tick replies also count as misses.
                let deadline = Instant::now() + self.timing.probe * 3;
                for miss in 1..=3 {
                    let budget = deadline.saturating_duration_since(Instant::now());
                    ensure!(!budget.is_zero(), "scheduler probe deadline exceeded");
                    if server.probe(budget)? {
                        break;
                    }
                    ensure!(miss < 3, "scheduler failed to advance for three probes");
                    sleep(self.timing.probe);
                }
                self.next_probe = Instant::now() + self.timing.probe;
                if let Some(end) = self.promote_after
                    && Instant::now() >= end
                {
                    server.check_exit()?;
                    #[cfg(test)]
                    transition_fault_hook::pause(&self.home, "before-promotion");
                    change(&self.home, |j| {
                        ensure!(j.phase == Phase::Trial, "not a live trial");
                        let id = j.pending.take().context("missing trial")?;
                        let receipt = j.deployments.get_mut(&id).context("missing receipt")?;
                        receipt.outcome = Outcome::Confirmed;
                        j.rejected.remove(&receipt.release.sha256);
                        j.fallback = j.confirmed.replace(receipt.release.clone()).filter(|old| {
                            old.sha256 != receipt.release.sha256
                                && !j.rejected.contains(&old.sha256)
                        });
                        j.phase = Phase::Running;
                        j.last_error = None;
                        j.crashes.clear();
                        Ok(())
                    })?;
                    #[cfg(test)]
                    transition_fault_hook::pause(&self.home, "after-promotion");
                    self.promote_after = None;
                    return Ok(());
                }
            }
        }
        local::serve(
            &self.home,
            self.live.as_mut(),
            state.generation,
            self.timing.readiness,
        )
    }

    fn activate(&mut self, release: &Release, log: &Path, trial: bool) -> Result<()> {
        let data = self.home.join("data");
        let generation = change(&self.home, |j| {
            j.phase = if trial {
                Phase::StartingTrial
            } else {
                Phase::Starting
            };
            j.pid = None;
            j.generation = j.generation.checked_add(1).context("generation overflow")?;
            Ok(j.generation)
        })?;
        let mut server = Server::launch(&self.home, &data, release, log, generation, false)?;
        ensure!(
            server.probe(self.timing.readiness)?,
            "no scheduler progress at startup"
        );
        change(&self.home, |j| {
            j.pid = Some(server.pid());
            j.phase = if trial { Phase::Trial } else { Phase::Running };
            Ok(())
        })?;
        server.control(Request::Admit, self.timing.readiness)?;
        self.next_probe = Instant::now() + self.timing.probe;
        self.promote_after = trial.then(|| Instant::now() + self.timing.trial);
        self.live = Some(server);
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        while self.live.is_none() {
            let state = releases::read(&self.home)?;
            if state.phase == Phase::Recovery {
                return Ok(());
            }
            let Some(release) = state.confirmed else {
                return Ok(());
            };
            if let Err(e) = wait_for_writer(&self.home.join("data"), self.timing.readiness) {
                return self.recovery(format!("ownership uncertain: {e:#}"));
            }
            if let Err(e) = self.activate(&release, &self.home.join("logs/server.log"), false) {
                self.crash(format!("confirmed launch failed: {e:#}"))?;
            }
        }
        Ok(())
    }

    fn recovery(&self, reason: String) -> Result<()> {
        diagnose(&self.home, "logs/server.log", &reason);
        change(&self.home, |j| {
            if j.pending.is_some() {
                j.reject(reason.clone(), false);
            }
            j.pid = None;
            j.phase = Phase::Recovery;
            j.last_error = Some(reason);
            Ok(())
        })
    }

    fn crash(&self, reason: String) -> Result<()> {
        diagnose(&self.home, "logs/server.log", &reason);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let count = change(&self.home, |j| {
            j.pid = None;
            j.phase = Phase::Idle;
            j.last_error = Some(reason);
            j.crashes.retain(|t| now.saturating_sub(*t) < 300);
            j.crashes.push(now);
            let count = j.crashes.len();
            if count >= 3 {
                let failed = j.confirmed.as_ref().context("missing confirmed release")?;
                j.rejected.insert(failed.sha256.clone());
                // Consume the fallback before trying it. A second failure must
                // not cause an endless alternation, even after another login.
                if let Some(previous) = j.fallback.take() {
                    j.confirmed = Some(previous);
                    j.crashes.clear();
                } else {
                    j.phase = Phase::Recovery;
                }
            }
            Ok(count)
        })?;
        sleep(Duration::from_millis(100 * count.min(3) as u64));
        Ok(())
    }

    fn deploy(&mut self, state: &Journal, receipt: &Receipt) -> Result<()> {
        let log = self.home.join(&receipt.log);
        change(&self.home, |j| {
            j.deployments
                .get_mut(&receipt.id)
                .context("missing receipt")?
                .outcome = Outcome::Pending;
            // A failed or interrupted repair must not reopen the old data.
            if state.phase != Phase::Recovery {
                j.phase = Phase::Rehearsing;
            }
            Ok(())
        })?;
        if self.live.is_none()
            && let Err(e) = wait_for_writer(&self.home.join("data"), self.timing.readiness)
        {
            return self.recovery(format!("ownership uncertain: {e:#}"));
        }
        let can_resume = state.phase != Phase::Recovery;
        if let Err(e) = self.rehearse(state, receipt, &log) {
            return self.failed_trial(
                receipt,
                format!("rehearsal failed: {e:#}"),
                true,
                can_resume,
            );
        }
        if can_resume && let Err(e) = self.prepare(receipt) {
            return self.failed_trial(
                receipt,
                format!("preparation failed: {e:#}"),
                false,
                can_resume,
            );
        }
        if let Err(e) = wait_for_writer(&self.home.join("data"), self.timing.readiness) {
            return self.recovery(format!("ownership uncertain: {e:#}"));
        }
        if let Err(e) = self.activate(&receipt.release, &log, true) {
            let state = releases::read(&self.home)?;
            let mut reason = format!("trial startup failed: {e:#}");
            let resume = match state.phase {
                Phase::StartingTrial => {
                    match restore_starting_trial(&self.home, &state, self.timing.readiness) {
                        Ok(()) => {
                            reason.push_str("; restored the pre-admission backup");
                            true
                        }
                        Err(error) => {
                            reason.push_str(&format!("; pre-admission restore refused: {error:#}"));
                            false
                        }
                    }
                }
                // Admit may have been sent even if its reply was lost. Never
                // replace state after recording the durable Trial intent.
                Phase::Trial => true,
                _ => can_resume,
            };
            return self.failed_trial(receipt, reason, true, resume);
        }
        Ok(())
    }

    fn rehearse(&mut self, state: &Journal, receipt: &Receipt, log: &Path) -> Result<()> {
        let scratch = tempfile::tempdir_in(&self.home)?;
        let data = self.home.join("data");

        snapshot::capture(&data, scratch.path())?;
        let home = &self.home;
        let timeout = self.timing.readiness;
        // The old server must also be able to use state after the new build
        // has made representative writes to the same disposable copy.
        thread::scope(|scope| {
            let check = scope.spawn(|| -> Result<()> {
                for build in std::iter::once(&receipt.release).chain(state.confirmed.as_ref()) {
                    let mut test = Server::launch(home, scratch.path(), build, log, 0, true)?;
                    ensure!(
                        test.probe(timeout)? && test.probe(timeout)?,
                        "scheduler stalled in rehearsal"
                    );
                }
                Ok(())
            });
            while !check.is_finished() {
                local::serve(home, self.live.as_mut(), state.generation, timeout)?;
                sleep(Duration::from_millis(10));
            }
            check
                .join()
                .map_err(|_| anyhow::anyhow!("rehearsal thread failed"))?
        })
    }

    fn prepare(&mut self, receipt: &Receipt) -> Result<()> {
        change(&self.home, |j| {
            j.phase = Phase::Draining;
            Ok(())
        })?;
        if let Some(server) = self.live.as_mut() {
            // An explicitly deferred drain must leave the old leases and
            // server intact. Loss of the control channel is reconciled by the
            // next health check; do not start a competing process.
            server.control(Request::Drain, self.timing.readiness)?;
            let drained = self.live.take();
            change(&self.home, |j| {
                j.phase = Phase::Preparing;
                Ok(())
            })?;
            #[cfg(test)]
            transition_fault_hook::pause(&self.home, "preparing");
            snapshot::publish(
                &self.home.join("data"),
                &self.home.join("backups"),
                &receipt.id,
            )?;
            drop(drained);
        }
        Ok(())
    }

    fn failed_trial(
        &mut self,
        receipt: &Receipt,
        reason: String,
        quarantine: bool,
        resume: bool,
    ) -> Result<()> {
        diagnose(&self.home, &receipt.log, &reason);
        change(&self.home, |j| {
            j.reject(reason, quarantine);
            j.phase = if !resume {
                if j.phase == Phase::StartingTrial {
                    j.restore_blocked = true;
                }
                Phase::Recovery
            } else if self.live.is_some() {
                Phase::Running
            } else {
                Phase::Idle
            };
            j.pid = self.live.as_ref().map(Server::pid);
            Ok(())
        })?;
        // This shared path never restores state. A live trial may already
        // have acknowledged edits to the current database.
        self.resume()
    }
}

#[cfg(test)]
#[path = "supervisor/storage_tests.rs"]
mod storage_tests;
