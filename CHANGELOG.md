# Changelog

## 0.6.0 (2026-12-12)

Initial WaveGraph release based on the Symphonia 0.6 series. The package is
`wavegraph-symphonia`, and its Rust import path is `symphonia`. The MSRV is 1.85.

- Build with `std`, with `alloc` on `no_std` targets, or with caller-owned
  storage and no allocator.
- Select `dj` to decode MP3, PCM in WAVE and AIFF/AIFF-C, native FLAC, AAC-LC
  in ADTS or M4A, ALAC in M4A, and Ogg Vorbis. Each format and codec can also
  be selected individually.
- Read from a file or flash with `ReadAt` and decode into caller-owned PCM
  planes with `AudioFrameDecoder`. The PCM and unfragmented M4A readers can
  seek to a sample frame. The other embedded readers support sequential playback.
