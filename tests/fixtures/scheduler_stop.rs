//! Test-only rendezvous with the server's actual scheduler thread.
use anyhow::{Result, ensure};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    time::Duration,
};

pub const ARM_FILE: &str = "test-stop-scheduler-on-board";
// Each fixture process runs a single server. An on-disk arm alone does not
// affect probes: only an admitted Board request trips the fault.
static STOP: AtomicBool = AtomicBool::new(false);

pub fn armed() -> bool {
    STOP.load(Ordering::SeqCst)
}

pub fn before_board(scheduler: &Sender<Sender<u64>>) -> Result<()> {
    if !Path::new(ARM_FILE).try_exists()? {
        return Ok(());
    }
    STOP.store(true, Ordering::SeqCst);
    // Wake the real scheduler and wait for it to close its inbox without
    // sending a tick. Only then let the unchanged board handler read SQLite.
    let (reply, ack) = mpsc::channel();
    scheduler.send(reply)?;
    ensure!(
        matches!(
            ack.recv_timeout(Duration::from_secs(2)),
            Err(RecvTimeoutError::Disconnected)
        ),
        "scheduler did not acknowledge the injected stop"
    );
    fs::remove_file(ARM_FILE)?;
    Ok(())
}
