#!/usr/bin/env python3
"""End-to-end PTY tests for pssh."""
import fcntl
import os
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PSSH = os.path.join(ROOT, "target", "debug", "pssh")
LAGECHO = os.path.join(ROOT, "tools", "lagecho.py")


def run_in_pty(args, interact_fn, env_extra=None):
    master, slave = pty.openpty()
    fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    env = os.environ.copy()
    env["TERM"] = "xterm-256color"
    if env_extra:
        env.update(env_extra)

    def preexec():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        [PSSH] + args,
        stdin=slave,
        stdout=slave,
        stderr=slave,
        env=env,
        cwd=ROOT,
        preexec_fn=preexec,
        close_fds=True,
    )
    os.close(slave)

    def read_for(secs, stop_on=None):
        buf = bytearray()
        end = time.monotonic() + secs
        while time.monotonic() < end:
            rem = max(0.0, end - time.monotonic())
            r, _, _ = select.select([master], [], [], min(0.02, rem))
            if r:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                buf.extend(chunk)
                if b"\x1b[6n" in buf:
                    buf = buf.replace(b"\x1b[6n", b"")
                    os.write(master, b"\x1b[1;1R")
                if stop_on and stop_on in buf:
                    break
        return bytes(buf)

    try:
        interact_fn(master, read_for)
        rc = proc.wait(timeout=5)
    finally:
        try:
            os.close(master)
        except OSError:
            pass
    return rc


def t1():
    rc = run_in_pty(["-c", "exit 7"], lambda m, r: r(0.5), {"PSSH_SSH": "sh"})
    assert rc == 7, f"expected 7, got {rc}"


def t2():
    captured = bytearray()

    def fn(m, r):
        captured.extend(r(1.0))

    rc = run_in_pty(
        ["hello\\n"],
        fn,
        {"PSSH_SSH": "printf", "PSSH_PREDICT": "never"},
    )
    assert rc == 0, f"rc={rc}"
    assert b"hello" in captured, f"output={bytes(captured)!r}"


def t3():
    def fn(m, r):
        boot = r(2.0, stop_on=b"$ ")
        assert b"$ " in boot, f"no prompt: {boot!r}"
        os.write(m, b"h")
        time.sleep(0.8)
        r(0.2)
        os.write(m, b"e")
        out = r(0.2)
        assert b"e" in out and b"\x1b[4m" in out, f"expected underlined prediction in {out!r}"
        os.write(m, b"\x04")
        r(1.0)

    rc = run_in_pty(
        [],
        fn,
        {"PSSH_PREDICT": "always", "PSSH_SSH": f"python3 {LAGECHO} 400"},
    )
    assert rc == 0, f"rc={rc}"


def t4():
    seen = bytearray()

    def fn(m, r):
        boot = r(2.0, stop_on=b"Password: ")
        seen.extend(boot)
        assert b"Password: " in boot, f"no prompt: {boot!r}"
        for ch in b"secret":
            os.write(m, bytes([ch]))
            time.sleep(0.25)
            seen.extend(r(0.05))
        os.write(m, b"\x04")
        seen.extend(r(1.0))

    rc = run_in_pty(
        [],
        fn,
        {"PSSH_PREDICT": "always", "PSSH_SSH": f"python3 {LAGECHO} 400 --noecho"},
    )
    assert rc == 0, f"rc={rc}"
    after_prompt = bytes(seen).split(b"Password: ", 1)[1]
    for ch in b"secret":
        assert ch not in after_prompt, f"leaked {chr(ch)!r} in {after_prompt!r}"


def t5():
    env = os.environ.copy()
    env["PSSH_SSH"] = "cat"
    p = subprocess.run(
        [PSSH],
        input=b"hi\n",
        capture_output=True,
        env=env,
        timeout=5,
    )
    assert p.returncode == 0, f"rc={p.returncode}"
    assert p.stdout == b"hi\n", f"stdout={p.stdout!r}"


def t6():
    with tempfile.NamedTemporaryFile() as errf:
        master, slave = pty.openpty()
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        env["PSSH_SSH"] = "sh"

        def preexec():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        proc = subprocess.Popen(
            [PSSH, "-c", "echo out; echo err >&2"],
            stdin=slave,
            stdout=slave,
            stderr=errf.fileno(),
            env=env,
            cwd=ROOT,
            preexec_fn=preexec,
            close_fds=True,
        )
        os.close(slave)

        buf = bytearray()
        end = time.monotonic() + 1.0
        while time.monotonic() < end:
            r, _, _ = select.select([master], [], [], 0.02)
            if r:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                buf.extend(chunk)
                if b"\x1b[6n" in buf:
                    buf = buf.replace(b"\x1b[6n", b"")
                    os.write(master, b"\x1b[1;1R")
        rc = proc.wait(timeout=5)
        os.close(master)

        errf.seek(0)
        err_content = errf.read()
        assert rc == 0, f"rc={rc}"
        assert b"err" in err_content, f"stderr file={err_content!r}"
        assert b"out" in buf and b"err" not in buf, f"pty={bytes(buf)!r}"


def t7():
    def fn(m, r):
        boot = r(2.0, stop_on=b"$ ")
        assert b"$ " in boot, f"no prompt: {boot!r}"
        for ch in b"ab cd":
            os.write(m, bytes([ch]))
            time.sleep(0.6)
            r(0.1)
        os.write(m, b"\x17")
        out = r(0.2)
        assert b"\x1b[X" in out, f"expected predicted erase \\x1b[X in {out!r}"
        os.write(m, b"\x04")
        r(1.0)

    rc = run_in_pty(
        [],
        fn,
        {"PSSH_PREDICT": "always", "PSSH_SSH": f"python3 {LAGECHO} 400"},
    )
    assert rc == 0, f"rc={rc}"


def t8():
    env = os.environ.copy()
    env["PSSH_PREDICT"] = "bogus"
    env["PSSH_SSH"] = "true"
    p = subprocess.run([PSSH], capture_output=True, env=env, timeout=5)
    assert p.returncode == 2, f"rc={p.returncode}"
    assert b"invalid PSSH_PREDICT" in p.stderr, f"stderr={p.stderr!r}"


def t9():
    captured = bytearray()

    def fn(m, r):
        captured.extend(r(1.0))

    rc = run_in_pty(
        ["--predict", "-t", "host"],
        fn,
        {"PSSH_SSH": "echo"},
    )
    assert rc == 0, f"rc={rc}"
    assert b"--predict -t host" in captured, f"output={bytes(captured)!r}"


def main():
    tests = [
        ("T1", t1),
        ("T2", t2),
        ("T3", t3),
        ("T4", t4),
        ("T5", t5),
        ("T6", t6),
        ("T7", t7),
        ("T8", t8),
        ("T9", t9),
    ]
    failed = 0
    for name, fn in tests:
        try:
            fn()
            print(f"{name}: PASS")
        except Exception as e:
            print(f"{name}: FAIL: {e}")
            failed += 1
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
