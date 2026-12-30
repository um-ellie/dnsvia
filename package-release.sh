#!/bin/sh
# Build a release tarball with a static (musl) binary, so installing
# needs no Cargo and does not depend on the target's glibc version.
# Developer script: this is the one place Cargo is required.
set -eu
cd "$(dirname "$0")"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
TARGET="x86_64-unknown-linux-musl"
NAME="dnsvia-$VERSION-linux-x86_64"
STAGE="dist/$NAME"

cargo test --locked
if rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
    cargo build --release --locked --target "$TARGET"
    BINARY="target/$TARGET/release/dnsvia"
else
    echo "Warning: $TARGET not installed (rustup target add $TARGET);" >&2
    echo "building a native binary instead, which needs a similar glibc." >&2
    cargo build --release --locked
    BINARY="target/release/dnsvia"
fi

rm -rf "$STAGE"
mkdir -p "$STAGE"
cp "$BINARY" "$STAGE/dnsvia"
cp README.md HOW-IT-WORKS.md install.sh uninstall.sh dnsvia.1 "$STAGE/"
chmod 0755 "$STAGE/dnsvia" "$STAGE/install.sh" "$STAGE/uninstall.sh"
(cd "$STAGE" && sha256sum dnsvia > SHA256SUMS)
tar -czf "dist/$NAME.tar.gz" -C dist "$NAME"
echo "Release package: dist/$NAME.tar.gz"
echo "Install on the target (no Cargo needed):"
echo "  tar -xzf $NAME.tar.gz && cd $NAME"
echo "  sha256sum -c SHA256SUMS"
echo "  sudo ./dnsvia install"
