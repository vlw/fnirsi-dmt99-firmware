//! Read-out over the cable: a USB serial port with two commands, both read-only.
//!   I            -> "DMT99 <version> LOG <address> <bytes used>"
//!   R addr len   -> "DATA addr len\n", the bytes, "\r\nCRC <crc32>\r\n"      (hex, internal flash only)
use crate::hw::log_flash;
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
}

fn crc_step(mut c: u32, b: u8) -> u32 {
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
        Link { usb: Usb::new(), on: false, cmd: [0; 32], n: 0, ready: false, dump: None }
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
            (self.n, self.ready, self.dump) = (0, false, None);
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
        if !self.ready {
            return 0;
        }
        let (cmd, n) = (self.cmd, self.n);
        (self.ready, self.n) = (false, 0);
        let mut w = cmd[..n].split(|&c| c == b' ').filter(|p| !p.is_empty());
        match (w.next(), w.next().and_then(hex), w.next().and_then(hex)) {
            (Some(b"I"), ..) => text(out, format_args!("DMT99 {} LOG {:08X} {used_bytes:X}\r\n", ui::app::VERSION, log_flash::START)),
            (Some(b"R"), Some(at), Some(len)) if at >= 0x0800_0000 && at.checked_add(len).is_some_and(|e| e <= log_flash::END) => {
                self.dump = Some((at, len, !0));
                text(out, format_args!("DATA {at:08X} {len:X}\n"))
            }
            _ => text(out, format_args!("ERR use I or R addr len (hex)\r\n")),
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
