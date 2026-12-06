#!/usr/bin/env python3
"""Sample the tick thread of the bench server: state, wchan, blocking syscall nr and args.

usage: sampler.py <seconds> <out>  (finds the beichenmc whose cmdline names run/t9/server.toml)
Writes one line whenever the state changes: T <monotonic_ms> <state> <wchan> <syscall_nr> <args...>
"""
import glob
import os
import sys
import time

secs = float(sys.argv[1])
out = open(sys.argv[2], "w")
MARKER = os.environ.get("SAMPLER_MARKER", "run/t9/server.toml")

def find_server():
    for d in glob.glob("/proc/[0-9]*"):
        try:
            cmd = open(d + "/cmdline", "rb").read().replace(b"\0", b" ").decode(errors="replace")
        except OSError:
            continue
        if "beichenmc" in cmd and MARKER in cmd:
            return int(os.path.basename(d))
    return None


def tick_tid(pid):
    for t in glob.glob(f"/proc/{pid}/task/[0-9]*"):
        try:
            if open(t + "/comm").read().strip() == "tick":
                return int(os.path.basename(t))
        except OSError:
            pass
    return None


deadline = time.time() + secs
pid = None
while pid is None and time.time() < deadline:
    pid = find_server()
    if pid is None:
        time.sleep(0.2)
tid = None
while tid is None and time.time() < deadline and pid is not None:
    tid = tick_tid(pid)
    if tid is None:
        time.sleep(0.2)
print(f"pid {pid} tick tid {tid}", file=sys.stderr)
last = None
while time.time() < deadline and tid is not None:
    t_ms = int(time.time() * 1000)
    try:
        stat = open(f"/proc/{pid}/task/{tid}/stat").read()
        state = stat.rsplit(")", 1)[1].split()[0]
        wchan = open(f"/proc/{pid}/task/{tid}/wchan").read().strip()
        try:
            sysc = open(f"/proc/{pid}/task/{tid}/syscall").read().split()
        except OSError:
            sysc = []
    except OSError as e:
        print(f"read error at {t_ms}: {e}", file=sys.stderr)
        break
    nr = sysc[0] if sysc else "?"
    rest = f"{state} {wchan} {nr} {' '.join(sysc[1:3])}"
    if rest != last:
        out.write(f"T {t_ms} {rest}\n")
        out.flush()
        last = rest
    time.sleep(0.005)
out.close()
