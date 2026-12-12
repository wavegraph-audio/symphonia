// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use symphonia_core::errors::{Error, Result, decode_error, unsupported_error};
use symphonia_core::io::ReadAt;

use super::boxes::Span;

const BAD_TABLE: Error = Error::DecodeError("m4a: inconsistent sample tables");

struct Table {
    entries: Span,
    count: u32,
    stride: u64,
}

impl Table {
    fn new(src: &mut impl ReadAt, data: Span, stride: u64) -> Result<Self> {
        let data = data.version_zero(src)?;
        let count = data.u32(src, 0)?;
        let entries = data.skip(4)?;
        if u64::from(count) * stride > entries.len() {
            return Err(BAD_TABLE);
        }
        Ok(Self { entries, count, stride })
    }

    fn row(&self, index: u32) -> Result<Span> {
        if index >= self.count {
            return Err(BAD_TABLE);
        }
        self.entries.skip(u64::from(index) * self.stride)
    }
}

struct Sizes {
    entries: Span,
    count: u32,
    fixed: u32,
    bits: u8,
}

// Consecutive variable-size packets share one table read per block, including when the index
// follows a large mdat. The packet payload itself is read directly into the caller's buffer.
pub(super) struct SizeCache {
    data: [u8; 128],
    start: u64,
    valid: usize,
}

impl SizeCache {
    pub fn new() -> Self {
        Self { data: [0; 128], start: 0, valid: 0 }
    }
}

impl Sizes {
    fn new(src: &mut impl ReadAt, stbl: Span) -> Result<Self> {
        let (data, fixed, bits) = if let Some(stsz) = stbl.find(src, b"stsz")? {
            let body = stsz.version_zero(src)?;
            (body, body.u32(src, 0)?, 32)
        }
        else {
            let body = stbl.child(src, b"stz2")?.version_zero(src)?;
            let bits = body.u32(src, 0)?;
            if !matches!(bits, 4 | 8 | 16) {
                return decode_error("m4a: invalid compact sample size");
            }
            (body, 0, bits as u8)
        };
        let count = data.u32(src, 4)?;
        let entries = data.skip(8)?;
        if fixed == 0 && (u64::from(count) * u64::from(bits)).div_ceil(8) > entries.len() {
            return Err(BAD_TABLE);
        }
        Ok(Self { entries, count, fixed, bits })
    }

    fn get(&self, src: &mut impl ReadAt, cache: &mut SizeCache, index: u32) -> Result<u32> {
        if index >= self.count {
            return Err(BAD_TABLE);
        }
        if self.fixed != 0 {
            return Ok(self.fixed);
        }
        let offset = (u64::from(index) * u64::from(self.bits)) / 8;
        // Aligned blocks are multiples of every supported entry width.
        let block = offset / cache.data.len() as u64 * cache.data.len() as u64;
        if cache.valid == 0 || cache.start != block {
            let part = self.entries.skip(block)?;
            let len = part.len().min(cache.data.len() as u64) as usize;
            // An error may leave a partially filled buffer. Invalidate the old block first.
            cache.valid = 0;
            src.read_exact_at(part.start, &mut cache.data[..len])?;
            cache.start = block;
            cache.valid = len;
        }
        let pos = (offset - block) as usize;
        let data = &cache.data[pos..cache.valid];
        let n = match self.bits {
            4 if index & 1 == 0 => u32::from(data[0] >> 4),
            4 => u32::from(data[0] & 15),
            8 => u32::from(data[0]),
            16 => u32::from(u16::from_be_bytes([data[0], data[1]])),
            _ => u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
        };
        if n == 0 {
            return decode_error("m4a: empty audio packet");
        }
        Ok(n)
    }
}

pub(super) struct Tables {
    times: Table,
    groups: Table,
    chunks: Table,
    sizes: Sizes,
    description: u32,
    pub duration: u64,
}

struct TimeRun {
    count: u32,
    delta: u32,
}

