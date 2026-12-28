//! Bare-register drivers for the DMT-99 (CH32V303RCT6). Pin map and sequences follow the stock
//! V2.4 firmware (cross-checked against its disassembly) and smhgzll's hardware notes.
#![allow(dead_code)]

#[inline(always)]
pub fn rd(a: u32) -> u32 {
    unsafe { (a as *const u32).read_volatile() }
}
#[inline(always)]
pub fn wr(a: u32, v: u32) {
    unsafe { (a as *mut u32).write_volatile(v) }
}
#[inline(always)]
pub fn modify(a: u32, clear: u32, set: u32) {
    wr(a, (rd(a) & !clear) | set)
}

const RCC: u32 = 0x4002_1000;
const RCC_CTLR: u32 = RCC;
const RCC_CFGR0: u32 = RCC + 0x04;
const RCC_INTR: u32 = RCC + 0x08;
const RCC_APB2PCENR: u32 = RCC + 0x18;
const RCC_APB1PCENR: u32 = RCC + 0x1C;

const GPIOA: u32 = 0x4001_0800;
const GPIOB: u32 = 0x4001_0C00;
const GPIOC: u32 = 0x4001_1000;
const INDR: u32 = 0x08;
const OUTDR: u32 = 0x0C;
const BSHR: u32 = 0x10;
const BCR: u32 = 0x14;

const TIM2: u32 = 0x4000_0000;
const TIM8: u32 = 0x4001_3400;
const ADC1: u32 = 0x4001_2400;
const STK: u32 = 0xE000_F000;
const PFIC_CFGR: u32 = 0xE000_E048;

// GPIO CNF/MODE nibbles
const OUT_PP: u32 = 0x3;
const AF_PP: u32 = 0xB;
const IN_PULL: u32 = 0x8;
const IN_FLOAT: u32 = 0x4;
const ANALOG: u32 = 0x0;

#[link_section = ".text.early.code"]
fn pin_mode(port: u32, pin: u32, mode: u32) {
    let reg = port + if pin < 8 { 0 } else { 4 };
    let sh = (pin % 8) * 4;
    modify(reg, 0xF << sh, mode << sh);
}

#[link_section = ".text.early.code"]
/// Busy-wait in milliseconds, the same SysTick sequence as the stock firmware (HCLK/8 = 18 MHz). Feeds the watchdog.
pub fn delay_ms(ms: u32) {
    if ms == 0 {
        return;
    }
    watchdog::feed();
    modify(STK + 0x04, 1, 0);
    wr(STK + 0x10, 18_000 * ms);
    wr(STK + 0x14, 0);
    modify(STK, 0, 0x10);
    modify(STK, 0, 0x21);
    while rd(STK + 0x04) & 1 == 0 {}
    modify(STK, 1, 0);
}

pub mod clock {
    use super::*;

    /// 8 MHz HSE x18 = 144 MHz, APB1 72 MHz; register for register as stock SystemInit.
    #[link_section = ".text.early.code"]
    pub fn init() {
        modify(RCC_CTLR, 0, 1);
        wr(RCC_CFGR0, rd(RCC_CFGR0) & 0xF0FF_0000);
        wr(RCC_CTLR, rd(RCC_CTLR) & 0xFEF6_FFFF);
        wr(RCC_CTLR, rd(RCC_CTLR) & 0xFFFB_FFFF);
        wr(RCC_CFGR0, rd(RCC_CFGR0) & 0xFF80_FFFF);
        wr(RCC_INTR, 0x009F_0000);
        modify(RCC_CTLR, 0, 1 << 16); // HSEON
        let mut n = 0;
        while rd(RCC_CTLR) & (1 << 17) == 0 && n < 0x1000 {
            n += 1;
        }
        if rd(RCC_CTLR) & (1 << 17) != 0 {
            modify(RCC_CFGR0, 0, 0x400); // HPRE /1, PPRE2 /1, PPRE1 /2
            modify(RCC_CFGR0, 0x003F_0000, 0x003D_0000); // PLL from HSE, x18
        } else {
            modify(RCC_CTLR, 1 << 16, 0); // no crystal: HSI/2 x18 = 72 MHz, delays run 2x long
            modify(RCC_CFGR0, 0, 0x400);
            modify(RCC_CFGR0, 0x003F_0000, 0x003C_0000);
        }
        modify(RCC_CTLR, 0, 1 << 24); // PLLON
        while rd(RCC_CTLR) & (1 << 25) == 0 {}
        modify(RCC_CFGR0, 3, 2); // SW = PLL
        while rd(RCC_CFGR0) & 0xC != 0x8 {}
        // GPIOA/B/C, AFIO, ADC1, TIM8; TIM2
        modify(RCC_APB2PCENR, 0, 1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 9 | 1 << 13);
        modify(RCC_APB1PCENR, 0, 1);
    }

