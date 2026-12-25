// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::ops::Range;

#[cfg(feature = "alloc")]
use symphonia_core::audio::{AsGenericAudioBufferRef, AudioBuffer, GenericAudioBufferRef};
use symphonia_core::audio::{AudioSpec, PlanarAudioOutput};
#[cfg(feature = "alloc")]
use symphonia_core::codecs::CodecInfo;
use symphonia_core::codecs::audio::{AudioCodecId, AudioDecoderOptions, AudioFrameDecoder};
#[cfg(feature = "alloc")]
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, FinalizeResult};
#[cfg(feature = "alloc")]
use symphonia_core::codecs::registry::{RegisterableAudioDecoder, SupportedAudioCodec};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::FiniteStream;
use symphonia_core::packet::PacketRef;
#[cfg(feature = "alloc")]
use symphonia_core::support_audio_codec;

#[cfg(feature = "alloc")]
use alloc::boxed::Box;

#[cfg(feature = "mp1")]
use symphonia_core::codecs::audio::well_known::CODEC_ID_MP1;
#[cfg(feature = "mp2")]
use symphonia_core::codecs::audio::well_known::CODEC_ID_MP2;
#[cfg(feature = "mp3")]
use symphonia_core::codecs::audio::well_known::CODEC_ID_MP3;

use super::{common::*, header};

#[cfg(feature = "mp1")]
use crate::layer1;
#[cfg(feature = "mp2")]
use crate::layer2;
#[cfg(feature = "mp3")]
use crate::layer3;

// The caller owns storage for the largest enabled layer.
#[allow(clippy::large_enum_variant)]
enum State {
    #[cfg(feature = "mp1")]
    Layer1(layer1::Layer1),
    #[cfg(feature = "mp2")]
    Layer2(layer2::Layer2),
    #[cfg(feature = "mp3")]
    Layer3(layer3::Layer3, [f32; layer3::SCRATCH_LEN]),
}

/// Information available from the four bytes at the start of an MPEG audio frame.
#[derive(Debug)]
pub struct MpaFrameInfo {
    /// Size of the entire encoded frame, including its four-byte header.
    pub frame_len: usize,
    /// Number of untrimmed PCM frames per channel.
    pub frames: u16,
    /// MPEG audio codec for this frame.
    pub codec: AudioCodecId,
    /// Sample rate and channel layout for this frame.
    pub spec: AudioSpec,
}

impl MpaFrameInfo {
    /// Largest encoded frame supported by the MPEG audio header parser.
    pub const MAX_FRAME_LEN: usize = header::MAX_MPEG_FRAME_SIZE;

    /// Inspect a header at a known frame boundary, before reading the rest of the packet.
    pub fn parse(bytes: [u8; 4]) -> Result<Self> {
        let header = header::parse_synced_header(u32::from_be_bytes(bytes))?;
        Ok(Self {
            frame_len: header::MPEG_HEADER_LEN + header.frame_size,
            frames: header.num_frames(),
            codec: header.codec(),
            spec: header.spec(),
        })
    }
}

/// Decodes MPEG audio packets directly into caller-provided planar PCM storage.
///
/// One packet contains one complete MPEG audio frame. Keep the decoder across packets to
/// preserve synthesis history and the Layer III bit reservoir. Output storage can change
/// between calls. All mutable state is inline. On small stacks, initialize the decoder
/// in static storage using the constructor for the desired layer.
///
/// ```
/// use symphonia_bundle_mp3::MpaFrameDecoder;
/// use symphonia_core::codecs::audio::well_known::CODEC_ID_MP3;
/// use symphonia_core::errors::Result;
/// use symphonia_core::packet::PacketRef;
///
/// # fn play_stereo(left: &[f32], right: &[f32]) {}
/// fn play_stereo_stream(packets: &[PacketRef<'_>], pcm: &mut [[f32; 1152]; 2]) -> Result<()> {
///     let mut decoder = MpaFrameDecoder::try_new(CODEC_ID_MP3, &Default::default())?;
///     for packet in packets {
///         let valid = decoder.decode_into(packet, pcm)?;
///         play_stereo(&pcm[0][valid.clone()], &pcm[1][valid]);
///     }
///     Ok(())
/// }
/// ```
pub struct MpaFrameDecoder {
    stream: Stream,
    state: State,
}

// Both storage models enforce the same packet, signal format, and trimming rules.
struct Stream {
    codec: AudioCodecId,
    opts: AudioDecoderOptions,
    spec: Option<AudioSpec>,
}

impl MpaFrameDecoder {
    /// Create a frame decoder for an enabled MPEG audio layer.
    pub fn try_new(codec: AudioCodecId, opts: &AudioDecoderOptions) -> Result<Self> {
        match codec {
            #[cfg(feature = "mp1")]
            CODEC_ID_MP1 => Ok(Self::mp1(*opts)),
            #[cfg(feature = "mp2")]
            CODEC_ID_MP2 => Ok(Self::mp2(*opts)),
            #[cfg(feature = "mp3")]
            CODEC_ID_MP3 => Ok(Self::mp3(*opts)),
            _ => unsupported_error("mpa: invalid codec"),
        }
    }

