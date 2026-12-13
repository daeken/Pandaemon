#!PYTHON
"""A model-free fixture that drives the real local worker and Git flow."""
import json
import pathlib
import sys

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
    pathlib.Path("feature.txt").write_text("implemented\n")
elif key in ("integrate", "verify"):
    assert sandbox == "read-only"
    assert pathlib.Path("feature.txt").read_text() == "implemented\n"
    if key == "verify":
        verdict = "passed"
output.write_text(json.dumps({"summary": "Local automation fixture " + key, "verdict": verdict}))
