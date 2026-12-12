# Architecture

## Overview

Facelock is a face authentication system for Linux PAM. It detects faces via SCRFD, extracts embeddings via ArcFace, and matches against stored models using cosine similarity. Authentication and inference are local: they make no network calls and use no cloud service or telemetry. The separately invoked setup flow may download model files.

## System Diagram

```
┌──────────────────┐     ┌──────────────────────────────────────┐
│  sudo / login    │     │  facelock CLI                          │
│  (PAM stack)     │     │  (enroll, test, list, preview, ...)  │
└────────┬─────────┘     └───────────────┬──────────────────────┘
         │                               │
         │                               │ direct mode (fallback)
         │                               │ or IPC to daemon
    ┌────▼────────────┐                  │
    │  pam_facelock.so  │──────────────────┤
    │  (~2MB cdylib) │                  │
    │                 │                  │
    │  daemon mode:   │                  │
    │  → D-Bus IPC    │          ┌───────▼──────────────┐
    │                 │          │  facelock daemon        │
    │  oneshot mode:  │          │  (persistent process) │
    │  → facelock auth  │          │                       │
    └─────────────────┘          │  ┌─────────────────┐  │
                                 │  │ V4L2 Camera     │  │
                                 │  │ (auto-detected) │  │
                                 │  └────────┬────────┘  │
                                 │           │           │
                                 │  ┌────────▼────────┐  │
                                 │  │ SCRFD Detection  │  │
                                 │  │ → Alignment     │  │
                                 │  │ → ArcFace Embed │  │
                                 │  └────────┬────────┘  │
                                 │           │           │
                                 │  ┌────────▼────────┐  │
                                 │  │ SQLite Store    │  │
                                 │  │ (embeddings)    │  │
                                 │  └─────────────────┘  │
                                 └───────────────────────┘
```

## Crate Dependencies

```
facelock-core (config, types, IPC, traits)
    ├── facelock-camera (V4L2, auto-detect, preprocessing)
    ├── facelock-face (ONNX: SCRFD + ArcFace)
    ├── facelock-store (SQLite)
    ├── facelock-tpm (optional TPM encryption)
    └── facelock-test-support (mocks, dev-only)

facelock-daemon (auth/enroll logic, rate limiter, liveness, audit)
    └── depends on: core, camera, face, store, tpm

facelock-cli (unified binary)
    └── depends on: core, camera, face, store, daemon, tpm

facelock-polkit (Polkit face authentication agent)
    └── depends on: core

facelock-gui-helper (privileged Polkit JSON-RPC helper)
    └── depends on: core

facelock-gui (unprivileged GTK4 desktop control center and update manager)
    └── depends on: core

pam-facelock (PAM module)
    └── depends on: libc, toml, serde, zbus ONLY (no facelock crates)
```

## Mermaid Diagrams

The diagrams below render in GitHub, mdBook, and any Mermaid-capable viewer. They cover the same information as the ASCII diagrams above but add external integrations and the authentication data flow.

### Crate Dependency Graph

```mermaid
graph TD
    subgraph Workspace Crates
        core[facelock-core<br/><i>config, types, errors,<br/>D-Bus interface, traits</i>]
        camera[facelock-camera<br/><i>V4L2 capture, preprocessing</i>]
        face[facelock-face<br/><i>ONNX: SCRFD + ArcFace</i>]
        store[facelock-store<br/><i>SQLite embeddings</i>]
        tpm[facelock-tpm<br/><i>TPM / AES-256-GCM</i>]
        test[facelock-test-support<br/><i>mocks, fixtures</i>]
        daemon[facelock-daemon<br/><i>auth, enroll, rate limit,<br/>liveness, audit</i>]
        cli[facelock-cli<br/><i>unified binary</i>]
        polkit[facelock-polkit<br/><i>Polkit auth agent</i>]
        guihelper[facelock-gui-helper<br/><i>Polkit root helper</i>]
        gui[facelock-gui<br/><i>GTK4 desktop app</i>]
        pam[pam-facelock<br/><i>PAM module cdylib</i>]
    end

    camera --> core
    face --> core
    store --> core
    tpm --> core
    test -.-> core
    polkit --> core
    guihelper --> core
    gui --> core

    daemon --> core
    daemon --> camera
    daemon --> face
    daemon --> store
    daemon --> tpm

    cli --> core
    cli --> camera
    cli --> face
    cli --> store
    cli --> daemon
    cli --> tpm

    pam -. "no facelock crates<br/>(libc, toml, serde, zbus)" .-> pam

    style pam fill:#f9f,stroke:#333
    style core fill:#bbf,stroke:#333
    style daemon fill:#bfb,stroke:#333
    style cli fill:#bfb,stroke:#333
```

### System Data Flow and IPC

