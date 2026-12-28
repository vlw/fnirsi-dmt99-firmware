//! The app: screens, navigation and drawing. Hardware state comes in through `Inputs` and
//! measurement frames; what the hardware must do (send a chip command, save settings, apply
//! backlight/volume) is read back from `App`.
use crate::font_data::*;
use crate::games::{self, Game};
use crate::log::{Recorder, State, STEPS};
use crate::meter::{group_of, Frame, Mode, Reading, GROUP_DOWN, MODES};
use crate::{rgb, Canvas, Txt, BATT, BODY, HUGE, LARGE, SMALL, TITLE, W};
use core::fmt::Write;

// Material 3 dark scheme, blue seed. Greys keep R/B on multiples of 8 and G of 4 so RGB565 stays neutral.
pub const BG: u16 = rgb(0x10, 0x10, 0x18);
pub const SURFACE: u16 = rgb(0x20, 0x20, 0x28);
pub const SURFACE_HI: u16 = rgb(0x38, 0x38, 0x40);
pub const ON_SURFACE: u16 = rgb(0xE3, 0xE2, 0xE6);
pub const ON_SURFACE_VAR: u16 = rgb(0xA9, 0xAC, 0xB6);
pub const PRIMARY: u16 = rgb(0xA8, 0xC7, 0xFA);
pub const ON_PRIMARY: u16 = rgb(0x06, 0x2E, 0x6F);
pub const PRIMARY_CONT: u16 = rgb(0x26, 0x3D, 0x66);
pub const ON_PRIMARY_CONT: u16 = rgb(0xD3, 0xE3, 0xFD);
pub const TERTIARY_CONT: u16 = rgb(0x5A, 0x3F, 0x20);
pub const ON_TERTIARY_CONT: u16 = rgb(0xFF, 0xDC, 0xB8);
pub const GREEN: u16 = rgb(0x5B, 0xD1, 0x7A);
pub const RED: u16 = rgb(0xFF, 0x6E, 0x62);
const BATT_EMPTY: u16 = rgb(0x78, 0x78, 0x80);

/// Firmware version, taken from ui/Cargo.toml (the release workflow checks the git tag against it).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AUTHOR: &str = "Vladimir Bely";
pub const REPO: &str = "github.com/vlw";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    /// Up held: REL on the measure screen
    UpLong,
    Down,
    Left,
    /// Left held: DC/AC of the current range
    LeftLong,
    Right,
    /// Right held: DC/AC of the voltage range
    RightLong,
    Ok,
    /// OK held: settings / back
    Back,
}

/// The keys by their number in the module's protocol.
pub const KEYS: [Key; 9] =
    [Key::Up, Key::UpLong, Key::Down, Key::Left, Key::LeftLong, Key::Right, Key::RightLong, Key::Ok, Key::Back];

#[derive(Clone, Copy, Default)]
pub struct Inputs {
    pub battery_mv: u32,
    pub charging: bool,
}

/// User settings; persisted by the device as `to_bytes()`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    /// 1..=5
    pub brightness: u8,
    /// index into AUTO_OFF_MIN
    pub auto_off: u8,
    /// UI language: false = Russian, true = English
    pub english: bool,
    pub off_beep: bool,
    /// 1..=4
    pub volume: u8,
    pub fahrenheit: bool,
    /// index into MODES
    pub mode: u8,
    /// mask the measurement chip's beep on every mode change and at power-on
    pub quiet_switch: bool,
    /// start in the last used mode instead of AUTO
    pub remember_mode: bool,
    /// mute the chip in NCV and play our own beeps by field level
    pub own_ncv: bool,
    /// mute the chip in continuity mode and play our own tone (adds the frame latency, ~170 ms)
    pub own_continuity: bool,
    /// the bar under the reading that shows how much of the range is used
    pub range_bar: bool,
    /// pause the modes for live circuits while the cable is in
    pub usb_guard: bool,
    /// recording interval, index into log::STEPS
    pub log_step: u8,
}

pub const AUTO_OFF_MIN: [u32; 4] = [0, 5, 15, 30];
const VOLUME_DUTY: [u32; 4] = [6, 20, 60, 191]; // of 384; 191 = stock loudness
const FORMAT: u8 = 3;

impl Default for Settings {
    fn default() -> Self {
        Self {
            brightness: 4,
            auto_off: 2,
            english: false,
            off_beep: false,
            volume: 3,
            fahrenheit: false,
            mode: 0,
            quiet_switch: true,
            remember_mode: true,
            own_ncv: false,
            own_continuity: false,
            range_bar: true,
            usb_guard: true,
            log_step: 0,
        }
    }
}

impl Settings {
    pub fn to_bytes(&self) -> [u8; 8] {
        let flags = self.english as u8
            | (self.off_beep as u8) << 1
            | (self.fahrenheit as u8) << 2
            | (self.quiet_switch as u8) << 3
            | (self.remember_mode as u8) << 4
            | (self.own_ncv as u8) << 5
            | (self.own_continuity as u8) << 6
            | (!self.range_bar as u8) << 7; // inverted: settings saved before this bit existed keep the bar
        [FORMAT, self.brightness, self.auto_off, self.volume, self.mode, flags, self.log_step, !self.usb_guard as u8]
    }
    pub fn from_bytes(b: &[u8; 8]) -> Option<Self> {
        let f = |bit: u8| b[5] >> bit & 1 != 0;
        let s = Self {
            brightness: b[1],
            auto_off: b[2],
            volume: b[3],
            mode: b[4],
            english: f(0),
            off_beep: f(1),
            fahrenheit: f(2),
            quiet_switch: f(3),
            remember_mode: f(4),
            own_ncv: f(5),
            own_continuity: f(6),
            range_bar: !f(7),
            usb_guard: b[7] & 1 == 0, // 0 in settings saved before this one existed
            log_step: b[6], // 0 in settings saved before recording existed
        };
        let ok = b[0] == FORMAT
            && (1..=5).contains(&s.brightness)
            && (s.auto_off as usize) < AUTO_OFF_MIN.len()
            && (1..=4).contains(&s.volume)
            && (s.mode as usize) < MODES.len()
            && (s.log_step as usize) < STEPS.len();
        ok.then_some(s)
    }
    pub fn auto_off_minutes(&self) -> u32 {
        AUTO_OFF_MIN[self.auto_off as usize]
    }
    /// Buzzer PWM compare for the chosen volume.
    pub fn beep_duty(&self) -> u32 {
        VOLUME_DUTY[self.volume as usize - 1]
    }
}

/// What the buzzer should do right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sound {
    /// leave it to the measurement chip
    Free,
    /// hold it on so the chip cannot sound
    Mask,
    /// our tone over the masked chip
    Tone { hz: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Measure,
    Menu,
    /// list of games
    Games,
    /// difficulty for the selected game
    Level,
    Play,
    /// recording: start / stop, interval, room left, erase
    Log,
}

const ITEMS: u8 = 16;
const LABEL_X: i32 = 58;

/// The control on the right of a menu row.
enum Control {
    Switch(bool),
    Slider(u8, u8),
    Text(Txt<16>),
}

impl Control {
    /// Width it takes at the right edge of the row.
    #[cfg(test)]
    fn width(&self) -> i32 {
        match self {
            Control::Switch(_) => 52,
            Control::Slider(..) => 96,
            Control::Text(v) => BODY.width(v.as_str()),
        }
    }
}
const VISIBLE: u8 = 4;

/// Physical quantity and multiplier relative to its smallest supported unit.
fn scale(unit: u8) -> (u8, i64) {
    match unit {
        6 => (7, 1000), // V -> mV
        8..=10 => (8, 1000_i64.pow((unit - 8) as u32)),
        11..=13 => (11, 1000_i64.pow((unit - 11) as u32)),
        15..=17 => (15, 1000_i64.pow((unit - 15) as u32)),
        18..=20 => (18, 1000_i64.pow((unit - 18) as u32)),
        _ => (unit, 1),
    }
}

/// Subtract before rounding. Use the larger unit and the current range's precision
/// where possible, keeping up to three fractional digits when scaling up.
fn difference((m, d, u): (i32, i32, u8), (base, div, unit): (i32, i32, u8)) -> (i32, i32, u8) {
    let (_, a) = scale(u);
    let (_, b) = scale(unit);
    let (out, mut precision) = if b > a { (unit, 1000) } else { (u, d) };
    // Thousandths of the smallest unit fit in i64 even for MHz and megohms.
    let delta = m as i64 * a * (1000 / d as i64) - base as i64 * b * (1000 / div as i64);
    // A reference from a much higher range must still fit the display.
    while precision > 1 && delta.abs() >= 10_000 * a.max(b) * (1000 / precision as i64) {
        precision /= 10;
    }
    let step = a.max(b) * (1000 / precision as i64);
    let rounded = (delta + delta.signum() * (step / 2)) / step;
    (rounded as i32, precision, out)
}

/// Volts, AC or DC, from which a paused mode warns.
const DANGER: i32 = 30;

/// The live wire mode has found one.
fn live_wire(r: Reading) -> bool {
    r.symbols[0] != 14 && !r.is_blank()
}

/// Shorted probes in continuity: the chip shows a small number of volts.
fn shorted(r: Reading) -> bool {
    r.number().is_some_and(|(m, d)| m.abs() * 1000 < 50 * d)
}

struct Value {
    text: Txt<16>,
    layout: Option<Digits>,
}

struct Digits {
    negative: bool,
    unit: &'static str,
    x: i32,
    y: i32,
}

pub struct App {
    screen: Screen,
    sel: u8,
    top: u8,
    pub s: Settings,
    reading: Option<Reading>,
    live: Option<Reading>, // sound follows the chip even during HOLD
    hold: bool,
    /// REL reference: (mantissa, divisor, unit)
    rel: Option<(i32, i32, u8)>,
    /// `ac_dc` of the REL reference
    rel_ac: u8,
    command: Option<[u8; 10]>,
    /// highlight slide in the mode strip: steps left and the slot it starts from
    anim: u8,
    anim_from: usize,
    /// voltage / current variant to return to when the key comes back to its group
    last_v: Mode,
    last_i: Mode,
    /// mode command not yet confirmed by the chip, and the retries it has had
    awaiting: Option<u8>,
    retries: u8,
    /// "О прошивке" dialog is open
    about: bool,
    /// the running game, the selected row of the games list, best results this session
    game: Option<Game>,
    game_sel: u8,
    /// difficulty row on the Level screen, and the last level picked per game
    level_sel: u8,
    levels: [u8; games::COUNT],
    best: [[Option<u32>; games::LEVELS]; games::COUNT],
    /// current time in 10 ms ticks, from `tick`
    now: u32,
    /// reset confirmation dialog: Some(selected button), 0 = Отмена, 1 = Да
    confirm: Option<u8>,
    unacked_frames: u8,
    pub log: Recorder,
    log_sel: u8,
    /// when `live` arrived
    live_at: u32,
    /// recorded seconds shown on screen
    shown_second: Option<u32>,
    /// erasing the recordings was confirmed: the device does it after the next redraw
    wipe: bool,
    /// the cable is in: only modes for parts without power measure, unless the user has switched that off
    cable: bool,
    /// a paused mode sees a dangerous voltage on the probes
    danger: bool,
    /// quiet mode, see `set_silent`; never saved
    silent: bool,
    /// the chip has just confirmed a mode: its next reading is made up, 0 °C in a room of 20
    settling: bool,
    /// 10 ms ticks since the chip said anything, and whether the card says that it is silent
    unheard: u32,
    lost: bool,
    /// empty battery measurements in a row
    empty: u8,
}

/// 10 ms ticks without a word from the measurement chip after which its last reading is taken off the screen.
const LOST: u32 = 300;
/// Empty battery measurements in a row, one every 2 s, after which the meter switches off.
const EMPTY: u8 = 5;

/// 10 ms ticks after which a reading is too old to be recorded: the chip sends five a second.
const STALE: u32 = 100;

/// Display frames to wait for the chip's mode event before resending (it may still be booting).
const ACK_FRAMES: u8 = 3;
const MAX_RETRIES: u8 = 3;

const ANIM_STEPS: u8 = 6;
/// What still works with the cable in, under the notice of a paused mode.
const CABLE_HINT: [(&str, &str); 2] = [
    ("Вниз: температура, NCV", "Down: temperature, NCV"),
    ("Вправо: сопротивление, ёмкость", "Right: resistance, capacitance"),
];
/// Screen rows the mode strip occupies (redrawn alone while it animates).
pub const CAROUSEL_ROWS: (i32, i32) = (188, 240);

