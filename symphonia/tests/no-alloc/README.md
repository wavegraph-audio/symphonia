# Freestanding decoder test

The `dj` feature exercises all WaveGraph DJ file types through the public Symphonia facade.
The host executable and the freestanding entry point run the same file-to-PCM checks.
The bare-metal target has a panic handler and uses caller-owned storage for every stream.

```sh
cargo run --release --features dj --manifest-path symphonia/tests/no-alloc/Cargo.toml
cargo test --manifest-path symphonia/tests/no-alloc/Cargo.toml --lib
```

The CI link builds the target sysroot with just `core` and `compiler_builtins`.
The test keeps the workspace for each codec and all the reference recordings in one image.
An application can select individual features and size its buffers for its tracks.

The stereo MP3 fixture contains eight locally generated 128 kb/s MPEG-1 Layer III
frames at 44.1 kHz. Its expected PCM16 checksum comes from decoding the same bytes
with the original Symphonia decoder. The tagged mono fixture contains 3,001 samples
of a 613 Hz sine at 22.05 kHz, encoded with FFmpeg's libmp3lame VBR encoder and a
Xing/LAME header. The other fixtures live with their respective codec or container tests.
