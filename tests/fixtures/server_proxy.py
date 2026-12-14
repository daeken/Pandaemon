#!PYTHON
# The test replaces the interpreter and literals before staging this executable.
import hashlib
import json
import os
import subprocess
import sys

real_server = REAL_SERVER
mode = MODE
if os.path.exists(os.path.join(os.path.dirname(real_server), "crash-" + mode)):
    sys.exit("injected confirmed-release failure")
child = subprocess.Popen([real_server] + sys.argv[1:], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, text=True, bufsize=1)
admitted = False
last_tick = 0
try:
    for line in sys.stdin:
        request = json.loads(line)
        if mode == 'unsupported-content' and isinstance(request, dict):
            agent = request.get('Agent')
            if isinstance(agent, dict) and agent.get('op') in (
                    'ordinary-card-add-v1', 'ordinary-card-update-v1'):
                # The pre-content server takes these through its worker-session path.
                print(json.dumps({'Error': 'session required'}), flush=True)
                continue
        child.stdin.write(line)
        child.stdin.flush()
        response = child.stdout.readline()
        if not response:
            break
        value = json.loads(response)
        if isinstance(value, dict) and 'Health' in value:
            health = value['Health']
            health['sha256'] = hashlib.sha256(open(sys.argv[0], 'rb').read()).hexdigest()
            if admitted and mode == 'stale':
                health['tick'] = last_tick
            else:
                last_tick = health['tick']
            print(json.dumps(value), flush=True)
        else:
            # Preserve UTF-8 and exact framing for all ordinary replies.
            sys.stdout.write(response)
            sys.stdout.flush()
        if request == 'Admit':
            admitted = True
        if admitted and mode == 'exit-on-trigger' and os.path.exists(
                os.path.join(os.path.dirname(real_server), 'end-trial')):
            break
        if isinstance(request, dict) and 'Edit' in request and admitted and mode == 'exit-after-edit':
            break
finally:
    child.stdin.close()
    try:
        child.wait(timeout=1)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
