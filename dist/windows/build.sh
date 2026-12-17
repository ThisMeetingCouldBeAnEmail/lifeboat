#!/bin/bash
# Builds Lifeboat for Windows on Linux and wraps it in a setup program:
#   target/Lifeboat-Setup-<version>.exe
#
# Needs: rustup target add x86_64-pc-windows-gnu
#        sudo apt install mingw-w64 nsis fonts-inter
set -euo pipefail
cd "$(dirname "$0")/../.."

for tool in x86_64-w64-mingw32-gcc makensis; do
  command -v "$tool" >/dev/null || { echo "$tool is missing: sudo apt install mingw-w64 nsis" >&2; exit 1; }
done
rustup target list --installed | grep -q x86_64-pc-windows-gnu || rustup target add x86_64-pc-windows-gnu

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
# Rust keeps source paths for error messages. Replace the build machine's folders with
# neutral names, so the program does not carry the builder's user name.
CARGO_HOME_DIR=${CARGO_HOME:-$HOME/.cargo}
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$PWD=/lifeboat --remap-path-prefix=$HOME=/home"
cargo build --release --target x86_64-pc-windows-gnu -p lifeboat

# everything the setup program packs, in one folder
stage=target/windows-stage
rm -rf "$stage" && mkdir -p "$stage/fonts"
cp target/x86_64-pc-windows-gnu/release/lifeboat.exe "$stage/Lifeboat.exe"
sed 's/$/\r/' LICENSE > "$stage/LICENSE.txt"   # CRLF, so Notepad and the setup page show lines
cp dist/icons/lifeboat.ico "$stage/"
# Inter, the font Lifeboat is drawn in (SIL Open Font License, which travels with it)
inter=/usr/share/fonts/opentype/inter
if [ -f "$inter/Inter-Regular.otf" ]; then
  cp "$inter"/{Inter-Regular,Inter-SemiBold,InterDisplay-SemiBold}.otf "$stage/fonts/"
  cp /usr/share/doc/fonts-inter/copyright "$stage/fonts/LICENSE.txt"
else
  echo "fonts-inter is not installed: Lifeboat will use Segoe UI on Windows" >&2
fi

makensis -V2 -DVERSION="$version" -DSTAGE="$PWD/$stage" -DOUT="$PWD/target/Lifeboat-Setup-$version.exe" dist/windows/lifeboat.nsi
echo "built target/Lifeboat-Setup-$version.exe"
