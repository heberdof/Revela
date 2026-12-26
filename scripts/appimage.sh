#!/bin/sh
# Usage: scripts/appimage.sh <runtime-x86_64> <output folder>
# Builds Revela-<version>-x86_64.AppImage, for other distributions, from this tree's committed state, in a
# Docker container on Ubuntu 24.04: the AppImage asks for the C library 2.39 or newer (Ubuntu 24.04, Debian
# 13, Fedora 40 and the like) and a Vulkan driver. The base (scripts/appimage/Dockerfile) compiles GTK 4.22
# and what it needs newer than Ubuntu has; scripts/appimage/montar.sh builds Revela in it and puts the
# AppImage together.
#
# The runtime is AppImage's type2-runtime, release 20251108
# (https://github.com/AppImage/type2-runtime/releases), checked against its checksum below. The sources the
# base needs (scripts/appimage/fontes) are kept in <output folder>/fontes: what is missing there is
# downloaded, and every file is checked against its checksum. So is <output folder>/subject.bin, the network
# of the Subject mask, too large for the source: it is attached to this version's release. Optional: JOBS, how many compilers run at
# once; CARGO_HOME_FOR_BUILD, a Cargo home with the crates already in it, to build offline.
set -eu

RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
SUBJECT_SHA256=b9dca8bf46b46fe756f7d7e001ca2af348ef1ecced034ab0b411e3046d070a83
IMAGE=revela-appimage:ubuntu24.04

[ $# -eq 2 ] || { echo "usage: $0 <runtime-x86_64> <output folder>" >&2; exit 2; }
runtime=$(realpath "$1")
mkdir -p "$2/fontes"
out=$(realpath "$2")
here=$(cd "$(dirname "$0")/.." && pwd)
[ "$(sha256sum "$runtime" | cut -d' ' -f1)" = "$RUNTIME_SHA256" ] || { echo "the runtime is not type2-runtime 20251108" >&2; exit 1; }
command -v docker >/dev/null || { echo "missing: docker" >&2; exit 1; }
# what the reading at the end needs, asked for before the long build
python3 -I "$here/scripts/names.py" --needs

grep -v '^#' "$here/scripts/appimage/fontes" | while read -r sum file url; do
  [ -e "$out/fontes/$file" ] || curl -fsSL --retry 3 -o "$out/fontes/$file" "$url"
  [ "$(sha256sum "$out/fontes/$file" | cut -d' ' -f1)" = "$sum" ] || { echo "wrong checksum: $file" >&2; exit 1; }
done

version=$(git -C "$here" show HEAD:./Cargo.toml | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
[ -e "$out/subject.bin" ] || curl -fsSL --retry 3 -o "$out/subject.bin" "https://github.com/heberdof/Revela/releases/download/v$version/subject.bin"
[ "$(sha256sum "$out/subject.bin" | cut -d' ' -f1)" = "$SUBJECT_SHA256" ] || { echo "wrong checksum: subject.bin" >&2; exit 1; }

docker build -t "$IMAGE" ${JOBS:+--build-arg JOBS="$JOBS"} -f "$here/scripts/appimage/Dockerfile" "$out/fontes"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/src" "$work/cargo"
# the committed tree of this folder (run in a subfolder of a larger repository, git archive takes only it)
git -C "$here" archive HEAD | tar -x -C "$work/src"
install -m644 "$out/subject.bin" "$work/src/data/masks/subject/"
cargo_home=${CARGO_HOME_FOR_BUILD:-$work/cargo}
offline=
[ -n "${CARGO_HOME_FOR_BUILD:-}" ] && offline="-e CARGO_NET_OFFLINE=true"
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cargo $offline ${JOBS:+-e CARGO_BUILD_JOBS="$JOBS"} \
  -v "$work/src:/src:ro" -v "$cargo_home:/cargo" -v "$runtime:/runtime:ro" -v "$out:/out" \
  "$IMAGE" sh /src/scripts/appimage/montar.sh

# the GTK that it brings is another than the one the tests run on: what a screen reader is told is read in it, before it is published
python3 -I "$here/scripts/names.py" "$out/Revela-$version-x86_64.AppImage"