    /// Construct a Layer 1 decoder in caller-owned storage.
    #[cfg(feature = "mp1")]
    pub const fn mp1(opts: AudioDecoderOptions) -> Self {
        Self {
            stream: Stream::new(CODEC_ID_MP1, opts),
            state: State::Layer1(layer1::Layer1::new()),
        }
    }

    /// Construct a Layer 2 decoder in caller-owned storage.
    #[cfg(feature = "mp2")]
    pub const fn mp2(opts: AudioDecoderOptions) -> Self {
        Self {
            stream: Stream::new(CODEC_ID_MP2, opts),
            state: State::Layer2(layer2::Layer2::new()),
        }
    }

    /// Construct a Layer 3 decoder in caller-owned storage.
    #[cfg(feature = "mp3")]
    pub const fn mp3(opts: AudioDecoderOptions) -> Self {
        Self {
            stream: Stream::new(CODEC_ID_MP3, opts),
            state: State::Layer3(layer3::Layer3::new(), [0.0; layer3::SCRATCH_LEN]),
        }
    }

    /// Get the signal specification established by the first successfully decoded packet.
    pub fn spec(&self) -> Option<&AudioSpec> {
        self.stream.spec.as_ref()
    }

    /// Reset the synthesis history and bit reservoir after a discontinuity in this stream.
    pub fn reset(&mut self) {
        match &mut self.state {
            #[cfg(feature = "mp1")]
            State::Layer1(layer) => layer.reset(),
            #[cfg(feature = "mp2")]
            State::Layer2(layer) => layer.reset(),
            #[cfg(feature = "mp3")]
            State::Layer3(layer, _) => layer.reset(),
        }
    }

    /// Decode a complete packet into the first one or two output planes, in channel order.
    ///
    /// Each plane must hold the full untrimmed frame (at most 1,152 samples). The returned range
    /// selects the samples to play from each plane, accounting for packet trims when gapless
    /// playback is enabled. Samples beyond the untrimmed frame and extra planes are untouched.
    ///
    /// An undersized output returns [`Error::LimitError`] before decoding starts. The caller can
    /// retry the same packet with more space. Discard any output from a malformed packet.
    pub fn decode_into<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        match &mut self.state {
            #[cfg(feature = "mp1")]
            State::Layer1(layer) => self.stream.decode_into(packet, output, layer),
            #[cfg(feature = "mp2")]
            State::Layer2(layer) => self.stream.decode_into(packet, output, layer),
            #[cfg(feature = "mp3")]
            State::Layer3(layer, scratch) => {
                self.stream.decode_into(packet, output, &mut layer.with_scratch(scratch))
            }
        }
    }
}

/// Decodes Layer III packets with caller-provided spectral storage.
///
/// Keep one decoder per stream. Each owns its bit reservoir, overlap samples, and synthesis
/// history. Streams decoded in turn can share one workspace, saving 9 KiB of persistent
/// storage per stream compared with [`MpaFrameDecoder`]. No allocation is required.
///
/// A stereo output buffer sized for larger codecs can lend its unused tail to the decoder.
/// Each MP3 packet produces at most 1,152 PCM frames per channel.
///
/// ```
/// use symphonia_bundle_mp3::Mp3FrameDecoder;
/// use symphonia_core::errors::Result;
/// use symphonia_core::packet::PacketRef;
///
/// fn decode(
///     decoder: &mut Mp3FrameDecoder,
///     packet: &PacketRef<'_>,
///     planes: &mut [[f32; 4608]; 2],
/// ) -> Result<core::ops::Range<usize>> {
///     let [left, right] = planes;
///     let (left, scratch) = left.split_at_mut(1152);
///     decoder.decode_with_scratch(packet, &mut [left, &mut right[..1152]], scratch)
/// }
/// ```
#[cfg(feature = "mp3")]
pub struct Mp3FrameDecoder {
    stream: Stream,
    layer: layer3::Layer3,
}

#[cfg(feature = "mp3")]
impl Mp3FrameDecoder {
    /// Number of `f32` values required for two granules of two 576-line spectra each.
    pub const SCRATCH_LEN: usize = layer3::SCRATCH_LEN;

    /// Construct an MP3 decoder without reserving spectral storage.
    pub const fn new(opts: AudioDecoderOptions) -> Self {
        Self { stream: Stream::new(CODEC_ID_MP3, opts), layer: layer3::Layer3::new() }
    }

    /// Get the signal specification established by the first successfully decoded packet.
    pub fn spec(&self) -> Option<&AudioSpec> {
        self.stream.spec.as_ref()
    }

    /// Clear the bit reservoir and filter histories after a seek, retaining the signal format.
    pub fn reset(&mut self) {
        self.layer.reset();
    }

