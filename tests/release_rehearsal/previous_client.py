"""Driver for offline-previous-client-rehearsal.sh (requires its sandbox)."""
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tarfile
import time


ROOT = Path(sys.argv[1]).resolve()
PREVIOUS, CURRENT = sys.argv[2:]
HOME = ROOT / "panda-home"
ACTOR = "continuity-fixture/pause"
TRIAL_ACTOR = "previous-cli/trial"
RECOVERED_ACTOR = "previous-cli/reconnected"
MARKER = "fixture-previous-client-freeze-tick"
FAULT_MESSAGE = "previous-client fixture: holding scheduler tick after acknowledged write"
PROBE_ANCHOR = "        self.tick = tick;\n        Ok(Reply::Health {"
PROBE_FIXTURE = f'''        let tick = if self.admitted && std::path::Path::new("{MARKER}").is_file() {{
            eprintln!("{FAULT_MESSAGE}");
            self.tick
        }} else {{
            tick
        }};
''' + PROBE_ANCHOR


def progress(message):
    print(message, file=sys.stderr, flush=True)


def stop_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait(timeout=10)


def run(*args, cwd=ROOT, env=None, timeout=30, log=None):
    with subprocess.Popen(args, cwd=cwd, env=env, start_new_session=True,
                          stdin=subprocess.DEVNULL, stdout=log or subprocess.PIPE,
                          stderr=log or subprocess.PIPE, text=True) as process:
        try:
            output, error = process.communicate(timeout=timeout)
            if process.returncode:
                raise RuntimeError(f"{args!r} exited {process.returncode}: {error}")
        except BaseException:
            stop_group(process)
            if log:
                progress(Path(log.name).read_text(errors="replace")[-10000:])
            raise
        return output


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


def unpack(name):
    repo = ROOT / name
    repo.mkdir()
    with tarfile.open(ROOT / f"{name}.tar") as archive:
        for member in archive:
            path = Path(member.name)
            assert not path.is_absolute() and ".." not in path.parts, member.name
            assert member.isdir() or member.isfile(), member.name
            assert (path.parts[0] in {"Cargo.toml", "Cargo.lock", "src", "crates", "skills"}
                    or (member.isdir() and path == Path("web"))
                    or (member.isfile() and path.as_posix() in {
                        "web/index.html", "web/app.js", "web/style.css"})
                    or path == Path(".github/workflows/verify-integration.yml")
                    or (member.isdir() and path in {Path(".github"), Path(".github/workflows")})), member.name
            archive.extract(member, repo)
    return repo


def build(repo, *bins):
    target = ROOT / f"target-{repo.name}"
    with (ROOT / f"build-{repo.name}.log").open("w") as log:
        run("cargo", "build", "--release", "--locked", "--offline",
            *(arg for name in bins for arg in ("--bin", name)), cwd=repo,
            env={**os.environ, "CARGO_TARGET_DIR": str(target)}, log=log, timeout=900)
    return target / "release"


def prepare():
    assert ROOT.parent == Path("/private/tmp") and ROOT.name.startswith("panda-prev-client.")
    assert Path(os.environ["HOME"]) == ROOT / "home" and os.environ["CARGO_NET_OFFLINE"] == "true"
    assert all(re.fullmatch(r"[a-f0-9]{40}", sha) for sha in (PREVIOUS, CURRENT))
    earlier, current = unpack("previous"), unpack("current")
    progress(f"Building untouched previous CLI, server and supervisor ({PREVIOUS})")
    previous_bin = build(earlier, "panda", "panda-server", "panda-supervisor")

    def git(*args):
        return run("git", *args, cwd=current).strip()

    # Use a synthetic revision for the modified candidate. Do not label the
    # fault binary as an exact build of the unmodified current revision.
    git("init", "-q", "--template=")
    git("config", "user.name", "Previous client rehearsal")
    git("config", "user.email", "fixture@example.invalid")
    git("add", "--all")
    git("commit", "-qm", f"Allowlisted archive of {CURRENT}")
    patch_path = "src/bin/panda-server.rs"
    path = current / patch_path
    source = path.read_text()
    assert source.count(PROBE_ANCHOR) == 1, "fault fixture probe anchor changed"
    path.write_text(source.replace(PROBE_ANCHOR, PROBE_FIXTURE))
    git("commit", "-qam", "Freeze reported scheduler ticks on disposable post-ack marker")
    fault_sha = git("rev-parse", "HEAD")
    assert git("diff", "--name-only", "HEAD^", "HEAD") == patch_path
    fault_diff = git("diff", "HEAD^", "HEAD", "--", patch_path)
    progress(f"Building current server ({CURRENT}) with isolated probe fault ({fault_sha})")
    candidate = build(current, "panda-server") / "panda-server"
    assert not git("status", "--porcelain") and not git("remote")
    return previous_bin, candidate, fault_sha, fault_diff