pub const READING_ROWS: (i32, i32) = (36, 184);
pub const STATUS_ROWS: (i32, i32) = (0, 36);

/// Battery charge in percent; stock firmware's linear model, 3.40 V = 0 %, 4.00 V = 100 %.
pub fn battery_percent(mv: u32) -> u32 {
    (mv.saturating_sub(3400) / 6).min(100)
}

impl App {
    pub fn new(mut s: Settings) -> Self {
        if !s.remember_mode {
            s.mode = 0; // AUTO
        }
        let mode = MODES[s.mode as usize];
        Self {
            screen: Screen::Measure,
            sel: 0,
            top: 0,
            s,
            reading: None,
            live: None,
            hold: false,
            rel: None,
            command: Some(mode.command()),
            anim: 0,
            anim_from: 0,
            last_v: if mode == Mode::AcV { Mode::AcV } else { Mode::DcV },
            last_i: if matches!(mode, Mode::AcMa | Mode::DcA | Mode::AcA) { mode } else { Mode::DcMa },
            awaiting: Some(mode as u8),
            retries: 0,
            about: false,
            game: None,
            game_sel: 0,
            level_sel: 1,
            levels: [1; games::COUNT],
            best: [[None; games::LEVELS]; games::COUNT],
            now: 0,
            confirm: None,
            unacked_frames: 0,
            log: Recorder::new(),
            log_sel: 0,
            live_at: 0,
            shown_second: None,
            wipe: false,
            cable: false,
            danger: false,
            rel_ac: 0,
            silent: false,
            settling: false,
            unheard: 0,
            lost: false,
            empty: 0,
        }
    }

    pub fn mode(&self) -> Mode {
        MODES[self.s.mode as usize]
    }

    /// A chip command the device must send now (mode selection).
    pub fn take_command(&mut self) -> Option<[u8; 10]> {
        self.command.take()
    }

    /// Advance time to `t` (10 ms ticks); returns true if the screen must be redrawn.
    pub fn tick(&mut self, t: u32) -> bool {
        // a long pass of the main loop, erasing the recordings, is not the chip's silence
        self.unheard = self.unheard.saturating_add(t.wrapping_sub(self.now).min(20));
        self.now = t;
        let lost = !self.lost && self.unheard >= LOST;
        if lost {
            self.lost = true;
            self.live = None;
            if !self.hold {
                self.reading = None;
            }
        }
        let fresh = t.wrapping_sub(self.live_at) < STALE;
        let r = self.live.filter(|r| fresh && (!r.is_blank() || self.mode() == Mode::Ncv));
        self.log.sample(t, self.mode(), r.as_ref());
        let dirty = match (self.screen, &mut self.game) {
            (Screen::Play, Some(g)) => g.tick(t),
            _ => false,
        };
        self.collect_result();
        dirty || lost && self.screen == Screen::Measure
    }

    /// The cable was plugged in or pulled out; returns true if the screen must be redrawn.
    /// The probes stay connected to the measurement chip either way: a paused mode only hides readings.
    pub fn set_cable(&mut self, on: bool) -> bool {
        if on == self.cable {
            return false;
        }
        let was_paused = self.paused();
        self.cable = on;
        self.danger = false;
        self.close();
        if on {
            self.silent = false; // the screen warns about the probes
            self.log.stop();
        } else if was_paused {
            self.set_mode(self.mode()); // start over, as the stock firmware does
        }
        true
    }

    /// Back to the reading from wherever the user is.
    fn close(&mut self) {
        self.screen = Screen::Measure;
        self.game = None;
        self.about = false;
        self.confirm = None;
    }

    /// Straight to a mode, without going through the others. Refused with the cable in if the mode is for live circuits.
    pub fn select(&mut self, m: Mode) {
        if self.guarded() && !m.without_power() {
            return;
        }
        self.close();
        if m != self.mode() {
            self.set_mode(m);
        }
    }

    /// All settings at once; the mode has `select`, the interval of a running recording stays, and with the cable in the
    /// protection from it.
    pub fn set_settings(&mut self, s: Settings) {
        let log_step = if self.log.recording() { self.s.log_step } else { s.log_step };
        let usb_guard = if self.cable { self.s.usb_guard } else { s.usb_guard };
        self.s = Settings { mode: self.s.mode, log_step, usb_guard, ..s };
    }

    /// Quiet mode: the screen is off and nothing sounds, the PC shows the readings. A key of the meter, the cable or an empty
    /// battery ends it. Not while the cable pauses the mode: that warning has to stay on screen.
    pub fn set_silent(&mut self, on: bool) {
        if on {
            self.close();
            self.anim = 0;
        }
        self.silent = on && !self.paused();
    }

    pub fn silent(&self) -> bool {
        self.silent
    }

    /// Bring the screen back; false if it is on.
    pub fn wake(&mut self) -> bool {
        core::mem::take(&mut self.silent)
    }

    /// For every measurement of the battery, one in 2 s: is it time to switch off? As the stock firmware, below 1 %.
    /// Readings that no battery gives are a fault of the measurement.
    pub fn battery_empty(&mut self, inp: &Inputs) -> bool {
        let empty = !inp.charging && inp.battery_mv > 2500 && battery_percent(inp.battery_mv) == 0;
        self.empty = if empty { self.empty.saturating_add(1) } else { 0 };
        self.empty >= EMPTY
    }

    /// What is on screen, for the PC: screen, its selected row, dialog (1 about, 2 a question with "no" selected, 3 with
    /// "yes"), mode, flags (hold, REL, recording, cable, quiet mode), the settings.
    pub fn state(&self) -> [u8; 13] {
        let row = match self.screen {
            Screen::Measure => 0,
            Screen::Menu => self.sel,
            Screen::Games | Screen::Play => self.game_sel,
            Screen::Level => self.level_sel,
            Screen::Log => self.log_sel,
        };
        let dialog = if self.about { 1 } else { self.confirm.map_or(0, |b| 2 + b) };
        let flags = self.hold as u8 | (self.rel.is_some() as u8) << 1 | (self.log.recording() as u8) << 2 | (self.cable as u8) << 3 | (self.silent as u8) << 4;
        let mut b = [0; 13];
        b[..5].copy_from_slice(&[self.screen as u8, row, dialog, self.mode() as u8, flags]);
        b[5..].copy_from_slice(&self.s.to_bytes());
        b
    }

    pub fn cable(&self) -> bool {
        self.cable
    }

    /// The cable is in and the mode is one for live circuits: readings are ignored.
    pub fn paused(&self) -> bool {
        self.guarded() && !self.mode().without_power()
    }

    fn guarded(&self) -> bool {
        self.cable && self.s.usb_guard
    }

    /// The recording time or state on screen is out of date: (redraw everything, redraw the status bar).
    pub fn log_changed(&mut self) -> (bool, bool) {
        let now = self.log.recording().then(|| self.log.seconds(self.now));
        let changed = now != self.shown_second;
        let whole = self.shown_second.is_some() != now.is_some() || self.screen == Screen::Log;
        self.shown_second = now;
        (changed && whole && !self.in_game(), changed && !whole && !self.in_game())
    }

    /// The user confirmed erasing the recordings.
    pub fn take_wipe(&mut self) -> bool {
        core::mem::take(&mut self.wipe)
    }

    /// A game is on screen: arrows should act on press, without long-press variants.
    pub fn in_game(&self) -> bool {
        self.screen == Screen::Play
    }

    fn collect_result(&mut self) {
        if let Some(g) = &mut self.game {
            let (i, l) = (g.index(), g.level());
            if let Some(r) = g.take_result() {
                let better = match self.best[i][l] {
                    None => true,
                    Some(b) if games::lower_is_better(i) => r < b,
                    Some(b) => r > b,
                };
                if better && (r > 0 || games::lower_is_better(i)) {
                    self.best[i][l] = Some(r);
                }
            }
        }
    }

    /// A mode command is out and the chip has not confirmed it yet.
    pub fn awaiting_ack(&self) -> bool {
        self.awaiting.is_some()
    }

    /// Buzzer state for own NCV / continuity sounds at time `t10` (10 ms ticks).
    pub fn sound(&self, t10: u32) -> Sound {
        if self.silent {
            // held only while the chip beeps: the buzzer draws current all that time
            return if self.chip_beeps() { Sound::Mask } else { Sound::Free };
        }
        if let (Screen::Play, Some(g)) = (self.screen, &self.game) {
            return g.sound(t10);
        }
        if self.danger {
            return if t10 % 40 < 20 { Sound::Tone { hz: 2700 } } else { Sound::Free };
        }
        let r = self.live;
        match self.mode() {
            Mode::Ncv if self.s.own_ncv => {
                let level = r.map(|r| r.symbols.iter().filter(|&&s| s == 16).count()).unwrap_or(0);
                // more bars: higher pitch, faster pulses, continuous at full scale
                let (hz, period) = match level {
                    0 => return Sound::Mask,
                    1 => (2500, 60),
                    2 => (3000, 35),
                    3 => (3500, 18),
                    _ => (4000, 0),
                };
                if period == 0 || t10 % period < 6 {
                    Sound::Tone { hz }
                } else {
                    Sound::Mask
                }
            }
            Mode::Diode if self.s.own_continuity => {
                if r.is_some_and(shorted) {
                    Sound::Tone { hz: 2700 }
                } else {
                    Sound::Mask
                }
            }
            _ => Sound::Free,
        }
    }

    /// The chip beeps by itself: a field, a live wire, shorted probes.
    fn chip_beeps(&self) -> bool {
        self.live.is_some_and(|r| match self.mode() {
            Mode::Ncv => r.symbols.contains(&16),
            Mode::Live => live_wire(r),
            Mode::Diode => shorted(r),
            _ => false,
        })
    }

    pub fn animating(&self) -> bool {
        self.screen == Screen::Measure && self.anim > 0 && !self.paused()
    }

    /// Advance the carousel animation by one frame (call every ~20 ms while `animating`).
    pub fn step_anim(&mut self) {
        self.anim = self.anim.saturating_sub(1);
    }

    /// On a screen that changes settings.
    pub fn in_menu(&self) -> bool {
        matches!(self.screen, Screen::Menu | Screen::Log)
    }

    /// A frame from the measurement chip; returns true if the screen must be redrawn.
    pub fn on_frame(&mut self, f: Frame) -> bool {
        self.unheard = 0;
        self.lost = false;
        match f {
            Frame::Event(id) if self.awaiting == Some(id) => {
                self.awaiting = None;
                self.settling = true;
                false
            }
            // other events while a command is pending are the chip's own start-up chatter
            Frame::Event(_) if self.awaiting.is_some() => false,
            Frame::Event(id) => match Mode::from_id(id) {
                Some(m) if m != self.mode() => {
                    self.s.mode = MODES.iter().position(|x| *x == m).unwrap_or(0) as u8;
                    self.reading = None;
                    self.live = None;
                    self.hold = false;
                    self.anim = 0;
                    self.rel = None;
                    self.settling = true;
                    self.screen == Screen::Measure
                }
                _ => false,
            },
            Frame::Display(_) if self.awaiting.is_some() => {
                // the chip is talking but has not confirmed our mode: it missed the command
                self.unacked_frames += 1;
                if self.unacked_frames >= ACK_FRAMES {
                    self.unacked_frames = 0;
                    if self.retries < MAX_RETRIES {
                        self.retries += 1;
                        self.command = Some(self.mode().command());
                    } else {
                        self.awaiting = None; // never confirmed (e.g. a mode without an event): show what it sends
                    }
                }
                false
            }
            Frame::Display(r) if self.paused() => {
                let danger = match self.mode() {
                    Mode::Live => live_wire(r),
                    _ => r.unit == 6 && r.number().map_or(r.is_overload(), |(m, d)| m.abs() >= DANGER * d),
                };
                core::mem::replace(&mut self.danger, danger) != danger
            }
            Frame::Display(_) if core::mem::take(&mut self.settling) => false,
            Frame::Display(r) => {
                self.live = Some(r);
                self.live_at = self.now;
                if self.hold || self.reading == Some(r) {
                    return false;
                }
                // the chip blanks its digits while it changes range: keep the last value on screen
                // (NCV is exempt: there a blank display means "no field")
                if r.is_blank() && self.reading.is_some() && self.mode() != Mode::Ncv {
                    return false;
                }
                if let Some((_, _, unit)) = self.rel {
                    if r.number().is_some() && (scale(unit).0 != scale(r.unit).0 || r.ac_dc != self.rel_ac) {
                        self.rel = None;
                    }
                }
                self.reading = Some(r);
                self.screen == Screen::Measure
            }
        }
    }

