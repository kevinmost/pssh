use pssh::engine::{Config, Engine, PredictMode, WordStyle};
use pssh::ground::GroundTracker;
use std::collections::VecDeque;
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

struct Harness {
    engine: Engine,
    real: vt100::Parser,
    reference: vt100::Parser,
    now: Instant,
}

impl Harness {
    fn new(rows: u16, cols: u16) -> Self {
        Self::with_cfg(
            rows,
            cols,
            Config {
                predict: PredictMode::Always,
                word_style: WordStyle::Alnum,
            },
        )
    }

    fn with_cfg(rows: u16, cols: u16, cfg: Config) -> Self {
        let r = NonZeroU16::new(rows).unwrap();
        let c = NonZeroU16::new(cols).unwrap();
        Self {
            engine: Engine::new(rows, cols, cfg),
            real: vt100::Parser::new(r, c, 0),
            reference: vt100::Parser::new(r, c, 0),
            now: Instant::now(),
        }
    }

    fn advance(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
    }

    fn server(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.engine.on_output(bytes, self.now, &mut out);
        self.real.process(&out);
        self.reference.process(bytes);
        out
    }

    fn input(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.engine.on_input(bytes, self.now, &mut out);
        self.real.process(&out);
        out
    }

    fn tick(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.engine.on_tick(self.now, &mut out);
        self.real.process(&out);
        out
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Vec<u8> {
        let mut out = Vec::new();
        self.engine.on_resize(rows, cols, self.now, &mut out);
        self.real.process(&out);
        let r = NonZeroU16::new(rows).unwrap();
        let c = NonZeroU16::new(cols).unwrap();
        self.real.set_size(r, c);
        self.reference.set_size(r, c);
        out
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.engine.finish(&mut out);
        self.real.process(&out);
        out
    }

    fn assert_converged(&self) {
        assert_eq!(
            self.real.screen().contents_formatted(),
            self.reference.screen().contents_formatted(),
            "contents_formatted diverged\nreal:\n{}\nref:\n{}",
            self.real.screen().contents(),
            self.reference.screen().contents()
        );
        assert_eq!(
            self.real.screen().cursor_position(),
            self.reference.screen().cursor_position(),
            "cursor_position diverged"
        );
        assert_eq!(
            self.real.screen().attributes_formatted(),
            self.reference.screen().attributes_formatted(),
            "attributes_formatted diverged"
        );
    }
}

#[test]
fn t1_ground_tracker() {
    // CSI split mid-way
    let mut g = GroundTracker::new();
    assert!(g.is_ground());
    g.feed(b"\x1b[32");
    assert!(!g.is_ground());
    g.feed(b"m");
    assert!(g.is_ground());

    // OSC ended by BEL
    g.feed(b"\x1b]0;title");
    assert!(!g.is_ground());
    g.feed(b"\x07");
    assert!(g.is_ground());

    // OSC ended by ESC \
    g.feed(b"\x1b]0;title\x1b");
    assert!(!g.is_ground());
    g.feed(b"\\");
    assert!(g.is_ground());

    // DCS containing BEL is NOT ended by BEL, only ST (ESC \)
    g.feed(b"\x1bPfoo\x07bar");
    assert!(!g.is_ground());
    g.feed(b"\x1b\\");
    assert!(g.is_ground());

    // UTF-8 3-byte char split across feeds
    let euro = "€".as_bytes();
    assert_eq!(euro.len(), 3);
    g.feed(&euro[..1]);
    assert!(!g.is_ground());
    g.feed(&euro[1..2]);
    assert!(!g.is_ground());
    g.feed(&euro[2..]);
    assert!(g.is_ground());
}

#[test]
fn t2_hidden_until_confirmed() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.advance(10);
    let out1 = h.input(b"a");
    assert!(out1.is_empty(), "first key in new epoch must be hidden");
    h.assert_converged();

    h.advance(50);
    h.server(b"a");
    h.assert_converged();

    h.advance(10);
    let out2 = h.input(b"b");
    assert!(!out2.is_empty());
    assert_eq!(h.real.screen().cell(0, 3).unwrap().contents(), "b");
    assert_eq!(h.real.screen().cursor_position(), (0, 4));
    assert_ne!(
        h.reference.screen().cell(0, 3).unwrap().contents(),
        "b",
        "reference should not have b yet"
    );

