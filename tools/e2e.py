#!/usr/bin/env python3
"""End-to-end PTY tests for pssh."""
import contextlib
import fcntl
import os
import pty
import re
import select
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PSSH = os.path.join(ROOT, "target", "debug", "pssh")
LAGECHO = os.path.join(ROOT, "tools", "lagecho.py")


@contextlib.contextmanager
def make_config_env(config_toml=None, env_extra=None):
    with tempfile.TemporaryDirectory() as tmpdir:
        if config_toml is not None:
            cfg_dir = os.path.join(tmpdir, "pssh")
            os.makedirs(cfg_dir, exist_ok=True)
            with open(os.path.join(cfg_dir, "pssh.toml"), "w", encoding="utf-8") as f:
                f.write(config_toml)
        env = os.environ.copy()
        env.pop("KITTY_WINDOW_ID", None)
        env["XDG_CONFIG_HOME"] = tmpdir
        env["TERM"] = "xterm-256color"
        if env_extra:
            for k, v in env_extra.items():
                if v is None:
                    env.pop(k, None)
                else:
                    env[k] = v
        yield tmpdir, env


def run_in_pty(args, interact_fn, config_toml=None, env_extra=None):
    with make_config_env(config_toml, env_extra) as (_, env):
        master, slave = pty.openpty()
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))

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
    rc = run_in_pty(["-c", "exit 7"], lambda m, r: r(0.5), config_toml='ssh = "sh"\n')
    assert rc == 7, f"expected 7, got {rc}"


def t2():
    captured = bytearray()

    def fn(m, r):
        captured.extend(r(1.0))

    rc = run_in_pty(
        ["hello\\n"],
        fn,
        config_toml='ssh = "printf"\npredict = "never"\n',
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
        config_toml=f'predict = "always"\nssh = "python3 {LAGECHO} 400"\n',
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
        config_toml=f'predict = "always"\nssh = "python3 {LAGECHO} 400 --noecho"\n',
    )
    assert rc == 0, f"rc={rc}"
    after_prompt = bytes(seen).split(b"Password: ", 1)[1]
    for ch in b"secret":
        assert ch not in after_prompt, f"leaked {chr(ch)!r} in {after_prompt!r}"


def t5():
    with make_config_env('ssh = "cat"\n') as (_, env):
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
    with make_config_env('ssh = "sh"\n') as (_, env):
        with tempfile.NamedTemporaryFile() as errf:
            master, slave = pty.openpty()
            fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))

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
        config_toml=f'predict = "always"\nssh = "python3 {LAGECHO} 400"\n',
    )
    assert rc == 0, f"rc={rc}"


def t8():
    with make_config_env('predict = "bogus"\nssh = "true"\n') as (_, env):
        p = subprocess.run([PSSH], capture_output=True, env=env, timeout=5)
        assert p.returncode == 2, f"rc={p.returncode}"
        assert b"invalid `predict`" in p.stderr, f"stderr={p.stderr!r}"


def t9():
    captured = bytearray()

    def fn(m, r):
        captured.extend(r(1.0))

    rc = run_in_pty(
        ["--predict", "-t", "host"],
        fn,
        config_toml='ssh = "echo"\n',
    )
    assert rc == 0, f"rc={rc}"
    assert b"--predict -t host" in captured, f"output={bytes(captured)!r}"


def t10():
    with make_config_env('colour = "red"\n') as (_, env):
        p = subprocess.run([PSSH], capture_output=True, env=env, timeout=5)
        assert p.returncode == 2, f"rc={p.returncode}"
        assert b"unknown key `colour`" in p.stderr, f"stderr={p.stderr!r}"


def _write_stub(dirpath, name, body):
    path = os.path.join(dirpath, name)
    with open(path, "w", encoding="utf-8") as f:
        f.write(body)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def t11():
    with tempfile.TemporaryDirectory() as bindir:
        _write_stub(bindir, "ssh", '#!/bin/sh\necho "DEFAULT_SSH: $*"\n')
        captured = bytearray()
        rc = run_in_pty(
            ["-t", "myhost"],
            lambda m, r: captured.extend(r(1.0)),
            config_toml=None,
            env_extra={"PATH": f"{bindir}:{os.environ.get('PATH', '')}"},
        )
        assert rc == 0, f"rc={rc}"
        assert b"DEFAULT_SSH: -t myhost" in captured, f"output={bytes(captured)!r}"


