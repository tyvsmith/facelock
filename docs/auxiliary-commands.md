# Auxiliary Commands

The workspace builds five executables outside the unified `facelock` command
tree. They do not inherit `facelock`'s global flags, privilege dispatcher, or
output contracts.

## `facelock-bench`

`facelock-bench` is a developer benchmark binary. Current Debian, RPM, Arch,
and release artifact paths do not install or publish it; the Nix derivation's
workspace-wide install result has not been established as a delivery contract.
Build it from a checkout and run the resulting path explicitly:

```bash
cargo build --release --bin facelock-bench
target/release/facelock-bench --help
```

After providing a configuration, models, camera access, and any per-command
prerequisites in the table below, for example:

```bash
target/release/facelock-bench camera-reopen --iterations 10
```

It has exactly eight verbs:

| Command | Measurement | Additional prerequisite |
|---------|-------------|-------------------------|
| `facelock-bench cold-auth` | model load, camera/store open and captures until first detected face or timeout; config loading precedes the timer | plaintext enrolled templates |
| `facelock-bench warm-auth` | ten captures and matches with models loaded | plaintext enrolled templates |
| `facelock-bench preview` | camera capture and face processing (detection and embedding) | camera and models |
| `facelock-bench enrollment` | five capture-and-embed snapshots, without storing them | camera and models |
| `facelock-bench model-load` | detector and embedder load | models |
| `facelock-bench calibrate` | ten live captures compared with the current user's enrolled templates, sweeping thresholds from 0.20 through 0.80 toward a 90% match rate | camera, models and current-user plaintext enrollment; it does not estimate false-accept rates |
| `facelock-bench camera-reopen` | open, STREAMON, warm-up and total reopen latency | camera; optional `--iterations <N>`, default `5` |
| `facelock-bench report` | environment plus model-load, preview and enrollment-snapshot timings; warm and approximate cold-auth timings when plaintext templates exist | camera, models and a readable database; templates are optional for timing |

There are no `--config`, `--quiet`, `--verbose`, `--json`, or `--user` options
and no automatic root gate. `FACELOCK_CONFIG` selects the configuration only
for a non-root process; effective-UID-0 processes ignore it and read the fixed
default. Access to the default root-owned database and many camera devices may
still require privileges.

This older standalone path reads only plaintext embedding rows. It cannot
benchmark the current default encrypted (`keyfile`) store. Do not turn off
encryption on a real enrollment merely to use it; prefer the supported
`sudo facelock bench ...` commands, which understand the configured store and
apply a consistent root gate.

Where a verb needs a user, `facelock-bench` reads `USER`, then `LOGNAME`, then
uses the literal name `unknown`. It does not use `--user`, `SUDO_USER`,
`DOAS_USER`, or a UID lookup. Running it through `sudo` therefore commonly
selects `root`, not the invoking desktop user. Measurement reports go to
stdout; diagnostics go to stderr. `RUST_LOG` controls diagnostic filtering.

These measurements do not run PAM/daemon policy, rate limiting or liveness
checks, and a missed timing target or non-match does not itself fail the
command. `report` approximates cold authentication by reloading models and
capturing once on its already-open camera; it does not run the standalone
`cold-auth` loop, `calibrate` or `camera-reopen`. Its model-pack and build labels
are fixed text rather than detected metadata.
The ordinary capture paths open with an empty quirks database; `camera-reopen`
loads the real quirks database for its reopen measurement.

## `facelock-polkit-agent`

`facelock-polkit-agent` is an experimental session service, not a CLI. It has
no options or subcommands. In particular, do **not** run it with `--help` or
`--version`: those strings are not parsed and the process will instead connect
to D-Bus and start the agent.

The binary needs all of the following:

- a working system D-Bus and polkit authority
- the user's session D-Bus
- a usable Facelock daemon and enrollment
- a valid local session ID in `XDG_SESSION_ID` for registration
- an action ID listed in `[polkit].face_eligible_actions`

It reads the ordinary configuration as the session user. If that load fails,
it uses the restrictive default allowlist containing only
`org.freedesktop.login1.lock-sessions`. `LANG` supplies the registration
locale, with `en_US.UTF-8` as the fallback. If `XDG_SESSION_ID` is missing, the
binary submits the literal string `auto`; it does not resolve a session ID
itself. Registration must succeed before the agent can handle requests.

Packages may install the executable, but they intentionally do not install an
autostart entry. A desktop-session integrator that has tested the agent can use
this shape in `~/.config/autostart/org.facelock.AuthAgent.desktop`:

```ini
[Desktop Entry]
Type=Application
Name=Facelock polkit authentication agent
Exec=facelock-polkit-agent
OnlyShowIn=ExampleDesktop;
X-GNOME-Autostart-enabled=true
```

Replace `ExampleDesktop` with the desktop identifier or remove `OnlyShowIn`
only after testing the session's agent selection. Polkit permits one
authentication agent per session. Registering this experimental agent can
displace the desktop's password agent; when Facelock declines or fails, that
can produce a denial instead of a password dialog. Keep a recovery path and do
not deploy it as a universal replacement. The internal
`FACELOCK_POLKIT_SKIP_REGISTER` test hook is not a supported user setting.

For per-action policy and the fallback limitation, see
[`contracts.md`](contracts.md#polkit-agent-semantics). For build, test and maintenance
commands, see [`developer-commands.md`](developer-commands.md).

## `facelock-synth-face`

`facelock-synth-face` is a test fixture writer, built from
`facelock-test-support`. No package installs it. It takes one argument, an
output directory, and writes the loopback tier's synthetic face sequence as
raw video: `ir.y8` (640x480 GREY, 24 frames back to back), `rgb.yuyv` (the
same frames as YUYV 4:2:2 with neutral chroma) and `frame-00.pgm` (the first
frame, for a look). The output is deterministic: the same bytes on every host.

```bash
cargo run -p facelock-test-support --bin facelock-synth-face -- /tmp/synth
```

The face is drawn procedurally and is nobody's (`test/loopback/NOTICE.md`).
`test/loopback/run-loopback-tier.sh` runs the binary itself; the only reason
to run it by hand is to inspect a frame. Exit 2 means the argument is
missing, exit 1 that the directory could not be written.

## `facelock-gui`

`facelock-gui` is an unprivileged GTK4 desktop control center and update
manager built from `crates/facelock-gui` (requires GTK 4 development headers at
compile time). It runs as the logged-in desktop user, calls unprivileged probes
directly (`facelock capabilities --json`, `facelock is-enrolled --json`,
`facelock pam status --all --json`, `facelock hyprlock status`), checks
GitHub Releases and distro repository metadata without privileges, and delegates
administrative actions to `facelock-gui-helper` via `pkexec`.

```bash
just build-gui
target/release/facelock-gui
```

## `facelock-gui-helper`

`facelock-gui-helper` is the privileged JSON-RPC helper invoked by
`facelock-gui` via `pkexec /usr/libexec/facelock-gui-helper` under the
`org.facelock.Manage` Polkit policy (`polkit/org.facelock.Manage.policy`). It
requires effective UID 0, refuses symlinked configuration or quirk targets,
validates `Config` changes before atomic writes, and delegates PAM, TPM, setup,
purge, and native package upgrades through typed, fixed-argv commands without a
shell.
