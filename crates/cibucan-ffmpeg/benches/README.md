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
device `d3d11va` with `h264_mf`. 26 December 2026, with several other builds running on the machine throughout: the
`ffmpeg` control itself ran 720p still at 114 fps here and at 472 in a quieter run the same day. A check on this
machine, not a claim.

| input | way | fps | vs ffmpeg | CPU s | peak MB | out KiB | p50/p99 µs |
|---|---|---:|---:|---:|---:|---:|---|
| 720p still → H.264 2500k | cibucan | 180 | +57.2% | 0.59 | 45 | 379 | split 1/27, decode 0/863, encode 0/8512, join 0/69 |
| 720p still → H.264 2500k | worker | 120 | +4.8% | 0.27 | 90 | 379 |  |
| 720p still → H.264 2500k | ffmpeg | 114 |  | 0.33 | 91 | 360 |  |
| 720p still copy | cibucan | 3914 | +471.4% | 0.02 | 7 | 346 | split 1/20, join 1/13 |
| 720p still copy | worker | 1289 | +88.2% | 0.03 | 17 | 346 |  |
| 720p still copy | ffmpeg | 685 |  | 0.05 | 24 | 327 |  |
| 720p busy → H.264 2500k | cibucan | 35 | +10.0% | 5.55 | 62 | 56616 | split 77/263089, decode 0/3731, encode 0/32123, join 0/182 |
| 720p busy → H.264 2500k | worker | 38 | +16.5% | 4.12 | 116 | 56616 |  |
| 720p busy → H.264 2500k | ffmpeg | 32 |  | 3.78 | 116 | 56597 |  |
| 720p busy copy | cibucan | 773 | +56.9% | 0.28 | 15 | 57286 | split 79/1174, join 7/238 |
| 720p busy copy | worker | 778 | +57.9% | 0.16 | 41 | 57286 |  |
| 720p busy copy | ffmpeg | 493 |  | 0.14 | 37 | 57267 |  |
| 1080p still → H.264 5000k | cibucan | 166 | +8.4% | 1.22 | 131 | 577 | split 2/41, decode 0/1150, encode 1/14184, join 0/63 |
| 1080p still → H.264 5000k | worker | 135 | -11.7% | 0.88 | 154 | 577 |  |
| 1080p still → H.264 5000k | ffmpeg | 153 |  | 0.83 | 154 | 558 |  |
| 1080p still copy | cibucan | 4447 | +301.0% | 0.11 | 1 | 507 | split 1/15, join 1/15 |
| 1080p still copy | worker | 2294 | +106.8% | 0.01 | 22 | 507 |  |
| 1080p still copy | ffmpeg | 1109 |  | 0.05 | 22 | 488 |  |
| 1080p still → h264_mf on d3d11va | cibucan | 230 | +167.5% | 0.48 | 165 | 273 | split 1/31, decode 0/1186, encode 0/10668, join 0/31 |
| 1080p still → h264_mf on d3d11va | worker | 178 | +106.7% | 0.23 | 310 | 273 |  |
| 1080p still → h264_mf on d3d11va | ffmpeg | 86 |  | 0.22 | 282 | 254 |  |
| 1080p still: 1 decode → 3 encodes | cibucan, shared | 155 | +124.8% | 2.23 | 307 | 1229 | encode 0/13283, join 2/52 |
| 1080p still: 1 decode → 3 encodes | cibucan, 3 runs | 125 | +80.8% | 2.97 | 400 | 1229 |  |
| 1080p still: 1 decode → 3 encodes | ffmpeg, 3 runs | 69 |  | 2.31 | 463 | 1228 |  |
| 1080p busy → H.264 5000k | cibucan | 15 | -2.1% | 11.42 | 123 | 127140 | split 152/337217, decode 0/1422, encode 0/75011, join 1/448 |
| 1080p busy → H.264 5000k | worker | 16 | +7.2% | 9.41 | 189 | 127140 |  |
| 1080p busy → H.264 5000k | ffmpeg | 15 |  | 9.73 | 196 | 127121 |  |
| 1080p busy copy | cibucan | 536 | +98.0% | 0.44 | 34 | 128709 | split 263/1297, join 10/411 |
| 1080p busy copy | worker | 448 | +65.7% | 0.34 | 52 | 128709 |  |
| 1080p busy copy | ffmpeg | 271 |  | 0.31 | 50 | 128689 |  |
| 2160p still → H.264 15000k | cibucan | 34 | +2.4% | 1.91 | 457 | 796 | split 0/8, decode 1/4544, encode 1/46582, join 0/67 |
| 2160p still → H.264 15000k | worker | 32 | -2.9% | 1.33 | 501 | 796 |  |
| 2160p still → H.264 15000k | ffmpeg | 33 |  | 1.36 | 492 | 791 |  |
| 2160p still copy | cibucan | 405 | +116.5% | 0.09 | 23 | 644 | split 0/24, join 0/24 |
| 2160p still copy | worker | 222 | +18.5% | 0.09 | 60 | 644 |  |
| 2160p still copy | ffmpeg | 187 |  | 0.11 | 60 | 639 |  |
| 2160p busy → H.264 15000k | cibucan | 4 | -1.0% | 16.00 | 425 | 171709 | split 524/544734, decode 0/35, encode 0/215880, join 3/3819 |
| 2160p busy → H.264 15000k | worker | 4 | -0.9% | 12.00 | 574 | 171709 |  |
| 2160p busy → H.264 15000k | ffmpeg | 4 |  | 12.42 | 634 | 167991 |  |
| 2160p busy copy | cibucan | 185 | +104.0% | 0.42 | 56 | 174843 | split 902/2929, join 14/1981 |
| 2160p busy copy | worker | 174 | +91.8% | 0.34 | 78 | 174843 |  |
| 2160p busy copy | ffmpeg | 91 |  | 0.34 | 75 | 174837 |  |

