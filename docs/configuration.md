# Configuration Reference

Facelock reads its configuration from `/etc/facelock/config.toml`.
Unprivileged CLI commands may override the path with `FACELOCK_CONFIG`.
Every effective-UID-0 process ignores that environment variable, including
ordinary root CLI commands. Use an explicit `--config` path where the command
supports it, or `/etc/facelock/config.toml`.

All settings are optional. Facelock auto-detects the camera and uses sensible defaults. The annotated config file at `config/facelock.toml` in the repository serves as the canonical example.

## [device]

Camera settings.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `path` | string (optional) | Auto-detect | Camera device path (e.g., `/dev/video2`). Stable `/dev/v4l/by-path/...` and `/dev/v4l/by-id/...` symlinks are accepted. When omitted, Facelock auto-detects the best available camera, preferring IR over RGB. |
| `max_height` | u32 | `480` | Maximum frame height in pixels. Frames taller than this are downscaled to improve processing speed. |
| `rotation` | u16 | `0` | Rotate captured frames. Values: `0`, `90`, `180`, `270`. Useful for cameras mounted sideways. |
| `warmup_frames` | u32 | `2` | Frames to discard immediately after opening the camera to let exposure and gain stabilize. Device quirks may override this. On a Y16 stream with no `y16_bit_depth` quirk, the non-auth calibration burst (at least 8 frames, or this value if larger) is the warmup: a cold open discards the larger of the two, not their sum, and a burst cut short by its 1 s budget still discards up to this value. |
| `dark_threshold` | f32 | `0.6` | Fraction of pixels that must be darker than `dark_pixel_value` before the frame is treated as unusably dark. |
| `dark_pixel_value` | u8 | `10` | Pixel brightness cutoff used by the dark-frame check. |
| `keep_format` | bool | `false` | Use the format already configured on the device instead of negotiating one. Needed for media-controller capture nodes (Intel IPU6/IPU7, Qualcomm CAMSS) whose format is set up with the pipeline (e.g. by `media-ctl`); padded GREY strides are handled. |
| `ir_emitter` | bool | `false` | Attempt to enable a controllable IR emitter when the camera opens. Only needed for hardware that does not auto-enable its IR LED. |
| `ir_led` | string | unset | IR illuminator exposed as an LED class device, given as `/sys/class/leds/<name>`. Lit at full brightness while the camera is open and switched off when it closes. For media-controller pipelines whose illuminator is a separate LED rather than a UVC extension unit (e.g. the Surface Pro 11's `/sys/class/leds/ir:flash`). Any other path fails config validation. |
| `camera_release_secs` | u32 | `3` | Daemon only. Seconds to keep the camera streaming after a **failed** authentication so an immediate retry skips the reopen cost. Cancellation and errors release the camera at once, and so does a success unless `camera_release_after_success_secs` is set. `0` disables the hold entirely (it used to be silently substituted with 5). |
| `camera_release_after_success_secs` | u32 | `0` | Daemon only. Seconds to keep the camera streaming after a **successful** authentication too. `0` (the default) releases it immediately — the interaction is over, and on IR hardware the emitter LED goes out with it. Set it only where privileged actions repeat with no authentication caching in front of them (`sudo` with a zero `timestamp_timeout`, a polkit action without `auth_admin_keep`), so each one is a fresh authentication that would otherwise pay a camera reopen. Failures still use `camera_release_secs`; cancellations and errors always release at once. |

### Hardware quirks

Per-camera overrides live outside `config.toml`, in `[[quirk]]` tables under
`/usr/share/facelock/quirks.d/` (shipped) and `/etc/facelock/quirks.d/`
(local, wins over shipped). The shipped `00-defaults.toml` header lists every
key. A quirk matches a node by one of:

| Keys | Matches | Notes |
|------|---------|-------|
| `vendor_id` + `product_id` | USB cameras, by sysfs `idVendor`/`idProduct` | `force_ir` is authoritative |
| `modalias` + `node_name` | non-USB media-controller nodes (IPU6/IPU7, CAMSS), by `/sys/class/video4linux/videoN/device/modalias` (or `MODALIAS=` in `.../device/uevent`) and `/sys/class/video4linux/videoN/name`, exact | `force_ir` is authoritative; both keys required; never matches a virtual node |
| `name_pattern` | the V4L2 card name, anchored glob | `force_ir = true` needs corroboration by a USB identity or mono-only formats |

See `docs/compatibility.md` for a media-controller example and
`docs/security.md` §A for why each match carries the authority it does.

#### IR emitter keys

With `device.ir_emitter = true`, a matched quirk can tell facelock how to switch
the camera's emitter on through a UVC extension-unit control. Only the unit and
selector are required; the rest tune cameras whose firmware does not behave like
a plain on/off switch.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `emitter_xu_unit` | u8 | unset | Non-zero extension unit ID (`bUnitID` in the camera's UVC descriptor, decimal; UVC reserves `0`) that carries the control. Wins over `emitter_xu_guid`. |
| `emitter_xu_selector` | u8 | unset | Non-zero control selector within that unit (UVC reserves `0`). Required. |
| `emitter_xu_value` | u8 | `1` | Byte written to switch the emitter on. Must be non-zero: `0` is what switches it off. Set it where the control is an intensity level and `1` is too dim to light a face. |
| `emitter_xu_refresh_ms` | u32 | unset | Re-write the enable value this often while the camera is streaming (positive values below 10 are clamped to 10). Set it where the firmware clears the control a few frames after each write. Unset or `0` writes once at open. |
| `emitter_xu_guid` | string | unset | Legacy spelling of `emitter_xu_unit`. **Not matched as a GUID**: only the first dash-separated segment is read, as a non-zero hex number (`"09-..."` is unit 9), and a full UUID does not work. Ignored when `emitter_xu_unit` is set. |

The refresh runs from the frame loop, not a timer, so it re-asserts the emitter
only while frames are being read; the first frame read after the camera has sat
idle (the warm-hold window) triggers an immediate write. Closing the camera
writes `0`. A quirk whose emitter keys cannot work (no selector, selector or
unit `0`, a unit that does not resolve, `emitter_xu_value = 0`) logs a warning
when the quirks load and the emitter is left alone.

The unit and selector come from the camera's UVC descriptor
(`/sys/bus/usb/devices/<bus>-<port>/descriptors`, or `lsusb -v`); a vendor's own
driver usually shows the value and cadence it writes. The emitter gate follows
IR classification (`CameraCaps::is_ir`), so a sibling RGB node that is not
classified IR is left alone even with `device.ir_emitter = true` — a quirk
matches every node of its USB device, and a unit ID can name an unrelated
control on the RGB function. A USB-ID quirk that combines `force_ir = true` with
emitter keys can still classify and write to an RGB node when no sibling
advertises an IR format, so omit `force_ir` when the IR node already classifies
by format.

## [recognition]

Face detection and embedding parameters.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `threshold` | f32 | `0.80` | Cosine similarity threshold for accepting a face match. Must be between 0.0 and 1.0. Higher values are stricter. See the range guide below. |
| `timeout_secs` | u32 | `5` | Maximum seconds to attempt recognition before giving up. Must be > 0. |
| `no_face_timeout_secs` | u32 | `2` | Seconds to keep scanning when **no face at all** has been detected. Once a face is seen, `timeout_secs` takes over — "seen, not matched yet" is the case worth waiting out. An empty-chair attempt ends early and charges no rate-limit budget. Clamped to `timeout_secs` (never an error); `0` disables the early exit. |
| `detection_confidence` | f32 | `0.5` | Minimum confidence for the face detector to report a detection. Lower values detect more faces but increase false positives. |
| `nms_threshold` | f32 | `0.4` | Non-maximum suppression threshold for overlapping detections. |
| `detector_model` | string | `"scrfd_2.5g_bnkps.onnx"` | ONNX detector model filename. Must exist in `daemon.model_dir`. Bundled models are verified against the manifest; custom models require `detector_sha256`. |
| `detector_sha256` | string (optional) | unset | SHA256 for `detector_model`. Required for custom model files. Bundled models use the manifest hash. |
| `embedder_model` | string | `"w600k_r50.onnx"` | ONNX embedder model filename. Must exist in `daemon.model_dir`. Bundled models are verified against the manifest; custom models require `embedder_sha256`. |
| `embedder_sha256` | string (optional) | unset | SHA256 for `embedder_model`. Required for custom model files. Bundled models use the manifest hash. |
| `execution_provider` | string | `"cpu"` | ONNX Runtime execution provider. Values: `"cpu"`, `"cuda"`, `"rocm"`, `"openvino"`. GPU providers require a GPU-enabled ONNX Runtime package installed on the system. |
| `threads` | u32 | `4` | Number of CPU threads for ONNX inference. |

### Threshold range guide (ArcFace cosine similarity)

| Range | Description |
|-------|-------------|
| 0.30 -- 0.50 | Very loose -- high false accept rate, not recommended |
| 0.50 -- 0.65 | Loose -- convenient but may accept similar-looking people |
| 0.65 -- 0.80 | Balanced -- good for most setups, low false accept rate |
| 0.80 -- 0.90 | Strict -- rarely accepts wrong person, may reject on bad angles |
| 0.90+ | Very strict -- may require near-ideal lighting and pose |

Run `sudo facelock test` to see your similarity scores, then set the threshold below your typical match score with some margin. Exit zero alone is not a match verdict; inspect the output.

### Model tiers

| Tier | Detector | Embedder | Total size | Notes |
|------|----------|----------|------------|-------|
| Standard | `scrfd_2.5g_bnkps.onnx` (3MB) | `w600k_r50.onnx` (166MB) | ~170MB | Fast, good accuracy (default) |
| Balanced | `scrfd_2.5g_bnkps.onnx` (3MB) | `glintr100.onnx` (249MB) | ~252MB | ~15-30ms slower, better recognition |
| High accuracy | `det_10g.onnx` (17MB) | `glintr100.onnx` (249MB) | ~266MB | ~40-50ms slower, best accuracy |

Run `sudo facelock setup` to select a model tier interactively and download the required models.
If you point `detector_model` or `embedder_model` at a custom file, you must also set the matching SHA256 so the daemon can verify it at load time.

## [daemon]

Controls how the PAM module reaches the face engine.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `mode` | string | `"daemon"` | `"daemon"` connects to a persistent daemon via D-Bus system bus (models stay loaded; only a cold attempt pays a camera reopen — measure it with `sudo facelock bench camera-reopen`). `"oneshot"` spawns `facelock auth` per PAM call (slower: model load on every call, no background process). |
| `model_dir` | string | `"/var/lib/facelock/models"` | Directory containing ONNX model files. An explicitly configured value is honored verbatim and never rewritten. |
| `idle_timeout_secs` | u64 | `0` | Shut down the daemon after this many idle seconds. `0` means never. Useful with D-Bus activation. |

## [storage]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `db_path` | string | `"/var/lib/facelock/facelock.db"` | SQLite database for face embeddings. File permissions should be 600, owned by `root:root`. |

## [security]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `disabled` | bool | `false` | Disable face authentication entirely. PAM returns IGNORE, falling through to the next auth method. |
| `abort_if_ssh` | bool | `true` | `true` skips face auth when the calling process is inside a remote (SSH) login session: the PAM module and one-shot helper read the caller's SSH environment, and daemon `Authenticate` — root callers such as `sudo` included — checks the caller's logind session through its D-Bus ProcessFD. Local callers are unaffected even while SSH sessions to the machine are open, and a session-less caller under the user manager (KDE `kscreenlocker`, Quickshell, `systemd-run --user`) is accepted while its user has an active local session (see [security](security.md)). Set `false` on headless machines, or to use camera auth for `sudo` inside your own SSH sessions; it skips the daemon's ProcessFD/PID/logind/unit lookup. This is the only SSH-related key. |
| `abort_if_lid_closed` | bool | `true` | Refuse face auth when the laptop lid is closed (camera blocked). PAM and one-shot read the lid in the calling process: closed means any `/proc/acpi/button/lid/*/state` reports `closed`, whatever the firmware names the device, and no lid device counts as open. Daemon `Authenticate` reads logind's `LidClosed` instead (`/proc/acpi` is outside its sandbox under systemd), falls back to procfs where procfs can see a lid, and refuses only when neither source can answer — set `false` on a host with neither. Also set `false` for a docked laptop using an external camera with the lid shut. |
| `require_ir` | bool | `true` | Require an IR camera for authentication. RGB cameras are trivially spoofed with a printed photo. Only set to `false` for development/testing. |
| `require_frame_variance` | bool | `true` | Require multiple frames with different embeddings before accepting. Defends against static photo attacks. |
| `frame_variance_max_similarity` | f32 | `0.985` | Maximum cosine similarity allowed between consecutive matched frames in the sliding window. Lower is stricter. Passive anti-photo check only; it does not stop video replay. |
| `ir_texture_min_stddev` | f32 | `10.0` | Minimum raw-grayscale standard deviation for the IR texture check. Applied only to IR frames; lower values reduce false rejects and higher values are stricter. |
| `require_landmark_liveness` | bool | `false` | Require landmark movement between frames to pass liveness check. Detects static images by tracking facial landmark positions across frames. Experimental; off by default. |
| `landmark_displacement_px` | f32 | `1.5` | Minimum pixel displacement for a landmark to count as "moving" between frames. Only used when `require_landmark_liveness` is true. |
| `landmark_min_moving` | u32 | `3` | Number of facial landmarks (out of 5) that must show movement to pass the liveness check. Only used when `require_landmark_liveness` is true. |
| `suppress_unknown` | bool | `false` | Suppress warnings for unknown users (users with no enrolled face). |
| `min_auth_frames` | u32 | `3` | Minimum number of matching frames required before accepting. Only applies when `require_frame_variance` is true. |
| `bind_templates_to_device` | bool | `true` | Couple each template to the camera that enrolled it. At auth, a template whose enrolling camera does not match the live one at `device_match_granularity` is skipped, so a swapped-in camera falls through to password. Advisory: VID:PID is forgeable by a programmable USB device. |
| `device_match_granularity` | string | `"model"` | `"model"` compares VID:PID; `"unit"` also requires a matching serial. Enrollment at `"unit"` on a camera with no non-empty serial, or with no full vendor:product identity, is refused before any template is written, whether or not `bind_templates_to_device` is on. |
| `bind_legacy_templates` | bool | `true` | Let templates with no device id (pre-coupling rows, or cameras with no readable USB identity) authenticate, with a log line suggesting re-enrollment. `false` requires every template to carry a matching id, and (with `bind_templates_to_device` on) refuses enrollment on a camera with no readable USB identity, since its NULL row could never authenticate. |
| `bind_device_aad` | bool | `false` | Hard device binding: fold the enrolling camera's device id into the AES-GCM AAD so a template cannot be decrypted under another camera. Opt-in only; needs an active encryption method. Enrollment on a camera with no usable USB identity is refused before any template is written. Templates with no device id still authenticate and are reported as `unbound (re-enroll to bind)` by `facelock list` and `facelock status`; templates with a device id sealed before enabling fail to decrypt until re-enrolled; so do all hard-bound templates if the flag is later turned off. Inert under `encryption.method = "none"`. See `docs/security.md`. |
| `allow_plaintext` | bool | `false` | Permit enrollment with `encryption.method = "none"`. Plaintext storage is refused unless this is explicitly enabled. |

### [security.rate_limit]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `max_attempts` | u32 | `5` | Maximum face-detected authentication failures per user per window; successful and no-face attempts do not consume this budget. |
| `window_secs` | u64 | `60` | Rate limit window in seconds. |

### [security.pam_policy]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `allowed_services` | list of strings | `[]` | If non-empty, only these PAM services may use facelock. |
| `denied_services` | list of strings | `[]` | PAM services that must always skip facelock, even if otherwise allowed. |

## [notification]

Controls how authentication feedback is delivered.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `mode` | string | `"terminal"` | Notification mode. `"off"` -- no notifications. `"terminal"` -- PAM text prompts only. `"desktop"` -- desktop popups only (via D-Bus/notify-send). `"both"` -- terminal and desktop. |
| `notify_prompt` | bool or string | `"on"` | Show prompt when scanning starts ("Identifying face..."). |
| `notify_on_success` | bool or string | `"on"` | Notify on successful face match. |
| `notify_on_failure` | bool or string | `"off"` | Notify on failed face match. |

Each event accepts `true`/`"on"` (show even when the PAM caller requests silence),
`false`/`"off"` (never show), or `"system"` (show unless the caller supplies
`PAM_SILENT`). Channel selection still applies; `mode = "off"` disables all
feedback. Settings can mix booleans and strings without migration. Omitted
values retain the defaults above.

Sudo enables `pam_silent` by default on current versions. Use `"system"` for
quiet sudo authentication, or `true`/`"on"` for facelock feedback without changing
sudoers. This does not change sudo's `-n` authentication policy or detect scripts.
Desktop notifications currently come from the daemon; oneshot authentication
provides PAM conversation feedback only.

Saved configurations serialize event policies as strings. Upgrade all components
that read the configuration before using strings; older versions accept only
booleans. To roll back, replace `"on"`/`"off"` with `true`/`false` and explicitly
choose a boolean behavior for any `"system"` values before downgrading.

## [snapshots]

Save camera snapshots on auth attempts for debugging or auditing.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `mode` | string | `"off"` | `"off"` -- never save. `"all"` -- every attempt. `"failure"` -- failed auth only. `"success"` -- successful auth only. |
| `dir` | string | `"/var/log/facelock/snapshots"` | Directory for snapshot JPEG images. |

## [encryption]

Controls how face embeddings are encrypted at rest.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `method` | string | `"keyfile"` | `"keyfile"` -- AES-256-GCM with a root-only key file. `"tpm"` -- AES-256-GCM with a TPM-sealed key. `"none"` -- plaintext, refused unless `security.allow_plaintext = true`. |
| `key_path` | string | `"/etc/facelock/encryption.key"` | Path to AES-256-GCM key file for `keyfile` method. |
| `sealed_key_path` | string | `"/etc/facelock/encryption.key.sealed"` | Path to TPM-sealed AES key for `tpm` method. |

With `method = "tpm"`, the 32-byte AES key is sealed by the TPM at rest. At daemon startup, the key is unsealed and held in memory. Embeddings use the same AES-256-GCM format as `keyfile` — no re-encryption needed when migrating between methods. The root-gated migration commands are `sudo facelock tpm seal-key` (keyfile → tpm) and `sudo facelock tpm unseal-key` (tpm → keyfile). `seal-key` requires the plaintext key to exist and refuses to overwrite a sealed key; `unseal-key` requires the sealed key and refuses to overwrite a plaintext key. Each command updates `encryption.method` only after writing the destination key.

## [polkit]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `face_eligible_actions` | list of strings | `["org.freedesktop.login1.lock-sessions"]` | Polkit action IDs for which the optional Facelock agent may offer face authentication. All other actions are declined so another agent can handle them. An empty list disables face eligibility. |

## [pam]

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `config_dirs` | list of strings | `["/etc/pam.d", "/usr/lib/pam.d"]` | PAM service lookup order. The first directory is the only writable override directory; later directories are read-only vendor roots. |

## [audit]

Structured audit logging of authentication events.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `enabled` | bool | `false` | Enable structured audit logging to JSONL file. |
| `path` | string | `"/var/log/facelock/audit.jsonl"` | Path to the audit log file. |
| `rotate_size_mb` | u32 | `10` | Rotate the log file when it exceeds this size (in MB). |

## [tpm]

TPM 2.0 settings for sealing the AES encryption key. These settings apply when `encryption.method = "tpm"`.

| Key | Type | Default | Description |
|-----|------|---------|-------------|
| `seal_database` | bool | `false` | Seal the SQLite database file with the TPM key in addition to the encryption key. |
| `pcr_binding` | bool | `false` | Bind sealed key to boot state (PCR values). |
| `pcr_indices` | list of u32 | `[0, 1, 2, 3, 7]` | PCR registers to verify on unseal. |
| `tcti` | string | `"device:/dev/tpmrm0"` | TPM Communication Interface. |