    /// Restart through the bootloader (PFIC system reset).
    #[link_section = ".text.early.code"]
    pub fn reset() -> ! {
        wr(PFIC_CFGR, 0xBEEF_0000 | 1 << 7);
        loop {}
    }
}

pub mod power {
    use super::*;

    /// PC1 high holds the power supply on.
    #[link_section = ".text.early.code"]
    pub fn hold() {
        wr(GPIOC + BSHR, 1 << 1); // set the level before switching to output: no glitch low
        pin_mode(GPIOC, 1, OUT_PP);
    }

    #[link_section = ".text.early.code"]
    pub fn off() -> ! {
        super::buzzer::off();
        super::lcd::fill(0);
        super::backlight::set(100);
        wr(GPIOC + BCR, 1 << 1);
        // Still running means USB power: wait for the power key, then restart.
        while rd(GPIOC + INDR) & (1 << 2) == 0 {
            delay_ms(50);
        }
        while rd(GPIOC + INDR) & (1 << 2) != 0 {
            delay_ms(50);
        }
        super::clock::reset()
    }
}

pub mod watchdog {
    //! The independent watchdog. The power key and the power latch are software, so a firmware that hangs shows an old
    //! reading and cannot be switched off. The reset lets go of the latch: on the battery the meter goes off, on the cable
    //! it starts afresh. Once started, only a reset stops it.
    use super::*;

    const IWDG: u32 = 0x4000_3000;

    /// 8 s by its own oscillator of 40 kHz, which may be anything from 25 to 60 kHz: 5 to 13 s.
    pub fn start() {
        wr(IWDG, 0xCCCC);
        wr(IWDG, 0x5555); // the next two may be written
        wr(IWDG + 0x04, 6); // clock / 256
        wr(IWDG + 0x08, 1250);
        let mut n = 0;
        while rd(IWDG + 0x0C) & 3 != 0 && n < 1_000_000 {
            n += 1; // they take a few periods of the slow oscillator
        }
        feed();
    }

    #[inline(always)]
    pub fn feed() {
        wr(IWDG, 0xAAAA);
    }
}

pub mod backlight {
    use super::*;

    /// TIM8 CH1 on PC6, 300 Hz PWM2; `compare` 0 = full brightness, 100 = off (stock values).
    #[link_section = ".text.early.code"]
    pub fn set(compare: u32) {
        pin_mode(GPIOC, 6, AF_PP);
        wr(TIM8 + 0x28, 4799); // PSC
        wr(TIM8 + 0x2C, 100); // ATRLR
        modify(TIM8 + 0x18, 0xFF, 0x78); // CH1: PWM2, preload
        wr(TIM8 + 0x34, compare);
        modify(TIM8 + 0x20, 0, 1); // CC1E
        modify(TIM8 + 0x44, 0, 1 << 15); // MOE
        if rd(TIM8) & 1 == 0 {
            wr(TIM8, 1 << 7);
            wr(TIM8 + 0x14, 1); // UG: load PSC
            wr(TIM8, 1 << 7 | 1);
        }
    }
}

pub mod buzzer {
    use super::*;

    /// TIM2 CH2 on PA1, 3.75 kHz PWM2 (stock tone); `duty` out of 384 (191 = stock loudness).
    pub fn on(duty: u32) {
        tone(3750, duty);
    }

    /// Tone of `hz` (timer clock 1.44 MHz); `duty` out of 384 keeps loudness comparable across pitches.
    pub fn tone(hz: u32, duty: u32) {
        let period = 1_440_000 / hz.max(100);
        let on_ticks = (duty.min(192) * period / 384).max(1);
        wr(TIM2 + 0x28, 99);
        wr(TIM2 + 0x2C, period - 1);
        modify(TIM2 + 0x18, 0xFF00, 0x7800); // CH2: PWM2, preload
        wr(TIM2 + 0x38, period - on_ticks);
        modify(TIM2 + 0x20, 0, 1 << 4); // CC2E
        wr(TIM2, 1 << 7);
        wr(TIM2 + 0x14, 1);
        wr(TIM2, 1 << 7 | 1);
        pin_mode(GPIOA, 1, AF_PP);
    }

