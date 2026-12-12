// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{IoResult, ReadBitsLtr, message_error};

// Seven bits cover common MPEG and AAC codewords with 384 bytes per codebook.
const PREFIX_BITS: u32 = 7;
const PREFIX_SIZE: usize = 1 << PREFIX_BITS;

struct Prefix {
    edges: [i16; PREFIX_SIZE],
    lengths: [u8; PREFIX_SIZE],
}

/// A complete, MSB-first Huffman prefix tree suitable for static storage.
/// A tree with N internal nodes encodes N + 1 symbols in four bytes per internal node
/// plus a fixed lookup table for the first seven bits.
pub struct HuffmanTree<const N: usize> {
    nodes: [[i16; 2]; N],
    prefix: Prefix,
}

impl<const N: usize> HuffmanTree<N> {
    /// Build a tree from right-aligned codewords, bit lengths, and symbol values.
    ///
    /// # Panics
    ///
    /// Panics for invalid or incomplete prefix codes, lengths outside 1..=32, or node indices
    /// or symbols exceeding i16::MAX. Use this constructor in a constant for fixed codebooks.
    pub const fn new(codes: &[u32], lengths: &[u8], values: &[u16]) -> Self {
        assert!(N > 0 && N <= i16::MAX as usize);
        assert!(
            codes.len() == N + 1 && lengths.len() == codes.len() && values.len() == codes.len()
        );
        let mut nodes = [[0; 2]; N];
        let mut next = 1;
        let mut symbol = 0;
        while symbol < codes.len() {
            let mut node = 0;
            let mut shift = lengths[symbol];
            assert!(shift > 0 && shift <= 32 && (shift == 32 || codes[symbol] >> shift == 0));
            assert!(values[symbol] <= i16::MAX as u16);
            loop {
                shift -= 1;
                let bit = ((codes[symbol] >> shift) & 1) as usize;
                let edge = nodes[node][bit];
                if shift == 0 {
                    assert!(edge == 0);
                    nodes[node][bit] = !(values[symbol] as i16);
                    break;
                }
                assert!(edge >= 0);
                if edge == 0 {
                    assert!(next < N);
                    nodes[node][bit] = next as i16;
                    next += 1;
                }
                node = nodes[node][bit] as usize;
            }
            symbol += 1;
        }
        assert!(next == N);
        let mut prefix = Prefix { edges: [0; PREFIX_SIZE], lengths: [0; PREFIX_SIZE] };
        let mut index = 0;
        while index < PREFIX_SIZE {
            let mut edge = 0i16;
            let mut length = 0;
            while length < PREFIX_BITS as u8 && edge >= 0 {
                length += 1;
                let bit = (index >> (PREFIX_BITS as u8 - length)) & 1;
                edge = nodes[edge as usize][bit];
            }
            prefix.edges[index] = edge;
            prefix.lengths[index] = length;
            index += 1;
        }
        Self { nodes, prefix }
    }

    /// Borrow this tree for use alongside codebooks of other sizes.
    pub const fn as_codebook(&self) -> HuffmanCodebook<'_> {
        HuffmanCodebook { nodes: &self.nodes, prefix: Some(&self.prefix) }
    }
}

/// A borrowed view of a fixed Huffman tree.
#[derive(Clone, Copy)]
pub struct HuffmanCodebook<'a> {
    nodes: &'a [[i16; 2]],
    prefix: Option<&'a Prefix>,
}

