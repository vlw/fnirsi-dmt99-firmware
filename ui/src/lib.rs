//! Platform-independent UI: drawing into vertical strips of an RGB565 screen, and the app itself.
//! Shared by the device firmware and the PC simulator.
#![cfg_attr(not(test), no_std)]

pub mod app;
pub mod games;
pub mod log;
pub mod meter;
pub mod font;
pub mod font_data;

pub use font_data::{BATT, BODY, BRAND, HUGE, ICON, ICON_FILL, LARGE, SMALL, TITLE};

pub const W: i32 = 320;
pub const H: i32 = 240;

/// RGB565 from 8-bit channels.
pub const fn rgb(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

/// Red, green and blue of an RGB565 colour spread over 32 bits with room for a 5-bit multiply.
const SPREAD: u32 = 0x07E0_F81F;

#[inline(always)]
fn spread(c: u16) -> u32 {
    (c as u32 | (c as u32) << 16) & SPREAD
}

/// Mix the spread colour `fg` over `bg` with alpha 0..=32. No divisions: this runs per pixel.
#[inline(always)]
fn mix32(bg: u16, fg: u32, a: u32) -> u16 {
    let b = spread(bg);
    let v = b.wrapping_add(fg.wrapping_sub(b).wrapping_mul(a) >> 5) & SPREAD;
    (v | v >> 16) as u16
}

/// Mix `fg` over `bg` with alpha 0..=255.
pub fn blend(bg: u16, fg: u16, a: u32) -> u16 {
    mix32(bg, spread(fg), (a.min(255) * 32 + 127) / 255)
}

/// A rectangle of the screen: columns `x0 .. x0 + w`, rows `y0 .. y0 + rows`.
/// The whole scene is drawn once per rectangle; everything outside it is clipped.
pub struct Canvas<'a> {
    pub buf: &'a mut [u16],
    pub x0: i32,
    pub w: i32,
    pub y0: i32,
    pub rows: i32,
    /// Horizontal clip range `[from, to)`, within `x0 .. x0 + w`.
    pub clip: (i32, i32),
}

