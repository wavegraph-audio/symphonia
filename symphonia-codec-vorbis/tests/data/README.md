The fixtures contain synthetic tones encoded with FFmpeg's libvorbis encoder.
The stereo recording is 44.1 kHz. The mono recording is a 22.05 kHz gated
chirp with short blocks and audio spread over several Ogg pages.

```sh
ffmpeg -f lavfi -i 'aevalsrc=0.2*sin(2*PI*523*t)|0.15*cos(2*PI*997*t):s=44100:d=0.3' -map_metadata -1 -c:a libvorbis -q:a 4 -fflags +bitexact -flags:a +bitexact stereo.ogg
ffmpeg -f lavfi -i 'aevalsrc=0.18*sin(2*PI*(330+t*515)*t)*lt(mod(t\,0.065)\,0.048):s=22050:d=0.4' -map_metadata -1 -c:a libvorbis -q:a 3 -page_duration 80000 -fflags +bitexact -flags:a +bitexact mono.ogg
```

The test compares every 197th frame with Xiph's libvorbisfile
`ov_read_float` output, rounded to signed 16-bit PCM. It also checks the
full frame count, including the final page's granule trim.
