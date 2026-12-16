use crate::ground::GroundTracker;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::num::NonZeroU16;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredictMode {
    Adaptive,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnderlineMode {
    Always,
    Never,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub predict: PredictMode,
    pub underline: UnderlineMode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            predict: PredictMode::Adaptive,
            underline: UnderlineMode::Always,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Char(u8),
    Backspace,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    key: Key,
    sent: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Drawn {
    row: u16,
    start: u16,
    end: u16, // exclusive
    cursor_col: u16,
    base_col: u16,
}

struct Sim {
    cursor_col: u16,
    cells: BTreeMap<u16, Option<u8>>,
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub keys_predicted: u64,
    pub keys_confirmed: u64,
    pub resets: BTreeMap<&'static str, u64>,
}

pub struct Engine {
    mirror: vt100::Parser,
    ground: GroundTracker,
    pending: VecDeque<Pending>,
    anchor: (u16, u16),
    drawn: Option<Drawn>,
    epoch_confirmed: bool,
    suspect: bool,
    srtt_ms: Option<f64>,
    show: bool,
    flag: bool,
    reset_at: Option<Instant>,
    cfg: Config,
    pub stats: Stats,
    logs: Vec<String>,
}

impl Engine {
    pub fn new(rows: u16, cols: u16, cfg: Config) -> Self {
        let r = NonZeroU16::new(rows.max(1)).unwrap();
        let c = NonZeroU16::new(cols.max(1)).unwrap();
        let show = matches!(cfg.predict, PredictMode::Always);
        let flag = matches!(cfg.underline, UnderlineMode::Always);
        Self {
            mirror: vt100::Parser::new(r, c, 0),
            ground: GroundTracker::new(),
            pending: VecDeque::new(),
            anchor: (0, 0),
            drawn: None,
            epoch_confirmed: false,
            suspect: false,
            srtt_ms: None,
            show,
            flag,
            reset_at: None,
            cfg,
            stats: Stats::default(),
            logs: Vec::new(),
        }
    }

    pub fn set_cursor_hint(&mut self, row1: u16, col1: u16) {
        let seq = format!("\x1b[{row1};{col1}H");
        self.mirror.process(seq.as_bytes());
        self.anchor = self.mirror.screen().cursor_position();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.drawn.is_some()
    }

    pub fn srtt_ms(&self) -> Option<f64> {
        self.srtt_ms
    }

    pub fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    fn cols(&self) -> u16 {
        self.mirror.screen().size().1.get()
    }

    fn simulate_n(&self, anchor_col: u16, count: usize) -> Option<Sim> {
        let cols = self.cols();
        let mut col = anchor_col;
        let mut cells = BTreeMap::new();
        for p in self.pending.iter().take(count) {
            match p.key {
                Key::Char(c) => {
                    if col.saturating_add(2) >= cols {
                        return None;
                    }
                    cells.insert(col, Some(c));
                    col += 1;
                }
                Key::Backspace => {
                    if col == 0 {
                        return None;
                    }
                    col -= 1;
                    cells.insert(col, None);
                }
            }
        }
        Some(Sim {
            cursor_col: col,
            cells,
        })
    }

    fn should_display(&self) -> bool {
        if self.cfg.predict == PredictMode::Never
            || !self.epoch_confirmed
            || self.suspect
            || !self.show
            || self.pending.is_empty()
        {
            return false;
        }
        if self.mirror.screen().cursor_position() != self.anchor {
            return false;
        }
        let Some(sim) = self.simulate_n(self.anchor.1, self.pending.len()) else {
            return false;
        };
        let Some(&start) = sim.cells.keys().next() else {
            return false;
        };
        let end = *sim.cells.keys().last().unwrap() + 1;
        let row = self.anchor.0;
        let cols = self.cols();
        let check_start = start.saturating_sub(1);
        let check_end = end.min(cols.saturating_sub(1));
        for col in check_start..=check_end {
            if let Some(cell) = self.mirror.screen().cell(row, col) {
                if cell.is_wide() || cell.is_wide_continuation() {
                    return false;
                }
            }
        }
        true
    }

    fn undo_drawn(&self, d: &Drawn, out: &mut Vec<u8>) {
        move_col(out, d.cursor_col, d.start);
        for col in d.start..d.end {
            if let Some(cell) = self.mirror.screen().cell(d.row, col) {
                write_cell(out, cell);
            } else {
                out.extend_from_slice(b"\x1b[0m ");
            }
        }
        move_col(out, d.end, d.base_col);
        out.extend_from_slice(self.mirror.screen().attributes_formatted().as_bytes());
    }

    fn draw(&mut self, out: &mut Vec<u8>) {
        let Some(sim) = self.simulate_n(self.anchor.1, self.pending.len()) else {
            return;
        };
        let Some(&start) = sim.cells.keys().next() else {
            return;
        };
        let end = *sim.cells.keys().last().unwrap() + 1;

        move_col(out, self.anchor.1, start);
        let attrs = self.mirror.screen().attributes_formatted();
        for col in start..end {
            match sim.cells.get(&col) {
                Some(Some(ch)) => {
                    out.extend_from_slice(attrs.as_bytes());
                    if self.flag {
                        out.extend_from_slice(b"\x1b[4m");
                    }
                    out.push(*ch);
                    self.stats.keys_predicted += 1;
                }
                Some(None) | None => {
                    out.extend_from_slice(b"\x1b[0m\x1b[X\x1b[1C");
                }
            }
        }
        move_col(out, end, sim.cursor_col);
        out.extend_from_slice(attrs.as_bytes());
        self.drawn = Some(Drawn {
            row: self.anchor.0,
            start,
            end,
            cursor_col: sim.cursor_col,
            base_col: self.anchor.1,
        });
    }

    fn reset_epoch(&mut self, reason: &'static str, now: Instant) {
        if !self.pending.is_empty() || self.epoch_confirmed || self.suspect {
            *self.stats.resets.entry(reason).or_insert(0) += 1;
            self.logs.push(format!("reset_epoch({reason})"));
        }
        self.pending.clear();
        self.epoch_confirmed = false;
        self.suspect = false;
        self.reset_at = Some(now);
    }

    pub fn on_input(&mut self, bytes: &[u8], now: Instant, out: &mut Vec<u8>) {
        if self.cfg.predict == PredictMode::Never {
            return;
        }
        if bytes.is_empty() {
            return;
        }
        let predictable = bytes.len() <= 16
            && bytes.iter().all(|&b| (0x20..=0x7e).contains(&b) || b == 0x7f);
        if !predictable {
            self.reset_epoch("unpredictable", now);
            return;
        }

        if self.pending.is_empty() {
            self.anchor = self.mirror.screen().cursor_position();
        }
        for &b in bytes {
            let key = if b == 0x7f {
                Key::Backspace
            } else {
                Key::Char(b)
            };
            self.pending.push_back(Pending { key, sent: now });
        }

        if self.simulate_n(self.anchor.1, self.pending.len()).is_none() {
            self.reset_epoch("edge", now);
            return;
        }

        if self.ground.is_ground() && self.should_display() {
            if let Some(d) = self.drawn.take() {
                self.undo_drawn(&d, out);
            }
            self.draw(out);
        }
    }

    pub fn on_output(&mut self, bytes: &[u8], now: Instant, out: &mut Vec<u8>) {
        let was_ground = self.ground.is_ground();
        let had_drawn = self.drawn.is_some();
        debug_assert!(!had_drawn || was_ground);

        let mut temp = Vec::with_capacity(bytes.len() + 64);

        if let Some(d) = self.drawn.take() {
            self.undo_drawn(&d, &mut temp);
        }

        temp.extend_from_slice(bytes);
        self.mirror.process(bytes);
        self.ground.feed(bytes);

        let (r, c) = self.mirror.screen().cursor_position();
        if self.pending.is_empty() {
            self.anchor = (r, c);
            self.suspect = false;
        } else {
            let mut matched = false;
            for k in (1..=self.pending.len()).rev() {
                let Some(sim) = self.simulate_n(self.anchor.1, k) else {
                    continue;
                };
                if r != self.anchor.0 || c != sim.cursor_col {
                    continue;
                }
                let cells_ok = sim.cells.iter().all(|(&col, val)| match val {
                    Some(ch) => self
                        .mirror
                        .screen()
                        .cell(r, col)
                        .map(|cell| cell.contents().as_bytes() == [*ch])
                        .unwrap_or(false),
                    None => true,
                });
                if cells_ok {
                    let sample_ms = now
                        .saturating_duration_since(self.pending[k - 1].sent)
                        .as_secs_f64()
                        * 1000.0;
                    self.srtt_ms = Some(match self.srtt_ms {
                        Some(s) => 0.875 * s + 0.125 * sample_ms,
                        None => sample_ms,
                    });
                    if sim.cells.values().any(|v| v.is_some()) {
                        self.epoch_confirmed = true;
                    }
                    self.stats.keys_confirmed += k as u64;
                    for _ in 0..k {
                        self.pending.pop_front();
                    }
                    self.anchor = (r, c);
                    self.suspect = false;
                    matched = true;
                    break;
                }
            }
            if !matched {
                self.suspect = (r, c) != self.anchor;
            }
        }

        self.update_gates();

        if self.ground.is_ground() && self.should_display() {
            self.draw(&mut temp);
        }

        if was_ground && self.ground.is_ground() && (had_drawn || self.drawn.is_some()) {
            out.extend_from_slice(b"\x1b[?2026h");
            out.extend_from_slice(&temp);
            out.extend_from_slice(b"\x1b[?2026l");
        } else {
            out.extend_from_slice(&temp);
        }
    }

    fn update_gates(&mut self) {
        self.show = match self.cfg.predict {
            PredictMode::Always => true,
            PredictMode::Never => false,
            PredictMode::Adaptive => matches!(self.srtt_ms, Some(s) if s >= 16.0),
        };
        self.flag = matches!(self.cfg.underline, UnderlineMode::Always);
    }

    fn expire_duration(&self) -> Duration {
        match self.srtt_ms {
            Some(s) => Duration::from_secs_f64((4.0 * s / 1000.0).clamp(0.5, 3.0)),
            None => Duration::from_millis(500),
        }
    }

    pub fn on_tick(&mut self, now: Instant, out: &mut Vec<u8>) {
        let expire = self.expire_duration();
        if let Some(front) = self.pending.front() {
            if now.saturating_duration_since(front.sent) > expire {
                self.reset_epoch("expired", now);
                if let Some(d) = self.drawn.take() {
                    debug_assert!(self.ground.is_ground());
                    self.undo_drawn(&d, out);
                }
            }
        } else if let Some(d) = self.drawn {
            if self
                .reset_at
                .map(|t| now.saturating_duration_since(t) > expire)
                .unwrap_or(false)
            {
                debug_assert!(self.ground.is_ground());
                self.drawn = None;
                self.undo_drawn(&d, out);
            }
        }
    }

    pub fn on_resize(&mut self, rows: u16, cols: u16, now: Instant, out: &mut Vec<u8>) {
        if let Some(d) = self.drawn.take() {
            debug_assert!(self.ground.is_ground());
            self.undo_drawn(&d, out);
        }
        self.reset_epoch("resize", now);
        let r = NonZeroU16::new(rows.max(1)).unwrap();
        let c = NonZeroU16::new(cols.max(1)).unwrap();
        self.mirror.set_size(r, c);
        self.anchor = self.mirror.screen().cursor_position();
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if let Some(d) = self.drawn.take() {
            self.undo_drawn(&d, out);
        }
    }
}

fn move_col(out: &mut Vec<u8>, from: u16, to: u16) {
    if from > to {
        let n = from - to;
        out.extend_from_slice(format!("\x1b[{n}D").as_bytes());
    } else if to > from {
        let n = to - from;
        out.extend_from_slice(format!("\x1b[{n}C").as_bytes());
    }
}

fn write_cell(out: &mut Vec<u8>, cell: &vt100::Cell) {
    let mut seq = String::from("\x1b[0");
    if cell.bold() {
        seq.push_str(";1");
    }
    if cell.dim() {
        seq.push_str(";2");
    }
    if cell.italic() {
        seq.push_str(";3");
    }
    if cell.underline() {
        seq.push_str(";4");
    }
    if cell.inverse() {
        seq.push_str(";7");
    }
    match cell.fgcolor() {
        vt100::Color::Default => {}
        vt100::Color::Idx(n) if n < 8 => {
            let _ = write!(seq, ";{}", 30 + n);
        }
        vt100::Color::Idx(n) if n < 16 => {
            let _ = write!(seq, ";{}", 90 + (n - 8));
        }
        vt100::Color::Idx(n) => {
            let _ = write!(seq, ";38;5;{n}");
        }
        vt100::Color::Rgb(r, g, b) => {
            let _ = write!(seq, ";38;2;{r};{g};{b}");
        }
    }
    match cell.bgcolor() {
        vt100::Color::Default => {}
        vt100::Color::Idx(n) if n < 8 => {
            let _ = write!(seq, ";{}", 40 + n);
        }
        vt100::Color::Idx(n) if n < 16 => {
            let _ = write!(seq, ";{}", 100 + (n - 8));
        }
        vt100::Color::Idx(n) => {
            let _ = write!(seq, ";48;5;{n}");
        }
        vt100::Color::Rgb(r, g, b) => {
            let _ = write!(seq, ";48;2;{r};{g};{b}");
        }
    }
    seq.push('m');
    out.extend_from_slice(seq.as_bytes());
    if cell.has_contents() && !cell.contents().is_empty() {
        out.extend_from_slice(cell.contents().as_bytes());
    } else {
        out.extend_from_slice(b"\x1b[X\x1b[1C");
    }
}
