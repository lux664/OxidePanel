//! The OxidePanel icon artwork, as pixels. Pure and dependency-free on
//! purpose: the tray uses it at run time and `op-app/build.rs` includes this
//! very file (`#[path]`) to write the program's icon resource, so the tray,
//! the taskbar button, Alt+Tab and Explorer all show the same picture.

/// The accent blue of the icon, as `0xRRGGBB`.
const ICON_BLUE: [u8; 3] = [0x00, 0x78, 0xD4];

/// A square icon of `size` pixels as BGRA, top row first: a rounded blue
/// tile with a white ring, drawn in code (no artwork file to ship).
/// Edges are anti-aliased with straight (not premultiplied) alpha.
pub fn icon_bgra(size: u32) -> Vec<u8> {
    let n = size.max(1) as usize;
    let s = n as f32;
    let radius = s * 0.24;
    let (outer, inner) = (s * 0.31, s * 0.17);
    let mut px = Vec::with_capacity(n * n * 4);
    for y in 0..n {
        for x in 0..n {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            // Coverage of the tile: signed distance to a rounded square.
            let (dx, dy) = (
                (fx - s / 2.0).abs() - (s / 2.0 - radius),
                (fy - s / 2.0).abs() - (s / 2.0 - radius),
            );
            let tile_d = (dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0)) - radius;
            let tile = (0.5 - tile_d).clamp(0.0, 1.0);
            // Coverage of the ring: between the inner and outer radius.
            let d = (fx - s / 2.0).hypot(fy - s / 2.0);
            let outside = (0.5 + (outer - d)).clamp(0.0, 1.0);
            let inside = (0.5 + (d - inner)).clamp(0.0, 1.0);
            let ring = outside.min(inside);
            let mix = |blue: u8| (f32::from(blue) * (1.0 - ring) + 255.0 * ring).round() as u8;
            px.extend_from_slice(&[
                mix(ICON_BLUE[2]),
                mix(ICON_BLUE[1]),
                mix(ICON_BLUE[0]),
                (tile * 255.0).round() as u8,
            ]);
        }
    }
    px
}
