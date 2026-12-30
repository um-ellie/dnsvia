# How dnsvia works

This document explains exactly which files dnsvia creates, where each
file lives, what it changes on the system, and how long each change lasts.

For a quick start, [README.md](README.md) is enough. This is the fuller
reference.

## Summary

dnsvia never edits `/etc/resolv.conf` directly.

It always works in this order:

1. Detect which program manages DNS on this system.
2. Read the current DNS servers and keep them.
3. Apply the change through that manager's own interface.
4. Read the result back from the system and verify it.
5. If the result is wrong, undo its own change and report the error.

If the DNS manager is not recognised, dnsvia changes nothing.

The DNS change is temporary and is cleared on reboot. Saved profiles
stay until you delete them.

## Files dnsvia puts on the system

In normal use, only these paths belong to dnsvia:

| Path | When it is created | Owner and mode | Contents and lifetime |
|---|---|---|---|
| `/usr/local/bin/dnsvia` | At install time | `root:root`, mode `0755`, no setuid | The program itself. Stays until uninstall. |
| `/etc/dnsvia/` | The first time you save a profile | `root:root`, mode `0755` | The profiles directory. |
| `/etc/dnsvia/profiles` | The first time you save a profile | `root:root`, mode `0644` | Profile names and their IPs. Survives reboot. |
| `/run/dnsvia/state` | After a successful activation | `root:root`, mode `0644` | The active setting and the DNS from before dnsvia. Cleared on reboot. |
| `/run/dnsvia/` | When the active state is recorded | `root:root`, mode `0755` | Runtime state directory. It may stay empty after `off` and is cleared on reboot. |
| `/run/dnsvia.lock/` | Only while a mutating command runs | root | Lock that prevents two commands running at once. Removed when the command ends. |
| `/run/dnsvia.lock/pid` | Together with the lock | root | Process ID of the running dnsvia. Removed with the lock. |

Notes:

- Installing alone does not create `/etc/dnsvia`; the first `add` does.
- The profiles file is world-readable so `list` and `status` work
  without `sudo`, but only root can change it. Profile IPs are
  therefore visible to local users.
- The state file is also world-readable, because it contains nothing
  secret and `status` must read it without `sudo`. Only root can
  write it.
- During install, profile saving, and state recording, a temporary
  file is created in the destination directory and then renamed over
  the final file. This makes the write atomic, and no temporary file
  is left behind.

## Files that are not installed

dnsvia does not install or create any of these:

- a systemd service or daemon
- a cron job or timer
- a log file
- a cache
- a user configuration file
- a shell completion file
- a man page in the system man paths

The completion scripts and the man page text live inside the binary
itself and are printed only when you run their commands. If you save
them to files yourself, those files are created; the exact method is
in the "Shell completion" section below.

The path `~/.config/dnsvia/config.toml` is reserved for possible
display preferences in the future. The current version neither creates
nor reads it.

## What install does

The install command:

```sh
sudo ./dnsvia install
```

It only copies the running binary to this path:

```text
/usr/local/bin/dnsvia
```

Install details:

- The copy is atomic: a temporary file in `/usr/local/bin` is written
  and verified first, then renamed over the final file.
- The final file is owned by root with mode `0755`.
- It has no setuid bit, so it never gains root power without `sudo`.
- If an older version is installed, the new one atomically replaces it.
- Existing profiles are not touched.
- If the destination is a symlink, or the destination directory is
  not trustworthy, install stops.
- Installing the prebuilt binary needs neither Cargo nor Rust.

Preview an install without changing anything:

```sh
./dnsvia install --dry-run
```

## Profiles

Create or update a profile:

```sh
sudo dnsvia add home 1.1.1.1 1.0.0.1
```

Each profile has a name and one to three IPs. The file
`/etc/dnsvia/profiles` looks like this:

```text
# dnsvia profiles: <name> <ip> [ip] [ip]
home 1.1.1.1 1.0.0.1
```

Profile rules:

- A profile name is at most 32 characters and may contain only
  letters, digits, `-`, and `_`.
- dnsvia's own command names, such as `off` and `status`, cannot be
  profile names.
- Duplicate IPs are rejected.
- Addresses that cannot be DNS servers, such as `0.0.0.0` and
  multicast addresses, are rejected.
- The active profile cannot be removed; run `sudo dnsvia off` first.

Profile commands:

