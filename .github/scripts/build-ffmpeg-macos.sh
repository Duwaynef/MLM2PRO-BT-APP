#!/usr/bin/env bash
# Builds the FFmpeg that the macOS app bundles: LGPL, with OpenH264 linked in and
# nothing else that macOS does not have itself.
#
# Usage: build-ffmpeg-macos.sh <arm64|x86_64> <output folder>
#
# Needs the versions and checksums from ffmpeg-macos.env next to this script, and
# nasm for x86_64.
set -euo pipefail

arch="$1"
mkdir -p "$2"
out="$(cd "$2" && pwd)"
# shellcheck source=ffmpeg-macos.env
source "$(dirname "$0")/ffmpeg-macos.env"

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT
cd "${work}"
export MACOSX_DEPLOYMENT_TARGET=11.0
jobs="$(sysctl -n hw.ncpu)"
target="-arch ${arch} -mmacosx-version-min=${MACOSX_DEPLOYMENT_TARGET}"

fetch() {
  curl -fsSL --retry 3 -o "$2" "$1"
  echo "$3  $2" | shasum -a 256 -c -
}
fetch "https://github.com/cisco/openh264/archive/refs/tags/v${OPENH264_VERSION}.tar.gz" \
  openh264.tar.gz "${OPENH264_SHA256}"
fetch "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz" \
  ffmpeg.tar.xz "${FFMPEG_SHA256}"
mkdir openh264 ffmpeg
tar -xf openh264.tar.gz -C openh264 --strip-components 1
tar -xf ffmpeg.tar.xz -C ffmpeg --strip-components 1

prefix="${work}/prefix"
make -C openh264 -j "${jobs}" OS=darwin ARCH="${arch}" PREFIX="${prefix}" \
  CFLAGS_OPT="-O3 ${target}" LDFLAGS="${target}" install-static

cross=()
if [[ "$(uname -m)" != "${arch}" ]]; then
  cross=(--enable-cross-compile --target-os=darwin)
fi
cd ffmpeg
# Homebrew's libraries would not be there on the user's Mac: `--disable-autodetect`
# and only this pkg-config folder keep them out.
# The final binary is linked with the C++ compiler (LDXX), so --cxx needs the
# same -arch as --cc: without it clang++ links for the host architecture.
PKG_CONFIG_LIBDIR="${prefix}/lib/pkgconfig" ./configure \
  --arch="${arch}" --cc="clang -arch ${arch}" --cxx="clang++ -arch ${arch}" ${cross[@]+"${cross[@]}"} \
  --extra-cflags="-mmacosx-version-min=${MACOSX_DEPLOYMENT_TARGET}" \
  --extra-ldflags="-mmacosx-version-min=${MACOSX_DEPLOYMENT_TARGET}" \
  --pkg-config-flags=--static --extra-libs=-lc++ \
  --disable-autodetect --disable-shared --enable-static \
  --disable-doc --disable-debug --disable-ffplay --disable-ffprobe \
  --enable-videotoolbox --enable-zlib --enable-libopenh264
make -j "${jobs}" ffmpeg
strip ffmpeg
install -m 755 ffmpeg "${out}/ffmpeg"
{
  echo "FFmpeg ${FFMPEG_VERSION}, LGPL v2.1 or later:"
  echo
  cat COPYING.LGPLv2.1
  echo
  echo "OpenH264 ${OPENH264_VERSION}:"
  echo
  cat ../openh264/LICENSE
} > "${out}/FFMPEG-COPYING.txt"

# Only libraries every Mac has.
if otool -L "${out}/ffmpeg" | tail -n +2 | grep -vE '^[[:space:]]+(/usr/lib/|/System/Library/)'; then
  echo "ffmpeg needs libraries that are not part of macOS" >&2
  exit 1
fi
lipo "${out}/ffmpeg" -verify_arch "${arch}"