def t12():
    with tempfile.TemporaryDirectory() as bindir:
        _write_stub(bindir, "stub-s", '#!/bin/sh\necho "PLAIN: $*"\n')
        _write_stub(bindir, "stub-k", '#!/bin/sh\necho "KITTY: $*"\n')
        cfg = 'ssh = "stub-s"\nkitty_ssh = "stub-k"\n'
        path = f"{bindir}:{os.environ.get('PATH', '')}"

        cap1 = bytearray()
        rc1 = run_in_pty(
            ["host1"],
            lambda m, r: cap1.extend(r(1.0)),
            config_toml=cfg,
            env_extra={"PATH": path},
        )
        assert rc1 == 0, f"rc1={rc1}"
        assert b"PLAIN: host1" in cap1, f"cap1={bytes(cap1)!r}"

        cap2 = bytearray()
        rc2 = run_in_pty(
            ["host2"],
            lambda m, r: cap2.extend(r(1.0)),
            config_toml=cfg,
            env_extra={"PATH": path, "KITTY_WINDOW_ID": "42"},
        )
        assert rc2 == 0, f"rc2={rc2}"
        assert b"KITTY: host2" in cap2, f"cap2={bytes(cap2)!r}"


def t13():
    rc = run_in_pty([], lambda m, r: r(0.5), config_toml='ssh = ["sh", "-c", "exit 7"]\n')
    assert rc == 7, f"expected 7, got {rc}"


def t14():
    with tempfile.TemporaryDirectory() as logdir:
        log_path = os.path.join(logdir, "p.log")
        rc = run_in_pty(
            ["-c", "echo hi"],
            lambda m, r: r(0.5),
            config_toml=f'ssh = "sh"\nlog = "{log_path}"\n',
        )
        assert rc == 0, f"rc={rc}"
        assert os.path.exists(log_path), "log file not created"
        with open(log_path, "r", encoding="utf-8") as f:
            content = f.read()
        assert "summary predicted=" in content, f"expected summary in log: {content!r}"


def t15():
    with tempfile.TemporaryDirectory() as tmp:
        bindir = os.path.join(tmp, "bin")
        os.makedirs(bindir)
        _write_stub(bindir, "stub-s", '#!/bin/sh\necho "PLAIN: $*"\n')
        _write_stub(bindir, "stub-k", '#!/bin/sh\necho "KITTY: $*"\n')
        log_path = os.path.join(tmp, "p.log")
        cfg = f'ssh = "stub-s"\nkitty_ssh = "stub-k"\nlog = "{log_path}"\n'
        env_extra = {
            "PATH": f"{bindir}:{os.environ.get('PATH', '')}",
            "KITTY_WINDOW_ID": "42",
        }

        cap_a = bytearray()
        rc_a = run_in_pty(
            ["host", "zmx list"],
            lambda m, r: cap_a.extend(r(1.0)),
            config_toml=cfg,
            env_extra=env_extra,
        )
        assert rc_a == 0, f"rc_a={rc_a}"
        assert b"PLAIN: host zmx list" in cap_a, f"cap_a={bytes(cap_a)!r}"
        assert b"KITTY:" not in cap_a, f"cap_a={bytes(cap_a)!r}"
        assert not os.path.exists(log_path), "PTY loop ran for remote command without -t"

        cap_b = bytearray()
        rc_b = run_in_pty(
            ["-T", "host"],
            lambda m, r: cap_b.extend(r(1.0)),
            config_toml=cfg,
            env_extra=env_extra,
        )
        assert rc_b == 0, f"rc_b={rc_b}"
        assert b"PLAIN: -T host" in cap_b, f"cap_b={bytes(cap_b)!r}"
        assert b"KITTY:" not in cap_b, f"cap_b={bytes(cap_b)!r}"
        assert not os.path.exists(log_path), "PTY loop ran for -T"

        cap_c = bytearray()
        rc_c = run_in_pty(
            ["-t", "host", "zmx attach a"],
            lambda m, r: cap_c.extend(r(1.0)),
            config_toml=cfg,
            env_extra=env_extra,
        )
        assert rc_c == 0, f"rc_c={rc_c}"
        assert b"KITTY: -t host zmx attach a" in cap_c, f"cap_c={bytes(cap_c)!r}"
        assert os.path.exists(log_path), "PTY loop did not run for -t"


def t16():
    pat = re.compile(r"^pssh \d+\.\d+\.\d+( \([0-9a-f]{7}\))?$")
    with make_config_env('ssh = "echo"\n') as (_, env):
        r1 = subprocess.run([PSSH, "--version"], env=env, capture_output=True, text=True, timeout=10)
        assert r1.returncode == 0, f"r1.rc={r1.returncode} stderr={r1.stderr!r}"
        lines1 = r1.stdout.splitlines()
        assert len(lines1) == 2, f"lines1={lines1!r}"
        assert pat.match(lines1[0]), f"line0={lines1[0]!r}"
        assert lines1[1] == "-V", f"line1={lines1[1]!r}"

        r3 = subprocess.run(
            [PSSH, "--version", "x"], env=env, capture_output=True, text=True, timeout=10
        )
        assert r3.returncode == 0, f"r3.rc={r3.returncode}"
        assert r3.stdout.strip() == "--version x", f"r3.stdout={r3.stdout!r}"

    with make_config_env('ssh = "/nonexistent/pssh-test-ssh"\n') as (_, env):
        r2 = subprocess.run([PSSH, "--version"], env=env, capture_output=True, text=True, timeout=10)
        assert r2.returncode == 0, f"r2.rc={r2.returncode} stderr={r2.stderr!r}"
        lines2 = r2.stdout.splitlines()
        assert len(lines2) == 1, f"lines2={lines2!r}"
        assert pat.match(lines2[0]), f"line0={lines2[0]!r}"