```sh
dnsvia list
dnsvia show home
sudo dnsvia add home 1.1.1.1 1.0.0.1
sudo dnsvia remove home
```

`add` and `remove` only change the profiles file; they do not change
the system's current DNS.

## Detecting the DNS manager

dnsvia checks in this order:

1. If `/etc/resolv.conf` points to a systemd-resolved path, the
   backend is `systemd-resolved`.
2. Otherwise, if `resolvconf` is installed and its version shows it
   is openresolv, the backend is `openresolv`.
3. Otherwise, if NetworkManager is active and `nmcli` is available,
   the backend is `NetworkManager`.
4. If none of these apply, it reports an error and changes nothing.

That is why, on a system with both openresolv and an active
NetworkManager, dnsvia uses openresolv.

System tools are run only from fixed system paths, without a shell,
with a cleared environment, and with a timeout. Their paths are never
taken from the user's `PATH`.

## Activating DNS

Activate a profile:

```sh
sudo dnsvia on home
```

When only one profile is saved, the name can be left out:

```sh
sudo dnsvia on
```

With several saved profiles and no name, dnsvia activates nothing and
lists the profile names so you can choose one.

Activate servers without saving a profile:

```sh
sudo dnsvia set 1.1.1.1 1.0.0.1
```

Activation steps:

1. The lock at `/run/dnsvia.lock` is taken, so two commands cannot
   interleave.
2. The DNS manager is detected.
3. The current DNS is read and shown as `before`.
4. If dnsvia was already active on the same backend, the original
   DNS from before the first activation is kept. Switching profiles
   therefore never makes `off` return to the previous profile.
5. The exact backend command is run and shown in the output.
6. The new DNS is read back from the system.
7. If exactly the requested servers are in effect, the state is
   recorded in `/run/dnsvia/state`.
8. If applying or verifying fails, dnsvia removes its own setting
   and reports both the original error and the rollback result.

Server comparison ignores order, but IPv6 zones are compared exactly.
For example, `fe80::1%enp12s0` and `fe80::1%wlp0s20f3` are two
different servers.

### Exactly what each backend runs

#### openresolv

Activation:

```sh
/usr/sbin/resolvconf -x -a dnsvia
```

The servers are passed on standard input, one per line:

```text
nameserver 1.1.1.1
nameserver 1.0.0.1
```

What it means:

- `-a dnsvia` registers this setting under the key `dnsvia`.
- `-x` means exclusive: while it is active, only these servers are
  used, and DHCP or VPN servers are not mixed in.
- openresolv itself regenerates `/etc/resolv.conf`. dnsvia never
  edits that file directly.

Returning to system DNS:

```sh
/usr/sbin/resolvconf -f -d dnsvia
```

This removes only the entry with the key `dnsvia`, so the previous
sources reappear in `resolv.conf`.

The scope is global. It lasts until `off` or reboot. While exclusive
mode is active, DHCP search domains are not kept.

If NetworkManager is also active, `doctor` warns that in some
configurations NetworkManager may overwrite openresolv's result on
reconnect. That warning is not an error; it is simply the first place
to look if the change does not stick.

#### NetworkManager

Activation applies to the device that carries the default route.
The command looks like this:

```sh
/usr/bin/nmcli device modify <link> \
  ipv4.dns '<IPv4 servers>' \
  ipv4.ignore-auto-dns yes \
  ipv4.dns-priority -100 \
  ipv6.dns '<IPv6 servers>' \
  ipv6.ignore-auto-dns yes \
  ipv6.dns-priority -100
```

What it means:

- Only the active configuration of that device changes, temporarily.
- The saved connection profile on disk is not modified.
- `ignore-auto-dns yes` stops DHCP and Router Advertisement servers
  from being mixed in.
- `dns-priority -100` gives this device's DNS exclusive priority over
  other connections.

Returning to system DNS:

```sh
/usr/bin/nmcli device reapply <link>
```

This reapplies the saved connection profile to the device. Temporary
device changes, including temporary changes made outside dnsvia, are
discarded. The saved profile itself is unchanged.

The scope is that one device. It lasts until `off`, a reconnect, a
NetworkManager restart, or reboot.

If NetworkManager is configured not to manage DNS (`dns=none` or
`rc-manager=unmanaged`), dnsvia does not fight that setting and
reports an error instead.

#### systemd-resolved

Activation on the default-route link:

