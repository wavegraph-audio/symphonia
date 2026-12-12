// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::errors::{Error, Result, decode_error};
use symphonia_core::io::{BitReaderRtl, FiniteBitStream, ReadBitsRtl};

use super::common::{Book, Books, ilog};

const EMPTY_EDGE: u16 = u16::MAX;
const LEAF: u16 = 1 << 15;

#[derive(Clone, Copy)]
struct Lookup {
    lookup_type: u8,
    value_bits: u8,
    sequence: bool,
    radix: u32,
    start: usize,
    min: f32,
    delta: f32,
}

/// One codebook descriptor in a caller's Vorbis setup workspace.
#[derive(Clone, Copy)]
pub struct VorbisBook {
    root: usize,
    dimensions: u16,
    lookup: Option<Lookup>,
}

impl VorbisBook {
    /// Initial value for caller-owned arrays of descriptors.
    pub const EMPTY: Self = Self { root: 0, dimensions: 0, lookup: None };

    pub(super) fn read(
        bs: &mut BitReaderRtl<'_>,
        data: &[u8],
        pool: &mut [[u16; 2]],
        next: &mut usize,
    ) -> Result<Self> {
        let root = *next;
        let mut tree = PrefixTree::new(&mut pool[root..])?;
        let (dimensions, lookup) = read_book(bs, data, |len, entry| tree.insert(len, entry))?;
        *next += tree.finish()?;
        Ok(Self { root, dimensions, lookup })
    }

    /// Count the descriptors and tree nodes a valid setup packet needs before assigning storage.
    pub fn storage_requirements(setup_packet: &[u8]) -> Result<(usize, usize)> {
        let data = setup_payload(setup_packet)?;
        let mut bs = BitReaderRtl::new(data);
        let books = bs.read_bits_leq32(8)? as usize + 1;
        let mut nodes: usize = 0;
        for _ in 0..books {
            let mut entries: usize = 0;
            read_book(&mut bs, data, |_, _| {
                entries += 1;
                Ok(())
            })?;
            nodes = nodes
                .checked_add(entries.saturating_sub(1).max(1))
                .ok_or(Error::LimitError("vorbis: codebook tree size"))?;
        }
        Ok((books, nodes))
    }
}

pub(super) fn setup_payload(setup_packet: &[u8]) -> Result<&[u8]> {
    setup_packet
        .strip_prefix(b"\x05vorbis")
        .ok_or(Error::DecodeError("vorbis: invalid setup header"))
}

fn read_book(
    bs: &mut BitReaderRtl<'_>,
    data: &[u8],
    mut accept: impl FnMut(usize, u32) -> Result<()>,
) -> Result<(u16, Option<Lookup>)> {
    if bs.read_bits_leq32(24)? != 0x564342 {
        return decode_error("vorbis: invalid codebook sync");
    }
    let dimensions = bs.read_bits_leq32(16)? as u16;
    let entries = bs.read_bits_leq32(24)?;
    if dimensions == 0 || entries == 0 {
        return decode_error("vorbis: empty codebook");
    }
    if dimensions > 32 {
        return Err(Error::LimitError("vorbis: more than 32 vector dimensions"));
    }

    if bs.read_bool()? {
        let mut len = bs.read_bits_leq32(5)? + 1;
        let mut entry = 0;
        while entry < entries {
            if len > 32 {
                return decode_error("vorbis: ordered codeword exceeds 32 bits");
            }
            let count = bs.read_bits_leq32(ilog(entries - entry))?;
            if count > entries - entry {
                return decode_error("vorbis: too many ordered codewords");
            }
            for index in entry..entry + count {
                accept(len as usize, index)?;
            }
            entry += count;
            len += 1;
        }
    }
    else {
        let sparse = bs.read_bool()?;
        for entry in 0..entries {
            if !sparse || bs.read_bool()? {
                let len = bs.read_bits_leq32(5)? + 1;
                accept(len as usize, entry)?;
            }
        }
    }

    let lookup_type = bs.read_bits_leq32(4)? as u8;
    let lookup = match lookup_type {
        0 => None,
        1 | 2 => {
            let min = unpack_float(bs.read_bits_leq32(32)?);
            let delta = unpack_float(bs.read_bits_leq32(32)?);
            let value_bits = bs.read_bits_leq32(4)? as u8 + 1;
            let sequence = bs.read_bool()?;
            let radix = if lookup_type == 1 {
                lookup1_values(entries, dimensions)
            }
            else {
                entries
                    .checked_mul(u32::from(dimensions))
                    .ok_or(Error::LimitError("vorbis: lookup size"))?
            };
            let start = bit_pos(data, bs)?;
            let nbits = radix
                .checked_mul(u32::from(value_bits))
                .ok_or(Error::LimitError("vorbis: lookup size"))?;
            bs.ignore_bits(nbits)?;
            Some(Lookup { lookup_type, value_bits, sequence, radix, start, min, delta })
        }
        _ => return decode_error("vorbis: unknown vector lookup"),
    };
    Ok((dimensions, lookup))
}