fn isqrt(n: u32) -> u32 {
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

fn fill16(d: &mut [u16], c: u16) {
    // SAFETY: any bit pattern is valid for both types.
    let (a, m, z) = unsafe { d.align_to_mut::<u32>() };
    a.fill(c);
    m.fill(c as u32 | (c as u32) << 16);
    z.fill(c);
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u16], x0: i32, w: i32, y0: i32, rows: i32) -> Self {
        Canvas { buf, x0, w, y0, rows, clip: (x0, x0 + w) }
    }

    /// Whether any part of the rows `y .. y + h` is on this canvas.
    pub fn sees_rows(&self, y: i32, h: i32) -> bool {
        y < self.y0 + self.rows && y + h > self.y0
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: u16, a: u32) {
        if x >= self.clip.0 && x < self.clip.1 && y >= self.y0 && y < self.y0 + self.rows {
            let i = ((y - self.y0) * self.w + x - self.x0) as usize;
            self.buf[i] = blend(self.buf[i], c, a);
        }
    }

    /// Darken the canvas towards black by `a` (0..=255), e.g. a scrim behind a dialog.
    pub fn dim(&mut self, a: u32) {
        let keep = 32 - (a.min(255) * 32 + 127) / 255;
        for p in self.buf.iter_mut() {
            let v = (spread(*p) * keep >> 5) & SPREAD;
            *p = (v | v >> 16) as u16;
        }
    }

    pub fn clear(&mut self, c: u16) {
        fill16(self.buf, c);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u16) {
        let (x0, x1) = (x.max(self.clip.0), (x + w).min(self.clip.1));
        let (y0, y1) = (y.max(self.y0), (y + h).min(self.y0 + self.rows));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let from = ((y0 - self.y0) * self.w + x0 - self.x0) as usize;
        let n = (x1 - x0) as usize;
        if n == self.w as usize {
            return fill16(&mut self.buf[from..from + n * (y1 - y0) as usize], c);
        }
        for row in self.buf[from..].chunks_mut(self.w as usize).take((y1 - y0) as usize) {
            fill16(&mut row[..n], c);
        }
    }

    /// Anti-aliased rounded rectangle; `r` is clamped to half the shorter side.
    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u16) {
        if !self.sees_rows(y, h) || x >= self.clip.1 || x + w <= self.clip.0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        self.fill_rect(x, y + r, w, h - 2 * r, c);
        // squared distances (1/16 px) at which a pixel is fully inside / fully outside the corner arc
        let (full, none) = (((r * 16 - 8).max(0)).pow(2), (r * 16 + 8).pow(2));
        for k in 0..r {
            // row k from the outer edge, at the top and at the bottom
            let (top, bot) = (y + k, y + h - 1 - k);
            if !self.sees_rows(top, 1) && !self.sees_rows(bot, 1) {
                continue;
            }
            let dy = (r - k) * 16 - 8;
            let mut inset = r;
            for i in 0..r {
                let dx = (r - i) * 16 - 8;
                let d2 = dx * dx + dy * dy;
                if d2 >= none {
                    continue;
                }
                if d2 <= full {
                    inset = i; // everything further in is covered too
                    break;
                }
                let cov = (r * 16 + 8 - isqrt(d2 as u32) as i32).clamp(0, 16) as u32;
                for yy in [top, bot] {
                    self.put(x + i, yy, c, cov * 255 / 16);
                    self.put(x + w - 1 - i, yy, c, cov * 255 / 16);
                }
            }
            self.fill_rect(x + inset, top, w - 2 * inset, 1, c);
            self.fill_rect(x + inset, bot, w - 2 * inset, 1, c);
        }
    }

    /// Draw `s` with its baseline at `y`.
    pub fn text(&mut self, f: &font::Font, x: i32, y: i32, s: &str, c: u16) {
        /// 4-bit glyph alpha to 0..=32
        const A32: [u8; 16] = [0, 2, 4, 6, 9, 11, 13, 15, 17, 19, 21, 23, 26, 28, 30, 32];
        let fg = spread(c);
        for (b, pen) in f.layout(s) {
            let (gx, gy, gw) = (x + pen + b.x as i32, y + b.y as i32, b.w as i32);
            let (c0, c1) = ((self.clip.0 - gx).max(0), (self.clip.1 - gx).min(gw));
            let (r0, r1) = ((self.y0 - gy).max(0), (self.y0 + self.rows - gy).min(b.h as i32));
            if c0 >= c1 {
                continue;
            }
            for row in r0..r1 {
                let mut i = b.off as usize * 2 + (row * gw + c0) as usize;
                let from = ((gy + row - self.y0) * self.w + gx + c0 - self.x0) as usize;
                for p in &mut self.buf[from..from + (c1 - c0) as usize] {
                    let v = f.data[i / 2];
                    let a = if i % 2 == 0 { v >> 4 } else { v & 15 };
                    i += 1;
                    match a {
                        0 => {}
                        15 => *p = c,
                        a => *p = mix32(*p, fg, A32[a as usize] as u32),
                    }
                }
            }
        }
    }

    /// Text with its baseline at `y`, its ink centred horizontally on `cx`.
    pub fn text_centered(&mut self, f: &font::Font, cx: i32, y: i32, s: &str, c: u16) {
        let (l, r) = f.ink(s).map_or((0, f.width(s)), |(l, r, _, _)| (l, r));
        self.text(f, cx - (l + r) / 2, y, s, c);
    }

    /// Text with its baseline at `y`, its ink ending exactly at `rx`.
    pub fn text_right(&mut self, f: &font::Font, rx: i32, y: i32, s: &str, c: u16) {
        let r = f.ink(s).map_or(f.width(s), |(_, r, _, _)| r);
        self.text(f, rx - r, y, s, c);
    }

    /// Text (or an icon) whose ink is centred on (cx, cy) both ways.
    pub fn text_mid(&mut self, f: &font::Font, cx: i32, cy: i32, s: &str, c: u16) {
        if let Some((l, r, t, b)) = f.ink(s) {
            self.text(f, cx - (l + r) / 2, cy - (t + b) / 2, s, c);
        }
    }
}

/// Width of the vertical strips the screen is rendered in. The panel refreshes along the long side
/// (x), so strips written left to right follow its beam instead of cutting across it.
pub const STRIP: i32 = 32;
/// Height of the tiles compared with what is already on the panel.
pub const TILE: i32 = 8;
/// Pixels in the largest strip: the size of the drawing buffer.
pub const STRIP_PIXELS: usize = (STRIP * H) as usize;
const COLS: usize = (W / STRIP) as usize;
const TILES: usize = (H / TILE) as usize;

/// What the panel shows, as one checksum per tile. Only tiles that change are sent.
pub struct Panel {
    sums: [[u32; TILES]; COLS],
}

fn checksum(px: &[u16]) -> u32 {
    px.chunks_exact(2).fold(0x811C_9DC5, |h: u32, p| (h ^ (p[0] as u32 | (p[1] as u32) << 16)).wrapping_mul(0x9E37_79B1).rotate_left(13))
}

impl Panel {
    /// Nothing known about the panel: the first render sends everything.
    pub const fn new() -> Self {
        Panel { sums: [[0; TILES]; COLS] }
    }

