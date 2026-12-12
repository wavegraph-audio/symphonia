use symphonia_core::checksum::Crc32;
use symphonia_core::errors::{Error, Result};
use symphonia_core::io::Monitor;
use symphonia_format_ogg::OggPacketReader;

fn page(serial: u32, seq: u32, flags: u8, granule: u64, laces: &[u8], body: &[u8]) -> Vec<u8> {
    assert_eq!(laces.iter().map(|&v| usize::from(v)).sum::<usize>(), body.len());
    let mut b = b"OggS".to_vec();
    b.extend([0, flags]);
    b.extend(granule.to_le_bytes());
    b.extend(serial.to_le_bytes());
    b.extend(seq.to_le_bytes());
    b.extend([0; 4]);
    b.push(u8::try_from(laces.len()).expect("fixture page length"));
    b.extend(laces);
    b.extend(body);
    let mut crc = Crc32::new(0);
    crc.process_buf_bytes(&b);
    b[22..26].copy_from_slice(&crc.crc().to_le_bytes());
    b
}

#[test]
fn spanning_packet_retry_and_crc() -> Result<()> {
    let mut data = page(42, 0, 2, u64::MAX, &[255], &[0xab; 255]);
    data.extend(page(99, 0, 6, 0, &[2], b"xx"));
    let p = page(42, 1, 5, 1200, &[1, 0, 2], &[0xcd, 1, 2]);
    data.extend(&p);
    let mut input = OggPacketReader::new(data.as_slice());
    let mut short = [0; 255];
    let err = input.next_packet(&mut short);
    assert!(matches!(err, Err(Error::LimitError(_))));
    let mut dst = [0; 256];
    let first = input.next_packet(&mut dst)?.expect("spanning packet");
    assert_eq!(first.data[..255], [0xab; 255]);
    assert_eq!(first.data[255], 0xcd);
    assert_eq!(first.granule, None);
    assert_eq!(first.end_granule, Some(1200));
    assert!(input.next_packet(&mut [])?.expect("empty packet").data.is_empty());
    let last = input.next_packet(&mut dst)?.expect("final packet");
    assert_eq!(last.granule, Some(1200));
    assert!(last.end_of_stream);
    assert_eq!(last.data, &[1, 2]);
    assert!(input.next_packet(&mut dst)?.is_none());

    *data.last_mut().expect("a byte") ^= 1;
    let mut bad = OggPacketReader::new(data.as_slice());
    assert!(matches!(bad.next_packet(&mut dst), Err(Error::DecodeError(_))));
    Ok(())
}

#[test]
fn reject_discontinuities() {
    for (seq, flags) in [(4, 5), (1, 4)] {
        let mut data = page(42, 0, 2, u64::MAX, &[255], &[3; 255]);
        data.extend(page(42, seq, flags, 42, &[1], &[8]));
        let mut src = OggPacketReader::new(data.as_slice());
        assert!(matches!(src.skip_packet(), Err(Error::DecodeError(_))));
    }
}

#[test]
fn vorbis_clipped_and_nonzero_starts() -> Result<()> {
    // A 256-sample block primes the decoder. Each later block contributes 128 frames.
    for (first_end, last_end, first_valid) in
        [(160u64, 240u64, 96usize..128usize), (1256, 1336, 0..128)]
    {
        let mut bytes = page(1, 0, 2, 0, &[1], &[1]);
        bytes.extend(page(1, 1, 0, first_end, &[1, 1, 1], &[0; 3]));
        bytes.extend(page(1, 2, 4, last_end, &[1, 1], &[0; 2]));
        let mut reader = OggPacketReader::new(bytes.as_slice());
        assert!(reader.skip_packet()?);
        let mut cursor = reader.vorbis_pcm_cursor(|_| Ok(256))?;
        let mut buf = [0; 1];
        for (expected, decoded) in
            [(0..0, 0..0), (first_valid, 0..128), (0..128, 0..128), (0..80, 0..128), (0..0, 0..128)]
        {
            let packet = reader.next_packet(&mut buf)?.expect("five packets");
            assert_eq!(cursor.trim(&packet, decoded), expected);
        }
    }
    Ok(())
}
