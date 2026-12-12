// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::errors::{Error, Result, decode_error};
use symphonia_core::io::ReadAt;

const TRUNCATED: Error = Error::DecodeError("m4a: field extends past its box");

/// A validated, half-open range within the source. All field offsets are relative to the range.
#[derive(Clone, Copy, Default)]
pub(super) struct Span {
    pub start: u64,
    pub end: u64,
}

impl Span {
    pub fn len(self) -> u64 {
        self.end - self.start
    }

    pub fn skip(self, count: u64) -> Result<Self> {
        if count > self.len() {
            return Err(TRUNCATED);
        }
        Ok(Self { start: self.start + count, ..self })
    }

    pub fn bytes<const N: usize>(self, src: &mut impl ReadAt, offset: u64) -> Result<[u8; N]> {
        let field = self.skip(offset)?;
        if (N as u64) > field.len() {
            return Err(TRUNCATED);
        }
        let mut bytes = [0; N];
        src.read_exact_at(field.start, &mut bytes)?;
        Ok(bytes)
    }

    pub fn u32(self, src: &mut impl ReadAt, offset: u64) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(src, offset)?))
    }

    pub fn u64(self, src: &mut impl ReadAt, offset: u64) -> Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(src, offset)?))
    }

    /// Remove the next child from the front, consuming at least its eight-byte header.
    pub fn next_box(&mut self, src: &mut impl ReadAt) -> Result<Option<([u8; 4], Span)>> {
        if self.start == self.end {
            return Ok(None);
        }
        let [a, b, c, d, e, f, g, h] = self.bytes(src, 0)?;
        let (size, header) = match u32::from_be_bytes([a, b, c, d]) {
            0 => (self.len(), 8),
            1 => (self.u64(src, 8)?, 16),
            n => (u64::from(n), 8),
        };
        if size < header || size > self.len() {
            return decode_error("m4a: invalid box size");
        }
        let data = Span { start: self.start + header, end: self.start + size };
        self.start = data.end;
        Ok(Some(([e, f, g, h], data)))
    }

    pub fn find(mut self, src: &mut impl ReadAt, kind: &[u8; 4]) -> Result<Option<Self>> {
        while let Some((found, data)) = self.next_box(src)? {
            if &found == kind {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }

    pub fn child(self, src: &mut impl ReadAt, kind: &[u8; 4]) -> Result<Self> {
        self.find(src, kind)?.ok_or(Error::DecodeError("m4a: missing required box"))
    }

    /// Read the fields after creation and modification times in mdhd, mvhd, or tkhd.
    pub fn after_dates(self, src: &mut impl ReadAt) -> Result<Self> {
        match self.bytes::<1>(src, 0)?[0] {
            0 => self.skip(12),
            1 => self.skip(20),
            _ => decode_error("m4a: unsupported header version"),
        }
    }

    pub fn version_zero(self, src: &mut impl ReadAt) -> Result<Self> {
        if self.u32(src, 0)? != 0 {
            return decode_error("m4a: unsupported box version or flags");
        }
        self.skip(4)
    }
}
