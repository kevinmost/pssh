use pecho::engine::{Config, Engine, PredictMode, UnderlineMode, WordStyle};
use std::env;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::RawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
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

fn parse_predict(s: &str) -> Result<PredictMode, String> {
    match s {
        "adaptive" => Ok(PredictMode::Adaptive),
        "always" => Ok(PredictMode::Always),
        "never" => Ok(PredictMode::Never),
        _ => Err(format!("invalid --predict value: {s}")),
    }
}

fn parse_underline(s: &str) -> Result<UnderlineMode, String> {
    match s {
        "always" => Ok(UnderlineMode::Always),
        "never" => Ok(UnderlineMode::Never),
        _ => Err(format!("invalid --underline value: {s}")),
    }
}

fn parse_word_style(s: &str) -> Result<WordStyle, String> {
    match s {
        "alnum" => Ok(WordStyle::Alnum),
        "space" => Ok(WordStyle::Space),
        _ => Err(format!("invalid --word-style value: {s}")),
    }
}

struct Cli {
    cfg: Config,
    log_path: Option<String>,
    cmd: Vec<String>,
}

fn parse_cli() -> Result<Cli, (i32, String)> {
    let mut predict = match env::var("PECHO_PREDICT") {
        Ok(v) if !v.is_empty() => parse_predict(&v).map_err(|e| (2, e))?,
        _ => PredictMode::Adaptive,
    };
    let mut underline = match env::var("PECHO_UNDERLINE") {
        Ok(v) if !v.is_empty() => parse_underline(&v).map_err(|e| (2, e))?,
        _ => UnderlineMode::Always,
    };
    let mut word_style = match env::var("PECHO_WORD_STYLE") {
        Ok(v) if !v.is_empty() => parse_word_style(&v).map_err(|e| (2, e))?,
        _ => WordStyle::Alnum,
    };
    let mut log_path = env::var("PECHO_LOG").ok().filter(|v| !v.is_empty());

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        if a == "--help" || a == "-h" {
            return Err((
                0,
                "Usage: pecho [--predict adaptive|always|never] [--underline always|never] [--word-style alnum|space] [--log PATH] [--] <cmd> [args...]".to_string(),
            ));
        }
        if let Some(v) = a.strip_prefix("--predict=") {
            predict = parse_predict(v).map_err(|e| (2, e))?;
        } else if a == "--predict" {
            i += 1;
            let v = args.get(i).ok_or((2, "missing value for --predict".to_string()))?;
            predict = parse_predict(v).map_err(|e| (2, e))?;
        } else if let Some(v) = a.strip_prefix("--underline=") {
            underline = parse_underline(v).map_err(|e| (2, e))?;
        } else if a == "--underline" {
            i += 1;
            let v = args.get(i).ok_or((2, "missing value for --underline".to_string()))?;
            underline = parse_underline(v).map_err(|e| (2, e))?;
        } else if let Some(v) = a.strip_prefix("--word-style=") {
            word_style = parse_word_style(v).map_err(|e| (2, e))?;
        } else if a == "--word-style" {
            i += 1;
            let v = args.get(i).ok_or((2, "missing value for --word-style".to_string()))?;
            word_style = parse_word_style(v).map_err(|e| (2, e))?;
        } else if let Some(v) = a.strip_prefix("--log=") {
            log_path = Some(v.to_string());
        } else if a == "--log" {
            i += 1;
            let v = args.get(i).ok_or((2, "missing value for --log".to_string()))?;
            log_path = Some(v.to_string());
        } else if a.starts_with('-') {
            return Err((2, format!("unknown flag: {a}")));
        } else {
            break;
        }
        i += 1;
    }

    let cmd = args[i..].to_vec();
    if cmd.is_empty() {
        return Err((
            2,
            "Usage: pecho [--predict adaptive|always|never] [--underline always|never] [--word-style alnum|space] [--log PATH] [--] <cmd> [args...]".to_string(),
        ));
    }
    Ok(Cli {
        cfg: Config {
            predict,
            underline,
            word_style,
        },
        log_path,
        cmd,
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

fn main() {
    let cli = match parse_cli() {
        Ok(c) => c,
        Err((code, msg)) => {
            eprintln!("{msg}");
            std::process::exit(code);
        }
    };

    let stdin_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    let stdout_tty = unsafe { libc::isatty(libc::STDOUT_FILENO) } == 1;
    if !stdin_tty || !stdout_tty {
        let err = Command::new(&cli.cmd[0]).args(&cli.cmd[1..]).exec();
        eprintln!("pecho: exec {}: {err}", cli.cmd[0]);
        std::process::exit(127);
    }

    let mut log_file = cli.log_path.as_ref().and_then(|p| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });

    let (rows, cols) = get_winsize(libc::STDIN_FILENO);
    let mut engine = Engine::new(rows, cols, cli.cfg);

    let termios_guard = match TermiosGuard::enter_raw(libc::STDIN_FILENO) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("pecho: tcgetattr/tcsetattr: {e}");
            std::process::exit(1);
        }
    };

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
        drop(termios_guard);
        eprintln!("pecho: openpty: {}", std::io::Error::last_os_error());
        std::process::exit(1);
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

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                libc::close(slave_fd);
                libc::close(master_fd);
            }
            drop(termios_guard);
            eprintln!("pecho: spawn {}: {e}", cli.cmd[0]);
            std::process::exit(127);
        }
    };
    unsafe {
        libc::close(slave_fd);
    }

    if !early_input.is_empty() {
        let _ = write_all_fd(master_fd, &early_input);
    }

    let sigwinch = Arc::new(AtomicBool::new(false));
    let sigterm = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(libc::SIGWINCH, Arc::clone(&sigwinch));
    let _ = signal_hook::flag::register(libc::SIGTERM, Arc::clone(&sigterm));
    let _ = signal_hook::flag::register(libc::SIGHUP, Arc::clone(&sigterm));

    let mut buf = [0u8; 4096];
    let mut out = Vec::with_capacity(4096);

    loop {
        if sigterm.load(Ordering::Relaxed) {
            break;
        }
        if sigwinch.swap(false, Ordering::Relaxed) {
            let (nr, nc) = get_winsize(libc::STDIN_FILENO);
            set_winsize(master_fd, nr, nc);
            out.clear();
            engine.on_resize(nr, nc, Instant::now(), &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
        }

        let timeout_ms = if engine.has_pending() { 20 } else { 500 };
        let mut pfds = [
            libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: master_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let r = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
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
                break;
            }
            let input = &buf[..n as usize];
            out.clear();
            engine.on_input(input, now, &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
            let _ = write_all_fd(master_fd, input);
        } else if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }

        if (pfds[1].revents & libc::POLLIN) != 0 {
            let n = unsafe {
                libc::read(
                    master_fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            out.clear();
            engine.on_output(&buf[..n as usize], now, &mut out);
            if !out.is_empty() {
                let _ = write_all_fd(libc::STDOUT_FILENO, &out);
            }
        } else if (pfds[1].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }

        out.clear();
        engine.on_tick(Instant::now(), &mut out);
        if !out.is_empty() {
            let _ = write_all_fd(libc::STDOUT_FILENO, &out);
        }
        flush_logs(&mut log_file, &mut engine);
    }

    out.clear();
    engine.finish(&mut out);
    if !out.is_empty() {
        let _ = write_all_fd(libc::STDOUT_FILENO, &out);
    }
    flush_logs(&mut log_file, &mut engine);

    unsafe {
        libc::close(master_fd);
    }
    drop(termios_guard);

    let status = child.wait();
    if let Some(f) = log_file.as_mut() {
        let srtt = engine
            .srtt_ms()
            .map(|s| format!("{s:.1}ms"))
            .unwrap_or_else(|| "none".to_string());
        let _ = writeln!(
            f,
            "[{}] summary predicted={} shown={} confirmed={} resets={:?} srtt={}",
            ts_ms(),
            engine.stats.keys_predicted,
            engine.stats.keys_shown,
            engine.stats.keys_confirmed,
            engine.stats.resets,
            srtt
        );
    }

    match status {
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
