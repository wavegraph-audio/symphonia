// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use core::marker::PhantomData;
use core::ops::Range;

use symphonia_core::audio::conv::{ConvertibleSample, FromSample};
use symphonia_core::audio::{AudioSpec, PlanarAudioOutput};
use symphonia_core::codecs::audio::well_known::*;
use symphonia_core::codecs::audio::{AudioCodecId, AudioFrameDecoder};
use symphonia_core::errors::{Error, Result, decode_error};
use symphonia_core::packet::PacketRef;

use crate::{alaw_to_linear, mulaw_to_linear, pcm_format};

/// Decode interleaved integer, IEEE floating-point, or G.711 PCM into caller-owned planes.
/// Choose an output sample type suitable for the consumer, such as `i32` for lossless
/// conversion of 24-bit integer audio. Each packet must contain whole channel frames.
pub struct PcmFrameDecoder<S = f32> {
    codec: AudioCodecId,
    spec: AudioSpec,
    sample_bytes: usize,
    frame_bytes: usize,
    sample: PhantomData<S>,
}

impl<S: ConvertibleSample> PcmFrameDecoder<S> {
    /// The codec ID specifies the on-wire sample width and byte order. For integer PCM
    /// with fewer valid bits than the container width, the samples must be left-aligned.
    pub fn try_new(codec: AudioCodecId, spec: AudioSpec) -> Result<Self> {
        let (_, _, sample_bytes) = pcm_format(codec).ok_or(Error::Unsupported("pcm: codec"))?;
        let frame_bytes = sample_bytes * spec.channels().count();
        if frame_bytes == 0 || spec.rate() == 0 {
            return decode_error("pcm: channels and sample rate must be nonzero");
        }
        Ok(Self { codec, spec, sample_bytes, frame_bytes, sample: PhantomData })
    }
}

impl<S: ConvertibleSample> AudioFrameDecoder for PcmFrameDecoder<S> {
    type Sample = S;

    fn reset(&mut self) {}

    fn spec(&self) -> Option<&AudioSpec> {
        Some(&self.spec)
    }

    fn decode_into<O: PlanarAudioOutput<S> + ?Sized>(
        &mut self,
        packet: &PacketRef<'_>,
        output: &mut O,
    ) -> Result<Range<usize>> {
        if packet.data.len() % self.frame_bytes != 0 {
            return decode_error("pcm: incomplete channel frame");
        }
        let count = packet.data.len() / self.frame_bytes;
        let mut planes = output.prepare_planes(&self.spec, count)?;
        for channel in 0..self.spec.channels().count() {
            let plane = planes
                .next()
                .and_then(|p| p.get_mut(..count))
                .ok_or(Error::LimitError("pcm: output capacity"))?;
            let offset = channel * self.sample_bytes;
            let frames = packet.data.chunks_exact(self.frame_bytes);
            macro_rules! read {
                ($sample:expr) => {
                    decode_channel(frames, offset, plane, $sample)
                };
            }
            match self.codec {
                CODEC_ID_PCM_S8 => read!(i8::from_le_bytes),
                CODEC_ID_PCM_U8 => read!(u8::from_le_bytes),
                CODEC_ID_PCM_S16LE => read!(i16::from_le_bytes),
                CODEC_ID_PCM_S16BE => read!(i16::from_be_bytes),
                CODEC_ID_PCM_U16LE => read!(u16::from_le_bytes),
                CODEC_ID_PCM_U16BE => read!(u16::from_be_bytes),
                CODEC_ID_PCM_S24LE => read!(|[a, b, c]| i32::from_le_bytes([0, a, b, c])),
                CODEC_ID_PCM_S24BE => read!(|[a, b, c]| i32::from_be_bytes([a, b, c, 0])),
                CODEC_ID_PCM_U24LE => read!(|[a, b, c]| u32::from_le_bytes([0, a, b, c])),
                CODEC_ID_PCM_U24BE => read!(|[a, b, c]| u32::from_be_bytes([a, b, c, 0])),
                CODEC_ID_PCM_S32LE => read!(i32::from_le_bytes),
                CODEC_ID_PCM_S32BE => read!(i32::from_be_bytes),
                CODEC_ID_PCM_U32LE => read!(u32::from_le_bytes),
                CODEC_ID_PCM_U32BE => read!(u32::from_be_bytes),
                CODEC_ID_PCM_F32LE => read!(f32::from_le_bytes),
                CODEC_ID_PCM_F32BE => read!(f32::from_be_bytes),
                CODEC_ID_PCM_F64LE => read!(f64::from_le_bytes),
                CODEC_ID_PCM_F64BE => read!(f64::from_be_bytes),
                CODEC_ID_PCM_ALAW => read!(|[byte]| alaw_to_linear(byte)),
                CODEC_ID_PCM_MULAW => read!(|[byte]| mulaw_to_linear(byte)),
                _ => unreachable!("checked by try_new"),
            }
        }
        let end = count - packet.trim_end.get().min(count as u64) as usize;
        let start = packet.trim_start.get().min(end as u64) as usize;
        Ok(start..end)
    }
}

#[inline]
fn decode_channel<const N: usize, T, S: FromSample<T>>(
    frames: core::slice::ChunksExact<'_, u8>,
    offset: usize,
    plane: &mut [S],
    sample: impl Fn([u8; N]) -> T,
) {
    for (frame, dst) in frames.zip(plane) {
        let mut bytes = [0; N];
        bytes.copy_from_slice(&frame[offset..offset + N]);
        *dst = S::from_sample(sample(bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia_core::audio::layouts;
    use symphonia_core::units::{Duration, Timestamp};

    #[test]
    fn borrowed_pcm_trims_planes_and_rejects_partial_frames() -> Result<()> {
        let spec = AudioSpec::new(44_100, layouts::CHANNEL_LAYOUT_STEREO);
        let mut decoder = PcmFrameDecoder::<i16>::try_new(CODEC_ID_PCM_U8, spec)?;
        let mut packet =
            PacketRef::new(0, Timestamp::ZERO, Duration::new(3), &[0, 255, 127, 128, 128, 127]);
        packet.trim_start = Duration::new(1);
        packet.trim_end = Duration::new(1);
        let mut planes = [[77; 4]; 2];
        assert_eq!(decoder.decode_into(&packet, &mut planes)?, 1..2);
        assert_eq!(planes, [[i16::MIN, -256, 0, 77], [32512, 0, -256, 77]]);
        packet.data = &[255];
        assert!(matches!(decoder.decode_into(&packet, &mut planes), Err(Error::DecodeError(_))));
        Ok(())
    }
}