    /// Handle a key; returns true if the screen must be redrawn.
    pub fn key(&mut self, k: Key) -> bool {
        if self.guarded() {
            return self.cable_key(k);
        }
        match self.screen {
            Screen::Log => self.log_key(k),
            Screen::Measure => self.measure_key(k),
            Screen::Menu => self.menu_key(k),
            Screen::Games => self.games_key(k),
            Screen::Level => self.level_key(k),
            Screen::Play => {
                if k == Key::Back {
                    self.screen = Screen::Games;
                    self.game = None;
                    return true;
                }
                let now = self.now;
                let dirty = self.game.as_mut().is_some_and(|g| g.key(k, now));
                self.collect_result();
                dirty
            }
        }
    }

    /// With the cable in the arrows only reach the modes for parts without power.
    fn cable_key(&mut self, k: Key) -> bool {
        let next = match (k, self.mode()) {
            (Key::Right, Mode::Ohm) => Mode::Cap,
            (Key::Right, Mode::Cap) => Mode::Diode,
            (Key::Right, _) => Mode::Ohm,
            (Key::Down, Mode::Temp) => Mode::Ncv,
            (Key::Down, _) => Mode::Temp,
            (Key::Up | Key::UpLong, _) if !self.paused() => return self.measure_key(k),
            _ => return false,
        };
        self.set_mode(next);
        true
    }

    fn log_key(&mut self, k: Key) -> bool {
        if let Some(b) = self.confirm {
            match k {
                Key::Left | Key::LeftLong => self.confirm = Some(0),
                Key::Right | Key::RightLong => self.confirm = Some(1),
                Key::Ok => {
                    self.wipe = b == 1;
                    self.confirm = None;
                }
                Key::Back => self.confirm = None,
                _ => return false,
            }
            return true;
        }
        let n = STEPS.len() as u8;
        match (k, self.log_sel) {
            (Key::Back, _) => self.screen = Screen::Menu,
            // row 2 only shows the room left
            (Key::Up | Key::UpLong, i) => self.log_sel = [3, 0, 1, 1][i as usize],
            (Key::Down, i) => self.log_sel = [1, 3, 3, 0][i as usize],
            (Key::Ok, 0) if self.log.recording() => self.log.stop(),
            (Key::Ok, 0) => {
                self.log.start(self.now, STEPS[self.s.log_step as usize]);
                if self.log.recording() {
                    self.screen = Screen::Measure;
                }
            }
            (_, _) if self.log.recording() => return false,
            (Key::Left, 1) => self.s.log_step = (self.s.log_step + n - 1) % n,
            (Key::Right | Key::Ok, 1) => self.s.log_step = (self.s.log_step + 1) % n,
            (Key::Ok, 3) if self.log.used() > 0 => self.confirm = Some(0),
            _ => return false,
        }
        true
    }

    fn games_key(&mut self, k: Key) -> bool {
        let n = games::COUNT as u8;
        match k {
            Key::Up | Key::UpLong => self.game_sel = (self.game_sel + n - 1) % n,
            Key::Down => self.game_sel = (self.game_sel + 1) % n,
            Key::Ok if games::has_levels(self.game_sel as usize) => {
                self.level_sel = self.levels[self.game_sel as usize];
                self.screen = Screen::Level;
            }
            Key::Ok => self.start_game(0),
            Key::Back => self.screen = Screen::Menu,
            _ => return false,
        }
        true
    }

    fn level_key(&mut self, k: Key) -> bool {
        let n = games::LEVELS as u8;
        match k {
            Key::Up | Key::UpLong | Key::Left | Key::LeftLong => self.level_sel = self.level_sel.saturating_sub(1),
            Key::Down | Key::Right | Key::RightLong => self.level_sel = (self.level_sel + 1).min(n - 1),
            Key::Ok => {
                self.levels[self.game_sel as usize] = self.level_sel;
                self.start_game(self.level_sel as usize);
            }
            Key::Back => self.screen = Screen::Games,
        }
        true
    }

    fn start_game(&mut self, level: usize) {
        self.game = Some(Game::new(self.game_sel as usize, level, self.now));
        self.screen = Screen::Play;
    }

    fn set_mode(&mut self, m: Mode) {
        let (_, old_n, old_i) = self.slots();
        let old_group = group_of(self.mode());
        self.s.mode = MODES.iter().position(|x| *x == m).unwrap_or(0) as u8;
        self.reading = None;
        self.live = None;
        self.rel = None;
        self.hold = false;
        self.settling = false;
        self.danger = false;
        self.command = Some(m.command());
        self.awaiting = Some(m as u8);
        self.retries = 0;
        self.unacked_frames = 0;
        // slide the highlight when it moves inside the same strip
        let (_, n, i) = self.slots();
        let same_strip = n == old_n && group_of(m) == old_group;
        self.anim = if same_strip && i != old_i { ANIM_STEPS } else { 0 };
        self.anim_from = old_i;
        match m {
            Mode::DcV | Mode::AcV => self.last_v = m,
            Mode::DcMa | Mode::AcMa | Mode::DcA | Mode::AcA => self.last_i = m,
            _ => {}
        }
    }

    /// The strip under the reading: modes of the current key, how many, and the selected slot.
    /// Voltage and current slots stand for their DC or AC variant, whichever is selected.
    fn slots(&self) -> ([Mode; 4], usize, usize) {
        let m = self.mode();
        let pos = |a: &[Mode]| a.iter().position(|x| *x == m).unwrap_or(0);
        match m {
            Mode::DcV | Mode::AcV | Mode::Ohm | Mode::Cap | Mode::Diode => {
                let v = if m == Mode::AcV { Mode::AcV } else { self.last_v };
                let a = [v, Mode::Ohm, Mode::Cap, Mode::Diode];
                (a, 4, if matches!(m, Mode::DcV | Mode::AcV) { 0 } else { pos(&a) })
            }
            Mode::DcMa | Mode::DcA => ([Mode::DcMa, Mode::DcA, Mode::Auto, Mode::Auto], 2, pos(&[Mode::DcMa, Mode::DcA])),
            Mode::AcMa | Mode::AcA => ([Mode::AcMa, Mode::AcA, Mode::Auto, Mode::Auto], 2, pos(&[Mode::AcMa, Mode::AcA])),
            Mode::Temp | Mode::Freq | Mode::Ncv | Mode::Live => (GROUP_DOWN, 4, pos(&GROUP_DOWN)),
            Mode::Auto => ([Mode::Auto; 4], 1, 0),
        }
    }

    fn measure_key(&mut self, k: Key) -> bool {
        let m = self.mode();
        match k {
            // right: V -> Ω -> C -> diode, voltage keeps its DC/AC choice; held: DC <-> AC
            Key::Right => self.set_mode(match m {
                Mode::DcV | Mode::AcV => Mode::Ohm,
                Mode::Ohm => Mode::Cap,
                Mode::Cap => Mode::Diode,
                _ => self.last_v,
            }),
            Key::RightLong => match m {
                Mode::DcV => self.set_mode(Mode::AcV),
                Mode::AcV => self.set_mode(Mode::DcV),
                _ => return false,
            },
            // left: mA <-> A, keeping DC/AC; held: DC <-> AC
            Key::Left => self.set_mode(match m {
                Mode::DcMa => Mode::DcA,
                Mode::DcA => Mode::DcMa,
                Mode::AcMa => Mode::AcA,
                Mode::AcA => Mode::AcMa,
                _ => self.last_i,
            }),
            Key::LeftLong => match m {
                Mode::DcMa => self.set_mode(Mode::AcMa),
                Mode::AcMa => self.set_mode(Mode::DcMa),
                Mode::DcA => self.set_mode(Mode::AcA),
                Mode::AcA => self.set_mode(Mode::DcA),
                _ => return false,
            },
            Key::Down => {
                let i = GROUP_DOWN.iter().position(|x| *x == m).map_or(0, |i| (i + 1) % GROUP_DOWN.len());
                self.set_mode(GROUP_DOWN[i]);
            }
            Key::Ok => self.set_mode(Mode::Auto),
            // an old "no field" next to a live wire is dangerous, and an empty card is not worth holding
            Key::Up if !self.hold && (matches!(m, Mode::Ncv | Mode::Live) || self.reading.is_none()) => return false,
            Key::Up => {
                self.hold = !self.hold;
                if let (false, Some(r)) = (self.hold, self.live) {
                    self.on_frame(Frame::Display(r));
                }
            }
            Key::UpLong => {
                self.rel_ac = self.reading.map_or(0, |r| r.ac_dc);
                self.rel = match (self.rel, self.reading.and_then(|r| r.number().map(|(m, d)| (m, d, r.unit)))) {
                    (None, Some(v)) => Some(v),
                    _ => None,
                }
            }
            Key::Back => {
                self.screen = Screen::Menu;
                self.sel = 0;
                self.top = 0;
            }
        }
        true
    }

    fn menu_key(&mut self, k: Key) -> bool {
        if self.about {
            if matches!(k, Key::Ok | Key::Back) {
                self.about = false;
                return true;
            }
            return false;
        }
        if let Some(b) = self.confirm {
            match k {
                Key::Left | Key::LeftLong => self.confirm = Some(0),
                Key::Right | Key::RightLong => self.confirm = Some(1),
                Key::Ok => {
                    if b == 1 {
                        self.s = Settings { mode: self.s.mode, ..Settings::default() };
                    }
                    self.confirm = None;
                    if self.guarded() {
                        self.close();
                    }
                }
                Key::Back => self.confirm = None,
                _ => return false,
            }
            return true;
        }
        let s = &mut self.s;
        let step = |v: u8, lo: u8, hi: u8, k: Key| if k == Key::Left { v.saturating_sub(1).max(lo) } else { (v + 1).min(hi) };
        match k {
            Key::Back => self.screen = Screen::Measure,
            Key::Up | Key::UpLong => self.sel = (self.sel + ITEMS - 1) % ITEMS,
            Key::LeftLong => return self.menu_key(Key::Left),
            Key::RightLong => return self.menu_key(Key::Right),
            Key::Down => self.sel = (self.sel + 1) % ITEMS,
            Key::Left | Key::Right | Key::Ok => match self.sel {
                0 if k == Key::Ok && !self.cable => {
                    self.screen = Screen::Log;
                    self.log_sel = 0;
                }
                1 if k != Key::Ok => s.brightness = step(s.brightness, 1, 5, k),
                2 if k == Key::Left => s.auto_off = (s.auto_off + 3) % 4,
                2 => s.auto_off = (s.auto_off + 1) % 4,
                3 => s.off_beep = !s.off_beep,
                4 => s.quiet_switch = !s.quiet_switch,
                5 => s.own_ncv = !s.own_ncv,
                6 => s.own_continuity = !s.own_continuity,
                7 => s.remember_mode = !s.remember_mode,
                8 if k != Key::Ok => s.volume = step(s.volume, 1, 4, k),
                9 => s.range_bar = !s.range_bar,
                10 => s.fahrenheit = !s.fahrenheit,
                11 => s.english = !s.english,
                12 => s.usb_guard = !s.usb_guard,
                13 if k == Key::Ok => self.confirm = Some(0), // ask first; "Отмена" preselected
                14 if k == Key::Ok => {
                    self.screen = Screen::Games;
                    self.game_sel = 0;
                }
                15 if k == Key::Ok => self.about = true,
                _ => return false,
            },
        }
        if self.guarded() {
            self.close(); // the protection was just switched on with the cable in
        }
        if self.sel < self.top {
            self.top = self.sel;
        } else if self.sel >= self.top + VISIBLE {
            self.top = self.sel + 1 - VISIBLE;
        }
        true
    }

    /// Reuse formatted digits and their layout across all bands in this frame.
    pub fn renderer<'a>(&'a self, inp: &'a Inputs) -> impl FnMut(&mut Canvas) + 'a {
        let mut value = None;
        move |c| self.draw_band(c, inp, &mut value)
    }

    pub fn draw(&self, c: &mut Canvas, inp: &Inputs) {
        self.draw_band(c, inp, &mut None);
    }

