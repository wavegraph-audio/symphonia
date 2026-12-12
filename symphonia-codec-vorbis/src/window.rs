// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "alloc")]
use alloc::vec::Vec;
use core::f64::consts;

use num_traits::float::Float;

/// For a given window size, generates the curve of the left-half of the window.
pub(super) fn fill_window(slope: &mut [f32]) {
    let len = slope.len();
    let denom = f64::from(len as u32);

    for (i, s) in slope.iter_mut().enumerate() {
        let num = f64::from(i as u32) + 0.5;
        let frac = consts::FRAC_PI_2 * (num / denom);
        *s = (consts::FRAC_PI_2 * Float::sin(frac).powi(2)).sin() as f32
    }
}

#[cfg(feature = "alloc")]
pub struct Windows {
    /// Short block window left-half curve.
    pub short: Vec<f32>,
    /// Long block window left-half curve.
    pub long: Vec<f32>,
}

#[cfg(feature = "alloc")]
impl Windows {
    pub fn new(blocksize0: usize, blocksize1: usize) -> Self {
        let mut short = vec![0.0; blocksize0 / 2];
        fill_window(&mut short);
        let mut long = vec![0.0; blocksize1 / 2];
        fill_window(&mut long);
        Windows { short, long }
    }
}
