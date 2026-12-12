// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `mdct` module implements the Modified Discrete Cosine Transform (MDCT).
//!
//! The MDCT in this module is implemented in-terms of a forward FFT.

#[cfg(feature = "alloc")]
use alloc::boxed::Box;

#[cfg(all(not(feature = "std"), not(test)))]
use num_traits::float::Float;

use crate::dsp::complex::Complex;
#[cfg(feature = "alloc")]
use crate::dsp::fft::*;

/// The Inverse Modified Discrete Transform (IMDCT).
#[cfg(feature = "alloc")]
pub struct Imdct {
    fft: Fft,
    scratch: Box<[Complex<f32>]>,
    twiddle: Box<[Complex<f32>]>,
}

#[cfg(feature = "alloc")]
impl Imdct {
    /// Instantiate a N-point IMDCT with no scaling.
    ///
    /// The value of `n` is the number of spectral samples and must be a power-of-2 and less-than or
    /// equal to `2 * Fft::MAX_SIZE`.
    pub fn new(n: usize) -> Self {
        Imdct::new_scaled(n, 1.0)
    }

    /// Instantiate a N-point IMDCT with scaling.
    ///
    /// The value of `n` is the number of spectral samples and must be a power-of-2 and less-than or
    /// equal to `2 * Fft::MAX_SIZE`.
    pub fn new_scaled(n: usize, scale: f64) -> Self {
        // The FFT requires a power-of-two N.
        assert!(n.is_power_of_two(), "n must be a power of two");
        // A complex FFT of size N/2 is used to compute the IMDCT. Therefore, the maximum value of N
        // is 2 * Fft::MAX_SIZE.
        assert!(n <= 2 * MAX_SIZE, "maximum size exceeded");

        let n2 = n / 2;
        let mut twiddle = vec![Default::default(); n2].into_boxed_slice();
        fill_imdct_rotations(&mut twiddle, scale);

        // Allocate scratch for the IMDCT.
        let scratch = vec![Default::default(); n2].into_boxed_slice();

        Imdct { fft: Fft::new(n2), scratch, twiddle }
    }

    /// Performs the the N-point Inverse Modified Discrete Cosine Transform.
    ///
    /// The number of input spectral samples provided by the slice `spec` must equal the value of N
    /// that the IMDCT was instantiated with. The length of the output slice, `out`, must be of
    /// length 2N. Failing to meet these requirements will throw an assertion.
    pub fn imdct(&mut self, spec: &[f32], out: &mut [f32]) {
        transform(spec, out, &mut self.scratch, &self.twiddle, |x| self.fft.fft_inplace(x));
    }
}

/// Fill the pre- and post-rotation table for an IMDCT with `2 * rotations.len()` input bins.
pub fn fill_imdct_rotations(rotations: &mut [Complex<f32>], scale: f64) {
    let n2 = rotations.len();
    let alpha = 1.0 / 8.0 + if scale.is_sign_positive() { 0.0 } else { n2 as f64 };
    let pi_n = core::f64::consts::PI / (2 * n2) as f64;
    let gain = scale.abs().sqrt();
    for (k, w) in rotations.iter_mut().enumerate() {
        let angle = pi_n * (alpha + k as f64);
        *w = Complex::new((gain * angle.cos()) as f32, (gain * angle.sin()) as f32);
    }
}

/// Fill the roots of unity for a forward FFT of length `2 * roots.len()`.
pub fn fill_fft_roots(roots: &mut [Complex<f32>]) {
    let step = core::f64::consts::PI / roots.len() as f64;
    for (k, w) in roots.iter_mut().enumerate() {
        let angle = step * k as f64;
        *w = Complex::new(angle.cos() as f32, -angle.sin() as f32);
    }
}

/// Perform an IMDCT with caller-provided storage and precomputed rotations and FFT roots.
///
/// For N input bins, `output` needs 2N samples, and `scratch` and `rotations` each need
/// N/2 complex values. Use [`fill_imdct_rotations`] and [`fill_fft_roots`] during setup, or
/// use equivalent read-only tables. A single roots table can serve multiple transform sizes.
///
/// # Panics
///
/// N must be a power of two of at least four, and the slice lengths must match those above.
/// The roots table length must be a power of two of at least N/4.
pub fn imdct_with_scratch(
    spec: &[f32],
    output: &mut [f32],
    scratch: &mut [Complex<f32>],
    rotations: &[Complex<f32>],
    fft_roots: &[Complex<f32>],
) {
    assert!(spec.len() >= 4 && spec.len().is_power_of_two());
    assert!(fft_roots.len().is_power_of_two() && fft_roots.len() >= spec.len() / 4);
    transform(spec, output, scratch, rotations, |x| {
        let shift = usize::BITS - x.len().trailing_zeros();
        for i in 0..x.len() {
            let j = i.reverse_bits() >> shift;
            if i < j {
                x.swap(i, j);
            }
        }
        let mut half = 1;
        while half < x.len() {
            let stride = fft_roots.len() / half;
            for block in x.chunks_exact_mut(2 * half) {
                let (left, right) = block.split_at_mut(half);
                for ((a, b), w) in left.iter_mut().zip(right).zip(fft_roots.iter().step_by(stride))
                {
                    let even = *a;
                    let odd = *b * *w;
                    *a = even + odd;
                    *b = even - odd;
                }
            }
            half *= 2;
        }
    });
}

