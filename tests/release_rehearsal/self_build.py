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


def run(*args, cwd=ROOT, timeout=60, log=None, input=None, keep_stdout=False):
    with subprocess.Popen(args, cwd=cwd, text=True, start_new_session=True,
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
        "env": {k: v for k, v in os.environ.items()
                if k == "PATH" or k.startswith(("CARGO_", "GIT_"))},
    }))
    assert not git("remote")
    return base, prior_binary, bad_sha, bad_binary


def rehearse(sup, base, prior_binary, bad_sha, bad_binary):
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
    progress("Running guarded work graph and verifying the exact integrated count fix")
    try:
        with (ROOT / "worker.log").open("w") as log:
            cli("run", "--repo", REPO, "--base", base, "--codex", ROOT / "self_build_worker.py",
                "--once", timeout=700, log=log)
        graph = cli("board")
        release = keyed(graph, "release")
        integration = product(graph, "integrate", "integrated-revision")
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
    assert git("diff", "--name-only", base, sha).splitlines() == sorted(COUNT_PATCHES)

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
    assert trial["generation"] == initial_generation + 1
    assert trial["pid"] != initial["pid"]
    recovered = wait("automatic rollback and import", running(bad["id"]), sup)
    failure = recovered["deployments"][bad["id"]]
    assert failure["card"] == str(release_id) and failure["release"] == bad["release"]
    assert failure["outcome"] == "failed", failure
    assert failure["reason"] == "scheduler failed to advance for three probes", failure
    assert failure["release"]["sha256"] in recovered["rejected"]
    assert recovered["generation"] == initial_generation + 2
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
    closed_answer = cli("ask", implementation["card_id"], "--message", f"What rule applied to card #{challenge_id}?")
    answer = closed_answer["answer"]["payload"]
    [reviewed] = answer["trace"]["reviewed_definitions"]
    [checked] = answer["trace"]["verifications"]
    for citation, expected in ((reviewed["definition"], definition), (reviewed["review"], review),
                               (answer["trace"]["implementation"], implementation),
                               (checked["integration"], integration), (checked["verification"], verification)):
        assert {k: citation[k] for k in pin(expected)} == pin(expected)
        assert citation["card_id"] == expected["card_id"] and citation["inputs"] == expected["inputs"]
        assert citation["result"] == payload(expected)
    assert sha in answer["answer"] and "cannot establish why a particular descendant counted" in answer["answer"]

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
                         failure, success)
    return {
        "archive_revision": ARCHIVED_SHA, "rustc": run("rustc", "--version").strip(),
        "generations": {"prior": initial_generation, "bad_trial": trial["generation"],
                        "recovered": recovered["generation"], "shipped": shipped["generation"]},
        "prior": initial["deployments"][prior["id"]], "failure": failure, "success": success,
        "fallback": shipped["fallback"], "failure_log": failed_log.decode(), "release_events": events,
        "products": {"plan": plan, "revision": definition, "review": review, "challenge": challenge,
                     "integration": integration, "verification": verification, "release": delivered},
        "count_cases": matrix, "fallback_readback": row(fallback_board, leaf), "closed_card_answer": answer,
        "verification_log": (ROOT / "verification.log").read_text(),
    }


def write_mac_inputs(before, rollback, after, rollback_history, promoted_history,
                     answer, feature_id, citations, failure, success):
    inputs = ROOT / "mac-inputs"
    inputs.mkdir()
    for name, value in {
        "before": before, "rollback": rollback, "after": after,
        "rollback-history": rollback_history, "promoted-history": promoted_history, "answer": answer,
        "expected": {"feature": feature_id, "citations": [pin(p) | {"card_id": p["card_id"]} for p in citations],
                     "failure": failure, "success": success},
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
    with (ROOT / "supervisor.log").open("w+") as log:
        sup = subprocess.Popen([BIN / "panda-supervisor", "--home", HOME,
                                "--readiness-ms", "8000", "--probe-ms", "250", "--trial-ms", "4500"],
                               cwd=ROOT, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                               start_new_session=True)
        try:
            evidence = rehearse(sup, *builds)
        except BaseException:
            log.seek(0)
            progress(log.read()[-10000:])
            raise
        finally:
            # There is no service registration; stop only this private process group.
            stop_group(sup)
        if harness is not None:
            evidence["mac_offscreen"] = rehearse_mac(harness)
        print(json.dumps(evidence, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
