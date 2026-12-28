//! Polled USB CDC-ACM device on the CH32V303 USBFS controller (PA11/PA12). EP0 control, EP1 IN
//! notifications (never used), EP2 bulk both ways. INT_BUSY makes the controller NAK until each
//! finished transfer has been handled, so polling from the main loop is enough.
use crate::hw::{delay_ms, modify, wr};

const BASE: u32 = 0x5000_0000;
const INT_FG: u32 = BASE + 6;
const RCC: u32 = 0x4002_1000;
const USBFS: u32 = 1 << 12;
const NAK: u8 = 2;
const STALL: u8 = 3;
const TOG: u8 = 4;
const AUTO: u8 = 8;

#[repr(C, align(4))]
struct Buf<const N: usize>([u8; N]);
static mut EP0: Buf<64> = Buf([0; 64]);
static mut EP1: Buf<64> = Buf([0; 64]);
static mut EP2: Buf<128> = Buf([0; 128]); // OUT, then IN

const DEVICE: [u8; 18] = [18, 1, 0, 2, 2, 0, 0, 64, 0x09, 0x12, 0x01, 0x00, 0x01, 0x00, 1, 2, 3, 1]; // 1209:0001, pid.codes test id
const CONFIG: [u8; 67] = [
    9, 2, 67, 0, 2, 1, 0, 0x80, 50, // bus powered, 100 mA
    9, 4, 0, 0, 1, 2, 2, 1, 0, // CDC control interface
    5, 0x24, 0, 0x10, 1, 5, 0x24, 1, 0, 1, 4, 0x24, 2, 2, 5, 0x24, 6, 0, 1, // header, call mgmt, ACM, union
    7, 5, 0x81, 3, 8, 0, 255, // EP1 IN interrupt
    9, 4, 1, 0, 2, 10, 0, 0, 0, // CDC data interface
    7, 5, 0x02, 2, 64, 0, 0, 7, 5, 0x82, 2, 64, 0, 0, // EP2 bulk OUT, IN
];
const STRINGS: [&str; 3] = ["DMT-99 custom", "DMT-99 multimeter", "LOG"];

fn r8(a: u32) -> u8 {
    unsafe { ((BASE + a) as *const u8).read_volatile() }
}
fn w8(a: u32, v: u8) {
    unsafe { ((BASE + a) as *mut u8).write_volatile(v) }
}
fn w16(a: u32, v: u16) {
    unsafe { ((BASE + a) as *mut u16).write_volatile(v) }
}
const fn tx_len(ep: u32) -> u32 {
    0x30 + 4 * ep
}
const fn tx_ctrl(ep: u32) -> u32 {
    0x32 + 4 * ep
}
const fn rx_ctrl(ep: u32) -> u32 {
    0x33 + 4 * ep
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Idle,
    In,
    LineCoding,
    Status,
}

pub struct Usb {
    stage: Stage,
    reply: [u8; 68],
    len: usize,
    at: usize,
    new_addr: Option<u8>,
    config: u8,
    line: [u8; 7],
    tx_busy: bool,
}

impl Usb {
    pub const fn new() -> Self {
        Usb { stage: Stage::Idle, reply: [0; 68], len: 0, at: 0, new_addr: None, config: 0, line: [0, 0xC2, 1, 0, 0, 0, 8], tx_busy: false }
    }

    /// The crystal must be running: the PLL at 144 MHz divided by 3 gives the 48 MHz USB needs.
    pub fn init(&mut self) {
        modify(RCC + 0x14, USBFS, 0); // the prescaler is only guaranteed to change with the clock gated
        modify(RCC + 4, 3 << 22, 2 << 22);
        modify(RCC + 0x28, 0, USBFS); // reset pulse for the whole block
        delay_ms(1);
        modify(RCC + 0x28, USBFS, 0);
        modify(RCC + 0x14, 0, USBFS);
        w8(0, 0x06); // reset the engine and its FIFOs
        delay_ms(1);
        w8(0, 0);
        w8(1, 0x80); // port off, pull-downs off: a PC that still sees the bootloader notices the disconnect
        delay_ms(200);
        w8(2, 7); // event flags; the core never enables this interrupt line, they are polled
        w8(0, 0x29); // device with pull-up, INT_BUSY, DMA
        self.endpoints();
        w8(1, 0x81); // full speed, port on
    }