    h.advance(50);
    h.server(b"b");
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

#[test]
fn t3_password_never_echoed() {
    let mut h = Harness::new(24, 80);
    h.server(b"Password: ");
    for &b in b"secret" {
        h.advance(50);
        h.input(&[b]);
        h.assert_converged();
        h.advance(100);
        h.tick();
        h.assert_converged();
    }
    h.advance(5000);
    h.tick();
    h.assert_converged();
}

#[test]
fn t4_mismatch_converges_after_expiry() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(50);
    h.server(b"a");

    h.input(b"x");
    h.advance(50);
    h.server(b"\r\nfoo\r\n$ ");
    h.advance(5000);
    h.tick();
    h.assert_converged();
}

#[test]
fn t5_coloured_redraw() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"l");
    h.advance(50);
    h.server(b"l");

    h.input(b"s");
    h.advance(50);
    h.server(b"\x08\x1b[32mls\x1b[39m");
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

#[test]
fn t6_ghost_text_restored_on_expiry() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"l");
    h.advance(50);
    h.server(b"l\x1b[90ms -la\x1b[39m\x1b[5D");
    assert_eq!(h.reference.screen().cell(0, 3).unwrap().fgcolor(), vt100::Color::Idx(8));

    h.input(b"x");
    assert_eq!(h.real.screen().cell(0, 3).unwrap().contents(), "x");

    h.advance(5000);
    h.tick();
    h.assert_converged();
    assert_eq!(h.real.screen().cell(0, 3).unwrap().contents(), "s");
    assert_eq!(h.real.screen().cell(0, 3).unwrap().fgcolor(), vt100::Color::Idx(8));
}

#[test]
fn t7_backspace() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(50);
    h.server(b"a");
    h.input(b"b");
    h.advance(50);
    h.server(b"b");

    h.input(b"\x7f");
    assert_eq!(h.real.screen().cursor_position(), (0, 3));
    assert!(!h.real.screen().cell(0, 3).unwrap().has_contents());

    h.advance(50);
    h.server(b"\x08 \x08");
    h.assert_converged();
    assert!(!h.engine.has_pending());

    // c then 0x7f typed before echo, server sends "c\x08 \x08" as one chunk
    h.input(b"c");
    h.input(b"\x7f");
    h.advance(50);
    h.server(b"c\x08 \x08");
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

#[test]
fn t8_chunk_splitting() {
    let streams: &[(&[u8], &[u8])] = &[
        (b"s", b"\x08\x1b[32mls\x1b[39m"),
        (b"x", b"l\x1b[90ms -la\x1b[39m\x1b[5D"),
    ];
    for &(extra_in, stream) in streams {
        for split in 1..=stream.len() {
            let mut h = Harness::new(24, 80);
            h.server(b"$ ");
            h.input(b"l");
            h.advance(50);
            h.server(b"l");
            h.input(extra_in);

            let mut gt = GroundTracker::new();
            gt.feed(b"$ l");

            let mut pos = 0;
            while pos < stream.len() {
                let end = (pos + split).min(stream.len());
                let chunk = &stream[pos..end];
                gt.feed(chunk);
                h.advance(10);
                let out = h.server(chunk);
                if !gt.is_ground() {
                    assert!(
                        out.ends_with(chunk),
                        "engine injected bytes while not at ground (split={split}, pos={pos})"
                    );
                }
                pos = end;
            }
            h.advance(5000);
            h.tick();
            h.finish();
            h.assert_converged();
        }
    }
}

#[test]
fn t9_right_edge() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(50);
    h.server(b"a");

    // Move cursor to col 78 (cols - 2)
    h.server(b"\x1b[1;79H");
    assert_eq!(h.reference.screen().cursor_position(), (0, 78));
    let out = h.input(b"z");
    assert!(out.is_empty());
    h.assert_converged();
}

