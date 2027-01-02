#!/usr/bin/env bash
# Builds the release archive (FFmpeg included) in Docker and writes it to dist/.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="v$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
NAME="rust-screen-recorder-$VERSION-x86_64-linux"
docker build -t rsr-build packaging
mkdir -p target/portable/cargo
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/work" -e CARGO_HOME=/work/target/portable/cargo \
    -e CARGO_TARGET_DIR=/work/target/portable/build rsr-build cargo build --release --locked
rm -rf "dist/$NAME"; mkdir -p "dist/$NAME"
cp target/portable/build/release/rust-screen-recorder install.sh LICENSE README.md "dist/$NAME/"
cp assets/tray/LICENSE "dist/$NAME/LICENSE-phosphor-icons"
(cd dist && tar -czf "$NAME.tar.gz" "$NAME" && sha256sum "$NAME.tar.gz" > "$NAME.tar.gz.sha256")
rm -rf "dist/$NAME"
echo "dist/$NAME.tar.gz"
