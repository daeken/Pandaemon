#!/usr/bin/python3 -I
"""Model-free guarded worker; verification uses real offline Cargo tests and wire reads."""
import json
import os
from pathlib import Path
import subprocess
import sys


if sys.argv[1:] == ["login", "status"]:
    print("Logged in using ChatGPT", file=sys.stderr)  # provider adapter handshake only
    sys.exit(0)

preparing = sys.argv[1:] == ["--prepare-result"]
verifying = sys.argv[1:] == ["--verify-result"]
if preparing or verifying:
    work = json.load(sys.stdin)
    expected = ("verify",) if verifying else ("feature-plan", "definition", "approval", "revision")
    assert work["job"]["key"] in expected
else:
    assert sys.argv[1] == "exec"
    work = json.loads(sys.stdin.read().split("\nWork context:\n", 1)[1])
assert "session" not in work
key = work["job"]["key"]
fixture = Path(__file__).parent
config = json.loads((fixture / "worker-config.json").read_text())
os.environ.update(config["env"])
if not (preparing or verifying):
    output = Path(sys.argv[sys.argv.index("--output-last-message") + 1])
    sandbox = sys.argv[sys.argv.index("--sandbox") + 1]
result = {"summary": f"Offline self-build fixture: {key}.", "verdict": "delivered"}
rule = ("Only direct non-Ideas children add to total. Only Done adds to completed, "
        "regardless of verdict; grandchildren and Ideas contribute neither.")
count_rule = "direct_committed_children"


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30)


def cite(path, excerpt):
    lines = Path(path).read_text().splitlines()
    [line] = [i for i, text in enumerate(lines, 1) if excerpt in text]
    return {"path": path, "line": line, "excerpt": excerpt}


def input_product(name):
    [product] = [p for p in work["inputs"] if p["name"] == name]
    return product


def pin(product):
    return {"product_id": product["id"], "revision": product["revision"]}


def measured_cases(reads):
    definition = input_product("revised-work")
    review = input_product("approved-specification")
    assert json.loads(definition["payload"])["count_rules_v1"] == [count_rule]
    assert json.loads(review["payload"])["verdict"] == "approved"
    assert pin(definition) in review["inputs"]
    rule_pin = {"id": count_rule, "definition": pin(definition), "review": pin(review)}
    board = reads["board"]
    cards = board["cards"]
    assert board["truncated"] == 0 and board["total_cards"] == len(cards) == 4
    assert len({c["id"] for c in cards}) == 4
    assert len(reads["parents"]) == 2
    cases = []
    # Expectations are fixed by the reviewed rule. Observations independently
    # come from two production reads per parent with exactly one child each.
    for fixture_parent, column, value in zip(reads["parents"], ("Ideas", "Done"), (0, 1)):
        parent, child = fixture_parent["id"], fixture_parent["subject"]
        [row] = [c for c in cards if c["id"] == parent]
        [subject] = [c for c in cards if c["parent_id"] == parent]
        assert row["parent_id"] is None and subject["id"] == child and subject["column"] == column
        single = fixture_parent["single_card"]
        assert all(single[k] == row[k] for k in ("id", "title", "revision", "parent_id", "column"))
        fields = ("completed_children", "total_children")
        observed = [row[k] for k in fields]
        assert observed == [single[k] for k in fields] == [value, value], (column, row, single)
        assert all(type(c) is int for c in observed)
        cases.append({"rule": rule_pin, "lineage": [parent, child], "column": subject["column"],
                      "expected": {"completed": bool(value), "committed": bool(value)},
                      "observed": {"completed": bool(observed[0]), "committed": bool(observed[1])}})
    return cases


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
    result.update(scope_checks=checks, count_rules_v1=[count_rule],
                  summary=rule + " Direct Done (1,1); direct Backlog (0,1); "
                   "direct Ideas (0,0); grandchild (0,0); no children (0,0).")
elif key == "approval":
    definition = json.loads(input_product("revised-work")["payload"])
    assert rule in definition["summary"] and definition["count_rules_v1"] == [count_rule]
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
    assert verifying, "count evidence must be delivered through the independent verifier ticket"
    integrated = input_product("integrated-revision")
    sha = json.loads(integrated["payload"])["commit"]
    assert git("rev-parse", "HEAD").decode().strip() == sha
    assert not git("status", "--porcelain", "--untracked-files=all")
    assert not git("diff", "--exit-code", "refs/tags/rehearsal-correct", "HEAD")
    checks = [
        ["cargo", "test", "--offline", "--locked", "--test", "completed_children"],
        ["cargo", "test", "--offline", "--locked", "-p", "panda-board", "--test", "completed_children"],
    ]
    capture = fixture / "historical-count-reads.json"
    with (fixture / "verification.log").open("w") as log:
        for index, check in enumerate(checks):
            print("$ " + " ".join(check), file=log, flush=True)
            env = os.environ.copy()
            env["CARGO_TARGET_DIR"] = str(fixture / "verification-target")
            if index == 0:
                env["PANDA_REHEARSAL_COUNT_READS"] = str(capture)
            subprocess.run(check, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=540, env=env)
        reads = json.loads(capture.read_text())
        print(json.dumps(reads, sort_keys=True), file=log, flush=True)
        cases = measured_cases(reads)
    assert git("rev-parse", "HEAD").decode().strip() == sha
    assert not git("status", "--porcelain", "--untracked-files=all")
    result.update(verdict="passed", commit=sha, count_cases_v1=cases,
                  summary=f"{sha}: both offline count suites passed; isolated Board and single-card "
                  "reads measured Ideas 0/0 and Done 1/1. No Mac or hosted checks.")
else:
    raise AssertionError(f"Unexpected guarded job: {key}")
if preparing or verifying:
    print(json.dumps(result))
else:
    output.write_text(json.dumps(result))
