//! Highdive's macOS platform layer.
//!
//! This crate is where Highdive touches the machine: it reads windows through
//! the accessibility API, posts synthetic input, and watches for the user's
//! own input. All of those are C APIs, so they are called from here directly,
//! with no bridge in between, and this is the only crate in the workspace
//! allowed to contain `unsafe`.
//!
//! On every other target the crate is empty.

#![cfg_attr(
    target_os = "macos",
    expect(
        unsafe_code,
        reason = "this crate is the workspace's one boundary with Apple's C APIs"
    )
)]

#[cfg(target_os = "macos")]
pub mod ax;
#[cfg(target_os = "macos")]
pub mod device;
#[cfg(target_os = "macos")]
pub mod hands;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod monitor;
#[cfg(target_os = "macos")]
pub mod permission;
#[cfg(target_os = "macos")]
pub mod priority;
#[cfg(target_os = "macos")]
mod sys;
