// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![cfg(any(feature = "mp1", feature = "mp2", feature = "mp3"))]

use symphonia_bundle_mp3::MpaFrameDecoder;
use symphonia_core::codecs::audio::AudioDecoderOptions;
use symphonia_core::codecs::audio::well_known::*;
use symphonia_core::errors::Result;
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

#[test]
fn frame_sizes_and_channel_counts() -> Result<()> {
    // Unpadded frames with no allocated subband samples or spectral coefficients.
    for (codec, layer, rate, bytes, frames) in [
        #[cfg(feature = "mp1")]
        (CODEC_ID_MP1, 0xff, 0x44, 128, 384),
        #[cfg(feature = "mp2")]
        (CODEC_ID_MP2, 0xfd, 0x84, 384, 1152),
        #[cfg(feature = "mp3")]
        (CODEC_ID_MP3, 0xfb, 0x94, 384, 1152),
        #[cfg(feature = "mp3")]
        (CODEC_ID_MP3, 0xf3, 0x84, 192, 576),
        #[cfg(feature = "mp3")]
        (CODEC_ID_MP3, 0xe3, 0x84, 384, 576),
    ] {
        for (mode, channels) in [(0, 2), (0xc0, 1)] {
            let mut data = vec![0; bytes];
            data[..4].copy_from_slice(&[0xff, layer, rate, mode]);
            let mut packet =
                PacketRef::new(0, Timestamp::ZERO, Duration::new(frames as u64 - 8), &data);
            packet.trim_start = Duration::new(8);
            let opts = AudioDecoderOptions::default().gapless(false);
            let mut decoder = MpaFrameDecoder::try_new(codec, &opts)?;
            let mut out = [[2.0; 1153]; 2];
            assert_eq!(decoder.decode_into(&packet, &mut out)?, 0..frames);
            for plane in &out[..channels] {
                assert!(plane[..frames].iter().all(|&v| v == 0.0));
                assert!(plane[frames..].iter().all(|&v| v == 2.0));
            }
            if channels == 1 {
                assert_eq!(out[1], [2.0; 1153]);
            }
        }
    }
    Ok(())
}

#[cfg(all(feature = "mp3", feature = "alloc"))]
#[test]
fn layer3_retry_trim_and_reset() -> Result<()> {
    use symphonia_bundle_mp3::MpaDecoder;
    use symphonia_core::audio::{Audio, GenericAudioBufferRef};
    use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder};
    use symphonia_core::errors::Error;

    let [first, second] = dependent_packets();

    let opts = AudioDecoderOptions::default();
    let mut decoder = MpaFrameDecoder::try_new(CODEC_ID_MP3, &opts)?;
    let mut owned =
        MpaDecoder::try_new(AudioCodecParameters::new().for_codec(CODEC_ID_MP3), &opts)?;
    let mut out = [[0.0; 1152]; 2];
    for pass in 0..2 {
        for (i, data) in [&first, &second, &first].into_iter().enumerate() {
            let mut packet = PacketRef::new(0, Timestamp::ZERO, Duration::new(1152), data);
            if i == 1 {
                let mut short = [2.0; 1151];
                let mut full = [2.0; 1152];
                for result in [
                    decoder.decode_into(&packet, &mut [&mut full[..]]),
                    decoder.decode_into(&packet, &mut [&mut full[..], &mut short]),
                    decoder.decode_into(&packet, &mut [&mut short[..], &mut full]),
                ] {
                    assert!(matches!(result, Err(Error::LimitError(_))));
                }
                assert_eq!(full, [2.0; 1152]);
                assert_eq!(short, [2.0; 1151]);
                packet.trim_start = Duration::new(31);
                packet.trim_end = Duration::new(53);
                packet.dur = Duration::new(1068);
            }
            if i == 0 && pass == 1 {
                packet.trim_end = Duration::new(1152);
                packet.dur = Duration::ZERO;
            }

            let range = decoder.decode_into(&packet, &mut out)?;
            let expected = match (i, pass) {
                (1, _) => 31..1099,
                (0, 1) => 0..0,
                _ => 0..1152,
            };
            assert_eq!(range, expected);
            let GenericAudioBufferRef::F32(buf) = owned.decode_ref(&packet)?
            else {
                panic!("expected f32 output");
            };
            for (ch, plane) in out.iter().enumerate() {
                assert_eq!(Some(&plane[range.clone()]), buf.plane(ch));
            }
            if i == 1 {
                assert!(out[0][range.clone()].iter().any(|&v| v != 0.0));
                assert!(out[1][range].iter().all(|&v| v == 0.0));
            }
        }
        decoder.reset();
        owned.reset();
    }
    // Seeking directly to the dependent packet leaves its previous byte unavailable.
    let packet = PacketRef::new(0, Timestamp::ZERO, Duration::new(1152), &second);
    decoder.decode_into(&packet, &mut out)?;
    assert!(out.iter().flatten().all(|&v| v == 0.0));
    Ok(())
}