class Rehearsal:
    def __init__(self, previous_bin, supervisor):
        self.cli_bin = previous_bin / "panda"
        self.server_bin = previous_bin / "panda-server"
        self.supervisor = supervisor

    def cli(self, *args):
        # Every invocation, including after recovery, opens a fresh local
        # request with the same historical executable and explicit home.
        return json.loads(run(self.cli_bin, "--home", HOME, *map(str, args)))

    def wait(self, label, condition):
        deadline = time.monotonic() + 45
        while True:
            status = self.cli("status")
            if condition(status):
                return status
            assert self.supervisor.poll() is None, f"supervisor exited: {status}"
            assert time.monotonic() < deadline, f"{label}: {status}"
            time.sleep(0.05)

    def deploy(self, binary, name, sha, *args):
        identity = {"sha256": digest(binary), "source": sha}
        receipt = self.cli("deploy", binary, "--id", name, "--source", sha,
                           "--sha256", identity["sha256"], *args)
        assert receipt["id"] == name and receipt["release"] == identity, receipt
        return receipt

    def snapshot(self, card):
        board = self.cli("board")
        root = self.cli("show")
        history = self.cli("history", card)
        assert board["truncated"] == 0
        [root_row] = [row for row in board["cards"] if row["id"] == 1]
        assert root_row["pause"] == root["pause"] == "Paused"
        [target] = [row for row in board["cards"] if row["id"] == card]
        assert target == history["card"]
        assert target["pause"] == "Inherit" and "paused by card 1" in target["reasons"], target
        return {"root": root, "card": target, "revisions": history["revisions"]}

    def exercise(self, candidate, fault_sha):
        self.wait("supervisor startup", lambda s: s["supervisor_running"])
        initial = self.deploy(self.server_bin, "previous-release", PREVIOUS)
        confirmed = self.wait("previous server confirmed", lambda s: s["phase"] == "running"
                              and s["confirmed"] == initial["release"])
        assert confirmed["deployments"][initial["id"]]["outcome"] == "confirmed"
        root = self.cli("show")
        paused = self.cli("edit", "--revision", root["revision"], "--title", "Paused continuity project",
                          "--paused", "true", "--actor", ACTOR)
        assert paused["pause"] == "Paused"
        child = self.cli("add", 1, "--title", "Before trial", "--actor", "continuity-fixture/seed")["id"]
        release_card = self.cli("add", 1, "--title", "Previous client trial diagnostics",
                                "--actor", "continuity-fixture/release")["id"]
        baseline = self.snapshot(child)
        root_history = self.cli("history", 1)["revisions"]
        assert root_history[-1]["attribution"]["actor"] == ACTOR
        assert root_history[-1]["card"]["revision"] == paused["revision"]
        assert baseline["root"]["revision"] == paused["revision"]

        progress("Deploying fault-armed current server; exercising the previous CLI inside the live trial")
        pending = self.deploy(candidate, "previous-client-trial", fault_sha, "--card", release_card)
        assert pending["release"]["sha256"] != initial["release"]["sha256"]
        trial = self.wait("candidate admission", lambda s: s["phase"] == "trial"
                          and s["pending"] == pending["id"])
        assert trial["generation"] == confirmed["generation"] + 1 and trial["pid"] != confirmed["pid"]
        assert trial["deployments"][pending["id"]]["release"] == pending["release"]
        assert self.snapshot(child) == baseline
        acknowledged = self.cli("update", child, "--revision", baseline["card"]["revision"],
                                "--title", "Acknowledged during trial", "--actor", TRIAL_ACTOR)
        in_trial = self.snapshot(child)
        check_edit(baseline, in_trial, acknowledged, "Acknowledged during trial", TRIAL_ACTOR)
        same_trial = self.cli("status")
        assert (same_trial["phase"], same_trial["generation"], same_trial["pending"], same_trial["pid"]) == (
            "trial", trial["generation"], pending["id"], trial["pid"])

        # Do not time the fault relative to command startup. Trigger it only
        # after the old client has independently observed the acknowledged edit.
        (HOME / "data" / MARKER).touch(exist_ok=False)
        progress("Waiting for the private supervisor to revert automatically; no rollback command")
        reverted = self.wait("automatic revert and failure import", lambda s: s["phase"] == "running"
                             and pending["id"] in s["imported"])
        assert reverted["generation"] == trial["generation"] + 1 and reverted["pid"] != trial["pid"]
        assert reverted["confirmed"] == initial["release"] and reverted["pending"] is None
        failure = reverted["deployments"][pending["id"]]
        assert failure["card"] == str(release_card) and failure["release"] == pending["release"]
        assert failure["outcome"] == "failed" and failure["reason"] == "scheduler failed to advance for three probes"
        assert failure["release"]["sha256"] in reverted["rejected"]

        after_reconnect = self.snapshot(child)
        assert after_reconnect == in_trial, "trial write, pause or attribution lost during revert"
        assert self.cli("history", 1)["revisions"] == root_history
        new_edit = self.cli("update", child, "--revision", after_reconnect["card"]["revision"],
                            "--title", "Acknowledged after reconnect", "--actor", RECOVERED_ACTOR)
        final = self.snapshot(child)
        check_edit(after_reconnect, final, new_edit, "Acknowledged after reconnect", RECOVERED_ACTOR)
        assert self.cli("history", 1)["revisions"] == root_history
        events = [e for e in self.cli("history", release_card)["events"] if e["kind"] == "release_result"]
        [event] = events
        assert event["actor"] == "supervisor" and event["payload"] == {"deployment": pending["id"], "evidence": failure}
        path = (HOME / failure["log"]).resolve(strict=True)
        assert path.parent == HOME / "logs"
        log = path.read_text()
        assert FAULT_MESSAGE in log and failure["reason"] in log
        final_status = self.cli("status")
        assert final_status["generation"] == reverted["generation"] and final_status["confirmed"] == initial["release"]
        assert final_status["imported"].count(pending["id"]) == 1
        assert digest(self.cli_bin) == self.cli_digest
        return {
            "result": "passed", "previous_revision": PREVIOUS, "current_revision": CURRENT,
            "candidate_fixture_revision": fault_sha,
            "previous_cli_sha256": self.cli_digest,
            "generations": {name: {k: s[k] for k in ("generation", "phase", "pid")}
                            for name, s in (("previous", confirmed), ("trial", trial), ("reverted", reverted))},
            "previous_receipt": confirmed["deployments"][initial["id"]], "trial_receipt": pending,
            "failure_receipt": failure, "failure_event": event, "failure_log": log,
            "root_pause_history": root_history,
            "board_readback": {"baseline": baseline, "trial": in_trial,
                               "reconnected": after_reconnect, "final": final},
            "edit_acknowledgements": {"trial": acknowledged, "reconnected": new_edit},
        }


