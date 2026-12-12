// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// Previous Author: Kostya Shishkov <kostya.shiskov@gmail.com>
//
// This source file includes code originally written for the NihAV
// project. With the author's permission, it has been relicensed for,
// and ported to the Symphonia project.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::ops::Range;

use symphonia_core::audio::{AudioSpec, Channels, PlanarAudioOutput};
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia_core::errors::{Error, Result, unsupported_error};
use symphonia_core::io::{BitReaderLtr, FiniteBitStream, ReadBitsLtr};
use symphonia_core::packet::PacketRef;

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use symphonia_core::{
    audio::{AsGenericAudioBufferRef, AudioBuffer, GenericAudioBufferRef},
    codec_profile,
    codecs::{
        CodecInfo,
        audio::{AudioCodecParameters, AudioDecoder, FinalizeResult, well_known::CODEC_ID_AAC},
        registry::{RegisterableAudioDecoder, SupportedAudioCodec},
    },
    support_audio_codec,
};

use symphonia_common::mpeg::audio::{AudioObjectType, AudioSpecificConfig};

mod codebooks;
mod common;
mod cpe;
mod dsp;
mod ics;
// Floating-point literals in these generated lookup tables are correctly rounded.
#[allow(clippy::approx_constant)]
mod tables {
    use symphonia_core::dsp::complex::Complex;
    include!(concat!(env!("OUT_DIR"), "/tables.rs"));
}

use common::*;

/// AAC-LC decoder for mono or stereo packets containing 1,024 PCM frames per channel.
/// Decoder history and transform scratch are inline; the destination owns its PCM planes.
pub struct AacFrameDecoder {
    spec: Option<AudioSpec>,
    opts: AudioDecoderOptions,
    pair: cpe::ChannelPair,
    dsp: dsp::Dsp,
    stereo_element: Option<bool>,
}

impl Default for AacFrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AacFrameDecoder {
    /// Reserve decoder storage. An embedded caller can initialize this value in static storage
    /// and configure it in place when a stream opens.
    pub const fn new() -> Self {
        Self {
            spec: None,
            opts: AudioDecoderOptions::DEFAULT,
            pair: cpe::ChannelPair::new(),
            dsp: dsp::Dsp::new(),
            stereo_element: None,
        }
    }

    /// Open a raw AAC-LC track using its MPEG-4 AudioSpecificConfig.
    pub fn try_new(config: &[u8], opts: &AudioDecoderOptions) -> Result<Self> {
        let mut decoder = Self::new();
        decoder.configure(config, opts)?;
        Ok(decoder)
    }

    /// Configure an existing decoder for a new track and reset channel history.
    pub fn configure(&mut self, config: &[u8], opts: &AudioDecoderOptions) -> Result<()> {
        self.configure_asc(AudioSpecificConfig::read(config)?, opts)
    }

    fn configure_asc(
        &mut self,
        asc: AudioSpecificConfig,
        opts: &AudioDecoderOptions,
    ) -> Result<()> {
        if asc.object_type != AudioObjectType::Lc
            || asc.sbr_present
            || asc.ps_present
            || asc.samples != 1024
        {
            return unsupported_error("aac: expected 1024-sample AAC-LC");
        }
        self.configure_lc(asc.sample_rate, asc.channels, opts)
    }

    pub(crate) fn configure_lc(
        &mut self,
        rate: u32,
        channels: Option<Channels>,
        opts: &AudioDecoderOptions,
    ) -> Result<()> {
        let channels = channels.ok_or(Error::Unsupported("aac: channel layout is required"))?;
        if !(1..=2).contains(&channels.count()) || rate == 0 {
            return unsupported_error("aac: expected mono or stereo AAC-LC");
        }
        self.pair.set_bands(GASubbandInfo::find(rate));
        self.spec = Some(AudioSpec::new(rate, channels));
        self.opts = *opts;
        self.stereo_element = None;
        Ok(())
    }

    fn decode_ga<B: ReadBitsLtr + FiniteBitStream>(
        &mut self,
        bs: &mut B,
        rate: u32,
        planes: &mut [&mut [f32]],
    ) -> Result<()> {
        let mut cur_ch = 0;
        let mut stereo_element = false;
        while bs.bits_left() > 3 {
            let id = bs.read_bits_leq32(3)?;

            match id {
                0 => {
                    // ID_SCE
                    let _tag = bs.read_bits_leq32(4)?;
                    validate!(cur_ch < planes.len() && self.stereo_element != Some(true));
                    self.pair.decode_ga_sce(bs, AudioObjectType::Lc, cur_ch)?;
                    cur_ch += 1;
                }
                1 => {
                    // ID_CPE
                    let _tag = bs.read_bits_leq32(4)?;
                    validate!(
                        cur_ch == 0 && planes.len() == 2 && self.stereo_element != Some(false)
                    );
                    stereo_element = true;
                    self.pair.decode_ga_cpe(bs, AudioObjectType::Lc)?;
                    cur_ch += 2;
                }
                2 => {
                    // ID_CCE
                    return unsupported_error("aac: coupling channel element");
                }
                3 => {
                    // ID_LFE
                    let _tag = bs.read_bits_leq32(4)?;
                    validate!(cur_ch < planes.len() && self.stereo_element != Some(true));
                    self.pair.decode_ga_sce(bs, AudioObjectType::Lc, cur_ch)?;
                    cur_ch += 1;
                }
                4 => {
                    // ID_DSE
                    let _id = bs.read_bits_leq32(4)?;
                    let align = bs.read_bool()?;
                    let mut count = bs.read_bits_leq32(8)?;
                    if count == 255 {
                        count += bs.read_bits_leq32(8)?;
                    }
                    if align {
                        bs.realign(); // ????
                    }
                    bs.ignore_bits(count * 8)?; // no SBR payload or such
                }
                5 => {
                    // ID_PCE
                    return unsupported_error("aac: program config");
                }
                6 => {
                    // ID_FIL
                    let mut count = bs.read_bits_leq32(4)? as usize;
                    if count == 15 {
                        count += bs.read_bits_leq32(8)? as usize;
                        count -= 1;
                    }

                    // Fill extensions do not change AAC-LC core output.
                    bs.ignore_bits((count as u32) * 8)?;
                }
                7 => {
                    // ID_TERM
                    break;
                }
                _ => unreachable!(),
            };
        }
        validate!(cur_ch == planes.len());
        self.stereo_element = Some(stereo_element);
        self.pair.synth_audio(&mut self.dsp, planes, GASubbandInfo::find_idx(rate));
        Ok(())
    }
}