```mermaid
flowchart LR
    subgraph Clients
        login[sudo / login<br/><i>PAM stack</i>]
        cliclient[facelock CLI]
    end

    subgraph IPC
        dbus[[D-Bus<br/>system bus]]
    end

    subgraph Daemon["facelock daemon"]
        direction TB
        cam[facelock-camera<br/><i>V4L2 capture +<br/>preprocessing</i>]
        det[facelock-face<br/><i>SCRFD detection +<br/>alignment</i>]
        emb[facelock-face<br/><i>ArcFace embedding</i>]
        st[facelock-store<br/><i>load stored<br/>embeddings</i>]
        match[facelock-core<br/><i>constant-time<br/>cosine match</i>]

        cam --> det --> emb --> st --> match
    end

    subgraph External Systems
        v4l2[(V4L2<br/>camera)]
        onnx[(ONNX<br/>Runtime)]
        sqlite[(SQLite)]
        tpmd[(TPM)]
        sysd[systemd]
        syslog[syslog]
        polkitd[polkit]
    end

    login -->|pam_facelock.so| dbus
    cliclient -->|zbus client| dbus
    dbus --> Daemon

    cam ---|capture| v4l2
    det ---|inference| onnx
    emb ---|inference| onnx
    st ---|query| sqlite
    Daemon ---|optional key sealing| tpmd
    Daemon ---|service activation| sysd
    Daemon ---|audit logging| syslog

    polkitagent[facelock-polkit] --> polkitd
    polkitagent --> dbus

    style dbus fill:#ff9,stroke:#333
    style Daemon fill:#eef,stroke:#339
    style match fill:#bfb,stroke:#333
```

## Face Recognition Pipeline

### Detection (SCRFD)
- Input: grayscale frame after CLAHE enhancement
- Output: bounding boxes + 5-point landmarks (eyes, nose, mouth corners)
- Confidence threshold: `recognition.detection_confidence` (default 0.5)
- NMS threshold: `recognition.nms_threshold` (default 0.4)

### Alignment
- Affine transform from 5 landmarks to canonical positions
- Output: 112x112 aligned face crop
- Uses Umeyama similarity transform

### Embedding (ArcFace)
- Input: 112x112 RGB face crop
- Output: 512-dimensional L2-normalized float32 vector
- Cosine similarity = dot product (since L2-normalized)

### Matching
- Compare live embedding against all stored embeddings for the user
- Accept if best similarity >= `recognition.threshold` (default 0.80)
- Frame variance check: multiple frames must show different embeddings (anti-photo)

## Auth Flow

```
1. Pre-checks (disabled? SSH? lid closed? has models? rate limit? IR?)
2. Load user embeddings from store
3. Capture loop (until deadline):
   a. Capture frame
   b. Skip if dark
   c. Detect faces
   d. For each face: compute best_match against stored embeddings
   e. Track matched frames for variance check
   f. If variance passes (or disabled): return match
4. If timeout: return no_match
```

## Operating Modes

### Daemon Mode
The daemon (`facelock daemon`) runs persistently, holding ONNX models and camera resources in memory. The PAM module and CLI connect via D-Bus system bus. Benefits:
- No per-authentication model load, and no camera reopen when the stream is
  already warm. The reopen a cold attempt pays is hardware-specific — measure
  it with `sudo facelock bench camera-reopen`, which splits it into open,
  STREAMON and warmup
- Camera stays warm after a **failed** attempt for `device.camera_release_secs`
  (default 3), so the retry a miss invites skips the reopen. Success,
  cancellation and errors release it at once — on IR hardware the emitter LED
  goes out with the interaction (ADR 008)
- Single point of resource management

### Oneshot Mode
The PAM module spawns `facelock auth --user X` for each auth attempt. The process loads models, opens camera, runs one auth cycle, and exits. Benefits:
- No background process
- Does not require systemd; it still requires the documented Linux-PAM,
  V4L2, model, and runtime prerequisites

### Direct CLI Mode
The CLI detects whether the daemon is available over the system bus. If it is,
the CLI uses IPC; if daemon mode is configured but unavailable, it warns and
falls back to direct access (opening the camera and loading models inline).
Configured oneshot mode uses direct access without the degraded-fallback
warning. A non-default explicit `--config` also forces direct access, without
probing a daemon that may use different state or security settings. Commands
such as benchmarking, TPM maintenance and oneshot authentication are always
direct; unprivileged capability and enrollment-marker probes use no backend.

## Security Layers

1. **IR enforcement**: IR-classified capture required by default; not sensor attestation
2. **Frame variance**: Matched embeddings must vary; not a video-replay guarantee
3. **Rate limiting**: 5 face-detected authentication failures per user per 60 seconds by default; successful and no-face attempts do not consume this budget
4. **Model integrity**: SHA256 verification at every load
5. **D-Bus security**: System bus policy restricts access
6. **Audit trail**: PAM messages use syslog; structured JSONL auditing is opt-in
7. **Process hardening**: systemd service runs with ProtectSystem=strict, NoNewPrivileges, etc.
