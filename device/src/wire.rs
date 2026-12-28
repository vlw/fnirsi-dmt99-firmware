//! The Bluetooth module on the debug connector. The module asks, the meter answers; anything damaged is not answered
//! and the module asks again.
//!   request D9, answer 9D; then command, length of what follows, that much data, CRC32 of command..data
//!   I               -> version text
//!   B size(4)       -> status; 0: the meter stops measuring and takes an image
//!   W offset(4) data -> status, bytes stored so far (4)
//!   E               -> status; 0: the image is whole and gets installed now
//!   S               -> the state: `App::state`, battery in mV (2)
//!   K number key    -> the state after pressing a key; a repeated number is the same press asked about again, until an S
//!   M mode          -> the state after choosing a mode
//!   V settings(8)   -> the state after replacing the settings
//!                      an empty answer to K, M, V: there is no such key, mode or setting
//! Unasked, after every message of the measurement chip: R mode, the bytes of the message as they came. FF bytes go ahead
//! of it: the module's receiver sleeps in between, the first edge starts it, and it may miss a few of them.
//! Nobody asks for ten seconds during an update: the meter forgets it and starts afresh.
use crate::early::{self, BEGUN, MAX_IMAGE, READY, STAGE, STAGE_STATE};
use crate::hw::{flash, lcd, log_flash, meter_uart, module_uart, rd, timer};
use crate::link::crc_step;
use ui::app::{Key, Settings, KEYS};
use ui::meter::Mode;

/// What the main loop has to do for the PC; all but `Update` end with `Wire::state`.
pub enum Ask {
    Update,
    State,
    Key(Key),
    Mode(Mode),
    Settings(Settings),
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    /// charge the battery first
    Battery = 1,
    /// recordings lie where the image must go, or one is running
    Recordings = 2,
    Size = 3,
    Flash = 4,
    /// not an image for this meter, or it arrived damaged
    Image = 5,
}

/// What `B` leaves to recordings.
pub const FREE_FOR_RECORDINGS: u32 = STAGE - log_flash::START;
const SILENCE_TICKS: u32 = 1000;
const UPDATING: &str = "\n ОБНОВЛЕНИЕ ПО BLUETOOTH.\n НЕ ВЫКЛЮЧАЙТЕ ПРИБОР.\n\n\n UPDATE OVER BLUETOOTH.\n KEEP THE METER ON.";
const HEAD: usize = 3;

pub struct Wire {
    buf: [u8; HEAD + 255 + 4],
    n: usize,
    /// when the last bytes of a request came
    at: u32,
    /// the chip's mode, then its bytes that have not gone to the module yet
    heard: [u8; 1 + 32],
    count: usize,
    fresh: bool,
    tail: u32,
    /// the command to answer with the state, the number of the last key
    asked: u8,
    press: Option<u8>,
}

fn word(b: &[u8]) -> u32 {
    b.iter().rev().fold(0, |v, &x| v << 8 | x as u32)
}

fn crc(b: &[u8]) -> u32 {
    !b.iter().fold(!0, |c, &x| crc_step(c, x))
}

fn answer(cmd: u8, data: &[u8]) {
    let head = [cmd, data.len() as u8];
    let c = !data.iter().fold(head.iter().fold(!0, |c, &x| crc_step(c, x)), |c, &x| crc_step(c, x));
    module_uart::send(&[0x9D]);
    module_uart::send(&head);
    module_uart::send(data);
    module_uart::send(&c.to_le_bytes());
}

impl Wire {
    pub const fn new() -> Self {
        Wire { buf: [0; HEAD + 255 + 4], n: 0, at: 0, heard: [0; 1 + 32], count: 0, fresh: false, tail: 0, asked: 0, press: None }
    }

    /// A byte from the measurement chip.
    pub fn hear(&mut self, b: u8) {
        self.tail = self.tail << 8 | b as u32;
        if matches!(self.tail >> 8, 0xAA55FD | 0x5AA5FD) {
            self.heard[0] = b;
        }
        if self.count < self.heard.len() - 1 {
            self.count += 1;
            self.heard[self.count] = b;
        }
        self.fresh = true;
    }

    /// Once every 10 ms: a message goes to the module when it is over, that is, when nothing came since the last call.
    pub fn tell(&mut self) {
        if !core::mem::take(&mut self.fresh) && self.count > 0 {
            module_uart::send(&[0xFF; 8]);
            answer(b'R', &self.heard[..1 + self.count]);
            self.count = 0;
        }
    }

