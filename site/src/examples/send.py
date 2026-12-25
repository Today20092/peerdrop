# python send.py inbox.secret nightly-report-2026-12-25 report.pdf
import json
import subprocess
import sys
import time


# No shell: every argument stays one argument.
def peerdrop(*args):
    done = subprocess.run(["peerdrop", *args], stdout=subprocess.PIPE)
    return json.loads(done.stdout)  # a failure prints JSON too


link_file, job_id, *files = sys.argv[1:]
reply = peerdrop("send", "--to", link_file, "--id", job_id, "--", *files)

# The files are not the ones this id stands for. Did those arrive?
changed = reply.get("reason") == "source_changed"
if changed:
    reply = peerdrop("check", "--", job_id)

# "check" and "retry" are safe to run by yourself, with the same id.
# If the receiver is off, one attempt can take 96 s, so this can take 10 minutes.
for _ in range(5):
    if reply.get("reason") == "paused":  # somebody paused it on purpose
        break
    if reply.get("recovery") not in ("check", "retry"):
        break
    time.sleep(5)
    reply = peerdrop(reply["recovery"], "--", reply["id"])

delivered = reply["ok"] and not changed
if delivered:
    print("Saved by the receiver")
elif reply["ok"]:
    print("This id arrived earlier. A file was rewritten since. Sent nothing now")
elif reply.get("recovery") == "confirm_copy":
    print("Ask the user: sending again may make a second copy")
else:
    reason = reply.get("reason") or reply.get("state")
    print("Not delivered:", reason, reply.get("message", ""))
sys.exit(0 if delivered else 1)
