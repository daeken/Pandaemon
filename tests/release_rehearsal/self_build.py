"""Driver for offline-self-build-rehearsal.sh, not a standalone host command."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tarfile
import time


ROOT = Path(sys.argv[1]).resolve()
ARCHIVED_SHA = sys.argv[2]
WITH_MAC = sys.argv[3] == "1"
WITH_RECOVERY = sys.argv[4] == "1"
REPO = ROOT / "repo"
HOME = ROOT / "panda-home"
TARGET = ROOT / "target"
BIN = TARGET / "release"
COUNT_PATCHES = {
    "src/bin/panda-server.rs": (
        "if let Some(parent) = child.parent_id\n            && child.column != Column::Ideas\n        {",
        "if let Some(parent) = child.parent_id {",
    ),
    "crates/board/src/lib.rs": (
        "COUNT(CASE WHEN c.column_name!='ideas' THEN 1 END)", "COUNT(c.id)",
    ),
}


def progress(message):
    print(message, file=sys.stderr, flush=True)


def stop_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait(timeout=10)


class Supervisor:
    def __init__(self, log):
        self.log = log
        self.start()

    def start(self):
        self.process = subprocess.Popen(
            [BIN / "panda-supervisor", "--home", HOME, "--readiness-ms", "8000",
             "--probe-ms", "250", "--trial-ms", "4500"],
            cwd=ROOT, stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log,
            start_new_session=True,
        )

    def poll(self):
        return self.process.poll()

    def stop(self):
        stop_group(self.process)

    def restart(self):
        self.stop()
        self.start()


def run(*args, cwd=ROOT, timeout=60, log=None, input=None, keep_stdout=False, env=None):
    with subprocess.Popen(args, cwd=cwd, text=True, start_new_session=True, env=env,
                          stdin=subprocess.PIPE if input is not None else subprocess.DEVNULL,
                          stdout=log if log and not keep_stdout else subprocess.PIPE,
                          stderr=log if log else subprocess.PIPE) as process:
        try:
            stdout, stderr = process.communicate(input, timeout=timeout)
            if process.returncode != 0:
                raise RuntimeError(f"{args!r} exited {process.returncode}: {stderr}")
        except BaseException:
            stop_group(process)
            if log:
                progress(Path(log.name).read_text(errors="replace")[-10000:])
            raise
        return stdout


def git(*args, cwd=REPO):
    return run("git", *args, cwd=cwd).strip()


def patch(repo, filepath, old, new):
    path = repo / filepath
    source = path.read_text()
    assert source.count(old) == 1, f"fixture anchor changed: {filepath}"
    path.write_text(source.replace(old, new))


def build(repo, *bins):
    with (ROOT / "build.log").open("w") as log:
        args = [arg for name in bins for arg in ("--bin", name)]
        run("cargo", "build", "--release", "--offline", "--locked", *args,
            cwd=repo, timeout=900, log=log)
    assert git("status", "--porcelain", "--untracked-files=all", cwd=repo) == ""


def cli(*args, timeout=30, log=None):
    out = run(BIN / "panda", "--home", HOME, *map(str, args), timeout=timeout, log=log)
    return json.loads(out) if out and out.strip() else None


def wait(label, predicate, supervisor):
    deadline = time.monotonic() + 40
    while True:
        status = cli("status")
        if predicate(status):
            return status
        assert supervisor.poll() is None, f"supervisor exited: {status}"
        assert time.monotonic() < deadline, f"{label}: {status}"
        time.sleep(0.05)


def running(imported):
    return lambda s: s["phase"] == "running" and imported in s["imported"]


def digest(binary):
    h = hashlib.sha256()
    with binary.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def install(binary, deployment, sha, card=None):
    association = [] if card is None else ["--card", card]
    receipt = cli("deploy", binary, "--id", deployment, "--source", sha,
                  "--sha256", digest(binary), *association)
    assert receipt["release"] == {"sha256": digest(binary), "source": sha}, receipt
    return receipt


def history(id):
    return cli("history", id)


def product(board, key, name):
    [row] = [c for c in board["cards"] if c["key"] == key]
    [p] = [p for p in history(row["id"])["products"]
           if p["card_id"] == row["id"] and p["name"] == name]
    return p


def payload(product):
    return json.loads(product["payload"])


def pin(product):
    return {"product_id": product["id"], "revision": product["revision"]}


def row(board, id):
    assert board["truncated"] == 0
    [result] = [c for c in board["cards"] if c["id"] == id]
    return result


def keyed(board, key):
    [result] = [c for c in board["cards"] if c["key"] == key]
    return result


def counts(card):
    return [card["completed_children"], card["total_children"]]


def add(parent, title, column="backlog"):
    return cli("add", parent, "--title", title, "--actor", "Fixture", "--column", column)


def log_for(receipt):
    log = (HOME / receipt["log"]).resolve(strict=True)
    assert log.parent == HOME / "logs", receipt
    return log.read_bytes()


def release_events(snapshot):
    return [e["payload"] for e in snapshot["events"] if e["kind"] == "release_result"]


def fallback_readback(release, generation):
    # The supervisor already rehearses both binaries on its own isolated copy.
    # Independently read the post-promotion state using the *retained* binary,
    # without changing the supervisor's confirmed release or installing anything.
    copied = ROOT / "fallback-readback"
    copied.mkdir()
    with sqlite3.connect((HOME / "data/board.sqlite").as_uri() + "?mode=ro", uri=True) as live:
        with sqlite3.connect(copied / "board.sqlite") as dest:
            live.backup(dest)
            assert dest.execute("PRAGMA quick_check").fetchone() == ("ok",)
    binary = HOME / "releases" / release["sha256"] / "panda-server"
    assert digest(binary) == release["sha256"]
    health, board = map(json.loads, run(binary, "--generation", str(generation), cwd=copied,
                                        input='"Probe"\n"Board"\n').splitlines())
    assert health["Health"]["sha256"] == release["sha256"]
    assert health["Health"]["generation"] == generation
    return board["Card"]


def prepare():
    assert ROOT.parent == Path("/private/tmp") and ROOT.name.startswith("panda-self-build.")
    assert Path(os.environ["HOME"]) == ROOT / "home" and os.environ["CARGO_NET_OFFLINE"] == "true"
    REPO.mkdir()
    with tarfile.open(ROOT / "source.tar") as archive:
        entries = archive.getmembers()
        for member in entries:
            name = Path(member.name)
            assert not name.is_absolute() and ".." not in name.parts
            assert member.isdir() or member.isfile(), member.name
        archive.extractall(REPO, members=entries)
    git("init", "-q", "--template=")
    git("config", "user.name", "Disposable rehearsal")
    git("config", "user.email", "rehearsal@example.invalid")
    git("add", "--all")
    git("commit", "-qm", f"Allowlisted archive of {ARCHIVED_SHA}")
    git("tag", "rehearsal-correct")
    for path, (good, old) in COUNT_PATCHES.items():
        patch(REPO, path, good, old)
    git("commit", "-qam", "Seed a pre-fix denominator that includes Ideas")
    base = git("rev-parse", "HEAD")
    progress(f"Building prior server, CLI and supervisor from {base}")
    build(REPO, "panda", "panda-supervisor", "panda-server")
    prior_binary = ROOT / "prior-server"
    shutil.copy2(BIN / "panda-server", prior_binary)
    broken = ROOT / "broken"
    git("worktree", "add", "-q", "--detach", broken, base)
    patch(broken, "src/bin/panda-server.rs", "        self.tick = tick;\n        Ok(Reply::Health {",
          "        // Disposable fixture: a responsive process reports stale ticks only after Admit.\n"
          "        if !self.admitted || self.tick < 8 { self.tick = tick; }\n"
          "        let tick = self.tick;\n        Ok(Reply::Health {")
    git("commit", "-qam", "Freeze health ticks only after live admission", cwd=broken)
    bad_sha = git("rev-parse", "HEAD", cwd=broken)
    progress(f"Building intentional trial fault from {bad_sha}")
    build(broken, "panda-server")
    bad_binary = ROOT / "bad-server"
    shutil.copy2(BIN / "panda-server", bad_binary)
    (ROOT / "self_build_worker.py").chmod(0o700)
    (ROOT / "worker-config.json").write_text(json.dumps({
        "count_paths": list(COUNT_PATCHES),
        "allow_implementation": not WITH_RECOVERY,
        "env": {k: v for k, v in os.environ.items()
                if k == "PATH" or k.startswith(("CARGO_", "GIT_"))},
    }))
    assert not git("remote")
    return base, prior_binary, bad_sha, bad_binary


def build_native_writer():
    with (ROOT / "native-build.log").open("w") as log:
        messages = run("cargo", "test", "--offline", "--locked", "--lib", "--no-run",
                       "--message-format=json,json-render-diagnostics", cwd=REPO, timeout=900,
                       log=log, keep_stdout=True)
    [writer] = [Path(m["executable"]) for m in map(json.loads, messages.splitlines())
                if m["reason"] == "compiler-artifact" and m.get("executable")
                and m["target"]["name"] == "pandaemon" and m["profile"]["test"]]
    return writer


def rejected(*args, message, env=None):
    response = subprocess.run([BIN / "panda", "--home", HOME, *map(str, args)], cwd=ROOT,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              env=env, timeout=30)
    assert response.returncode > 0 and message in response.stderr, response.stderr
    return message


def prepare_reviewed_graph(feature_id):
    # Use real tickets so the approved definition retains its typed rule marker.
    for key in ("feature-plan", "definition", "approval", "revision", "approval"):
        [card] = [c for c in cli("board")["cards"] if c["key"] == key and c["parent_id"] == feature_id
                  and c["column"] == "Backlog" and c["reasons"] == []]
        ticket = ROOT / "preparation-ticket"
        assignment = cli("next", "--card", card["id"], "--ticket", ticket, "--worker", "terra-local")
        assert assignment["card"]["id"] == card["id"]
        result = ROOT / "preparation-result.json"
        result.write_text(run(ROOT / "self_build_worker.py", "--prepare-result", input=json.dumps(assignment)))
        cli("deliver", "--ticket", ticket, "--file", result)
        ticket.unlink()


def recover_implementation(sup, initial, base, feature_id, writer_binary):
    card = keyed(cli("board"), "implement")
    card_id = card["id"]
    ticket = ROOT / "implementation-ticket"
    assignment = cli("next", "--card", card_id, "--ticket", ticket, "--worker", "terra-local")
    (ROOT / "native-turns.json").write_text(json.dumps({
        "base": base, "assignment": assignment,
        "turns": [{"tool": "replace", "path": path, "old": old, "new": good}
                  for path, (good, old) in COUNT_PATCHES.items()],
    }))
    workdir = HOME / "workspaces" / f"card-{card_id}"
    path = workdir / "worktree"
    marker = HOME / "runner-pending" / str(card_id)
    stale_result = ROOT / "stale-result.json"
    stale_result.write_text(json.dumps({"summary": "must not deliver", "commit": base}))
    stale_args = ("deliver", "--ticket", ticket, "--file", stale_result)
    # Resume deliberately rejects all ambient GIT_*; HOME remains empty and
    # the wrapper still denies network and reads of the operator configuration.
    resume_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}

    def resume_args(commit):
        return ("resume-implementation", "--card", card_id, "--feature-card", feature_id,
                "--repo", REPO, "--base", base, "--commit", commit, "--confirm-reviewed",
                "--summary", "Reviewed the exact two count fixes against the approved scope; tests pending.")

    def review_retained_diff():
        assert git("rev-parse", "HEAD", cwd=path) == base
        assert git("diff", "--cached", "--name-only", cwd=path) == ""
        status = git_bytes("status", "--porcelain", "--untracked-files=all", cwd=path).decode().splitlines()
        assert status == [f" M {p}" for p in sorted(COUNT_PATCHES)], status
        for name in COUNT_PATCHES:
            assert (path / name).read_bytes() == git_bytes("show", f"rehearsal-correct:{name}")

    progress(f"Interrupting native implementation card #{card_id} after real file-tool edits")
    with (ROOT / "native-writer.log").open("w+") as log:
        writer = subprocess.Popen(
            [writer_binary, "--ignored", "--exact", "runner::self_build_recovery::interrupted_writer", "--nocapture"],
            cwd=ROOT, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
            env=os.environ | {"PANDA_SELF_BUILD_RECOVERY_ROOT": str(ROOT)}, start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 30
            while not (ROOT / "native-edited").exists():
                assert writer.poll() is None, "native test writer exited before acknowledging the edits"
                assert time.monotonic() < deadline, "native test writer did not acknowledge the edits"
                time.sleep(0.05)
            review_retained_diff()
            marker_bytes = marker.read_bytes()
            assert marker_bytes.endswith(f"native-implementation-v1:1:{assignment['card']['revision']}:{base}\n".encode())
            active = history(card_id)
            [original] = active["attempts"]
            assert original["generation"] == 1 and not original["ended"] and active["products"] == []
            sup.restart()
            restarted = wait("supervised implementation fence", lambda s: s["phase"] == "running"
                             and s["generation"] > initial["generation"], sup)
            assert restarted["confirmed"] == initial["confirmed"] and restarted["pid"] != initial["pid"]
            fenced = history(card_id)
            assert fenced["card"]["column"] == "Backlog" and fenced["products"] == []
            assert fenced["attempts"] == [original | {"ended": True}]
            [interrupted] = [e for e in fenced["events"] if e["kind"] == "interrupted"]
            assert interrupted["attempt_id"] == f"{card_id}:1" and interrupted["payload"]["unresolved"] == []
            stale_denial = rejected(*stale_args, message="unknown or fenced session")
            assert writer.poll() is None
            # The validly shaped placeholder SHA must never be examined while
            # the writer owns the real lock. No state/marker may change.
            lock_denial = rejected(*resume_args("a" * len(base)), message="writer has not exited", env=resume_env)
            assert history(card_id) == fenced and marker.read_bytes() == marker_bytes
        except BaseException:
            log.seek(0)
            progress(log.read()[-10000:])
            raise
        finally:
            stop_group(writer)
    assert writer.returncode == -signal.SIGKILL
    try:
        os.killpg(writer.pid, 0)
    except ProcessLookupError:
        pass
    else:
        raise AssertionError("fenced native writer process group survived shutdown")

    review_retained_diff()
    git("add", "--", *COUNT_PATCHES, cwd=path)
    git("commit", "-qm", "Reviewed retained direct-child count fixes", cwd=path)
    commit = git("rev-parse", "HEAD", cwd=path)
    assert git("rev-list", "--parents", "-n1", commit, cwd=path) == f"{commit} {base}"
    assert not git("diff", "--exit-code", "rehearsal-correct", commit, cwd=path)
    registration = json.loads((workdir / "registration.json").read_text())
    git("update-ref", registration["git_ref"], commit, base, cwd=path)
    receipt = json.loads(run(BIN / "panda", "--home", HOME, *map(str, resume_args(commit)), env=resume_env))
    done = history(card_id)
    first, second = done["attempts"]
    [recovered] = done["products"]
    assert done["card"]["column"] == "Done"
    assert receipt == {"card": card_id, "feature_card": feature_id, "commit": commit,
                       "product_id": recovered["id"], "product_revision": recovered["revision"]}
    assert first == original | {"ended": True} and second["generation"] == 2 and second["ended"]
    assert first["inputs"] == second["inputs"] == recovered["inputs"]
    assert recovered["creator"] == "panda-resume-implementation"
    assert payload(recovered)["commit"] == commit
    assert payload(recovered)["recovery"] == {"version": 1, "method": "operator-reviewed-retained-commit",
                                              "base": base, "original_generation": 1}
    assert not marker.exists()
    assert (HOME / "runner-pending-archive" / f"{card_id}-2-{commit}").read_bytes() == marker_bytes
    assert rejected(*stale_args, message=stale_denial) == stale_denial and history(card_id) == done
    ticket.unlink()
    return restarted, {"history_after_fence": fenced, "history_after_resume": done,
                       "resume_receipt": receipt,
                       "writer_exit": writer.returncode, "writer_group_gone": True,
                       "marker_archived": marker_bytes.decode(), "stale_denial": stale_denial,
                       "lock_denial": lock_denial}


def git_bytes(*args, cwd=REPO):
    return subprocess.check_output(["git", *args], cwd=cwd, timeout=30)


def verify_integration(card, integration):
    sha = payload(integration)["commit"]
    assert len(sha) == 40 and git("rev-parse", "--verify", f"{sha}^{{commit}}") == sha
    # Separate from the integration worktree, with build output and data also
    # outside both worktrees and away from the supervised rehearsal home.
    checkout = ROOT / "verified-checkout"
    git("worktree", "add", "-q", "--detach", checkout, sha)
    ticket = ROOT / "verification-ticket"
    assignment = cli("next", "--card", card["id"], "--ticket", ticket, "--worker", "offline-count-verifier")
    assert assignment["card"]["id"] == card["id"] and integration in assignment["inputs"]
    evidence = run(ROOT / "self_build_worker.py", "--verify-result", cwd=checkout,
                   input=json.dumps(assignment), timeout=570)
    assert git("rev-parse", "HEAD", cwd=checkout) == sha
    assert not git("status", "--porcelain", "--untracked-files=all", cwd=checkout)
    result = ROOT / "verification-result.json"
    result.write_text(evidence)
    cli("deliver", "--ticket", ticket, "--file", result)
    ticket.unlink()


def historical_cases(reads, definition, review):
    rule = {"id": "direct_committed_children", "definition": pin(definition), "review": pin(review)}
    assert payload(definition)["count_rules_v1"] == [rule["id"]]
    assert pin(definition) in review["inputs"]
    cases = []
    for fixture, column, contribution in zip(reads["parents"], ("Ideas", "Done"), (0, 1)):
        parent, subject = fixture["id"], fixture["subject"]
        board = reads["board"]
        assert row(board, subject)["column"] == column and row(board, subject)["parent_id"] == parent
        completed, committed = counts(row(board, parent))
        assert [completed, committed] == counts(fixture["single_card"]) == [contribution] * 2
        cases.append({"rule": rule, "lineage": [parent, subject], "column": column,
                      "expected": {"completed": bool(contribution), "committed": bool(contribution)},
                      "observed": {"completed": bool(completed), "committed": bool(committed)}})
    assert len(cases) == len(reads["parents"]) == 2
    return cases


def rehearse(sup, base, prior_binary, bad_sha, bad_binary, writer_binary):
    wait("supervisor startup", lambda s: s["supervisor_running"], sup)
    prior = install(prior_binary, "prior", base)
    initial = wait("prior activation", lambda s: s["phase"] == "running"
                   and s.get("confirmed") == prior["release"], sup)
    initial_generation = initial["generation"]
    feature = cli("feature", "--id", "guarded-counts", "--title",
                  "Count only direct committed children in Board; Done counts regardless of verdict.",
                  "--actor", "Fixture", "--release")
    for i in range(7):
        add(1, f"Root Idea {i + 1}", "ideas")
    prepare_reviewed_graph(feature["feature"])
    recovery = None
    if writer_binary:
        initial, recovery = recover_implementation(sup, initial, base, feature["feature"], writer_binary)
    active_generation = initial["generation"]
    # Hold verification out of the ordinary runner, whose model result parser
    # does not pass through the v1 evidence fields. Keep real runner integration.
    verifier = keyed(cli("board"), "verify")
    assert verifier["pause"] == "Inherit"
    paused = cli("update", verifier["id"], "--revision", verifier["revision"],
                 "--pause", "paused", "--actor", "Fixture")
    progress("Running guarded work graph through integration")
    try:
        with (ROOT / "worker.log").open("w") as log:
            cli("run", "--repo", REPO, "--base", base, "--codex", ROOT / "self_build_worker.py",
                "--once", timeout=700, log=log)
        integrated_graph = cli("board")
        integration = product(integrated_graph, "integrate", "integrated-revision")
        current = row(integrated_graph, verifier["id"])
        assert current["pause"] == "Paused" and current["revision"] == paused["revision"]
        assert not history(verifier["id"])["attempts"]
        verifier = cli("update", paused["id"], "--revision", paused["revision"],
                       "--pause", "inherit", "--actor", "Fixture")
        assert verifier["column"] == "Backlog" and verifier["reasons"] == []
        progress(f"Measuring historical counts in verification checkout {payload(integration)['commit']}")
        verify_integration(verifier, integration)
        graph = cli("board")
        release = keyed(graph, "release")
        verification = product(graph, "verify", "verification-result")
    except Exception:
        for log in (ROOT / "worker.log", ROOT / "verification.log"):
            if log.exists():
                progress(log.read_text(errors="replace")[-10000:])
        raise
    release_id, feature_id = release["id"], release["parent_id"]
    assert release["column"] == "Backlog" and release["reasons"] == []
    assert feature_id == feature["feature"]
    plan = product(graph, "feature-plan", "work-graph")
    definition = product(graph, "revision", "revised-work")
    approvals = [p for c in graph["cards"] if c["key"] == "approval" and c["parent_id"] == feature_id
                 for p in history(c["id"])["products"] if p["card_id"] == c["id"]]
    [review] = [p for p in approvals if p["name"] == "approved-specification"]
    [challenge] = [p for p in approvals if p["name"] == "review"]
    assert {p["product_id"] for p in review["inputs"]} == {definition["id"], plan["id"], challenge["id"]}
    assert payload(review)["verdict"] == "approved" and payload(challenge)["verdict"] == "changes_requested"
    assert payload(review)["created_cards"] == [keyed(graph, key)["id"]
                                               for key in ("implement", "integrate", "verify", "release")]
    for work in (integration, verification):
        for upstream in (definition, review, plan):
            assert pin(upstream) in work["inputs"]
    sha = payload(integration)["commit"]
    assert sha not in (base, bad_sha, ARCHIVED_SHA)
    assert pin(integration) in verification["inputs"] and pin(review) in verification["inputs"]
    assert payload(verification)["commit"] == sha and payload(verification)["verdict"] == "passed"
    count_reads = json.loads((ROOT / "historical-count-reads.json").read_text())
    attested_cases = historical_cases(count_reads, definition, review)
    assert payload(verification)["count_cases_v1"] == attested_cases
    assert git("diff", "--name-only", base, sha).splitlines() == sorted(COUNT_PATCHES)
    if recovery:
        recovered_implementation, = recovery["history_after_resume"]["products"]
        assert product(graph, "implement", "implementation") == recovered_implementation
        assert pin(recovered_implementation) in integration["inputs"]
        assert {p["product_id"] for p in integration["inputs"]} == {
            p["id"] for p in (plan, definition, review, recovered_implementation)}
        integrated_path = HOME / "workspaces" / f"card-{integration['card_id']}" / "worktree"
        assert git("rev-list", "--parents", "-n1", sha, cwd=integrated_path) == f"{sha} {base}"
        assert sha != payload(recovered_implementation)["commit"]
        assert not git("diff", "--exit-code", payload(recovered_implementation)["commit"], sha)
        assert git("rev-parse", "HEAD", cwd=integrated_path) == sha
        assert not git("status", "--porcelain", "--untracked-files=all", cwd=integrated_path)
        recovery["readmitted_generation"] = active_generation


    idea = add(feature_id, "Idea excluded from direct count", "ideas")["id"]
    challenge_id = challenge["card_id"]
    leaf = add(challenge_id, "Nested committed child")["id"]
    before = cli("board")
    assert row(before, challenge_id)["column"] == "Done"
    assert row(before, idea)["parent_id"] == feature_id and row(before, idea)["column"] == "Ideas"
    assert row(before, leaf)["parent_id"] == challenge_id and row(before, leaf)["column"] == "Backlog"
    assert counts(row(before, feature_id)) == [8, 10]
    assert counts(row(before, 1)) == [0, 8]
    assert counts(cli("show")) == [0, 8]
    assert counts(history(feature_id)["card"]) == [8, 10]

    progress(f"Deploying real broken server {bad_sha}; observing trial and automatic rollback")
    bad = install(bad_binary, "trial-fault", bad_sha, release_id)
    trial = wait("bad live trial", lambda s: s["phase"] == "trial" and s["pending"] == bad["id"], sup)
    assert trial["generation"] == active_generation + 1
    assert trial["pid"] != initial["pid"]
    recovered = wait("automatic rollback and import", running(bad["id"]), sup)
    failure = recovered["deployments"][bad["id"]]
    assert failure["card"] == str(release_id) and failure["release"] == bad["release"]
    assert failure["outcome"] == "failed", failure
    assert failure["reason"] == "scheduler failed to advance for three probes", failure
    assert failure["release"]["sha256"] in recovered["rejected"]
    assert recovered["generation"] == active_generation + 2
    assert recovered["confirmed"] == prior["release"] and recovered["pid"] != trial["pid"]
    after_rollback = cli("board")
    assert after_rollback == before
    failed_event = {"deployment": bad["id"], "evidence": failure}
    rollback_history = history(release_id)
    assert release_events(rollback_history) == [failed_event]
    failed_log = log_for(failure)
    assert failure["reason"].encode() in failed_log

    progress(f"Shipping pinned verified server {sha}")
    def ship():
        with (ROOT / "ship.log").open("w") as log:
            return json.loads(run(BIN / "panda", "--home", HOME, "ship", "--repo", REPO,
                                  "--card", str(release_id), "--wait", timeout=900,
                                  log=log, keep_stdout=True))

    success = ship()
    direct_pins = [pin(p) for p in sorted((plan, integration, verification), key=lambda p: p["id"])]
    binding = json.dumps(["release-evidence-v1", release_id, sha, direct_pins], separators=(",", ":"))
    assert success["id"] == f"card-{release_id}-evidence-" + hashlib.sha256(binding.encode()).hexdigest()
    shipped = wait("verified promotion and import", running(success["id"]), sup)
    assert shipped["deployments"][success["id"]] == success
    assert success["card"] == str(release_id) and success["outcome"] == "confirmed", success
    assert success["release"]["source"] == sha
    assert shipped["confirmed"] == success["release"] and shipped["fallback"] == prior["release"]
    assert shipped["generation"] == recovered["generation"] + 1
    good_binary = HOME / "builds" / sha / "release/panda-server"
    assert success["release"]["sha256"] == digest(good_binary)
    assert len({r["release"]["sha256"] for r in (prior, failure, success)}) == 3
    assert shipped["deployments"][bad["id"]] == failure and log_for(failure) == failed_log
    promoted_history = history(release_id)
    events = release_events(promoted_history)
    assert events == [failed_event, {"deployment": success["id"], "evidence": success}]
    after = cli("board")
    assert row(after, release_id)["column"] == "Done"
    delivered = product(after, "release", "release-result")
    assert payload(delivered)["receipt"] == success and payload(delivered)["commit"] == sha
    assert delivered["inputs"] == direct_pins
    assert ship() == success and release_events(history(release_id)) == events
    assert counts(cli("show")) == [0, 1]
    assert counts(history(feature_id)["card"]) == [9, 9]
    implementation = product(after, "implement", "implementation")
    closed_answer = cli("ask", implementation["card_id"], "--message",
                        "What count cases were measured in the cited verification fixture?")
    answer = closed_answer["answer"]["payload"]
    [reviewed] = answer["trace"]["reviewed_definitions"]
    [checked] = answer["trace"]["verifications"]
    assert answer["trace"]["version"] == 1
    assert checked["historical_count_evidence"] == {
        "version": 1, "provenance": "verifier_attested", "cases": attested_cases,
    }
    assert "count_cases_v1" not in json.dumps(answer)
    for citation, expected in ((reviewed["definition"], definition), (reviewed["review"], review),
                               (answer["trace"]["implementation"], implementation),
                               (checked["integration"], integration), (checked["verification"], verification)):
        assert {k: citation[k] for k in pin(expected)} == pin(expected)
        assert citation["card_id"] == expected["card_id"] and citation["inputs"] == expected["inputs"]
        recorded = payload(expected)
        if expected == verification:
            del recorded["count_cases_v1"]
        assert citation["result"] == recorded
    assert sha in answer["answer"] and "cannot establish why a particular descendant counted" in answer["answer"]
    for case in attested_cases:
        parent, subject = case["lineage"]
        assert f"{parent} → {subject}" in answer["answer"]
    assert "excluded because it was in Ideas" in answer["answer"]
    assert "included in both counts because it was a direct Done child" in answer["answer"]

    # Concrete cases from the same real board, not just the release's completion.
    cases = [
        ("Root: one open direct child; seven Ideas; all completed cards are indirect", 1, [0, 8], [0, 1]),
        ("Feature: adverse Done counts; Ideas and nested Backlog do not; release closes", feature_id, [8, 10], [9, 9]),
        ("Challenge (Done with changes_requested): one open direct child", challenge_id, [0, 1], [0, 1]),
        ("Idea leaf", idea, [0, 0], [0, 0]),
        ("Nested Backlog leaf", leaf, [0, 0], [0, 0]),
    ]
    matrix = []
    for description, id, old, good in cases:
        a, b = row(before, id), row(after, id)
        assert counts(a) == old and counts(b) == good, (description, a, b)
        assert {k: v for k, v in a.items() if k not in ("completed_children", "total_children")} == {
            k: v for k, v in b.items() if k not in ("completed_children", "total_children")
        }, (description, a, b)
        matrix.append({"case": description, "before": a, "after": b})
    assert [c["id"] for c in before["cards"]] == [c["id"] for c in after["cards"]]
    sentinel = "Acknowledged by the corrected server"
    acknowledged = cli("update", leaf, "--revision", row(after, leaf)["revision"],
                       "--title", sentinel, "--actor", "Fixture")
    assert acknowledged["title"] == sentinel
    fallback_board = fallback_readback(prior["release"], shipped["generation"] + 1)
    assert row(fallback_board, leaf) == acknowledged
    assert row(fallback_board, release_id)["column"] == "Done"
    assert counts(row(fallback_board, 1)) == [0, 8]
    assert cli("status")["confirmed"] == success["release"]
    assert git("rev-parse", "HEAD") == base and git("status", "--porcelain") == ""
    assert not git("remote")
    if WITH_MAC:
        # Transfer the actual CLI response shapes, not rows synthesized for Swift.
        write_mac_inputs(before, after_rollback, after, rollback_history, promoted_history,
                         closed_answer, feature_id, [definition, review, implementation, integration, verification],
                         failure, success, attested_cases)
    return {
        "archive_revision": ARCHIVED_SHA, "rustc": run("rustc", "--version").strip(),
        **({"implementation_recovery": recovery} if recovery else {}),
        "generations": {"prior": initial_generation, "bad_trial": trial["generation"],
                        "recovered": recovered["generation"], "shipped": shipped["generation"]},
        "prior": initial["deployments"][prior["id"]], "failure": failure, "success": success,
        "fallback": shipped["fallback"], "failure_log": failed_log.decode(), "release_events": events,
        "products": {"plan": plan, "revision": definition, "review": review, "challenge": challenge,
                     "integration": integration, "verification": verification, "release": delivered},
        "count_cases": matrix, "fallback_readback": row(fallback_board, leaf), "closed_card_answer": answer,
        "historical_count_reads": {"commit": sha, **count_reads},
        "verification_log": (ROOT / "verification.log").read_text(),
    }


def write_mac_inputs(before, rollback, after, rollback_history, promoted_history,
                     answer, feature_id, citations, failure, success, attested_cases):
    inputs = ROOT / "mac-inputs"
    inputs.mkdir()
    for name, value in {
        "before": before, "rollback": rollback, "after": after,
        "rollback-history": rollback_history, "promoted-history": promoted_history, "answer": answer,
        "expected": {"feature": feature_id, "citations": [pin(p) | {"card_id": p["card_id"]} for p in citations],
                     "failure": failure, "success": success, "historical_cases": attested_cases},
    }.items():
        (inputs / f"{name}.json").write_text(json.dumps(value), encoding="utf-8")


def build_mac():
    progress("Compiling the offscreen Mac rehearsal harness")
    mac_src = ROOT / "mac-src"
    mac_src.mkdir()
    run("/usr/bin/tar", "-xf", ROOT / "mac.tar", "-C", mac_src)
    build = ROOT / "swift-build"
    build.mkdir()
    # SwiftUI macros on newer SDKs cannot acquire a nested sandbox. They and
    # all other compiler subprocesses inherit the wrapper's sandbox instead.
    compiler = run("/usr/bin/xcrun", "--no-cache", "--find", "swiftc").strip()
    sdk = run("/usr/bin/xcrun", "--no-cache", "--sdk", "macosx", "--show-sdk-path").strip()
    swiftc = [compiler, "-sdk", sdk, "-disable-sandbox", "-module-cache-path", build / "modules", "-parse-as-library"]
    # If SwiftUI is macro-backed, load the installed SDK plugin directly into
    # swiftc, bypassing the external plugin server's nested sandbox.
    plugin = Path(sdk).resolve().parent.parent / "usr/lib/swift/host/plugins/libSwiftUIMacros.dylib"
    if plugin.is_file():
        swiftc += ["-load-plugin-library", plugin]
    sources = sorted((mac_src / "mac/Sources/PandaemonMac").glob("*.swift"))
    # Compile the production sources as a testable library. The app entry point
    # is never invoked. Avoid SwiftPM's host cache/build service entirely.
    with (ROOT / "swift-build.log").open("w") as log:
        run(*swiftc, "-module-name", "PandaemonMac", "-emit-module", "-emit-library", "-enable-testing",
            "-emit-module-path", build / "PandaemonMac.swiftmodule", "-o", build / "libPandaemonMac.dylib",
            *sources, timeout=120, log=log)
        run(*swiftc, "-I", build, "-L", build, "-lPandaemonMac", "-Xlinker", "-rpath", "-Xlinker", build,
            "-o", build / "mac-offscreen", mac_src / "tests/release_rehearsal/mac_offscreen.swift",
            timeout=120, log=log)
    return build / "mac-offscreen"


def rehearse_mac(harness):
    progress("Hosting production Mac views offscreen against the rehearsal outputs")
    output = run("/usr/bin/env", f"PANDA_REHEARSAL_INPUTS={ROOT / 'mac-inputs'}", f"PANDAEMON_HOME={HOME}",
                 f"PANDAEMON_CLI={ROOT / 'no-live-cli'}", harness, timeout=60)
    assert output.strip() == "Mac offscreen proof passed", output
    return {"test": "mac_offscreen.swift", "result": "passed"}


def interrupted(signum, _frame):
    raise SystemExit(128 + signum)


def main():
    signal.signal(signal.SIGTERM, interrupted)
    harness = build_mac() if WITH_MAC else None
    builds = prepare()
    writer_binary = build_native_writer() if WITH_RECOVERY else None
    with (ROOT / "supervisor.log").open("w+") as log:
        sup = Supervisor(log)
        try:
            evidence = rehearse(sup, *builds, writer_binary)
        except BaseException:
            log.seek(0)
            progress(log.read()[-10000:])
            raise
        finally:
            # There is no service registration; stop only this private process group.
            sup.stop()
        if harness is not None:
            evidence["mac_offscreen"] = rehearse_mac(harness)
        print(json.dumps(evidence, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
