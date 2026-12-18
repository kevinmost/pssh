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
pub enum WordStyle {
    Alnum,
    Space,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub predict: PredictMode,
    pub word_style: WordStyle,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            predict: PredictMode::Adaptive,
            word_style: WordStyle::Alnum,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Char(u8),
    Backspace,
    Left,
    Right,
    KillWord,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    key: Key,
    sent: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Ext {
    row: u16,
    min: u16,
    max: u16,
}

#[derive(Debug, Clone, Copy)]
struct Drawn {
    row: u16,
    start: u16,
    end: u16, // exclusive
    cursor_col: u16,
    base_col: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PCell {
    Orig(u16),
    Typed(u8),
    Blank,
}

struct Sim {
    cursor_col: u16,
    end: u16,
    model: Vec<PCell>,
    changed: Option<(u16, u16)>,
}

/// Typed characters whose echoes were still in flight when an epoch was reset.
struct Resync {
    keys: Vec<(u8, Instant)>,
}
const RESYNC_MAX_KEYS: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub keys_predicted: u64,
    pub keys_shown: u64,
    pub keys_confirmed: u64,
    pub resets: BTreeMap<&'static str, u64>,
}

pub struct Engine {
    mirror: vt100::Parser,
    ground: GroundTracker,
    pending: VecDeque<Pending>,
    resync: Option<Resync>,
    anchor: (u16, u16),
    ext: Option<Ext>,
    ext_dirty: bool,
    base_min: u16,
    base_end: u16,
    drawn: Option<Drawn>,
    epoch_confirmed: bool,
    suspect: bool,
    srtt_ms: Option<f64>,
    show: bool,
    reset_at: Option<Instant>,
    cfg: Config,
    pub stats: Stats,
    logs: Vec<String>,
}

fn parse_keys(bytes: &[u8]) -> Option<Vec<Key>> {
    let mut keys = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            0x20..=0x7e => {
                keys.push(Key::Char(b));
                i += 1;
            }
            0x7f => {
                keys.push(Key::Backspace);
                i += 1;
            }
            0x17 => {
                keys.push(Key::KillWord);
                i += 1;
            }
            0x1b => {
                if bytes.get(i + 1) == Some(&0x7f) {
                    keys.push(Key::KillWord);
                    i += 2;
                } else if matches!(bytes.get(i + 1), Some(&b'[') | Some(&b'O')) {
                    match bytes.get(i + 2) {
                        Some(&b'D') => {
                            keys.push(Key::Left);
                            i += 3;
                        }
                        Some(&b'C') => {
                            keys.push(Key::Right);
                            i += 3;
                        }
                        _ => return None,
                    }
                } else {
                    return None;
                }
            }
            _ => return None,
        }
        if keys.len() > 16 {
            return None;
        }
    }
    Some(keys)
}

