//! Runs before the rest of the firmware. The stock bootloader can write whole 4 KB blocks of an image
//! as garbage without noticing, so the image carries a CRC32 of itself. Everything needed to check it
//! and to say so on screen is linked into the first block (`.text.early`): no other code or constants
//! may be used here, which also rules out slices indexing, formatting and array literals.
use crate::hw::{backlight, buzzer, clock, delay_ms, flash, keys, lcd, power, rd, watchdog};
use crate::early_font::{LATIN, ROWS};
use core::ptr::addr_of;

extern "C" {
    /// first word after the image: its CRC32, appended by tools/seal.py
    static _image_end: u32;
    /// `install`, as it lies in the flash
    static _install: u32;
    static _install_end: u32;
}
const IMAGE: u32 = 0x6400;

/// A new image received over Bluetooth (wire.rs) waits here, in the upper part of the flash that recordings use.
pub const STAGE: u32 = 0x0804_D000;
/// The sector after it says how far things went: BEGUN, size of the image, READY.
pub const STAGE_STATE: u32 = 0x0807_7000;
pub const BEGUN: u32 = 0x4E55_4742;
pub const READY: u32 = 0x5944_4552;
/// The space between the bootloader and the settings the stock firmware leaves for an image.
pub const MAX_IMAGE: u32 = 0x3_0000 - IMAGE;
const _: () = assert!(STAGE + MAX_IMAGE <= STAGE_STATE);
/// `install` runs here, above everything the firmware uses.
const RAM_CODE: u32 = 0x2000_8000;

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
    // firmware before 1.3.1-r6 kept recordings here too: only the mark itself means an update
    if rd(STAGE_STATE) == BEGUN {
        finish_update(false); // the power went while an update was being received or installed
    }
    if !image_ok() {
        screen(&DAMAGED, &[]);
    }
}

#[inline(never)]
#[link_section = ".text.early.code"]
fn image_ok() -> bool {
    sealed(IMAGE, addr_of!(_image_end) as u32)
}

/// Is the word at `end` the CRC32 of everything from `a` to it?
#[inline(never)]
#[link_section = ".text.early.code"]
fn sealed(mut a: u32, end: u32) -> bool {
    let table = addr_of!(NIBBLES) as *const u32;
    let mut c = !0u32;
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

/// Is a whole image waiting? Its size, or 0.
#[link_section = ".text.update"]
pub fn staged() -> u32 {
    let size = rd(STAGE_STATE + 4);
    let sane = size % 4 == 0 && size >= 0x1000 && size <= MAX_IMAGE;
    if sane && rd(STAGE) & 0xFFFF == 0x006F && rd(STAGE + 0x38) == IMAGE && sealed(STAGE, STAGE + size - 4) { size } else { 0 }
}

/// Install the image that waits, if it is whole, clean its place and start the firmware afresh. No reset in between: on
/// the battery the meter would switch off, as nothing would hold PC1. At power-on (`fresh` false) a whole firmware stays:
/// either it is the new one already or it came through BOOT; a torn one is finished the slow way, sure to work.
#[inline(never)]
#[link_section = ".text.update"]
pub fn finish_update(fresh: bool) -> ! {
    let size = if rd(STAGE_STATE + 8) == READY && (fresh || !image_ok()) { staged() } else { 0 };
    let (mut from, end, mut to) = (addr_of!(_install) as u32, addr_of!(_install_end) as u32, RAM_CODE);
    // SAFETY: copies a position-independent function into unused RAM and calls it there.
    unsafe {
        while from < end {
            (to as *mut u32).write_volatile(rd(from));
            (from, to) = (from + 4, to + 4);
        }
        core::arch::asm!("fence.i");
        core::mem::transmute::<usize, extern "C" fn(u32, bool) -> !>(RAM_CODE as usize)(size, fresh)
    }
}

/// Runs from RAM and calls nothing. The last pages go first, the start-up and this very code last (or not at all if they
/// did not change). If the power goes, the next start carries on; if it goes in those last pages, only BOOT helps.
#[no_mangle]
#[link_section = ".text.update_ram"]
extern "C" fn install(size: u32, fast: bool) -> ! {
    use flash::PAGE;
    // A page goes through RAM: reading the upper flash while a page is being loaded hangs the chip (r6 and r7 did).
    let mut page = core::mem::MaybeUninit::<[u32; (PAGE / 4) as usize]>::uninit();
    let page = page.as_mut_ptr() as *mut u32;
    let mut at = (size + PAGE - 1) & !(PAGE - 1);
    while at != 0 {
        at -= PAGE;
        let to = 0x0800_0000 + IMAGE + at;
        let mut tries = 3;
        let mut same = true;
        let mut i = 0;
        while i < PAGE {
            let w = if at + i < size { rd(STAGE + at + i) } else { flash::BLANK };
            // SAFETY: `i` stays below PAGE, here and in `word`, which is used after the whole page is filled.
            unsafe { page.byte_add(i as usize).write_volatile(w) };
            same &= rd(to + i) == w;
            i += 4;
        }
        let word = |i: u32| unsafe { page.byte_add(i as usize).read_volatile() };
        while !same && tries != 0 {
            watchdog::feed();
            same = flash::write_page(to, word, fast && tries == 3);
            tries -= 1;
        }
    }
    // recordings expect their flash blank; the state goes last
    let mut a = STAGE;
    while a <= STAGE_STATE {
        let mut i = 0;
        while i < 0x1000 && rd(a + i) == flash::BLANK {
            i += 4;
        }
        if i < 0x1000 {
            flash::unlocked(|| flash::erase_sector(a));
        }
        watchdog::feed();
        a += 0x1000;
    }
    // SAFETY: the start of the firmware, where the bootloader jumps too.
    unsafe { core::arch::asm!("fence.i", "jr {}", in(reg) IMAGE, options(noreturn)) }
}

/// Show `text`, then `note`, until the power key is pressed or five minutes pass; then switch off.
#[inline(never)]
#[link_section = ".text.early.code"]
pub fn screen(text: &[u8], note: &[u8]) -> ! {
    buzzer::off();
    keys::init();
    lcd::init();
    print(text, note);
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

#[inline(never)]
#[link_section = ".text.early.code"]
pub fn print(text: &[u8], note: &[u8]) {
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
