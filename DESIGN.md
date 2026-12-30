# dnsvia design

A record of the architecture decisions and the reasons behind them.
How the program currently behaves, and which files it creates, is
described in [HOW-IT-WORKS.md](HOW-IT-WORKS.md); this document is
the history of the decisions.

## The real problem

"Changing DNS on Linux" does not mean editing `/etc/resolv.conf`.
On Debian, several different managers can own DNS, and each of them
rewrites that file:

| Manager | Sign | The right way to change it |
|---|---|---|
| openresolv | a `resolvconf` binary whose `--version` contains openresolv | `resolvconf -x -a <key>` |
| systemd-resolved | symlink to `/run/systemd/resolve/*` or `/usr/lib/systemd/resolv.conf` | `resolvectl dns/domain <link>` |
| NetworkManager | active service and a connected default-route device | `nmcli device modify` (temporary device override) |
| nobody / manual | regular file | deliberately left alone |

First principle: **do not fight the system's DNS manager; change
through its own path.**
Second principle: **if the DNS owner is unknown, change nothing**
(fail closed), and explain what was found with `doctor`. Writing
directly to resolv.conf as a fallback is forbidden, because on a
managed system that edit is silently overwritten and the user
believes DNS changed when it did not.

## Product mental model

- A personal profile is a name plus 1 to 3 IPs. Nothing more: no
  descriptions, no extra settings, until a real need appears.
- Changes are **runtime-only**: until `off`, reboot, or a link
  reset. Persistence across reboot will be a separate, opt-in
  decision, not the default.
- Every backend must declare three things: its **scope** (global
  or per-link), its **persistence** (how long it lasts), and
  **what extra work reset does**. That is exactly where openresolv
  and resolved differ, and the user should see it.

## Architecture

```
main.rs        entry point, root check (effective uid), exit codes
cli.rs         text -> typed Command; no side effects
domain.rs      validated ProfileName, DnsServers and Nameserver
app.rs         logic for each command; activate = apply + verify + rollback
backend.rs     the only module that talks to the system DNS managers
profiles.rs    atomic, strict profile storage
state.rs       runtime state and the pre-activation snapshot
install.rs     self-install and self-uninstall, atomic, no Cargo
probe.rs       a real DNS query for the test command
completions.rs shell completion scripts and the man page, in the binary
json.rs        JSON output with no dependencies
lock.rs        inter-process lock (atomic mkdir + pid + stale recovery)
error.rs       one error type with three kinds and defined exit codes
ui.rs          terminal output, colour, sanitising external text
```

Patterns used, and why:

- **Newtype + parse-don't-validate**: an invalid
  `ProfileName`/`DnsServers` cannot be constructed at all; the
  rest of the code never re-checks.
- **A trait for backends**: adding a new manager is one struct plus
  one line in `detect`. Activation is tested with a fake backend.
- **Verify-after-write + rollback**: success means "I read the
  system back and saw exactly those servers", not "the command
  exited 0".
- **Zero dependencies**: this is a root tool; the supply chain
  should be as small as possible. std is enough for this job.
  `#![forbid(unsafe_code)]`.
- **No shell, fixed binary paths, clean environment**: three
  classic injection routes in root tools are closed. Binaries must
  be root-owned and not writable by anyone else, and every external
  command has a timeout.
- **Atomic save**: a unique temp file with `create_new` (O_EXCL,
  never follows a symlink) + fsync the file + rename + fsync the
  directory.
- **Fail closed on trust**: the profiles file and directory must
  be root-owned, not symlinks, and not writable by group/other;
  otherwise a profile planted by an ordinary user could be
  activated by root.

## Review of 0.2: what was good, what was fixed

Good, and kept: zero dependencies, no shell, fixed paths, clean
environment, IP and name validation, the 3-server limit,
root-owned profiles, atomic saves, verification after a change,
installation without setuid.

Fixed in 0.3:

1. **Incomplete rollback**: if apply failed part-way (for example
   `dns` succeeded and `domain` failed) or verification could not
   be read, the change stayed on the system. Now every failure
   after the backend has been touched triggers a rollback, and the
   rollback result is reported alongside the original error.
2. **Race**: two simultaneous runs on one fixed temp file and a
   shared backend. Now there is an inter-process lock and unique
   temp files.
3. **Trust in the profiles file**: ownership, permissions and
   symlinks were not checked.
4. **Backend detection**: the static mode in resolved was not
   seen; the first default route was chosen instead of the lowest
   metric; IPv6-only and multipath were not covered; interface
   names were not validated.
