//! Frame processing: downscale + JPEG for the model, change detection, coordinate mapping.

use crate::types::{Frame, Point, Rect};
use crate::Result;
use anyhow::{anyhow, Context};
use base64::Engine;
use fast_image_resize as fr;

/// An image ready to send, plus the mapping back to screen coordinates.
#[derive(Clone, Debug)]
pub struct EncodedImage {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub map: ModelSpace,
}

/// Maps model-space (screenshot pixel) coordinates to virtual-screen physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelSpace {
    pub origin: Point,
    /// screen px per model px (>= 1.0 when downscaled).
    pub scale: f32,
    pub model_width: u32,
    pub model_height: u32,
}

impl ModelSpace {
    /// Identity-ish mapping for a frame that is sent at `model_w x model_h`.
    pub fn for_frame(frame: &Frame, model_width: u32, model_height: u32) -> Self {
        let scale = if model_width == 0 { 1.0 } else { frame.width as f32 / model_width as f32 };
        Self { origin: frame.origin, scale, model_width, model_height }
    }

    /// Model point → screen point. Clamped to the captured area so a slightly-off
    /// coordinate from the model never lands on another monitor.
    pub fn to_screen(&self, x: f32, y: f32) -> Point {
        let mw = self.model_width.max(1) as f32;
        let mh = self.model_height.max(1) as f32;
        let x = if x.is_finite() { x.clamp(0.0, mw - 1.0) } else { 0.0 };
        let y = if y.is_finite() { y.clamp(0.0, mh - 1.0) } else { 0.0 };
        // Map pixel centres: model pixel i covers screen [i*s, (i+1)*s).
        let sx = ((x + 0.5) * self.scale - 0.5).round() as i32;
        let sy = ((y + 0.5) * self.scale - 0.5).round() as i32;
        let max_x = (mw * self.scale).round() as i32 - 1;
        let max_y = (mh * self.scale).round() as i32 - 1;
        Point::new(self.origin.x + sx.clamp(0, max_x.max(0)), self.origin.y + sy.clamp(0, max_y.max(0)))
    }

    pub fn rect_to_model(&self, r: Rect) -> Rect {
        let s = if self.scale > 0.0 { self.scale } else { 1.0 };
        let x0 = ((r.x - self.origin.x) as f32 / s).round() as i32;
        let y0 = ((r.y - self.origin.y) as f32 / s).round() as i32;
        let x1 = ((r.x + r.w - self.origin.x) as f32 / s).round() as i32;
        let y1 = ((r.y + r.h - self.origin.y) as f32 / s).round() as i32;
        Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }

    pub fn point_to_model(&self, p: Point) -> Point {
        let s = if self.scale > 0.0 { self.scale } else { 1.0 };
        Point::new(
            ((p.x - self.origin.x) as f32 / s).round() as i32,
            ((p.y - self.origin.y) as f32 / s).round() as i32,
        )
    }

    /// Model-space rect covering the whole screenshot.
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.model_width as i32, self.model_height as i32)
    }
}

/// Target size so that the longest edge is <= `max_edge` (never upscales).
pub fn fit_size(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if max_edge == 0 || longest <= max_edge || longest == 0 {
        return (width.max(1), height.max(1));
    }
    let s = max_edge as f64 / longest as f64;
    let w = ((width as f64 * s).round() as u32).clamp(1, max_edge);
    let h = ((height as f64 * s).round() as u32).clamp(1, max_edge);
    (w, h)
}

/// Tightly packed BGRA copy of the frame (drops row padding), borrowed when already packed.
fn packed_bgra(frame: &Frame) -> Result<std::borrow::Cow<'_, [u8]>> {
    let row = frame.width as usize * 4;
    let stride = frame.stride as usize;
    let h = frame.height as usize;
    if stride < row {
        return Err(anyhow!("frame stride {stride} < row bytes {row}"));
    }
    if frame.bgra.len() < stride * h.saturating_sub(1) + row {
        return Err(anyhow!("frame buffer too small"));
    }
    if stride == row {
        return Ok(std::borrow::Cow::Borrowed(&frame.bgra[..row * h]));
    }
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        out.extend_from_slice(&frame.bgra[y * stride..y * stride + row]);
    }
    Ok(std::borrow::Cow::Owned(out))
}

