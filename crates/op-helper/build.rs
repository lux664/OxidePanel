//! With the off-by-default `require-admin-manifest` feature, embeds a
//! `requireAdministrator` manifest in the helper binary (design 1.2), so a
//! plain `CreateProcess` of it fails with `ERROR_ELEVATION_REQUIRED` instead
//! of running unelevated by accident.
//!
//! Off by default because a shell launch of such a binary (double-click,
//! `cmd /c`) raises a UAC prompt, which development on the owner's PC must
//! never do. The binary also refuses to run unelevated on its own.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let wanted = std::env::var_os("CARGO_FEATURE_REQUIRE_ADMIN_MANIFEST").is_some();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if wanted && msvc {
        println!("cargo:rustc-link-arg-bin=oxidepanel-helper=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=oxidepanel-helper=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"
        );
    }
}
