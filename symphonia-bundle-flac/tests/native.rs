use symphonia_bundle_flac::{FlacFrameDecoder, FlacPacketReader};
use symphonia_core::codecs::audio::AudioDecoderOptions;
use symphonia_core::errors::{Error, Result};
use symphonia_core::units::Duration;

// Generated from the samples below using ffmpeg's FLAC encoder, forced mid/side stereo,
// 24-bit at 44.1 kHz, 192 samples per block. The last block is shorter.
const FILE: &[u8] = include_bytes!("data/mid-side.flac");

fn expected(i: i32) -> [i32; 2] {
    let left = (i * 174_763) % 12_000_001 - 6_000_000;
    let right = left + (i * 19) % 513 - 256;
    [left << 8, right << 8]
}

#[test]
fn reads_native_file_and_checks_every_sample() -> Result<()> {
    let mut reader = FlacPacketReader::try_new(FILE)?;
    let mut decoder = FlacFrameDecoder::try_new(
        reader.stream_info(),
        &AudioDecoderOptions::DEFAULT.verify(true),
    )?;
    assert_eq!(decoder.spec().rate(), 44_100);
    assert_eq!(reader.stream_info().bits_per_sample, 24);
    let mut bytes = [0; 710];
    let mut planes = [[123; 193]; 2];
    let mut sample = 0;
    for frames in [192, 192, 103] {
        let mut packet = reader.next_packet(&mut bytes)?.expect("frame");
        assert_eq!(packet.pts.get(), sample);
        if sample == 192 {
            packet.trim_start = Duration::new(2);
            packet.trim_end = Duration::new(3);
        }

        let mut short = [123; 100];
        let mut full = [123; 192];
        assert!(matches!(
            decoder.decode_into(&packet, &mut [&mut full[..], &mut short]),
            Err(Error::LimitError(_))
        ));
        assert_eq!(full, [123; 192]);
        let valid = decoder.decode_into(&packet, &mut planes)?;
        assert_eq!(valid, if sample == 192 { 2..189 } else { 0..frames });
        for i in 0..frames {
            assert_eq!([planes[0][i], planes[1][i]], expected(sample as i32 + i as i32));
        }
        sample += frames as i64;
    }
    assert!(reader.next_packet(&mut bytes)?.is_none());
    assert_eq!(sample, 487);
    assert_eq!(decoder.finalize().verify_ok, Some(true));
    assert_eq!(planes[0][192], 123);

    reader.rewind();
    decoder.reset();
    assert_eq!(decoder.finalize().verify_ok, Some(false));
    let packet = reader.next_packet(&mut bytes)?.expect("first packet");
    assert_eq!(packet.pts.get(), 0);
    assert_eq!(decoder.decode_into(&packet, &mut planes)?, 0..192);
    Ok(())
}

#[test]
fn retries_an_exact_size_frame_and_rejects_corruption() -> Result<()> {
    let mut reader = FlacPacketReader::try_new(FILE)?;
    let mut decoder = FlacFrameDecoder::try_new(reader.stream_info(), &Default::default())?;
    let mut bytes = [0; 703];
    assert!(matches!(reader.next_packet(&mut bytes[..702]), Err(Error::LimitError(_))));
    let packet = reader.next_packet(&mut bytes)?.expect("complete first frame");
    assert_eq!(packet.data.len(), 703);
    let mut corrupted = bytes;
    corrupted[12] ^= 1;
    let mut planes = [[0; 192]; 2];
    let mut packet = symphonia_core::packet::PacketRef::new(
        0,
        Default::default(),
        Duration::new(192),
        &corrupted,
    );
    assert!(matches!(decoder.decode_into(&packet, &mut planes), Err(Error::DecodeError(_))));
    packet.data = &bytes;
    assert_eq!(decoder.decode_into(&packet, &mut planes)?, 0..192);

    let mut corrupt = FILE.to_vec();
    corrupt[72] ^= 1;
    let mut reader = FlacPacketReader::try_new(corrupt.as_slice())?;
    assert!(matches!(reader.next_packet(&mut [0; 710]), Err(Error::DecodeError(_))));
    let mut truncated = FlacPacketReader::try_new(&FILE[..FILE.len() - 1])?;
    let mut buf = [0; 710];
    assert!(truncated.next_packet(&mut buf)?.is_some());
    assert!(truncated.next_packet(&mut buf)?.is_some());
    assert!(truncated.next_packet(&mut buf).is_err());
    Ok(())
}

