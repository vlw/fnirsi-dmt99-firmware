//! DMT-99 custom firmware: boots from the stock bootloader, drives the LCD, keys, backlight,
//! buzzer, battery ADC and power latch, and runs the shared `ui` app.
#![no_std]
#![no_main]

mod early;
mod early_font;
mod hw;
mod link;
mod timing;
mod trace;
mod usb;
mod wire;

use core::fmt::Write;
use hw::*;
use link::Link;
use ui::app::{App, Inputs, Settings, Sound};
use ui::meter::{Frame, Stream};
use ui::app::{battery_percent, CAROUSEL_ROWS, READING_ROWS, STATUS_ROWS};
use wire::{Ask, Status, Wire};

core::arch::global_asm!(
    r#"
    .section .text.header, "ax"
    .option push
    .option norvc
    .globl _start
_start:
    j reset
    .rept 12
    .word 0x00000013
    .endr
    .word 0x00100073
    .word _start            # vector table slot 0 sits at 0x6438, as in the stock image
reset:
    .option norelax         # keeps the .balign below honest (relaxation would shrink code after it)
    la gp, __global_pointer$
    la sp, _stack_top
    csrci mstatus, 8        # the bootloader may leave interrupts set up: mask and clear them
    li t0, -1
    li t1, 0xE000E180
    sw t0, 0(t1)
    sw t0, 4(t1)
    sw t0, 8(t1)
    sw t0, 12(t1)
    li t1, 0xE000E280
    sw t0, 0(t1)
    sw t0, 4(t1)
    sw t0, 8(t1)
    sw t0, 12(t1)
    li t1, 0xE000F000
    sw zero, 0(t1)
    csrw 0x804, zero        # INTSYSCR, as stock
    li t0, 0x1f
    csrw 0xbc0, t0          # CORECFGR, as stock
    la t0, trap
    csrw mtvec, t0
    la a0, _sidata
    la a1, _sdata
    la a2, _edata
1:  bgeu a1, a2, 2f
    lw t0, 0(a0)
    sw t0, 0(a1)
    addi a0, a0, 4
    addi a1, a1, 4
    j 1b
2:  la a0, _sbss
    la a1, _ebss
3:  bgeu a0, a1, 4f
    sw zero, 0(a0)
    addi a0, a0, 4
    j 3b
4:  call boot_check
    call main
    .balign 4
trap:
    csrr a0, mcause
    csrr a1, mepc
    la sp, _stack_top
    j trapped
    .option pop
"#
);

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut t = ui::Txt::<120>::new();
    if let Some(l) = info.location() {
        let _ = write!(t, "{}:{}", l.file(), l.line());
    }
    early::screen(&early::FAULT, t.as_str().as_bytes())
}

static mut STRIP: [u16; ui::STRIP_PIXELS] = [0; ui::STRIP_PIXELS];
static mut PANEL: ui::Panel = ui::Panel::new();

/// Backlight PWM compare per brightness level 1..=5 (PWM2: lower compare = brighter, 100 = off).
const BACKLIGHT: [u32; 5] = [88, 72, 52, 28, 0];

/// After a mode command the buzzer is held until the chip confirms the mode, then this much longer
/// (10 ms ticks) to cover the end of its beep.
const MASK_TAIL_TICKS: u32 = 25;
/// Upper bound of one masking stretch, should the chip never answer.
const MASK_MAX_TICKS: u32 = 300;

const EMPTY: &str = "\n БАТАРЕЯ СЕЛА.\n ПРИБОР ВЫКЛЮЧАЕТСЯ.\n\n\n THE BATTERY IS EMPTY.\n SWITCHING OFF.";

/// Drive the buzzer to `want` if it is not already there.
fn apply_sound(cur: &mut Sound, want: Sound, duty: u32) {
    if *cur == want {
        return;
    }
    trace::add(match want { Sound::Free => b'F', Sound::Mask => b'M', Sound::Tone { .. } => b'O' }, 0);
    match want {
        Sound::Free => buzzer::off(),
        Sound::Mask => buzzer::hold(),
        Sound::Tone { hz } => buzzer::tone(hz, duty),
    }
    *cur = want;
}

#[inline(never)]
fn redraw_rows(app: &App, inp: &Inputs, rows: (i32, i32)) {
    // SAFETY: single-threaded, no interrupts; STRIP and PANEL are only used here.
    let (strip, panel) = unsafe { (&mut *core::ptr::addr_of_mut!(STRIP), &mut *core::ptr::addr_of_mut!(PANEL)) };
    panel.render(strip, rows, app.renderer(inp), lcd::push);
}

