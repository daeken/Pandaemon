# Inserted into the recovery process proxy before it launches the real server.
# Rehearsal delegates to the real server (including representative writes).
# Gated live startup commits only step 1, then exits before answering Probe.
if '--rehearse' not in sys.argv:
    import fcntl
    import sqlite3

    with open('writer.lock', 'a') as owner:
        fcntl.flock(owner, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with sqlite3.connect('board.sqlite') as db:
            db.execute('ALTER TABLE cards ADD COLUMN partially_migrated TEXT')
            db.commit()
        with open('transcripts/1/transcript.jsonl', 'ab') as transcript:
            transcript.write(b'candidate fragment\n')
        sys.exit('injected migration failure after committing step 1')

