#!/bin/bash
# build-ffmpeg.sh [--fetch] [FOLDER]: builds an ffmpeg and ffprobe for av1opt into FOLDER/bin (default
# ~/.local/opt/av1opt-ffmpeg), from the same sources as the BtbN static build of 2026-11-01
# ("ffmpeg-master-latest-linux64-gpl", FFmpeg N-128273-g836436cfb9), only with what av1opt needs
# and with SVT-AV1 and libvmaf compiled with link-time optimisation. See docs/ffmpeg-build.md.
#
# Where the gain comes from: BtbN's build scripts of that day (BtbN/FFmpeg-Builds 5ece628)
# compile SVT-AV1 with link-time optimisation switched off (-DSVT_AV1_LTO=OFF) and with
# "-O2 -pipe -fPIC -DPIC -D_FORTIFY_SOURCE=2 -fstack-protector-strong -fstack-clash-protection
# -pthread". The stack clash protection, which hardens the stack of every function of the
# encoder, costs it 6-9% of its processor time; link-time optimisation wins a little more. Built
# here with cmake's release flags and link-time optimisation, the encoder took 8-11% less
# processor time on the stretches measured, and whole encodes wrote the same bytes as the
# downloaded build. libvmaf gains nothing measurable either way.
#
# The pins are the commits that build was made from: FFmpeg, SVT-AV1, libvmaf and dav1d name
# themselves in the downloaded program (SVT-AV1 says v4.2.0-210-gf2c3fb786, libvmaf f712fa7);
# opus, x264 and zlib are the pins of BtbN/FFmpeg-Builds of the day before. A git commit id is
# itself the hash of what is checked out; nasm, meson and ninja are downloaded and checked by
# sha256. When the downloaded build you compare with is replaced, these pins must be moved to its
# commits by hand, or the two no longer write the same files.
#
# Needs: Linux on x86-64 with gcc and g++, make, cmake, git, curl, python3, pkg-config (on
# Ubuntu: build-essential cmake git curl python3 pkg-config). No root. About 3 GB in FOLDER/work
# while it builds and about 6 minutes on six cores; FOLDER/work can be removed afterwards (it
# only makes a rebuild faster). Everything it writes is in FOLDER.
#
# --fetch only downloads the tools and the sources, so that the build can be run later offline.
# J (environment) is the number of parallel jobs, default all processors.
set -euo pipefail

FETCH_ONLY=
[ "${1:-}" != --fetch ] || { FETCH_ONLY=1; shift; }
DEST=$(readlink -m "${1:-$HOME/.local/opt/av1opt-ffmpeg}")
W=$DEST/work
J=${J:-$(nproc)}
P=$W/prefix

FFMPEG_COMMIT=836436cfb9926fc69606a3772fea8f9941aec06e
SVT_COMMIT=f2c3fb78611d542b12b11c6d10d3744b31b754a0
VMAF_COMMIT=f712fa7564fe49b12991d83920b83573af2ae063
DAV1D_COMMIT=b8b2d726b4b78a2fb174cb45baff441b5969672c
OPUS_COMMIT=a8b2545eec71e0f53ecead2d583e7b6baa42684d
X264_COMMIT=0480cb05fa188d37ae87e8f4fd8f1aea3711f7ee
ZLIB_COMMIT=9d314c341b2ce16e01ae44e27ec3dd2f32aa58fd
OPUS_MODEL_SHA=a5177ec6fb7d15058e99e57029746100121f68e4890b1467d4094aa336b6013e

NASM_URL=https://www.nasm.us/pub/nasm/releasebuilds/2.16.03/nasm-2.16.03.tar.xz
NASM_SHA=1412a1c760bbd05db026b6c0d1657affd6631cd0a63cddb6f73cc6d4aa616148
MESON_URL=https://github.com/mesonbuild/meson/releases/download/1.6.1/meson-1.6.1.tar.gz
MESON_SHA=1eca49eb6c26d58bbee67fd3337d8ef557c0804e30a6d16bfdf269db997464de
NINJA_URL=https://github.com/ninja-build/ninja/releases/download/v1.12.1/ninja-linux.zip
NINJA_SHA=6f98805688d19672bd699fbbfa2c2cf0fc054ac3df1f0e6a47664d963d530255