5. **Input**: a duplicate IP made verification fail; `0.0.0.0` and
   multicast were accepted; a profile name could start with `-` or
   be a command name; a non-UTF-8 argument caused a panic
   (`std::env::args`).
6. **Transparency**: scope, persistence and the resolv.conf
   manager were not shown; `doctor`, `--dry-run`, `show` and
   `--version` were added; exit codes became meaningful
   (0/1/2/77).
7. **Tests**: from 2 tests to 20, including a fake backend for
   rollback.

## Known limitations (deliberate)

- `off` on resolved means `resolvectl revert`: all DNS settings
  on the link are reset, and the previous DHCP DNS may not return
  until reconnect. The snapshot in state is only for reporting and
  detecting external changes; exact restoration of the previous
  resolved settings is not done yet.
- Search domains are not preserved in exclusive/`~.` mode.
- On resolved, only the default-route link changes; other links
  (a VPN, a second Wi-Fi) keep their own DNS and can still answer
  for their own domains. `status` states the scope explicitly.
- Debian's own resolvconf (not openresolv) has no backend; if
  neither openresolv nor NetworkManager is present, dnsvia
  changes nothing.
- Profiles are world-readable (for `list` without sudo). A
  deliberate decision.
- Scoped IPv6 link-local addresses in the system's current DNS
  are supported: the `Nameserver` type keeps the address and zone
  together so the snapshot and the comparison after `off` stay
  exact, and `test` queries on that interface. A saved profile is
  still a plain IP.

## Step-by-step roadmap

1. **(done, 0.3)** Hardening, doctor, dry-run, tests.
2. **(done, 0.6)** Runtime state and a pre-activation snapshot in
   `/run/dnsvia/state`; `off` does not write over an external
   change, and `status` does not guess.
3. **(done, 0.5)** A third backend based on the real system:
   NetworkManager with a temporary device override, without
   changing the saved connection profile.
4. **(done, 0.7)** `dnsvia test`: a real DNS query to each server
   before activation, reporting health and latency.
5. **Opt-in persistence** (if wanted): a systemd service or a
   NetworkManager connection setting, separate from the current
   runtime mode.
6. **(done, 0.8 and 0.9)** Shell completions, man page and
   `--json` output.

## Threat model summary

Assumed attacker: a non-root user or process on the same machine,
a tampered profiles file, malicious output from system tools,
simultaneous runs. Out of scope: a malicious root, a malicious
kernel, the chosen DNS servers themselves.

## File placement and the trust boundary (decision 0.3.1)

The golden rule: **anything root executes or believes must be
root-owned and live in a root-owned directory. Anything an
ordinary user can write, root never reads.**

| Path | Contents | Owner/permissions | Why here |
|---|---|---|---|
| `/usr/local/bin/dnsvia` | the binary | root:root 0755, no setuid | software installed by hand by the system administrator; apt does not touch it and it is in Debian's `secure_path` |
| `/etc/dnsvia/profiles` | DNS profiles | root:root 0644, directory 0755 | security-critical system-wide configuration; changed only with sudo, readable for `list` without sudo |
| `/run/dnsvia.lock` and `/run/dnsvia/state` | lock and runtime state | root; state mode 0644 | tmpfs; cleared on reboot, exactly like the DNS change itself |
| `~/.config/dnsvia/config.toml` | future display preferences only (colour, verbosity) | user 0600 | not created yet; when it is, only non-root commands will read it |
| source, for example `~/projects/dnsvia` | code and tests | user | build as the ordinary user, install with sudo; a binary inside home is never run with sudo |

Why are profiles not in `~/.config`? Because that is where an
ordinary user's configuration lives, and every process running as
that user can write there. If root read and activated it, a
malicious user-level program could change the profile and wait
for the next `sudo dnsvia on`; symlinks and the ambiguity of
`HOME` under sudo add to the problem. A DNS profile is a
security setting for the whole system, so it belongs in `/etc`,
even if there is only one user.

Why is the binary not in `~/.local/bin`? Because a user-writable
file must not be run by root, and sudo does not find it in
`secure_path` either.
Why not `/usr/bin`? Because that is Debian packages' territory.
Why no daemon or systemd service? Because for a personal tool, a
binary with no service has both a smaller footprint on the system
and a smaller attack surface; polkit/D-Bus make sense when there
is a graphical interface or several users.
Why not setuid? Because then any local user could change DNS
without a password, and any bug in the program would mean root.