    fn draw_band(&self, c: &mut Canvas, inp: &Inputs, value: &mut Option<Value>) {
        let en = self.s.english;
        if let (Screen::Play, Some(g)) = (self.screen, &self.game) {
            return g.draw(c, en, self.best[g.index()][g.level()]);
        }
        c.clear(BG);
        if self.paused() {
            return self.cable_screen(c, inp);
        }
        if c.y0 < STATUS_ROWS.1 {
            let title = match self.screen {
                Screen::Menu => tr(en, "Настройки", "Settings"),
                Screen::Log => tr(en, "Запись", "Recording"),
                Screen::Games => tr(en, "Игры", "Games"),
                Screen::Level => games::name(self.game_sel as usize, en),
                _ => self.mode().name(en),
            };
            c.text(&BODY, STATUS_MARGIN, status_baseline(), title, ON_SURFACE);
            self.status_icons(c, inp);
        }
        match self.screen {
            Screen::Measure => {
                if c.y0 < READING_ROWS.1 && c.y0 + c.rows > READING_ROWS.0 {
                    self.measure(c, value);
                }
                if c.y0 + c.rows > CAROUSEL_ROWS.0 {
                    self.carousel(c);
                }
            }
            Screen::Games | Screen::Play => self.games_list(c),
            Screen::Level => self.level_list(c),
            Screen::Log => {
                self.log_list(c);
                if let Some(b) = self.confirm {
                    let lines = [tr(en, "Все записи сотрутся", "All recordings will be"), tr(en, "без возврата.", "gone for good.")];
                    confirm_dialog(c, b, en, tr(en, "Очистить?", "Erase?"), lines);
                }
            }
            Screen::Menu => {
                self.menu(c);
                if let Some(b) = self.confirm {
                    let lines = [
                        tr(en, "Все настройки вернутся", "All settings will return"),
                        tr(en, "к значениям по умолчанию.", "to their defaults."),
                    ];
                    confirm_dialog(c, b, en, tr(en, "Сбросить?", "Reset?"), lines);
                }
                if self.about {
                    about_dialog(c, self.s.english);
                }
            }
        }
    }

    /// Right side of the status bar: battery at the edge, then status icons, all on one centre line.
    fn status_icons(&self, c: &mut Canvas, inp: &Inputs) {
        let mut x = battery_icon(c, W - STATUS_MARGIN, STATUS_CY, inp) - STATUS_GAP;
        let icons = [
            (self.s.quiet_switch, IC_NOTIFICATIONS_OFF),
            // while recording the time needs this room; the card says HOLD too
            (self.hold && self.screen == Screen::Measure && !self.log.recording(), IC_PAUSE),
        ];
        for (shown, icon) in icons {
            if shown {
                x = status_icon(c, x, icon) - STATUS_GAP;
            }
        }
        if self.log.recording() {
            let t = clock_text(self.log.seconds(self.now));
            c.text_right(&SMALL, x, status_baseline(), t.as_str(), ON_SURFACE);
            c.round_rect(x - SMALL.width(t.as_str()) - 16, STATUS_CY - 5, 10, 10, 5, RED);
        }
    }

    /// Shown instead of a paused mode.
    fn cable_screen(&self, c: &mut Canvas, inp: &Inputs) {
        let en = self.s.english;
        c.text(&BODY, STATUS_MARGIN, status_baseline(), tr(en, "Кабель подключён", "Cable connected"), ON_SURFACE);
        battery_icon(c, W - STATUS_MARGIN, STATUS_CY, inp);
        c.round_rect(12, 36, W - 24, 192, 28, SURFACE);
        let (title, color) = if self.danger { (tr(en, "Опасное напряжение", "Dangerous voltage"), RED) } else { (tr(en, "Измерения на паузе", "Measuring is paused"), ON_SURFACE) };
        c.text_mid(&TITLE, W / 2, 84, title, color);
        c.text_mid(&BODY, W / 2, 130, tr(en, "Снимите щупы с цепи", "Keep the probes off circuits"), RED);
        for (i, (ru, english)) in CABLE_HINT.iter().enumerate() {
            c.text_mid(&SMALL, W / 2, 176 + 24 * i as i32, tr(en, ru, english), ON_SURFACE_VAR);
        }
    }

    fn log_list(&self, c: &mut Canvas) {
        let en = self.s.english;
        let step = STEPS[self.s.log_step as usize];
        let mut v = Txt::<16>::new();
        let label = match self.log.state {
            State::Recording => {
                v = clock_text(self.log.seconds(self.now));
                tr(en, "Остановить", "Stop")
            }
            State::Failed => tr(en, "Начать: был сбой памяти", "Start: memory failed"),
            _ if self.log.full() => tr(en, "Начать: память полна", "Start: memory is full"),
            _ => tr(en, "Начать запись", "Start recording"),
        };
        let row = |c: &mut Canvas, i: u8, icon, label, v: &Txt<16>| self.row(c, 36 + i as i32 * 50, self.log_sel == i, icon, label, v.as_str());
        row(c, 0, IC_HISTORY, label, &v);
        let mut v = Txt::<16>::new();
        let _ = match step {
            20 => write!(v, "{}", tr(en, "0,2 с", "0.2 s")),
            s if s < 6000 => write!(v, "{} {}", s / 100, tr(en, "с", "s")),
            s => write!(v, "{} {}", s / 6000, tr(en, "мин", "min")),
        };
        row(c, 1, IC_TIMER, tr(en, "Интервал", "Interval"), &v);
        let mut v = Txt::<16>::new();
        let m = self.log.free_minutes(step);
        let _ = match m {
            0..=59 => write!(v, "{m} {}", tr(en, "мин", "min")),
            60..=599 => write!(v, "{} {} {} {}", m / 60, tr(en, "ч", "h"), m % 60, tr(en, "мин", "min")),
            600..=2879 => write!(v, "{} {}", m / 60, tr(en, "ч", "h")),
            _ => write!(v, "{} {}", m / 1440, tr(en, "дн.", "days")),
        };
        row(c, 2, IC_LINEAR_SCALE, tr(en, "Хватит на", "Room for"), &v);
        let mut v = Txt::<16>::new();
        let _ = if self.wipe { write!(v, "…") } else { write!(v, "{} %", self.log.used_percent()) };
        row(c, 3, IC_RESTART_ALT, tr(en, "Очистить память", "Erase memory"), &v);
    }

    fn measure(&self, c: &mut Canvas, value: &mut Option<Value>) {
        let mode = self.mode();
        c.round_rect(12, 36, W - 24, 148, 28, SURFACE);
        // chips: AC/DC, HOLD, REL
        let mut cx = 28;
        let mut chip = |c: &mut Canvas, t: &str, bg: u16, fg: u16| {
            let w = SMALL.width(t) + 24;
            c.round_rect(cx, 50, w, 26, 13, bg);
            c.text(&SMALL, cx + 12, 68, t, fg);
            cx += w + 8;
        };
        match self.reading.map(|r| r.ac_dc) {
            Some(1) => chip(c, "AC", PRIMARY_CONT, ON_PRIMARY_CONT),
            Some(2) => chip(c, "DC", PRIMARY_CONT, ON_PRIMARY_CONT),
            _ => {}
        }
        if self.hold {
            chip(c, "HOLD", TERTIARY_CONT, ON_TERTIARY_CONT);
        }
        if self.rel.is_some() {
            chip(c, "REL", TERTIARY_CONT, ON_TERTIARY_CONT);
        }
        match (mode, self.reading) {
            (_, None) if self.lost => {
                let en = self.s.english;
                c.text_mid(&BODY, W / 2, CARD_CY - 8, tr(en, "Измеритель молчит", "No measurements"), RED);
                c.text_mid(&SMALL, W / 2, CARD_CY + 24, tr(en, "Выключите и включите прибор", "Switch the meter off and on"), ON_SURFACE_VAR);
            }
            (_, None) => {} // waiting for the chip to confirm the mode: the card stays empty
            (Mode::Ncv, Some(r)) => {
                let level = r.symbols.iter().filter(|&&s| s == 16).count() as i32;
                for i in 0..4 {
                    let h = 20 + i * 18;
                    let col = if i < level { if level >= 3 { RED } else { PRIMARY } } else { SURFACE_HI };
                    c.round_rect(40 + i * 40, 164 - h, 28, h, 8, col);
                }
                c.text_right(&BODY, W - 32, 164, if level > 0 { tr(self.s.english, "Поле есть", "Field") } else { tr(self.s.english, "Нет поля", "No field") }, ON_SURFACE_VAR);
            }
            (Mode::Live, Some(r)) => {
                let active = r.symbols[0] != 14;
                let en = self.s.english;
                let (t, col) = if active { (tr(en, "Фаза!", "Live!"), RED) } else { (tr(en, "Нет фазы", "No live wire"), ON_SURFACE_VAR) };
                big_word(c, t, CARD_CY, col);
            }
            (_, Some(r)) => self.value(c, &r, value),
        }
    }

    /// The current key's modes in fixed cells; the selected one is highlighted, and the
    /// highlight slides over when the selection moves.
    pub fn carousel(&self, c: &mut Canvas) {
        let (slots, n, sel) = self.slots();
        let (x0, cy, h) = (12, 214, 36);
        let cw = (W - 24) / n as i32;
        let cell_x = |i: usize| x0 + i as i32 * cw;
        c.round_rect(x0, cy - h / 2, W - 24, h, h / 2, SURFACE);
        // ease-out from the previous cell to the selected one
        let a = self.anim as i32;
        let t = ANIM_STEPS as i32;
        let hx = cell_x(sel) + (cell_x(self.anim_from) - cell_x(sel)) * a * a / (t * t);
        c.round_rect(hx + 3, cy - h / 2 + 3, cw - 6, h - 6, (h - 6) / 2, PRIMARY);
        for (i, m) in slots.iter().take(n).enumerate() {
            let col = if i == sel { ON_PRIMARY } else { ON_SURFACE_VAR };
            mode_label(c, *m, cell_x(i) + cw / 2, cy, col, self.s.fahrenheit, self.s.english);
        }
    }

    fn prepare_value(&self, r: &Reading) -> Value {
        let mut unit = r.unit_str();
        let mut t = Txt::<16>::new();
        let mut neg = false;
        match r.number() {
            Some((m, d)) => {
                let raw = (m, d, r.unit);
                let (mut m, d, u) = self.rel.map_or(raw, |base| difference(raw, base));
                if u == 21 && self.s.fahrenheit {
                    m = (m * 9 + 2 * m.signum()) / 5 + if self.rel.is_some() { 0 } else { 32 * d };
                    unit = "°F";
                } else if u != r.unit {
                    unit = Reading { unit: u, ..*r }.unit_str();
                }
                neg = m < 0;
                let a = m.unsigned_abs();
                let _ = match d as u32 {
                    1 => write!(t, "{a}"),
                    10 => write!(t, "{}.{}", a / 10, a % 10),
                    100 => write!(t, "{}.{:02}", a / 100, a % 100),
                    _ => write!(t, "{}.{:03}", a / 1000, a % 1000),
                };
            }
            None if r.is_overload() => {
                let _ = write!(t, "OL");
            }
            None => {
                let mut b = [0u8; 8];
                let n = r.text(&mut b);
                let s = core::str::from_utf8(&b[..n]).unwrap_or("").trim();
                let _ = t.write_str(s);
                return Value { text: t, layout: None };
            }
        }
        // Centre "−digits" with a minus slot that is always reserved: Roboto digits are tabular,
        // so the number stays put when the sign or the value changes.
        let mw = HUGE.width("-");
        let x = (W - mw - HUGE.width(t.as_str())) / 2;
        let y = digits_y(self.s.range_bar);
        Value { text: t, layout: Some(Digits { negative: neg, unit, x, y }) }
    }

    fn value(&self, c: &mut Canvas, r: &Reading, cache: &mut Option<Value>) {
        let v = cache.get_or_insert_with(|| self.prepare_value(r));
        let s = v.text.as_str();
        let Some(v) = &v.layout else {
            if s == "AUTO" {
                big_word(c, s, CARD_CY - 12, ON_SURFACE);
                c.text_centered(&BODY, W / 2, CARD_CY + 36, tr(self.s.english, "Приложите щупы к цепи", "Touch the probes to a circuit"), ON_SURFACE_VAR);
            } else {
                big_word(c, s, CARD_CY, ON_SURFACE);
            }
            return;
        };
        if v.negative {
            c.text(&HUGE, v.x, v.y, "-", ON_SURFACE);
        }
        c.text(&HUGE, v.x + HUGE.width("-"), v.y, s, ON_SURFACE);
        c.text_right(&TITLE, W - 32, 72, v.unit, PRIMARY);
        if let Some((fill, full)) = r.range().filter(|_| self.s.range_bar) {
            range_bar(c, fill, full, r.unit_str());
        }
    }

