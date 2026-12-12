// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::{cmp, convert::TryInto, num::Wrapping, ops::Range};
use symphonia_common::xiph::audio::flac::StreamInfo;
use symphonia_core::audio::{AudioSpec, PlanarAudioOutput};
use symphonia_core::checksum::Crc16Ansi;
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder, FinalizeResult};
use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::{BitReaderLtr, BufReader, FiniteBitStream, Monitor, ReadBitsLtr};
use symphonia_core::packet::PacketRef;
use symphonia_core::util::bits::sign_extend_leq32_to_i32;

use super::frame::*;
use super::validate::Validator;

/// FLAC packet decoder with caller-owned output. The decoded samples are left-aligned in `i32`.
///
/// A packet contains one complete FLAC frame including its CRC-16. Configure the decoder once
/// from the track's STREAMINFO metadata. No audio buffers or predictor history are retained.
pub struct FlacFrameDecoder {
    spec: AudioSpec,
    bits_per_sample: u32,
    max_frames: u16,
    gapless: bool,
    validator: Option<Validator>,
    expected_md5: Option<[u8; 16]>,
}

impl FlacFrameDecoder {
    /// Configure the output and optional whole-stream MD5 verification.
    pub fn try_new(info: &StreamInfo, opts: &AudioDecoderOptions) -> Result<Self> {
        if !(1..=8).contains(&info.channels.count())
            || !(4..=32).contains(&info.bits_per_sample)
            || info.block_len_min < 16
            || info.block_len_max < info.block_len_min
            || !(1..=0xf_ffff).contains(&info.sample_rate)
        {
            return decode_error("flac: invalid STREAMINFO parameters");
        }
        Ok(Self {
            spec: AudioSpec::new(info.sample_rate, info.channels.clone()),
            bits_per_sample: info.bits_per_sample,
            max_frames: info.block_len_max,
            gapless: opts.gapless,
            validator: opts.verify.then(Validator::default),
            expected_md5: info.md5,
        })
    }

    /// Output rate and FLAC channel layout.
    pub fn spec(&self) -> &AudioSpec {
        &self.spec
    }

    /// Restart optional whole-stream verification. Each FLAC frame decodes independently.
    pub fn reset(&mut self) {
        if let Some(validator) = &mut self.validator {
            *validator = Validator::default();
        }
    }

    /// Compare the decoded stream against its STREAMINFO MD5, if both are available.
    pub fn finalize(&self) -> FinalizeResult {
        let verify_ok = self
            .validator
            .as_ref()
            .zip(self.expected_md5)
            .map(|(validator, expected)| validator.md5() == expected);
        FinalizeResult { verify_ok }
    }

    /// Decode a complete FLAC frame and return the playable range in each output plane.
    ///
    /// Each plane must hold the frame's untrimmed block size. On a capacity error, the same
    /// packet can be retried. Discard the output on any other error.
    pub fn decode_into<O: PlanarAudioOutput<i32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        let body_len = packet
            .data
            .len()
            .checked_sub(2)
            .ok_or(Error::DecodeError("flac: missing frame checksum"))?;
        let mut crc = Crc16Ansi::new(0);
        crc.process_buf_bytes(packet.data);
        if crc.crc() != 0 && cfg!(not(fuzzing)) {
            return decode_error("flac: invalid frame checksum");
        }

        let mut reader = BufReader::new(&packet.data[..body_len]);
        let header = read_packet_header(&mut reader)?;
        let channels = self.spec.channels().count();
        if !header.matches(self.spec.rate(), self.bits_per_sample, channels, self.max_frames) {
            return decode_error("flac: frame disagrees with STREAMINFO");
        }
        let frames = usize::from(header.block_num_samples);
        let mut planes: [&mut [i32]; 8] = Default::default();
        let planes = &mut planes[..channels];
        let mut writable = output.prepare_planes(&self.spec, frames)?;
        for plane in &mut *planes {
            *plane = writable
                .next()
                .and_then(|p| p.get_mut(..frames))
                .ok_or(Error::LimitError("flac: insufficient output space"))?;
        }

