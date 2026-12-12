// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::checksum::Crc32;
use symphonia_core::errors::{Error, Result, decode_error};
use symphonia_core::io::{Monitor, ReadAt};

/// One complete packet in an Ogg logical stream.
pub struct OggPacket<'a> {
    /// Packet payload assembled from one or more pages.
    pub data: &'a [u8],
    /// Absolute granule position when this is the last complete packet on its page.
    pub granule: Option<u64>,
    /// Whether this is the final packet of the logical stream.
    pub end_of_stream: bool,
    /// PCM granule at the end of the final page, available to every packet on that page.
    pub end_granule: Option<u64>,
}

/// Reads the first logical stream of a single-link Ogg file into caller-provided packet storage.
/// Selected pages are CRC-checked without buffering the entire page. Pages from other serials are skipped.
pub struct OggPacketReader<R> {
    source: R,
    cursor: Cursor,
}

#[derive(Clone)]
struct Cursor {
    serial: Option<u32>,
    next_seq: u32,
    next_page: u64,
    payload: u64,
    laces: [u8; 255],
    segments: usize,
    index: usize,
    last_complete: Option<usize>,
    granule: Option<u64>,
    eos: bool,
}

impl<R: ReadAt> OggPacketReader<R> {
    /// Open the first logical stream. Its first packet identifies the codec.
    pub fn new(source: R) -> Self {
        Self {
            source,
            cursor: Cursor {
                serial: None,
                next_seq: 0,
                next_page: 0,
                payload: 0,
                laces: [0; 255],
                segments: 0,
                index: 0,
                last_complete: None,
                granule: None,
                eos: false,
            },
        }
    }

    /// Read a complete packet. A capacity error leaves the next packet available for retry.
    pub fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<OggPacket<'a>>> {
        let mut cursor = self.cursor.clone();
        let Some((len, granule, end_of_stream)) = cursor.read(&mut self.source, Some(buf), None)?
        else {
            self.cursor = cursor;
            return Ok(None);
        };
        self.cursor = cursor;
        Ok(Some(OggPacket {
            data: &buf[..len],
            granule,
            end_of_stream,
            end_granule: self.cursor.granule.filter(|_| self.cursor.eos),
        }))
    }

    /// Skip a packet of arbitrary size, for example a Vorbis comment header with cover art.
    pub fn skip_packet(&mut self) -> Result<bool> {
        let mut cursor = self.cursor.clone();
        let found = cursor.read(&mut self.source, None, None)?.is_some();
        self.cursor = cursor;
        Ok(found)
    }

    /// Determine the Vorbis PCM start position from the first audio page after the three headers.
    /// Supply the frame decoder's block-size lookup. The first audio packet remains available.
    pub fn vorbis_pcm_cursor(
        &mut self,
        mut block_size: impl FnMut(u8) -> Result<usize>,
    ) -> Result<VorbisPcmCursor> {
        let mut scan = self.cursor.clone();
        let mut frames = 0u64;
        let mut previous = None;
        let mut first = 0;
        while let Some((len, granule, _)) = scan.read(&mut self.source, None, Some(&mut first))? {
            if len == 0 {
                return decode_error("ogg: empty Vorbis audio packet");
            }
            let block = block_size(first)?;
            if !(64..=8192).contains(&block) || !block.is_power_of_two() {
                return decode_error("ogg: invalid Vorbis block size");
            }
            if let Some(before) = previous {
                frames += (before + block) as u64 / 4;
            }
            previous = Some(block);
            if let Some(end) = granule {
                // When the beginning and end coincide on one page, excess audio is end padding.
                if scan.eos {
                    break;
                }
                return Ok(VorbisPcmCursor {
                    pos: end.saturating_sub(frames),
                    leading_trim: frames.saturating_sub(end),
                });
            }
        }
        Ok(VorbisPcmCursor { pos: 0, leading_trim: 0 })
    }

    /// Return the underlying byte source.
    pub fn into_inner(self) -> R {
        self.source
    }
}

