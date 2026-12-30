# dnsvia release checklist

## Before tagging

Keep the version in step in `Cargo.toml`, `Cargo.lock` and
`CHANGELOG.md`, then run every check:

```sh
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
./package-release.sh
```

`package-release.sh` builds a static musl binary and a release
tarball in `dist/`, containing README, HOW-IT-WORKS, the install and
uninstall scripts, `dnsvia.1` and `SHA256SUMS`.

## Testing on a clean VM

Install the tarball on a clean Debian VM and run the full cycle:

```sh
tar -xzf dnsvia-<version>-linux-x86_64.tar.gz
cd dnsvia-<version>-linux-x86_64
sha256sum -c SHA256SUMS
sudo ./dnsvia install
dnsvia doctor
sudo dnsvia add home 1.1.1.1 1.0.0.1
dnsvia test home
dnsvia on home --dry-run
sudo dnsvia on home
dnsvia status
dnsvia status --json
sudo dnsvia off
dnsvia status
sudo dnsvia uninstall --dry-run
```

Acceptance criteria: verification succeeds, state is recorded,
`off` returns to the system DNS, and the final status says dnsvia
is not active.

## Publishing

Push a version tag and GitHub Actions builds the release package
and attaches it to a GitHub Release automatically:

```sh
git tag v<version>
git push origin v<version>
```

Then check the Releases page: the tarball is attached, and the
release notes say what changed (copy them from `CHANGELOG.md`).
