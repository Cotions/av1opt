#!/bin/bash
# compare-ffmpeg.sh REFERENCE CANDIDATE: do two ffmpeg programs write the same AV1 stream and
# the same VMAF scores for the same frames? Each encodes a generated clip (six seconds of 720p,
# half test pattern, half fractal) with av1opt's SVT-AV1 settings (preset 5, 10 bit, tune=0,
# keyint=10s, enable-qm=1, CRF 36) and scores its stream against the clip the way av1opt does.
# Takes a minute or two. Exit status 0 when both are the same, 1 when they differ, 2 on an error.
#
#   scripts/compare-ffmpeg.sh "$AV1OPT_FFMPEG" ~/.local/opt/av1opt-ffmpeg/bin/ffmpeg
#
# A candidate that differs still works with av1opt; it is then only not proven to give the
# files the reference gives. When they differ, the files are kept and their folder is named.
set -uo pipefail

fail() { echo "compare-ffmpeg: $*" >&2; exit 2; }
[ $# = 2 ] || fail "usage: compare-ffmpeg.sh REFERENCE-FFMPEG CANDIDATE-FFMPEG"
for ff in "$1" "$2"; do
    command -v "$ff" > /dev/null || fail "$ff is not a program"
done
REF=$(command -v "$1"); CAND=$(command -v "$2")
T=$(mktemp -d "${TMPDIR:-/tmp}/compare-ffmpeg.XXXXXX") || fail "cannot make a scratch folder"
cd "$T" || fail "cannot enter $T"

svt_of() { # the version the SVT-AV1 in an ffmpeg calls itself
    "$1" -hide_banner -nostdin -f lavfi -i color=black:s=64x64:r=1 -frames:v 1 -c:v libsvtav1 -preset 13 -f null - 2>&1 \
        | grep -o 'SVT-AV1 Encoder Lib [^ ]*' | head -1
}
for ff in "$REF" "$CAND"; do
    echo "$ff: $("$ff" -hide_banner -version | head -1 | cut -d' ' -f1-3), $(svt_of "$ff")"
done

"$REF" -hide_banner -nostdin -v error -y \
    -f lavfi -i testsrc2=s=1280x720:r=24:d=3 -f lavfi -i mandelbrot=s=1280x720:r=24 \
    -filter_complex "[0:v]format=yuv420p[a];[1:v]trim=duration=3,format=yuv420p[b];[a][b]concat=n=2:v=1[v]" \
    -map "[v]" -c:v ffvhuff clip.mkv || fail "$REF could not make the clip"

run() { # run NAME FFMPEG: NAME.ivf, the stream, and NAME.csv, its per-frame scores
    SVT_LOG=1 "$2" -hide_banner -nostdin -nostats -v error -y -i clip.mkv -c:v libsvtav1 -preset 5 -pix_fmt yuv420p10le \
        -svtav1-params crf=36:tune=0:keyint=10s:enable-qm=1 -f ivf "$1.ivf" || fail "$2 could not encode"
    "$2" -hide_banner -nostdin -nostats -v error -i "$1.ivf" -i clip.mkv \
        -lavfi "[0:v]format=yuv420p,settb=1,setpts=N[d];[1:v]settb=1,setpts=N[r];[d][r]libvmaf=model=version=vmaf_v0.6.1:shortest=1:log_fmt=csv:log_path=$1.csv" \
        -f null - || fail "$2 could not score"
}
same() { cmp -s "$1.ivf" "$2.ivf" && cmp -s "$1.csv" "$2.csv"; }

echo "encoding and scoring with each"
run reference "$REF"
run candidate "$CAND"
if same reference candidate; then
    echo "SAME: both wrote the same stream ($(stat -c %s reference.ivf) bytes) and the same scores."
    rm -rf "$T"
    exit 0
fi
# A difference that does not come back on a second try points at the machine (a memory fault,
# say), not at the programs.
echo "they differ; trying both again"
run reference2 "$REF"
run candidate2 "$CAND"
for name in reference candidate; do
    same $name ${name}2 || echo "the $name did not repeat itself: its two streams or score files differ"
done
if same reference2 candidate2; then
    echo "the second try was the SAME: the first difference did not repeat, so this machine is suspect, not the programs"
else
    echo "DIFFERENT: the two programs do not write the same files (stream $(stat -c %s reference.ivf) against $(stat -c %s candidate.ivf) bytes)."
    echo "The candidate still works with av1opt; it is only not proven to give the reference's files."
    [ "$(svt_of "$REF")" = "$(svt_of "$CAND")" ] || echo "Their SVT-AV1 versions differ, which is reason enough."
fi
echo "files kept in $T"
exit 1
