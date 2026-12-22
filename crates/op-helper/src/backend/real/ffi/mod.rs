//! # LOCAL SHIM: declarations the `windows` crate would provide
//!
//! op-helper's `Cargo.toml` enables only a subset of the `windows` crate's
//! features, and worker sessions may not edit it. The functions, structures
//! and COM interfaces below come from features op-helper does not enable
//! (`Win32_System_Power`, `Win32_System_Time`, `Win32_System_JobObjects`, `Win32_NetworkManagement_WiFi`,
//! `Win32_Devices_DeviceAndDriverInstallation`,
//! `Win32_Networking_NetworkListManager`, `Win32_System_Wmi`,
//! `Win32_System_Variant`, `Win32_System_Ole`). They are copied from the
//! `windows` 0.62.2 sources (same names, same field order, same vtable
//! order), declared through `windows::core::link!` (a `raw-dylib` import, the
//! mechanism the crate itself uses), and pinned by size tests.
//!
//! **To remove the shim:** add those features to op-helper's `windows`
//! dependency (op-win already enables all of them, so nothing new is
//! compiled) and replace each item here with the crate's own.

#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

pub mod com;
pub mod job;
pub mod power;
pub mod setupapi;
pub mod time;
pub mod wlan;
