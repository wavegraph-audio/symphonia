// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Generate immutable Layer III coefficient tables for the target's read-only section.

use std::f64;
use std::io::{Result, Write};

pub fn write_tables(mut out: impl Write) -> Result<()> {
    writeln!(out, "pub(super) static IMDCT_WINDOWS: [[f32; 36]; 4] = {:?};", init_imdct_windows())?;
    writeln!(
        out,
        "pub(super) static IMDCT_HALF_COS_12: [[f32; 6]; 6] = {:?};",
        init_imdct_half_cos_12()
    )?;
    writeln!(
        out,
        "pub(super) static ANTIALIAS_CS_CA: ([f32; 8], [f32; 8]) = {:?};",
        init_antialias_cs_ca()
    )?;
    writeln!(
        out,
        "pub(super) static INTENSITY_STEREO_RATIOS_MPEG2: [[(f32, f32); 32]; 2] = {:?};",
        init_intensity_stereo_ratios_mpeg2()
    )?;
    writeln!(
        out,
        "pub(super) static INTENSITY_STEREO_RATIOS_MPEG1: [(f32, f32); 7] = {:?};",
        init_intensity_stereo_ratios_mpeg1()
    )?;
    Ok(())
}

/// Hybrid synthesis IMDCT window coefficients for: Long, Start, Short, and End block, in that
/// order.
///
/// For long blocks:
///
/// ```text
/// W[ 0..36] = sin(PI/36.0 * (i + 0.5))
/// ```
///
/// For start blocks:
///
/// ```text
/// W[ 0..18] = sin(PI/36.0 * (i + 0.5))
/// W[18..24] = 1.0
/// W[24..30] = sin(PI/12.0 * ((i - 18) + 0.5))
/// W[30..36] = 0.0
/// ```
///
/// For short blocks (to be applied to each 12 sample window):
///
/// ```text
/// W[ 0..12] = sin(PI/12.0 * (i + 0.5))
/// W[12..36] = 0.0
/// ```
///
/// For end blocks:
///
/// ```text
/// W[ 0..6 ] = 0.0
/// W[ 6..12] = sin(PI/12.0 * ((i - 6) + 0.5))
/// W[12..18] = 1.0
/// W[18..36] = sin(PI/36.0 * (i + 0.5))
/// ```
fn init_imdct_windows() -> [[f32; 36]; 4] {
    const PI_36: f64 = f64::consts::PI / 36.0;
    const PI_12: f64 = f64::consts::PI / 12.0;

    let mut windows = [[0f32; 36]; 4];

    let long = std::array::from_fn(|i| libm::sin(PI_36 * (i as f64 + 0.5)) as f32);
    let short: [f32; 12] = std::array::from_fn(|i| libm::sin(PI_12 * (i as f64 + 0.5)) as f32);
    windows[0] = long;
    windows[1][..18].copy_from_slice(&long[..18]);
    windows[1][18..24].fill(1.0);
    windows[1][24..30].copy_from_slice(&short[6..]);
    windows[2][..12].copy_from_slice(&short);
    windows[3][6..12].copy_from_slice(&short[..6]);
    windows[3][12..18].fill(1.0);
    windows[3][18..].copy_from_slice(&long[18..]);

    windows
}

fn init_imdct_half_cos_12() -> [[f32; 6]; 6] {
    const PI_24: f64 = f64::consts::PI / 24.0;

    let mut cos = [[0f32; 6]; 6];

    for (i, cos_i) in cos.iter_mut().enumerate() {
        for (k, cos_ik) in cos_i.iter_mut().enumerate() {
            // Only compute the middle half of the cosine lookup table (i offset by 3).
            let n = (2 * (i + 3) + (12 / 2) + 1) * (2 * k + 1);
            *cos_ik = libm::cos(PI_24 * n as f64) as f32;
        }
    }

    cos
}

