#!PYTHON
# Materialized with absolute paths by transition_faults.rs, never installed.
import hashlib
import json
import os
from pathlib import Path
import select
import subprocess
import sys
import time

root = Path(FIXTURE_HOME)
role = FIXTURE_ROLE
rehearsal = "--rehearse" in sys.argv
if not rehearsal:
    with (root / (role + "-launches")).open("a") as launches:
        print(os.getpid(), file=launches)


def gate(point):
    arm = root / "arm"
    if not arm.exists() or arm.read_text() != point:
        return False
    (root / "reached").write_text(point)
    if point == "orphan":
        # Keep the real server and its writer.lock alive even after parent EOF.
        # The harness releases it; the limit also covers harness failure.
        deadline = time.monotonic() + 30
        while (root.is_dir() and not (root / "release").exists()
               and time.monotonic() < deadline):
            time.sleep(0.01)
    else:
        # No response bytes, but don't exit or close the pipe before the
        # supervisor times out or dies. This is not a simulated crash.
        if select.select([0], [], [], 30)[0]:
            if os.read(0, 1) != b"":
                raise RuntimeError("unexpected request while fault gate was active")
    return True


child = subprocess.Popen([REAL_SERVER, *sys.argv[1:]], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE)
identity = hashlib.sha256(Path(sys.argv[0]).read_bytes()).hexdigest()
admitted = False
try:
    for line in sys.stdin.buffer:
        request = json.loads(line)
        if role == "candidate" and request == "Admit" and gate("before-admit"):
            break
        child.stdin.write(line)
        child.stdin.flush()
        response = child.stdout.readline()
        if not response:
            break
        reply = json.loads(response)
        if isinstance(reply, dict) and "Health" in reply:
            reply["Health"]["sha256"] = identity
            if role == "candidate":
                if rehearsal and gate("rehearsing"):
                    break
                if not rehearsal and not admitted and (gate("startup") or gate("orphan")):
                    break
                if admitted and gate("silent-trial"):
                    break
        if role == "baseline" and request == "Drain" and reply == "Ok" and gate("draining"):
            break
        if request == "Admit" and reply == "Ok":
            admitted = True
            if role == "candidate":
                (root / "candidate-admitted").touch()
        print(json.dumps(reply), flush=True)
finally:
    child.stdin.close()
    try:
        child.wait(timeout=1)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
