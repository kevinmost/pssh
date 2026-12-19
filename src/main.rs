use pssh::config;
use pssh::engine::{Config, Engine};
use std::env;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::RawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TermiosGuard {
    fd: RawFd,
    orig: libc::termios,
}

impl TermiosGuard {
    fn enter_raw(fd: RawFd) -> std::io::Result<Self> {
        let mut orig = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut raw = orig;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { fd, orig })
    }
}

impl Drop for TermiosGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
        }
    }
}

fn get_winsize(fd: RawFd) -> (u16, u16) {
    let mut ws = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0
        && ws.ws_row > 0
        && ws.ws_col > 0
    {
        (ws.ws_row, ws.ws_col)
    } else {
        (24, 80)
    }
}

fn set_winsize(fd: RawFd, rows: u16, cols: u16) {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &ws);
    }
}

fn write_all_fd(fd: RawFd, mut buf: &[u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        let n = unsafe { libc::write(fd, buf.as_ptr() as *const libc::c_void, buf.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

fn read_cpr(stdin_fd: RawFd, stdout_fd: RawFd) -> (Option<(u16, u16)>, Vec<u8>) {
    let _ = write_all_fd(stdout_fd, b"\x1b[6n");
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut buf = Vec::new();
    let mut tmp = [0u8; 256];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem_ms = deadline.duration_since(now).as_millis().min(300) as i32;
        let mut pfd = libc::pollfd {
            fd: stdin_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if r == 0 {
            break;
        }
        let n = unsafe { libc::read(stdin_fd, tmp.as_mut_ptr() as *mut libc::c_void, tmp.len()) };
        if n <= 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n as usize]);
        if let Some((pos, end, row, col)) = find_cpr(&buf) {
            let mut rest = Vec::with_capacity(buf.len() - (end - pos));
            rest.extend_from_slice(&buf[..pos]);
            rest.extend_from_slice(&buf[end..]);
            return (Some((row, col)), rest);
        }
    }
    (None, buf)
}

fn find_cpr(buf: &[u8]) -> Option<(usize, usize, u16, u16)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == 0x1b && buf[i + 1] == b'[' {
            let start = i;
            let mut j = i + 2;
            while j < buf.len() && (buf[j].is_ascii_digit() || buf[j] == b';') {
                j += 1;
            }
            if j < buf.len() && buf[j] == b'R' {
                if let Ok(inner) = std::str::from_utf8(&buf[i + 2..j]) {
                    if let Some((r_s, c_s)) = inner.split_once(';') {
                        if let (Ok(r), Ok(c)) = (r_s.parse::<u16>(), c_s.parse::<u16>()) {
                            return Some((start, j + 1, r, c));
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}

struct Cli {
    cfg: Config,
    log_path: Option<PathBuf>,
    cmd: Vec<String>,
    passthrough_cmd: Vec<String>,
    interactive: bool,
    reconnect: bool,
    reconnect_gate_secs: u64,
}

fn on_path(name: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && (meta.permissions().mode() & 0o111) != 0 {
                return true;
            }
        }
    }
    false
}

fn load_cli() -> Result<Cli, (i32, String)> {
    let xdg = env::var("XDG_CONFIG_HOME").ok();
    let home = env::var("HOME").ok();
    let in_kitty = env::var("KITTY_WINDOW_ID")
        .map(|v| !v.is_empty())
        .unwrap_or(false);

    let mut settings = match config::config_path(xdg.as_deref(), home.as_deref()) {
        Some(path) => config::load(&path, home.as_deref(), in_kitty).map_err(|e| (2, e))?,
        None => config::parse("", home.as_deref(), in_kitty).map_err(|e| (2, e))?,
    };

    if settings.kitty_auto && on_path("kitten") {
        settings.ssh = vec!["kitten".to_string(), "ssh".to_string()];
    }

    let ssh_args: Vec<String> = env::args().skip(1).collect();
    let interactive = config::is_interactive_ssh(&ssh_args);

    let mut cmd = settings.ssh;
    cmd.extend(ssh_args.iter().cloned());

    let mut passthrough_cmd = settings.passthrough_ssh;
    passthrough_cmd.extend(ssh_args);

    Ok(Cli {
        cfg: Config {
            predict: settings.predict,
            word_style: settings.word_style,
        },
        log_path: settings.log,
        cmd,
        passthrough_cmd,
        interactive,
        reconnect: settings.reconnect,
        reconnect_gate_secs: settings.reconnect_gate_secs,
    })
}

fn ts_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn flush_logs(log_file: &mut Option<File>, engine: &mut Engine) {
    let lines = engine.drain_logs();
    if let Some(f) = log_file.as_mut() {
        let ts = ts_ms();
        for line in lines {
            let _ = writeln!(f, "[{ts}] {line}");
        }
    }
}

fn version_string() -> String {
    match option_env!("PSSH_GIT_HASH") {
        Some(hash) => format!("pssh {} ({hash})", env!("CARGO_PKG_VERSION")),
        None => format!("pssh {}", env!("CARGO_PKG_VERSION")),
    }
}

/// `pssh --version`: our version, then whatever the configured ssh says for `-V`.
fn print_version_and_exit() -> ! {
    println!("{}", version_string());
    let _ = std::io::stdout().flush();
    if let Ok(cli) = load_cli() {
        let mut cmd = cli.passthrough_cmd;
        cmd.pop(); // the `--version` argument
        cmd.push("-V".to_string());
        let _ = Command::new(&cmd[0]).args(&cmd[1..]).status();
    }
    std::process::exit(0);
}

struct Session {
    master_fd: RawFd,
    child: std::process::Child,
    engine: Engine,
    started: Instant,
}

enum End {
    ChildGone,
    StdinClosed,
    Signal,
}

fn start_session(cli: &Cli) -> Result<Session, (i32, String)> {
    let (rows, cols) = get_winsize(libc::STDIN_FILENO);
    let mut engine = Engine::new(rows, cols, cli.cfg);

    let (cpr, early_input) = read_cpr(libc::STDIN_FILENO, libc::STDOUT_FILENO);
    if let Some((r, c)) = cpr {
        engine.set_cursor_hint(r, c);
    }

    let mut master_fd: RawFd = -1;
    let mut slave_fd: RawFd = -1;
    let mut ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    if unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    } != 0
    {
        return Err((
            1,
            format!("pssh: openpty: {}", std::io::Error::last_os_error()),
        ));
    }

    let stderr_tty = unsafe { libc::isatty(libc::STDERR_FILENO) } == 1;
    let mut cmd = Command::new(&cli.cmd[0]);
    cmd.args(&cli.cmd[1..]);
    unsafe {
        cmd.stdin(Stdio::from_raw_fd_dup(slave_fd))
            .stdout(Stdio::from_raw_fd_dup(slave_fd));
        if stderr_tty {
            cmd.stderr(Stdio::from_raw_fd_dup(slave_fd));
        } else {
            cmd.stderr(Stdio::inherit());
        }
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                libc::close(slave_fd);
                libc::close(master_fd);
            }
            return Err((127, format!("pssh: spawn {}: {e}", cli.cmd[0])));
        }
    };
    unsafe {
        libc::close(slave_fd);
    }

    if !early_input.is_empty() {
        let _ = write_all_fd(master_fd, &early_input);
    }

    Ok(Session {
        master_fd,
        child,
        engine,
        started: Instant::now(),
    })
}

fn run_session(
    s: &mut Session,
    sigwinch: &AtomicBool,
    sigterm: &AtomicBool,
    log_file: &mut Option<File>,
) -> End {
    let mut buf = [0u8; 4096];
    let mut out = Vec::with_capacity(4096);

    loop {
        if sigterm.load(Ordering::Relaxed) {
            return End::Signal;
        }
        if sigwinch.swap(false, Ordering::Relaxed) {
            let (nr, nc) = get_winsize(libc::STDIN_FILENO);
            set_winsize(s.master_fd, nr, nc);
            out.clear();
            s.engine.on_resize(nr, nc, Instant::now(), &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
        }

        let timeout_ms = if s.engine.has_pending() { 20 } else { 500 };
        let mut pfds = [
            libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: s.master_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let r = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return End::ChildGone;
        }

        let now = Instant::now();

        if (pfds[0].revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    libc::STDIN_FILENO,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                return End::StdinClosed;
            }
            let input = &buf[..n as usize];
            out.clear();
            s.engine.on_input(input, now, &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
            let _ = write_all_fd(s.master_fd, input);
        } else if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            return End::StdinClosed;
        }

        if (pfds[1].revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    s.master_fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                return End::ChildGone;
            }
            out.clear();
            s.engine.on_output(&buf[..n as usize], now, &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
        } else if (pfds[1].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            return End::ChildGone;
        }

        out.clear();
        s.engine.on_tick(Instant::now(), &mut out);
        if !out.is_empty() {
            let _ = write_all_fd(libc::STDOUT_FILENO, &out);
        }
        flush_logs(log_file, &mut s.engine);
    }
}

fn wait_or_quit(d: Duration, sigterm: &AtomicBool) -> bool {
    let deadline = Instant::now() + d;
    let mut tmp = [0u8; 256];
    loop {
        if sigterm.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let slice = deadline
            .duration_since(now)
            .as_millis()
            .min(200) as i32;
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd, 1, slice) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        if r > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    libc::STDIN_FILENO,
                    tmp.as_mut_ptr() as *mut libc::c_void,
                    tmp.len(),
                )
            };
            if n <= 0 {
                return false;
            }
            if tmp[..n as usize].contains(&0x03) {
                return false;
            }
        } else if r > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            return false;
        }
    }
}

