// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#![cfg(any(feature = "wav", feature = "aiff"))]

use symphonia_codec_pcm::PcmFrameDecoder;
use symphonia_core::codecs::audio::AudioFrameDecoder;
use symphonia_core::errors::{Error, Result};
use symphonia_format_riff::PcmFileReader;

// Independently encoded by FFmpeg with pcm_s24le (WAVE_FORMAT_EXTENSIBLE), pcm_s24be
// (AIFF), and pcm_f32be (AIFF-C). Original signed 24-bit samples, before encoding:
const SOURCE: [[i32; 2]; 5] =
    [[-8_388_608, 8_388_607], [-0x123456, 0x123456], [-1, 0], [1, -32768], [0x400000, -0x400000]];

#[cfg(feature = "wav")]
const WAVE: &[u8] = include_bytes!("fixtures/stereo.wav");
#[cfg(feature = "aiff")]
const AIFF: &[u8] = include_bytes!("fixtures/stereo.aiff");
#[cfg(feature = "aiff")]
const AIFC: &[u8] = include_bytes!("fixtures/stereo-float.aifc");

fn verify_all_samples(data: &[u8]) -> Result<()> {
    let mut file = PcmFileReader::try_new(data)?;
    assert_eq!(file.duration_frames(), 5);
    assert_eq!(file.spec().rate(), 48_000);
    assert_eq!(file.spec().channels().count(), 2);
    let mut decoder = PcmFrameDecoder::<i32>::try_new(file.codec(), file.spec().clone())?;
    let mut storage = [0; 16];
    let frame_bytes = file.frame_bytes();
    let mut planes = [[77; 3]; 2];
    assert!(matches!(file.next_packet(&mut storage[..frame_bytes - 1]), Err(Error::LimitError(_))));
    let mut position = 0;
    while let Some(packet) = file.next_packet(&mut storage[..2 * frame_bytes])? {
        assert_eq!(packet.pts.get(), position as i64);
        let count = usize::try_from(packet.dur.get()).expect("fixture duration");
        if position == 0 {
            assert!(matches!(
                decoder.decode_into(&packet, &mut [[0; 1]; 2]),
                Err(Error::LimitError(_))
            ));
        }
        let valid = decoder.decode_into(&packet, &mut planes)?;
        assert_eq!(valid, 0..count);
        for sample in valid {
            for (ch, plane) in planes.iter().enumerate() {
                assert_eq!(plane[sample], SOURCE[position][ch] << 8);
            }
            position += 1;
        }
        assert_eq!(planes[0][2], 77);
    }
    assert_eq!(position, SOURCE.len());
    assert!(file.seek(6).is_err());
    file.seek(1)?;
    let packet = file.next_packet(&mut storage[..frame_bytes])?.expect("seek inside track");
    assert_eq!(packet.pts.get(), 1);
    assert_eq!(decoder.decode_into(&packet, &mut planes)?, 0..1);
    assert_eq!(planes[0][0], SOURCE[1][0] << 8);
    Ok(())
}

#[test]
#[cfg(feature = "wav")]
fn wave_24_bit_extensible() -> Result<()> {
    verify_all_samples(WAVE)?;
    // A data chunk before fmt and an odd-length, padded JUNK chunk between them.
    let mut reordered = WAVE[..12].to_vec();
    reordered.extend_from_slice(&WAVE[60..]);
    reordered.extend_from_slice(b"JUNK\x01\0\0\0x\0");
    reordered.extend_from_slice(&WAVE[12..60]);
    let size = (reordered.len() as u32 - 8).to_le_bytes();
    reordered[4..8].copy_from_slice(&size);
    verify_all_samples(&reordered)?;
    assert!(PcmFileReader::try_new(&reordered[..reordered.len() - 1]).is_err());
    // Changing the sample block alignment would skip a byte of each interleaved frame.
    let mut bad = WAVE.to_vec();
    bad[32] = 7;
    assert!(PcmFileReader::try_new(&bad[..]).is_err());
    Ok(())
}

#[test]
#[cfg(feature = "aiff")]
fn aiff_and_aifc() -> Result<()> {
    verify_all_samples(AIFF)?;
    verify_all_samples(AIFC)?;
    // SSND uses a nonzero offset before the first sample.
    let ssnd = AIFF.windows(4).position(|tag| tag == b"SSND").expect("fixture SSND");
    let mut aligned = AIFF.to_vec();
    aligned.splice(ssnd + 16..ssnd + 16, [0xf0, 0xfe]);
    let size = (aligned.len() as u32 - 8).to_be_bytes();
    aligned[4..8].copy_from_slice(&size);
    aligned[ssnd + 4..ssnd + 8].copy_from_slice(&40_u32.to_be_bytes());
    aligned[ssnd + 8..ssnd + 12].copy_from_slice(&2_u32.to_be_bytes());
    aligned[ssnd + 12..ssnd + 16].copy_from_slice(&512_u32.to_be_bytes());
    verify_all_samples(&aligned)?;
    aligned[ssnd + 8..ssnd + 12].copy_from_slice(&100_u32.to_be_bytes());
    assert!(PcmFileReader::try_new(&aligned[..]).is_err());
    Ok(())
}