// The side exceeds i32 on every sample, while both reconstructed channels fit in i32.
#[test]
fn decodes_a_33_bit_side_channel() -> Result<()> {
    let file = &include_bytes!("data/mid-side-32.flac")[..];
    let mut reader = FlacPacketReader::try_new(file)?;
    let mut decoder = FlacFrameDecoder::try_new(
        reader.stream_info(),
        &AudioDecoderOptions::DEFAULT.verify(true),
    )?;
    assert_eq!(reader.stream_info().bits_per_sample, 32);

    let mut sample = 0;
    let mut data = [0; 681];
    let mut planes = [[0; 192]; 2];
    while let Some(packet) = reader.next_packet(&mut data)? {
        for i in decoder.decode_into(&packet, &mut planes)? {
            let left = sample * 97_117 + 1_151_111_111;
            let right = -left + sample % 5 - 2;
            assert_eq!([planes[0][i], planes[1][i]], [left, right]);
            sample += 1;
        }
    }
    assert_eq!(sample, 487);
    assert_eq!(decoder.finalize().verify_ok, Some(true));
    Ok(())
}

#[test]
fn does_not_split_a_large_frame_at_an_embedded_header_with_valid_crcs() -> Result<()> {
    use core::cell::Cell;
    use symphonia_core::checksum::{Crc8Ccitt, Crc16Ansi};
    use symphonia_core::io::{IoResult, Monitor, ReadAt};

    const FRAMES: usize = 4096;
    const SIZE: usize = 6 + 2 * (1 + FRAMES * 2) + 2;

    fn header(index: u8) -> [u8; 6] {
        let mut header = [0xff, 0xf8, 0xc9, 0x18, index, 0];
        let mut crc = Crc8Ccitt::new(0);
        crc.process_buf_bytes(&header[..5]);
        header[5] = crc.crc();
        header
    }

    fn crc16(bytes: &[u8]) -> [u8; 2] {
        let mut crc = Crc16Ansi::new(0);
        crc.process_buf_bytes(bytes);
        crc.crc().to_be_bytes()
    }

    struct CountReads<'a> {
        data: &'a [u8],
        reads: &'a Cell<usize>,
    }

    impl ReadAt for CountReads<'_> {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }

        fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> IoResult<()> {
            self.reads.set(self.reads.get() + 1);
            self.data.read_exact_at(offset, buf)
        }
    }

    let mut file = b"fLaC\x80\x00\x00\x22".to_vec();
    // Fixed 4096-sample blocks, unknown encoded frame bounds, stereo at 16-bit/44.1kHz.
    file.extend_from_slice(&[0x10, 0, 0x10, 0, 0, 0, 0, 0, 0, 0]);
    let packed = (44_100u64 << 44) | (1 << 41) | (15 << 36) | (2 * FRAMES as u64);
    file.extend_from_slice(&packed.to_be_bytes());
    file.extend_from_slice(&[0; 16]);
    for index in 0..2 {
        let mut frame = header(index).to_vec();
        for _ in 0..2 {
            frame.push(2); // Verbatim subframe with no wasted bits.
            frame.resize(frame.len() + FRAMES * 2, 0);
        }
        if index == 0 {
            // Both the prefix's CRC-16 and the next expected header's CRC-8 match, even
            // though this is just PCM in the middle of the first channel.
            let crc = crc16(&frame[..2046]);
            frame[2046..2048].copy_from_slice(&crc);
            frame[2048..2054].copy_from_slice(&header(1));
            assert_eq!(crc16(&frame[..2048]), [0, 0]);
        }
        frame.extend_from_slice(&crc16(&frame));
        assert_eq!(frame.len(), SIZE);
        file.extend_from_slice(&frame);
    }

    for known_max in [false, true] {
        if known_max {
            file[15..18].copy_from_slice(&(SIZE as u32).to_be_bytes()[1..]);
        }
        let reads = Cell::new(0);
        let source = CountReads { data: &file, reads: &reads };
        let mut reader = FlacPacketReader::try_new(source)?;
        let mut buf = vec![0; SIZE];
        let mut decoder = FlacFrameDecoder::try_new(reader.stream_info(), &Default::default())?;
        let mut planes = [vec![0; FRAMES], vec![0; FRAMES]];
        for i in 0..2 {
            reads.set(0);
            let packet = reader.next_packet(&mut buf)?.expect("packet");
            assert_eq!(packet.data.len(), SIZE);
            assert_eq!(packet.pts.get(), (i * FRAMES) as i64);
            assert_eq!(reads.get(), if !known_max && i == 0 { 4 } else { 1 });
            assert_eq!(decoder.decode_into(&packet, &mut planes)?, 0..FRAMES);
        }
        assert!(reader.next_packet(&mut buf)?.is_none());
    }
    Ok(())
}
