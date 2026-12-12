# Symphonia OGG Demuxer

[<img alt="Docs.rs" src="https://img.shields.io/badge/docs.rs-symphonia_format_ogg-brightgreen?style=for-the-badge" height="22"/>](https://docs.rs/wavegraph-symphonia-format-ogg)

OGG demuxer for Project Symphonia.

> [!NOTE]
> This crate is part of Symphonia. Please use the [`wavegraph-symphonia`](https://crates.io/crates/wavegraph-symphonia) crate instead of this one directly.

## Reading without an allocator

`OggPacketReader` reads the first logical stream from a `ReadAt` source such
as an SD card file. It verifies page CRCs and assembles packets across page
boundaries into a caller-provided buffer. Use `skip_packet` for a Vorbis
comment header whose metadata is unnecessary for playback.

After the identification, comment, and setup packets, construct a timing
cursor with `reader.vorbis_pcm_cursor(|byte| decoder.block_size(byte))`.
For each audio packet, feed the valid range returned by the gapless decoder
to `cursor.trim(&packet, range)`. This accounts for the initial granule
position and padding on the final page.

## License

Symphonia is provided under the MPL v2.0 license. Please refer to the LICENSE file for more details.

## Contributing

Symphonia is a free and open-source project that welcomes contributions! To get started, please read our [Contribution Guidelines](https://github.com/pdeljanov/Symphonia/blob/main/CONTRIBUTING.md).