    #[link_section = ".text.early.code"]
    pub fn off() {
        wr(TIM2, 0);
        wr(GPIOA + BCR, 1 << 1);
        pin_mode(GPIOA, 1, OUT_PP); // PWM2 with compare 0 would hold the line high
    }

    /// Hold the buzzer driver permanently on: the measurement chip, which shares the buzzer,
    /// then cannot make it oscillate, so its mode-change beep is silenced. Keep it short
    /// (the coil draws DC while held) and end it with `off()`.
    #[link_section = ".text.early.code"]
    pub fn hold() {
        modify(RCC_APB2PCENR, 0, 1 << 2); // may run before clock::init
        wr(TIM2, 0);
        wr(GPIOA + BSHR, 1 << 1);
        pin_mode(GPIOA, 1, OUT_PP);
    }

}

pub mod battery {
    use super::*;

    pub fn init() {
        pin_mode(GPIOC, 0, ANALOG);
        pin_mode(GPIOA, 8, IN_FLOAT);
        modify(RCC_CFGR0, 0, 3 << 14); // ADC clock PCLK2/8
        modify(ADC1 + 0x0C, 7, 7); // ch10 sample time 239.5 cycles
        wr(ADC1 + 0x2C, 0); // one conversion
        wr(ADC1 + 0x34, 10); // ch10 first
        wr(ADC1 + 0x08, 1); // ADON
        delay_ms(1);
        modify(ADC1 + 0x08, 0, 1 << 3); // RSTCAL
        while rd(ADC1 + 0x08) & (1 << 3) != 0 {}
        modify(ADC1 + 0x08, 0, 1 << 2); // CAL
        while rd(ADC1 + 0x08) & (1 << 2) != 0 {}
        modify(ADC1 + 0x08, 0, 7 << 17 | 1 << 20); // SWSTART trigger
    }

    fn sample() -> u32 {
        modify(ADC1 + 0x08, 0, 1 << 22);
        let mut n = 0;
        while rd(ADC1) & 2 == 0 {
            n += 1;
            if n > 100_000 {
                return 0;
            }
        }
        rd(ADC1 + 0x4C) & 0xFFF
    }

    /// Stock conversion: mV = raw * 6600 / 4096 (3.3 V reference, 1:2 divider).
    pub fn millivolts() -> u32 {
        let raw = (0..16).map(|_| sample()).sum::<u32>() / 16;
        raw * 6600 >> 12
    }

    pub fn charging() -> bool {
        rd(GPIOA + INDR) & (1 << 8) != 0
    }
}

pub mod keys {
    use super::*;
    use ui::app::Key;
    use crate::timing::held_ticks;

    pub enum Event {
        Key(Key),
        Power,
    }

    // Stock event numbers: PC10=1 (down), PC11=2 (up), PC9=3 (right), PC12=4 (left), PC8 short=5 / long=6, PC2=power.
    /// Auto-repeating keys.
    const REPEAT: [(u32, Key); 1] = [(10, Key::Down)];
    /// Keys with a short press (on release) and a long press (at the threshold).
    const DUAL: [(u32, Key, Key); 4] = [
        (11, Key::Up, Key::UpLong),
        (9, Key::Right, Key::RightLong),
        (12, Key::Left, Key::LeftLong),
        (8, Key::Ok, Key::Back),
    ];
    const POWER_PIN: u32 = 2;
    const LONG: u16 = 60; // x10 ms
    const REPEAT_AFTER: u16 = 45;
    const REPEAT_EVERY: u16 = 12;

    static mut HELD: [u16; 6] = [0; 6]; // repeat keys, then dual keys, then power
    static mut POWER_ARMED: bool = false;
    static mut INSTANT: bool = false;

    /// Games: arrows fire on press (no long-press variants); OK keeps short/long so it can exit.
    pub fn set_instant(on: bool) {
        unsafe { *core::ptr::addr_of_mut!(INSTANT) = on };
    }

