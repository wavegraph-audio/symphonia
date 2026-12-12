// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_codec_alac::AlacFrameDecoder;
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia_core::errors::{Error, Result};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

// FFmpeg's ALAC encoder, using bitexact mode, encoded the s24le samples defined below at
// 44100 Hz. The fixture has a complete 4096-sample packet and a partial 285-sample packet.
// These independent offsets (ffprobe -show_packets -show_data) isolate codec tests from MP4.
const M4A: &[u8] = include_bytes!("data/stereo.m4a");

fn config() -> &'static [u8] {
    &M4A[16083..16107]
}

fn expected(i: i32) -> [i32; 2] {
    let left = if (i / 193) % 4 == 3 { 0 } else { (i % 127 - 63) * 24001 };
    let right = if (i / 149) % 3 == 2 { -255 } else { (i % 91 - 45) * 31207 };
    [left << 8, right << 8]
}

#[test]
fn stereo_24bit_matches_source_including_low_bits_and_zero_runs() -> Result<()> {
    let mut decoder = AlacFrameDecoder::try_new(config(), &AudioDecoderOptions::DEFAULT)?;
    assert_eq!(decoder.max_frames(), 4096);
    assert_eq!(decoder.spec().rate(), 44100);
    let mut offset = 0;
    let mut pcm = [[-1i32; 4097]; 2];
    for (data, frames) in [(&M4A[44..14543], 4096), (&M4A[14543..15614], 285)] {
        for plane in &mut pcm {
            plane.fill(-1);
        }
        let packet = PacketRef::new(0, Timestamp::new(offset), Duration::new(frames as u64), data);
        let mut too_short = [[0x1234; 128]; 2];
        assert!(matches!(decoder.decode_into(&packet, &mut too_short), Err(Error::LimitError(_))));
        assert_eq!(too_short, [[0x1234; 128]; 2]);
        let range = decoder.decode_into(&packet, &mut pcm)?;
        assert_eq!(range, 0..frames);
        for i in range {
            assert_eq!([pcm[0][i], pcm[1][i]], expected(offset as i32 + i as i32));
        }
        assert!(pcm.iter().all(|p| p[frames..].iter().all(|&s| s == -1)));
        offset += frames as i64;
    }
    Ok(())
}

#[test]
fn partial_packet_decodes_independently_after_reset_into_exactly_sized_planes() -> Result<()> {
    let mut packet =
        PacketRef::new(0, Timestamp::new(4096), Duration::new(235), &M4A[14543..15614]);
    packet.trim_start = Duration::new(13);
    packet.trim_end = Duration::new(37);
    for gapless in [false, true] {
        let mut decoder =
            AlacFrameDecoder::try_new(config(), &AudioDecoderOptions::DEFAULT.gapless(gapless))?;
        decoder.reset();
        let mut pcm = [[0; 285]; 2];
        let range = decoder.decode_into(&packet, &mut pcm)?;
        assert_eq!(range, if gapless { 13..248 } else { 0..285 });
        for (i, (&left, &right)) in pcm[0].iter().zip(&pcm[1]).enumerate() {
            assert_eq!([left, right], expected(4096 + i as i32));
        }
    }
    Ok(())
}

// Write an uncompressed SCE of three 16-bit samples directly following the element header.
#[test]
fn uncompressed_mono() -> Result<()> {
    let mut cookie: [u8; 24] = config().try_into().expect("24-byte cookie");
    cookie[0..4].copy_from_slice(&3_u32.to_be_bytes());
    cookie[5] = 16;
    cookie[9] = 1;
    // SCE, full frame, no separate tail bits, uncompressed, three samples, END.
    let data = [0x00, 0x00, 0x03, 0x00, 0x00, 0x24, 0x68, 0xff, 0xff, 0xc0];

    let mut decoder = AlacFrameDecoder::try_new(&cookie, &AudioDecoderOptions::DEFAULT)?;
    let mut pcm = [[42; 3], [123; 3]];
    let packet = PacketRef::new(0, Timestamp::ZERO, Duration::new(3), &data);
    assert_eq!(decoder.decode_into(&packet, &mut pcm)?, 0..3);
    assert_eq!(pcm, [[i32::MIN, 0x1234_0000, 0x7fff_0000], [123; 3]]);
    Ok(())
}

#[cfg(feature = "alloc")]
#[test]
fn owned_decoder_keeps_its_untrimmed_output_and_recovers_after_errors() -> Result<()> {
    use symphonia_codec_alac::AlacDecoder;
    use symphonia_core::audio::{Audio, GenericAudioBufferRef};
    use symphonia_core::codecs::audio::well_known::CODEC_ID_ALAC;
    use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder};

    let mut params = AudioCodecParameters::default();
    params.for_codec(CODEC_ID_ALAC).with_extra_data(config().into());
    let mut decoder = AlacDecoder::try_new(&params, &AudioDecoderOptions::DEFAULT)?;
    let mut packet = PacketRef::new(0, Timestamp::new(4096), Duration::new(235), &[]);
    assert!(decoder.decode_ref(&packet).is_err());
    packet.data = &M4A[14543..15614];
    packet.trim_start = Duration::new(10);
    packet.trim_end = Duration::new(40);
    let GenericAudioBufferRef::S32(buf) = decoder.decode_ref(&packet)?
    else {
        panic!("unexpected sample format");
    };
    let left = buf.plane(0).expect("left plane");
    let right = buf.plane(1).expect("right plane");
    assert_eq!(left.len(), 285);
    for (i, (&l, &r)) in left.iter().zip(right).enumerate() {
        assert_eq!([l, r], expected(4096 + i as i32));
    }
    Ok(())
}
