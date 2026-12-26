# speed

How fast a chain of the engine's steps runs, against the `ffmpeg` program with the same codecs and device.

```bash
CIBUCAN_BENCH_FFMPEG=/path/to/ffmpeg cargo bench -p cibucan-ffmpeg --bench speed
```

## What is measured

- Inputs made by the bench with the build's own encoder: a transport stream of H.264 and AAC, 120 pictures at 30 a
  second (40 at 4K), 720p, 1080p and 4K. Still is a gradient that moves; busy is new noise in every picture, about a
  megabyte a 1080p picture, which no rate holds down.
- Each input converted H.264 to H.264 at a rate (`bit_rate` held at most) and copied without encoding, through the
  steps in this process (`cibucan`), through the worker program, and by `ffmpeg` between pipes, sound copied. The
  1080p still input also decoded on the device that proved itself and encoded by the encoder that takes its surfaces.
  Then one decode handed to three encodes by shares, against three whole runs, and against three `ffmpeg` at once.
- Each way is run three times and the run of median time kept: fps is pictures over its wall time, "vs ffmpeg" how much
  faster than the control (positive is faster). CPU is the processor time of the process doing the work (the bench's
  own for `cibucan`, the worker's or `ffmpeg`'s otherwise); peak MB its largest memory.
- p50/p99 are each part's calls, timed alone, in microseconds: split, decode, copy, filter and encode as the chain
  has them.

## Results

Snapdragon X2 Elite (12 cores), 63 GB, Windows 11 Pro on ARM64, FFmpeg 8.1 (LGPL, shared), encoder `libopenh264`,
device `d3d11va` with `h264_mf`. 26 December 2026, the second of two runs, with other builds running on the machine
during both: the `ffmpeg` control itself ran 720p still at 144 fps in the first and at several hundred in this one. A
check on this machine, not a claim.

| input | way | fps | vs ffmpeg | CPU s | peak MB | out KiB | p50/p99 µs |
|---|---|---:|---:|---:|---:|---:|---|
| 720p still → H.264 2500k | cibucan | 697 | +76.3% | 0.19 | 18 | 379 | split 2/24, decode 0/369, encode 0/3022, join 0/20 |
| 720p still → H.264 2500k | worker | 648 | +63.8% | 0.25 | 90 | 379 |  |
| 720p still → H.264 2500k | ffmpeg | 395 |  | 0.30 | 91 | 360 |  |
| 720p still copy | cibucan | 5099 | +155.1% | 0.05 | 3 | 346 | split 2/31, join 0/18 |
| 720p still copy | worker | 3602 | +80.3% | 0.01 | 25 | 346 |  |
| 720p still copy | ffmpeg | 1998 |  | 0.05 | 21 | 327 |  |
| 720p busy → H.264 2500k | cibucan | 48 | -16.6% | 3.55 | 65 | 56616 | split 74/203477, decode 0/536, encode 0/24873, join 0/169 |
| 720p busy → H.264 2500k | worker | 47 | -16.7% | 3.41 | 117 | 56616 |  |
| 720p busy → H.264 2500k | ffmpeg | 57 |  | 3.11 | 115 | 56597 |  |
| 720p busy copy | cibucan | 1110 | +107.4% | 0.13 | 12 | 57286 | split 70/439, join 6/215 |
| 720p busy copy | worker | 1080 | +101.7% | 0.17 | 40 | 57286 |  |
| 720p busy copy | ffmpeg | 535 |  | 0.22 | 40 | 57267 |  |
| 1080p still → H.264 5000k | cibucan | 300 | +38.8% | 0.62 | 133 | 577 | split 1/34, decode 0/453, encode 0/8070, join 0/31 |
| 1080p still → H.264 5000k | worker | 273 | +26.4% | 0.47 | 155 | 577 |  |
| 1080p still → H.264 5000k | ffmpeg | 216 |  | 0.72 | 154 | 558 |  |
| 1080p still copy | cibucan | 7562 | +590.6% | 0.01 | 10 | 507 | split 1/17, join 0/14 |
| 1080p still copy | worker | 2942 | +168.6% | 0.01 | 21 | 507 |  |
| 1080p still copy | ffmpeg | 1095 |  | 0.01 | 32 | 488 |  |
| 1080p still → h264_mf on d3d11va | cibucan | 309 | +50.6% | 0.05 | 54 | 273 | split 1/49, decode 0/868, encode 0/10540, join 0/28 |
| 1080p still → h264_mf on d3d11va | worker | 181 | -11.8% | 0.14 | 313 | 273 |  |
| 1080p still → h264_mf on d3d11va | ffmpeg | 205 |  | 0.22 | 272 | 254 |  |
| 1080p still: 1 decode → 3 encodes | cibucan, shared | 186 | +28.1% | 1.76 | 302 | 1229 | encode 0/10832, join 2/50 |
| 1080p still: 1 decode → 3 encodes | cibucan, 3 runs | 195 | +33.9% | 2.56 | 304 | 1229 |  |
| 1080p still: 1 decode → 3 encodes | ffmpeg, 3 runs | 146 |  | 2.42 | 463 | 1228 |  |
| 1080p busy → H.264 5000k | cibucan | 24 | +41.5% | 7.34 | 141 | 127140 | split 151/208682, decode 0/488, encode 0/43527, join 1/364 |
| 1080p busy → H.264 5000k | worker | 22 | +35.1% | 7.69 | 192 | 127140 |  |
| 1080p busy → H.264 5000k | ffmpeg | 17 |  | 7.09 | 195 | 127121 |  |
| 1080p busy copy | cibucan | 554 | +44.3% | 0.26 | 21 | 128709 | split 320/2227, join 11/377 |
| 1080p busy copy | worker | 474 | +23.5% | 0.33 | 53 | 128709 |  |
| 1080p busy copy | ffmpeg | 384 |  | 0.27 | 50 | 128689 |  |
| 2160p still → H.264 15000k | cibucan | 47 | +5.1% | 1.07 | 479 | 796 | split 0/7, decode 1/1659, encode 1/28480, join 0/75 |
| 2160p still → H.264 15000k | worker | 46 | +3.2% | 1.03 | 501 | 796 |  |
| 2160p still → H.264 15000k | ffmpeg | 44 |  | 0.95 | 492 | 791 |  |
| 2160p still copy | cibucan | 564 | +96.9% | 0.10 | 21 | 644 | split 0/10, join 2/36 |
| 2160p still copy | worker | 380 | +32.7% | 0.11 | 60 | 644 |  |
| 2160p still copy | ffmpeg | 287 |  | 0.09 | 60 | 639 |  |
| 2160p busy → H.264 15000k | cibucan | 4 | -7.2% | 11.67 | 438 | 171709 | split 839/499564, decode 0/34, encode 0/208865, join 2/1868 |
| 2160p busy → H.264 15000k | worker | 3 | -37.3% | 12.78 | 555 | 171709 |  |
| 2160p busy → H.264 15000k | ffmpeg | 5 |  | 10.16 | 629 | 167991 |  |
| 2160p busy copy | cibucan | 100 | +143.4% | 0.29 | 55 | 174843 | split 1385/7065, join 17/1643 |
| 2160p busy copy | worker | 75 | +83.1% | 0.36 | 78 | 174843 |  |
| 2160p busy copy | ffmpeg | 41 |  | 0.44 | 75 | 174837 |  |

