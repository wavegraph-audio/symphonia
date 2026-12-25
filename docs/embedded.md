# Embedded audio decoding

Disable Cargo's default features and select the file types your application opens.
An MP3 player can select just `mp3`.

```toml
[dependencies.symphonia]
package = "wavegraph-symphonia"
version = "0.6"
default-features = false
features = ["mp3"]
```

The `dj` feature selects every file type in the table. These readers and decoders can
link in a freestanding executable without a global allocator. The package also supports
`alloc` for owned packets, metadata, probing, and the codec registry. The default `std`
feature enables `alloc`. Cargo combines features across dependents, so check the final
binary's target dependency graph when building firmware.

| Audio file | Cargo features | Reader | Decoder |
| --- | --- | --- | --- |
| MP3, including LAME-encoded files | `mp3` | `MpaPacketReader` | `MpaFrameDecoder` or `Mp3FrameDecoder` |
| PCM WAVE | `wav,pcm` | `PcmFileReader` | `PcmFrameDecoder` |
| PCM AIFF and AIFF-C | `aiff,pcm` | `PcmFileReader` | `PcmFrameDecoder` |
| Native FLAC | `flac` | `FlacPacketReader` | `FlacFrameDecoder` |
| AAC-LC in ADTS | `aac` | `AdtsFrameReader` | `AacFrameDecoder` |
| AAC-LC in M4A/MP4 | `isomp4,aac` | `M4aReader` | `AacFrameDecoder` |
| Apple Lossless in M4A/MP4 | `isomp4,alac` | `M4aReader` | `AlacFrameDecoder` |
| Vorbis I in Ogg | `ogg,vorbis` | `OggPacketReader` | `VorbisFrameDecoder` |

All these readers take a finite source implementing `symphonia::core::io::ReadAt`.
Wrap a seekable file in `SeekableReadAt`, implement the two operations directly over SD,
or pass a byte slice backed by flash. `SeekableReadAt` can also use Symphonia's
`EmbeddedIoSource` adapter for an `embedded_io::Read + embedded_io::Seek` file. A reader
requests absolute offsets and fills caller-provided slices. MP4 sample tables stay in the
file and an Ogg packet can span pages. The application chooses how much data to cache.

## From a packet to a render block

The following example reads MP3 audio into caller-owned left and right planes. The decoder
keeps the Layer III reservoir between packets. Each call returns the samples to play
after applying encoder delay and padding.

```rust
use symphonia::core::errors::Result;
use symphonia::core::io::ReadAt;
use symphonia::default::codecs::MpaFrameDecoder;
use symphonia::default::formats::MpaPacketReader;

fn play(
    file: impl ReadAt,
    decoder: &mut MpaFrameDecoder,
    packet_buf: &mut [u8],
    pcm: &mut [[f32; 1152]; 2],
    mut write: impl FnMut(&[f32], Option<&[f32]>),
) -> Result<()> {
    let mut reader = MpaPacketReader::try_new(file, packet_buf)?;
    let stereo = reader.spec().channels().count() == 2;
    while let Some(packet) = reader.next_packet(packet_buf)? {
        let valid = decoder.decode_into(&packet, pcm)?;
        let right = stereo.then(|| &pcm[1][valid.clone()]);
        write(&pcm[0][valid], right);
    }
    Ok(())
}
```

Use a freshly initialized decoder for each stream. An MP3 firmware can use
`MpaFrameDecoder::mp3(AudioDecoderOptions::DEFAULT)` as a static initializer and
`MpaFrameInfo::MAX_FRAME_LEN` to size the packet buffer. For a 128-frame DMA buffer,
keep a cursor into the decoded planes and consume the rest across subsequent callbacks.
The PCM and M4A readers support seeking to a sample frame. The MP3, native FLAC,
ADTS, and Ogg readers support sequential playback. Indexed cues for these formats need
additional work, including restoring the MP3 bit reservoir or Vorbis overlap state
when starting midstream.

On the 32-bit FM-1 target, `MpaFrameDecoder` with just the `mp3` feature occupies
24,104 bytes. Two 1,152-frame `f32` output planes use 9,216 bytes, and a packet buffer
sized for the largest supported MPEG frame uses 2,881 bytes. Together these use 36,201
bytes before the file reader, stack, and DMA buffers. The decoder and planes can live
in static storage.

## Sharing MP3 scratch between streams

For two decks, keep one `symphonia::default::codecs::Mp3FrameDecoder` per stream. Each
keeps its own bit reservoir, hybrid overlap, and synthesis history. The spectral
workspace can be reused immediately after decoding a packet. An MPEG-1 packet contains
two granules of up to two channels with 576 spectral lines each, so
`Mp3FrameDecoder::SCRATCH_LEN` is 2 x 2 x 576 = 2,304 floats, or 9,216 bytes.

Initialize each decoder with `Mp3FrameDecoder::new(AudioDecoderOptions::DEFAULT)`.
Replace the decode call above with
`decoder.decode_with_scratch(&packet, pcm, scratch)?`, where `scratch` is a mutable
slice of at least that many `f32` values. Its contents can change between calls.
Only one decoder can borrow a given workspace at a time.

On the FM-1, each decoder now occupies 14,888 bytes. Two decoders sharing a dedicated
workspace save 9 KiB in total. If the player already has two 4,608-sample planes for FLAC,
the first 1,152 slots of each can hold MP3 output and the remaining 3,456 slots of the
left plane can supply scratch. This saves 18 KiB across both decks. Consume or copy the
PCM before lending those planes to another decoder.

## Adapting a codec

Implement `AudioFrameDecoder` for the stream state. It takes a borrowed `PacketRef`,
writes the codec's native sample type through `PlanarAudioOutput`, and returns the
same valid range for each plane. Validate output capacity before mutating the decode
history, so callers can retry an undersized destination. An associated sample type lets
lossless decoders keep integer precision. New containers can implement `PacketReader`
where their audio packets already have timestamps and trim counts.

Place fixed lookup data in read-only storage. For configuration-dependent memory,
accept caller-owned slices and report a size or an explicit limit error. Vorbis uses
this model for setup codebooks and transform scratch. `VorbisBufferSizes::parse` measures the
work buffers from the identification packet, and `VorbisBook::storage_requirements` returns
the descriptor and tree node counts for the setup packet. The setup packet must stay
available while the decoder borrows it. AAC-LC and the Vorbis frame decoder support
mono and stereo. The M4A reader handles unfragmented files and reads the track's
actual configuration to distinguish AAC-LC from ALAC.

The [freestanding test](../symphonia/tests/no-alloc/) exercises file readers and
decoders through the facade. Codec tests also check native PCM against generated
source samples or an independent decoder.