#[test]
fn t10_resize() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(50);
    h.server(b"a");
    h.input(b"b");
    assert_eq!(h.real.screen().cell(0, 3).unwrap().contents(), "b");

    h.resize(30, 100);
    h.assert_converged();
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[test]
fn t11_fuzz_echo_and_masked() {
    for seed in 1u64..=320 {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut h = Harness::new(24, 80);
        h.server(b"$ ");
        let mut srv_queue: VecDeque<u8> = VecDeque::new();
        let mut srv_line_len: usize = 0;

        for _ in 0..160 {
            h.advance(10 + (rng.next() % 40));
            let action = rng.next() % 10;
            if action < 5 {
                let ch = match rng.next() % 4 {
                    0 => {
                        let b = b'a' + (rng.next() % 26) as u8;
                        h.input(&[b]);
                        Some(b)
                    }
                    1 => {
                        let b = b'0' + (rng.next() % 10) as u8;
                        h.input(&[b]);
                        Some(b)
                    }
                    2 => {
                        h.input(b"\x7f");
                        None
                    }
                    _ => {
                        h.input(b"\r");
                        srv_queue.extend(b"\r\n$ ");
                        srv_line_len = 0;
                        continue;
                    }
                };
                match ch {
                    Some(b) => {
                        srv_queue.push_back(b);
                        srv_line_len += 1;
                    }
                    None => {
                        if srv_line_len > 0 {
                            srv_queue.extend(b"\x08 \x08");
                            srv_line_len -= 1;
                        }
                    }
                }
            } else if action < 9 && !srv_queue.is_empty() {
                let n = 1 + (rng.next() as usize % srv_queue.len().min(6));
                let mut chunk = Vec::with_capacity(n);
                for _ in 0..n {
                    if let Some(b) = srv_queue.pop_front() {
                        chunk.push(b);
                    }
                }
                h.server(&chunk);
            } else {
                h.tick();
            }
        }

        while !srv_queue.is_empty() {
            let mut chunk = Vec::new();
            while let Some(b) = srv_queue.pop_front() {
                chunk.push(b);
            }
            h.advance(50);
            h.server(&chunk);
        }
        h.advance(5000);
        h.tick();
        h.finish();
        h.assert_converged();
    }

    // Second variant: server echoes '*' for every printable
    for seed in 1u64..=50 {
        let mut rng = XorShift64(seed.wrapping_mul(0xBF58476D1CE4E5B9) | 1);
        let mut h = Harness::new(24, 80);
        h.server(b"Password: ");
        let mut srv_queue: VecDeque<u8> = VecDeque::new();
        for _ in 0..80 {
            h.advance(20);
            if rng.next() % 2 == 0 {
                let b = b'a' + (rng.next() % 26) as u8;
                h.input(&[b]);
                srv_queue.push_back(b'*');
                h.assert_converged();
            } else if let Some(b) = srv_queue.pop_front() {
                h.server(&[b]);
                h.assert_converged();
            } else {
                h.tick();
                h.assert_converged();
            }
        }
        while let Some(b) = srv_queue.pop_front() {
            h.server(&[b]);
            h.assert_converged();
        }
    }
}

#[test]
fn t12_adaptive_threshold() {
    let cfg = Config {
        predict: PredictMode::Adaptive,
        word_style: WordStyle::Alnum,
    };

    // Below threshold (10 ms): no prediction shown
    let mut h = Harness::with_cfg(24, 80, cfg);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(10);
    h.server(b"a");
    let out = h.input(b"b");
    assert!(out.is_empty(), "srtt=10ms should not predict: {out:?}");
    h.assert_converged();

    // At/above threshold (16 ms): underlined prediction shown
    let mut h = Harness::with_cfg(24, 80, cfg);
    h.server(b"$ ");
    h.input(b"a");
    h.advance(16);
    h.server(b"a");
    let out = h.input(b"b");
    assert!(!out.is_empty(), "srtt=16ms should predict");
    assert!(
        out.windows(4).any(|w| w == b"\x1b[4m"),
        "expected underline escape in {out:?}"
    );
    assert_eq!(h.real.screen().cell(0, 3).unwrap().contents(), "b");
}

fn type_confirmed(h: &mut Harness, text: &[u8]) {
    for &b in text {
        h.input(&[b]);
        h.advance(20);
        h.server(&[b]);
    }
}

fn row_text(screen: &vt100::Screen, row: u16) -> String {
    let cols = screen.size().1.get();
    let mut s = String::new();
    for col in 0..cols {
        if let Some(c) = screen.cell(row, col) {
            if c.has_contents() && !c.contents().is_empty() {
                s.push_str(c.contents());
            } else {
                s.push(' ');
            }
        }
    }
    s.trim_end_matches(' ').to_string()
}

