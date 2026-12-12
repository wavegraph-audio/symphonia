These short AAC-LC test streams contain generated sine waves. The stereo file uses
440 Hz on the left and 997 Hz on the right. The mono file uses 270 Hz.

```sh
ffmpeg -f lavfi -i 'aevalsrc=0.125*sin(2*PI*440*t)|0.25*sin(2*PI*997*t):d=0.1:s=44100' -c:a aac -b:a 128k -flags:a +bitexact -map_metadata -1 -f adts stereo.aac
ffmpeg -f lavfi -i 'aevalsrc=0.25*sin(2*PI*270*t):d=0.08:s=48000' -c:a aac -b:a 64k -flags:a +bitexact -map_metadata -1 -f adts mono.aac
```

The reference samples and channel energies in `frame_decoder.rs` come from decoding
these files with FFmpeg's AAC decoder to interleaved `pcm_f32le`. They include the
AAC encoder delay and padding in the ADTS packets.