    /// Menu row `i`: icon, label and the control on its right.
    fn item(&self, i: u8) -> (&'static str, &'static str, Control) {
        let en = self.s.english;
        let s = &self.s;
        let text = |t: &str| {
            let mut v = Txt::<16>::new();
            let _ = v.write_str(t);
            Control::Text(v)
        };
        match i {
            0 => ("", tr(en, "Запись", "Recording"), text("›")),
            1 => (IC_BRIGHTNESS_6, tr(en, "Яркость", "Brightness"), Control::Slider(s.brightness, 5)),
            2 => {
                let m = s.auto_off_minutes();
                let mut v = Txt::<16>::new();
                let _ = if m == 0 { write!(v, "{}", tr(en, "Выкл", "Off")) } else { write!(v, "{m} {}", tr(en, "мин", "min")) };
                (IC_TIMER, tr(en, "Автовыключение", "Auto power-off"), Control::Text(v))
            }
            3 => (IC_POWER_SETTINGS_NEW, tr(en, "Звук выключения", "Power-off beep"), Control::Switch(s.off_beep)),
            4 => (IC_NOTIFICATIONS_OFF, tr(en, "Тихая смена", "Quiet switching"), Control::Switch(s.quiet_switch)),
            5 => (IC_SENSORS, tr(en, "Свой звук NCV", "Own NCV sound"), Control::Switch(s.own_ncv)),
            6 => (IC_CABLE, tr(en, "Своя прозвонка", "Own continuity"), Control::Switch(s.own_continuity)),
            7 => (IC_HISTORY, tr(en, "Помнить режим", "Remember mode"), Control::Switch(s.remember_mode)),
            8 => (IC_VOLUME_UP, tr(en, "Громкость", "Volume"), Control::Slider(s.volume, 4)),
            9 => (IC_LINEAR_SCALE, tr(en, "Полоса диапазона", "Range bar"), Control::Switch(s.range_bar)),
            10 => (IC_THERMOSTAT, tr(en, "Температура", "Temperature"), text(if s.fahrenheit { "°F" } else { "°C" })),
            11 => (IC_LANGUAGE, tr(en, "Язык", "Language"), text(tr(en, "Русский", "English"))),
            12 => (IC_CABLE, tr(en, "Защита при USB", "USB protection"), Control::Switch(s.usb_guard)),
            13 => (IC_RESTART_ALT, tr(en, "Сброс настроек", "Reset settings"), text("OK")),
            14 => (IC_SPORTS_ESPORTS, tr(en, "Игры", "Games"), text("›")),
            _ => {
                let mut v = Txt::<16>::new();
                let _ = write!(v, "v{VERSION}");
                (IC_INFO, tr(en, "О прошивке", "About"), Control::Text(v))
            }
        }
    }

    /// A list row: icon, label and a value on the right.
    fn row(&self, c: &mut Canvas, y: i32, sel: bool, icon: &str, label: &str, value: &str) {
        let (bg, fg) = if sel { (PRIMARY_CONT, ON_PRIMARY_CONT) } else { (SURFACE, ON_SURFACE) };
        c.round_rect(12, y, W - 24, 46, 16, bg);
        if !icon.is_empty() {
            c.text(&ICON, 26, y + 34, icon, if sel { ON_PRIMARY_CONT } else { ON_SURFACE_VAR });
        }
        c.text(&BODY, if icon.is_empty() { 30 } else { LABEL_X }, y + 30, label, fg);
        c.text_right(&BODY, W - 28, y + 30, value, if sel { ON_PRIMARY_CONT } else { ON_SURFACE_VAR });
    }

    /// This session's best for game `i` on `level`, as text.
    fn best_text(&self, i: usize, level: usize) -> Txt<16> {
        let mut v = Txt::<16>::new();
        let en = self.s.english;
        let _ = match self.best[i][level] {
            Some(b) if games::lower_is_better(i) => write!(v, "{b} {}", tr(en, "ход.", "moves")),
            Some(b) => write!(v, "{b}"),
            None => write!(v, "—"),
        };
        v
    }

    /// Games list: icon, name and the best result (on the last level played).
    fn games_list(&self, c: &mut Canvas) {
        let en = self.s.english;
        for i in 0..games::COUNT {
            let icon = [IC_CABLE, IC_DIRECTIONS_RUN, IC_GRID_VIEW][i];
            let best = self.best_text(i, if games::has_levels(i) { self.levels[i] as usize } else { 0 });
            self.row(c, 36 + i as i32 * 50, self.game_sel as usize == i, icon, games::name(i, en), best.as_str());
        }
        c.text_centered(&SMALL, W / 2, 222, tr(en, "OK: играть   удерживать OK: назад", "OK: play   hold OK: back"), ON_SURFACE_VAR);
    }

    /// Difficulty choice with the best result on each level.
    fn level_list(&self, c: &mut Canvas) {
        let en = self.s.english;
        let g = self.game_sel as usize;
        for l in 0..games::LEVELS {
            let best = self.best_text(g, l);
            self.row(c, 36 + l as i32 * 50, self.level_sel as usize == l, "", games::level_name(l, en), best.as_str());
        }
        c.text_centered(&SMALL, W / 2, 222, tr(en, "OK: начать   удерживать OK: назад", "OK: start   hold OK: back"), ON_SURFACE_VAR);
    }

    fn menu(&self, c: &mut Canvas) {
        for i in self.top..(self.top + VISIBLE).min(ITEMS) {
            let y = 36 + (i - self.top) as i32 * 50;
            let sel = self.sel == i;
            let (bg, fg) = if sel { (PRIMARY_CONT, ON_PRIMARY_CONT) } else { (SURFACE, ON_SURFACE) };
            c.round_rect(12, y, W - 24, 46, 16, bg);
            let (icon, label, ctl) = self.item(i);
            if icon.is_empty() {
                c.round_rect(30, y + 16, 14, 14, 7, RED); // the record dot
            }
            c.text(&ICON, 26, y + 34, icon, if sel { ON_PRIMARY_CONT } else { ON_SURFACE_VAR });
            c.text(&BODY, LABEL_X, y + 30, label, fg);
            let rx = W - 28;
            match ctl {
                Control::Switch(on) => switch(c, rx - 52, y + 7, on),
                Control::Slider(v, max) => slider(c, rx - 96, y + 23, 96, v as i32, max as i32, sel),
                Control::Text(v) => c.text_right(&BODY, rx, y + 30, v.as_str(), if sel { ON_PRIMARY_CONT } else { ON_SURFACE_VAR }),
            }
        }
        // scroll indicator
        let track = VISIBLE as i32 * 50 - 4;
        let th = track * VISIBLE as i32 / ITEMS as i32;
        let ty = 36 + (track - th) * self.top as i32 / (ITEMS - VISIBLE) as i32;
        c.round_rect(W - 6, ty, 3, th, 1, SURFACE_HI);
    }
}

/// h:mm:ss
fn clock_text(s: u32) -> Txt<16> {
    let mut v = Txt::<16>::new();
    let _ = write!(v, "{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    v
}

/// Material 3 dialog over a dimmed screen: a question with Отмена / Да.
fn confirm_dialog(c: &mut Canvas, sel: u8, en: bool, title: &str, lines: [&str; 2]) {
    c.dim(150);
    let (x, y, w, h) = (28, 46, W - 56, 152);
    c.round_rect(x, y, w, h, 28, SURFACE_HI);
    c.text(&ICON, x + 24, y + 40, IC_RESTART_ALT, PRIMARY);
    c.text(&TITLE, x + 56, y + 38, title, ON_SURFACE);
    c.text(&SMALL, x + 24, y + 70, lines[0], ON_SURFACE_VAR);
    c.text(&SMALL, x + 24, y + 88, lines[1], ON_SURFACE_VAR);
    for (i, label) in [tr(en, "Отмена", "Cancel"), tr(en, "Да", "Yes")].iter().enumerate() {
        let bw = 100;
        let bx = x + w - 24 - bw * (2 - i as i32) - 8 * (1 - i as i32);
        let by = y + h - 50;
        let active = sel as usize == i;
        if active {
            c.round_rect(bx, by, bw, 36, 18, PRIMARY);
        }
        c.text_centered(&BODY, bx + bw / 2, by + 24, label, if active { ON_PRIMARY } else { PRIMARY });
    }
}

/// "О прошивке": version, author and repository, closed with ОК.
fn about_dialog(c: &mut Canvas, en: bool) {
    c.dim(150);
    let (x, y, w, h) = (28, 30, W - 56, 184);
    c.round_rect(x, y, w, h, 28, SURFACE_HI);
    c.text(&ICON, x + 24, y + 40, IC_INFO, PRIMARY);
    c.text(&TITLE, x + 56, y + 38, tr(en, "О прошивке", "About"), ON_SURFACE);
    let mut v = Txt::<24>::new();
    let _ = write!(v, "DMT-99 custom v{VERSION}");
    c.text(&BODY, x + 24, y + 72, v.as_str(), ON_SURFACE);
    let label = tr(en, "Автор:", "Author:");
    c.text(&SMALL, x + 24, y + 96, label, ON_SURFACE_VAR);
    let label_w = SMALL.width(label);
    c.text(&SMALL, x + 24 + label_w + 6, y + 96, AUTHOR, ON_SURFACE);
    c.text(&crate::BRAND, x + 24, y + 124, IC_GITHUB, ON_SURFACE);
    c.text(&SMALL, x + 50, y + 122, REPO, PRIMARY);
    let (bw, bx, by) = (100, x + w - 24 - 100, y + h - 50);
    c.round_rect(bx, by, bw, 36, 18, PRIMARY);
    c.text_centered(&BODY, bx + bw / 2, by + 24, tr(en, "ОК", "OK"), ON_PRIMARY);
}

/// Pick the string for the UI language.
fn tr(en: bool, ru: &'static str, english: &'static str) -> &'static str {
    if en {
        english
    } else {
        ru
    }
}

/// Mode label centred at (cx, cy): drawn symbols for capacitor and diode, text otherwise.
fn mode_label(c: &mut Canvas, m: Mode, cx: i32, cy: i32, col: u16, fahrenheit: bool, en: bool) {
    match m {
        Mode::Cap => {
            // -| |-  two plates with leads
            c.fill_rect(cx - 14, cy - 1, 10, 2, col);
            c.fill_rect(cx - 5, cy - 9, 3, 18, col);
            c.fill_rect(cx + 2, cy - 9, 3, 18, col);
            c.fill_rect(cx + 4, cy - 1, 10, 2, col);
        }
        Mode::Diode => {
            // ->|-  triangle, bar, leads
            c.fill_rect(cx - 15, cy - 1, 8, 2, col);
            for dy in -8..=8 {
                let w = 14 - (dy as i32).abs() * 14 / 8;
                c.fill_rect(cx - 7, cy + dy, w, 1, col);
            }
            c.fill_rect(cx + 7, cy - 8, 2, 17, col);
            c.fill_rect(cx + 8, cy - 1, 7, 2, col);
        }
        Mode::Ohm => c.text_centered(&TITLE, cx, cy + 8, "Ω", col),
        Mode::Temp if fahrenheit => c.text_centered(&BODY, cx, cy + 6, "°F", col),
        _ => c.text_centered(&BODY, cx, cy + 6, m.short(en), col),
    }
}

/// Bottom of the chips row and the unit, the top of the space for the big reading.
const CHIPS_BOTTOM: i32 = 77;
/// Bottom of the space for the big reading when there is no range bar.
const CARD_CONTENT_BOTTOM: i32 = 174;

/// Baseline of the big reading: digit ink centred between the unit above and the range labels
/// (or the card's bottom) below, so the air above and below it is the same.
fn digits_y(range_bar: bool) -> i32 {
    let bottom = if range_bar { RANGE_LABEL_Y + SMALL.ink("0").map_or(-10, |(_, _, t, _)| t) } else { CARD_CONTENT_BOTTOM };
    let (_, _, t, b) = HUGE.ink("0").unwrap_or((0, 0, -64, 0));
    (CHIPS_BOTTOM + bottom - t - b) / 2
}
/// Vertical centre of the measurement card's content area (below the chips row).
const CARD_CY: i32 = 118;

/// A status word centred in the card: large where the large font has its letters, else the title font.
fn big_word(c: &mut Canvas, s: &str, cy: i32, col: u16) {
    let f = if s.chars().all(|ch| ch == ' ' || LARGE.glyph(ch).is_some()) { &LARGE } else { &TITLE };
    c.text_mid(f, W / 2, cy, s, col);
}