    pub fn off(&mut self) {
        w8(1, 0x80);
        w8(0, 0x06);
        modify(RCC + 0x14, USBFS, 0);
        self.config = 0;
    }

    fn endpoints(&mut self) {
        w8(0x0C, 0x40); // EP1 IN
        w8(0x0D, 0x0C); // EP2 OUT + IN
        wr(BASE + 0x10, core::ptr::addr_of!(EP0) as u32);
        wr(BASE + 0x14, core::ptr::addr_of!(EP1) as u32);
        wr(BASE + 0x18, core::ptr::addr_of!(EP2) as u32);
        w8(rx_ctrl(0), 0);
        w8(tx_ctrl(0), NAK);
        w8(tx_ctrl(1), AUTO | NAK);
        w8(rx_ctrl(2), AUTO);
        w8(tx_ctrl(2), AUTO | NAK);
        w8(3, 0);
        self.stage = Stage::Idle;
        self.new_addr = None;
        self.config = 0;
        self.tx_busy = false;
    }

    pub fn configured(&self) -> bool {
        self.config != 0
    }

    pub fn can_send(&self) -> bool {
        self.config != 0 && !self.tx_busy
    }

    /// Queue one packet (at most 64 bytes); only when `can_send`.
    pub fn send(&mut self, d: &[u8]) {
        // SAFETY: EP2 IN is NAKing, so the controller does not read this half of the buffer.
        unsafe {
            let p = (core::ptr::addr_of_mut!(EP2) as *mut u8).add(64);
            for (i, &b) in d.iter().take(64).enumerate() {
                p.add(i).write_volatile(b);
            }
        }
        w16(tx_len(2), d.len().min(64) as u16);
        self.tx_busy = true;
        w8(tx_ctrl(2), r8(tx_ctrl(2)) & !3); // ACK
    }

    /// Handle pending events; `rx` gets the bytes of a received bulk packet.
    pub fn poll(&mut self, mut rx: impl FnMut(&[u8])) {
        let fg = unsafe { (INT_FG as *const u8).read_volatile() };
        if fg & 1 != 0 {
            self.endpoints();
            w8(6, 1); // a SETUP that is already waiting is handled on the next poll
            return;
        }
        if fg & 2 != 0 {
            let st = r8(7);
            match (st >> 4 & 3, st & 0xF) {
                (3, _) => self.setup(), // the endpoint field is meaningless here: the real chip reports 2
                (2, 0) => self.ep0_in_done(),
                (0, 0) => self.ep0_out(),
                (2, 2) => {
                    w8(tx_ctrl(2), r8(tx_ctrl(2)) & !3 | NAK);
                    self.tx_busy = false;
                }
                (0, 2) if st & 0x40 != 0 => {
                    let n = (r8(8) as usize).min(64);
                    // SAFETY: the controller NAKs until the flag below is cleared.
                    let d: [u8; 64] = unsafe { (core::ptr::addr_of!(EP2) as *const [u8; 64]).read_volatile() };
                    rx(&d[..n]);
                }
                _ => {}
            }
            w8(6, 2);
        }
        if fg & 0x14 != 0 {
            w8(6, fg & 0x14);
        }
    }

    fn ep0(&self) -> [u8; 64] {
        unsafe { core::ptr::addr_of!(EP0.0).read_volatile() }
    }

