// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia_core::errors::{Error, Result};
use symphonia_core::io::{IoResult, ReadAt, interrupted_error};
use symphonia_format_isomp4::M4aReader;

// FFmpeg's bitexact AAC-LC encoding of original 437 Hz / 811 Hz stereo tones. A preceding
// video track interleaves audio over several chunks. Offsets, sizes, and times come from ffprobe.
const MOVIE: &[u8] = include_bytes!("data/stereo-aac.mp4");
const PACKETS: [(usize, usize); 9] = [
    (1512, 158),
    (1688, 297),
    (1985, 151),
    (2144, 195),
    (2339, 230),
    (2577, 202),
    (2779, 171),
    (2958, 200),
    (3158, 194),
];

#[test]
fn read_interleaved_aac_with_edit() -> Result<()> {
    let mut config = [0; 8];
    let mut reader = M4aReader::new(MOVIE, &mut config)?;
    assert_eq!(reader.codec(), CODEC_ID_AAC);
    assert_eq!(reader.config(), [0x11, 0x90, 0x56, 0xe5, 0x00]);
    assert_eq!((reader.sample_rate(), reader.num_frames()), (48_000, 8160));
    let mut packet_buf = [0; 297];
    let mut frames = 0;
    for (i, (offset, len)) in PACKETS.into_iter().enumerate() {
        assert_eq!(reader.next_packet_len()?, Some(len));
        assert!(matches!(
            reader.next_packet(&mut packet_buf[..len - 1]),
            Err(Error::LimitError(_))
        ));
        let packet = reader.next_packet(&mut packet_buf)?.expect("audio packet");
        assert_eq!(packet.track_id, 2);
        assert_eq!(packet.data, &MOVIE[offset..offset + len]);
        assert_eq!(packet.pts.get(), (i as i64 - 1) * 1024);
        assert_eq!(packet.block_dur().get(), 1024);
        assert_eq!(packet.trim_start.get(), if i == 0 { 1024 } else { 0 });
        assert_eq!(packet.trim_end.get(), if i == 8 { 32 } else { 0 });
        frames += packet.dur.get();
    }
    assert_eq!(frames, reader.num_frames());
    assert!(reader.next_packet(&mut [])?.is_none());
    reader.seek_to_frame(7317)?;
    let preroll = reader.next_packet(&mut packet_buf)?.expect("preroll");
    assert_eq!(preroll.pts.get(), 6144);
    assert_eq!(preroll.dur.get(), 0);
    let last = reader.next_packet(&mut packet_buf)?.expect("last");
    assert_eq!((last.trim_start.get(), last.dur.get(), last.trim_end.get()), (149, 843, 32));
    assert!(reader.next_packet(&mut [])?.is_none());
    reader.seek_to_frame(0)?;
    assert_eq!(reader.next_packet_len()?, Some(158));
    reader.seek_to_frame(8160)?;
    assert!(reader.next_packet(&mut [])?.is_none());
    assert!(reader.seek_to_frame(8161).is_err());
    Ok(())
}

struct FailOnce {
    bytes: &'static [u8],
    offset: usize,
}

impl ReadAt for FailOnce {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, data: &mut [u8]) -> IoResult<()> {
        if offset == self.offset as u64 {
            self.offset = usize::MAX;
            return Err(interrupted_error());
        }
        self.bytes.read_exact_at(offset, data)
    }
}

#[test]
fn retry_source_error_without_consuming_packet() -> Result<()> {
    assert!(matches!(M4aReader::new(MOVIE, &mut [0; 4]), Err(Error::LimitError(_))));
    let mut config = [0; 8];
    let mut reader = M4aReader::new(FailOnce { bytes: MOVIE, offset: 1512 }, &mut config)?;
    let mut buffer = [0; 200];
    assert!(reader.next_packet(&mut buffer).is_err());
    assert_eq!(reader.next_packet(&mut buffer)?.expect("retry").data, &MOVIE[1512..1670]);
    Ok(())
}

#[test]
fn reject_damaged_box_and_invalid_chunk_address() {
    let mut config = [0; 8];
    assert!(M4aReader::new(&MOVIE[..200], &mut config).is_err());
    let mut bad = MOVIE.to_vec();
    let idx = bad.windows(4).rposition(|bytes| bytes == b"stco").expect("audio stco");
    bad[idx + 12..idx + 16].copy_from_slice(&64u32.to_be_bytes());
    let mut reader = M4aReader::new(&bad[..], &mut config).expect("index");
    assert!(reader.next_packet(&mut [0; 300]).is_err());
}