struct ChunkRun {
    start: u32,
    end: u32,
    packets_per_chunk: u32,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Cursor {
    pub index: u32,
    pub timestamp: u64,
    pub offset: u64,
    pub delta: u32,
    next_time_run: u32,
    time_left: u32,
    next_chunk_run: u32,
    next_chunk: u32,
    chunk_run_end: u32,
    packets_per_chunk: u32,
    chunk_left: u32,
}

impl Tables {
    pub fn new(src: &mut impl ReadAt, stbl: Span, description: u32) -> Result<Self> {
        let stts = stbl.child(src, b"stts")?;
        let stsc = stbl.child(src, b"stsc")?;
        let chunks = if let Some(stco) = stbl.find(src, b"stco")? {
            Table::new(src, stco, 4)?
        }
        else {
            let co64 = stbl.child(src, b"co64")?;
            Table::new(src, co64, 8)?
        };
        let mut tables = Self {
            times: Table::new(src, stts, 8)?,
            groups: Table::new(src, stsc, 12)?,
            chunks,
            sizes: Sizes::new(src, stbl)?,
            description,
            duration: 0,
        };
        let mut timed = 0u32;
        for i in 0..tables.times.count {
            let run = tables.time_run(src, i)?;
            timed = timed.checked_add(run.count).ok_or(BAD_TABLE)?;
            tables.duration = tables
                .duration
                .checked_add(u64::from(run.count) * u64::from(run.delta))
                .ok_or(BAD_TABLE)?;
        }
        let mut chunked = 0u64;
        for i in 0..tables.groups.count {
            let run = tables.chunk_run(src, i)?;
            let packets = u64::from(run.end - run.start) * u64::from(run.packets_per_chunk);
            chunked = chunked.checked_add(packets).ok_or(BAD_TABLE)?;
        }
        if timed != tables.sizes.count
            || u64::from(timed) != chunked
            || tables.duration > i64::MAX as u64
        {
            return Err(BAD_TABLE);
        }
        Ok(tables)
    }

    fn time_run(&self, src: &mut impl ReadAt, i: u32) -> Result<TimeRun> {
        let bytes = self.times.row(i)?.bytes::<8>(src, 0)?;
        let (count, delta) = bytes.split_at(4);
        let count = u32::from_be_bytes(count.try_into().expect("four bytes"));
        let delta = u32::from_be_bytes(delta.try_into().expect("four bytes"));
        if count == 0 || delta == 0 {
            return Err(BAD_TABLE);
        }
        Ok(TimeRun { count, delta })
    }

    fn chunk_run(&self, src: &mut impl ReadAt, i: u32) -> Result<ChunkRun> {
        let bytes = self.groups.row(i)?.bytes::<12>(src, 0)?;
        let start = u32::from_be_bytes(bytes[..4].try_into().expect("four bytes"))
            .checked_sub(1)
            .ok_or(BAD_TABLE)?;
        let packets_per_chunk = u32::from_be_bytes(bytes[4..8].try_into().expect("four bytes"));
        let description = u32::from_be_bytes(bytes[8..].try_into().expect("four bytes"));
        if description != self.description {
            return unsupported_error("m4a: changing sample descriptions");
        }
        let end = if i + 1 < self.groups.count {
            self.groups.row(i + 1)?.u32(src, 0)?.checked_sub(1).ok_or(BAD_TABLE)?
        }
        else {
            self.chunks.count
        };
        if (i == 0 && start != 0)
            || start >= end
            || end > self.chunks.count
            || packets_per_chunk == 0
        {
            return Err(BAD_TABLE);
        }
        Ok(ChunkRun { start, end, packets_per_chunk })
    }

    fn chunk_offset(&self, src: &mut impl ReadAt, index: u32) -> Result<u64> {
        let row = self.chunks.row(index)?;
        if self.chunks.stride == 8 { row.u64(src, 0) } else { Ok(u64::from(row.u32(src, 0)?)) }
    }