## Reading it

- In wall time the steps are within 5% of `ffmpeg` or faster in 22 of the 27 comparisons, and were in 22 in the run
  before. Busy 720p is slower in the worker in both (−16.7% and −17.8%), and in this process in one (−16.6% and
  −2.5%); busy 4K in this process is slower in both (−7.2% and −8.2%), at 4 pictures a second. The others outside
  are not repeated: the worker with the device (−11.8%, then +15.6% in the other run) and on busy 4K (−37.3%, +8.3%)
  here, and in the run before on a busy 1080p copy (−76.1%, +23.5% here), still 4K and busy 1080p.
- Copying is from a quarter faster to seven times as fast as `ffmpeg -c copy`; the decode on the device with the
  system's encoder is faster than `ffmpeg` with the same decoder, encoder and options
  (`-hwaccel d3d11va -hwaccel_output_format d3d11`, `h264_mf`, `pc_vbr`, `hw_encoding`).
- The bench's own watcher of memory looks every 250 ms in this process, since on Windows each look lists every
  process (17 ms of processor time here), and what its looks cost, measured just before, is taken off. Nothing spins
  in the steps: a runner with nothing moved waits on its waker, and the split's p99 is a call that waited, not one
  that worked.
- One decode shared by three encodes uses a third less processor time than three whole runs; in wall time the two are
  alike here (186 and 195 fps).

### The device on busy pictures

The 1080p busy input is not run on the device. Its pictures, about a megabyte each, are more than this machine's
D3D11 decoder takes in one buffer: FFmpeg's DXVA code says "Failed to build bitstream", then "hardware accelerator
failed to decode picture", and `ffmpeg -hwaccel d3d11va` ends with "Operation not permitted". The steps' decoder
leaves the device and goes on in memory (`tests/inputs.rs`, `pictures_too_large_for_the_device_go_on_in_memory`).
The device's H.264 encoder (`h264_mf` with `hw_encoding`) then stops answering on the same pictures: `ffmpeg` given
40 of them as raw NV12, with no decoder at all, waits without end, and so does a chain. That is the driver's and
FFmpeg's, not the steps'; a chain that must not wait on it runs in the worker, which a host can end.
