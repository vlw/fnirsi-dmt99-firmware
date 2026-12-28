//! Platform-independent UI: drawing into horizontal bands of an RGB565 screen, and the app itself.
//! Shared by the device firmware and the PC simulator.
#![cfg_attr(not(test), no_std)]

pub mod app;
pub mod games;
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

/// Mix `fg` over `bg` with alpha 0..=255.
#[inline]
pub fn blend(bg: u16, fg: u16, a: u32) -> u16 {
    if a >= 255 {
        return fg;
    }
    if a == 0 {
        return bg;
    }
    let ia = 255 - a;
    let mix = |b: u32, f: u32| {
        let t = f * a + b * ia + 128;
        (t + (t >> 8)) >> 8
    };
    let r = mix((bg as u32 >> 11) & 31, (fg as u32 >> 11) & 31);
    let g = mix((bg as u32 >> 5) & 63, (fg as u32 >> 5) & 63);
    let b = mix(bg as u32 & 31, fg as u32 & 31);
    ((r << 11) | (g << 5) | b) as u16
}

/// A rectangular tile of the screen: columns `x0 .. x0 + stride`, rows `y0 .. y0 + rows`.
/// The whole scene is drawn once per tile; everything outside is clipped.
pub struct Canvas<'a> {
    pub buf: &'a mut [u16],
    pub x0: i32,
    pub y0: i32,
    pub stride: i32,
    pub rows: i32,
    /// Horizontal clip range `[from, to)`, always within `[x0, x0 + stride]`.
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

/// Fast 16-bit slice fill writing two pixels per store on aligned 32-bit chunks.
#[inline]
fn fill_u16(dst: &mut [u16], c: u16) {
    let (pre, mid, suf) = unsafe { dst.align_to_mut::<u32>() };
    for p in pre {
        *p = c;
    }
    let pair = (c as u32) | ((c as u32) << 16);
    mid.fill(pair);
    for p in suf {
        *p = c;
    }
}