#[cfg(feature = "mp3")]
fn dependent_packets() -> [[u8; 384]; 2] {
    let mut first = [0; 384];
    first[..4].copy_from_slice(&[0xff, 0xfb, 0x94, 0]);
    let mut second = first;
    // The second packet points one byte back into the first. Its first left granule
    // codes one pair (+1, 0) with Huffman table 1 and global gain 210.
    first[383] = 0x40;
    second[4..12].copy_from_slice(&[0, 0x80, 0, 3, 0, 0xe9, 0, 0x20]);
    [first, second]
}

#[cfg(feature = "mp3")]
#[test]
fn layer3_shared_scratch_keeps_streams_independent() -> Result<()> {
    use symphonia_bundle_mp3::Mp3FrameDecoder;
    use symphonia_core::errors::Error;

    const LEN: usize = Mp3FrameDecoder::SCRATCH_LEN;
    assert_eq!(LEN * size_of::<f32>(), 9216);
    assert!(size_of::<Mp3FrameDecoder>() + 9216 <= size_of::<MpaFrameDecoder>());

    let opts = AudioDecoderOptions::default();
    let mut stream = Mp3FrameDecoder::new(opts);
    let mut other = Mp3FrameDecoder::new(opts);
    let mut reference = MpaFrameDecoder::mp3(opts);
    let mut expected = [[0.0; 1152]; 2];
    let mut planes = [[2.0; 4608]; 2];
    let [left, right] = &mut planes;
    let (left, scratch) = left.split_at_mut(1152);
    let mut out = [left, &mut right[..1152]];
    let [first, second] = dependent_packets();
    let mut dependent = PacketRef::new(0, Timestamp::ZERO, Duration::new(1068), &second);
    dependent.trim_start = Duration::new(31);
    dependent.trim_end = Duration::new(53);
    let silent = PacketRef::new(0, Timestamp::ZERO, Duration::new(1152), &first);
    let mut other_bytes = first;
    other_bytes[383] = 0;
    let other_packet = PacketRef::new(0, Timestamp::ZERO, Duration::new(1152), &other_bytes);

    assert!(stream.spec().is_none());
    for (i, packet) in [&silent, &dependent, &silent].into_iter().enumerate() {
        scratch[..LEN].fill(f32::NAN);
        if i == 1 {
            // A failed reservation must leave the back-reference available for a retry.
            assert!(matches!(
                stream.decode_with_scratch(packet, &mut out, &mut scratch[..LEN - 1]),
                Err(Error::LimitError(_))
            ));
            assert!(matches!(
                stream.decode_with_scratch(packet, &mut out[..1], scratch),
                Err(Error::LimitError(_))
            ));
            assert!(scratch[..LEN].iter().all(|v| v.is_nan()));
        }
        let range = reference.decode_into(packet, &mut expected)?;
        assert_eq!(stream.decode_with_scratch(packet, &mut out, scratch)?, range);
        assert_eq!(stream.spec(), reference.spec());
        assert_eq!(out[0], expected[0]);
        assert_eq!(out[1], expected[1]);
        if i == 1 {
            assert_eq!(range, 31..1099);
            assert!(out[0].iter().any(|&s| s != 0.0));
        }

        // The silent stream supplies a different reservoir byte. It must neither replace
        // the first stream's back-reference nor pick up its overlap or synthesis history.
        other.decode_with_scratch(&other_packet, &mut out, scratch)?;
        assert!(out.iter().flat_map(|p| p.iter()).all(|&s| s == 0.0));
        assert!(scratch[LEN..].iter().all(|&s| s == 2.0));
    }

    // After resetting, the back-reference in a fresh first packet is unavailable.
    stream.reset();
    assert_eq!(stream.spec(), reference.spec());
    scratch[..LEN].fill(f32::NAN);
    stream.decode_with_scratch(&dependent, &mut out, &mut scratch[..LEN])?;
    assert!(out.iter().flat_map(|p| p.iter()).all(|&s| s == 0.0));
    Ok(())
}
