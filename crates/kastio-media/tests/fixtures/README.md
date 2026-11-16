<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->
# Test fixtures

Generated with ffmpeg from its built-in test sources; they contain no third-party content.

- `clip.h264`: 1 s of `testsrc` at 160x90, 30 fps, H.264 High, no B-frames, keyframe every 15 frames, parameter sets repeated before each keyframe (Annex B).
- `clip.aac`: 1 s of a 440 Hz sine, 48 kHz stereo, AAC-LC in ADTS.

```
ffmpeg -f lavfi -i testsrc=size=160x90:rate=30 -t 1 -c:v libx264 -profile:v high -pix_fmt yuv420p -bf 0 -g 15 -x264-params repeat-headers=1:aud=0 -f h264 clip.h264
ffmpeg -f lavfi -i sine=frequency=440:sample_rate=48000 -ac 2 -t 1 -c:a aac -b:a 64k -f adts clip.aac
```