log() { echo "== $(date +%T) $*"; }
fail() { echo "build-ffmpeg: $*" >&2; exit 1; }

[ "$(uname -s) $(uname -m)" = "Linux x86_64" ] || fail "builds for Linux on x86-64 only"
for tool in gcc g++ make cmake git curl python3 pkg-config sha256sum tar; do
    command -v "$tool" > /dev/null || fail "needs $tool"
done
export PATH="$W/tools/bin:$PATH"

fetch() { # fetch URL SHA256: the file in work/dl, refused if its hash is another
    local f
    f=$W/dl/$(basename "$1")
    mkdir -p "$W/dl"
    if [ ! -f "$f" ]; then
        curl -fsSL --retry 3 -o "$f.part" "$1"
        mv "$f.part" "$f"
    fi
    local got
    got=$(sha256sum "$f" | cut -d' ' -f1)
    [ "$got" = "$2" ] || { rm -f "$f"; fail "hash of $(basename "$1") is $got, expected $2"; }
    echo "$f"
}

checkout() { # checkout NAME URL COMMIT [tags]: work/src/NAME at exactly that commit
    local d=$W/src/$1
    if [ "$(git -C "$d" rev-parse HEAD 2>/dev/null)" != "$3" ]; then
        rm -rf "$d"; mkdir -p "$d"
        git -C "$d" init -q
        git -C "$d" remote add origin "$2"
        git -C "$d" fetch -q --depth 1 origin "$3" || git -C "$d" fetch -q origin
        git -C "$d" -c advice.detachedHead=false checkout -q "$3"
    fi
    [ "$(git -C "$d" rev-parse HEAD)" = "$3" ] || fail "$1 is not at $3"
    # SVT-AV1 names itself by its distance from the last release tag, which a shallow copy
    # lacks; this fetches the history and the tags without the old files. The downloaded build
    # says v4.2.0-210-gf2c3fb786, nine digits of the commit: git picks that length by the size
    # of the copy, so it is set here.
    if [ "${4:-}" = tags ]; then
        [ -n "$(git -C "$d" tag -l 'v*')" ] || git -C "$d" fetch -q --filter=blob:none --unshallow --tags origin
        git -C "$d" config core.abbrev 9
    fi
}

step_tools() {
    mkdir -p "$W/tools/bin"
    local f
    f=$(fetch $NASM_URL $NASM_SHA); rm -rf "$W/tools/nasm"; mkdir -p "$W/tools/nasm"
    tar -xf "$f" -C "$W/tools/nasm" --strip-components 1
    (cd "$W/tools/nasm" && ./configure --prefix="$W/tools" && make -j"$J" && cp nasm ndisasm "$W/tools/bin/") > "$W/logs/nasm.log" 2>&1
    f=$(fetch $MESON_URL $MESON_SHA); rm -rf "$W/tools/meson"; mkdir -p "$W/tools/meson"
    tar -xf "$f" -C "$W/tools/meson" --strip-components 1
    printf '#!/bin/sh\nexec python3 "%s/tools/meson/meson.py" "$@"\n' "$W" > "$W/tools/bin/meson"; chmod +x "$W/tools/bin/meson"
    f=$(fetch $NINJA_URL $NINJA_SHA)
    python3 -c "import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extract('ninja', sys.argv[2])" "$f" "$W/tools/bin"; chmod +x "$W/tools/bin/ninja"
    echo "nasm $(nasm -v | cut -d' ' -f3), meson $(meson --version), ninja $(ninja --version)"
}

step_sources() {
    checkout svt https://gitlab.com/AOMediaCodec/SVT-AV1.git $SVT_COMMIT tags
    checkout vmaf https://github.com/Netflix/vmaf.git $VMAF_COMMIT
    checkout dav1d https://code.videolan.org/videolan/dav1d.git $DAV1D_COMMIT
    checkout opus https://github.com/xiph/opus.git $OPUS_COMMIT
    checkout x264 https://code.videolan.org/videolan/x264.git $X264_COMMIT
    checkout zlib https://github.com/madler/zlib.git $ZLIB_COMMIT
    checkout ffmpeg https://github.com/FFmpeg/FFmpeg.git $FFMPEG_COMMIT
    # The pinned opus wants its model data beside the sources (its autogen.sh fetches it; the
    # script it uses checks the hash).
    [ -f "$W/src/opus/dnn/fargan_data.h" ] || (cd "$W/src/opus" && sh dnn/download_model.sh $OPUS_MODEL_SHA) > "$W/logs/opus-model.log" 2>&1
}

