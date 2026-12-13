#!/usr/bin/python3 -I
"""Model-free guarded worker; the only passing check is a real Cargo test."""
import json
import os
from pathlib import Path
import subprocess
import sys


if sys.argv[1:] == ["login", "status"]:
    print("Logged in using ChatGPT", file=sys.stderr)  # provider adapter handshake only
    sys.exit(0)

preparing = sys.argv[1:] == ["--prepare-result"]
if preparing:
    work = json.load(sys.stdin)
    assert work["job"]["key"] in ("feature-plan", "definition", "approval", "revision")
else:
    assert sys.argv[1] == "exec"
    work = json.loads(sys.stdin.read().split("\nWork context:\n", 1)[1])
assert "session" not in work
key = work["job"]["key"]
fixture = Path(__file__).parent
config = json.loads((fixture / "worker-config.json").read_text())
os.environ.update(config["env"])
if not preparing:
    output = Path(sys.argv[sys.argv.index("--output-last-message") + 1])
    sandbox = sys.argv[sys.argv.index("--sandbox") + 1]
result = {"summary": f"Offline self-build fixture: {key}.", "verdict": "delivered"}
rule = ("Only direct non-Ideas children add to total. Only Done adds to completed, "
        "regardless of verdict; grandchildren and Ideas contribute neither.")


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30)


def cite(path, excerpt):
    lines = Path(path).read_text().splitlines()
    [line] = [i for i, text in enumerate(lines, 1) if excerpt in text]
    return {"path": path, "line": line, "excerpt": excerpt}


criteria = work["feature_criteria"]
checks = [{"id": c["id"], "status": "covered", "evidence": rule} for c in criteria]
if key == "feature-plan":
    result.update(acceptance_checks=["Exclude Ideas and grandchildren in both board and single-card counts."])
elif key == "definition" or (key == "approval" and any(p["name"] == "specification" for p in work["inputs"])):
    checks[-1].update(status="gap", evidence="Draft omits that Ideas do not add to the total.")
    result.update(scope_checks=checks, summary="Count only direct children; Done increments completed.")
    if key == "approval":
        result.update(verdict="changes_requested", summary="Exclude Ideas from the total.")
elif key == "revision":
    result.update(scope_checks=checks, summary=rule + " Direct Done (1,1); direct Backlog (0,1); "
                   "direct Ideas (0,0); grandchild (0,0); no children (0,0).")
elif key == "approval":
    assert any(p["name"] == "revised-work" and rule in json.loads(p["payload"])["summary"]
               for p in work["inputs"])
    result.update(verdict="approved", scope_checks=checks, summary=rule)
elif key == "implement":
    assert config["allow_implementation"], "external worker must not implement in recovery mode"
    assert sandbox == "workspace-write"
    for path in config["count_paths"]:
        corrected = git("show", f"refs/tags/rehearsal-correct:{path}")
        assert Path(path).read_bytes() != corrected
        Path(path).write_bytes(corrected)
    assert git("diff", "--name-only").decode().splitlines() == sorted(config["count_paths"])
    result.update(summary="Correct the direct-child denominator in both board and card reads.")
elif key == "integrate":
    assert not git("diff", "--exit-code", "refs/tags/rehearsal-correct", "HEAD")
    for check in checks:
        if check["id"] == "plan-1":
            check.update(behavior=cite("crates/board/src/lib.rs", "COUNT(CASE WHEN c.column_name!='ideas' THEN 1 END)"),
                         verification=cite("crates/board/tests/completed_children.rs", "fn all_columns_count_only_done_and_exclude_ideas"))
        else:
            check.update(behavior=cite("src/bin/panda-server.rs", "&& child.column != Column::Ideas"),
                         verification=cite("tests/completed_children.rs", "fn fresh_and_full_wire_snapshots_include_all_columns_and_roots"))
    result.update(scope_checks=checks, hosted_ci_dependencies=[],
                  summary="The integrated tree matches the corrected source; cited tests are committed, not yet run.")
elif key == "verify":
    assert sandbox == "read-only"
    [integrated] = [p for p in work["inputs"] if p["name"] == "integrated-revision"]
    sha = json.loads(integrated["payload"])["commit"]
    assert git("rev-parse", "HEAD").decode().strip() == sha
    assert not git("status", "--porcelain", "--untracked-files=all")
    assert not git("diff", "--exit-code", "refs/tags/rehearsal-correct", "HEAD")
    checks = [
        ["cargo", "test", "--offline", "--locked", "--test", "completed_children"],
        ["cargo", "test", "--offline", "--locked", "-p", "panda-board", "--test", "completed_children"],
    ]
    with (fixture / "verification.log").open("w") as log:
        for check in checks:
            print("$ " + " ".join(check), file=log, flush=True)
            subprocess.run(check, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=540)
    assert git("rev-parse", "HEAD").decode().strip() == sha
    assert not git("status", "--porcelain", "--untracked-files=all")
    result.update(verdict="passed", summary=f"{sha}: both locked offline completed_children "
                  "suites passed (wire board and panda-board DB). No Mac or hosted checks.")
else:
    raise AssertionError(f"Unexpected guarded job: {key}")
if preparing:
    print(json.dumps(result))
else:
    output.write_text(json.dumps(result))
