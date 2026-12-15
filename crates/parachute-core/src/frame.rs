//! Frame processing: downscale + JPEG for the model, change detection, coordinate mapping.

use crate::types::{Frame, Point, Rect};
use crate::Result;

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
    pub fn to_screen(&self, x: f32, y: f32) -> Point {
        let _ = (x, y);
        todo!()
    }
    pub fn rect_to_model(&self, r: Rect) -> Rect {
        let _ = r;
        todo!()
    }
    pub fn point_to_model(&self, p: Point) -> Point {
        let _ = p;
        todo!()
    }
}

/// Downscale (SIMD, fast_image_resize) so the longest edge <= `max_edge`, convert BGRA→RGB, encode JPEG.
pub fn encode_for_model(frame: &Frame, max_edge: u32, quality: u8) -> Result<EncodedImage> {
    let _ = (frame, max_edge, quality);
    todo!()
}

pub fn data_url(jpeg: &[u8]) -> String {
    let _ = jpeg;
    todo!()
}

/// Fraction (0..=1) of sampled grid cells that differ between two frames of equal size.
pub fn change_ratio(a: &Frame, b: &Frame) -> f32 {
    let _ = (a, b);
    todo!()
}

/// Bounding box of changed regions between two equal-size frames (sampled), None if identical.
pub fn changed_bounds(a: &Frame, b: &Frame) -> Option<Rect> {
    let _ = (a, b);
    todo!()
}