def check_edit(before, after, response, title, actor):
    assert after["root"] == before["root"]
    assert after["card"] == response and response["title"] == title
    assert response["id"] == before["card"]["id"] and response["revision"] == before["card"]["revision"] + 1
    assert after["revisions"][:-1] == before["revisions"]
    revision = after["revisions"][-1]
    assert revision["attribution"]["actor"] == actor
    assert revision["card"] == {key: response[key] for key in revision["card"]}


def interrupted(signum, _frame):
    raise SystemExit(128 + signum)


def main():
    signal.signal(signal.SIGTERM, interrupted)
    previous_bin, candidate, fault_sha, fault_diff = prepare()
    with (ROOT / "supervisor.log").open("w+") as log:
        sup = subprocess.Popen([previous_bin / "panda-supervisor", "--home", HOME,
                                "--readiness-ms", "8000", "--probe-ms", "250", "--trial-ms", "12000"],
                               cwd=ROOT, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                               start_new_session=True)
        try:
            rehearsal = Rehearsal(previous_bin, sup)
            rehearsal.cli_digest = digest(rehearsal.cli_bin)
            evidence = rehearsal.exercise(candidate, fault_sha)
            evidence["candidate_fixture_diff"] = fault_diff
            evidence["previous_supervisor_sha256"] = digest(previous_bin / "panda-supervisor")
            evidence["rustc"] = run("rustc", "--version").strip()
        except BaseException:
            log.seek(0)
            progress(log.read()[-10000:])
            raise
        finally:
            stop_group(sup)
    print(json.dumps(evidence, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