/// Range bar: spans the card with the same inset on both sides as the chips and the unit,
/// "0" and the full scale are written above its ends.
const RANGE_X: i32 = 28;
const RANGE_Y: i32 = 172;
const RANGE_LABEL_Y: i32 = 166;

/// Material 3 linear indicator under the reading: how much of the chip's current range is used
/// (`fill` of 10000), from "0" to the range's full scale.
fn range_bar(c: &mut Canvas, fill: u32, full: u32, unit: &str) {
    let w = W - 2 * RANGE_X;
    c.round_rect(RANGE_X, RANGE_Y, w, 4, 2, SURFACE_HI);
    let fw = (w as u32 * fill / 10_000) as i32;
    if fw > 0 {
        c.round_rect(RANGE_X, RANGE_Y, fw.max(4), 4, 2, PRIMARY);
    }
    let mut label = Txt::<16>::new();
    let _ = write!(label, "{full} {unit}");
    c.text(&SMALL, RANGE_X - SMALL.ink("0").map_or(0, |(l, ..)| l), RANGE_LABEL_Y, "0", ON_SURFACE_VAR);
    c.text_right(&SMALL, W - RANGE_X, RANGE_LABEL_Y, label.as_str(), ON_SURFACE_VAR);
}

/// Status bar geometry: everything is centred on one line, with equal outer margins and gaps.
const STATUS_CY: i32 = 16;
const STATUS_MARGIN: i32 = 16;
const STATUS_GAP: i32 = 6;

/// Baseline that puts capital letters of the status title on the status centre line.
fn status_baseline() -> i32 {
    BODY.ink("Н").map_or(23, |(_, _, t, b)| STATUS_CY - (t + b) / 2)
}

/// A status icon whose ink ends at `right`; returns its left edge.
fn status_icon(c: &mut Canvas, right: i32, icon: &str) -> i32 {
    let w = ICON_FILL.ink(icon).map_or(0, |(l, r, _, _)| r - l);
    c.text_mid(&ICON_FILL, right - w / 2, STATUS_CY, icon, ON_SURFACE);
    right - w
}

/// Android 16 style battery, right edge at `right`, centred on `cy`: filled pill with the bold
/// percentage inside, a small cap, and a bolt beside it while charging. Returns the left edge.
fn battery_icon(c: &mut Canvas, right: i32, cy: i32, inp: &Inputs) -> i32 {
    let (bw, bh) = (30, 16);
    let y = cy - bh / 2;
    let mut x = right;
    if inp.charging {
        x = status_icon(c, x, IC_BOLT) - 2;
    }
    x -= 3;
    c.round_rect(x, cy - 3, 3, 6, 1, BATT_EMPTY);
    x -= bw + 1;
    let p = battery_percent(inp.battery_mv) as i32;
    let fill = if inp.charging {
        GREEN
    } else if p <= 20 {
        RED
    } else {
        ON_SURFACE
    };
    c.round_rect(x, y, bw, bh, 5, BATT_EMPTY);
    let fw = bw * p / 100;
    if fw > 0 {
        let save = c.clip;
        c.clip = (x.max(save.0), (x + fw).min(save.1));
        c.round_rect(x, y, bw, bh, 5, fill);
        c.clip = save;
    }
    let mut t = Txt::<4>::new();
    let _ = write!(t, "{}", p);
    c.text_mid(&BATT, x + bw / 2, cy, t.as_str(), BG);
    x
}

/// Material 3 slider with a gap around the handle.
fn slider(c: &mut Canvas, x: i32, cy: i32, w: i32, v: i32, max: i32, active: bool) {
    let hx = x + (w - 4) * (v - 1) / (max - 1);
    let on = if active { PRIMARY } else { ON_SURFACE_VAR };
    if hx - 4 > x {
        c.round_rect(x, cy - 6, hx - 4 - x, 12, 6, on);
    }
    if x + w > hx + 8 {
        c.round_rect(hx + 8, cy - 6, x + w - hx - 8, 12, 6, SURFACE_HI);
    }
    c.round_rect(hx, cy - 14, 4, 28, 2, on);
}