impl Cursor {
    fn read(
        &mut self,
        src: &mut impl ReadAt,
        mut out: Option<&mut [u8]>,
        mut first: Option<&mut u8>,
    ) -> Result<Option<(usize, Option<u64>, bool)>> {
        let mut len = 0usize;
        let mut continued = false;
        loop {
            if self.index == self.segments {
                if self.eos {
                    if continued {
                        return decode_error("ogg: incomplete final packet");
                    }
                    return Ok(None);
                }
                self.page(src, continued)?;
                if self.segments == 0 {
                    continue;
                }
            }
            let start = self.index;
            while self.index < self.segments && self.laces[self.index] == 255 {
                self.index += 1;
            }
            let complete = self.index < self.segments;
            if complete {
                self.index += 1;
            }
            let count: usize = self.laces[start..self.index].iter().map(|&n| usize::from(n)).sum();
            let end =
                len.checked_add(count).ok_or(Error::LimitError("ogg: packet size overflow"))?;
            if count != 0 {
                if let Some(byte) = first.take() {
                    src.read_exact_at(self.payload, core::slice::from_mut(byte))?;
                }
            }
            if let Some(ref mut buffer) = out {
                let chunk = buffer
                    .get_mut(len..end)
                    .ok_or(Error::LimitError("ogg: packet buffer too short"))?;
                src.read_exact_at(self.payload, chunk)?;
            }
            self.payload += count as u64;
            len = end;
            if complete {
                let last = self.last_complete == Some(self.index - 1);
                return Ok(Some((
                    len,
                    self.granule.filter(|_| last),
                    self.eos && self.index == self.segments,
                )));
            }
            continued = true;
        }
    }

    fn page(&mut self, src: &mut impl ReadAt, continued: bool) -> Result<()> {
        loop {
            let mut header = [0; 27];
            src.read_exact_at(self.next_page, &mut header)?;
            if &header[..4] != b"OggS" || header[4] != 0 || header[5] & !7 != 0 {
                return decode_error("ogg: invalid page header");
            }
            let flags = header[5];
            let granule = u64::from_le_bytes(header[6..14].try_into().expect("fixed header"));
            let serial = u32::from_le_bytes(header[14..18].try_into().expect("fixed header"));
            let sequence = u32::from_le_bytes(header[18..22].try_into().expect("fixed header"));
            let expected = u32::from_le_bytes(header[22..26].try_into().expect("fixed header"));
            let segments = usize::from(header[26]);
            header[22..26].fill(0);

            let lace_pos =
                self.next_page.checked_add(27).ok_or(Error::DecodeError("ogg: page offset"))?;
            src.read_exact_at(lace_pos, &mut self.laces[..segments])?;
            let payload = lace_pos
                .checked_add(segments as u64)
                .ok_or(Error::DecodeError("ogg: page offset"))?;
            let size: u64 = self.laces[..segments].iter().map(|&len| u64::from(len)).sum();
            self.next_page = payload
                .checked_add(size)
                .filter(|&n| n <= src.len())
                .ok_or(Error::DecodeError("ogg: truncated page"))?;

            if self.serial.is_some_and(|s| serial != s) {
                continue;
            }
            if self.serial.is_none() != (flags & 2 != 0)
                || sequence != self.next_seq
                || continued != (flags & 1 != 0)
            {
                return decode_error("ogg: discontinuous logical stream");
            }
            let mut crc = Crc32::new(0);
            crc.process_buf_bytes(&header);
            crc.process_buf_bytes(&self.laces[..segments]);
            let mut scratch = [0; 512];
            let mut pos = payload;
            while pos < self.next_page {
                let len = (self.next_page - pos).min(scratch.len() as u64) as usize;
                src.read_exact_at(pos, &mut scratch[..len])?;
                crc.process_buf_bytes(&scratch[..len]);
                pos += len as u64;
            }
            if crc.crc() != expected {
                return decode_error("ogg: page CRC mismatch");
            }
            self.serial = Some(serial);
            self.next_seq = sequence.wrapping_add(1);
            self.payload = payload;
            self.index = 0;
            self.segments = segments;
            self.last_complete = self.laces[..segments].iter().rposition(|&n| n != 255);
            self.granule = (granule != u64::MAX).then_some(granule);
            self.eos = flags & 4 != 0;
            return Ok(());
        }
    }
}

/// PCM timing across Vorbis pages, including clipped starts and final-page padding.
pub struct VorbisPcmCursor {
    pos: u64,
    leading_trim: u64,
}

impl VorbisPcmCursor {
    /// Select the playable portion of the range returned by a gapless frame decoder.
    pub fn trim(
        &mut self,
        packet: &OggPacket<'_>,
        decoded: core::ops::Range<usize>,
    ) -> core::ops::Range<usize> {
        let skip = self.leading_trim.min(decoded.len() as u64);
        self.leading_trim -= skip;
        let start = decoded.start + skip as usize;
        let mut count = (decoded.end - start) as u64;
        if let Some(end) = packet.end_granule {
            count = count.min(end.saturating_sub(self.pos));
        }
        self.pos = packet.granule.unwrap_or_else(|| self.pos.saturating_add(count));
        start..start + count as usize
    }
}