/// Downscale (SIMD, fast_image_resize) so the longest edge <= `max_edge`, encode JPEG.
pub fn encode_for_model(frame: &Frame, max_edge: u32, quality: u8) -> Result<EncodedImage> {
    if frame.width == 0 || frame.height == 0 {
        return Err(anyhow!("empty frame"));
    }
    if frame.width > u16::MAX as u32 || frame.height > u16::MAX as u32 {
        return Err(anyhow!("frame too large for JPEG"));
    }
    let src = packed_bgra(frame)?;
    let (w, h) = fit_size(frame.width, frame.height, max_edge);

    let resized: std::borrow::Cow<'_, [u8]> = if (w, h) == (frame.width, frame.height) {
        src
    } else {
        let src_img = fr::images::ImageRef::new(frame.width, frame.height, &src, fr::PixelType::U8x4)
            .map_err(|e| anyhow!("source image: {e:?}"))?;
        let mut dst = fr::images::Image::new(w, h, fr::PixelType::U8x4);
        let mut resizer = fr::Resizer::new();
        // Hamming: bilinear cost, sharper text than bilinear on downscale.
        let opts = fr::ResizeOptions::new().resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Hamming));
        resizer.resize(&src_img, &mut dst, &opts).map_err(|e| anyhow!("resize: {e:?}"))?;
        std::borrow::Cow::Owned(dst.into_vec())
    };

    let mut jpeg = Vec::with_capacity((w * h / 4) as usize);
    let mut enc = jpeg_encoder::Encoder::new(&mut jpeg, quality.clamp(1, 100));
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    enc.encode(&resized, w as u16, h as u16, jpeg_encoder::ColorType::Bgra)
        .context("jpeg encode")?;

    Ok(EncodedImage { jpeg, width: w, height: h, map: ModelSpace::for_frame(frame, w, h) })
}

pub fn data_url(jpeg: &[u8]) -> String {
    let mut s = String::with_capacity(23 + jpeg.len() * 4 / 3 + 4);
    s.push_str("data:image/jpeg;base64,");
    base64::engine::general_purpose::STANDARD.encode_string(jpeg, &mut s);
    s
}

const CELL: u32 = 16;
/// Per-channel difference below this is treated as noise (dithering, cursor blink AA, compression).
const NOISE: i32 = 12;

#[inline]
fn px(frame: &Frame, x: u32, y: u32) -> [u8; 3] {
    let i = (y as usize) * frame.stride as usize + (x as usize) * 4;
    let b = &frame.bgra;
    if i + 2 < b.len() { [b[i], b[i + 1], b[i + 2]] } else { [0, 0, 0] }
}

#[inline]
fn differs(a: [u8; 3], b: [u8; 3]) -> bool {
    (0..3).any(|c| (a[c] as i32 - b[c] as i32).abs() > NOISE)
}

/// Visit each grid cell; `f(cell_rect, changed)`. Samples 5 points per cell.
fn for_each_cell(a: &Frame, b: &Frame, mut f: impl FnMut(Rect, bool)) {
    let w = a.width.min(b.width);
    let h = a.height.min(b.height);
    let mut cy = 0;
    while cy < h {
        let ch = CELL.min(h - cy);
        let mut cx = 0;
        while cx < w {
            let cw = CELL.min(w - cx);
            let pts = [
                (cx + cw / 2, cy + ch / 2),
                (cx + cw / 4, cy + ch / 4),
                (cx + 3 * cw / 4, cy + ch / 4),
                (cx + cw / 4, cy + 3 * ch / 4),
                (cx + 3 * cw / 4, cy + 3 * ch / 4),
            ];
            let changed = pts.iter().any(|&(x, y)| differs(px(a, x, y), px(b, x, y)));
            f(Rect::new(cx as i32, cy as i32, cw as i32, ch as i32), changed);
            cx += CELL;
        }
        cy += CELL;
    }
}

/// Fraction (0..=1) of sampled grid cells that differ between two frames of equal size.
pub fn change_ratio(a: &Frame, b: &Frame) -> f32 {
    if a.width != b.width || a.height != b.height {
        return 1.0;
    }
    let (mut total, mut changed) = (0u32, 0u32);
    for_each_cell(a, b, |_, c| {
        total += 1;
        changed += c as u32;
    });
    if total == 0 { 0.0 } else { changed as f32 / total as f32 }
}