        let mut bs = BitReaderLtr::new(reader.read_buf_bytes_available_ref());
        self.read_channels(&mut bs, &header.channel_assignment, planes)?;
        let padding = bs.bits_left();
        if padding > 7 || (padding != 0 && bs.read_bits_leq32(padding as u32)? != 0) {
            return decode_error("flac: invalid frame padding or length");
        }
        if let Some(validator) = &mut self.validator {
            validator.update(planes, self.bits_per_sample);
        }
        for plane in &mut *planes {
            samples_shl(32 - self.bits_per_sample, plane);
        }

        if self.gapless {
            let end = frames - packet.trim_end.get().min(frames as u64) as usize;
            let start = packet.trim_start.get().min(end as u64) as usize;
            Ok(start..end)
        }
        else {
            Ok(0..frames)
        }
    }

    fn read_channels(
        &self,
        bs: &mut BitReaderLtr<'_>,
        assignment: &ChannelAssignment,
        planes: &mut [&mut [i32]],
    ) -> Result<()> {
        let bps = self.bits_per_sample;
        if matches!(assignment, ChannelAssignment::Independent(_)) {
            for plane in planes {
                read_subframe(bs, bps, plane)?;
            }
            return Ok(());
        }
        let [first, second] = planes
        else {
            return decode_error("flac: invalid stereo channel assignment");
        };
        match assignment {
            ChannelAssignment::LeftSide => {
                read_subframe(bs, bps, first)?;
                read_side(bs, bps, second, |i, side| first[i].wrapping_sub(side as i32))?;
            }
            ChannelAssignment::MidSide => {
                read_subframe(bs, bps, first)?;
                read_side(bs, bps, second, |i, side| {
                    // The low bit of side recovers the rounding lost in the encoded mean.
                    let mid = (i64::from(first[i]) << 1) | (side & 1);
                    first[i] = ((mid + side) >> 1) as i32;
                    ((mid - side) >> 1) as i32
                })?;
            }
            ChannelAssignment::RightSide => {
                // R + (L - R) fits in the original signed sample width. Taking both terms
                // modulo 2^32 gives the exact left channel even when the side used 33 bits.
                read_side(bs, bps, first, |_, side| side as i32)?;
                read_subframe(bs, bps, second)?;
                for (side, right) in first.iter_mut().zip(&**second) {
                    *side = side.wrapping_add(*right);
                }
            }
            ChannelAssignment::Independent(_) => unreachable!(),
        }
        Ok(())
    }
}

impl AudioFrameDecoder for FlacFrameDecoder {
    type Sample = i32;

    fn spec(&self) -> Option<&AudioSpec> {
        Some(self.spec())
    }

    fn reset(&mut self) {
        self.reset();
    }

    fn decode_into<O: PlanarAudioOutput<i32> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        self.decode_into(packet, output)
    }
}

#[cfg(feature = "alloc")]
mod owned;
#[cfg(feature = "alloc")]
pub use owned::FlacDecoder;

// Subframe business

#[derive(Debug)]
enum SubFrameType {
    Constant,
    Verbatim,
    FixedLinear(u32),
    Linear(u32),
}

fn subframe_header<B: ReadBitsLtr>(bs: &mut B, frame_bps: u32) -> Result<(SubFrameType, u32)> {
    // First sub-frame bit must always 0.
    if bs.read_bool()? {
        return decode_error("flac: subframe padding is not 0");
    }

    // Next 6 bits designate the sub-frame type.
    let subframe_type_enc = bs.read_bits_leq32(6)?;

    let subframe_type = match subframe_type_enc {
        0x00 => SubFrameType::Constant,
        0x01 => SubFrameType::Verbatim,
        0x08..=0x0f => {
            let order = subframe_type_enc & 0x07;
            // The Fixed Predictor only supports orders between 0 and 4.
            if order > 4 {
                return decode_error("flac: fixed predictor orders of greater than 4 are invalid");
            }
            SubFrameType::FixedLinear(order)
        }
        0x20..=0x3f => SubFrameType::Linear((subframe_type_enc & 0x1f) + 1),
        _ => {
            return decode_error("flac: subframe type set to reserved value");
        }
    };

    // Bit 7 of the sub-frame header designates if there are any dropped (wasted in FLAC terms)
    // bits per sample in the audio sub-block. If the bit is set, unary decode the number of
    // dropped bits per sample.
    let dropped_bps = if bs.read_bool()? { bs.read_unary_zeros_capped(frame_bps)? + 1 } else { 0 };
    if dropped_bps >= frame_bps {
        return decode_error("flac: too many wasted bits in subframe");
    }

    Ok((subframe_type, dropped_bps))
}

