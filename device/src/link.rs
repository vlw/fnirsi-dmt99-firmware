//! Read-out over the cable: a USB serial port. No command changes anything in the meter.
//!   I            -> "DMT99 <version> LOG <address> <bytes used>"; ends the live transfer
//!   R addr len   -> "DATA addr len\n", the bytes, "\r\nCRC <crc32>\r\n"      (hex, internal flash only)
//!   S            -> "LIVE", then "L <time> <mode> <record>" for every reading of the chip: time in 10 ms
//!                   ticks since power-on, the record as in ui::log. Once a second "no reading" if there is none
//!   T            -> the first events after power-on, see trace.rs
use crate::hw::log_flash;
use crate::trace;
use crate::usb::Usb;
use core::fmt::Write;

pub struct Link {
    usb: Usb,
    on: bool,
    cmd: [u8; 32],
    n: usize,
    ready: bool,
    /// address, bytes left, CRC so far
    dump: Option<(u32, u32, u32)>,
    /// next start-up event to send
    trace: Option<usize>,
    live: bool,
    /// the newest reading not sent yet: time, mode, record
    reading: Option<(u32, u8, u32)>,
    reading_at: u32,
}

pub fn crc_step(mut c: u32, b: u8) -> u32 {
    c ^= b as u32;
    for _ in 0..8 {
        c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
    }
    c
}

fn hex(s: &[u8]) -> Option<u32> {
    if s.is_empty() || s.len() > 8 {
        return None;
    }
    s.iter().try_fold(0u32, |v, &c| Some(v << 4 | (c as char).to_digit(16)?))
}

impl Link {
    pub const fn new() -> Self {
        Link { usb: Usb::new(), on: false, cmd: [0; 32], n: 0, ready: false, dump: None, trace: None, live: false, reading: None, reading_at: 0 }
    }

    /// Bring the port up or take it down; takes about 0.2 s, so only call it with a finished screen.
    pub fn set(&mut self, on: bool) {
        if on == self.on {
            return;
        }
        *self = Self::new();
        self.on = on;
        if on {
            self.usb.init();
        } else {
            self.usb.off();
        }
    }

    /// A reading for the live transfer; replaces one the PC has not fetched yet.
    pub fn reading(&mut self, now: u32, mode: u8, record: u32) {
        self.reading = Some((now, mode, record));
        self.reading_at = now;
    }

    /// Nothing to show for a second: say so, the PC then knows that the meter is still there.
    pub fn no_reading(&mut self, now: u32, mode: u8) {
        if now.wrapping_sub(self.reading_at) >= 100 {
            self.reading(now, mode, ui::log::NONE);
        }
    }

    pub fn poll(&mut self, used_bytes: u32) {
        if !self.on {
            return;
        }
        let Link { usb, cmd, n, ready, .. } = self;
        usb.poll(|d| {
            for &c in d {
                if c == b'\n' || c == b'\r' {
                    *ready |= *n > 0;
                } else if !*ready && *n < cmd.len() {
                    cmd[*n] = c;
                    *n += 1;
                }
            }
        });
        if !self.usb.configured() {
            (self.n, self.ready, self.dump, self.trace, self.live) = (0, false, None, None, false);
        } else if self.usb.can_send() {
            let mut out = [0u8; 64];
            let n = self.next(used_bytes, &mut out);
            if n > 0 {
                self.usb.send(&out[..n]);
            }
        }
    }

    fn next(&mut self, used_bytes: u32, out: &mut [u8; 64]) -> usize {
        if let Some((at, left, crc)) = &mut self.dump {
            if *left == 0 {
                let crc = !*crc;
                self.dump = None;
                return text(out, format_args!("\r\nCRC {crc:08X}\r\n"));
            }
            let n = (*left).min(64);
            for (i, o) in out[..n as usize].iter_mut().enumerate() {
                // SAFETY: `R` only accepts internal flash.
                *o = unsafe { ((*at + i as u32) as *const u8).read_volatile() };
                *crc = crc_step(*crc, *o);
            }
            *at += n;
            *left -= n;
            return n as usize;
        }
        if let Some(i) = self.trace {
            let e = trace::get(i);
            self.trace = e.map(|_| i + 1);
            return match e {
                Some((t, kind, val)) => text(out, format_args!("T {t} {} {val:02X}\r\n", kind as char)),
                None => text(out, format_args!("T END\r\n")),
            };
        }
        if !self.ready {
            return match self.reading.take() {
                Some((t, mode, record)) if self.live => text(out, format_args!("L {t:X} {mode:02X} {record:08X}\r\n")),
                _ => 0,
            };
        }
        let (cmd, n) = (self.cmd, self.n);
        (self.ready, self.n) = (false, 0);
        let mut w = cmd[..n].split(|&c| c == b' ').filter(|p| !p.is_empty());
        match (w.next(), w.next().and_then(hex), w.next().and_then(hex)) {
            (Some(b"S"), ..) => {
                self.live = true;
                text(out, format_args!("LIVE\r\n"))
            }
            (Some(b"T"), ..) => {
                self.trace = Some(0);
                0
            }
            (Some(b"I"), ..) => {
                self.live = false;
                text(out, format_args!("DMT99 {} LOG {:08X} {used_bytes:X}\r\n", ui::app::VERSION, log_flash::START))
            }
            (Some(b"R"), Some(at), Some(len)) if at >= 0x0800_0000 && at.checked_add(len).is_some_and(|e| e <= log_flash::END) => {
                self.dump = Some((at, len, !0));
                text(out, format_args!("DATA {at:08X} {len:X}\n"))
            }
            _ => text(out, format_args!("ERR use I, S, T or R addr len (hex)\r\n")),
        }
    }
}

fn text(out: &mut [u8; 64], args: core::fmt::Arguments) -> usize {
    let mut l = Text { b: out, n: 0 };
    let _ = l.write_fmt(args);
    l.n
}
struct Text<'a> {
    b: &'a mut [u8; 64],
    n: usize,
}
impl Write for Text<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &c in s.as_bytes() {
            if self.n < 63 {
                self.b[self.n] = c; // 63 at most: a full 64-byte packet would need a zero-length one after it
                self.n += 1;
            }
        }
        Ok(())
    }
}
