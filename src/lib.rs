//! Core types and platform-independent behavior for Rustshot.

pub mod annotation;
pub mod config;
pub mod dib;
pub mod encode;
pub mod frame;
pub mod i18n;
pub mod layout;
pub mod menu_icons;
pub mod png_parallel;
pub mod raster;
pub mod snap;

#[cfg(target_os = "windows")]
pub mod platform;
