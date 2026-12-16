use pecho::engine::{Config, Engine, PredictMode, UnderlineMode};
use pecho::ground::GroundTracker;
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
                underline: UnderlineMode::Always,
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
        underline: UnderlineMode::Always,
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