The complete footprint on the system, in the normal case, is
this: one binary, one profiles file, temporary state and a
temporary lock in `/run`. No service, no cron, no log file, no
cache, no tampering with the saved NetworkManager/resolved
configuration, no direct editing of resolv.conf. Complete removal
is `sudo dnsvia uninstall --purge`.

## Installing without Cargo (decision 0.4.0)

Installing and building are two separate jobs. Cargo is only
needed to build from source; no toolchain is needed on the
target machine:

- The binary is its own installer: `sudo ./dnsvia install`
  installs itself atomically to `/usr/local/bin/dnsvia` (temp file
  in the same directory, fsync, rename, fsync the directory, read
  back and compare contents). A symlink destination or an
  untrusted directory is refused. Running it again when already
  installed is a no-op; a new version atomically replaces the old
  one.
- `sudo dnsvia uninstall` first returns to system DNS and stops
  if that fails, unless `--force` is given. Profiles are kept
  unless `--purge` is given. Both accept `--dry-run`.
- The prebuilt release is static, built with musl, so it does not
  depend on the target Debian's glibc version and runs on any
  x86_64 Linux. The release package contains the binary, README,
  HOW-IT-WORKS, the install and uninstall scripts, the man page
  and `SHA256SUMS`; before running a prebuilt binary with sudo,
  verify the checksum: `sha256sum -c SHA256SUMS`.
- `install.sh` first installs the prebuilt binary next to itself,
  otherwise builds from source if Cargo is present, otherwise
  explains both options.

## Third backend: NetworkManager (0.5.0)

Doctor output on a real Debian (13, trixie) showed that the DNS
manager was NetworkManager, with no openresolv or
systemd-resolved. The choice was between two paths:

- `connection modify` + `reapply`: changes the saved profile on
  disk and the change survives reboot. More invasive, against our
  runtime-only model.
- `device modify`: temporarily changes only the device's active
  configuration and is not saved in the profile. This is the one
  chosen.

Details: both IPv4/IPv6 families in one command,
`ignore-auto-dns yes` for both so DHCP/RA servers are not mixed
in, and `dns-priority -100` so this device's DNS is exclusive
over other connections (VPN, second link). `off` means
`device reapply`: the saved profile is applied to the device
again and the temporary override goes away; the warning is shown
before running it, because runtime changes made outside dnsvia
also go away. If NetworkManager is set to `dns=none` or
`rc-manager=unmanaged`, the backend is refused; we do not fight a
deliberate system setting. Verification reads the device's own
`IP4.DNS/IP6.DNS`, and comparison is set-based, because backends
may normalise the order of the families.

## Runtime state (0.6.0)

After successful testing on a real Debian, the next step was the
tool's short-term memory: `/run/dnsvia/state`, root-owned, mode
0644. Its contents are not secret (the same servers are visible
in resolv.conf and the profiles), so `status` reads it without
sudo, but only root writes it. On reboot it is cleared together
with the DNS change itself; state and reality have the same
lifetime.

It records: the backend, the target link, the active profile,
the applied servers, the servers from before the first
activation, and the time. Switching profiles keeps the original
snapshot, so `off` returns to the system's original DNS, not to
the previous profile. If DNS changed outside dnsvia, or the link
changed, `off` without `--force` does not write over someone
else's change. Removing the active profile is refused. Uninstall
with no state means nothing was active and the return step is
not needed at all.

## Preflight test (0.7.0)

Before activation, `dnsvia test` asks each candidate server one
real DNS question (example.com, type A, over UDP/53, 2-second
timeout) and reports the answer count and latency. No root, and
nothing is changed. The protocol is implemented by hand with no
dependencies: building the query, checking the id, the response
flags and the rcode. If no server is healthy, the exit status is
an error, so a dead profile is caught before activation, not
after.

## Shell completions and man page (0.8.0)

The completion scripts and the man page are inside the binary
itself and are printed on demand (`dnsvia completions bash`,
`dnsvia man`), so installing puts no extra files on the system;
the user redirects them if wanted. Profile names complete live
from `dnsvia list --names`. The dnsvia.1 file is also in the
release package.

## JSON output (0.9.0)

`status`, `list` and `doctor` accept `--json` and produce
machine-readable output, so scripts and other tools can talk to
dnsvia without parsing human text. On an unsupported system the
JSON still comes back with an error field, not an empty failure.
String escaping is done by hand, with tests; still no external
dependencies.