#[test]
fn t13_left_right() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo one two");

    let out = h.input(b"\x1b[D");
    assert!(!out.is_empty());
    assert_eq!(h.real.screen().cursor_position(), (0, 13));
    assert_eq!(h.reference.screen().cursor_position(), (0, 14));
    h.advance(20);
    h.server(b"\x08");
    h.assert_converged();
    assert!(!h.engine.has_pending());

    let out = h.input(b"\x1b[C");
    assert!(!out.is_empty());
    assert_eq!(h.real.screen().cursor_position(), (0, 14));
    h.advance(20);
    h.server(b"\x1b[C");
    h.assert_converged();

    // ESC O D behaves like ESC [ D
    let out = h.input(b"\x1bOD");
    assert!(!out.is_empty());
    assert_eq!(h.real.screen().cursor_position(), (0, 13));
    h.advance(20);
    h.server(b"\x08");
    h.assert_converged();

    let out = h.input(b"\x1b[C");
    assert!(!out.is_empty());
    assert_eq!(h.real.screen().cursor_position(), (0, 14));
    h.advance(20);
    h.server(b"\x1b[C");
    h.assert_converged();

    // Right at end -> empty output
    let out = h.input(b"\x1b[C");
    assert!(out.is_empty());
    h.advance(20);
    h.server(b"");
    h.assert_converged();
}

#[test]
fn t14_left_stops_at_prompt() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"ab");

    for _ in 0..2 {
        let out = h.input(b"\x1b[D");
        assert!(!out.is_empty());
        h.advance(20);
        h.server(b"\x08");
    }
    let out = h.input(b"\x1b[D");
    assert!(out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$ ab");
    assert_eq!(h.real.screen().cursor_position(), (0, 2));
}

#[test]
fn t15_insert_mid_line() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo one two");

    for _ in 0..3 {
        h.input(b"\x1b[D");
        h.advance(20);
        h.server(b"\x08");
    }
    let out = h.input(b"X");
    assert!(!out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$ echo one Xtwo");
    assert_eq!(h.real.screen().cursor_position(), (0, 12));

    h.advance(20);
    h.server(b"Xtwo\x08\x08\x08");
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

fn kill_echo(n: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(n * 3);
    v.extend(std::iter::repeat_n(b'\x08', n));
    v.extend(std::iter::repeat_n(b' ', n));
    v.extend(std::iter::repeat_n(b'\x08', n));
    v
}

#[test]
fn t16_kill_word_at_end() {
    // Successive kills on echo foo/bar-baz
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo foo/bar-baz");
    for (expected_text, n) in [
        ("$ echo foo/bar-", 3usize),
        ("$ echo foo/", 4usize),
        ("$ echo", 4usize), // trailing space trimmed by row_text; cursor checks exact col
    ] {
        let out = h.input(b"\x17");
        assert!(!out.is_empty());
        assert_eq!(row_text(h.real.screen(), 0), expected_text);
        h.advance(20);
        h.server(&kill_echo(n));
        h.assert_converged();
    }
    assert_eq!(h.real.screen().cursor_position(), (0, 7));

    // Other cases from table
    let cases: &[(&[u8], &str, usize)] = &[
        (b"echo foo bar   ", "$ echo foo", 6),
        (b"git commit --amend", "$ git commit --", 5),
        (b"cd ~/code/pssh/", "$ cd ~/code/", 5),
        (b"echo foo_bar", "$ echo foo_", 3),
    ];
    for &(text, expected, n) in cases {
        let mut h = Harness::new(24, 80);
        h.server(b"$ ");
        type_confirmed(&mut h, text);
        let out = h.input(b"\x17");
        assert!(!out.is_empty(), "empty out for {text:?}");
        assert_eq!(row_text(h.real.screen(), 0), expected);
        h.advance(20);
        h.server(&kill_echo(n));
        h.assert_converged();
    }
}

#[test]
fn t17_kill_word_mid_line() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo one two");
    for _ in 0..3 {
        h.input(b"\x1b[D");
        h.advance(20);
        h.server(b"\x08");
    }
    let out = h.input(b"\x17");
    assert!(!out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$ echo two");
    assert_eq!(h.real.screen().cursor_position(), (0, 7));

    h.advance(20);
    h.server(b"\x08\x08\x08\x08two    \x08\x08\x08\x08\x08\x08\x08");
    h.assert_converged();
}

#[test]
fn t18_alt_backspace() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo foo/bar-baz");
    let out = h.input(b"\x1b\x7f");
    assert!(!out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$ echo foo/bar-");
    h.advance(20);
    h.server(&kill_echo(3));
    h.assert_converged();
}

#[test]
fn t19_kill_word_stops_at_prompt() {
    let mut h = Harness::new(24, 80);
    h.server(b"$ ");
    type_confirmed(&mut h, b"x");

    let out = h.input(b"\x17");
    assert!(!out.is_empty());
    h.advance(20);
    h.server(&kill_echo(1));
    h.assert_converged();

    let out = h.input(b"\x17");
    assert!(out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$");
    assert_eq!(h.real.screen().cursor_position(), (0, 2));
}

#[test]
fn t20_word_style_space() {
    let mut h = Harness::with_cfg(
        24,
        80,
        Config {
            predict: PredictMode::Always,
            word_style: WordStyle::Space,
        },
    );
    h.server(b"$ ");
    type_confirmed(&mut h, b"echo foo/bar-baz");
    let out = h.input(b"\x17");
    assert!(!out.is_empty());
    assert_eq!(row_text(h.real.screen(), 0), "$ echo");
    assert_eq!(h.real.screen().cursor_position(), (0, 7));
    h.advance(20);
    h.server(&kill_echo(11));
    h.assert_converged();
}

struct ModelEditor {
    buf: Vec<u8>,
    cur: usize,
}

impl ModelEditor {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            cur: 0,
        }
    }

    fn apply(&mut self, key_bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        match key_bytes {
            b"\x7f" => {
                if self.cur > 0 {
                    let tail = self.buf[self.cur..].to_vec();
                    self.buf.remove(self.cur - 1);
                    self.cur -= 1;
                    out.push(0x08);
                    out.extend_from_slice(&tail);
                    out.push(b' ');
                    out.extend(std::iter::repeat_n(0x08u8, tail.len() + 1));
                }
            }
            b"\x1b[D" => {
                if self.cur > 0 {
                    self.cur -= 1;
                    out.push(0x08);
                }
            }
            b"\x1b[C" => {
                if self.cur < self.buf.len() {
                    self.cur += 1;
                    out.extend_from_slice(b"\x1b[C");
                }
            }
            b"\x17" => {
                if self.cur > 0 {
                    let mut q = self.cur;
                    while q > 0 && !(self.buf[q - 1] as char).is_alphanumeric() {
                        q -= 1;
                    }
                    while q > 0 && (self.buf[q - 1] as char).is_alphanumeric() {
                        q -= 1;
                    }
                    let n = self.cur - q;
                    if n > 0 {
                        let tail = self.buf[self.cur..].to_vec();
                        self.buf.drain(q..self.cur);
                        self.cur = q;
                        out.extend(std::iter::repeat_n(0x08u8, n));
                        out.extend_from_slice(&tail);
                        out.extend(std::iter::repeat_n(b' ', n));
                        out.extend(std::iter::repeat_n(0x08u8, tail.len() + n));
                    }
                }
            }
            b"\r" => {
                self.buf.clear();
                self.cur = 0;
                out.extend_from_slice(b"\r\n$ ");
            }
            [b] if (0x20..=0x7e).contains(b) => {
                let tail = self.buf[self.cur..].to_vec();
                self.buf.insert(self.cur, *b);
                self.cur += 1;
                out.push(*b);
                out.extend_from_slice(&tail);
                out.extend(std::iter::repeat_n(0x08u8, tail.len()));
            }
            _ => {}
        }
        out
    }

    fn expected_row(&self) -> String {
        let mut s = String::from("$ ");
        s.push_str(&String::from_utf8_lossy(&self.buf));
        s.trim_end_matches(' ').to_string()
    }
}