fn read_subframe<B: ReadBitsLtr>(bs: &mut B, frame_bps: u32, buf: &mut [i32]) -> Result<()> {
    let (kind, dropped) = subframe_header(bs, frame_bps)?;
    decode_subframe(bs, kind, frame_bps - dropped, buf)?;
    samples_shl(dropped, buf);
    Ok(())
}

fn decode_subframe<B: ReadBitsLtr>(
    bs: &mut B,
    subframe_type: SubFrameType,
    bps: u32,
    buf: &mut [i32],
) -> Result<()> {
    match subframe_type {
        SubFrameType::Constant => decode_constant(bs, bps, buf),
        SubFrameType::Verbatim => decode_verbatim(bs, bps, buf),
        SubFrameType::FixedLinear(order) => decode_fixed_linear(bs, bps, order, buf),
        SubFrameType::Linear(order) => decode_linear(bs, bps, order, buf),
    }
}

#[inline(always)]
fn samples_shl(shift: u32, buf: &mut [i32]) {
    if shift > 0 {
        for sample in buf.iter_mut() {
            *sample = sample.wrapping_shl(shift);
        }
    }
}

fn decode_constant<B: ReadBitsLtr>(bs: &mut B, bps: u32, buf: &mut [i32]) -> Result<()> {
    let const_sample = sign_extend_leq32_to_i32(bs.read_bits_leq32(bps)?, bps);

    for sample in buf.iter_mut() {
        *sample = const_sample;
    }

    Ok(())
}

fn decode_verbatim<B: ReadBitsLtr>(bs: &mut B, bps: u32, buf: &mut [i32]) -> Result<()> {
    for sample in buf.iter_mut() {
        *sample = sign_extend_leq32_to_i32(bs.read_bits_leq32(bps)?, bps);
    }

    Ok(())
}

fn decode_fixed_linear<B: ReadBitsLtr>(
    bs: &mut B,
    bps: u32,
    order: u32,
    buf: &mut [i32],
) -> Result<()> {
    if order as usize > buf.len() {
        return decode_error("flac: fixed predictor order is greater than the block size");
    }

    // The first `order` samples are encoded verbatim to warm-up the LPC decoder.
    decode_verbatim(bs, bps, &mut buf[..order as usize])?;

    // Decode the residuals for the predicted samples.
    decode_residual(bs, order, buf)?;

    // Run the Fixed predictor (appends to residuals).
    //
    // TODO: The fixed predictor uses 64-bit accumulators by default to support bps > 26. On 64-bit
    // machines, this is preferable, but on 32-bit machines if bps <= 26, run a 32-bit predictor,
    // and fallback to the 64-bit predictor if necessary (which is basically never).
    fixed_predict(order, buf);

    Ok(())
}

fn decode_linear<B: ReadBitsLtr>(bs: &mut B, bps: u32, order: u32, buf: &mut [i32]) -> Result<()> {
    if order as usize > buf.len() {
        return decode_error("flac: predictor order is greater than the block size");
    }

    // The order of the Linear Predictor should be between 1 and 32.
    debug_assert!(order > 0 && order <= 32);

    // The first `order` samples are encoded verbatim to warm-up the LPC decoder.
    decode_verbatim(bs, bps, &mut buf[0..order as usize])?;

    let mut qlp_coeffs = [0; 32];
    let qlp_coeff_shift = read_coefficients(bs, &mut qlp_coeffs[32 - order as usize..])?;
    decode_residual(bs, order, buf)?;

    // Helper function to dispatch to a predictor with a maximum order of N.
    #[inline(always)]
    fn lpc<const N: usize>(order: u32, coeffs: &[i32; 32], coeff_shift: u32, buf: &mut [i32]) {
        let coeffs_n = (&coeffs[32 - N..32]).try_into().expect("slice has exactly N elements");
        lpc_predict::<N>(order as usize, coeffs_n, coeff_shift, buf);
    }

    // Pick the best length linear predictor to use based on the order. Most FLAC streams use
    // the subset format and have an order <= 12. Therefore, for orders <= 12, dispatch to
    // predictors that roughly match the order. If a predictor is too long for a given order,
    // then there will be wasted computations. On the other hand, it is not worth the code bloat
    // to specialize for every order <= 12.
    match order {
        0..=4 => lpc::<4>(order, &qlp_coeffs, qlp_coeff_shift, buf),
        5..=6 => lpc::<6>(order, &qlp_coeffs, qlp_coeff_shift, buf),
        7..=8 => lpc::<8>(order, &qlp_coeffs, qlp_coeff_shift, buf),
        9..=10 => lpc::<10>(order, &qlp_coeffs, qlp_coeff_shift, buf),
        11..=12 => lpc::<12>(order, &qlp_coeffs, qlp_coeff_shift, buf),
        _ => lpc::<32>(order, &qlp_coeffs, qlp_coeff_shift, buf),
    };
    Ok(())
}