fn transform(
    spec: &[f32],
    out: &mut [f32],
    scratch: &mut [Complex<f32>],
    rotations: &[Complex<f32>],
    fft: impl FnOnce(&mut [Complex<f32>]),
) {
    let n = spec.len();
    let n2 = scratch.len();
    let n4 = n2 / 2;
    assert_eq!(n, 2 * n2);
    assert_eq!(out.len(), 2 * n);
    assert_eq!(rotations.len(), n2);

    // Pre-FFT twiddling and packing of the real input signal values into complex signal values.
    for (i, (&w, t)) in rotations.iter().zip(scratch.iter_mut()).enumerate() {
        let even = spec[i * 2];
        let odd = -spec[n - 1 - i * 2];

        let re = odd * w.im - even * w.re;
        let im = odd * w.re + even * w.im;
        *t = Complex::new(re, im);
    }

    // Do the FFT.
    fft(scratch);

    // Split the output vector (2N samples) into 4 vectors (N/2 samples each).
    let (vec0, vec1) = out.split_at_mut(n2);
    let (vec1, vec2) = vec1.split_at_mut(n2);
    let (vec2, vec3) = vec2.split_at_mut(n2);

    // Post-FFT twiddling and processing to expand the N/2 complex output values into 2N real
    // output samples.
    for (i, (x, &w)) in scratch[..n4].iter().zip(rotations[..n4].iter()).enumerate() {
        // The real and imaginary components of the post-twiddled FFT samples are used to
        // generate 4 real output samples. Using the first half of the complex FFT output,
        // populate each of the 4 output vectors.
        let val = w * x.conj();

        // Forward and reverse order indices that will be populated.
        let fi = 2 * i;
        let ri = n2 - 1 - 2 * i;

        // The odd indices in vec0 are populated reverse order.
        vec0[ri] = -val.im;
        // The even indices in vec1 are populated forward order.
        vec1[fi] = val.im;
        // The odd indices in vec2 are populated reverse order.
        vec2[ri] = val.re;
        // The even indices in vec3 are populated forward order.
        vec3[fi] = val.re;
    }

    for (i, (x, &w)) in scratch[n4..].iter().zip(rotations[n4..].iter()).enumerate() {
        // Using the second half of the FFT output samples, finish populating each of the 4
        // output vectors.
        let val = w * x.conj();

        // Forward and reverse order indices that will be populated.
        let fi = 2 * i;
        let ri = n2 - 1 - 2 * i;

        // The even indices in vec0 are populated in forward order.
        vec0[fi] = -val.re;
        // The odd indices in vec1 are populated in reverse order.
        vec1[ri] = val.re;
        // The even indices in vec2 are populated in forward order.
        vec2[fi] = val.im;
        // The odd indices in vec3 are populated in reverse order.
        vec3[ri] = val.im;
    }

    // Note: As of Rust 1.58, there doesn't appear to be any measurable difference between using
    // iterators or indexing like above. Either the bounds checks are elided above, or they are
    // not elided using iterators. Therefore, for clarity, the indexing method is used.
    //
    // Additionally, note that vectors 0 and 3 are reversed copies (+ negation for vector 0) of
    // vectors 1 and 2, respectively. Pulling these copies out into a separate loop using
    // iterators yielded no measurable difference either.
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f64;

    fn imdct_analytical(x: &[f32], y: &mut [f32], scale: f64) {
        assert!(y.len() == 2 * x.len());

        // Generates 2N outputs from N inputs.
        let n_in = x.len();
        let n_out = x.len() << 1;

        let pi_2n = f64::consts::PI / (2 * n_out) as f64;

        for (i, item) in y.iter_mut().enumerate().take(n_out) {
            let accum: f64 = x
                .iter()
                .copied()
                .map(f64::from)
                .enumerate()
                .take(n_in)
                .map(|(j, jtem)| jtem * (pi_2n * ((2 * i + 1 + n_in) * (2 * j + 1)) as f64).cos())
                .sum();

            *item = (scale * accum) as f32;
        }
    }

    #[test]
    fn verify_imdct() {
        #[rustfmt::skip]
        const TEST_VECTOR: [f32; 32] = [
             1.0,  2.0,  3.0,  4.0,  5.0,  6.0,  7.0,  8.0,
             9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0,
            25.0, 26.0, 27.0, 28.0, 29.0, 30.0, 31.0, 32.0,
        ];

        let mut actual = [0f32; 64];
        let mut expected = [0f32; 64];

        let scale = (2.0f64 / 64.0).sqrt();

        imdct_analytical(&TEST_VECTOR, &mut expected, scale);

        let mut rotations = [Complex::default(); 16];
        let mut roots = [Complex::default(); 32];
        let mut scratch = [Complex::default(); 16];
        fill_imdct_rotations(&mut rotations, scale);
        fill_fft_roots(&mut roots);
        imdct_with_scratch(&TEST_VECTOR, &mut actual, &mut scratch, &rotations, &roots);
        #[cfg(feature = "alloc")]
        {
            let mut owned = [0.0; 64];
            Imdct::new_scaled(32, scale).imdct(&TEST_VECTOR, &mut owned);
            for (&a, &b) in owned.iter().zip(&actual) {
                assert!((a - b).abs() < 0.00001);
            }
        }

        for i in 0..64 {
            let delta = f64::from(actual[i]) - f64::from(expected[i]);
            assert!(delta.abs() < 0.00001);
        }
    }
}
