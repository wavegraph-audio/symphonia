// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_common::xiph::audio::flac::{MetadataBlockHeader, MetadataBlockType, StreamInfo};
use symphonia_core::checksum::Crc16Ansi;
use symphonia_core::errors::{Error, Result, decode_error, limit_error};
use symphonia_core::io::{BufReader, Monitor, ReadAt, eof_error, is_end_of_bitstream, is_eof};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

use crate::decoder::measure_subframes;
use crate::frame::{BlockSequence, FLAC_MAX_FRAME_SIZE, read_packet_header};

/// Reads a native FLAC file from a finite byte source into caller-supplied packet storage.
///
/// Metadata blocks are skipped by offset. Frame boundaries are derived from the subframes and
/// verified with CRC-8 and CRC-16. If the packet buffer is too small, retry with a larger one.
pub struct FlacPacketReader<R> {
    source: R,
    info: StreamInfo,
    audio_start: u64,
    previous_size: usize,
    offset: u64,
    frame: u64,
    sample: u64,
}

impl<R: ReadAt> FlacPacketReader<R> {
    /// Read the mandatory STREAMINFO block and locate the beginning of the audio.
    pub fn try_new(mut source: R) -> Result<Self> {
        let mut header = [0; 4];
        source.read_exact_at(0, &mut header)?;
        if header != *b"fLaC" {
            return decode_error("flac: missing native FLAC marker");
        }
        source.read_exact_at(4, &mut header)?;
        let first = MetadataBlockHeader::read(&mut BufReader::new(&header))?;
        if first.block_type != MetadataBlockType::StreamInfo
            || !StreamInfo::is_valid_size(u64::from(first.block_len))
        {
            return decode_error("flac: missing or malformed STREAMINFO block");
        }
        let mut stream_info = [0; 34];
        source.read_exact_at(8, &mut stream_info)?;
        let info = StreamInfo::read(&mut BufReader::new(&stream_info))?;
        let mut offset = 42u64;
        let mut last = first.is_last;
        while !last {
            source.read_exact_at(offset, &mut header)?;
            let block = MetadataBlockHeader::read(&mut BufReader::new(&header))?;
            if matches!(
                block.block_type,
                MetadataBlockType::StreamInfo | MetadataBlockType::Unknown(127)
            ) {
                return decode_error("flac: invalid metadata block type");
            }
            offset = offset
                .checked_add(4 + u64::from(block.block_len))
                .filter(|pos| *pos <= source.len())
                .ok_or(Error::DecodeError("flac: metadata block exceeds file"))?;
            last = block.is_last;
        }
        Ok(Self {
            source,
            info,
            audio_start: offset,
            previous_size: 0,
            offset,
            frame: 0,
            sample: 0,
        })
    }

    /// STREAMINFO includes the block size needed per PCM plane and optional compressed size bounds.
    pub fn stream_info(&self) -> &StreamInfo {
        &self.info
    }

    /// Return to the first frame. FLAC packets can be decoded independently.
    pub fn rewind(&mut self) {
        self.offset = self.audio_start;
        self.previous_size = 0;
        self.frame = 0;
        self.sample = 0;
    }

    fn measure_frame(&self, data: &[u8]) -> Result<(usize, u64)> {
        let mut reader = BufReader::new(data);
        let header = read_packet_header(&mut reader)?;
        let sequenced = match header.block_sequence {
            BlockSequence::ByFrame(i) => u64::from(i) == self.frame,
            BlockSequence::BySample(i) => i == self.sample,
        };
        if !sequenced
            || !header.matches(
                self.info.sample_rate,
                self.info.bits_per_sample,
                self.info.channels.count(),
                self.info.block_len_max,
            )
        {
            return decode_error("flac: unexpected frame parameters or sequence number");
        }
        let payload = reader.read_buf_bytes_available_ref();
        let header_len = data.len() - payload.len();
        let body_len = measure_subframes(payload, &header, self.info.bits_per_sample)?;
        let size = header_len + body_len + 2;
        let packet = data.get(..size).ok_or_else(eof_error)?;
        if size < self.info.frame_byte_len_min as usize {
            return decode_error("flac: frame shorter than declared minimum");
        }
        let mut crc = Crc16Ansi::new(0);
        crc.process_buf_bytes(packet);
        if crc.crc() != 0 {
            return decode_error("flac: invalid frame checksum");
        }
        Ok((size, u64::from(header.block_num_samples)))
    }

    /// Read one encoded frame, or `None` at the end. Only a successful packet advances the cursor.
    pub fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        let remaining = self
            .source
            .len()
            .checked_sub(self.offset)
            .ok_or(Error::DecodeError("flac: file size changed"))?;
        if remaining == 0 {
            if self.info.n_samples.is_some_and(|n| n != self.sample) {
                return decode_error("flac: audio ends before the declared sample count");
            }
            return Ok(None);
        }

        // Files with an encoded frame bound usually take one storage read per packet. With
        // no bound, start near the previous frame size, then grow geometrically if needed.
        let declared = self.info.frame_byte_len_max as usize;
        let max_size = if declared != 0 { declared } else { FLAC_MAX_FRAME_SIZE };
        let limit = remaining.min(max_size.min(buf.len()) as u64) as usize;
        let estimate =
            if declared != 0 { declared } else { self.previous_size + self.previous_size / 8 };
        let mut end = estimate.clamp(4096, 64 * 1024).min(limit);
        let mut filled = 0;

        loop {
            self.source.read_exact_at(self.offset + filled as u64, &mut buf[filled..end])?;
            filled = end;
            match self.measure_frame(&buf[..filled]) {
                Ok((size, frames)) => {
                    let next_sample = self.sample + frames;
                    if self.info.n_samples.is_some_and(|n| {
                        next_sample > n || (size as u64 == remaining && next_sample != n)
                    }) {
                        return decode_error(
                            "flac: frame disagrees with the declared sample count",
                        );
                    }
                    let pts = Timestamp::new(self.sample as i64);
                    self.offset += size as u64;
                    self.sample = next_sample;
                    self.frame += 1;
                    self.previous_size = size;
                    return Ok(Some(PacketRef::new(0, pts, Duration::new(frames), &buf[..size])));
                }
                Err(Error::IoError(ref e)) if is_eof(e) || is_end_of_bitstream(e) => {
                    if filled == limit {
                        if filled == buf.len() && filled < max_size && (filled as u64) < remaining {
                            return limit_error("flac: packet buffer is too small");
                        }
                        return decode_error("flac: incomplete frame");
                    }
                    end = (filled * 2).min(limit);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl<R: ReadAt> symphonia_core::packet::PacketReader for FlacPacketReader<R> {
    fn next_packet<'a>(&mut self, buf: &'a mut [u8]) -> Result<Option<PacketRef<'a>>> {
        self.next_packet(buf)
    }
}