/// Coefficients are returned in chronological order, oldest history sample first.
fn read_coefficients<B: ReadBitsLtr>(bs: &mut B, coeffs: &mut [i32]) -> Result<u32> {
    let precision = bs.read_bits_leq32(4)? + 1;
    if precision > 15 {
        return decode_error("flac: qlp precision set to reserved value");
    }
    let shift = bs.read_bits_leq32_signed(5)?;
    if shift < 0 {
        return unsupported_error("flac: lpc shifts less than 0 are not supported");
    }
    for c in coeffs.iter_mut().rev() {
        *c = bs.read_bits_leq32_signed(precision)?;
    }
    Ok(shift as u32)
}

// Restore each side sample directly into the destination plane. A 32-bit source has a
// 33-bit side channel. Only the LPC history needs wide storage, independent of block size.
fn read_side<B: ReadBitsLtr>(
    bs: &mut B,
    bps: u32,
    buf: &mut [i32],
    mut restore: impl FnMut(usize, i64) -> i32,
) -> Result<()> {
    let (kind, wasted) = subframe_header(bs, bps + 1)?;
    let width = bps + 1 - wasted;
    if width <= 32 {
        decode_subframe(bs, kind, width, buf)?;
        for (i, sample) in buf.iter_mut().enumerate() {
            *sample = restore(i, i64::from(*sample) << wasted);
        }
        return Ok(());
    }

    match kind {
        SubFrameType::Constant => {
            let side = bs.read_bits_leq64_signed(33)?;
            for (i, sample) in buf.iter_mut().enumerate() {
                *sample = restore(i, side);
            }
        }
        SubFrameType::Verbatim => {
            for (i, sample) in buf.iter_mut().enumerate() {
                *sample = restore(i, bs.read_bits_leq64_signed(33)?);
            }
        }
        SubFrameType::FixedLinear(order) | SubFrameType::Linear(order) => {
            let order = order as usize;
            if order > buf.len() {
                return decode_error("flac: predictor order is greater than the block size");
            }
            let mut history = [0i64; 32];
            for value in &mut history[..order] {
                *value = bs.read_bits_leq64_signed(33)?;
            }
            let mut coeffs = [0i32; 32];
            let coeffs = &mut coeffs[..order];
            let shift = match kind {
                SubFrameType::FixedLinear(_) => {
                    // Fixed predictors, oldest sample first. The final value extrapolates
                    // the polynomial at the next sample.
                    let fixed: &[i32] = match order {
                        0 => &[],
                        1 => &[1],
                        2 => &[-1, 2],
                        3 => &[1, -3, 3],
                        4 => &[-1, 4, -6, 4],
                        _ => unreachable!(),
                    };
                    coeffs.copy_from_slice(fixed);
                    0
                }
                _ => read_coefficients(bs, coeffs)?,
            };
            // RFC 9639 limits residuals to signed 32-bit values, including for side channels.
            decode_residual(bs, order as u32, buf)?;
            for (i, sample) in buf.iter_mut().enumerate() {
                let value = if i < order {
                    history[i]
                }
                else {
                    let mut sum = 0i64;
                    for (j, coeff) in coeffs.iter().enumerate() {
                        sum += i64::from(*coeff) * history[(i - order + j) % 32];
                    }
                    let value = (sum >> shift) + i64::from(*sample);
                    if !(-(1i64 << 32)..(1i64 << 32)).contains(&value) {
                        return decode_error("flac: invalid 33-bit side sample");
                    }
                    history[i % 32] = value;
                    value
                };
                *sample = restore(i, value);
            }
        }
    }
    Ok(())
}

