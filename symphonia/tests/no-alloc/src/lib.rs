#![no_std]

#[cfg(feature = "dj")]
pub mod dj;

use symphonia::core::codecs::audio::AudioFrameDecoder;
use symphonia::core::errors::Result;
use symphonia::core::packet::PacketReader;
use symphonia::default::codecs::MpaFrameInfo;
use symphonia::default::formats::MpaPacketReader;

pub fn decode(
    decoder: &mut impl AudioFrameDecoder<Sample = f32>,
    output: &mut [[f32; 1152]; 2],
) -> Result<(usize, u32)> {
    let data: &[u8] = include_bytes!("../stereo.mp3");
    let mut scratch = [0; MpaFrameInfo::MAX_FRAME_LEN];
    let mut reader = MpaPacketReader::try_new(data, &mut scratch)?;
    decode_stream(&mut reader, decoder, &mut scratch, output)
}

fn decode_stream(
    reader: &mut impl PacketReader,
    decoder: &mut impl AudioFrameDecoder<Sample = f32>,
    scratch: &mut [u8],
    output: &mut [[f32; 1152]; 2],
) -> Result<(usize, u32)> {
    let mut count = 0;
    let mut hash = 0x811c9dc5_u32;
    while let Some(packet) = reader.next_packet(scratch)? {
        let valid = decoder.decode_into(&packet, output)?;
        count += valid.len();
        for i in valid {
            for plane in &*output {
                let pcm = (plane[i] * 32768.0) as i16;
                hash = (hash ^ u32::from(pcm as u16)).wrapping_mul(16_777_619);
            }
        }
    }
    Ok((count, hash))
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::default::codecs::MpaFrameDecoder;

    #[test]
    fn decode_and_replay() -> Result<()> {
        let mut decoder = MpaFrameDecoder::mp3(AudioDecoderOptions::DEFAULT);
        let mut output = [[0.0; 1152]; 2];
        for _ in 0..2 {
            assert_eq!(decode(&mut decoder, &mut output)?, (9216, 0x4c89f551));
            assert_eq!(decoder.spec().expect("decoded a frame").rate(), 44_100);
            decoder.reset();
        }
        Ok(())
    }

    #[test]
    fn tagged_vbr_gapless_and_packet_retry() -> Result<()> {
        use symphonia::core::errors::Error;

        let data: &[u8] = include_bytes!("../mono-vbr.mp3");
        let mut scratch = [0; MpaFrameInfo::MAX_FRAME_LEN];
        let mut reader = MpaPacketReader::try_new(data, &mut scratch)?;
        assert_eq!(reader.duration_frames(), Some(3001));
        assert_eq!(reader.spec().rate(), 22_050);
        assert_eq!(reader.spec().channels().count(), 1);
        let mut decoder = MpaFrameDecoder::try_new(reader.codec(), &AudioDecoderOptions::DEFAULT)?;
        let mut output = [[0.0; 1152]; 1];
        for _ in 0..2 {
            let mut count = 0;
            let mut peak = 0.0f32;
            while let Err(Error::LimitError(_)) = reader.next_packet(&mut []) {
                let packet = reader.next_packet(&mut scratch)?.expect("retried the same packet");
                let valid = decoder.decode_into(&packet, &mut output)?;
                assert_eq!(valid.len() as u64, packet.dur.get());
                for &sample in &output[0][valid.clone()] {
                    peak = peak.max(sample.abs());
                }
                count += valid.len();
            }
            assert!(reader.next_packet(&mut scratch)?.is_none());
            assert_eq!(count, 3001);
            assert!(peak > 0.09);
            reader.rewind();
            decoder.reset();
        }
        Ok(())
    }

    #[test]
    fn header_and_truncation_errors() -> Result<()> {
        let info = MpaFrameInfo::parse([0xff, 0xfb, 0x90, 0x64])?;
        assert_eq!((info.frame_len, info.frames), (417, 1152));
        for invalid in [
            [0, 0xfb, 0x90, 0x64],
            [0xff, 0xe8, 0x90, 0],
            [0xff, 0xfb, 0xf0, 0],
            [0xff, 0xfb, 0x9c, 0],
        ] {
            assert!(MpaFrameInfo::parse(invalid).is_err());
        }
        let data: &[u8] = include_bytes!("../stereo.mp3");
        let mut scratch = [0; MpaFrameInfo::MAX_FRAME_LEN];
        let mut reader = MpaPacketReader::try_new(&data[..421], &mut scratch)?;
        assert!(reader.next_packet(&mut scratch)?.is_some());
        assert!(reader.next_packet(&mut scratch).is_err());
        Ok(())
    }
}
