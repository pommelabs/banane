"""Runs Claude Code's Remote Control on this machine, without anyone at it.

Claude Code asks a few questions in its terminal: the login code, whether
to enable Remote Control, and whether to trust the folder. This script runs
claude in a pseudo console (pywinpty), so it can be driven from Systems
Manager Run Command or a scheduled task, and logs what claude prints.

    python claude-rc.py login   # writes the sign-in URL to login.log, then
                                # waits for the code in code.txt
    python claude-rc.py serve   # runs `claude remote-control` in the
                                # current folder, restarting it if it stops

Files live in C:\\bootstrap\\claude.
"""

import os
import queue
import re
import sys
import threading
import time

from winpty import PtyProcess

HOME = r"C:\bootstrap\claude"
CLAUDE = os.path.expandvars(r"%USERPROFILE%\.local\bin\claude.exe")
ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*(\x07|\x1b\\)|\x1b[=>()][0-9A-Za-z]?")


def OSC8_TARGET(esc):
    m = re.match(r"\x1b\]8;[^;]*;([^\x07\x1b]+)", esc)
    return f" <{m.group(1)}> " if m else ""


def log_to(name):
    os.makedirs(HOME, exist_ok=True)
    return open(os.path.join(HOME, name), "a", encoding="utf-8", buffering=1)


def spawn(args, cwd=None):
    return PtyProcess.spawn([CLAUDE] + args, cwd=cwd or os.getcwd(), dimensions=(50, 400))


def pump(proc, log, answer):
    """Copies claude's output to the log and answers its questions.

    answer(text) gets the output seen since the last answer and returns what
    to type, or None. Anything written to input.txt is typed too (\\r for
    Enter). Returns when claude exits.
    """
    chunks = queue.Queue()

    def reader():
        while True:
            try:
                chunks.put(proc.read(4096))
            except EOFError:
                chunks.put(None)
                return

    threading.Thread(target=reader, daemon=True).start()
    raw = open(log.name + ".raw", "a", encoding="utf-8", buffering=1)
    typed = os.path.join(HOME, "input.txt")
    pending = ""
    while True:
        try:
            chunk = chunks.get(timeout=1)
        except queue.Empty:
            chunk = ""
            if not proc.isalive():
                break
        if chunk is None:
            break
        if os.path.exists(typed):
            keys = open(typed, encoding="utf-8").read().replace("\\r", "\r")
            os.remove(typed)
            proc.write(keys)
            log.write(f"\n[claude-rc typed {keys!r} from input.txt]\n")
        if not chunk:
            continue
        raw.write(chunk)
        # Links come as OSC 8 escapes, whose target is the full URL.
        text = ANSI.sub(lambda m: OSC8_TARGET(m.group(0)), chunk)
        log.write(text)
        pending += text
        reply = answer(pending)
        if reply is not None:
            time.sleep(0.5)
            proc.write(reply)
            log.write(f"\n[claude-rc typed {reply!r}]\n")
            pending = ""
    return proc.exitstatus


def login():
    log = log_to("login.log")
    code_file = os.path.join(HOME, "code.txt")
    if os.path.exists(code_file):
        os.remove(code_file)
    proc = spawn(["auth", "login"])

    def answer(seen):
        low = seen.lower()
        if "paste code" in low:
            log.write(f"\n[claude-rc waiting for {code_file}]\n")
            while not os.path.exists(code_file):
                time.sleep(1)
            time.sleep(0.5)
            code = open(code_file, encoding="utf-8").read().strip()
            os.remove(code_file)
            return code + "\r"
        if "login successful" in low or "press enter" in low:
            return "\r"
        if "select login method" in low or "claude account with subscription" in low:
            return "\r"
        return None

    status = pump(proc, log, answer)
    log.write(f"\n[claude-rc login exited {status}]\n")
    return status


def serve():
    log = log_to("remote-control.log")

    def answer(seen):
        low = seen.lower()
        if "(y/n)" in low:
            return "y\r"
        if "trust" in low and ("yes" in low or "enter to confirm" in low):
            return "\r"
        return None

    while True:
        log.write(f"\n[claude-rc {time.strftime('%Y-%m-%dT%H:%M:%S')} starting remote-control in {os.getcwd()}]\n")
        proc = spawn(["remote-control", "--name", "banane-win", "--spawn", "worktree"])
        status = pump(proc, log, answer)
        log.write(f"\n[claude-rc remote-control exited {status}; restarting in 60s]\n")
        time.sleep(60)


if __name__ == "__main__":
    {"login": login, "serve": serve}[sys.argv[1]]()
