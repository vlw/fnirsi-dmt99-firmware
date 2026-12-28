//! Recording of readings to the meter's own flash: sampling clock and storage format.
//! The device provides the words (`Store`); every word is written once and verified, so a flat
//! battery costs at most the reading that was being written.
//!
//! The store is a sequence of 64-word pages, each readable on its own:
//!   word 0  0xD991 | version << 16 | mode id << 24
//!   word 1  session | step << 16           (step: 10 ms ticks between records)
//!   word 2  time of the first record, 10 ms ticks since the session started
//!   word 3  check word over words 0..=2, written last
//!   60 records of one word, `step` apart, up to the first word with both top bits set (never written)
//! A new page starts when the last one is full, the mode changes, or a record was missed.
use crate::meter::{Mode, Reading};

pub const PAGE: usize = 64;
const HEADER: usize = 4;
const MAGIC: u32 = 0xD991 | 1 << 16;
/// A record without a reading: the chip was changing range or mode, or was silent.
pub const NONE: u32 = 1 << 30;

/// Recording intervals to choose from, in 10 ms ticks. The first is the default.
pub const STEPS: [u16; 4] = [100, 1000, 6000, 20];

/// Write-once words, erased only all together.
pub trait Store {
    fn len(&self) -> usize;
    fn read(&self, i: usize) -> u32;
    /// Write one erased word; false if it does not read back.
    fn write(&mut self, i: usize, w: u32) -> bool;
}

/// What an erased word reads as: 0xE339E339 on the CH32V303.
fn blank(w: u32) -> bool {
    w == 0xE339_E339 || w == !0
}

/// 4 x 5 bits of symbols, decimal point, sign, unit, AC/DC (0 none, 1 AC, 2 DC).
pub fn pack(r: &Reading) -> u32 {
    let symbols = r.symbols.iter().rev().fold(0, |v, &s| v << 5 | s.min(31) as u32);
    let ac_dc = if r.ac_dc > 2 { 0 } else { r.ac_dc as u32 };
    symbols | (r.decimal_after as u32 & 3) << 20 | (r.negative as u32) << 22 | (r.unit as u32 & 31) << 23 | ac_dc << 28
}

fn check(h: [u32; 3]) -> u32 {
    !(h[0] ^ h[1].rotate_left(7) ^ h[2].rotate_left(13))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Recording,
    /// stopped by itself: no room left
    Full,
    /// stopped by itself: a word did not read back
    Failed,
}

pub struct Recorder {
    pub state: State,
    session: u16,
    step: u32,
    /// when the session started, and when the next record is due after that
    since: u32,
    due: u32,
    /// sampled but not stored yet: time, mode, record
    queue: [(u32, u8, u32); 8],
    queued: usize,
    /// first page never written, pages there are
    page: usize,
    pages: usize,
    /// the page being filled: its number, mode, start time and records so far
    open: Option<(usize, u8, u32, usize)>,
}

impl Recorder {
    pub const fn new() -> Self {
        Recorder { state: State::Idle, session: 0, step: 100, since: 0, due: 0, queue: [(0, 0, 0); 8], queued: 0, page: 0, pages: 0, open: None }
    }

    /// Find the end of what is stored; call at power-on and after erasing.
    pub fn attach(&mut self, s: &impl Store) {
        *self = Self::new();
        self.pages = s.len() / PAGE;
        while self.page < self.pages && !blank(s.read(self.page * PAGE)) {
            let h = core::array::from_fn(|i| s.read(self.page * PAGE + i));
            if h[0] & 0xFF_FFFF == MAGIC && check(h) == s.read(self.page * PAGE + 3) {
                self.session = h[1] as u16;
            }
            self.page += 1;
        }
    }

    pub fn recording(&self) -> bool {
        self.state == State::Recording
    }

    pub fn full(&self) -> bool {
        self.page >= self.pages
    }

    /// Pages holding data, for the read-out.
    pub fn used(&self) -> usize {
        self.page
    }

    pub fn used_percent(&self) -> u32 {
        (self.page as u32 * 100).div_ceil(self.pages.max(1) as u32)
    }

    /// Minutes of recording that still fit at `step`.
    pub fn free_minutes(&self, step: u16) -> u32 {
        (self.pages - self.page) as u32 * (PAGE - HEADER) as u32 * step as u32 / 6000
    }

    pub fn seconds(&self, now: u32) -> u32 {
        now.wrapping_sub(self.since) / 100
    }

    pub fn start(&mut self, now: u32, step: u16) {
        if self.full() {
            self.state = State::Full;
            return;
        }
        self.state = State::Recording;
        self.session = self.session.wrapping_add(1);
        (self.step, self.since, self.due) = (step as u32, now, 0);
        (self.queued, self.open) = (0, None);
    }

    /// Records already sampled are still stored by the next `flush`.
    pub fn stop(&mut self) {
        if self.recording() {
            self.state = State::Idle;
        }
    }

    /// Take the records that are due at `now`.
    pub fn sample(&mut self, now: u32, mode: Mode, r: Option<&Reading>) {
        while self.recording() && now.wrapping_sub(self.since) >= self.due {
            if let Some(q) = self.queue.get_mut(self.queued) {
                *q = (self.due, mode as u8, r.map_or(NONE, pack));
                self.queued += 1;
            }
            self.due += self.step;
        }
    }

    /// Store what was sampled. Writing halves the bus clock for a moment, which would garble a byte
    /// arriving from the measurement chip: call right after a frame, when the line is quiet.
    pub fn flush(&mut self, s: &mut impl Store) {
        let n = core::mem::take(&mut self.queued);
        for i in 0..n {
            if let Err(why) = self.store(s, self.queue[i]) {
                self.state = why;
                return;
            }
        }
    }

