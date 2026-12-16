#!/usr/bin/env python3
"""PTY proxy that adds symmetric latency to any command.
Usage: lag.py <ms> [--] <cmd...>
"""
import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time
import tty


def get_winsize(fd):
    try:
        return struct.unpack("HHHH", fcntl.ioctl(fd, termios.TIOCGWINSZ, b"\x00" * 8))
    except OSError:
        return (24, 80, 0, 0)


def set_winsize(fd, ws):
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", *ws))
    except OSError:
        pass


def main():
    if len(sys.argv) < 3:
        sys.stderr.write("Usage: lag.py <ms> [--] <cmd...>\n")
        sys.exit(2)
    half_delay = float(sys.argv[1]) / 2000.0
    rest = sys.argv[2:]
    if rest and rest[0] == "--":
        rest = rest[1:]
    if not rest:
        sys.stderr.write("Usage: lag.py <ms> [--] <cmd...>\n")
        sys.exit(2)

    if not (os.isatty(0) and os.isatty(1)):
        os.execvp(rest[0], rest)

    ws = get_winsize(0)
    orig = termios.tcgetattr(0)
    master, slave = pty.openpty()
    set_winsize(slave, ws)

    def preexec():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        rest,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        preexec_fn=preexec,
        close_fds=True,
    )
    os.close(slave)

    winch = [False]

    def on_winch(_sig, _frame):
        winch[0] = True

    signal.signal(signal.SIGWINCH, on_winch)
    tty.setraw(0)
    try:
        in_q = []   # (due, bytes)
        out_q = []  # (due, bytes)
        eof_master = False
        while True:
            if winch[0]:
                winch[0] = False
                set_winsize(master, get_winsize(0))

            now = time.monotonic()
            while in_q and in_q[0][0] <= now:
                _, d = in_q.pop(0)
                os.write(master, d)
            while out_q and out_q[0][0] <= now:
                _, d = out_q.pop(0)
                os.write(1, d)

            if eof_master and not out_q:
                break

            timeout = 0.05
            for q in (in_q, out_q):
                if q:
                    timeout = min(timeout, max(0.0, q[0][0] - now))

            rfds = [0] + ([] if eof_master else [master])
            try:
                r, _, _ = select.select(rfds, [], [], timeout)
            except InterruptedError:
                continue

            now = time.monotonic()
            if 0 in r:
                d = os.read(0, 4096)
                if not d:
                    break
                in_q.append((now + half_delay, d))
            if master in r:
                try:
                    d = os.read(master, 4096)
                except OSError:
                    d = b""
                if not d:
                    eof_master = True
                else:
                    out_q.append((now + half_delay, d))
    finally:
        termios.tcsetattr(0, termios.TCSADRAIN, orig)
        os.close(master)

    rc = proc.wait()
    sys.exit(rc if rc >= 0 else 128 + (-rc))


if __name__ == "__main__":
    main()
