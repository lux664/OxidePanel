//! Gives `oxidepanel.exe` its program icon: the taskbar button, Alt+Tab, the
//! window title bar and the file in Explorer.
//!
//! No icon file is kept in the repository and no resource compiler is needed.
//! The picture is the tray icon's own artwork (`op-win/src/tray/icon.rs`,
//! included by path, so the two cannot drift apart), drawn at the usual
//! sizes. This script writes
//!
//! - `oxidepanel.ico`, a normal icon file, into `OUT_DIR` (a test reads it
//!   back and checks the sizes), and
//! - `oxidepanel.res`, the same images as compiled Windows resources (a
//!   `RT_GROUP_ICON` with id 1 plus one `RT_ICON` per size), which the MSVC
//!   linker takes as an input file directly.
//!
//! GPUI's Windows platform loads the window-class icon as resource id 1
//! (`LoadImageW(module, MAKEINTRESOURCE(1), IMAGE_ICON, ..)`, in
//! `gpui_platform_windows`'s `load_icon`), so the group icon has id 1.
//!
//! Only the UI binary gets it; `oxidepanel-helper.exe` has its own package
//! and gets nothing. With a toolchain other than MSVC the icon is skipped
//! with a warning (the program still builds and runs, with the default icon).

#[path = "../op-win/src/tray/icon.rs"]
mod icon;

use std::path::{Path, PathBuf};

/// The sizes, smallest first. 256 is stored as width/height 0 in the headers.
const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// `RT_ICON` and `RT_GROUP_ICON`.
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// MOVEABLE | PURE | DISCARDABLE, what `rc.exe` writes for icons.
const ICON_MEMORY_FLAGS: u16 = 0x1030;
/// The id GPUI loads.
const GROUP_ID: u16 = 1;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../op-win/src/tray/icon.rs");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&s| dib(s)).collect();

    let ico = out.join("oxidepanel.ico");
    write(&ico, &ico_file(&images));

    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    if !windows {
        return;
    }
    if !msvc {
        println!(
            "cargo:warning=OxidePanel's program icon is only embedded with the MSVC toolchain; \
             this build will show Windows' default program icon."
        );
        return;
    }
    let res = out.join("oxidepanel.res");
    write(&res, &res_file(&images));
    println!("cargo:rustc-link-arg-bin=oxidepanel={}", res.display());
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes)
        .unwrap_or_else(|e| panic!("could not write {}: {e}", path.display()));
}

/// One icon image: a `BITMAPINFOHEADER` (height doubled, as icons do), the
/// 32-bit pixels bottom row first, then the all-zero AND mask (the alpha
/// channel does the masking).
fn dib(size: u32) -> Vec<u8> {
    let n = size as usize;
    let top_down = icon::icon_bgra(size);
    let mask_row = n.div_ceil(32) * 4;
    let mut v = Vec::with_capacity(40 + n * n * 4 + mask_row * n);
    v.extend_from_slice(&40u32.to_le_bytes()); // biSize
    v.extend_from_slice(&size.to_le_bytes()); // biWidth
    v.extend_from_slice(&(size * 2).to_le_bytes()); // biHeight: XOR + AND
    v.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    v.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    v.extend_from_slice(&[0; 24]); // compression, sizes, resolution, colours
    for row in (0..n).rev() {
        v.extend_from_slice(&top_down[row * n * 4..(row + 1) * n * 4]);
    }
    v.resize(v.len() + mask_row * n, 0);
    v
}

/// The byte a header uses for a size: 0 means 256.
fn dim(size: u32) -> u8 {
    if size >= 256 { 0 } else { size as u8 }
}

/// A `.ico` file: `ICONDIR`, one `ICONDIRENTRY` each, then the images.
fn ico_file(images: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&0u16.to_le_bytes()); // reserved
    v.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    v.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (&size, image) in SIZES.iter().zip(images) {
        v.extend_from_slice(&[dim(size), dim(size), 0, 0]); // w, h, colours, reserved
        v.extend_from_slice(&1u16.to_le_bytes()); // planes
        v.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        v.extend_from_slice(&(image.len() as u32).to_le_bytes());
        v.extend_from_slice(&offset.to_le_bytes());
        offset += image.len() as u32;
    }
    for image in images {
        v.extend_from_slice(image);
    }
    v
}

/// One 32-bit-aligned resource record, type and name given as numbers.
fn resource(v: &mut Vec<u8>, kind: u16, id: u16, memory_flags: u16, data: &[u8]) {
    v.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    v.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    v.extend_from_slice(&[0xFF, 0xFF]);
    v.extend_from_slice(&kind.to_le_bytes());
    v.extend_from_slice(&[0xFF, 0xFF]);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    v.extend_from_slice(&memory_flags.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes()); // language: neutral
    v.extend_from_slice(&0u32.to_le_bytes()); // Version
    v.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    v.extend_from_slice(data);
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// A `.res` file: the mandatory empty first record, one `RT_ICON` per image
/// and the `RT_GROUP_ICON` that lists them.
fn res_file(images: &[Vec<u8>]) -> Vec<u8> {
    let mut v = Vec::new();
    resource(&mut v, 0, 0, 0, &[]);
    // The empty record has type and name 0 as ordinals; the format wants
    // exactly that (0xFFFF 0x0000 for each).
    for (i, image) in images.iter().enumerate() {
        resource(&mut v, RT_ICON, i as u16 + 1, ICON_MEMORY_FLAGS, image);
    }
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (i, (&size, image)) in SIZES.iter().zip(images).enumerate() {
        group.extend_from_slice(&[dim(size), dim(size), 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planes
        group.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        group.extend_from_slice(&(image.len() as u32).to_le_bytes());
        group.extend_from_slice(&(i as u16 + 1).to_le_bytes()); // RT_ICON id
    }
    resource(&mut v, RT_GROUP_ICON, GROUP_ID, ICON_MEMORY_FLAGS, &group);
    v
}
