//! Runs before the rest of the firmware. The stock bootloader can write whole 4 KB blocks of an image
//! as garbage without noticing, so the image carries a CRC32 of itself. Everything needed to check it
//! and to say so on screen is linked into the first block (`.text.early`): no other code or constants
//! may be used here, which also rules out slices indexing, formatting and array literals.
use crate::hw::{backlight, buzzer, clock, delay_ms, keys, lcd, power};
use crate::early_font::{LATIN, ROWS};
use core::ptr::addr_of;

extern "C" {
    /// first word after the image: its CRC32, appended by tools/seal.py
    static _image_end: u32;
}
const IMAGE: u32 = 0x6400;

#[link_section = ".text.early.data"]
static FONT: [u8; (LATIN + 32) * ROWS] = crate::early_font::FONT;
/// CRC32 (reflected, as zlib) for four bits at a time
#[link_section = ".text.early.data"]
static NIBBLES: [u32; 16] = {
    let mut t = [0u32; 16];
    let mut i = 0;
    while i < 16 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 4 {
            c = if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

const fn bytes<const N: usize>(s: &str) -> [u8; N] {
    let mut b = [0; N];
    let mut i = 0;
    while i < N {
        b[i] = s.as_bytes()[i];
        i += 1;
    }
    b
}
macro_rules! text {
    ($name:ident, $t:expr) => {
        #[link_section = ".text.early.data"]
        pub static $name: [u8; $t.len()] = bytes($t);
    };
}
// at most 40 characters a line, 15 lines; capitals only
text!(DAMAGED, "\n ПРОШИВКА ЗАПИСАЛАСЬ С ОШИБКОЙ.\n СКОПИРУЙТЕ ЕЕ НА ДИСК BOOT ЕЩЕ РАЗ,\n ПЕРЕД НАЖАТИЕМ AUTO ВЫНЬТЕ КАБЕЛЬ.\n\n\n FIRMWARE WRITTEN WITH ERRORS.\n COPY IT TO THE BOOT DISK AGAIN,\n UNPLUG THE CABLE BEFORE AUTO.\n\n\n POWER KEY: OFF");
text!(FAULT, "\n СБОЙ ПРОШИВКИ / FIRMWARE FAULT\n POWER KEY: OFF\n\n ");

/// Called by the start-up code before `main`: clocks and power latch, then the image check.
#[no_mangle]
#[link_section = ".text.early.code"]
extern "C" fn boot_check() {
    buzzer::hold(); // the measurement chip beeps as it powers up: mask it before anything slow
    clock::init();
    power::hold();
    if !image_ok() {
        screen(&DAMAGED, &[]);
    }
}

#[inline(never)]
#[link_section = ".text.early.code"]
fn image_ok() -> bool {
    let end = addr_of!(_image_end) as u32;
    let table = addr_of!(NIBBLES) as *const u32;
    let (mut c, mut a) = (!0u32, IMAGE);
    // SAFETY: reads our own flash; the table index is four bits.
    unsafe {
        while a < end {
            c ^= (a as *const u32).read_volatile();
            for _ in 0..8 {
                c = c >> 4 ^ table.add((c & 15) as usize).read_volatile();
            }
            a += 4;
        }
        !c == (end as *const u32).read_volatile()
    }
}

/// Show `text`, then `note`, until the power key is pressed or five minutes pass; then switch off.
#[inline(never)]
#[link_section = ".text.early.code"]
pub fn screen(text: &[u8], note: &[u8]) -> ! {
    buzzer::off();
    keys::init();
    lcd::init();
    let (mut x, mut y) = (0, 0);
    let mut high = false;
    for &b in text.iter().chain(note) {
        // UTF-8: А..Я are D0 90 ..= D0 AF
        let glyph = match b {
            b'\n' => {
                (x, y) = (0, y + 16);
                continue;
            }
            0xD0 => {
                high = true;
                continue;
            }
            b' ' => {
                x += 8;
                continue;
            }
            0x90..=0xAF if high => b as usize - 0x90 + LATIN,
            b'a'..=b'z' => b as usize - (0x20 + b',' as usize),
            b','..=b'Z' => (b - b',') as usize,
            _ => (b'?' - b',') as usize,
        };
        high = false;
        if x < 320 && y < 240 {
            // SAFETY: `glyph` is below LATIN + 32, the number of glyphs.
            lcd::glyph(x, y, unsafe { (addr_of!(FONT) as *const u8).add(glyph * ROWS) }, ROWS as u32);
        }
        x += 8;
    }
    backlight::set(28);
    let mut released = false;
    for _ in 0..3000 {
        delay_ms(100);
        let down = keys::power_down();
        released |= !down;
        if released && down {
            break;
        }
    }
    power::off()
}

/// An exception: show its cause and address.
#[no_mangle]
#[link_section = ".text.early.code"]
extern "C" fn trapped(cause: u32, pc: u32) -> ! {
    static mut BEFORE: bool = false;
    // SAFETY: single-threaded.
    unsafe {
        if addr_of!(BEFORE).read_volatile() {
            power::off() // the message itself failed
        }
        core::ptr::addr_of_mut!(BEFORE).write_volatile(true);
    }
    let mut note = core::mem::MaybeUninit::<[u8; 20]>::uninit();
    let p = note.as_mut_ptr() as *mut u8;
    let mut n = 0;
    for v in [cause, pc] {
        for i in 0..8 {
            let d = (v >> (28 - 4 * i) & 15) as u8;
            // SAFETY: 18 of 20 bytes are written.
            unsafe { p.add(n).write_volatile(if d < 10 { b'0' + d } else { b'A' + d - 10 }) };
            n += 1;
        }
        unsafe { p.add(n).write_volatile(b' ') };
        n += 1;
    }
    screen(&FAULT, unsafe { core::slice::from_raw_parts(p, n) })
}