    pub fn count(&self) -> u32 {
        self.sizes.count
    }

    pub fn packet_size(
        &self,
        src: &mut impl ReadAt,
        cache: &mut SizeCache,
        index: u32,
    ) -> Result<u32> {
        self.sizes.get(src, cache, index)
    }

    pub fn prepare(&self, src: &mut impl ReadAt, cur: &mut Cursor) -> Result<()> {
        if cur.time_left == 0 {
            let run = self.time_run(src, cur.next_time_run)?;
            cur.next_time_run += 1;
            cur.time_left = run.count;
            cur.delta = run.delta;
        }
        if cur.chunk_left == 0 {
            if cur.next_chunk == cur.chunk_run_end {
                let run = self.chunk_run(src, cur.next_chunk_run)?;
                cur.next_chunk_run += 1;
                cur.chunk_run_end = run.end;
                cur.packets_per_chunk = run.packets_per_chunk;
            }
            cur.offset = self.chunk_offset(src, cur.next_chunk)?;
            cur.next_chunk += 1;
            cur.chunk_left = cur.packets_per_chunk;
        }
        Ok(())
    }

    pub fn packet_at(&self, src: &mut impl ReadAt, timestamp: u64) -> Result<u32> {
        let mut ts = 0;
        let mut index = 0;
        for i in 0..self.times.count {
            let run = self.time_run(src, i)?;
            let end = ts + u64::from(run.count) * u64::from(run.delta);
            if timestamp < end {
                return Ok(index + ((timestamp - ts) / u64::from(run.delta)) as u32);
            }
            index += run.count;
            ts = end;
        }
        Ok(self.count())
    }

    pub fn seek(&self, src: &mut impl ReadAt, cache: &mut SizeCache, index: u32) -> Result<Cursor> {
        if index >= self.count() {
            return Ok(Cursor {
                index: self.count(),
                timestamp: self.duration,
                ..Default::default()
            });
        }
        // Locate the two run-length encoded indices. Only the partial chunk needs sample sizes.
        let mut cur = Cursor { index, ..Default::default() };
        let mut skip = index;
        for i in 0..self.times.count {
            let run = self.time_run(src, i)?;
            cur.timestamp += u64::from(skip.min(run.count)) * u64::from(run.delta);
            if skip < run.count {
                cur.next_time_run = i + 1;
                cur.time_left = run.count - skip;
                cur.delta = run.delta;
                break;
            }
            skip -= run.count;
        }
        let mut skip = index;
        for i in 0..self.groups.count {
            let run = self.chunk_run(src, i)?;
            let count = (run.end - run.start) * run.packets_per_chunk;
            if skip < count {
                let chunk = run.start + skip / run.packets_per_chunk;
                let within = skip % run.packets_per_chunk;
                cur.next_chunk_run = i + 1;
                cur.next_chunk = chunk + 1;
                cur.chunk_run_end = run.end;
                cur.packets_per_chunk = run.packets_per_chunk;
                cur.chunk_left = run.packets_per_chunk - within;
                cur.offset = self.chunk_offset(src, chunk)?;
                if self.sizes.fixed != 0 {
                    cur.offset = cur
                        .offset
                        .checked_add(u64::from(within) * u64::from(self.sizes.fixed))
                        .ok_or(BAD_TABLE)?;
                }
                else {
                    for j in index - within..index {
                        let n = self.packet_size(src, cache, j)?;
                        cur.offset = cur.offset.checked_add(u64::from(n)).ok_or(BAD_TABLE)?;
                    }
                }
                return Ok(cur);
            }
            skip -= count;
        }
        Err(BAD_TABLE)
    }
}

impl Cursor {
    pub fn consumed(&mut self, size: u32) {
        // The tables and payload range have been checked before taking this step.
        self.index += 1;
        self.timestamp += u64::from(self.delta);
        self.offset += u64::from(size);
        self.chunk_left -= 1;
        self.time_left -= 1;
    }
}