```sh
/usr/bin/resolvectl dns <link> <servers>
/usr/bin/resolvectl domain <link> ~.
```

`~.` makes this link the route for all domains. Other links keep
their own DNS, but may still answer for their own domains.

Returning to system DNS:

```sh
/usr/bin/resolvectl revert <link>
```

This resets all DNS settings on that link, not only dnsvia's. dnsvia
warns before running it.

The scope is that one link. It lasts until `off`, a link reset or
reconnect, or reboot.

## The active state file

After a successful activation, `/run/dnsvia/state` is created.
It looks like this:

```text
version=1
backend=openresolv
target=global
profile=home
servers=1.1.1.1 1.0.0.1
previous=192.168.1.1 fe80::1%enp12s0
applied_at=1767040000
```

Field meanings:

- `backend`: the DNS manager that was used
- `target`: the scope, such as `global` or a link name
- `profile`: the profile name, or `-` for the `set` command
- `servers`: the servers dnsvia activated
- `previous`: the system servers from before dnsvia first activated
- `applied_at`: activation time as Unix time

This file exists so `status` never has to guess, and so `off` can
detect changes made outside dnsvia.

## Returning to system DNS

The command:

```sh
sudo dnsvia off
```

Its steps:

1. The recorded state and the current DNS are read.
2. If the current DNS differs from what dnsvia recorded, it was
   changed outside dnsvia. In that case `off` stops and does not
   overwrite someone else's change.
3. The same backend's reset command is run.
4. The DNS after the reset is read and shown.
5. If it differs from the pre-dnsvia snapshot, a warning is shown;
   for example, DHCP may have supplied different DNS in the meantime.
6. The file `/run/dnsvia/state` is removed.

If you deliberately want to reset despite an external change:

```sh
sudo dnsvia off --force
```

Use `--force` only when you know what the external change is.

## Output

Human output uses one quiet layout everywhere: a heading, aligned
fields, and a single result line. Colour appears only on a terminal
and is disabled by setting `NO_COLOR`; piped output is plain text
with the same layout. The `--json` output is unaffected.

## Read-only commands

These commands change neither DNS nor profiles, and need no `sudo`:

```sh
dnsvia list
dnsvia show home
dnsvia status
dnsvia doctor
dnsvia test home
dnsvia on home --dry-run
dnsvia off --dry-run
```

What each one does:

- `list`: shows saved profiles and which one is active.
- `show`: shows one profile's servers.
- `status`: shows the backend, scope, current servers, and dnsvia's
  state.
- `doctor`: reports the DNS manager, available tools, default link,
  chosen backend, and dnsvia's on-disk footprint.
- `test`: asks each server a real DNS question.
- `--dry-run`: shows the commands that would run, but changes nothing.

`test` sends each server an A query for `example.com` over UDP/53 and
waits at most two seconds. It reports the answer count and latency.
If no server is healthy, it exits with an error status.

JSON output for scripts:

```sh
dnsvia list --json
dnsvia status --json
dnsvia doctor --json
```

## Reboot and reconnect

The DNS change is not permanent:

- On reboot, dnsvia's state and DNS change are cleared, and the
  system comes up with its own DNS.
- Profiles in `/etc/dnsvia/profiles` survive reboot.
- With NetworkManager and systemd-resolved, a reconnect or link reset
  may also clear the temporary change.
- With openresolv, the temporary entry lasts until `off` or reboot,
  unless another manager overwrites the result.

To activate again after a reboot:

```sh
sudo dnsvia on home
```

## Uninstalling

Preview the uninstall:

```sh
dnsvia uninstall --dry-run
```

Remove the program and keep the profiles:

```sh
sudo dnsvia uninstall
```

Remove the program and the profiles:

```sh
sudo dnsvia uninstall --purge
```

Uninstall behaviour:

1. If dnsvia is active, it first returns to system DNS.
2. If that return fails, the uninstall stops.
3. The file `/usr/local/bin/dnsvia` is removed.
4. Profiles are deleted only with `--purge`.
5. With `--force`, it continues even if returning to system DNS
   failed; use this only when you have checked the DNS state yourself.

Completion and man page files you created yourself are not removed by
uninstall, because dnsvia did not install them. How to remove them is
in the next sections.

## Shell completion

Installing dnsvia does not create a completion file. The script lives
inside the binary and is printed by the `completions` command. To
enable it, save it once to your shell's completion path.