meson_lib() { # meson_lib NAME SOURCE [options]: a static library, built in work/build/NAME
    local name=$1 src=$2; shift 2
    rm -rf "$W/build/$name"
    meson setup "$W/build/$name" "$src" --prefix="$P" --libdir=lib --buildtype=release --default-library=static "$@" > "$W/logs/$name.log" 2>&1
    ninja -C "$W/build/$name" -j"$J" install >> "$W/logs/$name.log" 2>&1
}

step_zlib() {
    rm -rf "$W/build/zlib"; cp -a "$W/src/zlib" "$W/build/zlib"
    (cd "$W/build/zlib" && ./configure --prefix="$P" --static && make -j"$J" install) > "$W/logs/zlib.log" 2>&1
}

# The downloaded build makes opus with autotools from a copy without
# tags, which then calls itself "unknown"; meson refuses such a copy unless a file names the
# version, so it is built here from a copy without .git that says the same.
step_opus() {
    rm -rf "$W/build/opus-src"; cp -a "$W/src/opus" "$W/build/opus-src"; rm -rf "$W/build/opus-src/.git"
    echo 'PACKAGE_VERSION="unknown"' > "$W/build/opus-src/package_version"
    meson_lib opus "$W/build/opus-src" -Dextra-programs=disabled -Dtests=disabled -Ddocs=disabled
}

step_dav1d() { meson_lib dav1d "$W/src/dav1d" -Denable_tools=false -Denable_tests=false; }

step_x264() {
    rm -rf "$W/build/x264"; mkdir -p "$W/build/x264"
    (cd "$W/build/x264" && "$W/src/x264/configure" --prefix="$P" --disable-cli --enable-static --enable-pic --disable-lavf --disable-swscale && make -j"$J" install) > "$W/logs/x264.log" 2>&1
}

# libvmaf as the downloaded build makes it: its three renames in svm.cpp, no tools, the models
# and the float features built in.
step_vmaf() {
    local src=$W/build/vmaf-src
    rm -rf "$src"
    # With its .git: libvmaf names itself by the commit (f712fa7 in the downloaded build, in the
    # "version" of every score log), and by its release number without one.
    cp -a "$W/src/vmaf" "$src"; git -C "$src" config core.abbrev 7
    echo > "$src/libvmaf/tools/meson.build"
    sed -i -E 's/([^.>:_[:alnum:]])swap\(/\1libsvm_swap(/g; s/([^.>:_[:alnum:]])min\(/\1libsvm_min(/g; s/([^.>:_[:alnum:]])max\(/\1libsvm_max(/g' "$src/libvmaf/src/svm.cpp"
    meson_lib vmaf "$src/libvmaf" -Dbuilt_in_models=true -Denable_tests=false -Denable_docs=false -Denable_float=true -Denable_avx512=true -Denable_asm=true -Db_lto=true
    # libvmaf is C++: a static link of a C program needs the C++ library named.
    sed -i 's/Libs.private:/Libs.private: -lstdc++/; t; $ a Libs.private: -lstdc++' "$P/lib/pkgconfig/libvmaf.pc"
}

step_svt() {
    rm -rf "$W/build/svt"
    { cmake -S "$W/src/svt" -B "$W/build/svt" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$P" -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF -DBUILD_APPS=OFF -DENABLE_AVX512=ON -DSVT_AV1_LTO=ON -DCMAKE_ASM_NASM_COMPILER="$W/tools/bin/nasm"
      cmake --build "$W/build/svt" -j"$J"
      cmake --install "$W/build/svt"; } > "$W/logs/svt.log" 2>&1
}

