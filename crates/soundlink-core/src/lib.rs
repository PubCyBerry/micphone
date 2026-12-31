#![cfg_attr(not(test), no_std)]

//! `soundlink-core`: Zero-dependency `#![no_std]` core library for Soundlink.
//!
//! Includes:
//! - Handwritten `x86_64` (SSE2) and `aarch64` (NEON) assembly audio DSP & VAD kernels
//! - Stateless-per-packet 4:1 IMA ADPCM low-power audio codec
//! - 20-byte zero-copy UDP wire protocol with lightweight keyed PIN MAC
//! - Shared design tokens, icon shapes and Korean/English strings
//! - Cache-line aligned lock-free SPSC atomic jitter buffer with DTX silence awareness

pub mod adpcm;
pub mod asm_dsp;
pub mod denoise;
pub mod design;
pub mod i18n;
pub mod icons;
pub mod protocol;
pub mod ringbuf;
