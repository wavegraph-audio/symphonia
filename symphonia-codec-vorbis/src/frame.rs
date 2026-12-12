// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::ops::Range;

use symphonia_core::audio::{AudioSpec, PlanarAudioOutput, layouts};
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia_core::dsp::complex::Complex;
use symphonia_core::dsp::mdct::{fill_fft_roots, fill_imdct_rotations, imdct_with_scratch};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::{BitReaderRtl, BufReader, ReadBitsRtl};
use symphonia_core::packet::PacketRef;

use super::common::{BitSet256, ilog};
use super::compact::{CompactBooks, VorbisBook};
use super::dsp::DspChannel;
use super::floor::{Floor, Floor0, Floor1};
use super::headers::{
    IdentHeader, Mode, read_ident_header, read_mode, read_time_domain_transforms,
};
use super::residue::ResidueSetup;
use super::window::fill_window;

enum FloorConfig {
    Zero(Floor0),
    One(Floor1),
}

impl FloorConfig {
    fn floor<'a>(&mut self) -> &mut dyn Floor<CompactBooks<'a>> {
        match self {
            Self::Zero(f) => f,
            Self::One(f) => f,
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Submap {
    floor: usize,
    residue: usize,
}

struct StereoMapping {
    // With two channels, one bit identifies the magnitude channel for each coupling step.
    coupling: [u8; 32],
    steps: usize,
    mux: [u8; 2],
    num_submaps: usize,
    submaps: [Submap; 16],
}

impl StereoMapping {
    fn parse(
        bs: &mut BitReaderRtl<'_>,
        channels: usize,
        floors: usize,
        residues: usize,
    ) -> Result<Self> {
        if bs.read_bits_leq32(16)? != 0 {
            return decode_error("vorbis: invalid mapping type");
        }
        let num_submaps = if bs.read_bool()? { bs.read_bits_leq32(4)? as usize + 1 } else { 1 };
        let steps = if bs.read_bool()? { bs.read_bits_leq32(8)? as usize + 1 } else { 0 };
        if channels == 1 && steps != 0 {
            return decode_error("vorbis: channel coupling in a mono stream");
        }
        let mut coupling = [0; 32];
        for i in 0..steps {
            let magnitude = bs.read_bit()? as u8;
            if magnitude == bs.read_bit()? as u8 {
                return decode_error("vorbis: invalid stereo coupling");
            }
            coupling[i / 8] |= magnitude << (i & 7);
        }
        if bs.read_bits_leq32(2)? != 0 {
            return decode_error("vorbis: reserved mapping flags");
        }
        let mut mux = [0; 2];
        if num_submaps > 1 {
            for m in &mut mux[..channels] {
                *m = bs.read_bits_leq32(4)? as u8;
                if usize::from(*m) >= num_submaps {
                    return decode_error("vorbis: invalid submap");
                }
            }
        }
        let mut submaps = [Submap::default(); 16];
        for map in &mut submaps[..num_submaps] {
            bs.ignore_bits(8)?;
            map.floor = bs.read_bits_leq32(8)? as usize;
            map.residue = bs.read_bits_leq32(8)? as usize;
            if map.floor >= floors || map.residue >= residues {
                return decode_error("vorbis: invalid submap indices");
            }
        }
        Ok(Self { coupling, steps, mux, num_submaps, submaps })
    }
}

/// Storage for up to C floors, residues, and mappings each. Libvorbis commonly uses two of each.
/// Increase C when a setup header needs more, up to the format maximum of 64.
pub struct VorbisSetupStorage<const C: usize> {
    floors: [Option<FloorConfig>; C],
    residues: [Option<ResidueSetup>; C],
    mappings: [Option<StereoMapping>; C],
    modes: [Mode; 64],
}

impl<const C: usize> VorbisSetupStorage<C> {
    /// Empty storage suitable for static initialization.
    pub const fn new() -> Self {
        Self {
            floors: [const { None }; C],
            residues: [const { None }; C],
            mappings: [const { None }; C],
            modes: [Mode { block_flag: false, mapping: 0 }; 64],
        }
    }
}

impl<const C: usize> Default for VorbisSetupStorage<C> {
    fn default() -> Self {
        Self::new()
    }
}

/// Buffers supplied by the application for setup and packet decoding.
pub struct VorbisWorkspace<'w, const C: usize> {
    /// Parsed floor, residue, mapping, and mode structures.
    pub setup: &'w mut VorbisSetupStorage<C>,
    /// One descriptor per codebook. The setup packet's eighth byte, plus one, is the count.
    pub books: &'w mut [VorbisBook],
    /// Shared prefix-tree nodes. A codebook with N used entries needs max(1, N - 1) nodes.
    pub nodes: &'w mut [[u16; 2]],
    /// Window, spectral, overlap, and residue storage in floats.
    pub samples: &'w mut [f32],
    /// Precomputed roots, rotations, and transform scratch.
    pub transform: &'w mut [Complex<f32>],
    /// Residue classifications.
    pub partitions: &'w mut [u8],
}

/// Buffer lengths derived from the Vorbis identification packet.
pub struct VorbisBufferSizes {
    /// Number of f32 values for the decoder.
    pub samples: usize,
    /// Number of complex values for the decoder.
    pub transform: usize,
    /// Worst-case number of residue classifications.
    pub partitions: usize,
    /// Maximum number of output samples per plane in one packet.
    pub frames: usize,
}

impl VorbisBufferSizes {
    /// Inspect a Vorbis I mono or stereo identification packet.
    pub fn parse(packet: &[u8]) -> Result<Self> {
        let id = read_ident_header(&mut BufReader::new(packet))?;
        Self::from_ident(&id)
    }

    fn from_ident(id: &IdentHeader) -> Result<Self> {
        let channels = usize::from(id.n_channels);
        if channels > 2 {
            return unsupported_error("vorbis: frame decoder supports mono and stereo");
        }
        let short = 1 << id.bs0_exp;
        let long = 1 << id.bs1_exp;
        Ok(Self {
            samples: (short + long) / 2 + channels * long * 3,
            transform: short / 4 + long / 4 + long / 8 + long / 4,
            partitions: channels * long / 2,
            frames: long / 2,
        })
    }
}

/// Decodes Vorbis I audio packets with caller-owned storage. The setup packet remains borrowed
/// so vector quantization values can be read directly from its packed representation.
pub struct VorbisFrameDecoder<'w, const C: usize> {
    opts: AudioDecoderOptions,
    spec: AudioSpec,
    ident: IdentHeader,
    setup: &'w mut VorbisSetupStorage<C>,
    books: CompactBooks<'w>,
    num_modes: usize,
    channels: [DspChannel<&'w mut [f32]>; 2],
    windows: [&'w [f32]; 2],
    rotations: [&'w [Complex<f32>]; 2],
    roots: &'w [Complex<f32>],
    scratch: &'w mut [Complex<f32>],
    interleave: &'w mut [f32],
    partitions: &'w mut [u8],
    previous: Option<bool>,
}

impl<'w, const C: usize> VorbisFrameDecoder<'w, C> {
    /// Get the transform block size from the first byte of an audio packet. Ogg readers use
    /// this to establish the granule position of the first page without decoding it twice.
    pub fn block_size(&self, first: u8) -> Result<usize> {
        let mode = self.packet_mode(first)?;
        let exp = if mode.block_flag { self.ident.bs1_exp } else { self.ident.bs0_exp };
        Ok(1 << exp)
    }

    fn packet_mode(&self, first: u8) -> Result<Mode> {
        if first & 1 != 0 {
            return decode_error("vorbis: expected audio packet");
        }
        let mask = (1 << ilog((self.num_modes - 1) as u32)) - 1;
        let index = usize::from((first >> 1) & mask);
        self.setup.modes[..self.num_modes]
            .get(index)
            .copied()
            .ok_or(Error::DecodeError("vorbis: invalid mode"))
    }

    /// Initialize from the identification and setup packets of a Vorbis logical stream.
    pub fn try_new(
        identification: &[u8],
        setup_packet: &'w [u8],
        work: VorbisWorkspace<'w, C>,
        opts: AudioDecoderOptions,
    ) -> Result<Self> {
        let ident = read_ident_header(&mut BufReader::new(identification))?;
        let sizes = VorbisBufferSizes::from_ident(&ident)?;
        if work.samples.len() < sizes.samples
            || work.transform.len() < sizes.transform
            || work.partitions.len() < sizes.partitions
        {
            return Err(Error::LimitError("vorbis: DSP workspace too short"));
        }
        let data = super::compact::setup_payload(setup_packet)?;
        let mut bs = BitReaderRtl::new(data);
        let book_count = bs.read_bits_leq32(8)? as usize + 1;
        let books = work
            .books
            .get_mut(..book_count)
            .ok_or(Error::LimitError("vorbis: codebook descriptors"))?;
        let mut next = 0;
        for book in books.iter_mut() {
            *book = VorbisBook::read(&mut bs, data, work.nodes, &mut next)?;
        }
        read_time_domain_transforms(&mut bs)?;
        let nchan = usize::from(ident.n_channels);
        let nf = bs.read_bits_leq32(6)? as usize + 1;
        for slot in
            work.setup.floors.get_mut(..nf).ok_or(Error::LimitError("vorbis: floor storage"))?
        {
            *slot = Some(match bs.read_bits_leq32(16)? {
                0 => FloorConfig::Zero(Floor0::read(
                    &mut bs,
                    ident.bs0_exp,
                    ident.bs1_exp,
                    book_count,
                    false,
                )?),
                1 => FloorConfig::One(Floor1::read(&mut bs, book_count)?),
                _ => return decode_error("vorbis: unknown floor type"),
            });
        }
        let nr = bs.read_bits_leq32(6)? as usize + 1;
        for slot in
            work.setup.residues.get_mut(..nr).ok_or(Error::LimitError("vorbis: residue storage"))?
        {
            let kind = bs.read_bits_leq32(16)? as u16;
            if kind > 2 {
                return decode_error("vorbis: unknown residue type");
            }
            *slot = Some(ResidueSetup::read(&mut bs, kind, book_count)?);
        }
        let nm = bs.read_bits_leq32(6)? as usize + 1;
        for slot in
            work.setup.mappings.get_mut(..nm).ok_or(Error::LimitError("vorbis: mapping storage"))?
        {
            *slot = Some(StereoMapping::parse(&mut bs, nchan, nf, nr)?);
        }
        let num_modes = bs.read_bits_leq32(6)? as usize + 1;
        for slot in &mut work.setup.modes[..num_modes] {
            *slot = read_mode(&mut bs, nm as u8)?;
        }
        if !bs.read_bool()? {
            return decode_error("vorbis: setup framing flag");
        }

        let l = 1 << ident.bs1_exp;
        let s = 1 << ident.bs0_exp;
        let (win0, rest) = work.samples.split_at_mut(s / 2);
        let (win1, rest) = rest.split_at_mut(l / 2);
        fill_window(win0);
        fill_window(win1);
        let (interleave, mut channel_work) = rest.split_at_mut(nchan * l / 2);
        let channels = core::array::from_fn(|i| {
            let half = if i < nchan { l / 2 } else { 0 };
            let (floor, rest) = core::mem::take(&mut channel_work).split_at_mut(half);
            let (residue, rest) = rest.split_at_mut(half);
            let (imdct, rest) = rest.split_at_mut(2 * half);
            let (overlap, rest) = rest.split_at_mut(half);
            channel_work = rest;
            overlap.fill(0.0);
            DspChannel { floor, residue, imdct, overlap, bs0: s, bs1: l, do_not_decode: false }
        });
        let (rot0, rest) = work.transform.split_at_mut(s / 4);
        let (rot1, rest) = rest.split_at_mut(l / 4);
        let (roots, rest) = rest.split_at_mut(l / 8);
        fill_imdct_rotations(rot0, 1.0);
        fill_imdct_rotations(rot1, 1.0);
        fill_fft_roots(roots);
        let layout =
            if nchan == 1 { layouts::CHANNEL_LAYOUT_MONO } else { layouts::CHANNEL_LAYOUT_STEREO };
        let spec = AudioSpec::new(ident.sample_rate, layout);
        Ok(Self {
            opts,
            spec,
            ident,
            books: CompactBooks { descriptors: books, nodes: &work.nodes[..next], data },
            setup: work.setup,
            num_modes,
            channels,
            windows: [win0, win1],
            rotations: [rot0, rot1],
            roots,
            scratch: &mut rest[..l / 4],
            interleave,
            partitions: work.partitions,
            previous: None,
        })
    }
}

impl<const C: usize> AudioFrameDecoder for VorbisFrameDecoder<'_, C> {
    type Sample = f32;

    fn spec(&self) -> Option<&AudioSpec> {
        Some(&self.spec)
    }

    fn reset(&mut self) {
        for ch in &mut self.channels {
            ch.reset();
        }
        self.previous = None;
    }

    fn decode_into<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        pkt: &PacketRef<'_>,
        out: &mut O,
    ) -> Result<Range<usize>> {
        let first = pkt.data.first().copied().ok_or(Error::DecodeError("vorbis: empty packet"))?;
        let mode = self.packet_mode(first)?;
        let mut bs = BitReaderRtl::new(pkt.data);
        let window_flags = if mode.block_flag { 2 } else { 0 };
        bs.ignore_bits(1 + ilog((self.num_modes - 1) as u32) + window_flags)?;
        let exp = if mode.block_flag { self.ident.bs1_exp } else { self.ident.bs0_exp };
        let n = 1usize << exp;
        let prev = self.previous.unwrap_or(mode.block_flag);
        let previous_block = 1usize << if prev { self.ident.bs1_exp } else { self.ident.bs0_exp };
        let frames = (n + previous_block) / 4;
        let nchan = usize::from(self.ident.n_channels);
        let mut planes: [&mut [f32]; 2] = Default::default();
        {
            let mut iter = out.prepare_planes(&self.spec, frames)?;
            for p in &mut planes[..nchan] {
                *p = iter
                    .next()
                    .and_then(|p| p.get_mut(..frames))
                    .ok_or(Error::LimitError("vorbis: output plane too short"))?;
            }
        }
        let mapping =
            self.setup.mappings[usize::from(mode.mapping)].as_ref().expect("parsed mapping");
        let channels = &mut self.channels[..nchan];
        for (ch, &mux) in channels.iter_mut().zip(&mapping.mux) {
            let submap = &mapping.submaps[usize::from(mux)];
            let config = self.setup.floors[submap.floor].as_mut().expect("parsed floor");
            let floor = config.floor();
            floor.read_channel(&mut bs, &self.books)?;
            ch.do_not_decode = floor.is_unused();
            if ch.do_not_decode {
                ch.floor[..n / 2].fill(0.0);
            }
            else {
                floor.synthesis(exp, ch.floor)?;
            }
        }
        if mapping.steps != 0 && channels[0].do_not_decode != channels[1].do_not_decode {
            channels[0].do_not_decode = false;
            channels[1].do_not_decode = false;
        }
        for (i, sub) in mapping.submaps[..mapping.num_submaps].iter().enumerate() {
            let mut selected = BitSet256::default();
            for (ch, &mux) in mapping.mux[..nchan].iter().enumerate() {
                if usize::from(mux) == i {
                    selected.set(ch);
                }
            }
            let residue = self.setup.residues[sub.residue].as_ref().expect("parsed residue");
            residue.decode(
                &mut bs,
                exp,
                &self.books,
                &selected,
                channels,
                self.partitions,
                self.interleave,
            )?;
        }
        for step in (0..mapping.steps).rev() {
            let (left, right) = channels.split_at_mut(1);
            let (m, a) = if (mapping.coupling[step / 8] >> (step & 7)) & 1 == 0 {
                (&mut left[0], &mut right[0])
            }
            else {
                (&mut right[0], &mut left[0])
            };
            for (m, a) in m.residue[..n / 2].iter_mut().zip(&mut a.residue[..n / 2]) {
                (*m, *a) = if *m > 0.0 {
                    if *a > 0.0 { (*m, *m - *a) } else { (*m + *a, *m) }
                }
                else if *a > 0.0 {
                    (*m, *m + *a)
                }
                else {
                    (*m - *a, *m)
                };
            }
        }
        let rot = self.rotations[usize::from(mode.block_flag)];
        for (ch, plane) in channels.iter_mut().zip(&mut planes) {
            if !ch.do_not_decode {
                for (f, &r) in ch.floor[..n / 2].iter_mut().zip(&ch.residue[..n / 2]) {
                    *f *= r;
                }
            }
            ch.synth(
                mode.block_flag,
                prev,
                self.windows,
                |spec, out| {
                    imdct_with_scratch(spec, out, &mut self.scratch[..n / 4], rot, self.roots)
                },
                plane,
            );
        }
        let first = self.previous.is_none();
        self.previous = Some(mode.block_flag);
        if !self.opts.gapless {
            return Ok(0..frames);
        }
        if first {
            return Ok(0..0);
        }
        let end = frames.saturating_sub(pkt.trim_end.get().min(frames as u64) as usize);
        Ok((pkt.trim_start.get().min(end as u64) as usize)..end)
    }
}
