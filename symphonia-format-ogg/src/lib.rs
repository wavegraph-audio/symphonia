// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![cfg_attr(not(feature = "std"), no_std)]
#![warn(rust_2018_idioms)]
#![forbid(unsafe_code)]
// The following lints are allowed in all Symphonia crates. Please see clippy.toml for their
// justification.
#![allow(clippy::comparison_chain)]
#![allow(clippy::excessive_precision)]
#![allow(clippy::identity_op)]
#![allow(clippy::manual_range_contains)]

#[cfg(feature = "alloc")]
#[macro_use]
extern crate alloc;

#[cfg(feature = "alloc")]
mod common;
#[cfg(feature = "alloc")]
mod demuxer;
#[cfg(feature = "alloc")]
mod logical;
#[cfg(feature = "alloc")]
mod mappings;
#[cfg(feature = "alloc")]
mod page;
#[cfg(feature = "alloc")]
mod physical;

#[cfg(feature = "alloc")]
pub use demuxer::OggReader;

mod packet_reader;
pub use packet_reader::{OggPacket, OggPacketReader, VorbisPcmCursor};