/// Bit offset within a setup packet, which stays borrowed for the life of the decoder.
pub(super) fn bit_pos(data: &[u8], bs: &BitReaderRtl<'_>) -> Result<usize> {
    let total = data.len().checked_mul(8).ok_or(Error::LimitError("vorbis: setup packet size"))?;
    Ok(total - bs.bits_left() as usize)
}

fn unpack_float(value: u32) -> f32 {
    use num_traits::float::Float;
    let exp = ((value & 0x7fe0_0000) >> 21) as i32 - 788;
    let v = (value & 0x1f_ffff) as f32 * Float::powi(2.0f32, exp);
    if value >> 31 == 0 { v } else { -v }
}

// Largest radix whose power does not exceed the number of entries, including exact powers.
fn lookup1_values(entries: u32, dimensions: u16) -> u32 {
    let mut lo = 1;
    let mut hi = entries;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if mid.checked_pow(u32::from(dimensions)).is_some_and(|p| p <= entries) {
            lo = mid;
        }
        else {
            hi = mid - 1;
        }
    }
    lo
}

struct PrefixTree<'a> {
    nodes: &'a mut [[u16; 2]],
    count: usize,
    next_code: [u32; 33],
}

impl<'a> PrefixTree<'a> {
    fn new(nodes: &'a mut [[u16; 2]]) -> Result<Self> {
        *nodes.first_mut().ok_or(Error::LimitError("vorbis: codebook node storage"))? =
            [EMPTY_EDGE; 2];
        Ok(Self { nodes, count: 1, next_code: [0; 33] })
    }

    fn insert(&mut self, len: usize, entry: u32) -> Result<()> {
        if entry >= u32::from(LEAF - 1) {
            return Err(Error::LimitError("vorbis: codebook symbol exceeds 15 bits"));
        }
        let code = self.next_code[len];
        if len < 32 && code >> len != 0 {
            return decode_error("vorbis: overspecified codebook");
        }
        let mut node = 0;
        for shift in (0..len).rev() {
            let branch = ((code >> shift) & 1) as usize;
            let edge = self.nodes[node][branch];
            if shift == 0 {
                if edge != EMPTY_EDGE {
                    return decode_error("vorbis: repeated codeword");
                }
                self.nodes[node][branch] = LEAF | entry as u16;
            }
            else if edge == EMPTY_EDGE {
                if self.count >= usize::from(LEAF) || self.count >= self.nodes.len() {
                    return Err(Error::LimitError("vorbis: codebook node storage"));
                }
                self.nodes[node][branch] = self.count as u16;
                self.nodes[self.count] = [EMPTY_EDGE; 2];
                node = self.count;
                self.count += 1;
            }
            else if edge & LEAF != 0 {
                return decode_error("vorbis: prefix is already a leaf");
            }
            else {
                node = usize::from(edge);
            }
        }

        // Advance the lowest unused prefix, then propagate the changed branch to longer codes.
        for i in (1..=len).rev() {
            if i > 1 && self.next_code[i] & 1 != 0 {
                self.next_code[i] = self.next_code[i - 1] << 1;
                break;
            }
            self.next_code[i] = self.next_code[i].wrapping_add(1);
            if i == 1 {
                break;
            }
        }
        let branch = self.next_code[len];
        for (i, next) in self.next_code[len + 1..].iter_mut().enumerate() {
            let shift = i + 1;
            if *next != code << shift {
                break;
            }
            *next = branch << shift;
        }
        Ok(())
    }

