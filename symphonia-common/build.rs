// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "mpeg-audio-tables")]
    {
        use std::{
            env,
            fs::File,
            io::{BufWriter, Write},
            path::PathBuf,
        };
        let dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
        let mut out = BufWriter::new(File::create(dir.join("pow43.rs"))?);
        let table: Vec<_> = (0..8207).map(|i| libm::powf(i as f32, 4.0 / 3.0)).collect();
        writeln!(out, "{table:?}")?;
        out.flush()?;
    }
    Ok(())
}