impl Canvas<'_> {
    #[inline]
    fn x_bounds(&self) -> (i32, i32) {
        (self.clip.0.max(self.x0), self.clip.1.min(self.x0 + self.stride))
    }

    /// Darken the band towards black by `a` (0..=255), e.g. a scrim behind a dialog.
    pub fn dim(&mut self, a: u32) {
        let ia = 255 - a;
        for p in self.buf.iter_mut() {
            let v = *p as u32;
            let r = { let t = ((v >> 11) & 31) * ia + 128; (t + (t >> 8)) >> 8 };
            let g = { let t = ((v >> 5) & 63) * ia + 128; (t + (t >> 8)) >> 8 };
            let b = { let t = (v & 31) * ia + 128; (t + (t >> 8)) >> 8 };
            *p = ((r << 11) | (g << 5) | b) as u16;
        }
    }

    pub fn clear(&mut self, c: u16) {
        fill_u16(self.buf, c);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u16) {
        let (cx0, cx1) = self.x_bounds();
        let (x0, x1) = (x.max(cx0), (x + w).min(cx1));
        if x0 >= x1 {
            return;
        }
        let (y0, y1) = (y.max(self.y0), (y + h).min(self.y0 + self.rows));
        let (lx0, lx1) = ((x0 - self.x0) as usize, (x1 - self.x0) as usize);
        for yy in y0..y1 {
            let row = ((yy - self.y0) * self.stride) as usize;
            fill_u16(&mut self.buf[row + lx0..row + lx1], c);
        }
    }

    /// Anti-aliased rounded rectangle; `r` is clamped to half the shorter side.
    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u16) {
        let (cx0, cx1) = self.x_bounds();
        if x + w <= cx0 || x >= cx1 {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        let (ry0, ry1) = (y.max(self.y0), (y + h).min(self.y0 + self.rows));
        if ry0 >= ry1 {
            return;
        }
        let outer_lim = (r * 16 + 8) as u32;
        let outer_d2 = outer_lim * outer_lim;
        let inner_lim = r * 16 - 7;
        let inner_d2 = if inner_lim > 0 { (inner_lim as u32) * (inner_lim as u32) } else { 0 };
        for yy in ry0..ry1 {
            let in_top = yy < y + r;
            let in_bot = yy >= y + h - r;
            if !in_top && !in_bot {
                self.fill_rect(x, yy, w, 1, c);
                continue;
            }
            // distance (in 1/16 px) from pixel centre to the corner circle centre, per column
            let cy = if in_top { y + r } else { y + h - r };
            let dy = (yy * 16 + 8) - cy * 16;
            let dy2 = (dy * dy) as u32;
            let row_off = ((yy - self.y0) * self.stride) as usize;
            for side in 0..2 {
                let cx = if side == 0 { x + r } else { x + w - r };
                let (xs, xe) = if side == 0 { (x.max(cx0), (x + r).min(cx1)) } else { ((x + w - r).max(cx0), (x + w).min(cx1)) };
                for xx in xs..xe {
                    let dx = (xx * 16 + 8) - cx * 16;
                    let d2 = (dx * dx) as u32 + dy2;
                    if d2 >= outer_d2 {
                        continue;
                    }
                    let idx = row_off + (xx - self.x0) as usize;
                    if d2 < inner_d2 {
                        self.buf[idx] = c;
                    } else {
                        let d = isqrt(d2) as i32;
                        let cov = (r * 16 + 8 - d).clamp(0, 16) as u32;
                        if cov > 0 {
                            self.buf[idx] = blend(self.buf[idx], c, (cov * 255) >> 4);
                        }
                    }
                }
            }
            self.fill_rect(x + r, yy, w - 2 * r, 1, c);
        }
    }

    /// Draw `s` with its baseline at `y`.
    pub fn text(&mut self, f: &font::Font, x: i32, y: i32, s: &str, c: u16) {
        let (cx0, cx1) = self.x_bounds();
        let (cy0, cy1) = (self.y0, self.y0 + self.rows);
        if x - 8 >= cx1 || y - f.ascent as i32 - 8 >= cy1 || y + f.line as i32 <= cy0 {
            return;
        }
        for (b, pen) in f.layout(s) {
            if x + pen - 8 >= cx1 {
                break;
            }
            let (gx, gy) = (x + pen + b.x as i32, y + b.y as i32);
            if gy >= cy1 || gy + b.h as i32 <= cy0 || gx >= cx1 || gx + b.w as i32 <= cx0 {
                continue;
            }
            let r0 = (cy0 - gy).max(0);
            let r1 = (cy1 - gy).min(b.h as i32);
            let c0 = (cx0 - gx).max(0);
            let c1 = (cx1 - gx).min(b.w as i32);
            for row in r0..r1 {
                let row_off = ((gy + row - self.y0) * self.stride) as usize;
                for col in c0..c1 {
                    let a = f.alpha(b, col, row);
                    if a > 0 {
                        let idx = row_off + (gx + col - self.x0) as usize;
                        self.buf[idx] = if a >= 15 { c } else { blend(self.buf[idx], c, a * 17) };
                    }
                }
            }
        }
    }

    /// Text with its baseline at `y`, its ink centred horizontally on `cx`.
    pub fn text_centered(&mut self, f: &font::Font, cx: i32, y: i32, s: &str, c: u16) {
        let (cy0, cy1) = (self.y0, self.y0 + self.rows);
        if y - f.ascent as i32 - 8 >= cy1 || y + f.line as i32 <= cy0 {
            return;
        }
        let (l, r) = f.ink(s).map_or((0, f.width(s)), |(l, r, _, _)| (l, r));
        self.text(f, cx - (l + r) / 2, y, s, c);
    }

    /// Text with its baseline at `y`, its ink ending exactly at `rx`.
    pub fn text_right(&mut self, f: &font::Font, rx: i32, y: i32, s: &str, c: u16) {
        let (cx0, _) = self.x_bounds();
        let (cy0, cy1) = (self.y0, self.y0 + self.rows);
        if rx <= cx0 || y - f.ascent as i32 - 8 >= cy1 || y + f.line as i32 <= cy0 {
            return;
        }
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

/// Render a whole frame band by band; `flush(band, y0, rows)` sends each band to the screen.
pub fn render_frame(band: &mut [u16], draw: impl FnMut(&mut Canvas), flush: impl FnMut(&[u16], i32, i32)) {
    render_rows(band, (0, H), draw, flush)
}

/// Render only screen rows `from..to` (e.g. an animating strip).
pub fn render_rows(band: &mut [u16], (from, to): (i32, i32), mut draw: impl FnMut(&mut Canvas), mut flush: impl FnMut(&[u16], i32, i32)) {
    let rows = (band.len() as i32 / W).max(1);
    let mut y0 = from;
    while y0 < to {
        let n = rows.min(to - y0);
        let buf = &mut band[..(n * W) as usize];
        let mut c = Canvas { buf, x0: 0, y0, stride: W, rows: n, clip: (0, W) };
        draw(&mut c);
        flush(c.buf, y0, n);
        y0 += n;
    }
}

/// Render a rectangle in vertical strips along X (`from_x..to_x`) to race parallel to the ST7789 scanline.
pub fn render_cols(
    band: &mut [u16],
    (from_x, to_x): (i32, i32),
    (from_y, to_y): (i32, i32),
    mut draw: impl FnMut(&mut Canvas),
    mut flush: impl FnMut(&[u16], i32, i32, i32, i32),
) {
    let h = (to_y - from_y).max(1);
    let cols = (band.len() as i32 / h).max(1);
    let mut x0 = from_x;
    while x0 < to_x {
        let w = cols.min(to_x - x0);
        let buf = &mut band[..(w * h) as usize];
        let mut c = Canvas { buf, x0, y0: from_y, stride: w, rows: h, clip: (x0, x0 + w) };
        draw(&mut c);
        flush(c.buf, x0, from_y, w, h);
        x0 += w;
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