    #[link_section = ".text.early.code"]
    pub fn init() {
        for pin in [2, 8, 9, 10, 11, 12] {
            wr(GPIOC + BSHR, 1 << pin); // pull-up
            pin_mode(GPIOC, pin, IN_PULL);
        }
    }

    /// The power key alone, for the screens shown when nothing else can run.
    #[link_section = ".text.early.code"]
    pub fn power_down() -> bool {
        rd(GPIOC + INDR) & (1 << POWER_PIN) == 0
    }

    /// Forget the keys that are down now until they are released.
    pub fn swallow() {
        // SAFETY: called only from the main loop.
        for h in unsafe { &mut *core::ptr::addr_of_mut!(HELD) } {
            if *h > 0 {
                *h = u16::MAX;
            }
        }
    }

    /// Call every 10 ms. Arrows auto-repeat; OK is a short press, holding OK is Back.
    pub fn poll(elapsed: u16) -> Option<Event> {
        // SAFETY: called only from the main loop.
        let held = unsafe { &mut *core::ptr::addr_of_mut!(HELD) };
        let armed = unsafe { &mut *core::ptr::addr_of_mut!(POWER_ARMED) };
        let low = !rd(GPIOC + INDR);
        let mut ev = None;
        for (i, &(pin, key)) in REPEAT.iter().enumerate() {
            if low & (1 << pin) != 0 {
                let old = held[i];
                held[i] = held_ticks(old, elapsed);
                let h = held[i];
                let repeats = |n: u16| n.saturating_sub(REPEAT_AFTER) / REPEAT_EVERY;
                if (old == 1 && h >= 2) || repeats(h) > repeats(old) {
                    ev = Some(Event::Key(key));
                }
            } else {
                held[i] = 0;
            }
        }
        let instant = unsafe { *core::ptr::addr_of!(INSTANT) };
        for (i, &(pin, short, long)) in DUAL.iter().enumerate() {
            let h = &mut held[REPEAT.len() + i];
            if instant && short != Key::Ok {
                if low & (1 << pin) != 0 {
                    *h = h.saturating_add(1);
                    if *h == 2 {
                        ev = Some(Event::Key(short));
                    }
                } else {
                    *h = 0;
                }
                continue;
            }
            if low & (1 << pin) != 0 {
                let old = *h;
                *h = held_ticks(old, elapsed);
                if old < LONG && *h >= LONG {
                    ev = Some(Event::Key(long));
                }
            } else {
                if (2..LONG).contains(h) {
                    ev = Some(Event::Key(short));
                }
                *h = 0;
            }
        }
        let h = &mut held[REPEAT.len() + DUAL.len()];
        if low & (1 << POWER_PIN) != 0 {
            let old = *h;
            *h = held_ticks(old, elapsed);
            if *armed && old < 30 && *h >= 30 {
                ev = Some(Event::Power);
            }
        } else {
            *h = 0;
            *armed = true; // the key that switched the meter on has been released
        }
        ev
    }
}

pub mod timer {
    //! Wall clock in 10 ms ticks from TIM3 counting at 10 kHz (as the stock firmware sets it up).
    //! The main loop's own counter cannot be used: a pass takes 10 ms plus however long drawing took.
    use super::*;

    const TIM3: u32 = 0x4000_0400;
    static mut LAST: u16 = 0;
    static mut CLOCK: crate::timing::Clock = crate::timing::Clock::new();

    pub fn init() {
        modify(RCC_APB1PCENR, 0, 1 << 1);
        wr(TIM3 + 0x28, 14_399); // 144 MHz timer clock / 14400 = 10 kHz
        wr(TIM3 + 0x2C, 0xFFFF);
        wr(TIM3 + 0x14, 1); // UG: load the prescaler
        wr(TIM3, 1); // CEN
    }

    /// Ticks of 10 ms since `init`. Call at least every 6.5 s (the counter wraps at 65536 / 10 kHz).
    pub fn now() -> u32 {
        // SAFETY: single-threaded.
        let last = unsafe { &mut *core::ptr::addr_of_mut!(LAST) };
        let clock = unsafe { &mut *core::ptr::addr_of_mut!(CLOCK) };
        let cnt = rd(TIM3 + 0x24) as u16;
        let ticks = clock.advance(cnt.wrapping_sub(*last));
        *last = cnt;
        ticks
    }
}

