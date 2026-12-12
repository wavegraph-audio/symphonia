use symphonia_codec_aac::{AacFrameDecoder, AdtsFrameReader};
use symphonia_core::codecs::audio::{AudioDecoderOptions, AudioFrameDecoder};
use symphonia_core::errors::{Error, Result};
use symphonia_core::units::Duration;

const STEREO: &[u8] = include_bytes!("data/stereo.aac");
const MONO: &[u8] = include_bytes!("data/mono.aac");

#[test]
fn adts_stereo_and_audio_specific_config() -> Result<()> {
    // FFmpeg reference PCM: sample 313 of each frame and total energy per channel.
    const LEFT: &[(f32, f64)] = &[
        (-0.00040, 0.00019),
        (0.08732, 9.74399),
        (0.10630, 7.95174),
        (-0.04989, 7.50642),
        (-0.11683, 7.62182),
        (-0.00834, 2.39913),
    ];
    const RIGHT: &[(f32, f64)] = &[
        (-0.00271, 0.02774),
        (0.11314, 30.33960),
        (0.24646, 33.22960),
        (0.19065, 30.90804),
        (-0.02845, 29.59128),
        (-0.14940, 9.04678),
    ];
    let mut reader = AdtsFrameReader::new(STEREO)?;
    // AAC-LC, 44.1 kHz, stereo, as signaled by an MP4 AudioSpecificConfig.
    let mut decoder = AacFrameDecoder::try_new(&[0x12, 0x10], &AudioDecoderOptions::DEFAULT)?;
    let mut bytes = [0; 512];
    let mut pcm = [[0.0; 1025]; 2];
    for _ in 0..2 {
        assert!(matches!(reader.next_packet(&mut []), Err(Error::LimitError(_))));
        for (i, (&left, &right)) in LEFT.iter().zip(RIGHT).enumerate() {
            let mut packet = reader.next_packet(&mut bytes)?.expect("fixture packet");
            assert_eq!(packet.pts.get(), (i * 1024) as i64);
            assert!(matches!(
                decoder.decode_into(&packet, &mut [[0.0; 16]; 2]),
                Err(Error::LimitError(_))
            ));
            packet.trim_start = Duration::new(3);
            packet.trim_end = Duration::new(9);
            assert_eq!(decoder.decode_into(&packet, &mut pcm)?, 3..1015);
            for (plane, (sample, energy)) in pcm.iter().zip([left, right]) {
                assert!(
                    (plane[313] - sample).abs() < 0.0001,
                    "frame {i}: {} vs {sample}",
                    plane[313]
                );
                let sum: f64 =
                    plane[..1024].iter().map(|&value| f64::from(value) * f64::from(value)).sum();
                assert!((sum - energy).abs() < 0.01, "frame {i}: {sum} vs {energy}");
                assert_eq!(plane[1024], 0.0);
            }
        }
        assert!(reader.next_packet(&mut bytes)?.is_none());
        reader.rewind();
        decoder.reset();
    }
    Ok(())
}

#[test]
fn adts_mono_reconfiguration_and_truncation() -> Result<()> {
    let mut reader = AdtsFrameReader::new(MONO)?;
    let mut decoder = AacFrameDecoder::new();
    reader.configure_decoder(&mut decoder, &AudioDecoderOptions::DEFAULT)?;
    assert_eq!(decoder.spec().expect("ADTS configuration").rate(), 48_000);
    let mut bytes = [0; 512];
    let mut pcm = [[0.0; 1024]; 1];
    // FFmpeg reference PCM, sample 313 in each mono AAC frame.
    for sample in [-0.00008, -0.24981, -0.02690, 0.25488, 0.07285] {
        let packet = reader.next_packet(&mut bytes)?.expect("fixture packet");
        assert_eq!(decoder.decode_into(&packet, &mut pcm)?, 0..1024);
        assert!((pcm[0][313] - sample).abs() < 0.0001);
    }
    assert!(reader.next_packet(&mut bytes)?.is_none());
    let mut short = AdtsFrameReader::new(&MONO[..MONO.len() - 1])?;
    for _ in 0..4 {
        assert!(short.next_packet(&mut bytes)?.is_some());
    }
    assert!(short.next_packet(&mut bytes).is_err());

    // Invalid ASC leaves the previously configured decoder usable.
    assert!(decoder.configure(&[], &AudioDecoderOptions::DEFAULT).is_err());
    assert_eq!(decoder.spec().expect("previous configuration").rate(), 48_000);
    Ok(())
}

#[cfg(feature = "alloc")]
#[test]
fn registry_decoder_preserves_the_untrimmed_packet_timeline() -> Result<()> {
    use symphonia_codec_aac::AacDecoder;
    use symphonia_core::codecs::audio::{
        AudioCodecParameters, AudioDecoder, well_known::CODEC_ID_AAC,
    };

    let mut params = AudioCodecParameters::new();
    params.for_codec(CODEC_ID_AAC).with_extra_data(Box::new([0x12, 0x10]));
    let mut decoder = AacDecoder::try_new(&params, &AudioDecoderOptions::DEFAULT)?;
    let mut reader = AdtsFrameReader::new(STEREO)?;
    let mut bytes = [0; 512];
    let mut packet = reader.next_packet(&mut bytes)?.expect("fixture packet");
    packet.trim_start = Duration::new(128);
    packet.trim_end = Duration::new(64);
    assert_eq!(decoder.decode_ref(&packet)?.frames(), 1024);
    Ok(())
}
