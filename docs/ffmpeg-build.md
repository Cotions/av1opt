# A faster FFmpeg build

`scripts/build-ffmpeg.sh` builds an `ffmpeg` and `ffprobe` from the same sources as the BtbN
static build of 2026-11-01 (FFmpeg 836436cfb9 with SVT-AV1 v4.2.0-210-gf2c3fb786 and libvmaf
f712fa7), with only what av1opt needs and with the encoder compiled for speed. It is optional:
the downloaded BtbN build stays the default and the reference, and av1opt works with either.

## What it gains

The BtbN build compiles SVT-AV1 with stack clash protection on every function and with
link-time optimisation switched off. The protection alone costs the encoder 6-9% of its
processor time; built without it and with link-time optimisation, the encoder took 8-11% less
on the stretches measured.

Whole runs of `av1opt encode`, two with each build on each of six test videos:

- the same output files and the same reports, to the last digit, 24 runs of 24;
- encoder processor time 7-13% less; all processes of a run together 5-11% less;
- wall time 4-11% less.

On a 15-minute 1080p source the file was the same and the run took 4% less wall time (52 s of
22 minutes): a quarter of such a run is the whole-video check, scoring and cutting, which do not
gain. libvmaf compiled the same way scores no faster, so the check takes what it took. On 4K
the gain was smaller and was only measured on short stretches.

## What it costs

- Linux on x86-64 with gcc, g++, make, cmake, git, curl, python3 and pkg-config (on Ubuntu:
  `build-essential cmake git curl python3 pkg-config`). No root: nasm, meson and ninja are
  downloaded into the build folder and checked by their hashes, and the sources are checked out
  at pinned commits.
- About 6 minutes on six cores, and about 2 GB in the build folder while it builds. The two
  programs take 90 MB.
- Upkeep: the pins in the script are those of one BtbN build. When you move to a newer FFmpeg,
  the pins have to be moved by hand to that build's commits and the comparison below run again;
  until then the two builds are different encoders and no longer write the same files.
- It has no libaom, so the hidden `--encoder aom` does not work with it.

## Use

```
scripts/build-ffmpeg.sh                   # into ~/.local/opt/av1opt-ffmpeg
scripts/build-ffmpeg.sh /some/folder      # or into a folder of your choice
```

It ends by printing the two lines that point av1opt at the programs:

```
export AV1OPT_FFMPEG=~/.local/opt/av1opt-ffmpeg/bin/ffmpeg
export AV1OPT_FFPROBE=~/.local/opt/av1opt-ffmpeg/bin/ffprobe
```

`J=4 scripts/build-ffmpeg.sh` uses four jobs instead of all processors. `--fetch` only
downloads the tools and sources, for a build later without a network. Run again, it builds
only what is missing; the logs are in `work/logs` in the folder.

To see whether the new build writes the same files as the one you used before:

```
scripts/compare-ffmpeg.sh /path/to/old/ffmpeg ~/.local/opt/av1opt-ffmpeg/bin/ffmpeg
```

Both encode a generated six-second clip with av1opt's SVT-AV1 settings and score it with
libvmaf; it says `SAME` when the streams and the per-frame scores are the same bytes. Against
the BtbN build named above they should be. If they differ the build still works with av1opt;
its files are then only not proven to be the ones the other build would write. A difference
that does not come back when both are run again points at the machine, not at the programs.

## Undo

Unset `AV1OPT_FFMPEG` and `AV1OPT_FFPROBE` (or point them back at the old build) and remove the
folder. `work/` in it holds only the sources and the build, and can be removed once the
programs are built.
