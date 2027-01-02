#!/usr/bin/env python3
"""The installer in a real terminal, through the real sudo: it must never be left stopped.

  python3 deploy/linux/tests/terminal.py                 get.sh, and the questions and gauge of install.sh, started
                                                         in every documented way; nothing is installed
  python3 deploy/linux/tests/terminal.py --run COMMAND   a real installation: Enter at each question
  --scripts DIR                                          get.sh and install.sh of another version

After a pipe (`curl … | sudo sh`), sudo starts the command in the background of the terminal, and brings it to
the front the first time it is stopped for using it. On Ubuntu 26.04, `stty size` is enough to be stopped, and
sudo-rs 0.2.13 then wakes up one process only. A release installed without a terminal shows nothing of this.

Needs Linux and a sudo that asks no password.
"""
import argparse
import fcntl
import functools
import hashlib
import http.server
import os
import pty
import re
import select
import shlex
import signal
import struct
import subprocess
import sys
import tarfile
import tempfile
import termios
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
# What install.sh does after its functions, in short: two questions, then two steps under the gauge.
SHORT = """
PLAIN=0 PACKAGE=0 YES=0
for o in "$@"; do if [ "$o" = --yes ]; then YES=1; fi; done
INSTALL_LOG="$(mktemp)"
if [ "$YES" -eq 0 ] && [ -t 0 ]; then INTERACTIVE=1; fi
choose ACCESS "Access:" 1 "lan|home" "nginx|Internet"
ask_yn GO "Install now?" n
gauge_start 2
step 1 "packages"; busy sleep 0.7
step 1 "service"; busy sleep 0.4
gauge_stop
rm -f "$INSTALL_LOG"
echo "END access=$ACCESS go=$GO"
"""


def stopped():
    """Processes stopped by job control (state T): {pid: line of ps}."""
    lines = subprocess.run(["ps", "-e", "-o", "pid=,ppid=,pgid=,tpgid=,stat=,args="], capture_output=True, text=True, check=True).stdout.splitlines()
    return {int(line.split()[0]): line for line in lines if line.split()[4].startswith("T")}


def terminal(command, answers=(), limit=60, idle=5):
    """Runs a command in a new terminal, as typed in a shell. Returns (exit code, output, questions answered);
    the code is None if the command had to be killed."""
    before, answers, output, unread, questions = stopped(), list(answers), "", "", 0
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        # set -m: each command in its own group, as in the shell of a person.
        os.execvp("bash", ["bash", "-c", "set -m\n" + command])
    start = last = time.monotonic()
    while True:
        ready, _, _ = select.select([fd], [], [], 0.5)
        now = time.monotonic()
        if ready:
            try:
                data = os.read(fd, 65536)
            except OSError:  # every process of the terminal has ended
                data = b""
            if not data:
                return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), output, questions
            text = data.decode("utf-8", "replace")
            sys.stdout.write(text)
            sys.stdout.flush()
            output, unread, last = output + text, unread + text, now
            continue
        # Silence after a line that ends with a space: a question (the gauge ends with the time).
        asked = re.split(r"[\r\n]", re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", unread))[-1]
        if asked.strip() and asked.endswith(" "):
            os.write(fd, (answers.pop(0) if answers else "").encode() + b"\n")
            unread, last, questions = "", now, questions + 1
            continue
        blocked = [line for p, line in stopped().items() if p not in before] if now - last > idle else []
        if blocked or now - start > limit:
            print("\n--- " + ("left stopped" if blocked else f"not finished after {limit} s") + " (pid, parent, group, group at the front, state, command)")
            print("\n".join(blocked))
            groups = {line.split()[2] for line in blocked}
            subprocess.run(["sudo", "-n", "kill", "-KILL", "--", *("-" + g for g in groups)], check=False)
            os.kill(pid, signal.SIGKILL)
            os.close(fd)
            os.waitpid(pid, 0)
            return None, output, questions


def short_release(scripts, folder):
    """A release made of the real get.sh and of the real functions of install.sh, which installs nothing."""
    with open(os.path.join(scripts, "install.sh"), encoding="utf-8") as f:
        functions, found, _ = f.read().partition('\n[ "$(id -u)" -eq 0 ] || die')
    assert found, "install.sh: end of the functions not found"
    name = f"homesmart-server-linux-{os.uname().machine}"
    os.makedirs(os.path.join(folder, name))
    for file, content in {"install.sh": functions + SHORT, "homesmart-server": "", "homesmart-cli": ""}.items():
        with open(os.path.join(folder, name, file), "w", encoding="utf-8") as f:
            f.write(content)
    archive = os.path.join(folder, name + ".tar.gz")
    with tarfile.open(archive, "w:gz") as t:
        t.add(os.path.join(folder, name), name)
    with open(archive, "rb") as f, open(os.path.join(folder, "SHA256SUMS"), "w", encoding="utf-8") as sums:
        sums.write(f"{hashlib.sha256(f.read()).hexdigest()}  {name}.tar.gz\n")
    with open(os.path.join(scripts, "get.sh"), encoding="utf-8") as f, open(os.path.join(folder, "install-server.sh"), "w", encoding="utf-8") as out:
        out.write(f.read())
    return os.path.join(folder, name, "install.sh")


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def every_way(scripts):
    with tempfile.TemporaryDirectory() as folder:
        install = shlex.quote(short_release(scripts, folder))
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=folder))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{server.server_port}"
        get, sudo = f"curl -fsS {base}/install-server.sh", f"sudo env HOMESMART_RELEASE_BASE={base}"
        asked, default = "END access=nginx go=1", "END access=lan go=0"
        ways = [
            (f'{sudo} sh -c "$({get})"', asked),
            (f'{sudo} sh -c "$({get})" install --yes', default),
            (f"{get} | {sudo} sh", asked),
            (f"{get} | {sudo} sh -s -- --yes", default),
            (f"{get} | {sudo} bash", asked),
            (f"true | sudo bash {install} --yes", default),
        ]
        failed = 0
        for command, expected in ways:
            print(f"\n=== {command}", flush=True)
            code, output, _ = terminal(command, ["2", "y"])
            good = code == 0 and expected in output and "100 %" in output
            failed += not good
            print(f"=== {'OK' if good else 'FAILED'} (code {code}, expected: {expected})", flush=True)
        server.shutdown()
        return failed


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--scripts", default=os.path.join(HERE, ".."))
    parser.add_argument("--run")
    options = parser.parse_args()
    os.environ.setdefault("TERM", "xterm-256color")
    if options.run:
        code, _, questions = terminal(options.run, limit=900, idle=20)
        print(f"\n=== code {code}, {questions} question(s)")
        sys.exit(0 if code == 0 and questions else 1)
    sys.exit(1 if every_way(options.scripts) else 0)