#[test]
fn t21_accuracy_property_no_lag() {
    for seed in 1u64..=220 {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let mut h = Harness::new(24, 80);
        h.server(b"$ ");
        let mut m = ModelEditor::new();
        let mut key_seq: Vec<Vec<u8>> = Vec::new();

        for step in 0..130 {
            h.advance(20);
            let k: Vec<u8> = match rng.next() % 10 {
                0..=3 if m.buf.len() < 40 => {
                    let pool = b"abcdef01/-_ ";
                    vec![pool[(rng.next() as usize) % pool.len()]]
                }
                4..=5 => b"\x7f".to_vec(),
                6..=7 => b"\x1b[D".to_vec(),
                8 => b"\x1b[C".to_vec(),
                _ => b"\x17".to_vec(),
            };
            key_seq.push(k.clone());
            let out = h.input(&k);
            let echo = m.apply(&k);
            if !out.is_empty() {
                let r = h.real.screen().cursor_position().0;
                assert_eq!(
                    row_text(h.real.screen(), r),
                    m.expected_row(),
                    "seed={seed} step={step} row mismatch after {k:?}"
                );
                assert_eq!(
                    h.real.screen().cursor_position().1 as usize,
                    2 + m.cur,
                    "seed={seed} step={step} cursor mismatch after {k:?}"
                );
            }
            h.advance(20);
            h.server(&echo);
            h.assert_converged();
        }
    }
}

