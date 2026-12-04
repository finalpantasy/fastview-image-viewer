# Benchmark

`pwsh bench\run.ps1` writes a markdown table to `bench\results\`.

Method: `fvbench run` launches each viewer on a test image that has a solid magenta block in the
middle, and polls the screen until that block appears in the new window. The clock starts at process
launch, so it includes process start, window creation, decode and the first present, identically for
every viewer. Rounds alternate viewers; round 0 is discarded. Memory is the process tree's working
set and private bytes 2.5 s after the image appears. Each image sits alone in its folder so nobody
benefits from prefetching. Only processes the benchmark started are closed, by PID.

Test images (regenerate with ffmpeg; `fvbench heic` makes the HEIC with the Windows codec):
4K JPEG and WebP, 8K PNG, 800x600 animated GIF, 4K HEIC, all with the magenta block.