    /// Render screen rows `from..to` strip by strip; `push(pixels, x, y, w, h)` gets the changed parts.
    pub fn render(&mut self, buf: &mut [u16], (from, to): (i32, i32), mut draw: impl FnMut(&mut Canvas), mut push: impl FnMut(&[u16], i32, i32, i32, i32)) {
        let (t0, t1) = (from.max(0) / TILE, (to.min(H) + TILE - 1) / TILE);
        let (y0, rows) = (t0 * TILE, (t1 - t0) * TILE);
        if rows <= 0 {
            return;
        }
        for col in 0..COLS {
            let x0 = col as i32 * STRIP;
            let mut c = Canvas::new(&mut buf[..(STRIP * rows) as usize], x0, STRIP, y0, rows);
            draw(&mut c);
            let mut run: Option<usize> = None;
            for t in 0..=(t1 - t0) as usize {
                let at = |t: usize| t * (TILE * STRIP) as usize;
                let changed = t < (t1 - t0) as usize && {
                    let new = checksum(&c.buf[at(t)..at(t + 1)]);
                    core::mem::replace(&mut self.sums[col][t0 as usize + t], new) != new
                };
                match (changed, run) {
                    (true, None) => run = Some(t),
                    (false, Some(r)) => {
                        push(&c.buf[at(r)..at(t)], x0, y0 + r as i32 * TILE, STRIP, (t - r) as i32 * TILE);
                        run = None;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Fixed-capacity string for formatting numbers without alloc.
pub struct Txt<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Txt<N> {
    pub fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> core::fmt::Write for Txt<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        let n = b.len().min(N - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    /// The author's original corner formula, kept as the reference for the fast one.
    fn slow_coverage(r: i32, i: i32, k: i32) -> u32 {
        let (dx, dy) = (i * 16 + 8 - r * 16, k * 16 + 8 - r * 16);
        (r * 16 + 8 - isqrt((dx * dx + dy * dy) as u32) as i32).clamp(0, 16) as u32
    }

    #[test]
    fn round_rect_matches_the_reference() {
        for r in [1, 2, 5, 8, 13, 18, 28] {
            let (w, h) = (2 * r + 7, 2 * r + 5);
            let mut buf = vec![0u16; (W * H) as usize];
            Canvas::new(&mut buf, 0, W, 0, H).round_rect(10, 20, w, h, r, 0xFFFF);
            for k in 0..h {
                for i in 0..w {
                    let (ci, ck) = (i.min(w - 1 - i), k.min(h - 1 - k));
                    let cov = if ci < r && ck < r { slow_coverage(r, ci, ck) } else { 16 };
                    assert_eq!(buf[((20 + k) * W + 10 + i) as usize], blend(0, 0xFFFF, cov * 255 / 16), "r {r} at {i},{k}");
                }
            }
            assert_eq!(buf.iter().filter(|&&p| p != 0).count() as i32 <= w * h, true);
        }
    }

    #[test]
    fn blend_reaches_both_ends() {
        for (bg, fg) in [(0u16, 0xFFFFu16), (0x1234, 0xFEDC), (0xFFFF, 0)] {
            assert_eq!(blend(bg, fg, 0), bg);
            assert_eq!(blend(bg, fg, 255), fg);
        }
    }

    /// Strips put together must equal the same scene drawn at once, and only changes are sent.
    #[test]
    fn panel_sends_exactly_what_changed() {
        let scene = |n: i32| move |c: &mut Canvas| {
            c.clear(0x1111);
            c.round_rect(12, 36, W - 24, 148, 28, 0x2222);
            c.text(&BODY, 40 + n, 100, "9.97 kΩ", 0xFFFF);
        };
        let (mut panel, mut buf, mut shown) = (Panel::new(), vec![0u16; STRIP_PIXELS], vec![0u16; (W * H) as usize]);
        let mut sent = 0;
        for (n, rows) in [(0, (0, H)), (0, (0, H)), (3, (72, 110)), (0, (0, H))] {
            let before = sent;
            panel.render(&mut buf, rows, scene(n), |px, x, y, w, h| {
                assert_eq!(px.len() as i32, w * h);
                for r in 0..h {
                    let at = ((y + r) * W + x) as usize;
                    shown[at..at + w as usize].copy_from_slice(&px[(r * w) as usize..((r + 1) * w) as usize]);
                }
                sent += px.len();
            });
            let mut whole = vec![0u16; (W * H) as usize];
            scene(n)(&mut Canvas::new(&mut whole, 0, W, 0, H));
            assert!(shown == whole, "step {n} differs from the scene");
            match (n, before) {
                (0, 0) => assert_eq!(sent, (W * H) as usize),
                (0, _) if rows == (0, H) && before == (W * H) as usize => assert_eq!(sent, before, "nothing changed, nothing to send"),
                _ => assert!(sent - before < (W * H / 8) as usize, "a small change sent {} px", sent - before),
            }
        }
    }
}