/// Consume the subframe syntax to locate a native FLAC frame's footer. Encoded PCM samples
/// may themselves contain a valid frame header and a matching CRC, so byte scanning alone
/// cannot identify a boundary. Prediction and sample reconstruction are unnecessary here.
pub(super) fn measure_subframes(data: &[u8], header: &FrameHeader, bps: u32) -> Result<usize> {
    let mut bs = BitReaderLtr::new(data);
    let count = match header.channel_assignment {
        ChannelAssignment::Independent(n) => n,
        _ => 2,
    };
    let frames = u32::from(header.block_num_samples);
    for ch in 0..count {
        let is_side = matches!(
            (&header.channel_assignment, ch),
            (ChannelAssignment::RightSide, 0)
                | (ChannelAssignment::LeftSide | ChannelAssignment::MidSide, 1)
        );
        let frame_bps = bps + u32::from(is_side);
        let (kind, wasted) = subframe_header(&mut bs, frame_bps)?;
        let width = frame_bps - wasted;
        match kind {
            SubFrameType::Constant => bs.ignore_bits(width)?,
            SubFrameType::Verbatim => bs.ignore_bits(frames * width)?,
            SubFrameType::FixedLinear(order) | SubFrameType::Linear(order) => {
                if order > frames {
                    return decode_error("flac: predictor order is greater than the block size");
                }
                bs.ignore_bits(order * width)?;
                if matches!(kind, SubFrameType::Linear(_)) {
                    read_coefficients(&mut bs, &mut [0; 32][..order as usize])?;
                }
                let (partition_width, rice_width) =
                    residual_layout(&mut bs, order, frames as usize)?;
                for offset in (0..frames as usize).step_by(partition_width) {
                    let n = if offset == 0 {
                        partition_width - order as usize
                    }
                    else {
                        partition_width
                    };
                    let parameter = bs.read_bits_leq32(rice_width)?;
                    if parameter == (1 << rice_width) - 1 {
                        let residual_bits = bs.read_bits_leq32(5)?;
                        bs.ignore_bits(n as u32 * residual_bits)?;
                    }
                    else {
                        for _ in 0..n {
                            bs.read_unary_zeros()?;
                            bs.ignore_bits(parameter)?;
                        }
                    }
                }
            }
        }
    }
    let padding = (bs.bits_left() % 8) as u32;
    if padding > 0 && bs.read_bits_leq32(padding)? != 0 {
        return decode_error("flac: invalid frame padding");
    }
    Ok(data.len() - (bs.bits_left() / 8) as usize)
}

fn residual_layout<B: ReadBitsLtr>(
    bs: &mut B,
    n_prelude_samples: u32,
    frames: usize,
) -> Result<(usize, u32)> {
    let method_enc = bs.read_bits_leq32(2)?;

    // The FLAC specification defines two residual coding methods: Rice and Rice2. The
    // only difference between the two is the bit width of the Rice parameter. Note the
    // bit width based on the residual encoding method and use the same code path for
    // both cases.
    let param_bit_width = match method_enc {
        0x0 => 4,
        0x1 => 5,
        _ => {
            return decode_error("flac: residual method set to reserved value");
        }
    };

    // Read the partition order.
    let order = bs.read_bits_leq32(4)?;

    // The number of partitions is equal to 2^order.
    let n_partitions = 1usize << order;

    // In general, all partitions have the same number of samples such that the sum of all partition
    // lengths equal the block length. The number of samples in a partition can therefore be
    // calculated with block_size / 2^order *in general*. However, since there are warm-up samples
    // stored verbatim, the first partition has n_prelude_samples less samples. Likewise, if there
    // is only one partition, then it too has n_prelude_samples less samples.
    let n_partition_samples = frames >> order;

    // The size of the first (and/or only) partition as per the specification is n_partition_samples
    // minus the number of warm-up samples (which is the predictor order). Ensure the number of
    // samples in these types of partitions cannot be negative.
    if n_prelude_samples as usize > n_partition_samples {
        return decode_error("flac: residual partition too small for given predictor order");
    }

    // Ensure that the sum of all partition lengths equal the block size.
    if n_partitions * n_partition_samples != frames {
        return decode_error("flac: block size is not same as encoded residual");
    }

    // trace!("\t\tresidual: n_partitions={}, n_partition_samples={}, n_prelude_samples={}",
    //     n_partitions,
    //     n_partition_samples,
    //     n_prelude_samples);

    Ok((n_partition_samples, param_bit_width))
}

