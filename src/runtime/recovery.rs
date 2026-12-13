//! Admission and restart reconciliation, owned by the single writer.
use super::*;

pub fn admit(board: &mut Board, activation: u64, now: i64) -> Result<()> {
    let db = database()?;
    let mut old =
        db.prepare("SELECT digest, lease FROM runtime_sessions WHERE activation <> ?1")?;
    let rows = old
        .query_map([i64::try_from(activation)?], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, encoded) in rows {
        let lease: Claim = serde_json::from_str(&encoded)?;
        let attempts = board.attempts(lease.card_id)?;
        if let Some(last) = attempts.last()
            && last.generation == lease.generation
            && !last.ended
        {
            if last.expires_at > now {
                board.relinquish(&lease, now)?;
            }
            // An interrupted operation may have had external effects. A new
            // lease never implies permission to repeat it.
            let unresolved: Vec<_> = transcript(lease.card_id)?
                .pending_operations()?
                .into_iter()
                .map(|op| op.id)
                .collect();
            let reason = if unresolved.is_empty() {
                "Worker interrupted. Inspect retained workspace before resuming."
            } else {
                "Pending operation requires reconciliation."
            };
            db.execute(
                "INSERT OR REPLACE INTO runtime_queue VALUES(?1,?2,?3)",
                params![lease.card_id, now, reason],
            )?;
            let log = transcript(lease.card_id)?;
            let id = format!("run:{}:{}:interrupted", lease.card_id, lease.generation);
            if !log.events()?.iter().any(|e| e.input.event_id == id) {
                event(
                    &lease,
                    "interrupted",
                    json!({"reason":reason,"unresolved":unresolved}),
                    now,
                )?;
            }
        }
        db.execute("DELETE FROM runtime_sessions WHERE digest=?1", [key])?;
    }
    Ok(())
}

pub fn drain(board: &Board, now: i64) -> Result<()> {
    for card in board.cards()? {
        if let Some(last) = board.attempts(card.id)?.last() {
            ensure!(
                last.ended || last.expires_at <= now,
                "card {} is still executing; defer deployment",
                card.id
            );
        }
    }
    Ok(())
}

/// Only an imported, promoted release whose source is exactly the revision
/// that was integrated and verified can discharge a release assignment.
pub fn confirm(board: &mut Board, id: i64, receipt: &Value, now: i64) -> Result<()> {
    if receipt["outcome"] != "confirmed" || board.get_card(id)?.column == Column::Done {
        return Ok(());
    }
    let db = database()?;
    let task = job(&db, id)?;
    if task.kind != "release" {
        return Ok(());
    }
    let commit = receipt["release"]["source"]
        .as_str()
        .context("release source is required")?;
    let mut integrated = None;
    let mut verified = None;
    for dep in board.dependencies(id)? {
        if let panda_board::Dependency::Delivery { card_id, name } = dep {
            let Some(p) = board.output(card_id, &name)? else {
                return Ok(());
            };
            let value: Value = serde_json::from_str(&p.payload)?;
            if value["commit"] != commit {
                return Ok(());
            }
            match name.as_str() {
                "integrated-revision" => integrated = Some(p),
                "verification-result" if value["verdict"] == "passed" => verified = Some(p),
                _ => return Ok(()),
            }
        }
    }
    let (Some(integrated), Some(verified)) = (integrated, verified) else {
        return Ok(());
    };
    ensure!(
        verified
            .inputs
            .iter()
            .any(|i| i.product_id == integrated.id && i.revision == integrated.revision),
        "verification references a different build"
    );
    if !board.eligibility(id, now)?.eligible {
        return Ok(());
    }
    let skill = panda_skills::builtin("system/release")?;
    let lease = board.claim(id, "supervisor", now, TTL)?;
    let snapshot = json!({"job": task,"skill":skill,"inputs":[integrated,verified]});
    event(&lease, "assignment", snapshot.clone(), now)?;
    let result = json!({"summary":"Promoted verified revision after supervised trial.","commit":commit,"receipt":receipt});
    finish(board, &lease, &snapshot, result, now)?;
    Ok(())
}