## Reading it

- In wall time the steps are within 5% of `ffmpeg` or faster in 25 of the 27 comparisons. The two outside are the
  worker on 1080p still (−11.7%; −7.2% in an earlier run, +4.8% at 720p in this one): a run of under a second, where
  starting the worker and loading the libraries counts, and the spread between runs of the control on this busy
  machine is itself more than 5%.
- Copying is from half again to five times as fast as `ffmpeg -c copy`; the decode on the device with the
  system's encoder is faster than `ffmpeg` with the same decoder, encoder and options
  (`-hwaccel d3d11va -hwaccel_output_format d3d11`, `h264_mf`, `pc_vbr`, `hw_encoding`).
- On busy inputs the steps in this process were counted 17 to 47% more processor time than `ffmpeg`; the worker,
  the same steps in another process, was not. The difference was the bench's: in this process it counted its own
  watcher of memory, which looked every 20 ms, and on Windows each look lists every process (17 ms of processor
  time a look here, 1.7 s in 4 s watched alone). The watcher now looks every 250 ms in this process, and what its
  looks cost, measured just before, is taken off; the table above was made before that. Nothing spins in the steps:
  a runner with nothing moved waits on its waker, and the split's p99 (a third of a second on 1080p busy) is a call
  that waited, not one that worked.
- One decode shared by three encodes is a quarter faster than three whole runs, and uses a quarter less processor.

### The device on busy pictures

The 1080p busy input is not run on the device. Its pictures, about a megabyte each, are more than this machine's
D3D11 decoder takes in one buffer: FFmpeg's DXVA code says "Failed to build bitstream", then "hardware accelerator
failed to decode picture", and `ffmpeg -hwaccel d3d11va` ends with "Operation not permitted". The steps' decoder
leaves the device and goes on in memory (`tests/inputs.rs`, `pictures_too_large_for_the_device_go_on_in_memory`).
The device's H.264 encoder (`h264_mf` with `hw_encoding`) then stops answering on the same pictures: `ffmpeg` given
40 of them as raw NV12, with no decoder at all, waits without end, and so does a chain. That is the driver's and
FFmpeg's, not the steps'; a chain that must not wait on it runs in the worker, which a host can end.
