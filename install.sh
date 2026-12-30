#!/bin/sh
# Install dnsvia. Cargo is NOT required when a prebuilt ./dnsvia
# binary sits next to this script (the release tarball); the binary
# installs itself. Building from source is the fallback.
set -eu
cd "$(dirname "$0")"

if [ -x ./dnsvia ]; then
    echo "Installing the prebuilt binary (no Cargo needed)..."
    exec sudo ./dnsvia install
fi

if command -v cargo >/dev/null 2>&1; then
    [ "$(id -u)" -ne 0 ] || { echo "Run without sudo; the script uses sudo only to install." >&2; exit 1; }
    echo "No prebuilt binary found; building from source with Cargo..."
    cargo test --locked
    cargo build --release --locked
    exec sudo ./target/release/dnsvia install
fi

cat >&2 <<'EOF'
Cannot install: no prebuilt ./dnsvia binary here, and Cargo is not installed.

Two ways forward:
  1. Use the release tarball (recommended, no Cargo needed):
       tar -xzf dnsvia-*-linux-x86_64.tar.gz
       cd dnsvia-*-linux-x86_64
       sha256sum -c SHA256SUMS
       sudo ./dnsvia install
  2. Or install Rust (https://rustup.rs) and run this script again
     to build from source.
EOF
exit 1