# The link-time optimised libraries are optimised at the link of each program, where the linker
# knows what is called from outside.
step_ffmpeg() {
    rm -rf "$W/build/ffmpeg"; mkdir -p "$W/build/ffmpeg"
    (cd "$W/build/ffmpeg" && PKG_CONFIG_PATH="$P/lib/pkgconfig" "$W/src/ffmpeg/configure" \
        --prefix="$DEST" --pkg-config-flags=--static --disable-autodetect --enable-zlib --enable-iconv \
        --enable-gpl --enable-version3 --disable-debug --disable-doc --disable-ffplay \
        --enable-libsvtav1 --enable-libvmaf --enable-libopus --enable-libdav1d --enable-libx264 \
        --extra-cflags="-I$P/include" --extra-ldflags="-L$P/lib -flto=$J" --extra-version=local \
        && make -j"$J" ffmpeg ffprobe) > "$W/logs/ffmpeg.log" 2>&1 \
        || { tail -30 "$W/logs/ffmpeg.log"; [ ! -f "$W/build/ffmpeg/ffbuild/config.log" ] || tail -40 "$W/build/ffmpeg/ffbuild/config.log"; fail "ffmpeg did not build"; }
}

# What av1opt asks of an ffmpeg, and what the encoder in it calls itself.
step_check() {
    local ff=$W/build/ffmpeg/ffmpeg have want
    have="$("$ff" -hide_banner -encoders 2>/dev/null; "$ff" -hide_banner -decoders 2>/dev/null; "$ff" -hide_banner -filters 2>/dev/null)"
    for want in libsvtav1 libopus libx264 ffvhuff libdav1d libvmaf bwdif scdet; do
        grep -qw "$want" <<< "$have" || fail "the ffmpeg built lacks $want"
    done
    "$ff" -hide_banner -version | head -1
    "$ff" -hide_banner -nostdin -f lavfi -i color=black:s=64x64:r=1 -frames:v 1 -c:v libsvtav1 -preset 13 -f null - 2>&1 | grep -o 'SVT-AV1 Encoder Lib.*' || true
}

mkdir -p "$W/logs" "$W/build"
# A build made from other pins is not reused: the libraries are built again from the sources
# the pins now name.
pins="$FFMPEG_COMMIT $SVT_COMMIT $VMAF_COMMIT $DAV1D_COMMIT $OPUS_COMMIT $X264_COMMIT $ZLIB_COMMIT"
if [ "$(cat "$W/pins" 2>/dev/null)" != "$pins" ]; then
    rm -rf "$W/build" "$P"; mkdir -p "$W/build"
    echo "$pins" > "$W/pins"
fi
log "working in $W with $J jobs (logs in $W/logs)"
[ -x "$W/tools/bin/ninja" ] || { log tools; step_tools; }
log sources; step_sources
if [ -n "$FETCH_ONLY" ]; then
    log "fetched; run again without --fetch to build"
    exit 0
fi
[ -f "$P/lib/libz.a" ] || { log zlib; step_zlib; }
[ -f "$P/lib/libopus.a" ] || { log opus; step_opus; }
[ -f "$P/lib/libdav1d.a" ] || { log dav1d; step_dav1d; }
[ -f "$P/lib/libx264.a" ] || { log x264; step_x264; }
[ -f "$P/lib/libvmaf.a" ] || { log vmaf; step_vmaf; }
[ -f "$P/lib/libSvtAv1Enc.a" ] || { log svt-av1; step_svt; }
log ffmpeg; step_ffmpeg
log check; step_check
mkdir -p "$DEST/bin"
cp "$W/build/ffmpeg/ffmpeg" "$W/build/ffmpeg/ffprobe" "$DEST/bin/"
log done
cat << EOF

Built $DEST/bin/ffmpeg and ffprobe. To have av1opt use them:

export AV1OPT_FFMPEG=$DEST/bin/ffmpeg
export AV1OPT_FFPROBE=$DEST/bin/ffprobe

To see whether they write the same files as the ffmpeg you have used so far:
$(dirname "$(readlink -f "$0")")/compare-ffmpeg.sh /path/to/that/ffmpeg $DEST/bin/ffmpeg
EOF