fn read_inputs() -> Inputs {
    Inputs { battery_mv: battery::millivolts(), charging: battery::charging() }
}

fn apply_backlight(app: &App) {
    backlight::set(if app.silent() { 100 } else { BACKLIGHT[app.s.brightness as usize - 1] });
}

/// Finish the recording, save settings, play the power-off beep if enabled, cut power.
fn shutdown(app: &mut App) -> ! {
    app.log.stop();
    app.log.flush(&mut log_flash::Log);
    settings_flash::save(&app.s.to_bytes());
    if app.s.off_beep && !app.silent() {
        buzzer::on(app.s.beep_duty());
        delay_ms(500);
        buzzer::off();
    }
    power::off()
}

#[no_mangle]
extern "C" fn main() -> ! {
    let settings = settings_flash::load().and_then(|b| Settings::from_bytes(&b)).unwrap_or_default();
    // clocks, power latch and buzzer mask are already set up by early::boot_check
    keys::init();
    lcd::init();
    battery::init();
    meter_uart::init();
    module_uart::init();
    timer::init();
    if !settings.quiet_switch {
        buzzer::off();
    }

    let mut app = App::new(settings);
    let mut inp = read_inputs();
    app.log.attach(&log_flash::Log);
    app.set_cable(inp.charging);
    let mut link = Link::new();
    let mut wire = Wire::new();
    redraw_rows(&app, &inp, (0, ui::H));
    apply_backlight(&app);
    let mut dark = false; // the panel sleeps, in quiet mode
    watchdog::start();

    let mut stream = Stream::default();
    let mut last = timer::now();
    let mut battery_at = last;
    let mut frame_at = last; // the measurement chip's last display frame
    let mut unplugged: u32 = 0;
    let mut idle: u32 = 0;
    let mut was_menu = false;
    let mut save = false;
    // from the PC: a key to press, whether it waits for the state, whether everything must be drawn again
    let mut remote = None;
    let mut told = true;
    let mut redraw = false;
    // chip-beep masking: runs from power-on until the first mode is confirmed, then after each command
    let mut sound = if settings.quiet_switch { Sound::Mask } else { Sound::Free };
    let mut tail: u32 = if settings.quiet_switch { MASK_TAIL_TICKS } else { 0 };
    let mut masked_for: u32 = 0;
    trace::add(if settings.quiet_switch { b'M' } else { b'F' }, inp.charging as u8);
    loop {
        // Drawing and UART transmission count towards the 10 ms polling interval.
        let mut now = timer::now();
        while now == last {
            link.poll(app.log.used() as u32 * ui::log::PAGE as u32 * 4);
            now = timer::now();
        }
        watchdog::feed();
        let elapsed = now.wrapping_sub(last);
        last = now;
        idle = idle.saturating_add(elapsed);
        let mut reading = false;
        let mut status = false;
        let mut dirty = app.tick(now) | core::mem::take(&mut redraw);
        if app.take_wipe() {
            log_flash::erase();
            app.log.attach(&log_flash::Log);
            meter_uart::drain(|_| {}); // garbled by the slower bus clock
            stream = Stream::default();
            dirty = true;
        }
        // the cable: stop measuring at once, start again when it has been out for 0.3 s
        let plugged = battery::charging();
        unplugged = if plugged { 0 } else { unplugged.saturating_add(elapsed) };
        if (plugged || unplugged >= 30) && app.set_cable(plugged) {
            inp = read_inputs();
            dirty = true;
            trace::add(b'U', plugged as u8);
        }
        if plugged || app.log.recording() || wire.talked() {
            idle = 0;
        }
        keys::set_instant(app.in_game());
        let mut pressed = keys::poll(elapsed.min(u16::MAX as u32) as u16);
        if pressed.is_some() && app.wake() {
            // in quiet mode a key only brings the screen back, the power key too
            pressed = None;
            keys::swallow();
            idle = 0;
        }
        match pressed.or_else(|| remote.take().map(keys::Event::Key)) {
            Some(keys::Event::Power) => shutdown(&mut app),
            Some(keys::Event::Key(k)) => {
                idle = 0;
                let before = app.s.brightness;
                dirty |= app.key(k);
                if app.s.brightness != before {
                    apply_backlight(&app);
                }
            }
            None => {}
        }
        if was_menu && !app.in_menu() {
            save = true; // leaving the menu commits the settings
        }
        was_menu = app.in_menu();
        let mut mask_elapsed = elapsed;
        if let Some(cmd) = app.take_command() {
            if app.s.quiet_switch || app.silent() {
                apply_sound(&mut sound, Sound::Mask, 0); // the chip beeps on every mode command
                tail = MASK_TAIL_TICKS;
                masked_for = 0;
                mask_elapsed = 0;
            }
            trace::add(b'C', cmd[3]);
            meter_uart::send(&cmd);
        }
        let mut quiet = now.wrapping_sub(frame_at) >= 100;
        meter_uart::drain(|b| {
            wire.hear(b);
            if let Some(f) = stream.feed(b) {
                match f {
                    Frame::Display(r) => {
                        frame_at = now;
                        quiet = !app.awaiting_ack();
                        trace::add(b'D', !quiet as u8);
                        if quiet && !app.paused() {
                            link.reading(now, app.mode() as u8, ui::log::pack(&r));
                        }
                    }
                    Frame::Event(id) => trace::add(b'E', id),
                }
                let mode = app.mode();
                if app.on_frame(f) {
                    dirty |= mode != app.mode();
                    reading = true;
                }
            }
        });
        wire.tell();
        link.no_reading(now, app.mode() as u8);
        if quiet {
            // the next frame is more than 0.1 s away: time to write flash
            app.log.flush(&mut log_flash::Log);
            if core::mem::take(&mut save) {
                settings_flash::save(&app.s.to_bytes());
            }
        }
        // keep masking while the chip has not confirmed the mode, then for the tail
        if tail > 0 {
            masked_for += mask_elapsed;
            if !app.awaiting_ack() || masked_for >= MASK_MAX_TICKS {
                tail = tail.saturating_sub(mask_elapsed);
            }
        }
        let own = app.sound(now);
        let want = if tail > 0 && !matches!(own, Sound::Tone { .. }) { Sound::Mask } else { own };
        apply_sound(&mut sound, want, app.s.beep_duty());
        if now.wrapping_sub(battery_at) >= 200 {
            battery_at = now;
            let next = read_inputs();
            status |= !app.in_game() && (next.charging != inp.charging
                || battery_percent(next.battery_mv) != battery_percent(inp.battery_mv));
            inp = next;
            if app.battery_empty(&inp) {
                if app.wake() {
                    lcd::init();
                }
                lcd::fill(0);
                early::print(EMPTY.as_bytes(), &[]);
                apply_backlight(&app);
                buzzer::off();
                delay_ms(3000);
                shutdown(&mut app);
            }
        }
        let off_min = app.s.auto_off_minutes();
        if off_min != 0 && idle >= off_min * 60 * 100 {
            shutdown(&mut app);
        }
        let (all, bar) = app.log_changed();
        dirty |= all;
        status |= bar;
        if app.silent() != dark {
            dark = app.silent();
            if dark {
                apply_backlight(&app);
                lcd::sleep();
            } else {
                lcd::init();
                redraw_rows(&app, &inp, (0, ui::H));
                apply_backlight(&app);
            }
        } else if dark {
            if app.animating() {
                app.step_anim();
            }
        } else if dirty {
            redraw_rows(&app, &inp, (0, ui::H));
        } else {
            if status {
                redraw_rows(&app, &inp, STATUS_ROWS);
            }
            if reading {
                redraw_rows(&app, &inp, READING_ROWS);
            }
            if app.animating() {
                app.step_anim();
                redraw_rows(&app, &inp, CAROUSEL_ROWS);
            }
        }
        link.set(app.cable()); // after drawing: it takes a moment
        if !told && remote.is_none() {
            wire.state(app.state(), inp.battery_mv);
            told = true;
        }
        let ask = wire.poll(|| {
            if app.log.recording() || app.log.used() as u32 * ui::log::PAGE as u32 * 4 > wire::FREE_FOR_RECORDINGS {
                Status::Recordings
            } else if battery::millivolts() < 3600 && !battery::charging() {
                Status::Battery
            } else {
                Status::Ok
            }
        });
        match ask {
            None => continue,
            Some(Ask::Update) => {
                app.log.flush(&mut log_flash::Log);
                settings_flash::save(&app.s.to_bytes());
                link.set(false);
                apply_sound(&mut sound, Sound::Mask, 0);
                if app.wake() {
                    lcd::init();
                }
                apply_backlight(&app);
                wire.update();
            }
            Some(Ask::State) => {}
            Some(Ask::Key(k)) => remote = Some(k),
            Some(Ask::Mode(m)) => app.select(m),
            Some(Ask::Settings(s)) => {
                app.set_settings(s);
                apply_backlight(&app);
                save = true;
            }
            Some(Ask::Silent(on)) => app.set_silent(on),
        }
        told = false;
        redraw = !matches!(ask, Some(Ask::State));
        if redraw {
            idle = 0;
        }
    }
}
