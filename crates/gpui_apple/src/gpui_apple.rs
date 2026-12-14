//! Shared Apple platform support for GPUI.
//!
//! This crate contains the Metal renderer and GPU resource management shared
//! by GPUI's Apple platform backends.

#[cfg(target_os = "macos")]
mod metal_atlas;
#[cfg(target_os = "macos")]
pub mod metal_renderer;

#[cfg(any(test, target_os = "macos"))]
fn to_float2_bits(point: gpui::Point<f32>) -> u64 {
    let mut output = point.y.to_bits() as u64;
    output <<= 32;
    output |= point.x.to_bits() as u64;
    output
}

#[test]
fn metal_float2_stores_x_before_y_and_preserves_signed_zero() {
    assert_eq!(to_float2_bits(gpui::point(1., 0.)), 0x0000_0000_3f80_0000);
    assert_eq!(to_float2_bits(gpui::point(-0., 1.)), 0x3f80_0000_8000_0000);
}