/// A serial port whose input lands in a DMA ring (circular), so the main loop can poll without interrupts.
pub struct Uart<const USART: u32, const CHANNEL: u32, const N: usize> {
    ring: [u8; N],
    tail: usize,
}

impl<const USART: u32, const CHANNEL: u32, const N: usize> Uart<USART, CHANNEL, N> {
    pub const fn new() -> Self {
        Uart { ring: [0; N], tail: 0 }
    }

    /// 8N1; clocks and pins are the caller's.
    pub fn start(&mut self, divisor: u32) {
        modify(RCC + 0x14, 0, 1); // DMA1 clock
        wr(USART + 0x08, divisor);
        wr(USART + 0x14, 1 << 6); // DMAR
        // channel: CFGR, CNTR +4, PADDR +8, MADDR +0xC
        wr(CHANNEL, 0);
        wr(CHANNEL + 0x04, N as u32);
        wr(CHANNEL + 0x08, USART + 0x04);
        wr(CHANNEL + 0x0C, core::ptr::addr_of!(self.ring) as u32);
        wr(CHANNEL, 2 << 12 | 1 << 7 | 1 << 5 | 1); // high priority, MINC, CIRC, EN
        wr(USART + 0x0C, 1 << 13 | 1 << 3 | 1 << 2); // UE, TE, RE
        self.tail = 0;
    }

    /// Stop writing into memory.
    pub fn stop(&self) {
        wr(CHANNEL, 0);
    }

    pub fn send(&self, bytes: &[u8]) {
        for &b in bytes {
            while rd(USART) & (1 << 7) == 0 {}
            wr(USART + 0x04, b as u32);
        }
        while rd(USART) & (1 << 6) == 0 {}
    }

    /// Bytes received since the last call.
    pub fn drain(&mut self, mut f: impl FnMut(u8)) {
        let head = (N - rd(CHANNEL + 0x04) as usize) % N;
        while self.tail != head {
            // SAFETY: the DMA only writes the ring; we only read behind its write index.
            f(unsafe { core::ptr::addr_of!(self.ring[self.tail]).read_volatile() });
            self.tail = (self.tail + 1) % N;
        }
    }
}

pub mod meter_uart {
    //! USART1 (PA9 TX, PA10 RX) at 9600 8N1 to the measurement chip, DMA1 channel 5.
    use super::*;

    static mut PORT: Uart<0x4001_3800, 0x4002_0058, 128> = Uart::new();

    fn port() -> &'static mut Uart<0x4001_3800, 0x4002_0058, 128> {
        // SAFETY: single-threaded, no interrupts; every use ends before the next one starts.
        unsafe { &mut *core::ptr::addr_of_mut!(PORT) }
    }

    pub fn init() {
        modify(RCC_APB2PCENR, 0, 1 << 14 | 1 << 2); // USART1, GPIOA
        pin_mode(GPIOA, 9, AF_PP);
        pin_mode(GPIOA, 10, IN_FLOAT);
        port().start(15_000); // 144 MHz / 9600
    }
    pub fn stop() {
        port().stop();
    }
    pub fn send(bytes: &[u8]) {
        port().send(bytes);
    }
    pub fn drain(f: impl FnMut(u8)) {
        port().drain(f);
    }
}

pub mod module_uart {
    //! USART3 at 460800 8N1 on the debug connector (TX PA13, RX PA14), DMA1 channel 3: the Bluetooth module.
    use super::*;

    const AFIO_PCFR1: u32 = 0x4001_0004;
    static mut PORT: Uart<0x4000_4800, 0x4002_0030, 256> = Uart::new();

    fn port() -> &'static mut Uart<0x4000_4800, 0x4002_0030, 256> {
        // SAFETY: as above.
        unsafe { &mut *core::ptr::addr_of_mut!(PORT) }
    }

    pub fn init() {
        modify(RCC_APB1PCENR, 0, 1 << 18);
        modify(AFIO_PCFR1, 7 << 24 | 3 << 4, 4 << 24 | 2 << 4); // debug port off, USART3 on PA13 and PA14
        wr(GPIOA + BSHR, 1 << 14);
        pin_mode(GPIOA, 14, IN_PULL); // up: quiet when no module is there
        pin_mode(GPIOA, 13, AF_PP);
        port().start(156); // 72 MHz / 460800
    }
    pub fn stop() {
        port().stop();
    }
    pub fn send(bytes: &[u8]) {
        port().send(bytes);
    }
    pub fn drain(f: impl FnMut(u8)) {
        port().drain(f);
    }
}