    fn setup(&mut self) {
        let b = self.ep0();
        let len = b[6] as usize | (b[7] as usize) << 8;
        self.new_addr = None;
        let mut ok = true;
        let mut n = 0;
        match (b[0], b[1]) {
            (0x80, 6) => match b[3] {
                1 => n = self.put(&DEVICE),
                2 => n = self.put(&CONFIG),
                3 if b[2] == 0 => n = self.put(&[4, 3, 9, 4]),
                3 if b[2] <= 3 => {
                    let s = STRINGS[b[2] as usize - 1].as_bytes();
                    self.reply[0] = 2 + 2 * s.len() as u8;
                    self.reply[1] = 3;
                    for (i, &c) in s.iter().enumerate() {
                        self.reply[2 + 2 * i] = c;
                        self.reply[3 + 2 * i] = 0;
                    }
                    n = 2 + 2 * s.len();
                }
                _ => ok = false,
            },
            (0x00, 5) => self.new_addr = Some(b[2] & 0x7F),
            (0x00, 9) => {
                self.config = b[2];
                w8(rx_ctrl(2), AUTO);
                w8(tx_ctrl(2), AUTO | NAK);
                self.tx_busy = false;
            }
            (0x80, 8) => n = self.put(&[self.config]),
            (0x80, 0) | (0x81, 0) | (0x82, 0) => n = self.put(&[0, 0]),
            (0x81, 10) => n = self.put(&[0]),
            (0x01, 11) => {}
            (0x02, 1) => match b[4] {
                0x02 => w8(rx_ctrl(2), AUTO),
                0x82 => w8(tx_ctrl(2), AUTO | NAK),
                _ => {}
            },
            (0x00, 1) | (0x00, 3) => {}
            (0x21, 0x20) if len == 7 => {
                self.stage = Stage::LineCoding;
                w8(tx_ctrl(0), TOG | NAK);
                w8(rx_ctrl(0), TOG);
                return;
            }
            (0xA1, 0x21) => {
                let l = self.line;
                n = self.put(&l);
            }
            (0x21, 0x22) | (0x21, 0x23) => {}
            _ => ok = false,
        }
        if !ok {
            self.stage = Stage::Idle;
            w8(tx_ctrl(0), TOG | STALL);
            w8(rx_ctrl(0), TOG | STALL);
        } else if b[0] & 0x80 != 0 {
            self.stage = Stage::In;
            self.len = n.min(len);
            self.at = 0;
            w8(tx_ctrl(0), NAK); // the first data packet is DATA1: ep0_send flips the toggle
            self.ep0_send();
            w8(rx_ctrl(0), TOG);
        } else {
            self.status();
        }
    }

    fn put(&mut self, d: &[u8]) -> usize {
        self.reply[..d.len()].copy_from_slice(d);
        d.len()
    }

    fn status(&mut self) {
        self.stage = Stage::Status;
        w16(tx_len(0), 0);
        w8(tx_ctrl(0), TOG); // zero-length DATA1
    }

    fn ep0_send(&mut self) {
        let n = (self.len - self.at).min(64);
        for i in 0..n {
            unsafe { (core::ptr::addr_of_mut!(EP0) as *mut u8).add(i).write_volatile(self.reply[self.at + i]) };
        }
        self.at += n;
        w16(tx_len(0), n as u16);
        w8(tx_ctrl(0), (r8(tx_ctrl(0)) ^ TOG) & TOG); // ACK, next toggle
    }

    fn ep0_in_done(&mut self) {
        match self.stage {
            Stage::In if self.at < self.len => self.ep0_send(),
            Stage::Status => {
                if let Some(a) = self.new_addr.take() {
                    w8(3, a);
                }
                self.stage = Stage::Idle;
                w8(tx_ctrl(0), NAK);
            }
            _ => w8(tx_ctrl(0), r8(tx_ctrl(0)) & TOG | NAK),
        }
    }

    fn ep0_out(&mut self) {
        if self.stage == Stage::LineCoding {
            let b = self.ep0();
            self.line.copy_from_slice(&b[..7]);
            self.status();
        } else {
            self.stage = Stage::Idle; // status stage of a control read
        }
        w8(rx_ctrl(0), TOG);
    }
}