/// Pair of lookup tables, CS and CA, for alias reduction.
///
/// As per ISO/IEC 11172-3, CS and CA are calculated as follows:
///
/// ```text
/// cs[i] =  1.0 / sqrt(1.0 + c[i]^2)
/// ca[i] = c[i] / sqrt(1.0 + c[i]^2)
/// ```
///
/// where:
/// ```text
/// c[i] = [ -0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037 ]
/// ```
fn init_antialias_cs_ca() -> ([f32; 8], [f32; 8]) {
    const C: [f64; 8] = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];

    let mut cs = [0f32; 8];
    let mut ca = [0f32; 8];

    for i in 0..8 {
        let sqrt = libm::sqrt(1.0 + C[i] * C[i]);
        cs[i] = (1.0 / sqrt) as f32;
        ca[i] = (C[i] / sqrt) as f32;
    }

    (cs, ca)
}

/// (Left, right) channel coefficients for decoding intensity stereo in MPEG2 bitstreams.
///
/// These coefficients are derived from section 2.4.3.2 of ISO/IEC 13818-3.
///
/// As per the specification, for a given intensity position, is_pos (0 <= is_pos < 32), the
/// channel coefficients, k_l and k_r, may be calculated as per the table below:
///
/// ```text
/// If...            | k_l                     | k_r
/// -----------------+-------------------------+-------------------
/// is_pos     == 0  | 1.0                     | 1.0
/// is_pos & 1 == 1  | i0 ^ [(is_pos + 1) / 2] | 1.0
/// is_pos & 1 == 0  | 1.0                     | i0 ^ (is_pos / 2)
/// ```
///
/// The value of i0 is dependent on the least significant bit of scalefac_compress.
///
/// ```text
/// scalefac_compress & 1 | i0
/// ----------------------+---------------------
/// 0                     | 1 / sqrt(sqrt(2.0))
/// 1                     | 1 / sqrt(2.0)
/// ```
///
/// The first dimension of this table is indexed by scalefac_compress & 1 to select i0. The
/// second dimension is indexed by is_pos to obtain the channel coefficients. Note that
/// is_pos == 31 is considered an invalid position, but IS included in the table.
fn init_intensity_stereo_ratios_mpeg2() -> [[(f32, f32); 32]; 2] {
    let is_scale: [f64; 2] = [1.0 / libm::sqrt(f64::consts::SQRT_2), f64::consts::FRAC_1_SQRT_2];

    let mut ratios = [[(0.0, 0.0); 32]; 2];

    for (i, is_pos) in (0..32).enumerate() {
        if is_pos & 1 != 0 {
            // Odd case.
            ratios[0][i] = (libm::pow(is_scale[0], f64::from(is_pos + 1) / 2.0) as f32, 1.0);
            ratios[1][i] = (libm::pow(is_scale[1], f64::from(is_pos + 1) / 2.0) as f32, 1.0);
        }
        else {
            // Even & zero case.
            ratios[0][i] = (1.0, libm::pow(is_scale[0], f64::from(is_pos) / 2.0) as f32);
            ratios[1][i] = (1.0, libm::pow(is_scale[1], f64::from(is_pos) / 2.0) as f32);
        }
    }

    ratios
}

/// (Left, right) channel coefficients for decoding intensity stereo in MPEG1 bitstreams.
///
/// These coefficients are derived from section 2.4.3.4.9.3 of ISO/IEC 11172-3.
///
/// As per the specification, for a given intensity position, is_pos (0 <= is_pos < 7), a ratio,
/// is_ratio, is calculated as follows:
///
/// ```text
/// is_ratio = tan(is_pos * PI/12)
/// ```
///
/// Then, the channel coefficients, k_l and k_r, are calculated as follows:
///
/// ```text
/// k_l = is_ratio / (1 + is_ratio)
/// k_r =        1 / (1 + is_ratio)
/// ```
///
/// This table is indexed by is_pos. Note that is_pos == 7 is invalid and is NOT included in the
/// table.
fn init_intensity_stereo_ratios_mpeg1() -> [(f32, f32); 7] {
    const PI_12: f64 = f64::consts::PI / 12.0;

    let mut ratios = [(0.0, 0.0); 7];

    for (is_pos, ratio) in ratios.iter_mut().enumerate() {
        let is_ratio = libm::tan(PI_12 * is_pos as f64);
        *ratio = ((is_ratio / (1.0 + is_ratio)) as f32, (1.0 / (1.0 + is_ratio)) as f32);
    }

    ratios[6] = (1.0, 0.0);

    ratios
}