#[test]
fn t22_fuzz_line_editor_with_lag_and_splits() {
    for seed in 1u64..=220 {
        let mut rng = XorShift64(seed.wrapping_mul(0xBF58476D1CE4E5B9) | 1);
        let mut h = Harness::new(24, 80);
        h.server(b"$ ");
        let mut m = ModelEditor::new();
        let mut srv_queue: VecDeque<u8> = VecDeque::new();

        for _ in 0..150 {
            h.advance(10 + (rng.next() % 40));
            let action = rng.next() % 10;
            if action < 5 {
                let k: Vec<u8> = match rng.next() % 11 {
                    0..=3 if m.buf.len() < 40 => {
                        let pool = b"abcdef01/-_ ";
                        vec![pool[(rng.next() as usize) % pool.len()]]
                    }
                    4..=5 => b"\x7f".to_vec(),
                    6 => b"\x1b[D".to_vec(),
                    7 => b"\x1b[C".to_vec(),
                    8 => b"\x17".to_vec(),
                    9 => b"\x1b\x7f".to_vec(),
                    _ => b"\r".to_vec(),
                };
                h.input(&k);
                let echo = m.apply(&k);
                srv_queue.extend(echo);
            } else if action < 9 && !srv_queue.is_empty() {
                let n = 1 + (rng.next() as usize % srv_queue.len().min(7));
                let mut chunk = Vec::with_capacity(n);
                for _ in 0..n {
                    if let Some(b) = srv_queue.pop_front() {
                        chunk.push(b);
                    }
                }
                h.server(&chunk);
            } else {
                h.tick();
            }
        }

        while !srv_queue.is_empty() {
            let mut chunk = Vec::new();
            while let Some(b) = srv_queue.pop_front() {
                chunk.push(b);
            }
            h.advance(50);
            h.server(&chunk);
        }
        h.advance(5000);
        h.tick();
        h.finish();
        h.assert_converged();
    }
}

#[test]
fn t23_resync_after_edge_while_typing() {
    let mut h = Harness::new(24, 20);
    h.server(b"$ ");
    type_confirmed(&mut h, b"abcdefghijklmno");
    assert_eq!(h.reference.screen().cursor_position(), (0, 17));

    h.advance(30);
    h.input(b"p");
    h.advance(30);
    h.input(b"q");
    h.advance(30);
    h.server(b"p");
    h.advance(30);
    h.input(b"r");
    h.advance(30);
    h.server(b"q");
    h.advance(30);
    h.input(b"s");
    h.advance(30);
    h.server(b"r \r\x1b[K");
    h.advance(30);
    h.input(b"t");
    h.advance(30);
    h.server(b"s");

    assert_eq!(h.real.screen().cell(1, 1).unwrap().contents(), "t");
    assert_ne!(h.reference.screen().cell(1, 1).unwrap().contents(), "t");

    h.advance(30);
    let out = h.input(b"u");
    assert!(!out.is_empty());
    assert_eq!(h.real.screen().cell(1, 2).unwrap().contents(), "u");

    h.advance(30);
    h.server(b"t");
    h.advance(30);
    h.server(b"u");
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

#[test]
fn t24_resync_without_echo_shows_nothing() {
    let mut h = Harness::new(24, 20);
    h.server(b"$ ");
    type_confirmed(&mut h, b"abcdefghijklmno");
    h.advance(30);
    h.input(b"p");
    h.advance(30);
    h.server(b"p");
    h.advance(30);
    h.input(b"q");

    for &b in b"secret" {
        h.advance(50);
        let out = h.input(&[b]);
        assert!(out.is_empty());
        h.assert_converged();
        h.tick();
    }
    h.advance(5000);
    h.tick();
    h.assert_converged();
    assert!(!h.engine.has_pending());
}

#[test]
fn t25_resync_abandoned_on_other_key() {
    let mut h = Harness::new(24, 20);
    h.server(b"$ ");
    type_confirmed(&mut h, b"abcdefghijklmno");
    h.advance(30);
    h.input(b"p");
    h.advance(30);
    h.input(b"q");

    h.advance(30);
    h.input(b"\x7f");
    h.advance(30);
    h.input(b"x");

    h.advance(30);
    h.server(b"p");
    h.advance(30);
    h.server(b"q");
    h.advance(30);
    h.server(b"\x08 \x08");
    h.advance(30);
    h.server(b"x");

    h.advance(5000);
    h.tick();
    h.finish();
    h.assert_converged();
}
