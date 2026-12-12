// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::env;
use std::fs::File;
use std::io::{BufWriter, Result, Write};
use std::path::PathBuf;

use symphonia_core::dsp::{
    complex::Complex,
    mdct::{fill_fft_roots, fill_imdct_rotations},
};

#[path = "src/aac/window.rs"]
mod window;

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/aac/window.rs");
    let path = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("tables.rs");
    let mut out = BufWriter::new(File::create(path)?);
    // Scale factors from ISO/IEC 14496-3, section 4.6.
    write_table(&mut out, "NORMAL_SCF", 256, |i| libm::powf(2.0, 0.25 * (i as f32 - 156.0)))?;
    write_table(&mut out, "INTENSITY_SCF", 256, |i| libm::powf(0.5, 0.25 * (i as f32 - 155.0)))?;

    for (suffix, n, alpha) in [("LONG", 1024, 4.0), ("SHORT", 128, 6.0)] {
        for (name, kind) in
            [("SINE", window::WindowType::Sine), ("KBD", window::WindowType::KaiserBessel(alpha))]
        {
            let mut data = vec![0.0; n];
            window::generate_window(kind, 1.0, n, true, &mut data);
            writeln!(out, "pub(super) static {name}_{suffix}: [f32; {n}] = {data:?};")?;
        }
        let mut rotations = vec![Complex::default(); n / 2];
        fill_imdct_rotations(&mut rotations, 1.0 / (2 * n) as f64);
        write_complex_table(&mut out, &format!("ROTATIONS_{suffix}"), &rotations)?;
    }
    let mut roots = [Complex::default(); 256];
    fill_fft_roots(&mut roots);
    write_complex_table(&mut out, "FFT_ROOTS", &roots)?;
    out.flush()
}

fn write_table(out: &mut impl Write, name: &str, n: usize, f: impl Fn(usize) -> f32) -> Result<()> {
    let table: Vec<_> = (0..n).map(f).collect();
    writeln!(out, "pub(super) static {name}: [f32; {n}] = {table:?};")
}

fn write_complex_table(out: &mut impl Write, name: &str, values: &[Complex<f32>]) -> Result<()> {
    let n = values.len();
    writeln!(out, "pub(super) static {name}: [Complex<f32>; {n}] = [")?;
    for &Complex { re, im } in values {
        writeln!(out, "Complex::new({re:?}, {im:?}),")?;
    }
    writeln!(out, "];")
}