    fn finish(self) -> Result<usize> {
        if self.count == 1 && self.nodes[0] == [EMPTY_EDGE; 2] {
            return Ok(1);
        }
        // The 2015 Vorbis erratum maps both one-bit words to a single declared symbol.
        if self.count == 1 && self.nodes[0][0] != EMPTY_EDGE && self.nodes[0][1] == EMPTY_EDGE {
            self.nodes[0][1] = self.nodes[0][0];
        }
        if self.nodes[..self.count].iter().flatten().any(|&e| e == EMPTY_EDGE) {
            return decode_error("vorbis: incomplete codebook");
        }
        Ok(self.count)
    }
}

pub(super) struct CompactBooks<'a> {
    pub descriptors: &'a [VorbisBook],
    pub nodes: &'a [[u16; 2]],
    pub data: &'a [u8],
}

pub(super) struct CompactBook<'a> {
    descriptor: &'a VorbisBook,
    nodes: &'a [[u16; 2]],
    data: &'a [u8],
}

impl Books for CompactBooks<'_> {
    type Entry<'a>
        = CompactBook<'a>
    where
        Self: 'a;
    fn len(&self) -> usize {
        self.descriptors.len()
    }
    fn book(&self, i: usize) -> CompactBook<'_> {
        let descriptor = &self.descriptors[i];
        CompactBook { descriptor, nodes: &self.nodes[descriptor.root..], data: self.data }
    }
}

impl Book for CompactBook<'_> {
    fn dimensions(&self) -> u16 {
        self.descriptor.dimensions
    }

    fn scalar(&self, bs: &mut BitReaderRtl<'_>) -> Result<u32> {
        let mut node = 0;
        loop {
            let edge = self.nodes[node][bs.read_bit()? as usize];
            if edge == EMPTY_EDGE {
                return decode_error("vorbis: empty scalar codebook");
            }
            if edge & LEAF != 0 {
                return Ok(u32::from(edge & !LEAF));
            }
            node = usize::from(edge);
        }
    }

    fn vector<'a>(
        &'a self,
        bs: &mut BitReaderRtl<'_>,
        scratch: &'a mut [f32; 32],
    ) -> Result<&'a [f32]> {
        let lookup = self
            .descriptor
            .lookup
            .ok_or(Error::DecodeError("vorbis: expected a vector codebook"))?;
        let entry = self.scalar(bs)?;
        let mut quotient = entry;
        let mut last = 0.0;
        let out = &mut scratch[..usize::from(self.descriptor.dimensions)];
        for (i, value) in out.iter_mut().enumerate() {
            let index = if lookup.lookup_type == 1 {
                let digit = quotient % lookup.radix;
                quotient /= lookup.radix;
                digit as usize
            }
            else {
                entry as usize * usize::from(self.descriptor.dimensions) + i
            };
            let pos = lookup.start + index * usize::from(lookup.value_bits);
            // The setup parser verified every multiplicand fits. Read up to 16 little-endian bits.
            let start = pos / 8;
            let bytes = &self.data[start..];
            let word = u32::from(bytes[0])
                | u32::from(bytes.get(1).copied().unwrap_or(0)) << 8
                | u32::from(bytes.get(2).copied().unwrap_or(0)) << 16;
            let m = (word >> (pos & 7)) & ((1 << lookup.value_bits) - 1);
            *value = m as f32 * lookup.delta + lookup.min + last;
            if lookup.sequence {
                last = *value;
            }
        }
        Ok(out)
    }
}