Profile names are read live from `dnsvia list --names`, so creating a
new profile never requires rebuilding the completion file.

### Bash

```sh
mkdir -p ~/.local/share/bash-completion/completions
dnsvia completions bash > ~/.local/share/bash-completion/completions/dnsvia
```

Open a new terminal, then try:

```sh
dnsvia on h
```

and press Tab. If you have a profile named `home`, it should be
suggested.

Remove it with:

```sh
rm ~/.local/share/bash-completion/completions/dnsvia
```

### Zsh

```sh
mkdir -p ~/.zfunc
dnsvia completions zsh > ~/.zfunc/_dnsvia
```

If `~/.zfunc` is not in `fpath`, add these two lines to `~/.zshrc`.
The `fpath` line must come before `compinit`:

```sh
fpath=(~/.zfunc $fpath)
autoload -Uz compinit && compinit
```

Then open a new terminal and try Tab completion.

Remove it with:

```sh
rm ~/.zfunc/_dnsvia
```

### Fish

```sh
mkdir -p ~/.config/fish/completions
dnsvia completions fish > ~/.config/fish/completions/dnsvia.fish
```

Fish finds the file by itself. Open a new terminal and try Tab
completion.

Remove it with:

```sh
rm ~/.config/fish/completions/dnsvia.fish
```

## The man page

Without installing any extra file:

```sh
dnsvia man | man -l -
```

If you also want `man dnsvia` to work, install the `dnsvia.1` file
from the package once:

```sh
sudo install -m 644 dnsvia.1 /usr/local/share/man/man1/dnsvia.1
man dnsvia
```

Remove it with:

```sh
sudo rm /usr/local/share/man/man1/dnsvia.1
```

## Security at a glance

- The binary is not setuid, and only mutating commands run with
  `sudo`.
- Profiles live in a root-owned directory, so an unprivileged process
  cannot plant a profile that root later activates.
- The profiles and state files are rejected if they are symlinks or
  have the wrong owner or permissions.
- System commands run without a shell, with separate arguments.
- System tool paths are never taken from `PATH`.
- The user's environment is not passed to root-run tools.
- Every external command has a timeout.
- Output from external tools is stripped of control characters before
  printing.
- The program has no external dependencies, and `unsafe` is forbidden
  in its code.
- dnsvia sends no data anywhere. Its only network traffic of its own
  is the DNS query in the `test` command.

## Limitations

- Only openresolv, systemd-resolved, and NetworkManager are
  supported.
- The DNS change does not survive reboot.
- Each profile holds at most three servers, because the Linux
  resolver reads only the first three nameservers.
- A saved profile is plain IPs. A scoped address such as
  `fe80::1%enp12s0` in the system's current DNS is read and kept in
  the snapshot, but it cannot yet be saved as a profile.
- In exclusive mode, DHCP search domains may not be kept; short
  internal names may not resolve.
- With systemd-resolved, only the default-route link changes.
- Returning with systemd-resolved resets all DNS settings on that
  link.
- Returning with NetworkManager discards temporary device changes.
- Profile IPs are readable by local users.

## If something does not work

First run:

```sh
dnsvia doctor
```

It changes nothing, and shows what dnsvia found and which backend it
chose.

Common cases:

- **The DNS manager is unsupported:** dnsvia changed nothing. Keep
  the `doctor` output so the next step can be based on that system.
- **DNS changed outside dnsvia:** `off` stopped on purpose. Look at
  `dnsvia status` first; use `--force` only with full awareness.
- **The change did not survive a reconnect:** with NetworkManager and
  systemd-resolved, that is how a temporary change behaves. Run
  `sudo dnsvia on home` again.
- **The NetworkManager warning next to openresolv:** if the
  openresolv change does not stick, NetworkManager's DNS setting is
  the first place to check.

## Project files

| File | Purpose |
|---|---|
| `README.md` | Quick start and main commands |
| `HOW-IT-WORKS.md` | This document: files, changes, and how it works |
| `DESIGN.md` | Why the architecture decisions were made, and their history |
| `CHANGELOG.md` | Changes in each version |
| `RELEASE.md` | Release build and test checklist |
| `dnsvia.1` | The man page text |
| `install.sh` | Installs the prebuilt binary, or builds from source if there is none |
| `uninstall.sh` | Runs the program's own uninstall |
| `package-release.sh` | Builds the static release package |
| `src/` | The program's Rust code |
