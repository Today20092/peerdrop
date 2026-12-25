# python send.py inbox.secret job-42 report.pdf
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

# "check" and "retry" are safe to run by yourself, with the same id.
for _ in range(5):
    if reply.get("reason") == "paused":  # somebody paused it on purpose
        break
    if reply.get("recovery") not in ("check", "retry"):
        break
    time.sleep(5)
    reply = peerdrop(reply["recovery"], "--", reply["id"])

if reply["ok"]:
    print("Saved by the receiver")
elif reply.get("recovery") == "confirm_copy":
    print("Ask the user: sending again may make a second copy")
else:
    print("Not delivered:", reply.get("reason") or reply.get("state"))
sys.exit(0 if reply["ok"] else 1)
