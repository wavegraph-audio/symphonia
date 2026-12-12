// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![warn(rust_2018_idioms)]
#![forbid(unsafe_code)]
// The following lints are allowed in all Symphonia crates. Please see clippy.toml for their
// justification.
#![allow(clippy::comparison_chain)]
#![allow(clippy::excessive_precision)]
#![allow(clippy::identity_op)]
#![allow(clippy::manual_range_contains)]
// Disable to better express the specification.
#![allow(clippy::collapsible_else_if)]
#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
use core::{cmp::min, ops::Range};

use symphonia_common::apple::audio::alac::MagicCookie;
#[cfg(feature = "alloc")]
use symphonia_core::audio::{AsGenericAudioBufferRef, AudioBuffer, GenericAudioBufferRef};
use symphonia_core::audio::{AudioSpec, Channels, PlanarAudioOutput, layouts};
#[cfg(feature = "alloc")]
use symphonia_core::codecs::CodecInfo;
#[cfg(feature = "alloc")]
use symphonia_core::codecs::audio::well_known::CODEC_ID_ALAC;
#[cfg(feature = "alloc")]
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, FinalizeResult};
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
#[cfg(feature = "alloc")]
use symphonia_core::codecs::registry::{RegisterableAudioDecoder, SupportedAudioCodec};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::{BitReaderLtr, ReadBitsLtr};
use symphonia_core::packet::PacketRef;
#[cfg(feature = "alloc")]
use symphonia_core::support_audio_codec;

/// Single Channel Element (SCE) tag.
const ALAC_ELEM_TAG_SCE: u32 = 0;
/// Channel Pair Element (CPE) tag.
const ALAC_ELEM_TAG_CPE: u32 = 1;
/// Coupling Channel Element CCE tag.
const ALAC_ELEM_TAG_CCE: u32 = 2;
/// LFE Channel Element (LFE) tag.
const ALAC_ELEM_TAG_LFE: u32 = 3;
/// Data Stream Element (DSE) tag.
const ALAC_ELEM_TAG_DSE: u32 = 4;
/// Program Control Element (PCE) tag.
const ALAC_ELEM_TAG_PCE: u32 = 5;
/// Fill Element (FIL) tag.
const ALAC_ELEM_TAG_FIL: u32 = 6;
/// Frame End Element (END) tag.
const ALAC_ELEM_TAG_END: u32 = 7;

/// Given the current ALAC channel layout, this function will return a mappings of an ALAC
/// channel number (the index into the array) to a Symphonia `AudioBuffer` channel index.
fn map_channels(channels: &Channels) -> [u8; 8] {
    match *channels {
        layouts::CHANNEL_LAYOUT_MONO => [0, 0, 0, 0, 0, 0, 0, 0],
        layouts::CHANNEL_LAYOUT_STEREO => [0, 1, 0, 0, 0, 0, 0, 0],
        layouts::CHANNEL_LAYOUT_MPEG_3P0_B => [2, 0, 1, 0, 0, 0, 0, 0],
        layouts::CHANNEL_LAYOUT_MPEG_4P0_B => [2, 0, 1, 3, 0, 0, 0, 0],
        layouts::CHANNEL_LAYOUT_MPEG_5P0_D => [2, 0, 1, 3, 4, 0, 0, 0],
        layouts::CHANNEL_LAYOUT_MPEG_5P1_D => [2, 0, 1, 4, 5, 3, 0, 0],
        layouts::CHANNEL_LAYOUT_AAC_6P1 => [2, 0, 1, 5, 6, 4, 3, 0],
        layouts::CHANNEL_LAYOUT_MPEG_7P1_B => [2, 4, 5, 0, 1, 6, 7, 3],
        _ => unreachable!(),
    }
}

#[derive(Debug)]
struct ElementChannel {
    bps: u32,
    kb: u32,
    mb: u32,
    mode: u32,
    shift: u32,
    pb_factor: u32,
    lpc_order: u32,
    lpc_coeffs: [i32; 32],
}

