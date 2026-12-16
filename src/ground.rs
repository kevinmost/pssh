//! Tracks whether the server's byte stream is at a safe "ground" boundary
//! (not mid-escape-sequence and not mid-UTF-8-codepoint) so we never inject
//! terminal sequences inside an incomplete sequence.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    EscInter,
    Csi,
    Str { osc: bool },
    StrEsc { osc: bool },
    Utf8(u8),
}

#[derive(Debug, Clone)]
pub struct GroundTracker {
    state: State,
}

impl Default for GroundTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl GroundTracker {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
        }
    }

    pub fn is_ground(&self) -> bool {
        self.state == State::Ground
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.step(b);
        }
    }

    fn step(&mut self, b: u8) {
        loop {
            match self.state {
                State::Ground => {
                    match b {
                        0x1b => self.state = State::Esc,
                        0xC2..=0xDF => self.state = State::Utf8(1),
                        0xE0..=0xEF => self.state = State::Utf8(2),
                        0xF0..=0xF4 => self.state = State::Utf8(3),
                        _ => {}
                    }
                    return;
                }
                State::Utf8(n) => {
                    if (0x80..=0xBF).contains(&b) {
                        self.state = if n <= 1 { State::Ground } else { State::Utf8(n - 1) };
                        return;
                    } else {
                        // Invalid continuation: reset to Ground and reprocess this byte.
                        self.state = State::Ground;
                        continue;
                    }
                }
                State::Esc => {
                    self.state = match b {
                        b'[' => State::Csi,
                        b']' => State::Str { osc: true },
                        b'P' | b'^' | b'_' | b'X' => State::Str { osc: false },
                        0x20..=0x2F => State::EscInter,
                        0x1b => State::Esc,
                        _ => State::Ground,
                    };
                    return;
                }
                State::EscInter => {
                    self.state = match b {
                        0x20..=0x2F => State::EscInter,
                        0x1b => State::Esc,
                        _ => State::Ground,
                    };
                    return;
                }
                State::Csi => {
                    match b {
                        0x40..=0x7E | 0x18 | 0x1A => self.state = State::Ground,
                        0x1b => self.state = State::Esc,
                        _ => {}
                    }
                    return;
                }
                State::Str { osc } => {
                    match b {
                        0x07 if osc => self.state = State::Ground,
                        0x1b => self.state = State::StrEsc { osc },
                        0x18 | 0x1A => self.state = State::Ground,
                        _ => {}
                    }
                    return;
                }
                State::StrEsc { osc: _ } => {
                    if b == b'\\' {
                        self.state = State::Ground;
                        return;
                    } else {
                        self.state = State::Esc;
                        continue;
                    }
                }
            }
        }
    }
}