pub mod flash {
    //! Internal flash, written with the same sequence as the stock firmware.
    use super::*;

    const FLASH: u32 = 0x4002_2000;
    const KEYR: u32 = FLASH + 0x04;
    const STATR: u32 = FLASH + 0x0C;
    const CTLR: u32 = FLASH + 0x10;
    const ADDR: u32 = FLASH + 0x14;
    const MODEKEYR: u32 = FLASH + 0x24;
    /// bytes in a page of fast erasing and programming
    pub const PAGE: u32 = 0x100;
    /// what an erased word reads as
    pub const BLANK: u32 = 0xE339_E339;

    // Everything is inlined: `early::install` runs from RAM and may not call into the flash it replaces.
    #[inline(always)]
    fn wait() {
        while rd(STATR) & 1 != 0 {}
    }

    /// Run `f` with the flash writable. The bus clock is halved meanwhile, so a byte arriving from
    /// the measurement chip at that moment is garbled.
    #[inline(always)]
    pub fn unlocked(f: impl FnOnce()) {
        let cfgr = rd(RCC_CFGR0);
        modify(RCC_CFGR0, 0, 0x80); // HCLK = SYSCLK/2: required for flash writes above 120 MHz
        wr(KEYR, 0x4567_0123);
        wr(KEYR, 0xCDEF_89AB);
        wr(STATR, 0x31);
        f();
        modify(CTLR, 0, 0x80); // lock
        wr(RCC_CFGR0, (rd(RCC_CFGR0) & !0xF0) | (cfgr & 0xF0));
    }

    /// Erase 256 bytes (fast erase).
    #[inline(always)]
    pub fn erase_page(a: u32) {
        wait();
        wr(MODEKEYR, 0x4567_0123);
        wr(MODEKEYR, 0xCDEF_89AB);
        modify(CTLR, 0, 1 << 17);
        wr(ADDR, a);
        modify(CTLR, 0, 0x40);
        wait();
        modify(CTLR, 1 << 17, 0);
        modify(CTLR, 0, 1 << 15); // fast lock
    }

    /// Erase 4 KB (standard erase).
    #[inline(always)]
    pub fn erase_sector(a: u32) {
        wait();
        modify(CTLR, 0, 2);
        wr(ADDR, a);
        modify(CTLR, 0, 0x40);
        wait();
        modify(CTLR, 2, 0);
    }

    /// Program an erased page at once, with the sequence of the factory bootloader (its 0x220A). A half-word by `program`
    /// takes 2.2 ms on this chip, as it rewrites the whole page every time.
    #[inline(always)]
    pub fn program_page(a: u32, word: impl Fn(u32) -> u32) {
        wait();
        wr(MODEKEYR, 0x4567_0123);
        wr(MODEKEYR, 0xCDEF_89AB);
        modify(CTLR, 0, 1 << 16); // FTPG
        wait();
        while rd(STATR) & 2 != 0 {}
        let mut i = 0;
        while i < PAGE {
            unsafe { ((a + i) as *mut u32).write_volatile(word(i)) };
            while rd(STATR) & 2 != 0 {}
            i += 4;
        }
        modify(CTLR, 0, 1 << 21); // PGSTRT
        wait();
        modify(CTLR, 1 << 16, 0);
        modify(CTLR, 0, 1 << 15); // fast lock
    }

    /// Make the page at `a` hold `word(offset)`; `fast` as above or by half-words. False if it reads differently then.
    #[inline(always)]
    pub fn write_page(a: u32, word: impl Fn(u32) -> u32, fast: bool) -> bool {
        unlocked(|| {
            erase_page(a);
            if fast {
                return program_page(a, &word);
            }
            let mut i = 0;
            while i < PAGE {
                program(a + i, word(i) as u16);
                program(a + i + 2, (word(i) >> 16) as u16);
                i += 4;
            }
        });
        let (mut same, mut i) = (true, 0);
        while i < PAGE {
            same &= rd(a + i) == word(i);
            i += 4;
        }
        same
    }

    #[inline(always)]
    pub fn program(a: u32, v: u16) {
        wait();
        modify(CTLR, 0, 1); // PG
        unsafe { (a as *mut u16).write_volatile(v) };
        wait();
        modify(CTLR, 1, 0);
    }
}

