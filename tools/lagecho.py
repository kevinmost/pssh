#!/usr/bin/env python3
"""Fake laggy echo 'shell' for e2e tests.
Usage: lagecho.py <ms> [--noecho]
"""
import os
import select
import sys
import termios
import time
import tty


def main():
    if len(sys.argv) < 2:
        sys.stderr.write("Usage: lagecho.py <ms> [--noecho]\n")
        sys.exit(2)
    delay = float(sys.argv[1]) / 1000.0
    noecho = "--noecho" in sys.argv[2:]

    fd = sys.stdin.fileno()
    orig = termios.tcgetattr(fd)
    tty.setraw(fd)
    try:
        prompt = b"Password: " if noecho else b"$ "
        os.write(1, prompt)
        queue = []  # list of (due_time, bytes_to_send)
        line = bytearray()
        while True:
            timeout = 0.01
            if queue:
                timeout = max(0.0, min(0.02, queue[0][0] - time.monotonic()))
            r, _, _ = select.select([fd], [], [], timeout)
            now = time.monotonic()
            if r:
                data = os.read(fd, 1024)
                if not data:
                    break
                for b in data:
                    if b == 0x04:
                        return
                    if noecho:
                        continue
                    if b == 0x7F:
                        if line:
                            line.pop()
                            queue.append((now + delay, b"\x08 \x08"))
                    elif b == 0x17:
                        if line:
                            q = len(line)
                            while q > 0 and not chr(line[q - 1]).isalnum():
                                q -= 1
                            while q > 0 and chr(line[q - 1]).isalnum():
                                q -= 1
                            n = len(line) - q
                            if n > 0:
                                del line[q:]
                                queue.append((now + delay, b"\x08 \x08" * n))
                    elif b == ord("\r") or b == ord("\n"):
                        line.clear()
                        queue.append((now + delay, b"\r\n$ "))
                    elif 0x20 <= b <= 0x7E:
                        line.append(b)
                        queue.append((now + delay, bytes([b])))
            while queue and queue[0][0] <= time.monotonic():
                _, out = queue.pop(0)
                os.write(1, out)
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, orig)


if __name__ == "__main__":
    main()