    /// Hand a finished request to `f`: command, data. The rest of a damaged one is forgotten after 30 ms of silence, or it
    /// would swallow the next, and the next, as they are all alike.
    fn requests(&mut self, mut f: impl FnMut(u8, &[u8])) {
        let Wire { buf, n, at, .. } = self;
        let now = timer::now();
        if now.wrapping_sub(*at) >= 3 {
            *n = 0;
        }
        module_uart::drain(|b| {
            *at = now;
            if *n == 0 && b != 0xD9 {
                return;
            }
            buf[*n] = b;
            *n += 1;
            let len = HEAD + buf[2] as usize;
            if *n >= HEAD && *n == len + 4 {
                *n = 0;
                if crc(&buf[1..len]) == word(&buf[len..len + 4]) {
                    f(buf[1], &buf[HEAD..len]);
                }
            }
        });
    }

    pub fn state(&mut self, state: [u8; 13], battery_mv: u32) {
        let mut a = [0; 15];
        a[..13].copy_from_slice(&state);
        a[13..].copy_from_slice(&(battery_mv as u16).to_le_bytes());
        answer(self.asked, &a);
    }

    /// While measuring. `ready` says whether the meter can take an update.
    pub fn poll(&mut self, ready: impl Fn() -> Status) -> Option<Ask> {
        let (mut ask, mut press, mut asked) = (None, self.press, self.asked);
        self.requests(|cmd, d| match cmd {
            b'I' => answer(cmd, ui::app::VERSION.as_bytes()),
            b'B' => {
                let size = word(d);
                let s = if d.len() != 4 || size % 4 != 0 || !(0x1000..=MAX_IMAGE).contains(&size) { Status::Size } else { ready() };
                if s == Status::Ok {
                    ask = Some(Ask::Update);
                    meter_uart::stop(); // writing the flash would garble it
                    note(0, BEGUN);
                    note(1, size);
                }
                answer(cmd, &[s as u8]);
            }
            // one at a time: the module repeats what stays without an answer
            b'S' | b'K' | b'M' | b'V' if ask.is_none() => {
                asked = cmd;
                ask = match (cmd, d) {
                    (b'S', _) => {
                        press = None;
                        Some(Ask::State)
                    }
                    (b'K', &[n, _]) if press == Some(n) => Some(Ask::State),
                    (b'K', &[n, k]) => {
                        press = Some(n);
                        KEYS.get(k as usize).map(|k| Ask::Key(*k))
                    }
                    (b'M', &[id]) => Mode::from_id(id).map(Ask::Mode),
                    (b'V', _) => d.try_into().ok().and_then(Settings::from_bytes).map(Ask::Settings),
                    _ => None,
                };
                if ask.is_none() {
                    answer(cmd, &[]);
                }
            }
            _ => {}
        });
        (self.press, self.asked) = (press, asked);
        ask
    }

    /// Take the image, then install it or go back to the present firmware; either way it starts afresh.
    pub fn update(&mut self) -> ! {
        lcd::fill(0);
        early::print(UPDATING.as_bytes(), &[]);
        let size = rd(STAGE_STATE + 4);
        let (mut got, mut heard, mut done) = (0, timer::now(), false);
        while !done && timer::now().wrapping_sub(heard) < SILENCE_TICKS {
            self.requests(|cmd, d| {
                heard = timer::now();
                match cmd {
                    b'I' => answer(cmd, ui::app::VERSION.as_bytes()),
                    b'B' => answer(cmd, &[Status::Ok as u8]), // our answer was lost
                    b'W' if d.len() > 4 && d.len() % 4 == 0 => {
                        let (at, data) = (word(&d[..4]), &d[4..]);
                        let mut s = Status::Ok;
                        if at == got && data.len() as u32 <= size - got {
                            if store(STAGE + at, data) { got += data.len() as u32 } else { s = Status::Flash }
                        }
                        let mut a = [s as u8; 5];
                        a[1..].copy_from_slice(&got.to_le_bytes());
                        answer(cmd, &a);
                    }
                    b'E' => {
                        done = got == size && early::staged() == size;
                        answer(cmd, &[if done { Status::Ok } else { Status::Image } as u8]);
                    }
                    _ => {}
                }
            });
        }
        if done {
            note(2, READY);
        }
        module_uart::stop();
        early::finish_update()
    }
}

fn note(i: u32, w: u32) {
    flash::unlocked(|| {
        if i == 0 {
            flash::erase_sector(STAGE_STATE);
        }
        flash::program(STAGE_STATE + 4 * i, w as u16);
        flash::program(STAGE_STATE + 4 * i + 2, (w >> 16) as u16);
    });
}

fn store(at: u32, data: &[u8]) -> bool {
    flash::unlocked(|| {
        for (i, h) in data.chunks_exact(2).enumerate() {
            let a = at + 2 * i as u32;
            if a % 0x1000 == 0 {
                flash::erase_sector(a);
            }
            flash::program(a, h[0] as u16 | (h[1] as u16) << 8);
        }
    });
    data.chunks_exact(4).enumerate().all(|(i, w)| rd(at + 4 * i as u32) == word(w))
}