fn main() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() == Some("--version") && args.next().is_none() {
        print_version_and_exit();
    }

    let cli = match load_cli() {
        Ok(c) => c,
        Err((code, msg)) => {
            eprintln!("{msg}");
            std::process::exit(code);
        }
    };

    let stdin_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    let stdout_tty = unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    if !stdin_tty || !stdout_tty || !cli.interactive {
        let err = Command::new(&cli.passthrough_cmd[0])
            .args(&cli.passthrough_cmd[1..])
            .exec();
        eprintln!("pssh: exec {}: {err}", cli.passthrough_cmd[0]);
        std::process::exit(127);
    }

    let mut log_file = cli.log_path.as_ref().and_then(|p| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });

    let termios_guard = match TermiosGuard::enter_raw(libc::STDIN_FILENO) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("pssh: tcgetattr/tcsetattr: {e}");
            std::process::exit(1);
        }
    };

    let sigwinch = Arc::new(AtomicBool::new(false));
    let sigterm = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(libc::SIGWINCH, Arc::clone(&sigwinch));
    let _ = signal_hook::flag::register(libc::SIGTERM, Arc::clone(&sigterm));
    let _ = signal_hook::flag::register(libc::SIGHUP, Arc::clone(&sigterm));

    let gate = Duration::from_secs(cli.reconnect_gate_secs);
    let mut eligible = false;
    let mut delay = 1u64;
    let mut out = Vec::with_capacity(4096);

    let exit_status = loop {
        let mut s = match start_session(&cli) {
            Ok(s) => s,
            Err((code, msg)) => {
                drop(termios_guard);
                eprintln!("{msg}");
                std::process::exit(code);
            }
        };

        let end = run_session(&mut s, &sigwinch, &sigterm, &mut log_file);
        let uptime = s.started.elapsed();

        out.clear();
        s.engine.finish(&mut out);
        if !out.is_empty() {
            let _ = write_all_fd(libc::STDOUT_FILENO, &out);
        }
        flush_logs(&mut log_file, &mut s.engine);

        unsafe {
            libc::close(s.master_fd);
        }

        let status = s.child.wait();
        if let Some(f) = log_file.as_mut() {
            let srtt = s
                .engine
                .srtt_ms()
                .map(|v| format!("{v:.1}ms"))
                .unwrap_or_else(|| "none".to_string());
            let _ = writeln!(
                f,
                "[{}] summary predicted={} shown={} confirmed={} resets={:?} srtt={}",
                ts_ms(),
                s.engine.stats.keys_predicted,
                s.engine.stats.keys_shown,
                s.engine.stats.keys_confirmed,
                s.engine.stats.resets,
                srtt
            );
        }

        if uptime >= gate {
            eligible = true;
            delay = 1;
        }
        let code = status.as_ref().ok().and_then(|st| st.code());
        let dropped = matches!(end, End::ChildGone) && code == Some(255);
        if !(cli.reconnect && dropped && eligible) {
            break status;
        }

        let notice = format!(
            "\x1b[0m\x1b[?1049l\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\r\npssh: connection lost; reconnecting in {delay}s (Ctrl-C to quit)\r\n"
        );
        let _ = write_all_fd(libc::STDOUT_FILENO, notice.as_bytes());
        if let Some(f) = log_file.as_mut() {
            let _ = writeln!(f, "[{}] reconnect delay={delay}s", ts_ms());
        }
        if !wait_or_quit(Duration::from_secs(delay), &sigterm) {
            break status;
        }
        delay = (delay * 2).min(30);
    };

    drop(termios_guard);

    match exit_status {
        Ok(s) => {
            if let Some(code) = s.code() {
                std::process::exit(code);
            }
            if let Some(sig) = s.signal() {
                std::process::exit(128 + sig);
            }
            std::process::exit(1);
        }
        Err(_) => std::process::exit(1),
    }
}

trait FromRawFdDup {
    unsafe fn from_raw_fd_dup(fd: RawFd) -> Self;
}

impl FromRawFdDup for Stdio {
    unsafe fn from_raw_fd_dup(fd: RawFd) -> Self {
        use std::os::fd::FromRawFd;
        let duped = libc::dup(fd);
        Stdio::from_raw_fd(duped)
    }
}