// Construct an equivalent large-file layout without creating a multi-gigabyte test asset.
// Media packets live above 4 GiB. The file ends with a moov containing co64 and stz2 tables.
const BASE: u64 = 1 << 32;
fn relocate_boxes(mut boxes: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    while !boxes.is_empty() {
        let size = u32::from_be_bytes(boxes[..4].try_into().expect("fixture box size")) as usize;
        let (item, tail) = boxes.split_at(size);
        let mut kind: [u8; 4] = item[4..8].try_into().expect("fixture box kind");
        let data = &item[8..];
        let payload = match &kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => relocate_boxes(data),
            b"stco" => {
                kind = *b"co64";
                let mut p = data[..8].to_vec();
                for field in data[8..].chunks_exact(4) {
                    let offset = u32::from_be_bytes(field.try_into().expect("four bytes"));
                    p.extend_from_slice(&(BASE + u64::from(offset)).to_be_bytes());
                }
                p
            }
            b"stsz" if data[4..8] == [0; 4] => {
                kind = *b"stz2";
                let mut p = data[..12].to_vec();
                p[7] = 16;
                for field in data[12..].chunks_exact(4) {
                    let size = u32::from_be_bytes(field.try_into().expect("four bytes"));
                    p.extend_from_slice(&u16::try_from(size).expect("small fixture").to_be_bytes());
                }
                p
            }
            _ => data.to_vec(),
        };
        output.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        output.extend_from_slice(&kind);
        output.extend_from_slice(&payload);
        boxes = tail;
    }
    output
}

struct SparseMovie {
    index: Vec<u8>,
}

impl ReadAt for SparseMovie {
    fn len(&self) -> u64 {
        BASE + MOVIE.len() as u64 + self.index.len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> IoResult<()> {
        let end = BASE + MOVIE.len() as u64;
        if offset < 16 {
            let mut hdr = *b"\0\0\0\x01mdat\0\0\0\0\0\0\0\0";
            hdr[8..].copy_from_slice(&end.to_be_bytes());
            (&hdr[..]).read_exact_at(offset, dst)
        }
        else if offset >= end {
            (&self.index[..]).read_exact_at(offset - end, dst)
        }
        else if offset >= BASE {
            let mut media = MOVIE;
            media.read_exact_at(offset - BASE, dst)
        }
        else {
            panic!("reader attempted to buffer the empty space before media");
        }
    }
}

#[test]
fn seek_and_read_with_64_bit_offsets_and_compact_sizes() -> Result<()> {
    let at = MOVIE.windows(4).position(|s| s == b"moov").expect("movie box") - 4;
    let size = u32::from_be_bytes(MOVIE[at..at + 4].try_into().expect("box size")) as usize;
    let index = relocate_boxes(&MOVIE[at..at + size]);
    let mut config = [0; 8];
    let mut reader = M4aReader::new(SparseMovie { index }, &mut config)?;
    reader.seek_to_frame(4301)?;
    let mut buf = [0; 300];
    let packet = reader.next_packet(&mut buf)?.expect("AAC preroll");
    assert_eq!(packet.data, &MOVIE[2339..2569]);
    assert_eq!(packet.dur.get(), 0);
    let packet = reader.next_packet(&mut buf)?.expect("first audible packet");
    assert_eq!(packet.data, &MOVIE[2577..2779]);
    assert_eq!(packet.trim_start.get(), 205);
    Ok(())
}

#[test]
fn itunes_gapless_tag_without_trimming_edit() -> Result<()> {
    fn atom(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let size = ((data.len() + 8) as u32).to_be_bytes();
        [size.as_slice(), kind, data].concat()
    }

    // A freeform entry contains a full-box namespace/name and an 8-byte data type/locale.
    let mut tag = atom(b"mean", b"\0\0\0\0com.apple.iTunes");
    tag.extend_from_slice(&atom(b"name", b"\0\0\0\0iTunSMPB"));
    tag.extend_from_slice(&atom(
        b"data",
        b"\0\0\0\x01\0\0\0\0 00000000 00000010 000000F0 0000000000002300 ",
    ));
    let list = atom(b"ilst", &atom(b"----", &tag));
    let udta = atom(b"udta", &atom(b"meta", &[&[0; 4][..], &list].concat()));
    let at = MOVIE.windows(4).position(|s| s == b"moov").expect("movie box") - 4;
    let size = u32::from_be_bytes(MOVIE[at..at + 4].try_into().expect("box size")) as usize;
    let mut original = MOVIE[at..at + size].to_vec();
    let elst = original.windows(4).rposition(|s| s == b"elst").expect("audio edit list");
    original[elst + 8..elst + 12].fill(0);
    let old_index = relocate_boxes(&original);
    let index = atom(b"moov", &[udta.as_slice(), &old_index[8..]].concat());
    let mut config = [0; 8];
    let mut reader = M4aReader::new(SparseMovie { index }, &mut config)?;
    assert_eq!(reader.num_frames(), 8960);
    let mut buf = [0; 300];
    let first = reader.next_packet(&mut buf)?.expect("first");
    assert_eq!(first.trim_start.get(), 16);
    let mut last = 0;
    while let Some(packet) = reader.next_packet(&mut buf)? {
        last = packet.trim_end.get();
    }
    assert_eq!(last, 240);
    Ok(())
}
