#![cfg_attr(not(test), no_std)]

//! `soundlink-core`: Zero-dependency `#![no_std]` core library for Soundlink.
//!
//! Includes:
//! - Handwritten `x86_64` (SSE2) and `aarch64` (NEON) assembly audio DSP & VAD kernels
//! - Stateless-per-packet 4:1 IMA ADPCM low-power audio codec
//! - Search for new releases: answer of GitHub, version order and the steps of an update
//! - UDP wire protocol with a 20-byte header, key exchange and encryption
//! - Shared design system: tokens, components, motion, icon shapes and Korean/English strings
//! - Cache-line aligned lock-free SPSC atomic jitter buffer with DTX silence awareness

pub mod adpcm;
pub mod asm_dsp;
pub mod components;
pub mod crypto;
pub mod denoise;
pub mod design;
pub mod i18n;
pub mod icons;
pub mod latency;
mod math;
pub mod motion;
pub mod protocol;
pub mod ringbuf;
pub mod secure;
pub mod update;
