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

The helper refuses symlinked configuration or quirk files, validates
`/etc/facelock/config.toml` and `/etc/facelock/quirks.d/*.toml` before atomic
replacement, preserves `[security.pam_policy]`, and delegates PAM, TPM, setup,
purge, and native package upgrades through fixed-argv invocations of
`/usr/bin/facelock`, `systemctl`, `dnf`, and `apt-get`. When the preview stops
or the window closes, `facelock-gui` disconnects the helper and releases any
active camera stream.

## Management Views

| View | Managed surface |
|---|---|
| **Overview** | Unprivileged enrollment/capability probes, 11-section `status --json` health matrix, daemon restart/stop, `security.disabled` kill switch, and non-interactive `setup` runner |
| **Camera & Enroll** | Live `PreviewDetectFrame` JPEG video stream with detection/similarity overlay, face enrollment, and budget-free `TestAuthenticate` calibration |
| **Enrolled Faces** | Per-user model table (`id`, `label`, `embedder_model`, `device_id`, `key_id`), single-model removal, and user model clear |
| **Hardware & Quirks** | V4L2 camera scan (`[IR]`/`[RGB]`, pixel formats, `modalias`/`node_name`), `[device]` tuning, and local `/etc/facelock/quirks.d/*.toml` quirk builder |
| **Security & Config** | Structured editor for `[recognition]`, `[security]` (anti-spoofing, SSH/lid presence, device coupling, rate limits, `[security.pam_policy]`), `[daemon]`, `[notification]`, and `[polkit]`, plus a validated raw TOML editor |
| **PAM & Lock Screen** | PAM stack inspection (`pam status --all --json`), vendor-override `shadows` indicators, `--allow-sensitive` confirmation for sensitive stacks, and Hyprlock adapter toggles |
| **TPM, Audit & Purge** | TPM 2.0 `seal-key`/`unseal-key`/`unseal-check`/`reseal`/`pcr-baseline`, embedding `encrypt`/`decrypt`, JSONL audit viewer, snapshot image viewer, latency benchmarks, and two-step `data purge --dry-run` / `--allow-destruction` |
| **Updates** | Channel auto-detection, release & repo checks, APT legacy-suite advisories, ONNX model SHA-256 verification against `models/manifest.toml`, SHA-256-verified direct package downloads (`MANIFEST.json`), native `dnf`/`apt-get` upgrades, and post-update daemon verification |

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