    /// Decode one complete MP3 packet with the output and trim rules of
    /// [`MpaFrameDecoder::decode_into`].
    ///
    /// Supply at least [`Self::SCRATCH_LEN`] floats. Their initial contents do not matter.
    /// The decoder leaves any additional elements untouched. An undersized workspace or
    /// output returns [`Error::LimitError`] before consuming any stream state, so the caller
    /// can retry the same packet.
    pub fn decode_with_scratch<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
        scratch: &mut [f32],
    ) -> Result<Range<usize>> {
        let scratch = scratch
            .first_chunk_mut::<{ Self::SCRATCH_LEN }>()
            .ok_or(Error::LimitError("mp3: insufficient spectral scratch space"))?;
        self.stream.decode_into(packet, output, &mut self.layer.with_scratch(scratch))
    }
}

impl Stream {
    const fn new(codec: AudioCodecId, opts: AudioDecoderOptions) -> Self {
        Self { codec, opts, spec: None }
    }

    fn decode_into<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
        layer: &mut impl Layer,
    ) -> Result<Range<usize>> {
        let mut reader = packet.as_buf_reader();
        let word = header::read_frame_header_word_no_sync(&mut reader)?;
        let header = header::parse_synced_header(word)?;
        if header.frame_size != reader.bytes_available() as usize {
            return decode_error("mpa: invalid packet length");
        }
        if header.codec() != self.codec {
            return decode_error("mpa: invalid mpeg audio layer");
        }
        let spec = header.spec();
        if self.spec.as_ref().is_some_and(|previous| previous != &spec) {
            return decode_error("mpa: invalid audio buffer signal spec for packet");
        }

        let frames = usize::from(header.num_frames());
        let mut planes: [&mut [f32]; 2] = Default::default();
        let planes = &mut planes[..header.n_channels()];
        {
            let mut available = output.prepare_planes(&spec, frames)?;
            for plane in &mut *planes {
                *plane = available
                    .next()
                    .and_then(|samples| samples.get_mut(..frames))
                    .ok_or(Error::LimitError("mpa: insufficient output space"))?;
            }
        }
        layer.decode(&mut reader, &header, planes)?;
        self.spec.get_or_insert(spec);

        if !self.opts.gapless {
            return Ok(0..frames);
        }
        let trim_end = packet.trim_end.get().min(frames as u64) as usize;
        let end = frames - trim_end;
        let start = packet.trim_start.get().min(end as u64) as usize;
        Ok(start..end)
    }
}

impl AudioFrameDecoder for MpaFrameDecoder {
    type Sample = f32;

    fn spec(&self) -> Option<&AudioSpec> {
        self.spec()
    }

    fn reset(&mut self) {
        self.reset();
    }

    fn decode_into<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        self.decode_into(packet, output)
    }
}

/// MPEG1 and MPEG2 audio layer 1, 2, and 3 decoder.
#[cfg(feature = "alloc")]
pub struct MpaDecoder {
    params: AudioCodecParameters,
    decoder: Box<MpaFrameDecoder>,
    buf: AudioBuffer<f32>,
}

#[cfg(feature = "alloc")]
impl MpaDecoder {
    pub fn try_new(params: &AudioCodecParameters, opts: &AudioDecoderOptions) -> Result<Self> {
        let decoder = MpaFrameDecoder::try_new(params.codec, opts)?;
        Ok(Self { params: params.clone(), decoder: Box::new(decoder), buf: Default::default() })
    }
}

#[cfg(feature = "alloc")]
impl AudioDecoder for MpaDecoder {
    fn codec_info(&self) -> &CodecInfo {
        // Return the codec that's in-use.
        &Self::supported_codecs()
            .iter()
            .find(|desc| desc.id == self.params.codec)
            .expect("codec registered in supported_codecs")
            .info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn reset(&mut self) {
        self.decoder.reset();
    }

    fn decode_ref(&mut self, packet: &PacketRef<'_>) -> Result<GenericAudioBufferRef<'_>> {
        match self.decoder.decode_into(packet, &mut self.buf) {
            Ok(valid) => {
                self.buf.truncate(valid.end);
                self.buf.shift(valid.start);
                Ok(self.buf.as_generic_audio_buffer_ref())
            }
            Err(e) => {
                self.buf.clear();
                Err(e)
            }
        }
    }

    fn finalize(&mut self) -> FinalizeResult {
        Default::default()
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        self.buf.as_generic_audio_buffer_ref()
    }
}

#[cfg(feature = "alloc")]
impl RegisterableAudioDecoder for MpaDecoder {
    fn try_registry_new(
        params: &AudioCodecParameters,
        opts: &AudioDecoderOptions,
    ) -> Result<Box<dyn AudioDecoder>>
    where
        Self: Sized,
    {
        Ok(Box::new(MpaDecoder::try_new(params, opts)?))
    }

    fn supported_codecs() -> &'static [SupportedAudioCodec] {
        &[
            #[cfg(feature = "mp1")]
            support_audio_codec!(CODEC_ID_MP1, "mp1", "MPEG Audio Layer 1"),
            #[cfg(feature = "mp2")]
            support_audio_codec!(CODEC_ID_MP2, "mp2", "MPEG Audio Layer 2"),
            #[cfg(feature = "mp3")]
            support_audio_codec!(CODEC_ID_MP3, "mp3", "MPEG Audio Layer 3"),
        ]
    }
}
