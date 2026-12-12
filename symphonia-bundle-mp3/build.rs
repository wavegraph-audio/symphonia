// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[cfg(feature = "mp3")]
#[path = "build/coefficients.rs"]
mod coefficients;

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "mp3")]
    {
        use std::{env, fs::File, io::BufWriter, path::PathBuf};

        println!("cargo:rerun-if-changed=build/coefficients.rs");
        let dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
        let mut out = BufWriter::new(File::create(dir.join("coefficients.rs"))?);
        coefficients::write_tables(&mut out)?;
        std::io::Write::flush(&mut out)?;
    }
    Ok(())
}
