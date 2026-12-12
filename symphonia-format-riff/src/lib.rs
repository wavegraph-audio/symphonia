// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![warn(rust_2018_idioms)]
#![forbid(unsafe_code)]
// The following lints are allowed in all Symphonia crates. Please see clippy.toml for their
// justification.
#![allow(clippy::comparison_chain)]
#![allow(clippy::excessive_precision)]
#![allow(clippy::identity_op)]
#![allow(clippy::manual_range_contains)]
#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(all(feature = "alloc", any(feature = "aiff", feature = "wav")))]
#[macro_use]
extern crate alloc;

#[cfg(all(feature = "alloc", any(feature = "aiff", feature = "wav")))]
mod common;

#[cfg(all(feature = "aiff", feature = "alloc"))]
mod aiff;
#[cfg(all(feature = "wav", feature = "alloc"))]
mod wave;

#[cfg(all(feature = "aiff", feature = "alloc"))]
pub use aiff::AiffReader;
#[cfg(all(feature = "wav", feature = "alloc"))]
pub use wave::WavReader;

#[cfg(any(feature = "aiff", feature = "wav"))]
mod pcm;
#[cfg(any(feature = "aiff", feature = "wav"))]
pub use pcm::PcmFileReader;