/// Bounding box of changed regions between two equal-size frames (sampled), None if identical.
/// The rect is in frame pixel coordinates (relative to the frame's top-left).
pub fn changed_bounds(a: &Frame, b: &Frame) -> Option<Rect> {
    if a.width != b.width || a.height != b.height {
        return Some(Rect::new(0, 0, a.width.max(b.width) as i32, a.height.max(b.height) as i32));
    }
    let mut acc: Option<(i32, i32, i32, i32)> = None;
    for_each_cell(a, b, |r, c| {
        if c {
            let (x0, y0, x1, y1) = acc.unwrap_or((r.x, r.y, r.x + r.w, r.y + r.h));
            acc = Some((x0.min(r.x), y0.min(r.y), x1.max(r.x + r.w), y1.max(r.y + r.h)));
        }
    });
    acc.map(|(x0, y0, x1, y1)| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// Whether the pixels in `area` (virtual-screen px) changed between two captures, ignoring
/// JPEG-scale noise and a blinking caret: more than 2% of the patch (at least 12 pixels) must
/// differ by over 32 in a channel. A different capture geometry always counts as changed.
pub fn patch_changed(a: &Frame, b: &Frame, area: Rect) -> bool {
    if a.width != b.width || a.height != b.height || a.origin != b.origin {
        return true;
    }
    let bounds = Rect::new(a.origin.x, a.origin.y, a.width as i32, a.height as i32);
    let Some(r) = area.intersect(&bounds) else { return false };
    let (x0, y0) = ((r.x - a.origin.x) as usize, (r.y - a.origin.y) as usize);
    let mut differing = 0usize;
    for y in y0..y0 + r.h as usize {
        let ra = &a.bgra[y * a.stride as usize + x0 * 4..][..r.w as usize * 4];
        let rb = &b.bgra[y * b.stride as usize + x0 * 4..][..r.w as usize * 4];
        differing += ra
            .chunks_exact(4)
            .zip(rb.chunks_exact(4))
            .filter(|(p, q)| p[..3].iter().zip(&q[..3]).any(|(u, v)| u.abs_diff(*v) > 32))
            .count();
    }
    differing > ((r.w * r.h) as usize / 50).max(12)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    fn frame(w: u32, h: u32, stride: u32, fill: u8) -> Frame {
        Frame {
            width: w,
            height: h,
            stride,
            bgra: Arc::new(vec![fill; (stride * h) as usize]),
            origin: Point::new(100, 50),
            seq: 1,
            captured_at: Instant::now(),
            cursor: None,
        }
    }

    #[test]
    fn patch_change_ignores_a_caret_but_not_a_new_control() {
        let a = frame(200, 100, 800, 10);
        let target = Rect::new(100 + 20, 50 + 20, 80, 30);
        let mut caret = a.clone();
        paint(&mut caret, Rect::new(30, 25, 2, 20), 250);
        assert!(!patch_changed(&a, &caret, target));
        let mut replaced = a.clone();
        paint(&mut replaced, Rect::new(20, 20, 40, 30), 250);
        assert!(patch_changed(&a, &replaced, target));
        // Outside the patch does not matter.
        assert!(!patch_changed(&a, &replaced, Rect::new(100 + 150, 50 + 60, 20, 20)));
    }

    fn paint(f: &mut Frame, r: Rect, v: u8) {
        let stride = f.stride as usize;
        let buf = Arc::make_mut(&mut f.bgra);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let i = y as usize * stride + x as usize * 4;
                buf[i..i + 3].fill(v);
            }
        }
    }

    #[test]
    fn fit_never_upscales_and_keeps_aspect() {
        assert_eq!(fit_size(1280, 720, 1366), (1280, 720));
        assert_eq!(fit_size(2560, 1440, 1280), (1280, 720));
        assert_eq!(fit_size(1440, 2560, 1280), (720, 1280));
        assert_eq!(fit_size(3840, 2160, 0), (3840, 2160));
    }

    #[test]
    fn encodes_jpeg_with_mapping() {
        let f = frame(2560, 1440, 2560 * 4 + 64, 200); // padded stride
        let img = encode_for_model(&f, 1280, 80).unwrap();
        assert_eq!((img.width, img.height), (1280, 720));
        assert_eq!(&img.jpeg[..2], &[0xFF, 0xD8]);
        assert!((img.map.scale - 2.0).abs() < 1e-6);
        assert!(data_url(&img.jpeg).starts_with("data:image/jpeg;base64,/9j/"));
    }

    #[test]
    fn model_space_round_trip_and_clamp() {
        let m = ModelSpace { origin: Point::new(100, 50), scale: 2.0, model_width: 1280, model_height: 720 };
        let p = m.to_screen(640.0, 360.0);
        assert_eq!(p, Point::new(100 + 1281, 50 + 721));
        assert_eq!(m.point_to_model(p), Point::new(641, 361));
        // Out of range clamps inside the monitor.
        assert_eq!(m.to_screen(-20.0, 5000.0), Point::new(101, 50 + 1439));
        assert_eq!(m.to_screen(f32::NAN, 0.0).x, 101);
        let r = m.rect_to_model(Rect::new(300, 250, 200, 100));
        assert_eq!(r, Rect::new(100, 100, 100, 50));
        let id = ModelSpace { origin: Point::default(), scale: 1.0, model_width: 100, model_height: 100 };
        assert_eq!(id.to_screen(10.0, 20.0), Point::new(10, 20));
    }

    #[test]
    fn change_detection() {
        let a = frame(320, 200, 320 * 4, 10);
        let mut b = a.clone();
        assert_eq!(change_ratio(&a, &b), 0.0);
        assert_eq!(changed_bounds(&a, &b), None);
        // Tiny noise is ignored.
        paint(&mut b, Rect::new(0, 0, 320, 200), 15);
        assert_eq!(changed_bounds(&a, &b), None);
        let mut c = a.clone();
        paint(&mut c, Rect::new(40, 40, 30, 20), 250);
        let r = changed_bounds(&a, &c).unwrap();
        assert!(r.x <= 40 && r.y <= 40 && r.x + r.w >= 70 && r.y + r.h >= 60, "{r:?}");
        let ratio = change_ratio(&a, &c);
        assert!(ratio > 0.0 && ratio < 0.1);
    }
}
