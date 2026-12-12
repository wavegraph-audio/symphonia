// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::ops::Range;

use symphonia_core::audio::{
    AsGenericAudioBufferRef, AudioBuffer, AudioSpec, GenericAudioBufferRef, PlanarAudioOutput,
};
use symphonia_core::codecs::CodecInfo;
use symphonia_core::codecs::audio::{
    AudioCodecId, AudioCodecParameters, AudioDecoder, AudioDecoderOptions, FinalizeResult,
};
use symphonia_core::codecs::registry::{RegisterableAudioDecoder, SupportedAudioCodec};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::FiniteStream;
use symphonia_core::packet::PacketRef;
use symphonia_core::support_audio_codec;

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

enum State {
    #[cfg(feature = "mp1")]
    Layer1(layer1::Layer1),
    #[cfg(feature = "mp2")]
    Layer2(layer2::Layer2),
    #[cfg(feature = "mp3")]
    Layer3(Box<layer3::Layer3>),
}

impl State {
    fn new(codec: AudioCodecId) -> Self {
        match codec {
            #[cfg(feature = "mp1")]
            CODEC_ID_MP1 => State::Layer1(layer1::Layer1::new()),
            #[cfg(feature = "mp2")]
            CODEC_ID_MP2 => State::Layer2(layer2::Layer2::new()),
            #[cfg(feature = "mp3")]
            CODEC_ID_MP3 => State::Layer3(Box::new(layer3::Layer3::new())),
            _ => unreachable!(),
        }
    }
}

/// Decodes MPEG audio packets directly into caller-provided planar PCM storage.
///
/// One packet contains one complete MPEG audio frame. Keep the decoder across packets to
/// preserve synthesis history and the Layer III bit reservoir. Output storage can change
/// between calls. The decoder still uses `alloc` for internal state and lookup tables.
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
    codec: AudioCodecId,
    opts: AudioDecoderOptions,
    state: State,
    spec: Option<AudioSpec>,
}

impl MpaFrameDecoder {
    /// Create a frame decoder for an enabled MPEG audio layer.
    pub fn try_new(codec: AudioCodecId, opts: &AudioDecoderOptions) -> Result<Self> {
        match codec {
            #[cfg(feature = "mp1")]
            CODEC_ID_MP1 => (),
            #[cfg(feature = "mp2")]
            CODEC_ID_MP2 => (),
            #[cfg(feature = "mp3")]
            CODEC_ID_MP3 => (),
            _ => return unsupported_error("mpa: invalid codec"),
        }

        Ok(Self { codec, opts: *opts, state: State::new(codec), spec: None })
    }

    /// Get the signal specification established by the first successfully decoded packet.
    pub fn spec(&self) -> Option<&AudioSpec> {
        self.spec.as_ref()
    }

    /// Reset the synthesis history and bit reservoir after a discontinuity in this stream.
    pub fn reset(&mut self) {
        self.state = State::new(self.codec);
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
        let mut reader = packet.as_buf_reader();
        let header = header::read_frame_header(&mut reader)?;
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
        match &mut self.state {
            #[cfg(feature = "mp1")]
            State::Layer1(layer) => layer.decode(&mut reader, &header, planes)?,
            #[cfg(feature = "mp2")]
            State::Layer2(layer) => layer.decode(&mut reader, &header, planes)?,
            #[cfg(feature = "mp3")]
            State::Layer3(layer) => layer.decode(&mut reader, &header, planes)?,
        }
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

/// MPEG1 and MPEG2 audio layer 1, 2, and 3 decoder.
pub struct MpaDecoder {
    params: AudioCodecParameters,
    decoder: MpaFrameDecoder,
    buf: AudioBuffer<f32>,
}

impl MpaDecoder {
    pub fn try_new(params: &AudioCodecParameters, opts: &AudioDecoderOptions) -> Result<Self> {
        let decoder = MpaFrameDecoder::try_new(params.codec, opts)?;
        Ok(Self { params: params.clone(), decoder, buf: Default::default() })
    }
}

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