impl ElementChannel {
    fn try_read<B: ReadBitsLtr>(
        bs: &mut B,
        config: &MagicCookie,
        bps: u8,
    ) -> Result<ElementChannel> {
        let mode = bs.read_bits_leq32(4)?;
        let shift = bs.read_bits_leq32(4)?;
        let pb_factor = (bs.read_bits_leq32(3)? * u32::from(config.pb)) >> 2;
        let lpc_order = bs.read_bits_leq32(5)?;

        // Read the predictor coefficients.
        let mut lpc_coeffs = [0; 32];

        for coeff in &mut lpc_coeffs[..lpc_order as usize] {
            *coeff = bs.read_bits_leq32_signed(16)?;
        }

        Ok(ElementChannel {
            bps: u32::from(bps),
            kb: u32::from(config.kb),
            mb: u32::from(config.mb),
            mode,
            shift,
            pb_factor,
            lpc_order,
            lpc_coeffs,
        })
    }

    fn read_residuals<B: ReadBitsLtr>(&mut self, bs: &mut B, out: &mut [i32]) -> Result<()> {
        let out_len = out.len();

        let mut mb = self.mb;
        let mut sign_toggle = 0;
        let mut zero_run_end = 0;

        for (i, sample) in out.iter_mut().enumerate() {
            // If the current sample is within a run of zeros, write silence into the caller's plane.
            if i < zero_run_end {
                *sample = 0;
                continue;
            }

            let k = lg3a(mb);
            let val = read_rice_code(bs, k.min(self.kb), self.bps)?.wrapping_add(sign_toggle);

            *sample = rice_code_to_signed(val);

            if val > 0xffff {
                mb = 0xffff;
            }
            else {
                // If `val` and `pb_factor` are forced to be very large by the bitstream, their
                // product can't overflow a u32, but it can overflow `mb` when added over multiple
                // iterations.
                mb = mb
                    .wrapping_add(self.pb_factor * val)
                    .wrapping_sub(self.pb_factor.wrapping_mul(mb) >> 9);
            }

            sign_toggle = 0;

            // In this special case, a run of zeros is signalled.
            if mb < 128 && i + 1 < out_len {
                // This subtraction cannot overflow because mb is a u32 and < 128. Therefore, mb
                // will always have 25 leading zeros.
                let k = mb.leading_zeros() - 24 + ((mb + 16) >> 6);

                // The decoded rice code indicates the length of the run of zeros.
                let zeros = read_rice_code(bs, k.min(self.kb), 16)?;

                if zeros < 0xffff {
                    sign_toggle = 1;
                }

                mb = 0;
                zero_run_end = i + 1 + zeros as usize;
            }
        }
        Ok(())
    }

