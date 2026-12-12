// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::checksum::Md5;
use symphonia_core::io::Monitor;

/// FLAC hashes interleaved, signed, little-endian samples at their encoded precision.
#[derive(Default)]
pub(super) struct Validator {
    state: Md5,
}

impl Validator {
    pub(super) fn update(&mut self, planes: &[&mut [i32]], bps: u32) {
        let width = bps.div_ceil(8) as usize;
        let mut bytes = [0; 256];
        let mut used = 0;
        for i in 0..planes[0].len() {
            for plane in planes {
                if used + width > bytes.len() {
                    self.state.process_buf_bytes(&bytes[..used]);
                    used = 0;
                }
                bytes[used..used + width].copy_from_slice(&plane[i].to_le_bytes()[..width]);
                used += width;
            }
        }
        self.state.process_buf_bytes(&bytes[..used]);
    }

    pub(super) fn md5(&self) -> [u8; 16] {
        self.state.md5()
    }
}