def t17():
    with tempfile.TemporaryDirectory() as bindir:
        _write_stub(bindir, "kitten", '#!/bin/sh\necho "KITTEN: $*"\n')
        _write_stub(bindir, "ssh", '#!/bin/sh\necho "PLAIN: $*"\n')
        env_extra = {
            "PATH": f"{bindir}:{os.environ.get('PATH', '')}",
            "KITTY_WINDOW_ID": "42",
        }

        cap1 = bytearray()
        rc1 = run_in_pty(
            ["-t", "host"],
            lambda m, r: cap1.extend(r(1.0)),
            config_toml=None,
            env_extra=env_extra,
        )
        assert rc1 == 0, f"rc1={rc1}"
        assert b"KITTEN: ssh -t host" in cap1, f"cap1={bytes(cap1)!r}"

        cap2 = bytearray()
        rc2 = run_in_pty(
            ["-t", "host"],
            lambda m, r: cap2.extend(r(1.0)),
            config_toml="kitty_ssh = false\n",
            env_extra=env_extra,
        )
        assert rc2 == 0, f"rc2={rc2}"
        assert b"PLAIN: -t host" in cap2, f"cap2={bytes(cap2)!r}"

        cap3 = bytearray()
        rc3 = run_in_pty(
            ["host", "cmd"],
            lambda m, r: cap3.extend(r(1.0)),
            config_toml=None,
            env_extra=env_extra,
        )
        assert rc3 == 0, f"rc3={rc3}"
        assert b"PLAIN: host cmd" in cap3, f"cap3={bytes(cap3)!r}"


def t18():
    with tempfile.TemporaryDirectory() as tmp:
        counter = os.path.join(tmp, "count")
        stub = os.path.join(tmp, "ssh-once")
        _write_stub(
            tmp,
            "ssh-once",
            f'#!/bin/sh\nif [ ! -f "{counter}" ]; then\n  echo 1 > "{counter}"\n  echo RUN1\n  exit 255\nfi\necho RUN2\nexit 0\n',
        )

        # reconnect = true, gate = 0 -> reconnects and exits 0
        cap1 = bytearray()
        rc1 = run_in_pty(
            ["host"],
            lambda m, r: cap1.extend(r(3.0)),
            config_toml=f'ssh = "{stub}"\nreconnect = true\nreconnect_gate_secs = 0\n',
        )
        assert rc1 == 0, f"rc1={rc1} cap1={bytes(cap1)!r}"
        assert b"RUN1" in cap1 and b"reconnecting" in cap1 and b"RUN2" in cap1, (
            f"cap1={bytes(cap1)!r}"
        )

        # reconnect omitted -> no retry, rc 255
        if os.path.exists(counter):
            os.remove(counter)
        cap2 = bytearray()
        rc2 = run_in_pty(
            ["host"],
            lambda m, r: cap2.extend(r(1.0)),
            config_toml=f'ssh = "{stub}"\n',
        )
        assert rc2 == 255, f"rc2={rc2}"
        assert b"RUN2" not in cap2, f"cap2={bytes(cap2)!r}"

        # reconnect = true, default gate (30) -> first session too short, rc 255
        if os.path.exists(counter):
            os.remove(counter)
        cap3 = bytearray()
        rc3 = run_in_pty(
            ["host"],
            lambda m, r: cap3.extend(r(1.0)),
            config_toml=f'ssh = "{stub}"\nreconnect = true\n',
        )
        assert rc3 == 255, f"rc3={rc3}"
        assert b"RUN2" not in cap3, f"cap3={bytes(cap3)!r}"

        # Ctrl-C during reconnect wait exits promptly with 255
        _write_stub(tmp, "ssh-255", "#!/bin/sh\nexit 255\n")
        stub_255 = os.path.join(tmp, "ssh-255")
        cap4 = bytearray()

        def ctrl_c(m, r):
            cap4.extend(r(1.5, stop_on=b"reconnecting"))
            assert b"reconnecting" in cap4, f"cap4={bytes(cap4)!r}"
            os.write(m, b"\x03")
            cap4.extend(r(0.5))

        rc4 = run_in_pty(
            ["host"],
            ctrl_c,
            config_toml=f'ssh = "{stub_255}"\nreconnect = true\nreconnect_gate_secs = 0\n',
        )
        assert rc4 == 255, f"rc4={rc4}"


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
        ("T10", t10),
        ("T11", t11),
        ("T12", t12),
        ("T13", t13),
        ("T14", t14),
        ("T15", t15),
        ("T16", t16),
        ("T17", t17),
        ("T18", t18),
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