/// Material 3 switch.
fn switch(c: &mut Canvas, x: i32, y: i32, on: bool) {
    if on {
        c.round_rect(x, y, 52, 32, 16, PRIMARY);
        c.round_rect(x + 24, y + 4, 24, 24, 12, ON_PRIMARY);
    } else {
        c.round_rect(x, y, 52, 32, 16, ON_SURFACE_VAR);
        c.round_rect(x + 2, y + 2, 48, 28, 14, SURFACE_HI);
        c.round_rect(x + 8, y + 8, 16, 16, 8, ON_SURFACE_VAR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chip confirms the mode and sends its first reading, which counts for nothing.
    fn confirm(a: &mut App) {
        a.on_frame(Frame::Event(a.mode() as u8));
        assert!(!a.on_frame(Frame::Display(Reading { symbols: [17, 0, 0, 0], decimal_after: 1, unit: 6, ..Reading::default() })));
        assert_eq!((a.reading, a.live), (None, None));
    }

    #[test]
    fn silent_chip_leaves_no_old_reading() {
        let r = Frame::Display(Reading { symbols: [0, 9, 9, 7], decimal_after: 1, unit: 6, ac_dc: 2, ..Reading::default() });
        let mut a = App::new(Settings { mode: 1, ..Settings::default() });
        let mut t = 1000;
        let mut wait = |a: &mut App, ticks: u32| (0..ticks).filter(|_| { t += 1; a.tick(t) }).count();
        assert_eq!(wait(&mut a, 1000), 1); // it never answered: said once
        assert!(a.lost);
        confirm(&mut a);
        assert!(!a.lost && a.on_frame(r));
        assert_eq!(wait(&mut a, 299), 0);
        assert!(a.reading.is_some());
        assert_eq!(wait(&mut a, 2), 1);
        assert_eq!((a.reading, a.live, a.lost), (None, None, true));
        assert!(!a.key(Key::Up) && !a.hold); // nothing to hold
        assert!(a.on_frame(r)); // and it is back at once
        a.key(Key::Up);
        wait(&mut a, 1000);
        assert!(a.hold && a.reading.is_some() && a.live.is_none()); // what was asked to stay stays
        // five seconds of erasing are one pass of the main loop
        a.on_frame(r);
        a.tick(a.now + 500);
        assert!(!a.lost);
    }

    #[test]
    fn no_hold_where_it_would_hide_a_live_wire() {
        for m in [Mode::Ncv, Mode::Live] {
            let mut a = App::new(Settings::default());
            a.select(m);
            confirm(&mut a);
            a.on_frame(Frame::Display(Reading { symbols: [14, 14, 14, 14], ..Reading::default() }));
            assert!(!a.key(Key::Up));
            let field = Reading { symbols: [16, 16, 16, 16], ..Reading::default() };
            assert!(a.on_frame(Frame::Display(field)));
            assert_eq!((a.hold, a.reading), (false, Some(field)));
        }
    }

    #[test]
    fn relative_ends_between_dc_and_ac() {
        let mut a = App::new(Settings::default());
        confirm(&mut a);
        let dc = Reading { symbols: [1, 2, 0, 0], decimal_after: 2, unit: 6, ac_dc: 2, ..Reading::default() };
        a.on_frame(Frame::Display(dc));
        a.key(Key::UpLong);
        a.on_frame(Frame::Display(Reading { symbols: [1, 2, 0, 5], ..dc }));
        assert!(a.rel.is_some());
        a.on_frame(Frame::Display(Reading { symbols: [10, 11, 12, 13], decimal_after: 0, unit: 1, ac_dc: 255, ..dc })); // probes off
        assert!(a.rel.is_some());
        let mains = Reading { symbols: [2, 3, 0, 0], decimal_after: 3, ac_dc: 1, ..dc };
        a.on_frame(Frame::Display(mains));
        assert_eq!((a.rel, a.prepare_value(&mains).text.as_str()), (None, "230.0"));
    }

    #[test]
    fn fahrenheit_is_rounded() {
        let a = App::new(Settings { fahrenheit: true, ..Settings::default() });
        for c in -40..=999i32 {
            let n = c.unsigned_abs();
            let digit = |k: u32| (n / k % 10) as u8;
            let r = Reading { symbols: [17, digit(100), digit(10), digit(1)], negative: c < 0, unit: 21, ..Reading::default() };
            let v = a.prepare_value(&r);
            let f: i32 = v.text.as_str().parse().unwrap();
            let f = if v.layout.unwrap().negative { -f } else { f };
            assert!((f as f64 - (c as f64 * 1.8 + 32.0)).abs() <= 0.5, "{c} C -> {f} F");
        }
    }

    #[test]
    fn quiet_mode() {
        let mut a = App::new(Settings { own_ncv: true, ..Settings::default() });
        a.key(Key::Back);
        a.set_silent(true);
        assert_eq!((a.silent(), a.state()[0], a.state()[4]), (true, 0, 16)); // back to the reading
        a.select(Mode::Ncv);
        confirm(&mut a);
        assert_eq!(a.sound(0), Sound::Free);
        a.on_frame(Frame::Display(Reading { symbols: [16, 17, 17, 17], ..Reading::default() }));
        assert_eq!(a.sound(0), Sound::Mask); // the chip beeps now
        assert!(a.wake() && !a.wake() && !a.silent());
        a.set_silent(true);
        a.set_cable(true);
        assert!(!a.silent());
        a.set_silent(true);
        assert!(a.silent()); // a mode that works with the cable in
        let mut a = App::new(Settings::default());
        a.set_cable(true);
        a.set_silent(true);
        assert!(!a.silent()); // the warning stays
    }

    #[test]
    fn empty_battery() {
        let mut a = App::new(Settings::default());
        let mut n = |mv, charging, times: u32| (0..times).any(|_| a.battery_empty(&Inputs { battery_mv: mv, charging }));
        assert!(!n(3410, false, 100) && !n(3390, true, 100) && !n(0, false, 100));
        assert!(!n(3405, false, 4) && !n(3500, false, 1) && !n(3300, false, 4)); // a dip under load
        assert!(n(3300, false, 1));
    }

    #[test]
    fn resends_mode_until_chip_confirms() {
        use crate::meter::Reading;
        let saved = Settings { mode: 3, ..Settings::default() }; // resistance
        let mut a = App::new(saved);
        assert_eq!(a.take_command(), Some(Mode::Ohm.command()));
        // chip was still booting: it announces AUTO and shows its AUTO screen
        a.on_frame(Frame::Event(Mode::Auto as u8));
        let auto = Frame::Display(Reading { symbols: [10, 11, 12, 13], ..Reading::default() });
        for _ in 0..3 {
            assert!(!a.on_frame(auto));
        }
        assert_eq!(a.mode(), Mode::Ohm);
        assert_eq!(a.take_command(), Some(Mode::Ohm.command())); // resent
        a.on_frame(Frame::Event(Mode::Ohm as u8));
        assert!(!a.on_frame(auto)); // the first one after the change is made up
        assert!(a.on_frame(auto)); // confirmed: readings are shown again
    }

    #[test]
    fn keeps_last_value_while_chip_changes_range() {
        use crate::meter::Reading;
        let mut a = App::new(Settings { mode: 1, ..Settings::default() });
        confirm(&mut a);
        let v = Reading { symbols: [0, 9, 9, 7], decimal_after: 1, unit: 6, ..Reading::default() };
        assert!(a.on_frame(Frame::Display(v)));
        let blank = Reading { symbols: [17; 4], ..Reading::default() };
        assert!(!a.on_frame(Frame::Display(blank)));
        assert_eq!(a.reading, Some(v));
    }

    #[test]
    fn relative_ranges_and_prefixes() {
        assert_eq!(difference((1001, 100, 6), (9990, 1000, 6)), (2, 100, 6));
        assert_eq!(difference((9990, 1000, 6), (1001, 100, 6)), (-20, 1000, 6));
        assert_eq!(difference((1000, 1000, 6), (995, 1, 7)), (5, 1000, 6));
        assert_eq!(difference((999, 1, 11), (1, 1, 12)), (-1, 1000, 12));
        assert_eq!(difference((1, 1, 13), (500, 1, 12)), (1, 1, 13)); // half up
        assert_eq!(difference((1, 1, 11), (9999, 1, 13)), (-9999, 1, 13));
        assert_eq!(difference((1, 1000, 6), (9999, 1, 6)), (-9999, 1, 6));
    }

    #[test]
    fn fahrenheit_relative_zero_and_quantity_change() {
        let mut a = App::new(Settings { fahrenheit: true, ..Settings::default() });
        confirm(&mut a);
        let r = Reading { symbols: [0, 2, 0, 0], decimal_after: 3, unit: 21, ..Reading::default() };
        a.on_frame(Frame::Display(r));
        assert_eq!(a.prepare_value(&r).text.as_str(), "68.0");
        a.key(Key::UpLong);
        assert_eq!(a.prepare_value(&r).text.as_str(), "0.0");
        let next = Reading { symbols: [0, 2, 1, 0], ..r };
        assert_eq!(a.prepare_value(&next).text.as_str(), "1.8");
        a.on_frame(Frame::Display(Reading { unit: 6, ..next }));
        assert_eq!(a.rel, None);
    }

    #[test]
    fn hold_freezes_only_the_display() {
        let mut a = App::new(Settings { own_continuity: true, ..Settings::default() });
        for (mode, off, on, hz) in [(Mode::Diode, [17, 0, 14, 17], [0, 0, 0, 3], 2700)] {
            a.set_mode(mode);
            confirm(&mut a);
            let r = Reading { symbols: off, decimal_after: 1, ..Reading::default() };
            let active = Reading { symbols: on, ..r };
            a.on_frame(Frame::Display(r));
            a.key(Key::Up);
            assert!(!a.on_frame(Frame::Display(active)));
            assert_eq!(a.sound(0), Sound::Tone { hz });
            assert_eq!(a.reading, Some(r));
            a.key(Key::Up);
            assert_eq!(a.reading, Some(active));
            a.key(Key::Up);
            assert!(!a.on_frame(Frame::Display(r)));
            assert_eq!(a.sound(0), Sound::Mask);
            assert_eq!(a.reading, Some(active));
        }
    }

    #[test]
    fn partial_refresh_matches_full_frame() {
        let mut a = App::new(Settings::default());
        let mut inp = Inputs::default();
        let mut pixels = std::vec![0u16; 320 * 240];
        let mut expected = pixels.clone();
        let mut panel = crate::Panel::new();
        let mut paint = |a: &App, inp: &Inputs, rows, screen: &mut [u16]| {
            panel.render(&mut [0; crate::STRIP_PIXELS], rows, a.renderer(inp), |px, x, y, w, _| {
                for (r, row) in px.chunks(w as usize).enumerate() {
                    let at = ((y + r as i32) * W + x) as usize;
                    screen[at..at + w as usize].copy_from_slice(row);
                }
            });
        };
        a.set_mode(Mode::DcV);
        a.set_mode(Mode::Ohm);
        confirm(&mut a);
        paint(&a, &inp, (0, 240), &mut pixels);
        for (symbols, decimal_after) in [([9, 9, 9, 0], 1), ([1, 0, 0, 1], 2), ([17, 0, 14, 17], 0)] {
            assert!(a.on_frame(Frame::Display(Reading { symbols, decimal_after, unit: 11, ..Reading::default() })));
            inp.charging = !inp.charging;
            a.step_anim();
            for rows in [STATUS_ROWS, READING_ROWS, CAROUSEL_ROWS] {
                paint(&a, &inp, rows, &mut pixels);
            }
            a.draw(&mut Canvas::new(&mut expected, 0, W, 0, crate::H), &inp);
            assert!(pixels == expected);
        }
    }

    #[test]
    fn own_sounds() {
        use crate::meter::Reading;
        let mut a = App::new(Settings { own_ncv: true, own_continuity: true, ..Settings::default() });
        assert_eq!(a.sound(0), Sound::Free); // AUTO: the chip's own sounds
        a.set_mode(Mode::Ncv);
        confirm(&mut a);
        assert_eq!(a.sound(0), Sound::Mask); // no field
        a.on_frame(Frame::Display(Reading { symbols: [16, 16, 16, 16], ..Reading::default() }));
        assert_eq!(a.sound(7), Sound::Tone { hz: 4000 }); // full scale: continuous
        a.set_mode(Mode::Diode);
        confirm(&mut a);
        a.on_frame(Frame::Display(Reading { symbols: [0, 0, 0, 3], decimal_after: 1, unit: 6, ..Reading::default() }));
        assert_eq!(a.sound(0), Sound::Tone { hz: 2700 }); // 0.003 V: shorted
        a.on_frame(Frame::Display(Reading { symbols: [17, 0, 14, 17], decimal_after: 2, unit: 6, ..Reading::default() }));
        assert_eq!(a.sound(0), Sound::Mask); // open: "0L"
        let b = App::new(Settings { remember_mode: false, mode: 3, ..Settings::default() });
        assert_eq!(b.mode(), Mode::Auto);
    }

    #[test]
    fn cable_pauses_live_circuit_modes() {
        let volt = |n| Frame::Display(Reading { symbols: [1, 2, 3, n], decimal_after: 2, unit: 6, ..Reading::default() });
        let mut a = App::new(Settings { mode: 1, own_continuity: true, ..Settings::default() });
        a.take_command();
        confirm(&mut a);
        assert!(a.on_frame(volt(1)));
        a.key(Key::Back); // in the menu when the cable goes in
        assert!(a.set_cable(true));
        assert!(!a.set_cable(true));
        assert!(!a.in_menu() && a.paused());
        // the buzzer must not be held for as long as the cable is in: that keeps current in its coil
        assert_eq!((a.take_command(), a.sound(0)), (None, Sound::Free));
        assert!(!a.on_frame(volt(2)), "readings must not be shown");
        for k in [Key::Back, Key::Ok, Key::Left, Key::LeftLong, Key::RightLong, Key::Up, Key::UpLong] {
            assert!(!a.key(k) && a.mode() == Mode::DcV, "{k:?}");
        }
        assert!(a.set_cable(false));
        assert_eq!(a.reading, None);
        assert_eq!(a.take_command(), Some(Mode::DcV.command())); // same mode again
        confirm(&mut a);
        assert!(a.on_frame(volt(3)));
    }

    #[test]
    fn dangerous_voltage_with_the_cable_in() {
        let frame = |symbols, unit| Frame::Display(Reading { symbols, decimal_after: if unit == 6 { 3 } else { 0 }, unit, ..Reading::default() });
        let (mains, low) = (frame([2, 2, 0, 0], 6), frame([0, 2, 9, 9], 6)); // 220.0 V, 29.9 V
        let alarm = |a: &App| (0..40).any(|t| a.sound(t) == Sound::Tone { hz: 2700 }) && (0..40).any(|t| a.sound(t) == Sound::Free);
        for m in [Mode::Auto, Mode::DcV, Mode::AcV] {
            let mut a = App::new(Settings::default());
            a.select(m);
            confirm(&mut a);
            a.on_frame(mains);
            assert!(!a.danger, "no cable, no danger");
            a.set_cable(true);
            assert!(a.on_frame(mains) && alarm(&a), "{}", m.name(true));
            assert!(!a.on_frame(mains), "drawn once");
            assert!(a.on_frame(low) && !alarm(&a));
            assert!(!a.on_frame(frame([2, 2, 0, 0], 7)), "millivolts");
            assert!(a.on_frame(frame([17, 0, 14, 17], 6)) && alarm(&a), "over range");
            assert!(a.key(Key::Down) && !alarm(&a), "another mode");
            a.select(m);
            assert_eq!(a.mode(), Mode::Temp);
        }
        let mut a = App::new(Settings::default());
        a.select(Mode::Live);
        confirm(&mut a);
        a.set_cable(true);
        assert!(!a.on_frame(frame([14, 14, 14, 14], 1)));
        assert!(a.on_frame(frame([13, 1, 1, 1], 1)) && alarm(&a));
        assert!(a.set_cable(false) && !alarm(&a));
    }

    #[test]
    fn protection_from_the_cable_can_be_switched_off() {
        let volt = Frame::Display(Reading { symbols: [2, 2, 0, 1], decimal_after: 3, unit: 6, ..Reading::default() });
        let mut old = Settings { usb_guard: false, ..Settings::default() }.to_bytes();
        assert!(!Settings::from_bytes(&old).unwrap().usb_guard);
        old[7] = 0; // saved by an older version
        assert!(Settings::from_bytes(&old).unwrap().usb_guard);
        let mut a = App::new(Settings { mode: 1, ..Settings::default() });
        a.key(Key::Back);
        for _ in 0..4 {
            a.key(Key::Up);
        }
        assert_eq!(a.item(a.sel).1, "Защита при USB");
        assert!(a.key(Key::Ok) && !a.s.usb_guard);
        a.key(Key::Back);
        a.select(Mode::DcV);
        confirm(&mut a);
        a.set_cable(true);
        // everything works as without the cable
        assert!(!a.paused() && a.on_frame(volt) && a.reading.is_some());
        assert_eq!(a.sound(0), Sound::Free);
        a.select(Mode::AcV);
        assert_eq!(a.mode(), Mode::AcV);
        // the PC does not switch the protection while the cable is in
        a.set_settings(Settings::default());
        assert!(!a.s.usb_guard);
        // no recording: writing the flash would disturb USB
        a.key(Key::Back);
        a.sel = 0;
        assert!(a.in_menu() && !a.key(Key::Ok) && a.screen == Screen::Menu);
        // back on with the cable in: at once, out of the menu
        a.sel = 12;
        assert!(a.key(Key::Ok) && a.s.usb_guard && a.paused() && !a.in_menu());
        assert!(!a.key(Key::Back) && !a.in_menu());
        // the same through "reset settings"
        a.set_cable(false);
        a.set_settings(Settings { usb_guard: false, ..Settings::default() });
        a.set_cable(true);
        a.key(Key::Back);
        a.sel = 13;
        a.key(Key::Ok);
        a.key(Key::Right);
        assert!(a.key(Key::Ok) && a.paused() && !a.in_menu());
    }

    #[test]
    fn cable_keeps_modes_for_parts_without_power() {
        let temp = |n| Frame::Display(Reading { symbols: [0, 0, 2, n], unit: 21, ..Reading::default() });
        let mut a = App::new(Settings { mode: 1, ..Settings::default() });
        a.set_cable(true);
        let mut seen = std::vec![];
        for k in [Key::Down, Key::Down, Key::Down, Key::Right, Key::Right, Key::Right, Key::Right, Key::Down] {
            assert!(a.key(k) && !a.paused());
            assert_eq!(a.take_command(), Some(a.mode().command()));
            confirm(&mut a);
            seen.push(a.mode());
        }
        assert_eq!(seen, [Mode::Temp, Mode::Ncv, Mode::Temp, Mode::Ohm, Mode::Cap, Mode::Diode, Mode::Ohm, Mode::Temp]);
        assert!(a.on_frame(temp(1)));
        for k in [Key::Ok, Key::Left, Key::LeftLong, Key::RightLong, Key::Back] {
            assert!(!a.key(k) && a.mode() == Mode::Temp, "{k:?}");
        }
        // pulling the cable out does not interrupt it
        assert!(a.set_cable(false));
        assert_eq!(a.take_command(), None);
        assert!(a.on_frame(temp(2)));
        assert!(a.set_cable(true) && a.on_frame(temp(3)));
        for m in MODES {
            let dead = matches!(m, Mode::Temp | Mode::Ncv | Mode::Ohm | Mode::Cap | Mode::Diode);
            assert_eq!(m.without_power(), dead, "{}", m.name(true));
        }
    }

    /// Erased words, enough for `pages`.
    struct Mem(std::vec::Vec<u32>);
    impl crate::log::Store for Mem {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn read(&self, i: usize) -> u32 {
            self.0[i]
        }
        fn write(&mut self, i: usize, w: u32) -> bool {
            self.0[i] = w;
            true
        }
    }

    #[test]
    fn recording_from_the_menu() {
        let mut m = Mem(std::vec![!0; 64 * 10]);
        let mut a = App::new(Settings { mode: 1, ..Settings::default() });
        a.log.attach(&m);
        confirm(&mut a);
        for k in [Key::Back, Key::Ok, Key::Down, Key::Left, Key::Up] {
            assert!(a.key(k)); // menu, "Запись", interval: one back is 0.2 s
        }
        assert_eq!(STEPS[a.s.log_step as usize], 20);
        a.tick(500);
        a.key(Key::Ok);
        assert!(a.log.recording() && a.screen == Screen::Measure);
        let v = Reading { symbols: [1, 2, 3, 4], decimal_after: 2, unit: 6, ..Reading::default() };
        a.tick(501); // nothing received yet
        a.on_frame(Frame::Display(Reading { symbols: [1, 1, 1, 1], ..v }));
        a.key(Key::Up); // HOLD freezes the screen, not the recording
        a.on_frame(Frame::Display(v));
        for t in [520, 540, 599, 700] {
            a.tick(t); // the reading of 501 is too old at 700
            a.log.flush(&mut m);
        }
        let p = crate::log::pack(&v);
        assert_eq!(m.0[4..15], [1 << 30, p, p, p, p, 1 << 30, 1 << 30, 1 << 30, 1 << 30, 1 << 30, 1 << 30]);
        assert_eq!(a.log_changed(), (true, false));
        assert_eq!(a.log_changed(), (false, false));
        a.tick(800);
        assert_eq!(a.log_changed(), (false, true));
        a.set_cable(true);
        assert!(!a.log.recording());
        a.set_cable(false);
        for k in [Key::Back, Key::Ok, Key::Up, Key::Ok, Key::Ok] {
            a.key(k); // "Очистить память", "Отмена" is preselected
        }
        assert!(!a.take_wipe());
        for k in [Key::Ok, Key::Right, Key::Ok] {
            a.key(k);
        }
        assert!(a.take_wipe() && !a.take_wipe());
    }

    #[test]
    fn log_rows_fit() {
        for label in ["Начать: был сбой памяти", "Начать: память полна", "Start: memory is full"] {
            assert!(LABEL_X + BODY.width(label) <= W - 28, "{label}");
        }
        for t in ["Измерения на паузе", "Measuring is paused"] {
            assert!(TITLE.width(t) <= W - 48, "{t}");
        }
        for t in CABLE_HINT.iter().flat_map(|(ru, en)| [ru, en]) {
            assert!(SMALL.width(t) <= W - 48, "{t}");
        }
        // status bar: mode name, then recording time, quiet icon, battery
        let icon = |i| ICON_FILL.ink(i).map_or(0, |(l, r, ..)| r - l) + STATUS_GAP;
        let right = STATUS_MARGIN + 34 + STATUS_GAP + icon(IC_NOTIFICATIONS_OFF) + SMALL.width("99:59:59") + 16;
        for m in MODES {
            for en in [false, true] {
                let end = STATUS_MARGIN + BODY.width(m.name(en));
                assert!(end + 4 <= W - right, "{}: ends at {end}, the recording mark starts at {}", m.name(en), W - right);
            }
        }
    }

    #[test]
    fn reset_needs_confirmation() {
        let mut a = App::new(Settings { brightness: 1, ..Settings::default() });
        a.key(Key::Back); // menu
        for _ in 0..13 {
            a.key(Key::Down); // "Сброс настроек"
        }
        a.key(Key::Ok);
        a.key(Key::Ok); // "Отмена" is preselected
        assert_eq!(a.s.brightness, 1);
        a.key(Key::Ok);
        a.key(Key::Right); // to "Да"
        a.key(Key::Ok);
        assert_eq!(a.s.brightness, Settings::default().brightness);
        assert!(a.confirm.is_none());
    }

    #[test]
    fn menu_labels_fit() {
        // every label must end at least 8 px before its control, in both languages and all values
        for english in [false, true] {
            for auto_off in 0..4 {
                for fahrenheit in [false, true] {
                    let a = App::new(Settings { english, auto_off, fahrenheit, ..Settings::default() });
                    for i in 0..ITEMS {
                        let (_, label, ctl) = a.item(i);
                        let end = LABEL_X + BODY.width(label);
                        let ctl_x = W - 28 - ctl.width();
                        assert!(end + 8 <= ctl_x, "{label:?}: label ends at {end}, control starts at {ctl_x}");
                    }
                }
            }
        }
    }

    #[test]
    fn games_flow() {
        let mut a = App::new(Settings::default());
        a.key(Key::Back); // menu
        for _ in 0..14 {
            a.key(Key::Down); // "Игры", the second to last row
        }
        a.key(Key::Ok);
        a.key(Key::Ok); // Snake: asks for the difficulty, medium preselected
        assert!(!a.in_game());
        a.key(Key::Down); // hard
        a.key(Key::Ok);
        assert!(a.in_game());
        assert_eq!(a.game.as_ref().map(|g| g.level()), Some(2));
        a.key(Key::Back); // leave the game
        a.key(Key::Ok);
        assert_eq!(a.level_sel, 2); // the last level is remembered
        a.key(Key::Back); // back to the list
        a.key(Key::Down);
        a.key(Key::Down); // 15 puzzle: no levels, starts at once
        a.key(Key::Ok);
        assert!(a.in_game());
        a.key(Key::Back);
        a.key(Key::Back);
        assert!(a.in_menu());
    }

    #[test]
    fn range_bar_is_symmetric_and_hidden_over_range() {
        // the widest full-scale label and the "0" fit above the bar with room between them
        let w = |t: &str| SMALL.ink(t).map_or(0, |(l, r, ..)| r - l);
        assert!(w("0") + 24 + w("10000 kHz") <= W - 2 * RANGE_X);
        // the bar stays above the card's rounded bottom (card ends at 184, corner radius 28)
        assert!(RANGE_Y + 4 <= 184 - 8);
        // the reading has as much air above (to the unit) as below (to the range labels)
        let (_, _, t, b) = HUGE.ink("0").unwrap();
        let label_top = RANGE_LABEL_Y + SMALL.ink("0").unwrap().2;
        let y = digits_y(true);
        assert!(((y + t - CHIPS_BOTTOM) - (label_top - (y + b))).abs() <= 1);
        assert!(y + b + 6 <= label_top, "the reading crowds the range labels");
        // no bar over range
        let ol = Reading { symbols: [17, 0, 14, 17], decimal_after: 2, unit: 13, ..Reading::default() };
        assert!(ol.is_overload());
        assert_eq!(ol.range(), None);
    }

    /// Draw `s` with `text_mid` at the centre of a small canvas and return its ink box centre.
    fn mid_of(f: &crate::font::Font, s: &str) -> (f32, f32) {
        let mut buf = [0u16; W as usize * 40];
        let mut c = Canvas::new(&mut buf, 0, W, 0, 40);
        c.text_mid(f, 100, 20, s, 0xFFFF);
        let (mut l, mut r, mut t, mut b) = (W, 0, 40, 0);
        for y in 0..40 {
            for x in 0..W {
                if c.buf[(y * W + x) as usize] != 0 {
                    (l, r, t, b) = (l.min(x), r.max(x + 1), t.min(y), b.max(y + 1));
                }
            }
        }
        ((l + r) as f32 / 2.0, (t + b) as f32 / 2.0)
    }

    #[test]
    fn icons_and_battery_digits_are_centred() {
        for s in ["100", "52", "7"] {
            let (x, y) = mid_of(&BATT, s);
            assert!((x - 100.0).abs() <= 0.5 && (y - 20.0).abs() <= 0.5, "{s}: centred at ({x}, {y})");
        }
        for icon in [IC_NOTIFICATIONS_OFF, IC_PAUSE, IC_BOLT] {
            let (x, y) = mid_of(&ICON_FILL, icon);
            assert!((x - 100.0).abs() <= 0.5 && (y - 20.0).abs() <= 0.5, "icon centred at ({x}, {y})");
        }
    }

    #[test]
    fn big_words_use_the_large_font() {
        for s in ["Фаза!", "Нет фазы", "Live!", "No live wire", "AUTO"] {
            assert!(s.chars().all(|ch| ch == ' ' || LARGE.glyph(ch).is_some()), "{s}");
            assert!(LARGE.width(s) <= W - 48, "{s} is wider than the card");
        }
    }

    #[test]
    fn defaults() {
        let d = Settings::default();
        assert!(!d.off_beep && d.quiet_switch && !d.english);
    }

    #[test]
    fn settings_roundtrip() {
        let s = Settings { brightness: 2, auto_off: 3, english: true, volume: 1, fahrenheit: true, mode: 5, own_ncv: true, range_bar: false, log_step: 2, ..Settings::default() };
        assert_eq!(Settings::from_bytes(&s.to_bytes()), Some(s));
        assert_eq!(Settings::from_bytes(&[3, 4, 2, 3, 0, 0, 9, 0]), None); // no such interval
        assert_eq!(Settings::from_bytes(&[0xFF; 8]), None); // erased flash
        assert_eq!(Settings::from_bytes(&[4, 2, 1, 1, 3, 0, 0, 1]), None); // v0.3 layout: reset to defaults
        // settings saved by v1.2.0 (bit 7 unused) keep the range bar on
        assert_eq!(Settings::from_bytes(&Settings::default().to_bytes()).map(|s| s.range_bar), Some(true));
        assert_eq!(Settings::default().to_bytes()[5] & 0x80, 0);
    }

    #[test]
    fn control_from_the_pc() {
        let mut a = App::new(Settings::default());
        // every mode directly, from a menu too, with the command for the chip
        for m in MODES {
            a.key(Key::Back);
            a.take_command();
            let same = a.mode() == m;
            a.select(m);
            assert_eq!((a.mode(), a.state()[0], a.state()[3]), (m, 0, m as u8));
            assert_eq!(a.take_command(), (!same).then(|| m.command()));
        }
        // the voltage key returns to the variant chosen from the PC
        a.select(Mode::AcV);
        a.select(Mode::Temp);
        a.key(Key::Right);
        assert_eq!(a.mode(), Mode::AcV);
        // settings: all but the mode
        let mut s = Settings { brightness: 1, english: true, volume: 1, auto_off: 3, ..Settings::default() };
        a.set_settings(s);
        s.mode = a.s.mode;
        assert_eq!(a.s, s);
        assert_eq!(Settings::from_bytes(a.state()[5..].try_into().unwrap()), Some(s));
        // every menu row and the dialogs show in the state
        a.key(Key::Back);
        for row in 0..ITEMS {
            assert_eq!(a.state()[..3], [1, row, 0]);
            a.key(Key::Down);
        }
        for _ in 0..13 {
            a.key(Key::Down);
        }
        a.key(Key::Ok);
        assert_eq!(a.state()[..3], [1, 13, 2]);
        a.key(Key::Right);
        assert_eq!(a.state()[2], 3);
        a.key(Key::Back);
        assert_eq!(a.state()[2], 0);
        // the cable keeps live circuits off
        a.set_cable(true);
        a.select(Mode::Temp);
        a.select(Mode::AcV);
        assert_eq!((a.mode(), a.state()[4] & 8), (Mode::Temp, 8));
    }

    #[test]
    fn mode_keys_send_commands() {
        let mut a = App::new(Settings::default());
        assert_eq!(a.take_command(), Some(Mode::Auto.command()));
        let press = |a: &mut App, k| {
            a.key(k);
            a.on_frame(Frame::Event(a.mode() as u8)); // chip confirms
            a.take_command();
            a.mode()
        };
        // right: V -> Ω -> C -> diode -> V, forward only
        let seq: std::vec::Vec<Mode> = (0..5).map(|_| press(&mut a, Key::Right)).collect();
        assert_eq!(seq, [Mode::DcV, Mode::Ohm, Mode::Cap, Mode::Diode, Mode::DcV]);
        assert_eq!(a.slots().1, 4); // all four cells on screen
        assert_eq!(press(&mut a, Key::RightLong), Mode::AcV); // held: DC <-> AC
        assert_eq!(press(&mut a, Key::Right), Mode::Ohm);
        assert_eq!(a.slots().0[0], Mode::AcV); // the voltage cell remembers AC
        assert_eq!(press(&mut a, Key::Right), Mode::Cap);
        assert_eq!(press(&mut a, Key::Right), Mode::Diode);
        assert_eq!(press(&mut a, Key::Right), Mode::AcV);
        // left: mA <-> A, held: DC <-> AC
        assert_eq!(press(&mut a, Key::Left), Mode::DcMa);
        assert_eq!(press(&mut a, Key::Left), Mode::DcA);
        assert_eq!(press(&mut a, Key::LeftLong), Mode::AcA);
        assert_eq!(press(&mut a, Key::Left), Mode::AcMa);
        assert_eq!(press(&mut a, Key::Down), Mode::Temp);
        assert_eq!(press(&mut a, Key::Left), Mode::AcMa); // back to the last current range
        assert_eq!(press(&mut a, Key::Ok), Mode::Auto);
        a.key(Key::Back);
        assert!(a.in_menu());
        // the chip reports a mode change of its own
        a.key(Key::Back);
        a.on_frame(Frame::Event(Mode::Ohm as u8));
        assert_eq!(a.mode(), Mode::Ohm);
    }
}
