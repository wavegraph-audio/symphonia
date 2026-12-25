// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::*;

/// Compare every alignment and both Rice parameter widths with a bit-at-a-time encoder.
/// A following marker catches reads past the last residual of a partition.
#[test]
fn rice_partition_boundaries() -> Result<()> {
    for width in [4, 5] {
        for k in 0..(1u32 << width) - 1 {
            for offset in 0usize..64 {
                let mut data = [0u8; 64];
                let mut pos = offset;
                let mut write = |value: u32, bits: u32| {
                    for bit in (0..bits).rev() {
                        if bit < 32 && (value >> bit) & 1 != 0 {
                            data[pos / 8] |= 0x80 >> (pos % 8);
                        }
                        pos += 1;
                    }
                };

                // Include an exactly 32-bit code, a code crossing the word boundary, and
                // a long unary prefix. Limit the quotient so the folded value fits in u32.
                write(k, width);
                let mut expected = [0; 6];
                for (value, q) in expected.iter_mut().zip([0, 1, 31 - k, 32 - k, 129, 0]) {
                    let q = q.min((u32::MAX - (1 << k)) >> k);
                    let r = (0xaaaa_aaab ^ q) & ((1 << k) - 1);
                    write(1, q + 1);
                    write(r, k);
                    *value = rice_signed_to_i32((q << k) | r);
                }
                write(0x95, 8);

                let mut bs = FrameBits::new(&data[..pos.div_ceil(8)]);
                bs.bits.ignore_bits(offset as u32)?;
                let mut actual = [0; 6];
                decode_rice_partition(&mut bs, width, &mut actual)?;
                assert_eq!(actual, expected);
                assert_eq!(bs.bits.read_bits_leq32(8)?, 0x95);
            }
        }
    }
    Ok(())
}

#[test]
fn rice_rejects_truncated_codes() {
    // No stop bit, then a stop bit followed by only three of four remainder bits.
    for data in [&[0u8; 16][..], &[0x48][..]] {
        let mut bs = FrameBits::new(data);
        assert!(decode_rice_partition(&mut bs, 4, &mut [0]).is_err());
    }
}

/// Compare the finite differences against the prediction polynomials in RFC 9639, Table 20.
#[test]
fn fixed_orders_wrap_exactly() {
    let taps: &[&[i64]] = &[&[], &[1], &[-1, 2], &[1, -3, 3], &[-1, 4, -6, 4]];
    for (order, &coeffs) in taps.iter().enumerate() {
        let mut samples = [i32::MIN, i32::MAX, -1, 2, 0, 0, -7, i32::MAX, 42, 5];
        let mut expected = samples;
        for i in order..expected.len() {
            let prediction = coeffs
                .iter()
                .zip(&expected[i - order..i])
                .map(|(&c, &v)| c * i64::from(v))
                .sum::<i64>();
            expected[i] = (prediction + i64::from(expected[i])) as i32;
        }
        fixed_predict(order as u32, &mut samples);
        assert_eq!(samples, expected);
    }
}

/// Compare padded and exact orders with the direct recurrence. Large opposing
/// products exercise the wide accumulator before the arithmetic right shift.
#[test]
fn lpc_orders_preserve_wide_products() {
    fn check<const N: usize>(order: usize) {
        let mut coeffs = [0; N];
        for (i, coeff) in coeffs[N - order..].iter_mut().enumerate() {
            *coeff = if i % 2 == 0 { -16384 } else { 16383 };
        }
        let mut samples = core::array::from_fn::<_, 64, _>(|i| (i as i32 + 1) * 250_001);
        let mut expected = samples;
        for i in order..expected.len() {
            let mut sum = 0i64;
            for j in 0..order {
                sum += i64::from(coeffs[N - 1 - j]) * i64::from(expected[i - 1 - j]);
            }
            expected[i] = (i64::from(expected[i]) + (sum >> 15)) as i32;
        }
        lpc_predict(order, &coeffs, 15, &mut samples);
        assert_eq!(samples, expected);
    }

    for order in 1..=32 {
        match order {
            1..=4 => check::<4>(order),
            5..=6 => check::<6>(order),
            7..=8 => check::<8>(order),
            9..=10 => check::<10>(order),
            11..=12 => check::<12>(order),
            _ => check::<32>(order),
        }
    }
}