pub mod log_flash {
    //! Recordings: 216 KB of internal flash the stock firmware leaves erased, after its settings page.
    use super::*;

    pub const START: u32 = 0x0804_1000;
    /// What follows tells the start-up code of an unfinished update, so it is not for recordings.
    pub const END: u32 = crate::early::STAGE_STATE;
    const SECTOR: u32 = 0x1000;

    pub struct Log;

    impl ui::log::Store for Log {
        fn len(&self) -> usize {
            ((END - START) / 4) as usize
        }
        fn read(&self, i: usize) -> u32 {
            rd(START + 4 * i as u32)
        }
        fn write(&mut self, i: usize, w: u32) -> bool {
            let a = START + 4 * i as u32;
            assert!((START..END).contains(&a));
            // high half last: it carries the bits that mark a record as written
            flash::unlocked(|| {
                flash::program(a, w as u16);
                flash::program(a + 2, (w >> 16) as u16);
            });
            rd(a) == w
        }
    }

    /// Erase everything, last sector first: if the power goes, what is left still starts at START.
    pub fn erase() {
        for a in (START..END).step_by(SECTOR as usize).rev() {
            if (a..a + SECTOR).step_by(4).any(|w| rd(w) != flash::BLANK) {
                flash::unlocked(|| flash::erase_sector(a));
            }
            timer::now(); // keeps counting through a long erase
            watchdog::feed();
        }
    }
}

pub mod settings_flash {
    //! Settings live in the stock settings page at 0x08040000 (256 bytes, fast erase), written
    //! with the same sequence as the stock firmware. Halfword 0 is kept non-zero so the stock
    //! firmware, if flashed back, treats the page as uninitialized and resets to its defaults.
    use super::*;

    const PAGE: u32 = 0x0804_0000;
    const MAGIC: u16 = 0xD99C;

    fn hw(i: u32) -> u16 {
        unsafe { ((PAGE + 2 * i) as *const u16).read_volatile() }
    }

    fn image(data: &[u8; 8]) -> [u16; 7] {
        let mut h = [1, MAGIC, 0, 0, 0, 0, 0];
        for i in 0..4 {
            h[2 + i] = data[2 * i] as u16 | (data[2 * i + 1] as u16) << 8;
        }
        h[6] = h[1..6].iter().fold(0x5A5A, |a, &x| a ^ x);
        h
    }

    pub fn load() -> Option<[u8; 8]> {
        let mut d = [0u8; 8];
        for i in 0..4 {
            let v = hw(2 + i as u32);
            d[2 * i] = v as u8;
            d[2 * i + 1] = (v >> 8) as u8;
        }
        let want = image(&d);
        (0..7).all(|i| hw(i as u32) == want[i]).then_some(d)
    }

    pub fn save(data: &[u8; 8]) {
        let img = image(data);
        if (0..7).all(|i| hw(i as u32) == img[i]) {
            return; // unchanged: spare the flash
        }
        flash::unlocked(|| {
            flash::erase_page(PAGE);
            for i in 0..128u32 {
                let v = if (i as usize) < img.len() { img[i as usize] } else { 0 };
                flash::program(PAGE + 2 * i, v);
            }
        });
    }
}

pub mod lcd {
    //! ST7789-family panel on a 16-bit 8080 bus: PB0..15 data, PC3 RESET, PC4 CS, PC5 D/C, PC13 WR.
    use super::*;

    const RST: u32 = 1 << 3;
    const CS: u32 = 1 << 4;
    const DC: u32 = 1 << 5;
    const RD: u32 = 1 << 7;
    const WR_: u32 = 1 << 13;

    // cmd, n, data... (stock V2.4 init table)
    #[link_section = ".text.early.data"]
    static INIT: [u8; 70] = [
        0x36, 1, 0x00, 0x3A, 1, 0x05, 0xB2, 5, 0x0C, 0x0C, 0x00, 0x33, 0x33, 0xB7, 1, 0x35, 0xBB, 1, 0x28,
        0xC0, 1, 0x2C, 0xC2, 1, 0x01, 0xC3, 1, 0x0B, 0xC4, 1, 0x20, 0xC6, 1, 0x0F, 0xD0, 2, 0xA4, 0xA1,
        0xE0, 14, 0xD0, 0x01, 0x08, 0x0F, 0x11, 0x2A, 0x36, 0x55, 0x44, 0x3A, 0x0B, 0x06, 0x11, 0x20,
        0xE1, 14, 0xD0, 0x02, 0x07, 0x0A, 0x0B, 0x18, 0x34, 0x43, 0x4A, 0x2B, 0x1B, 0x1C, 0x22, 0x1F,
    ];