impl HuffmanCodebook<'_> {
    /// Empty codebook for a table selector with no symbols.
    pub const EMPTY: Self = Self { nodes: &[], prefix: None };

    /// Whether this codebook has no symbols.
    pub const fn is_empty(&self) -> bool {
        self.prefix.is_none()
    }

    /// Read one symbol and return its value and codeword length.
    #[inline]
    pub fn read(&self, bits: &mut impl ReadBitsLtr) -> IoResult<(u16, u32)> {
        let Some(prefix) = self.prefix
        else {
            return Err(message_error("empty Huffman codebook"));
        };
        bits.prefetch_buffered_bits(u32::BITS)?;
        // A codeword is at most 32 bits. Look up its prefix and resolve any suffix in a local
        // copy of the cache. A symbol is valid only if all of its bits were actually available.
        let mut word = (bits.get_bits() >> u32::BITS) as u32;
        let index = (word >> (u32::BITS - PREFIX_BITS)) as usize;
        let mut len = u32::from(prefix.lengths[index]);
        let mut edge = prefix.edges[index];
        word <<= PREFIX_BITS;
        while edge >= 0 {
            edge = self.nodes[edge as usize][(word >> (u32::BITS - 1)) as usize];
            word <<= 1;
            len += 1;
        }
        if len <= bits.num_bits_left() {
            bits.consume_bits(len);
            return Ok((!edge as u16, len));
        }
        // A short cache can end in the middle of a codeword. Read only the bits required so a
        // stream-backed reader can finish on its last byte without reading ahead into another.
        let mut node = 0;
        let mut len = 0;
        loop {
            let edge = self.nodes[node][bits.read_bit()? as usize];
            len += 1;
            if edge < 0 {
                return Ok((!edge as u16, len));
            }
            node = edge as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{BitReaderLtr, BitStreamLtr, BufReader};

    // The nonzero codes are 1, 01, 001, ... through the maximum supported length.
    const TREE: HuffmanTree<32> = {
        let mut codes = [1; 33];
        let mut lengths = [32; 33];
        let mut values = [0x7fff; 33];
        let mut i = 0;
        while i < 32 {
            lengths[i] = i as u8 + 1;
            values[i] = i as u16;
            i += 1;
        }
        codes[32] = 0;
        HuffmanTree::new(&codes, &lengths, &values)
    };

    #[test]
    fn reads_all_lengths_on_both_sides_of_byte_boundaries() {
        for len in 1..=32 {
            for leading in 0..8 {
                let mut bytes = [0u8; 6];
                let last_bit = leading + len - 1;
                bytes[(last_bit / 8) as usize] = 1 << (7 - last_bit % 8);
                let sentinel = last_bit + 1;
                bytes[(sentinel / 8) as usize] |= 1 << (7 - sentinel % 8);

                let mut slice = BitReaderLtr::new(&bytes);
                let mut source = BufReader::new(&bytes);
                let mut stream = BitStreamLtr::new(&mut source);
                slice.ignore_bits(leading).unwrap();
                stream.ignore_bits(leading).unwrap();
                let expected = (len as u16 - 1, len);
                assert_eq!(TREE.as_codebook().read(&mut slice).unwrap(), expected);
                assert_eq!(TREE.as_codebook().read(&mut stream).unwrap(), expected);
                assert_eq!(slice.read_bit().unwrap(), 1);
                assert_eq!(stream.read_bit().unwrap(), 1);
            }
        }
    }

    #[test]
    fn rejects_truncated_codes_and_accepts_codes_ending_at_eof() {
        let bytes = [0u8; 4];
        for missing in 0..=32 {
            let mut slice = BitReaderLtr::new(&bytes);
            let mut source = BufReader::new(&bytes);
            let mut stream = BitStreamLtr::new(&mut source);
            slice.ignore_bits(missing).unwrap();
            stream.ignore_bits(missing).unwrap();
            let from_slice = TREE.as_codebook().read(&mut slice);
            let from_stream = TREE.as_codebook().read(&mut stream);
            if missing == 0 {
                assert_eq!(from_slice.unwrap(), (0x7fff, 32));
                assert_eq!(from_stream.unwrap(), (0x7fff, 32));
            }
            else {
                assert!(from_slice.is_err() && from_stream.is_err());
            }
            assert!(slice.read_bit().is_err() && stream.read_bit().is_err());
        }

        let mut source = BufReader::new(&[1, 0xa5]);
        let mut stream = BitStreamLtr::new(&mut source);
        stream.ignore_bits(7).unwrap();
        assert!(HuffmanCodebook::EMPTY.read(&mut stream).is_err());
        assert_eq!(TREE.as_codebook().read(&mut stream).unwrap(), (0, 1));
        assert_eq!(source.read_buf_bytes_available_ref(), [0xa5]);
    }

    #[test]
    fn reads_across_a_drained_word() {
        let mut bytes = [0; 12];
        bytes[11] = 0b0000_0101;
        let mut slice = BitReaderLtr::new(&bytes);
        slice.ignore_bits(61).unwrap();
        assert_eq!(TREE.as_codebook().read(&mut slice).unwrap(), (0x7fff, 32));
        assert_eq!(slice.read_bits_leq32(3).unwrap(), 5);
        assert!(TREE.as_codebook().read(&mut slice).is_err());
    }
}