fn decode_residual<B: ReadBitsLtr>(
    bs: &mut B,
    n_prelude_samples: u32,
    buf: &mut [i32],
) -> Result<()> {
    let (n_partition_samples, param_bit_width) = residual_layout(bs, n_prelude_samples, buf.len())?;

    // Decode the first partition as it may have less than n_partition_samples samples.
    decode_rice_partition(
        bs,
        param_bit_width,
        &mut buf[n_prelude_samples as usize..n_partition_samples],
    )?;

    // Decode the remaining partitions.
    for buf_chunk in buf[n_partition_samples..].chunks_mut(n_partition_samples) {
        decode_rice_partition(bs, param_bit_width, buf_chunk)?;
    }

    Ok(())
}

fn decode_rice_partition<B: ReadBitsLtr>(
    bs: &mut B,
    param_bit_width: u32,
    buf: &mut [i32],
) -> Result<()> {
    // Read the encoding parameter, generally the Rice parameter.
    let rice_param = bs.read_bits_leq32(param_bit_width)?;

    // If the Rice parameter is all 1s (e.g., 0xf for a 4bit parameter, 0x1f for a 5bit parameter),
    // then it indicates that residuals in this partition are not Rice encoded, rather they are
    // binary encoded. Conversely, if the parameter is less than this value, the residuals are Rice
    // encoded.
    if rice_param < (1 << param_bit_width) - 1 {
        // println!("\t\t\tPartition (Rice): n_residuals={}, rice_param={}", buf.len(), rice_param);

        // Read each rice encoded residual and store in buffer.
        for sample in buf.iter_mut() {
            let q = bs.read_unary_zeros()?;
            let r = bs.read_bits_leq32(rice_param)?;
            *sample = rice_signed_to_i32((q << rice_param) | r);
        }
    }
    else {
        let residual_bits = bs.read_bits_leq32(5)?;

        // trace!(
        //     "\t\t\tpartition (Binary): n_residuals={}, residual_bits={}",
        //     buf.len(),
        //     residual_bits
        // );

        if residual_bits == 0 {
            buf.fill(0);
            return Ok(());
        }

        // Read each binary encoded residual and store in buffer.
        for sample in buf.iter_mut() {
            *sample = sign_extend_leq32_to_i32(bs.read_bits_leq32(residual_bits)?, residual_bits);
        }
    }

    Ok(())
}

#[inline(always)]
fn rice_signed_to_i32(word: u32) -> i32 {
    // Input  => 0  1  2  3  4  5  6  7  8  9  10
    // Output => 0 -1  1 -2  2 -3  3 -4  4 -5   5
    //
    //  - If even: output = input / 2
    //  - If odd:  output = -(input + 1) / 2
    //                    =  (input / 2) - 1

    // Divide the input by 2 and convert to signed.
    let div2 = (word >> 1) as i32;

    // Using the LSB of the input, create a new signed integer that's either
    // -1 (0b1111_11110) or 0 (0b0000_0000). For odd inputs, this will be -1, for even
    // inputs it'll be 0.
    let sign = -((word & 0x1) as i32);

    // XOR the div2 result with the sign. If sign is 0, the XOR produces div2. If sign is -1, then
    // -div2 - 1 is returned.
    //
    // Example:  input = 9 => div2 = 0b0000_0100, sign = 0b1111_11110
    //
    //           div2 ^ sign =   0b0000_0100
    //                         ^ 0b1111_1110
    //                           -----------
    //                           0b1111_1011  (-5)
    div2 ^ sign
}

#[test]
fn verify_rice_signed_to_i32() {
    assert_eq!(rice_signed_to_i32(0), 0);
    assert_eq!(rice_signed_to_i32(1), -1);
    assert_eq!(rice_signed_to_i32(2), 1);
    assert_eq!(rice_signed_to_i32(3), -2);
    assert_eq!(rice_signed_to_i32(4), 2);
    assert_eq!(rice_signed_to_i32(5), -3);
    assert_eq!(rice_signed_to_i32(6), 3);
    assert_eq!(rice_signed_to_i32(7), -4);
    assert_eq!(rice_signed_to_i32(8), 4);
    assert_eq!(rice_signed_to_i32(9), -5);
    assert_eq!(rice_signed_to_i32(10), 5);

    assert_eq!(rice_signed_to_i32(u32::MAX), -2_147_483_648);
}