impl AudioFrameDecoder for AacFrameDecoder {
    type Sample = f32;

    fn spec(&self) -> Option<&AudioSpec> {
        self.spec.as_ref()
    }

    fn reset(&mut self) {
        self.pair.reset();
        self.stereo_element = None;
    }

    fn decode_into<O: PlanarAudioOutput<f32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        let spec = self.spec.as_ref().ok_or(Error::Unsupported("aac: missing configuration"))?;
        let rate = spec.rate();
        let mut planes: [&mut [f32]; 2] = Default::default();
        let planes = &mut planes[..spec.channels().count()];
        {
            let mut available = output.prepare_planes(spec, 1024)?;
            for plane in &mut *planes {
                *plane = available
                    .next()
                    .and_then(|plane| plane.get_mut(..1024))
                    .ok_or(Error::LimitError("aac: insufficient output space"))?;
            }
        }
        self.decode_ga(&mut BitReaderLtr::new(packet.data), rate, planes)?;
        if !self.opts.gapless {
            return Ok(0..1024);
        }
        let end = 1024 - packet.trim_end.get().min(1024) as usize;
        Ok(packet.trim_start.get().min(end as u64) as usize..end)
    }
}

/// Registry-backed AAC-LC decoder with an owned PCM buffer.
#[cfg(feature = "alloc")]
pub struct AacDecoder {
    decoder: Box<AacFrameDecoder>,
    params: AudioCodecParameters,
    buf: AudioBuffer<f32>,
}

#[cfg(feature = "alloc")]
impl AacDecoder {
    pub fn try_new(params: &AudioCodecParameters, opts: &AudioDecoderOptions) -> Result<Self> {
        if params.codec != CODEC_ID_AAC {
            return unsupported_error("aac: invalid codec");
        }
        let mut decoder = Box::new(AacFrameDecoder::new());
        if let Some(extra) = &params.extra_data {
            decoder.configure(extra, opts)?;
        }
        else {
            let rate =
                params.sample_rate.ok_or(Error::Unsupported("aac: sample rate is required"))?;
            decoder.configure_lc(rate, params.channels.clone(), opts)?;
        }
        let spec = decoder.spec().expect("configured decoder");
        let mut params = params.clone();
        params.with_channels(spec.channels().clone()).with_sample_rate(spec.rate());
        let buf = AudioBuffer::new(spec.clone(), 1024);
        Ok(Self { params, decoder, buf })
    }
}

#[cfg(feature = "alloc")]
impl AudioDecoder for AacDecoder {
    fn reset(&mut self) {
        self.decoder.reset();
    }

    fn codec_info(&self) -> &CodecInfo {
        // Only one codec is supported.
        &Self::supported_codecs().first().expect("at least one codec registered").info
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        &self.params
    }

    fn decode_ref(&mut self, packet: &PacketRef<'_>) -> Result<GenericAudioBufferRef<'_>> {
        match self.decoder.decode_into(packet, &mut self.buf) {
            // The registry decoder has historically returned the full AAC frame, including
            // encoder priming and padding. Preserve that timeline for existing callers.
            Ok(_) => Ok(self.buf.as_generic_audio_buffer_ref()),
            Err(err) => {
                self.buf.clear();
                Err(err)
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
impl RegisterableAudioDecoder for AacDecoder {
    fn try_registry_new(
        params: &AudioCodecParameters,
        opts: &AudioDecoderOptions,
    ) -> Result<Box<dyn AudioDecoder>>
    where
        Self: Sized,
    {
        Ok(Box::new(AacDecoder::try_new(params, opts)?))
    }

    fn supported_codecs() -> &'static [SupportedAudioCodec] {
        use symphonia_core::codecs::audio::well_known::profiles::CODEC_PROFILE_AAC_LC;

        &[support_audio_codec!(
            CODEC_ID_AAC,
            "aac",
            "Advanced Audio Coding",
            &[codec_profile!(CODEC_PROFILE_AAC_LC, "aac-lc", "Low Complexity"),]
        )]
    }
}
