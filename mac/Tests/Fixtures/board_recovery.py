"""Test-only mailbox relay for a real panda-server, without staging or deployment."""
import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def serve(server, home):
    stopping = False

    def stop(*_):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    clients = home / "clients"
    clients.mkdir(exist_ok=True)
    with (home / "supervisor.lock").open("a") as owner:
        fcntl.flock(owner, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with subprocess.Popen(
            [server, "--generation", "1"], cwd=home,
            env={"HOME": str(home), "TMPDIR": str(home)},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        ) as child:
            def request(payload):
                child.stdin.write(json.dumps(payload).encode() + b"\n")
                child.stdin.flush()
                return json.loads(child.stdout.readline())

            # Observe the same server admission check as the supervisor; the
            # runtime's worker is not started, and the CLI cannot send Admit.
            assert request("Admit") == "Ok"
            ready = home / "relay-ready"
            ready.touch()
            try:
                with (home / "relay-requests").open("a", buffering=1) as log:
                    while not stopping:
                        for pending in clients.glob("*/request"):
                            try:
                                claimed = pending.with_name("claimed")
                                pending.rename(claimed)
                                envelope = json.loads(claimed.read_bytes())
                                # No journal is created: panda uses generation 0.
                                assert envelope["generation"] == 0
                                action = envelope["request"]
                                assert action in ("Board", "Bootstrap"), action
                                print(action, file=log)
                                reply = request(action)
                                temporary = pending.with_name("reply.tmp")
                                temporary.write_text(json.dumps(reply))
                                os.replace(temporary, pending.with_name("reply"))
                            except FileNotFoundError:
                                pass  # CLI timed out and removed its directory.
                        time.sleep(0.01)
            finally:
                ready.unlink(missing_ok=True)
                child.stdin.close()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


if __name__ == "__main__":
    serve(sys.argv[1], Path(sys.argv[2]))
