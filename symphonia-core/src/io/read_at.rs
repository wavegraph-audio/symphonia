// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{IoResult, MediaSource, SeekFrom, eof_error, is_interrupted, message_error};

/// A finite byte source addressable by absolute offset, such as a media file on an SD card.
/// Readers can keep independent cursors and request data directly into caller-owned buffers.
pub trait ReadAt {
    /// Length in bytes.
    fn len(&self) -> u64;

    /// Whether the source is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fill the entire buffer from the given offset, or return an error.
    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> IoResult<()>;
}

impl ReadAt for &[u8] {
    fn len(&self) -> u64 {
        (*self).len() as u64
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> IoResult<()> {
        let start = usize::try_from(offset).map_err(|_| eof_error())?;
        let bytes = self.get(start..).and_then(|s| s.get(..buf.len())).ok_or_else(eof_error)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }
}

impl<R: ReadAt + ?Sized> ReadAt for &mut R {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> IoResult<()> {
        (**self).read_exact_at(offset, buf)
    }
}

/// Adapts a seekable media source to positional reads using a cached length and stream position.
/// On embedded targets an `EmbeddedIoSource` can wrap an `embedded_io::Read + embedded_io::Seek`
/// file. On std targets this adapter also accepts a `std::fs::File`.
pub struct SeekableReadAt<S> {
    source: S,
    len: u64,
    position: Option<u64>,
}

impl<S: MediaSource> SeekableReadAt<S> {
    /// Open a finite source. Use its reported length or obtain it by seeking to the end.
    pub fn new(mut source: S) -> IoResult<Self> {
        if !source.is_seekable() {
            return Err(message_error("positional reads require a seekable source"));
        }
        let (len, position) = match source.byte_len() {
            Some(len) => (len, None),
            None => {
                let end = source.seek_stream(SeekFrom::End(0))?;
                (end, Some(end))
            }
        };
        Ok(Self { source, len, position })
    }

    /// Return the underlying source at its current position.
    pub fn into_inner(self) -> S {
        self.source
    }
}

impl<S: MediaSource> ReadAt for SeekableReadAt<S> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, mut buf: &mut [u8]) -> IoResult<()> {
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|&n| n <= self.len)
            .ok_or_else(eof_error)?;
        if buf.is_empty() {
            return Ok(());
        }
        // An error may leave the underlying cursor anywhere, including after a partial read.
        if self.position.take() != Some(offset)
            && self.source.seek_stream(SeekFrom::Start(offset))? != offset
        {
            return Err(message_error("source did not seek to requested offset"));
        }
        while !buf.is_empty() {
            match self.source.read(buf) {
                Ok(0) => return Err(eof_error()),
                Ok(n) => {
                    buf = buf.get_mut(n..).ok_or_else(|| message_error("invalid read length"))?
                }
                Err(e) if is_interrupted(&e) => continue,
                Err(e) => return Err(e),
            }
        }
        self.position = Some(end);
        Ok(())
    }
}

/// Skip consecutive leading ID3v2 tags and return the offset of the first media byte.
/// Only fixed-size headers are read, including when artwork spans many megabytes.
pub fn skip_id3v2(source: &mut impl ReadAt) -> crate::errors::Result<u64> {
    use crate::errors::decode_error;
    let end = source.len();
    let mut start = 0;
    while end - start >= 10 {
        let mut id3 = [0; 10];
        source.read_exact_at(start, &mut id3)?;
        if &id3[..3] != b"ID3" {
            break;
        }
        if !(2..=4).contains(&id3[3]) || id3[4] == 0xff || id3[6..].iter().any(|b| b & 0x80 != 0) {
            return decode_error("invalid ID3v2 header");
        }
        let size = id3[6..].iter().fold(0u64, |n, &b| (n << 7) | u64::from(b));
        let footer = if id3[3] == 4 && id3[5] & 0x10 != 0 { 10 } else { 0 };
        let skip = 10 + size + footer;
        if skip > end - start {
            return decode_error("truncated ID3v2 tag");
        }
        start += skip;
    }
    Ok(start)
}

#[cfg(all(test, not(feature = "std")))]
mod tests {
    use super::*;

    struct ShortReads {
        position: usize,
        seeks: usize,
        fail_once: bool,
    }

    impl MediaSource for ShortReads {
        fn byte_len(&self) -> Option<u64> {
            None
        }

        fn is_seekable(&self) -> bool {
            true
        }

        fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
            if self.position == 2 && core::mem::take(&mut self.fail_once) {
                return Err(message_error("test read failure"));
            }
            buf[0] = b"abcd"[self.position];
            self.position += 1;
            Ok(1)
        }

        fn seek(&mut self, pos: SeekFrom) -> IoResult<u64> {
            self.position = match pos {
                SeekFrom::End(0) => 4,
                SeekFrom::Start(pos) if pos <= 4 => pos as usize,
                _ => return Err(eof_error()),
            };
            self.seeks += 1;
            Ok(self.position as u64)
        }
    }

    #[test]
    fn seek_and_retry_after_partial_read() -> IoResult<()> {
        let mut file = SeekableReadAt::new(ShortReads { position: 0, seeks: 0, fail_once: true })?;
        let mut buf = [0; 3];
        assert_eq!(file.len(), 4);
        assert!(file.read_exact_at(0, &mut buf).is_err());
        file.read_exact_at(0, &mut buf)?;
        assert_eq!(buf, *b"abc");
        file.read_exact_at(3, &mut buf[..1])?;
        assert_eq!(buf[0], b'd');
        assert!(file.read_exact_at(u64::MAX, &mut buf).is_err());
        // One seek discovers the length. Initial read and retry each seek to the beginning.
        assert_eq!(file.into_inner().seeks, 3);
        Ok(())
    }
}
