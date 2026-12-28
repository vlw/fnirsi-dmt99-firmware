//! The first events after power-on, read over the cable with `T`: shows when the buzzer was masked and
//! what the measurement chip was doing meanwhile.
use crate::hw::timer;

const N: usize = 64;
static mut EVENTS: [(u32, u8, u8); N] = [(0, 0, 0); N];
static mut COUNT: usize = 0;

/// `kind`: C command sent, E chip event, D display frames began (1: mode not confirmed yet), M buzzer masked,
/// F buzzer free, O own tone, U cable. Later events are dropped once the list is full.
pub fn add(kind: u8, val: u8) {
    // SAFETY: single-threaded, no interrupts.
    unsafe {
        let repeated = COUNT > 0 && EVENTS[COUNT - 1].1 == b'D' && (kind, val) == (b'D', EVENTS[COUNT - 1].2);
        if COUNT < N && !repeated {
            EVENTS[COUNT] = (timer::now(), kind, val);
            COUNT += 1;
        }
    }
}

/// Time in 10 ms ticks since the timer was started, kind, value.
pub fn get(i: usize) -> Option<(u32, u8, u8)> {
    // SAFETY: as above.
    unsafe { (i < COUNT).then(|| EVENTS[i]) }
}
