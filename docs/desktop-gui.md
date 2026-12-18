---
noteId: "7e8da0d0f67a11f1aafe99ce3845d49b"
tags: []

---

# Desktop Control Center (`facelock-gui`)

Facelock includes an optional GTK4 desktop application (`facelock-gui`) and a
scoped PolicyKit helper (`facelock-gui-helper`) for managing every subsystem
graphically without running a GUI toolkit as root.

## Privilege Separation

- **`facelock-gui`** runs unprivileged as the logged-in desktop user. It
  executes unprivileged CLI probes (`facelock capabilities --json`,
  `facelock is-enrolled --json`, `facelock pam status --all --json`,
  `facelock hyprlock status`) and checks GitHub Releases and distribution
  repository metadata over HTTPS without privileges.
- **`facelock-gui-helper`** runs as effective UID `0` via `pkexec` under
  `polkit/org.facelock.Manage.policy` (`org.facelock.Manage`,
  `/usr/libexec/facelock-gui-helper`). Requests arrive over stdin/stdout as
  strongly typed JSON-RPC messages (`facelock_core::gui_protocol`), never shell
  command strings.

The helper refuses symlinked configuration or quirk files, merges structured
section patches (`SaveConfigPatch`) onto validated on-disk configuration while
preserving `[security.pam_policy]`, refuses structured overwrites when
`/etc/facelock/config.toml` has syntax errors, copies downloaded `.rpm`/`.deb`
packages into a root-owned `0700` staging directory while re-verifying SHA-256
digests, and delegates PAM, TPM, setup, purge, and native package upgrades
through fixed-argv invocations of `/usr/bin/facelock`, `systemctl`, `dnf`, and
`apt-get`. When the preview stops or the window closes, `facelock-gui`
closes the helper pipe and releases any active camera stream.

## Management Sections

`facelock-gui` uses a single-screen layout designed for everyday Linux desktop
use, keeping advanced configuration and diagnostics neatly collapsed:

| Section | Managed surface |
|---|---|
| **Face Unlock** | Status summary, quick enable/pause switch (`security.disabled`), and inline guided `setup` wizard |
| **Camera & Face Unlock** | Live `PreviewDetectFrame` camera stream with face detection box, `TestAuthenticate` unlock test, and face enrollment |
| **Saved Faces** | Enrolled face list for the current user, single-face removal, and clear-all action |
| **Where Face Unlock Works** | Toggle switches for common PAM services (`sudo`, `polkit-1`), Hyprlock lock-screen toggle, and an expander for custom PAM services (`pam status --all --json`) |
| **Software Updates** | Distro channel detection, upstream release checks, release notes, ONNX model `manifest.toml` checksums, and SHA-256-verified `dnf`/`apt-get` upgrades |
| **Advanced Settings & Diagnostics** | Collapsed expander with recognition/security tuning, V4L2 camera scan and `/etc/facelock/quirks.d/*.toml` editor, raw `config.toml` editor, daemon controls, health check, TPM 2.0 actions, unlock logs/snapshots, speed tests, and bounded data purge |

## Build & Run

Requires GTK 4 development headers (`gtk4 >= 4.12`) alongside the workspace
prerequisites:

```bash
just build-gui
```

Install the built binaries, Polkit policy, and desktop entry with
`sudo just install-files` (or install `/usr/bin/facelock-gui`,
`/usr/libexec/facelock-gui-helper`,
`/usr/share/polkit-1/actions/org.facelock.Manage.policy`, and
`/usr/share/applications/org.facelock.facelock-gui.desktop`), then launch:

<!-- docs-example: desktop GUI launcher -->
```text
facelock-gui
```
