//! Durable, per-card append-only transcript storage.
//!
//! The caller supplies a trusted storage root **outside disposable worktrees**,
//! unique event IDs, timestamps, attribution and appropriately bounded payloads.
//! This crate does not sanitize secrets or authenticate writers: callers must
//! exclude credentials, authorize access and protect the directory from untrusted
//! modification. Checksums detect accidental damage, not malicious tampering.
//! Writers must cooperate using this API and must not replace transcript files.
//!
//! An acknowledged append has been flushed to stable storage. If an append
//! returns an I/O error, its outcome can be uncertain: retry the identical event
//! ID and content. A non-newline-terminated tail is discarded on the next read;
//! any invalid complete record, checksum, sequence or linkage fails closed.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

/// A caller-defined event. IDs must be stable across retries; timestamps are
/// supplied by the caller and are not used to order events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventInput {
    pub event_id: String,
    pub timestamp: String,
    pub conversation_id: String,
    /// An earlier event, including a fork point in another conversation.
    pub parent_event_id: Option<String>,
    pub attempt_id: Option<String>,
    pub actor: String,
    /// For example: message, tool_request, tool_result, context or checkpoint.
    pub kind: String,
    pub operation: Option<Operation>,
    /// Caller-defined, secret-free content or durable attachment references.
    pub payload: Value,
    /// Preserve extensions when older versions read and write records.
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub id: String,
    pub phase: OperationPhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationPhase {
    /// Record the durable intent before dispatching an external action.
    Started,
    /// The outcome was observed, including a failure result.
    Finished,
    /// The result is ambiguous and requires reconciliation; still pending.
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    #[serde(flatten)]
    pub input: EventInput,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingOperation {
    pub id: String,
    pub started: Event,
    pub last_update: Event,
}

#[derive(Serialize, Deserialize)]
struct Record {
    event: Value,
    checksum: String,
}

/// All access to this file is serialized across cooperating threads and processes.
#[derive(Clone, Debug)]
pub struct Transcript {
    path: PathBuf,
}

impl Transcript {
    /// Open the transcript for a card. A card ID is one nonempty path component.
    /// The root must already exist, be trusted and be outside the card's workspace.
    pub fn open(root: impl AsRef<Path>, card_id: &str) -> Result<Self> {
        let mut parts = Path::new(card_id).components();
        ensure!(
            matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none(),
            "invalid card ID"
        );
        let root = root.as_ref();
        ensure!(root.is_dir(), "transcript root must already exist");
        let dir = root.join(card_id);
        match fs::create_dir(&dir) {
            Ok(()) => sync_dir(root)?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => (),
            Err(e) => return Err(e).context("create card transcript directory"),
        }
        let transcript = Self {
            path: dir.join("transcript.jsonl"),
        };
        // Validate and repair while holding the same exclusive lock as appenders.
        transcript.with_locked(|_, _| Ok(()))?;
        Ok(transcript)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append once, or return the original sequence for an identical retry.
    /// Reusing an ID with changed content is an error.
    pub fn append(&self, input: EventInput) -> Result<Event> {
        self.with_locked(|file, state| {
            if let Some(existing) = state.ids.get(&input.event_id) {
                ensure!(
                    existing.input == input,
                    "event ID reused with different content"
                );
                // A previous attempt may have written the record but failed to
                // flush it. A successful retry must make that record durable.
                file.sync_all()
                    .context("flush existing transcript record")?;
                return Ok(existing.clone());
            }
            let sequence = u64::try_from(state.events.len())?
                .checked_add(1)
                .context("transcript sequence overflow")?;
            let event = Event { sequence, input };
            state.apply(event.clone())?;
            let value = serde_json::to_value(&event)?;
            let record = Record {
                checksum: checksum(&value)?,
                event: value,
            };
            let mut bytes = serde_json::to_vec(&record)?;
            bytes.push(b'\n');
            file.seek(SeekFrom::End(0))?;
            file.write_all(&bytes)
                .context("write transcript record; retry with the same event ID")?;
            file.sync_all()
                .context("flush transcript record; retry with the same event ID")?;
            Ok(event)
        })
    }

    /// Returns the complete verified transcript, repairing an interrupted tail.
    pub fn events(&self) -> Result<Vec<Event>> {
        self.with_locked(|_, state| Ok(state.events.clone()))
    }

    /// Operations with no observed final result, including ambiguous outcomes.
    pub fn pending_operations(&self) -> Result<Vec<PendingOperation>> {
        self.with_locked(|_, state| Ok(state.pending.values().cloned().collect()))
    }

    fn with_locked<T>(&self, f: impl FnOnce(&mut File, &mut State) -> Result<T>) -> Result<T> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
            .context("open transcript")?;
        file.lock().context("lock transcript")?;
        // Sync the directory even on reopen: a prior creator might have crashed
        // between creating the file and persisting the directory entry.
        sync_dir(self.path.parent().context("transcript parent missing")?)?;
        let mut state = read_state(&mut file)?;
        let result = f(&mut file, &mut state);
        // Dropping the file releases the lock on all return paths.
        result
    }
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?
        .sync_all()
        .with_context(|| format!("flush directory {}", path.display()))
}

fn checksum(value: &Value) -> Result<String> {
    let hash = Sha256::digest(serde_json::to_vec(value)?);
    Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    ids: HashMap<String, Event>,
    pending: BTreeMap<String, PendingOperation>,
    completed: HashMap<String, ()>,
}

impl State {
    fn apply(&mut self, event: Event) -> Result<()> {
        ensure!(
            event.sequence == u64::try_from(self.events.len())? + 1,
            "non-monotonic transcript sequence"
        );
        let input = &event.input;
        ensure!(
            !input.event_id.is_empty()
                && !input.timestamp.is_empty()
                && !input.conversation_id.is_empty()
                && !input.actor.is_empty()
                && !input.kind.is_empty(),
            "required event field is empty"
        );
        ensure!(
            !self.ids.contains_key(&input.event_id),
            "duplicate event ID in transcript"
        );
        for reserved in [
            "sequence",
            "event_id",
            "timestamp",
            "conversation_id",
            "parent_event_id",
            "attempt_id",
            "actor",
            "kind",
            "operation",
            "payload",
        ] {
            ensure!(
                !input.extra.contains_key(reserved),
                "extension shadows a reserved field"
            );
        }
        if let Some(parent) = &input.parent_event_id {
            ensure!(self.ids.contains_key(parent), "parent event does not exist");
        }
        if let Some(op) = &input.operation {
            ensure!(!op.id.is_empty(), "empty operation ID");
            match op.phase {
                OperationPhase::Started => {
                    ensure!(
                        !self.pending.contains_key(&op.id) && !self.completed.contains_key(&op.id),
                        "operation ID already used"
                    );
                    self.pending.insert(
                        op.id.clone(),
                        PendingOperation {
                            id: op.id.clone(),
                            started: event.clone(),
                            last_update: event.clone(),
                        },
                    );
                }
                OperationPhase::Unresolved => {
                    let pending = self
                        .pending
                        .get_mut(&op.id)
                        .context("unresolved operation has no pending start")?;
                    pending.last_update = event.clone();
                }
                OperationPhase::Finished => {
                    ensure!(
                        self.pending.remove(&op.id).is_some(),
                        "operation result has no pending start"
                    );
                    self.completed.insert(op.id.clone(), ());
                }
            }
        }
        self.ids.insert(input.event_id.clone(), event.clone());
        self.events.push(event);
        Ok(())
    }
}

fn read_state(file: &mut File) -> Result<State> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let complete_len = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
    let mut state = State::default();
    for (index, chunk) in bytes[..complete_len]
        .split_inclusive(|b| *b == b'\n')
        .enumerate()
    {
        let line = &chunk[..chunk.len() - 1];
        ensure!(!line.is_empty(), "empty transcript record");
        let record: Record = serde_json::from_slice(line)
            .with_context(|| format!("invalid transcript record {}", index + 1))?;
        ensure!(
            record.checksum == checksum(&record.event)?,
            "transcript checksum mismatch at record {}",
            index + 1
        );
        let event: Event = serde_json::from_value(record.event)
            .with_context(|| format!("invalid event at record {}", index + 1))?;
        state
            .apply(event)
            .with_context(|| format!("invalid transcript linkage at record {}", index + 1))?;
    }
    if complete_len != bytes.len() {
        file.set_len(u64::try_from(complete_len)?)
            .context("truncate torn transcript tail")?;
        file.sync_all().context("flush recovered transcript")?;
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use tempfile::tempdir;

    fn input(id: &str) -> EventInput {
        EventInput {
            event_id: id.into(),
            timestamp: "2026-12-13T00:00:00Z".into(),
            conversation_id: "main".into(),
            parent_event_id: None,
            attempt_id: Some("attempt-1".into()),
            actor: "agent".into(),
            kind: "message".into(),
            operation: None,
            payload: json!({"text": id}),
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn reopen_fork_and_idempotency() -> Result<()> {
        let dir = tempdir()?;
        let t = Transcript::open(dir.path(), "card")?;
        let one = t.append(input("one"))?;
        assert_eq!(one.sequence, 1);
        assert_eq!(t.append(input("one"))?, one);
        let mut changed = input("one");
        changed.actor = "other".into();
        assert!(t.append(changed).is_err());
        let mut fork = input("fork");
        fork.conversation_id = "followup".into();
        fork.parent_event_id = Some("one".into());
        assert_eq!(t.append(fork.clone())?.sequence, 2);
        let reopened = Transcript::open(dir.path(), "card")?;
        assert_eq!(reopened.events()?.len(), 2);
        assert_eq!(reopened.events()?[1].input, fork);
        let mut orphan = input("orphan");
        orphan.parent_event_id = Some("absent".into());
        assert!(reopened.append(orphan).is_err());
        assert_eq!(reopened.events()?.len(), 2);
        Ok(())
    }

    #[test]
    fn operation_reconciliation_and_id_reuse() -> Result<()> {
        let dir = tempdir()?;
        let t = Transcript::open(dir.path(), "card")?;
        let mut start = input("start");
        start.operation = Some(Operation {
            id: "op".into(),
            phase: OperationPhase::Started,
        });
        t.append(start)?;
        let mut ambiguous = input("ambiguous");
        ambiguous.operation = Some(Operation {
            id: "op".into(),
            phase: OperationPhase::Unresolved,
        });
        t.append(ambiguous)?;
        let reopened = Transcript::open(dir.path(), "card")?;
        let pending = reopened.pending_operations()?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].started.input.event_id, "start");
        assert_eq!(pending[0].last_update.input.event_id, "ambiguous");
        let mut done = input("done");
        done.operation = Some(Operation {
            id: "op".into(),
            phase: OperationPhase::Finished,
        });
        reopened.append(done)?;
        assert!(reopened.pending_operations()?.is_empty());
        let mut repeated = input("another-start");
        repeated.operation = Some(Operation {
            id: "op".into(),
            phase: OperationPhase::Started,
        });
        assert!(reopened.append(repeated).is_err());
        Ok(())
    }

    #[test]
    fn torn_tail_is_discarded_but_complete_corruption_is_not() -> Result<()> {
        let dir = tempdir()?;
        let t = Transcript::open(dir.path(), "card")?;
        t.append(input("first"))?;
        let good = fs::read(t.path())?;
        let mut file = OpenOptions::new().append(true).open(t.path())?;
        file.write_all(b"{\"event\":{\"sequence\":2")?;
        file.sync_all()?;
        assert_eq!(Transcript::open(dir.path(), "card")?.events()?.len(), 1);
        assert_eq!(fs::read(t.path())?, good);
        file.write_all(b"bad record\npartial")?;
        file.sync_all()?;
        let damaged = fs::read(t.path())?;
        assert!(Transcript::open(dir.path(), "card").is_err());
        assert_eq!(fs::read(t.path())?, damaged);
        Ok(())
    }

    #[test]
    fn checksum_and_blank_record_corruption_are_rejected() -> Result<()> {
        let dir = tempdir()?;
        let t = Transcript::open(dir.path(), "card")?;
        t.append(input("first"))?;
        let mut bytes = fs::read(t.path())?;
        let pos = bytes.windows(5).position(|w| w == b"first").unwrap();
        bytes[pos] = b'F';
        fs::write(t.path(), &bytes)?;
        assert!(t.events().is_err());
        fs::write(t.path(), b"\n")?;
        assert!(t.events().is_err());
        Ok(())
    }

    #[test]
    fn simultaneous_writers_serialize_and_deduplicate() -> Result<()> {
        let dir = tempdir()?;
        let t = Arc::new(Transcript::open(dir.path(), "card")?);
        let barrier = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let t = t.clone();
                let barrier = barrier.clone();
                thread::spawn(move || -> Result<()> {
                    barrier.wait();
                    t.append(input("shared"))?;
                    for i in 0..20 {
                        t.append(input(&format!("{n}-{i}")))?;
                    }
                    Ok(())
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap()?;
        }
        let events = t.events()?;
        assert_eq!(events.len(), 161);
        assert!(
            events
                .iter()
                .enumerate()
                .all(|(i, event)| event.sequence == i as u64 + 1)
        );
        Ok(())
    }

    // Invoked by the parent test as independent processes, exercising the
    // operating system lock rather than just thread synchronization.
    #[test]
    fn process_writer_child() -> Result<()> {
        let Some(root) = std::env::var_os("PANDA_TRANSCRIPT_TEST_ROOT") else {
            return Ok(());
        };
        let writer = std::env::var("PANDA_TRANSCRIPT_TEST_WRITER")?;
        let t = Transcript::open(root, "card")?;
        for i in 0..15 {
            t.append(input(&format!("process-{writer}-{i}")))?;
        }
        Ok(())
    }

    #[test]
    fn independent_processes_serialize() -> Result<()> {
        let dir = tempdir()?;
        let t = Transcript::open(dir.path(), "card")?;
        let exe = std::env::current_exe()?;
        let mut children = Vec::new();
        for n in 0..4 {
            children.push(
                std::process::Command::new(&exe)
                    .args(["--exact", "tests::process_writer_child", "--quiet"])
                    .env("PANDA_TRANSCRIPT_TEST_ROOT", dir.path())
                    .env("PANDA_TRANSCRIPT_TEST_WRITER", n.to_string())
                    .spawn()?,
            );
        }
        for mut child in children {
            assert!(child.wait()?.success());
        }
        let events = t.events()?;
        assert_eq!(events.len(), 60);
        assert!(
            events
                .iter()
                .enumerate()
                .all(|(i, event)| event.sequence == i as u64 + 1)
        );
        Ok(())
    }

    #[test]
    fn rejects_invalid_names_and_field_shadowing() -> Result<()> {
        let dir = tempdir()?;
        for id in ["", ".", "..", "../card", "/card"] {
            assert!(Transcript::open(dir.path(), id).is_err());
        }
        let t = Transcript::open(dir.path(), "card")?;
        let mut bad = input("event");
        bad.extra.insert("sequence".into(), json!(999));
        assert!(t.append(bad).is_err());
        Ok(())
    }
}
