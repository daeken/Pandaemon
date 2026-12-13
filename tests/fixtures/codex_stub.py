#!PYTHON
"""A model-free fixture that drives the real local worker and Git flow."""
import json
import pathlib
import subprocess
import sys
import time

if sys.argv[1:] == ["login", "status"]:
    print("Logged in using ChatGPT", file=sys.stderr)
    sys.exit(0)

assert sys.argv[1] == "exec"
work = json.loads(sys.stdin.read().split("\nWork context:\n", 1)[1])
assert "session" not in work
key = work["job"]["key"]
output = pathlib.Path(sys.argv[sys.argv.index("--output-last-message") + 1])
sandbox = sys.argv[sys.argv.index("--sandbox") + 1]
verdict = "delivered"
if key == "challenge":
    verdict = "changes_requested"
elif key == "approval":
    verdict = "approved"
elif key == "implement":
    assert sandbox == "workspace-write"
    fixture = pathlib.Path(__file__).parent
    if (fixture / "gate-implementation").exists():
        # Leave a partial edit before the server disappears. The gate lives
        # outside the worktree, so it cannot be swept into a worker commit.
        with (fixture / "implementation-invocations").open("a") as log:
            log.write("invoked\n")
        pathlib.Path("feature.txt").write_text("interrupted\n")
        started = fixture / "implementation-started"
        ready = started.with_suffix(".tmp")
        ready.write_text(str(pathlib.Path.cwd()))
        ready.replace(started)
        deadline = time.monotonic() + 12
        while not (fixture / "finish-implementation").exists():
            if time.monotonic() >= deadline:
                sys.exit("fixture gate timed out")
            time.sleep(0.02)
    pathlib.Path("feature.txt").write_text("implemented\n")
elif key in ("integrate", "verify"):
    assert sandbox == "read-only"
    assert pathlib.Path("feature.txt").read_text() == "implemented\n"
    if key == "verify":
        verdict = "passed"
result = {"summary": "Local automation fixture " + key, "verdict": verdict}
if (pathlib.Path(__file__).parent / "release-rehearsal").is_file():
    if key == "revision":
        result["summary"] = "Count direct non-Ideas children in the denominator; Done children count as completed."
    elif key == "verify":
        [integrated] = [p for p in work["inputs"] if p["name"] == "integrated-revision"]
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        assert sha == json.loads(integrated["payload"])["commit"]
        result["summary"] = "Checked git rev-parse HEAD against the integration input and read the committed fixture note."
if work["job"].get("feature"):
    if key == "feature-plan":
        result["acceptance_checks"] = ["Read the committed note and assert the expected content"]
    if key == "implement":
        pathlib.Path("feature_test.py").write_text('assert open("feature.txt").read().strip() == "implemented"\n')
    if key in ("definition", "approval", "integrate"):
        result["scope_checks"] = [
            {"id": row["id"], "status": "covered", "evidence": "The note contains the requested content"}
            for row in work["feature_criteria"]
        ]
        if key == "integrate":
            # The committed-note fixture has no hosted execution prerequisite.
            result["hosted_ci_dependencies"] = []
            for row in result["scope_checks"]:
                row["behavior"] = {"path": "feature.txt", "line": 1, "excerpt": "implemented"}
                row["verification"] = {"path": "feature_test.py", "line": 1, "excerpt": "assert open"}
output.write_text(json.dumps(result))
if key == "implement" and (fixture / "gate-implementation").exists():
    (fixture / "implementation-finished").touch()