impl Engine {
    pub fn new(rows: u16, cols: u16, cfg: Config) -> Self {
        let r = NonZeroU16::new(rows.max(1)).unwrap();
        let c = NonZeroU16::new(cols.max(1)).unwrap();
        let show = matches!(cfg.predict, PredictMode::Always);
        Self {
            mirror: vt100::Parser::new(r, c, 0),
            ground: GroundTracker::new(),
            pending: VecDeque::new(),
            resync: None,
            anchor: (0, 0),
            ext: None,
            ext_dirty: false,
            base_min: 0,
            base_end: 0,
            drawn: None,
            epoch_confirmed: false,
            suspect: false,
            srtt_ms: None,
            show,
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
        !self.pending.is_empty() || self.drawn.is_some() || self.resync.is_some()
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

    fn is_orig_wide(&self, row: u16, src: u16) -> bool {
        self.mirror
            .screen()
            .cell(row, src)
            .map(|c| c.is_wide() || c.is_wide_continuation())
            .unwrap_or(false)
    }

    fn cell_char(&self, row: u16, cell: PCell) -> Option<char> {
        match cell {
            PCell::Typed(c) => Some(c as char),
            PCell::Blank => Some(' '),
            PCell::Orig(src) => {
                if self.is_orig_wide(row, src) {
                    return None;
                }
                Some(
                    self.mirror
                        .screen()
                        .cell(row, src)
                        .and_then(|c| {
                            if c.has_contents() {
                                c.contents().chars().next()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(' '),
                )
            }
        }
    }

    fn is_model_wide(&self, row: u16, cell: PCell) -> bool {
        match cell {
            PCell::Orig(src) => self.is_orig_wide(row, src),
            PCell::Typed(_) | PCell::Blank => false,
        }
    }

    fn simulate_n(&self, count: usize) -> Option<Sim> {
        let cols = self.cols() as usize;
        if cols < 3 {
            return None;
        }
        let limit = cols - 2;
        let row = self.anchor.0;
        let mut model: Vec<PCell> = (0..cols as u16).map(PCell::Orig).collect();
        let mut p = self.anchor.1 as usize;
        let mut end = (self.base_end.max(self.anchor.1)) as usize;
        let min = self.base_min as usize;
        if end > limit || p > limit {
            return None;
        }

        for pending in self.pending.iter().take(count) {
            match pending.key {
                Key::Char(c) => {
                    if p >= end {
                        if p >= limit || self.is_model_wide(row, model[p]) {
                            return None;
                        }
                        model[p] = PCell::Typed(c);
                        p += 1;
                        end = p;
                    } else {
                        if end >= limit {
                            return None;
                        }
                        for col in p..=end {
                            if self.is_model_wide(row, model[col]) {
                                return None;
                            }
                        }
                        model.copy_within(p..end, p + 1);
                        model[p] = PCell::Typed(c);
                        p += 1;
                        end += 1;
                    }
                }
                Key::Backspace => {
                    if p <= min {
                        return None;
                    }
                    if p >= end {
                        if self.is_model_wide(row, model[p - 1]) {
                            return None;
                        }
                        model[p - 1] = PCell::Blank;
                        p -= 1;
                        end = p;
                    } else {
                        for col in (p - 1)..end {
                            if self.is_model_wide(row, model[col]) {
                                return None;
                            }
                        }
                        model.copy_within(p..end, p - 1);
                        model[end - 1] = PCell::Blank;
                        p -= 1;
                        end -= 1;
                    }
                }
                Key::Left => {
                    if p <= min || self.is_model_wide(row, model[p - 1]) {
                        return None;
                    }
                    p -= 1;
                }
                Key::Right => {
                    if p >= end || self.is_model_wide(row, model[p]) {
                        return None;
                    }
                    p += 1;
                }
                Key::KillWord => {
                    if p <= min {
                        return None;
                    }
                    let mut q = p;
                    match self.cfg.word_style {
                        WordStyle::Alnum => {
                            while q > min {
                                let ch = self.cell_char(row, model[q - 1])?;
                                if ch.is_alphanumeric() {
                                    break;
                                }
                                q -= 1;
                            }
                            while q > min {
                                let ch = self.cell_char(row, model[q - 1])?;
                                if !ch.is_alphanumeric() {
                                    break;
                                }
                                q -= 1;
                            }
                        }
                        WordStyle::Space => {
                            while q > min {
                                let ch = self.cell_char(row, model[q - 1])?;
                                if !ch.is_whitespace() {
                                    break;
                                }
                                q -= 1;
                            }
                            while q > min {
                                let ch = self.cell_char(row, model[q - 1])?;
                                if ch.is_whitespace() {
                                    break;
                                }
                                q -= 1;
                            }
                        }
                    }
                    if q == p {
                        return None;
                    }
                    let n = p - q;
                    if p >= end {
                        for col in q..p {
                            if self.is_model_wide(row, model[col]) {
                                return None;
                            }
                        }
                        for cell in &mut model[q..p] {
                            *cell = PCell::Blank;
                        }
                        end = q;
                    } else {
                        for col in q..end {
                            if self.is_model_wide(row, model[col]) {
                                return None;
                            }
                        }
                        model.copy_within(p..end, q);
                        for cell in &mut model[(end - n)..end] {
                            *cell = PCell::Blank;
                        }
                        end -= n;
                    }
                    p = q;
                }
            }
        }

        let mut first = None;
        let mut last = None;
        for (col, &cell) in model.iter().enumerate() {
            if cell != PCell::Orig(col as u16) {
                if first.is_none() {
                    first = Some(col as u16);
                }
                last = Some(col as u16 + 1);
            }
        }
        let changed = first.zip(last);

        Some(Sim {
            cursor_col: p as u16,
            end: end as u16,
            model,
            changed,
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
        let Some(sim) = self.simulate_n(self.pending.len()) else {
            return false;
        };
        if let Some((lo, hi)) = sim.changed {
            let row = self.anchor.0;
            let cols = self.cols();
            let check_start = lo.saturating_sub(1);
            let check_end = hi.min(cols.saturating_sub(1));
            for col in check_start..=check_end {
                if self.is_orig_wide(row, col) {
                    return false;
                }
            }
            true
        } else {
            sim.cursor_col != self.anchor.1
        }
    }

    fn undo_drawn(&self, d: &Drawn, out: &mut Vec<u8>) {
        move_col(out, d.cursor_col, d.start);
        for col in d.start..d.end {
            if let Some(cell) = self.mirror.screen().cell(d.row, col) {
                write_cell(out, cell);
            } else {
                out.extend_from_slice(b"\x1b[0m\x1b[X\x1b[1C");
            }
        }
        move_col(out, d.end, d.base_col);
        out.extend_from_slice(self.mirror.screen().attributes_formatted().as_bytes());
    }

    fn draw(&mut self, out: &mut Vec<u8>) {
        let Some(sim) = self.simulate_n(self.pending.len()) else {
            return;
        };
        let (lo, hi) = sim.changed.unwrap_or((self.anchor.1, self.anchor.1));
        let row = self.anchor.0;

        move_col(out, self.anchor.1, lo);
        let attrs = self.mirror.screen().attributes_formatted();
        for col in lo..hi {
            match sim.model[col as usize] {
                PCell::Typed(ch) => {
                    out.extend_from_slice(attrs.as_bytes());
                    out.extend_from_slice(b"\x1b[4m");
                    out.push(ch);
                }
                PCell::Orig(src) => {
                    if let Some(cell) = self.mirror.screen().cell(row, src) {
                        write_cell(out, cell);
                    } else {
                        out.extend_from_slice(b"\x1b[0m\x1b[X\x1b[1C");
                    }
                }
                PCell::Blank => {
                    out.extend_from_slice(b"\x1b[0m\x1b[X\x1b[1C");
                }
            }
        }
        move_col(out, hi, sim.cursor_col);
        out.extend_from_slice(attrs.as_bytes());
        self.drawn = Some(Drawn {
            row,
            start: lo,
            end: hi,
            cursor_col: sim.cursor_col,
            base_col: self.anchor.1,
        });
    }

    fn reset_epoch(&mut self, reason: &'static str, now: Instant) {
        if !self.pending.is_empty() || self.epoch_confirmed || self.suspect {
            *self.stats.resets.entry(reason).or_insert(0) += 1;
            self.logs.push(format!("reset_epoch({reason})"));
        }
        self.resync = if reason == "edge"
            && !self.pending.is_empty()
            && self.pending.len() <= RESYNC_MAX_KEYS
            && self.pending.iter().all(|p| matches!(p.key, Key::Char(_)))
        {
            Some(Resync {
                keys: self
                    .pending
                    .iter()
                    .filter_map(|p| match p.key {
                        Key::Char(c) => Some((c, p.sent)),
                        _ => None,
                    })
                    .collect(),
            })
        } else {
            None
        };
        self.pending.clear();
        self.epoch_confirmed = false;
        self.suspect = false;
        if reason != "edge" {
            self.ext_dirty = true;
        }
        self.reset_at = Some(now);
    }

    fn last_nonblank_col(&self, row: u16) -> Option<u16> {
        let cols = self.cols();
        for col in (0..cols).rev() {
            if let Some(cell) = self.mirror.screen().cell(row, col) {
                if cell.has_contents() && !cell.contents().is_empty() && cell.contents() != " " {
                    return Some(col);
                }
            }
        }
        None
    }

    pub fn on_input(&mut self, bytes: &[u8], now: Instant, out: &mut Vec<u8>) {
        if self.cfg.predict == PredictMode::Never {
            return;
        }
        if bytes.is_empty() {
            return;
        }
        let Some(keys) = parse_keys(bytes) else {
            self.reset_epoch("unpredictable", now);
            return;
        };

        if let Some(rs) = self.resync.as_mut() {
            if keys.iter().all(|k| matches!(k, Key::Char(_)))
                && rs.keys.len() + keys.len() <= RESYNC_MAX_KEYS
            {
                for k in &keys {
                    if let Key::Char(c) = k {
                        rs.keys.push((*c, now));
                    }
                }
                self.stats.keys_predicted += keys.len() as u64;
                return;
            }
            self.resync = None;
        }

        if self.pending.is_empty() {
            let (r, c) = self.mirror.screen().cursor_position();
            self.anchor = (r, c);
            if let Some(e) = self.ext.filter(|e| e.row == r) {
                self.base_min = e.min.min(c);
                let lnb_end = self
                    .last_nonblank_col(r)
                    .map(|col| col.saturating_add(1))
                    .unwrap_or(c);
                self.base_end = if self.ext_dirty {
                    c
                } else {
                    c.max(e.max.min(lnb_end))
                };
            } else {
                self.base_min = c;
                self.base_end = c;
            }
        }

        self.stats.keys_predicted += keys.len() as u64;
        for key in &keys {
            self.pending.push_back(Pending {
                key: *key,
                sent: now,
            });
        }

        if self.simulate_n(self.pending.len()).is_none() {
            self.reset_epoch("edge", now);
            return;
        }

        if self.ground.is_ground() && self.should_display() {
            if let Some(d) = self.drawn.take() {
                self.undo_drawn(&d, out);
            }
            self.draw(out);
            self.stats.keys_shown += keys.len() as u64;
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

        let sims: Vec<Option<Sim>> = (1..=self.pending.len())
            .map(|k| self.simulate_n(k))
            .collect();

        temp.extend_from_slice(bytes);
        let before = self.mirror.screen().cursor_position();
        self.mirror.process(bytes);
        self.ground.feed(bytes);

        let (r, c) = self.mirror.screen().cursor_position();
        if self.pending.is_empty() {
            self.anchor = (r, c);
            self.suspect = false;
            if self.ground.is_ground() {
                match self.ext {
                    Some(ref mut e) if e.row == r => {
                        e.min = e.min.min(c);
                        e.max = if self.ext_dirty { c } else { e.max.max(c) };
                    }
                    _ => {
                        self.ext = Some(Ext {
                            row: r,
                            min: c,
                            max: c,
                        });
                    }
                }
                self.ext_dirty = false;
            }
            self.try_resync(before, (r, c), now);
        } else {
            let mut matched = false;
            for k in (1..=self.pending.len()).rev() {
                let Some(ref sim) = sims[k - 1] else {
                    continue;
                };
                if r != self.anchor.0 || c != sim.cursor_col {
                    continue;
                }
                let cells_ok = sim.model.iter().enumerate().all(|(col, &cell)| match cell {
                    PCell::Typed(ch) => self
                        .mirror
                        .screen()
                        .cell(r, col as u16)
                        .map(|mc| {
                            if ch == b' ' {
                                !mc.has_contents() || mc.contents() == " "
                            } else {
                                mc.contents().as_bytes() == [ch]
                            }
                        })
                        .unwrap_or(false),
                    PCell::Orig(_) | PCell::Blank => true,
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
                    if sim.model.iter().any(|m| matches!(m, PCell::Typed(_))) {
                        self.epoch_confirmed = true;
                    }
                    self.stats.keys_confirmed += k as u64;
                    for _ in 0..k {
                        self.pending.pop_front();
                    }
                    self.base_end = sim.end;
                    self.anchor = (r, c);
                    let old_min = self.ext.filter(|e| e.row == r).map(|e| e.min).unwrap_or(c);
                    self.ext = Some(Ext {
                        row: r,
                        min: old_min.min(c),
                        max: sim.end.max(c),
                    });
                    self.ext_dirty = false;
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

    fn try_resync(&mut self, before: (u16, u16), after: (u16, u16), now: Instant) {
        let Some(rs) = self.resync.as_ref() else {
            return;
        };
        let (r0, c0) = before;
        let (r, c) = after;
        if r != r0 || c <= c0 || !self.ground.is_ground() {
            return;
        }
        let n = (c - c0) as usize;
        if n > rs.keys.len() {
            return;
        }
        // What the remote left in the cells the cursor just crossed.
        let mut written = Vec::with_capacity(n);
        for col in c0..c {
            let Some(cell) = self.mirror.screen().cell(r, col) else {
                return;
            };
            if !cell.has_contents() {
                written.push(b' ');
            } else if let [b] = cell.contents().as_bytes() {
                written.push(*b);
            } else {
                return;
            }
        }
        if written.iter().all(|&b| b == b' ') {
            return;
        }
        let Some(off) = (0..=rs.keys.len() - n)
            .find(|&s| rs.keys[s..s + n].iter().map(|k| k.0).eq(written.iter().copied()))
        else {
            return;
        };
        let sample_ms = now
            .saturating_duration_since(rs.keys[off + n - 1].1)
            .as_secs_f64()
            * 1000.0;
        let rest: Vec<(u8, Instant)> = rs.keys[off + n..].to_vec();
        self.resync = None;
        self.srtt_ms = Some(match self.srtt_ms {
            Some(s) => 0.875 * s + 0.125 * sample_ms,
            None => sample_ms,
        });
        self.epoch_confirmed = true;
        self.suspect = false;
        self.stats.keys_confirmed += n as u64;
        self.anchor = (r, c);
        let min = self
            .ext
            .filter(|e| e.row == r)
            .map(|e| e.min)
            .unwrap_or(c0)
            .min(c0);
        self.base_min = min;
        self.base_end = c;
        self.ext = Some(Ext { row: r, min, max: c });
        self.ext_dirty = false;
        for (ch, sent) in rest {
            self.pending.push_back(Pending {
                key: Key::Char(ch),
                sent,
            });
        }
        self.logs.push("resync".to_string());
    }

    fn update_gates(&mut self) {
        self.show = match self.cfg.predict {
            PredictMode::Always => true,
            PredictMode::Never => false,
            PredictMode::Adaptive => matches!(self.srtt_ms, Some(s) if s >= 16.0),
        };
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
        if let Some(rs) = &self.resync {
            if rs
                .keys
                .first()
                .map(|k| now.saturating_duration_since(k.1) > expire)
                .unwrap_or(true)
            {
                self.resync = None;
            }
        }
    }

    pub fn on_resize(&mut self, rows: u16, cols: u16, now: Instant, out: &mut Vec<u8>) {
        if let Some(d) = self.drawn.take() {
            debug_assert!(self.ground.is_ground());
            self.undo_drawn(&d, out);
        }
        self.reset_epoch("resize", now);
        self.ext = None;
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
