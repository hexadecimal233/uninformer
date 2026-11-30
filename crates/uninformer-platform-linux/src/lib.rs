#![deny(clippy::disallowed_types, clippy::disallowed_methods)]
//! Linux platform implementation.
//!
//! The development host is macOS, so this crate is compiled and checked only
//! when building for Linux. The translation classifier is fully implemented:
//! it inspects the ELF interpreter and binfmt-style interpreter paths rather
//! than guessing from an architecture column.

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod parsers;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
pub use linux::LinuxPlatform;


/// The crate is built on macOS as part of the workspace smoke check; it has no
/// platform object there. The application selects `uninformer-platform-macos`
/// on macOS and `uninformer-platform-linux` on Linux.
#[cfg(not(target_os = "linux"))]
pub struct LinuxPlatform;