fn fixed_predict(order: u32, buf: &mut [i32]) {
    debug_assert!(order <= 4);

    // The Fixed Predictor is just a hard-coded version of the Linear Predictor up to order 4 and
    // with fixed coefficients. Some cases may be simplified such as orders 0 and 1. For orders 2
    // through 4, use the same IIR-style algorithm as the Linear Predictor.
    match order {
        // A 0th order predictor always predicts 0, and therefore adds nothing to any of the samples
        // in buf. Do nothing.
        0 => (),
        // A 1st order predictor always returns the previous sample since the polynomial is:
        // s(i) = 1*s(i),
        1 => {
            for i in 1..buf.len() {
                buf[i] = buf[i].wrapping_add(buf[i - 1]);
            }
        }
        // A 2nd order predictor uses the polynomial: s(i) = 2*s(i-1) - 1*s(i-2).
        2 => {
            for i in 2..buf.len() {
                let a = Wrapping(-1) * Wrapping(i64::from(buf[i - 2]));
                let b = Wrapping(2) * Wrapping(i64::from(buf[i - 1]));
                buf[i] = buf[i].wrapping_add((a + b).0 as i32);
            }
        }
        // A 3rd order predictor uses the polynomial: s(i) = 3*s(i-1) - 3*s(i-2) + 1*s(i-3).
        3 => {
            for i in 3..buf.len() {
                let a = Wrapping(1) * Wrapping(i64::from(buf[i - 3]));
                let b = Wrapping(-3) * Wrapping(i64::from(buf[i - 2]));
                let c = Wrapping(3) * Wrapping(i64::from(buf[i - 1]));
                buf[i] = buf[i].wrapping_add((a + b + c).0 as i32);
            }
        }
        // A 4th order predictor uses the polynomial:
        // s(i) = 4*s(i-1) - 6*s(i-2) + 4*s(i-3) - 1*s(i-4).
        4 => {
            for i in 4..buf.len() {
                let a = Wrapping(-1) * Wrapping(i64::from(buf[i - 4]));
                let b = Wrapping(4) * Wrapping(i64::from(buf[i - 3]));
                let c = Wrapping(-6) * Wrapping(i64::from(buf[i - 2]));
                let d = Wrapping(4) * Wrapping(i64::from(buf[i - 1]));
                buf[i] = buf[i].wrapping_add((a + b + c + d).0 as i32);
            }
        }
        _ => unreachable!(),
    };
}

/// Generalized Linear Predictive Coding (LPC) decoder. The exact number of coefficients given is
/// specified by `order`. Coefficients must be stored in reverse order in `coeffs` with the first
/// coefficient at index 31. Coefficients at indices less than 31 - `order` must be 0.
/// It is expected that the first `order` samples in `buf` are warm-up samples.
fn lpc_predict<const N: usize>(order: usize, coeffs: &[i32; N], coeff_shift: u32, buf: &mut [i32]) {
    // Order must be less than or equal to the number of coefficients.
    debug_assert!(order <= coeffs.len());

    // Order must be less than to equal to the number of samples the buffer can hold.
    debug_assert!(order <= buf.len());

    // The main, efficient, predictor loop needs N previous samples to run. Since order <= N,
    // calculate enough samples to reach N.
    let n_prefill = cmp::min(N, buf.len()) - order;

    for i in order..order + n_prefill {
        let predicted = coeffs[N - order..N]
            .iter()
            .zip(&buf[i - order..i])
            .map(|(&c, &sample)| c as i64 * sample as i64)
            .sum::<i64>();

        buf[i] = buf[i].wrapping_add((predicted >> coeff_shift) as i32);
    }

    // If the pre-fill operation filled the entire sample buffer, return immediately.
    if buf.len() <= N {
        return;
    }

    // Main predictor loop. Calculate each sample by applying what is essentially an IIR filter.
    for i in N..buf.len() {
        let predicted = coeffs
            .iter()
            .zip(&buf[i - N..i])
            .map(|(&c, &s)| i64::from(c) * i64::from(s))
            .sum::<i64>();

        buf[i] = buf[i].wrapping_add((predicted >> coeff_shift) as i32);
    }
}