    fn store(&mut self, s: &mut impl Store, (time, mode, record): (u32, u8, u32)) -> Result<(), State> {
        let ok = |written: bool| if written { Ok(()) } else { Err(State::Failed) };
        let (page, n) = match self.open {
            Some((page, m, from, n)) if n < PAGE - HEADER && m == mode && from + n as u32 * self.step == time => (page, n),
            _ => {
                if self.full() {
                    return Err(State::Full);
                }
                let page = self.page;
                self.page += 1; // taken even if a write below fails
                let h = [MAGIC | (mode as u32) << 24, self.session as u32 | self.step << 16, time];
                for (i, w) in h.into_iter().chain([check(h)]).enumerate() {
                    ok(s.write(page * PAGE + i, w))?;
                }
                self.open = Some((page, mode, time, 0));
                (page, 0)
            }
        };
        ok(s.write(page * PAGE + HEADER + n, record))?;
        if let Some(o) = &mut self.open {
            o.3 = n + 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{vec, vec::Vec};

    struct Mem(Vec<u32>, Option<usize>); // words, index of a broken word
    impl Store for Mem {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn read(&self, i: usize) -> u32 {
            self.0[i]
        }
        fn write(&mut self, i: usize, w: u32) -> bool {
            assert!(blank(self.0[i]), "word {i} written twice");
            self.0[i] = w;
            self.1 != Some(i)
        }
    }
    fn mem(pages: usize) -> Mem {
        Mem(vec![0xE339_E339; pages * PAGE], None)
    }
    fn volts(n: u8) -> Reading {
        Reading { symbols: [1, 2, n / 10, n % 10], decimal_after: 2, unit: 6, ac_dc: 2, negative: n % 2 == 1 }
    }
    /// (session, mode, time, record) of everything stored
    fn dump(m: &Mem) -> Vec<(u16, u8, u32, u32)> {
        let mut out = vec![];
        for p in m.0.chunks(PAGE).take_while(|p| !blank(p[0])) {
            assert_eq!(check([p[0], p[1], p[2]]), p[3]);
            for (i, &w) in p[HEADER..].iter().enumerate().take_while(|(_, w)| **w >> 30 != 3) {
                out.push((p[1] as u16, (p[0] >> 24) as u8, p[2] + i as u32 * (p[1] >> 16), w));
            }
        }
        out
    }

    #[test]
    fn records_every_step_across_pages() {
        let (mut m, mut l) = (mem(4), Recorder::new());
        l.attach(&m);
        l.start(777, 100);
        for t in 0..=100 * 130 {
            l.sample(777 + t, Mode::DcV, Some(&volts((t / 100 % 100) as u8)));
            l.flush(&mut m);
        }
        let d = dump(&m);
        assert_eq!(d.len(), 131);
        for (i, &r) in d.iter().enumerate() {
            assert_eq!(r, (1, Mode::DcV as u8, i as u32 * 100, pack(&volts(i as u8 % 100))));
        }
        assert_eq!(l.used(), 3);
        assert_eq!(l.seconds(777 + 13_000), 130);
    }

    #[test]
    fn mode_change_and_missed_records_keep_their_time() {
        let (mut m, mut l) = (mem(8), Recorder::new());
        l.attach(&m);
        l.start(0, 20);
        l.sample(20, Mode::DcV, Some(&volts(1)));
        l.flush(&mut m);
        l.sample(40, Mode::Ohm, None);
        l.flush(&mut m);
        l.sample(1000, Mode::Ohm, Some(&volts(2))); // 48 records due at once, 8 fit the queue
        l.flush(&mut m);
        l.sample(1020, Mode::Ohm, Some(&volts(3)));
        l.stop();
        l.flush(&mut m); // sampled before the stop: still stored
        let d = dump(&m);
        assert_eq!(d[..3], [(1, 0x0C, 0, pack(&volts(1))), (1, 0x0C, 20, pack(&volts(1))), (1, 0x0B, 40, NONE)]);
        assert_eq!(d.last(), Some(&(1, 0x0B, 1020, pack(&volts(3)))));
        assert_eq!(l.state, State::Idle);
    }

    #[test]
    fn sessions_continue_after_power_off_until_full() {
        let mut m = mem(3);
        for session in 1..=3 {
            let mut l = Recorder::new();
            l.attach(&m);
            assert_eq!(l.used(), session as usize - 1);
            l.start(5, 100);
            l.sample(5, Mode::Auto, Some(&volts(session)));
            l.flush(&mut m);
        }
        assert_eq!(dump(&m).iter().map(|r| r.0).collect::<Vec<_>>(), [1, 2, 3]);
        let mut l = Recorder::new();
        l.attach(&m);
        assert!(l.full());
        assert_eq!((l.used_percent(), l.free_minutes(100)), (100, 0));
        l.start(0, 100);
        assert_eq!(l.state, State::Full);
    }

    #[test]
    fn stops_when_full_or_broken() {
        let (mut m, mut l) = (mem(1), Recorder::new());
        l.attach(&m);
        l.start(0, 100);
        for t in 0..=60 {
            l.sample(t * 100, Mode::DcV, Some(&volts(0)));
            l.flush(&mut m);
        }
        assert_eq!((l.state, dump(&m).len()), (State::Full, 60));
        let (mut m, mut l) = (mem(1), Recorder::new());
        m.1 = Some(6);
        l.attach(&m);
        l.start(0, 100);
        for t in 0..5 {
            l.sample(t * 100, Mode::DcV, Some(&volts(0)));
            l.flush(&mut m);
        }
        assert_eq!(l.state, State::Failed);
    }
}
