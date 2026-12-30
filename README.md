# dnsvia

A small command-line tool for switching DNS on Debian, using saved
profiles. One command turns your own DNS on, one command returns to
the system DNS:

```sh
sudo dnsvia on
sudo dnsvia off
```

dnsvia never edits `/etc/resolv.conf` directly. It detects which program
owns DNS on the machine, makes the change through that manager's own
interface, reads the result back from the system, and rolls its change
back if the result is not exactly what was requested.

Supported DNS managers:

- openresolv
- systemd-resolved
- NetworkManager

If the DNS manager is unknown or unsupported, dnsvia changes nothing.

## Install

Download the prebuilt package from the
[Releases page](https://github.com/um-ellie/dnsvia/releases). It needs
no Cargo and no Rust toolchain:

```sh
tar -xzf dnsvia-*-linux-x86_64.tar.gz
cd dnsvia-*-linux-x86_64
sha256sum -c SHA256SUMS
./install.sh
dnsvia doctor
```

The binary is installed to `/usr/local/bin/dnsvia`, owned by root, mode
`0755`, never setuid.

`dnsvia doctor` changes nothing. It shows what manages DNS on this
machine and which backend dnsvia will use.

## Daily use

```sh
# Save a profile: a name and one to three IP addresses
sudo dnsvia add home 1.1.1.1 1.0.0.1

# Check the servers are healthy, without changing anything
dnsvia test home

# Preview activation
dnsvia on home --dry-run

# Activate and verify
sudo dnsvia on home

# With only one saved profile, the name can be left out
sudo dnsvia on

# Show the current state
dnsvia status

# Back to system DNS
sudo dnsvia off
```

More commands:

```sh
dnsvia list                 # saved profiles; * marks the active one
dnsvia show home            # servers in one profile
sudo dnsvia set 9.9.9.9     # activate servers without saving a profile
sudo dnsvia remove home     # delete a profile
dnsvia status --json        # machine-readable output for scripts
dnsvia man | man -l -       # manual page
```

The DNS change is runtime-only and is cleared by reboot. Profiles are
kept, so after a reboot activation is one command again:

```sh
sudo dnsvia on home
```

## Files and changes

The complete footprint on the system is:

| Path | Purpose |
|---|---|
| `/usr/local/bin/dnsvia` | the binary |
| `/etc/dnsvia/profiles` | saved profiles |
| `/run/dnsvia/state` | active state and pre-dnsvia DNS; cleared on reboot |
| `/run/dnsvia.lock` | temporary lock while a mutating command runs |

No service, daemon, cron job, log file, or cache is created.

[HOW-IT-WORKS.md](HOW-IT-WORKS.md) explains every file, the exact
command each backend runs, what `off` does, uninstall behaviour, and
the known limits.

## Shell completions

Installing dnsvia does not install completion files. Save the script
for your shell once:

Bash:

```sh
mkdir -p ~/.local/share/bash-completion/completions
dnsvia completions bash > ~/.local/share/bash-completion/completions/dnsvia
```

Zsh:

```sh
mkdir -p ~/.zfunc
dnsvia completions zsh > ~/.zfunc/_dnsvia
```

If `~/.zfunc` is not in your `fpath`, add these two lines to
`~/.zshrc`. The first line must come before `compinit`:

```sh
fpath=(~/.zfunc $fpath)
autoload -Uz compinit && compinit
```

Fish:

```sh
mkdir -p ~/.config/fish/completions
dnsvia completions fish > ~/.config/fish/completions/dnsvia.fish
```

Open a new terminal and try Tab completion. Profile names are read
live, so adding a profile never requires regenerating the script.

## Uninstall

```sh
dnsvia uninstall --dry-run   # preview
sudo dnsvia uninstall        # remove the binary, keep profiles
sudo dnsvia uninstall --purge
```

If dnsvia is active, uninstall returns to system DNS first. Profiles
are deleted only with `--purge`.

## Build from source

Cargo is needed only to build from source, never to install the
prebuilt package:

```sh
cargo build --release
sudo ./target/release/dnsvia install
```

Tests and checks:

```sh
cargo fmt
cargo test
cargo clippy --all-targets -- -D warnings
```

Build the release package:

```sh
./package-release.sh
```

## Documentation

- [HOW-IT-WORKS.md](HOW-IT-WORKS.md) — files, changes, and how it works, in full
- [DESIGN.md](DESIGN.md) — architecture decisions and their reasons
- [CHANGELOG.md](CHANGELOG.md) — changes in each version
- [RELEASE.md](RELEASE.md) — release checklist

dnsvia is written in Rust and has zero external dependencies.

## Status

dnsvia was built for one person's Debian computer and is used there
every day. The openresolv and NetworkManager backends are tested on
real Debian 13 systems; the systemd-resolved backend is implemented
and unit-tested but has had less real-world use. It changes DNS at
runtime only, refuses setups it does not understand, and always
verifies the result before it reports success. Still, it runs as
root and changes networking, so read
[HOW-IT-WORKS.md](HOW-IT-WORKS.md) before you trust it on a machine
you care about.

## License

MIT. See [LICENSE](LICENSE).