    #[inline(always)]
    fn strobe() {
        wr(GPIOC + BCR, WR_);
        unsafe { core::arch::asm!("nop", "nop", "nop", "nop") };
        wr(GPIOC + BSHR, WR_);
        unsafe { core::arch::asm!("nop", "nop") };
    }

    #[link_section = ".text.early.code"]
    fn word(v: u16, data: bool) {
        wr(GPIOC + if data { BSHR } else { BCR }, DC);
        wr(GPIOC + BCR, CS);
        wr(GPIOB + OUTDR, v as u32);
        strobe();
        wr(GPIOC + BSHR, CS);
    }

    #[link_section = ".text.early.code"]
    fn cmd(c: u8, data: &[u8]) {
        word(c as u16, false);
        for &d in data {
            word(d as u16, true);
        }
    }

    #[link_section = ".text.early.code"]
    fn window(x0: u16, y0: u16, x1: u16, y1: u16) {
        cmd(0x2A, &[(x0 >> 8) as u8, x0 as u8, (x1 >> 8) as u8, x1 as u8]);
        cmd(0x2B, &[(y0 >> 8) as u8, y0 as u8, (y1 >> 8) as u8, y1 as u8]);
        word(0x2C, false);
    }

    #[link_section = ".text.early.code"]
    fn stream(px: impl Iterator<Item = u16>) {
        wr(GPIOC + BSHR, DC);
        wr(GPIOC + BCR, CS);
        for p in px {
            wr(GPIOB + OUTDR, p as u32);
            strobe();
        }
        wr(GPIOC + BSHR, CS);
    }

    #[link_section = ".text.early.code"]
    pub fn init() {
        wr(GPIOC + BSHR, RST | CS | DC | RD | WR_);
        for pin in [3, 4, 5, 7, 13] {
            pin_mode(GPIOC, pin, OUT_PP);
        }
        for pin in 0..16 {
            pin_mode(GPIOB, pin, OUT_PP);
        }
        delay_ms(10);
        wr(GPIOC + BCR, RST);
        delay_ms(20);
        wr(GPIOC + BSHR, RST);
        delay_ms(20);
        cmd(0x11, &[]); // sleep out
        delay_ms(120);
        // SAFETY: stays inside INIT; no slice indexing, whose panic path lies outside the early block.
        unsafe {
            let (mut p, end) = (INIT.as_ptr(), INIT.as_ptr().add(INIT.len()));
            while p < end {
                let n = p.add(1).read_volatile() as usize;
                word(p.read_volatile() as u16, false);
                for i in 0..n {
                    word(p.add(2 + i).read_volatile() as u16, true);
                }
                p = p.add(2 + n);
            }
        }
        cmd(0x29, &[]); // display on
        word(0x36, false); // landscape 320x240, as stock
        word(0x60, true);
        fill(0);
    }

    /// Display off, panel asleep. `init` wakes it up.
    pub fn sleep() {
        cmd(0x28, &[]);
        cmd(0x10, &[]);
    }

    #[link_section = ".text.early.code"]
    pub fn fill(color: u16) {
        window(0, 0, 319, 239);
        stream(core::iter::repeat(color).take(320 * 240));
    }

    /// One character 8 pixels wide, white on black; `bits` points at its rows.
    #[link_section = ".text.early.code"]
    pub fn glyph(x: u16, y: u16, bits: *const u8, rows: u32) {
        window(x, y, x + 7, y + rows as u16 - 1);
        // SAFETY: the caller passes a whole glyph.
        stream((0..rows * 8).map(|i| if unsafe { bits.add(i as usize / 8).read_volatile() } & 0x80 >> (i % 8) != 0 { 0xFFFF } else { 0 }));
    }

    /// Send a `w` x `h` rectangle with its top left corner at `x`, `y`.
    pub fn push(px: &[u16], x: i32, y: i32, w: i32, h: i32) {
        window(x as u16, y as u16, (x + w - 1) as u16, (y + h - 1) as u16);
        stream(px.iter().copied());
    }
}