    fn predict(&mut self, out: &mut [i32]) -> Result<()> {
        // Modes other than 0 and 15 are invalid.
        if self.mode > 0 && self.mode < 15 {
            return decode_error("alac: invalid mode");
        }

        // An order of 0 indicates no prediction is done (the residuals are the samples).
        // If the output buffer is empty, there is nothing to predict.
        if self.lpc_order == 0 || out.is_empty() {
            return Ok(());
        }

        // Decoding is performed on signed 32-bit numbers, however, the actual predicted samples
        // have a bit-width of `pred_bits`. Therefore, the top `32 - pred_bits` bits should be
        // clipped.
        let num_clip_bits = 32 - self.bps;

        // An order of 31, or a mode of 15, are special cases where the predictor runs twice. The
        // first-pass uses a first-order prediction. The second pass is then the regular prediction
        // using the coefficients from the bitstream.
        if self.lpc_order == 31 || self.mode == 15 {
            for i in 1..out.len() {
                out[i] = clip_msbs(out[i].wrapping_add(out[i - 1]), num_clip_bits);
            }
        }

        let order = self.lpc_order as usize;

        // Process warm-up samples.
        // The loop is bounded by `out.len()` to prevent out-of-bounds access if the frame is
        // shorter than the LPC order.
        for i in 1..min(1 + order, out.len()) {
            out[i] = clip_msbs(out[i].wrapping_add(out[i - 1]), num_clip_bits);
        }

        // Do the prediction.
        //
        // TODO: Orders for 4 and 8 are special-cased in the reference decoder. Consider using
        // optimized versions for those cases like the FLAC decoder does.
        for i in 1 + order..out.len() {
            // Value of the output sample before prediction (the residual or difference).
            let mut res = out[i];

            // Value of the sample preceding the first past sample.
            let past0 = out[i - order - 1];

            // Run the FIR filter.
            let sum = self.lpc_coeffs[..order]
                .iter()
                .rev()
                .zip(&out[i - order..i])
                .map(|(&coeff, &s)| coeff.wrapping_mul(s - past0))
                .fold(0i32, |sum, s| sum.wrapping_add(s));

            // Rewrite `1 << (self.shift - 1)` as `(1 << self.shift) >> 1` to prevent overflowing
            // when shift is 0.
            let val = (sum.wrapping_add((1 << self.shift) >> 1)) >> self.shift;
            out[i] = clip_msbs(out[i].wrapping_add(past0).wrapping_add(val), num_clip_bits);

            // Adjust the coefficients if the initial value of the residual was not 0.
            if res != 0 {
                let iter =
                    self.lpc_coeffs[..order].iter_mut().rev().zip(&out[i - order..i]).enumerate();

                // Note the subtle change in operations and signs for the following two cases.
                if res > 0 {
                    // Positive residual case.
                    for (j, (coeff, &sample)) in iter {
                        let val = past0 - sample;
                        let sign = val.signum();

                        *coeff -= sign;

                        res -= (1 + j as i32) * ((sign * val) >> self.shift);

                        if res <= 0 {
                            break;
                        }
                    }
                }
                else {
                    // Negative residual case.
                    for (j, (coeff, &sample)) in iter {
                        let val = past0 - sample;
                        let sign = val.signum();

                        *coeff += sign;

                        res -= (1 + j as i32) * ((-sign * val) >> self.shift);

                        if res >= 0 {
                            break;
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

/// Decodes independently framed Apple Lossless packets from an MP4 or Core Audio Format container.
///
/// Output samples are signed, left-aligned `i32` values in the channel order given by
/// [`Self::spec`]. A packet borrows its compressed bytes throughout decoding. Uncompressed
/// low-order bits for high-resolution audio are read directly from the packet, so all
/// per-sample storage is supplied by the output planes.
pub struct AlacFrameDecoder {
    config: MagicCookie,
    spec: AudioSpec,
    gapless: bool,
}

impl AlacFrameDecoder {
    /// Configure the decoder from the track's ALAC magic cookie.
    pub fn try_new(cookie: &[u8], opts: &AudioDecoderOptions) -> Result<Self> {
        let config = MagicCookie::read(cookie)?;
        // Retain the existing decoder's upper bound of sixteen standard ALAC frames.
        if config.frame_length > 16 * 4096 {
            return unsupported_error("common (alac): frame length too large");
        }
        if config.frame_length == 0 || config.bit_depth == 0 {
            return decode_error("alac: invalid frame length or bit depth");
        }
        let spec = AudioSpec::new(config.sample_rate, config.channels.clone());
        Ok(Self { config, spec, gapless: opts.gapless })
    }

    /// Maximum number of samples per channel in one ALAC packet, according to the cookie.
    pub fn max_frames(&self) -> usize {
        self.config.frame_length as usize
    }

    /// Decode one packet into the caller's planes and return the range to present.
    ///
    /// A short final frame only requires enough space for its actual number of samples.
    /// A destination capacity error may be retried with the same packet.
    pub fn decode_into<O: PlanarAudioOutput<i32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        let mut bs = BitReaderLtr::new(packet.data);
        let mut tag = next_channel_element(&mut bs)?;
        let mut element = Element::read(&self.config, &mut bs)?;
        let frames = element.num_samples;
        let num_channels = usize::from(self.config.num_channels);
        let channel_map = map_channels(&self.config.channels);

        // Acquire and validate every output plane before modifying any of them.
        let mut slots: [&mut [i32]; 8] = Default::default();
        let planes = &mut slots[..num_channels];
        {
            let mut available = output.prepare_planes(&self.spec, frames)?;
            for plane in &mut *planes {
                *plane = available
                    .next()
                    .and_then(|samples| samples.get_mut(..frames))
                    .ok_or(Error::LimitError("alac: insufficient output space"))?;
            }
        }

        let mut channel = 0;
        loop {
            let next_plane = |ch: usize| usize::from(channel_map[ch]);
            let out0 = core::mem::take(&mut planes[next_plane(channel)]);
            channel += 1;
            let out1 = if tag == ALAC_ELEM_TAG_CPE {
                if channel == num_channels {
                    return decode_error("alac: too many channels in packet");
                }
                let plane = core::mem::take(&mut planes[next_plane(channel)]);
                channel += 1;
                Some(plane)
            }
            else {
                None
            };

            decode_sce_or_cpe(&self.config, &mut bs, &element, out0, out1)?;
            if channel == num_channels {
                break;
            }
            tag = next_channel_element(&mut bs)?;
            element = Element::read(&self.config, &mut bs)?;
            if element.num_samples != frames {
                return decode_error("alac: channel elements have different lengths");
            }
        }

        if !self.gapless {
            return Ok(0..frames);
        }
        let end = frames - packet.trim_end.get().min(frames as u64) as usize;
        let start = packet.trim_start.get().min(end as u64) as usize;
        Ok(start..end)
    }

    /// The signal specification declared by the cookie.
    pub fn spec(&self) -> &AudioSpec {
        &self.spec
    }
}

impl AudioFrameDecoder for AlacFrameDecoder {
    type Sample = i32;

    fn reset(&mut self) {
        // Each packet has its own predictors and contains all its sample data.
    }

    fn spec(&self) -> Option<&AudioSpec> {
        Some(self.spec())
    }

    fn decode_into<O: PlanarAudioOutput<i32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        self.decode_into(packet, output)
    }
}

fn next_channel_element(bs: &mut BitReaderLtr<'_>) -> Result<u32> {
    loop {
        let tag = bs.read_bits_leq32(3)?;
        match tag {
            ALAC_ELEM_TAG_SCE | ALAC_ELEM_TAG_CPE | ALAC_ELEM_TAG_LFE => return Ok(tag),
            ALAC_ELEM_TAG_DSE => {
                let _tag = bs.read_bits_leq32(4)?;
                let align = bs.read_bool()?;
                let mut count = bs.read_bits_leq32(8)?;
                if count == 255 {
                    count += bs.read_bits_leq32(8)?;
                }
                if align {
                    bs.realign();
                }
                bs.ignore_bits(8 * count)?;
            }
            ALAC_ELEM_TAG_FIL => {
                let mut count = bs.read_bits_leq32(4)?;
                if count == 15 {
                    count = count - 1 + bs.read_bits_leq32(8)?;
                }
                bs.ignore_bits(8 * count)?;
            }
            ALAC_ELEM_TAG_END => return decode_error("alac: missing channel element"),
            ALAC_ELEM_TAG_CCE | ALAC_ELEM_TAG_PCE => {
                return decode_error("alac: unsupported element");
            }
            _ => unreachable!(),
        }
    }
}

/// Apple Lossless Audio Codec (ALAC) decoder.
#[cfg(feature = "alloc")]
pub struct AlacDecoder {
    params: AudioCodecParameters,
    decoder: AlacFrameDecoder,
    buf: AudioBuffer<i32>,
}

#[cfg(feature = "alloc")]
impl AlacDecoder {
    pub fn try_new(params: &AudioCodecParameters, _opts: &AudioDecoderOptions) -> Result<Self> {
        if params.codec != CODEC_ID_ALAC {
            return unsupported_error("alac: invalid codec");
        }
        let extra_data =
            params.extra_data.as_deref().ok_or(Error::Unsupported("alac: missing extra data"))?;
        // The registry-based decoder historically returns the full untrimmed ALAC frame.
        let decoder =
            AlacFrameDecoder::try_new(extra_data, &AudioDecoderOptions::DEFAULT.gapless(false))?;
        let mut params = params.clone();
        params.with_channels(decoder.spec.channels().clone());
        params.with_sample_rate(decoder.spec.rate());
        params.with_bits_per_sample(u32::from(decoder.config.bit_depth));
        let buf = AudioBuffer::new(decoder.spec.clone(), decoder.max_frames());
        Ok(Self { params, decoder, buf })
    }
}

#[cfg(feature = "alloc")]
impl AudioDecoder for AlacDecoder {
    fn reset(&mut self) {
        // Nothing to do.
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
            Ok(valid) => {
                self.buf.truncate(valid.end);
                Ok(self.buf.as_generic_audio_buffer_ref())
            }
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
impl RegisterableAudioDecoder for AlacDecoder {
    fn try_registry_new(
        params: &AudioCodecParameters,
        opts: &AudioDecoderOptions,
    ) -> Result<Box<dyn AudioDecoder>>
    where
        Self: Sized,
    {
        Ok(Box::new(AlacDecoder::try_new(params, opts)?))
    }

    fn supported_codecs() -> &'static [SupportedAudioCodec] {
        &[support_audio_codec!(CODEC_ID_ALAC, "alac", "Apple Lossless Audio Codec")]
    }
}

struct Element {
    num_samples: usize,
    shift: u8,
    is_uncompressed: bool,
}

impl Element {
    fn read(config: &MagicCookie, bs: &mut BitReaderLtr<'_>) -> Result<Self> {
        let _instance_tag = bs.read_bits_leq32(4)?;
        if bs.read_bits_leq32(12)? != 0 {
            return decode_error("alac: unused header bits not 0");
        }
        let partial = bs.read_bool()?;
        let shift = 8 * bs.read_bits_leq32(2)? as u8;
        let is_uncompressed = bs.read_bool()?;
        if shift >= 24 || shift >= config.bit_depth {
            return decode_error("alac: invalid shift value");
        }
        let frames = if partial { bs.read_bits_leq32(32)? } else { config.frame_length };
        if frames > config.frame_length {
            return decode_error("alac: frame length exceeds maximum frame length");
        }
        Ok(Self { num_samples: frames as usize, shift, is_uncompressed })
    }
}

/// Decode one single-channel or channel-pair element. The destination planes are exactly
/// as long as this element.
fn decode_sce_or_cpe(
    config: &MagicCookie,
    bs: &mut BitReaderLtr<'_>,
    element: &Element,
    out0: &mut [i32],
    mut out1: Option<&mut [i32]>,
) -> Result<()> {
    let is_cpe = out1.is_some();
    let Element { num_samples, shift, is_uncompressed } = *element;
    if !is_uncompressed {
        // The bits per sample for samples that are not rice coded. This may be less-than the
        // bit-depth if the lower sample bits will be encoded separately. If decoding a CPE, each
        // channel gets an extra bit allocated to it for mid-side encoding.
        let bps = config.bit_depth - shift + u8::from(is_cpe);

        if bps > 32 {
            return decode_error("alac: bits per coded sample exceed 32");
        }

        let mid_side_shift = bs.read_bits_leq32(8)? as u8;
        let mid_side_weight = bs.read_bits_leq32_signed(8)?;

        // For SCE elements, the mid-side parameters must (should?) be 0.
        if !is_cpe && (mid_side_shift != 0 || mid_side_weight != 0) {
            return decode_error("alac: invalid mixing information for mono channel");
        }

        // Read the headers for each channel in the element.
        let mut elem0 = ElementChannel::try_read(bs, config, bps)?;
        let mut elem1 =
            if is_cpe { Some(ElementChannel::try_read(bs, config, bps)?) } else { None };

        // The low-order bits precede the residuals. A second cursor can read them back
        // directly from the packet after prediction without a per-sample scratch buffer.
        let mut tails = bs.clone();
        if shift > 0 {
            let channels = if is_cpe { 2 } else { 1 };
            bs.ignore_bits(u32::from(shift) * num_samples as u32 * channels)?;
        }

        elem0.read_residuals(bs, out0)?;
        elem0.predict(out0)?;

        if let Some(out1) = out1.as_mut() {
            let elem1 = match elem1.as_mut() {
                Some(e) => e,
                None => return decode_error("alac: missing second channel element"),
            };

            elem1.read_residuals(bs, out1)?;
            elem1.predict(out1)?;

            if mid_side_weight != 0 {
                // mid_side_shift should not be bigger than 31 bits as we are shifting i32 to the right
                // TODO Validate whether it should also not be greater than config.bit_depth.
                if mid_side_shift > 31 {
                    return decode_error("alac: mid_side_shift is greater than 31 bit");
                }

                decorrelate_mid_side(out0, out1, mid_side_weight, mid_side_shift);
            }
        }

        if shift > 0 {
            if let Some(out1) = out1.as_deref_mut() {
                for (s0, s1) in out0.iter_mut().zip(out1) {
                    *s0 = (*s0 << shift) | tails.read_bits_leq32(u32::from(shift))? as i32;
                    *s1 = (*s1 << shift) | tails.read_bits_leq32(u32::from(shift))? as i32;
                }
            }
            else {
                for s0 in &mut *out0 {
                    *s0 = (*s0 << shift) | tails.read_bits_leq32(u32::from(shift))? as i32;
                }
            }
        }
    }
    else {
        // Read uncompressed samples directly from the bitstream.
        if let Some(out1) = out1.as_mut() {
            // For a CPE, the samples are interleaved.
            for (s0, s1) in out0.iter_mut().zip(&mut **out1) {
                *s0 = bs.read_bits_leq32_signed(u32::from(config.bit_depth))?;
                *s1 = bs.read_bits_leq32_signed(u32::from(config.bit_depth))?;
            }
        }
        else {
            for s0 in out0.iter_mut() {
                *s0 = bs.read_bits_leq32_signed(u32::from(config.bit_depth))?;
            }
        }
    }

    let align = 32 - config.bit_depth;
    if align > 0 {
        for sample in out0.iter_mut().chain(out1.into_iter().flatten()) {
            *sample <<= align;
        }
    }
    Ok(())
}

#[inline(always)]
fn lg3a(val: u32) -> u32 {
    31 - ((val >> 9) + 3).leading_zeros()
}

/// Read a rice code from the bitstream.
#[inline(always)]
fn read_rice_code<B: ReadBitsLtr>(bs: &mut B, k: u32, bps: u32) -> Result<u32> {
    let prefix = bs.read_unary_ones_capped(9)?;

    // If the prefix is > 8, the value is read as an arbitrary width unsigned integer.
    let value = if prefix > 8 {
        bs.read_bits_leq32(bps)?
    }
    else if k > 1 {
        // The reference decoder specifies prefix to be multiplied by a parameter `m`. The parameter
        // `m` is always `(1<<k)-1` which is `2^k - 1`. This can be rewritten using a bit-shift.
        let value = (prefix << k) - prefix;

        // Ideally, we need to read, but not consume, `k` bits here. This is because if the value is
        // less-than 2 we must only consume `k-1` bits. The bit reader does not support peeking,
        // therefore, we read the `k-1` top-most bits. If the value is > 0, then the `k`-bit value
        // would be > 2. In that case, we'll then read the least-significant bit in a second read
        // operation.
        let suffix = bs.read_bits_leq32(k - 1)?;

        if suffix > 0 {
            // Shift suffix left by 1 because it is missing its LSb, and then read the missing bit.
            value + (suffix << 1) + bs.read_bit()? - 1
        }
        else {
            value
        }
    }
    else if k == 1 {
        prefix
    }
    else {
        0
    };

    Ok(value)
}

/// Converts the unsigned rice code into a signed i32.
#[inline(always)]
fn rice_code_to_signed(val: u32) -> i32 {
    // The last bit of the decoded rice value is the sign-bit. See FLAC decoder for a derivation
    // of this function.
    (val >> 1) as i32 ^ -((val & 0x1) as i32)
}

/// Clips `num` most significant bits from the provided value and returns the result.
#[inline(always)]
fn clip_msbs(val: i32, num: u32) -> i32 {
    (val << num) >> num
}

/// Decorrelates a mid-side channel pair.
fn decorrelate_mid_side(out0: &mut [i32], out1: &mut [i32], weight: i32, shift: u8) {
    assert!(out0.len() == out1.len());

    for (s0, s1) in out0.iter_mut().zip(out1.iter_mut()) {
        *s0 = *s0 + *s1 - ((*s1 * weight) >> shift);
        *s1 = *s0 - *s1;
    }
}
