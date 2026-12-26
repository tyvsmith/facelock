use facelock_core::config::DeviceConfig;
use facelock_core::error::{FacelockError, Result};
use facelock_core::traits::CameraSource;
use facelock_core::types::{Frame, IrTextureScale};
use image::ImageReader;
use std::io::Cursor;
use std::time::{Duration, Instant};
use v4l::Device;
use v4l::buffer::Type;
use v4l::io::mmap::Stream;
use v4l::io::traits::CaptureStream;
use v4l::video::Capture;

/// Timeout for V4L2 DQBUF poll. If the camera doesn't produce a frame
/// within this time, capture returns an error instead of blocking forever.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Number of MMAP buffers the capture stream is created with.
///
/// Public because it is not a private tuning knob: a consumer that keeps a
/// stream open between requests (the daemon's warm camera hold, ADR 008 §4)
/// must discard `MMAP_BUFFERS - 1` frames before analyzing anything, since
/// V4L2 leaves exactly that many buffers filled with the frames captured
/// right after the previous request. Reading the count from here is what
/// keeps that discard correct if the buffer depth ever changes.
pub const MMAP_BUFFERS: u32 = 4;

/// Minimum frames sampled on the first non-auth capture to calibrate Y16 ->
/// 8-bit conversion when no quirk supplies a sensor bit depth. Calibrating
/// from a single frame races the camera's own AGC/AE warmup: a dark first
/// frame pins an 8-bit scale that clips every warmed-up 10/12-bit frame to
/// flat white. A short burst gives exposure time to move.
///
/// Authentication rejects unverified Y16 before reaching this burst. Other
/// callers pay it only once per open camera: the daemon's warm hold (ADR 008
/// §4) reuses the `Camera` and therefore its already-pinned conversion scale.
const Y16_CALIBRATION_FRAMES: usize = 8;

/// Wall-clock ceiling on that burst. Frames are already flowing when it runs,
/// so it normally costs a fraction of a second; the budget keeps a stalling
/// camera from stretching the first non-auth capture by `CAPTURE_TIMEOUT`
/// eight times over.
///
/// This bounds when the burst STOPS starting new captures, not when it
/// returns: the check sits at the top of the loop, so a dequeue begun just
/// under the budget can still block for `CAPTURE_TIMEOUT`. Worst case is
/// therefore this budget plus one `CAPTURE_TIMEOUT`, not this budget alone.
const Y16_CALIBRATION_BUDGET: Duration = Duration::from_secs(1);

/// Pixel formats facelock can decode to RGB, in negotiation priority order:
/// IR-native grayscale first, then cheap lossless raw conversions, then MJPG
/// (JPEG decode). Also used by device auto-detection to skip devices (e.g. raw
/// Bayer sensor nodes) that advertise none of these. The order is part of the
/// documented negotiation contract (`docs/contracts.md`).
pub(crate) const DECODABLE_FORMATS: &[&str] = &["GREY", "Y16", "YUYV", "NV12", "MJPG"];

/// V4L2 FourCCs are four characters padded with trailing spaces ("Y16 ").
/// Normalize at every point a FourCC enters facelock so no comparison
/// downstream has to trim.
pub(crate) fn normalize_fourcc(fourcc: v4l::format::FourCC) -> String {
    fourcc.to_string().trim().to_string()
}

/// Index into `available` of the first advertised format in `preferred`
/// priority order. Both lists hold normalized FourCCs.
fn select_format(preferred: &[&str], available: &[String]) -> Option<usize> {
    preferred
        .iter()
        .find_map(|pref| available.iter().position(|f| f == pref))
}

/// A quirk's `format_preference`, dropped when facelock cannot decode it —
/// honoring it would negotiate a format every subsequent capture fails on.
///
/// Trimmed rather than compared raw. `QuirksDb::load_file` already normalizes
/// what it parses, but the shipped `config/quirks.d/00-defaults.toml` writes
/// the PADDED V4L2 spelling (`format_preference = "Y16 "`) for all three
/// RealSense entries — so if that normalization ever regressed, an exact
/// comparison here would silently reclassify every one of them as
/// "undecodable" and drop the preference that picks their IR sensor node.
/// Trimming makes this predicate independent of where the `Quirk` came from
/// (parsed file, `push_quirk_for_test`, or constructed in code).
fn quirk_format_preference(quirk: Option<&Quirk>) -> Option<&str> {
    let pref = quirk.and_then(|q| q.format_preference.as_deref())?.trim();
    if !DECODABLE_FORMATS.contains(&pref) {
        tracing::warn!(
            format = pref,
            "quirk format_preference is not a decodable format — ignoring"
        );
        return None;
    }
    Some(pref)
}

/// True when `quirk` can only have conferred IR authority through its
/// platform keys: `modalias` plus `node_name`, with no USB vendor:product ID
/// pair (a USB-ID match is authoritative without this gate, as before).
fn is_platform_ir_quirk(quirk: &Quirk) -> bool {
    quirk.force_ir == Some(true)
        && quirk.modalias.is_some()
        && quirk.node_name.is_some()
        && !(quirk.vendor_id.is_some() && quirk.product_id.is_some())
}

/// Refuse to open a platform-quirk IR node on a non-mono format.
///
/// Every capture node on an ISYS or CAMSS card shares the parent modalias,
/// and the active seat user can reroute sensors across those nodes through
/// `/dev/media*` and `/dev/v4l-subdev*` without privilege, so a platform
/// quirk names a capture slot, not a sensor. The format negotiated at open
/// is the one piece of evidence tied to what is actually feeding the slot:
/// an IR sensor delivers a mono format. A node that negotiated a colour
/// format behind an IR verdict is not the IR path the quirk described, so
/// it fails closed here rather than letting `require_ir` pass on a colour
/// stream. See `docs/security.md` §A.
fn check_platform_ir_format(
    quirk: Option<&Quirk>,
    is_ir: bool,
    format: &str,
    device_path: &str,
) -> Result<()> {
    let Some(quirk) = quirk.filter(|q| is_platform_ir_quirk(q)) else {
        return Ok(());
    };
    if !is_ir || crate::device::is_ir_typical_fourcc(format) {
        return Ok(());
    }
    Err(FacelockError::Camera(format!(
        "{device_path}: negotiated {format}, which is not a mono format, but the node is IR \
         only by the platform quirk {} — an IR sensor delivers a mono format, so this node \
         is refused as IR; route the IR sensor to it (or set format_preference to its mono \
         format) before authenticating (see docs/security.md)",
        crate::caps::quirk_id(quirk),
    )))
}

/// The Y16 shift implied by a quirk's declared sensor bit depth, if any.
/// A depth the 16-bit container cannot hold is a quirks-file typo rather than
/// hardware truth. Non-auth capture can still calibrate its conversion from
/// frames, but authentication treats that scale as unverified.
fn quirk_y16_shift(quirk: Option<&Quirk>) -> Option<u8> {
    let bit_depth = quirk.and_then(|q| q.y16_bit_depth)?;
    let shift = preprocess::y16_shift_from_bit_depth(bit_depth);
    if shift.is_none() {
        tracing::warn!(
            bit_depth,
            "quirk y16_bit_depth is outside 8..=16 — ignoring for authentication; \
             non-auth capture will calibrate conversion from frames"
        );
    }
    shift
}

/// Scale provenance for the format a camera will actually feed into the IR
/// texture check. The raw quirk value is trusted only when it describes the
/// Y16 container (8..=16); scene calibration never upgrades this state.
pub(crate) fn ir_texture_scale_for_format(format: &str, quirk: Option<&Quirk>) -> IrTextureScale {
    if format != "Y16" {
        return IrTextureScale::NotY16;
    }

    match quirk.and_then(|q| q.y16_bit_depth) {
        Some(bit_depth) if preprocess::y16_shift_from_bit_depth(bit_depth).is_some() => {
            IrTextureScale::VerifiedY16 { bit_depth }
        }
        _ => IrTextureScale::UnverifiedY16,
    }
}

/// Select the format a camera is expected to negotiate, using the same quirk
/// and global priority as [`Camera::open_resolved`].
pub(crate) fn select_format_for_quirk(
    quirk: Option<&Quirk>,
    available: &[String],
) -> Option<usize> {
    let mut preferred: Vec<&str> = Vec::with_capacity(DECODABLE_FORMATS.len() + 1);
    if let Some(fmt_pref) = quirk_format_preference(quirk) {
        preferred.push(fmt_pref);
    }
    preferred.extend_from_slice(DECODABLE_FORMATS);
    select_format(&preferred, available)
}

/// How many frames the calibration burst aims for on this device.
/// `warmup_frames` is the effective warmup — the quirk's when it declares one,
/// else `device.warmup_frames` — i.e. the stated settling period, so the burst
/// is at least that long. It replaces the warmup discard rather than preceding
/// it: callers subtract it through `warmup_discard_count`. The wall-clock
/// budget still bounds it.
fn y16_calibration_frames(warmup_frames: u32) -> usize {
    warmup_frames.max(Y16_CALIBRATION_FRAMES as u32) as usize
}

/// Frames the next capture will spend on the calibration burst before
/// returning one: the full burst while an unverified Y16 scale is still
/// unpinned, nothing otherwise.
fn pending_calibration_frames(format: &str, y16_shift: Option<u8>, burst: usize) -> u32 {
    if format == "Y16" && y16_shift.is_none() {
        burst as u32
    } else {
        0
    }
}

/// Frames still owed to the warmup after a burst that dequeued `burst_frames`.
/// Zero for a burst that ran to its target (which is at least the warmup);
/// the remainder when the wall-clock budget cut it short, so a slow sensor
/// still settles for its full declared warmup.
fn warmup_top_up(burst_frames: usize, warmup_frames: u32) -> usize {
    (warmup_frames as usize).saturating_sub(burst_frames)
}

/// Consecutive failed refresh writes tolerated before disarming refresh for the
/// remainder of the camera session. Tolerates transient USB/ioctl errors while
/// still stopping repeated warnings on a permanently broken control.
const MAX_CONSECUTIVE_REFRESH_FAILURES: u32 = 3;

/// Re-assert a self-clearing IR emitter if its refresh interval has elapsed.
///
/// Called before every frame dequeue, including the Y16 calibration burst and
/// its warmup top-up, so no read happens against an emitter that has already
/// switched itself off. Transient ioctl errors are logged at debug and retried
/// on the next interval; after [`MAX_CONSECUTIVE_REFRESH_FAILURES`] in a row,
/// one warning is logged and refreshing stops for this camera.
fn refresh_emitter(refresher: &mut Option<EmitterRefresher>, device_path: &str) {
    refresh_emitter_at(refresher, device_path, Instant::now());
}

fn refresh_emitter_at(refresher: &mut Option<EmitterRefresher>, device_path: &str, now: Instant) {
    let Some(active) = refresher.as_mut() else {
        return;
    };
    if let Err(e) = active.refresh_at(now) {
        let failures = active.consecutive_failures();
        if failures >= MAX_CONSECUTIVE_REFRESH_FAILURES {
            tracing::warn!(
                "IR emitter refresh failed on {device_path} {failures} times in a row, \
                 no longer refreshing: {e}"
            );
            *refresher = None;
        } else {
            tracing::debug!(
                "IR emitter refresh failed on {device_path} \
                 ({failures}/{MAX_CONSECUTIVE_REFRESH_FAILURES}): {e}"
            );
        }
    }
}

/// Whether the quirk's emitter control may be driven on this node: only when
/// the user asked for it (`device.ir_emitter`) and the node is classified IR.
///
/// A quirk matches by USB ID, so it also matches every other node of the same
/// device. On a camera whose RGB and IR functions share one vendor:product,
/// an explicit RGB `device.path` would otherwise send the IR function's unit
/// and selector to an unrelated control on the RGB function.
fn emitter_allowed(ir_emitter_enabled: bool, node_is_ir: bool) -> bool {
    ir_emitter_enabled && node_is_ir
}

/// Pin a non-auth session's Y16 conversion scale by sampling a burst of frames
/// and taking the brightest sample any of them produced.
///
/// More frames raise the peak toward the sensor's full scale, which is the
/// point of the burst. They do NOT bound it from above: `y16_peak` is an
/// unbounded max over every pixel, so one stuck pixel or one specular IR
/// glint sets it alone. On a 10-bit sensor a pixel latched at 4095 pins
/// shift 4 where 2 was right, and every later frame is scaled down 4x —
/// enough to darken a non-auth preview/enrollment for the whole session.
/// `Y16Calibration::Saturated` only catches the `u16::MAX`
/// endpoint, so that case warns nothing. A quirk's `y16_bit_depth` is the
/// only way to take the scale out of the scene's hands entirely, and the only
/// scale authentication accepts.
///
/// A capture error ends the first capture. It is tempting to tolerate a few
/// and keep sampling, but no `next()` error is transient here: `v4l`'s
/// capture stream advances `arena_index` only on a successful dequeue and re-queues that
/// same index on the following call, so one failed dequeue leaves the buffer
/// queued in the kernel and every later call re-queues it and gets EINVAL.
/// Tolerating errors would therefore trade a hard failure carrying the real
/// message for a `Camera` that returns "Invalid argument" from every capture,
/// having reported a successfully pinned scale on the way out.
///
/// `before_read` runs ahead of every dequeue. The caller uses it to keep a
/// self-clearing IR emitter lit, so the burst does not sample dark frames and
/// pin a scale that clips the illuminated frames that follow.
fn calibrate_y16_shift(
    stream: &mut FrameStream<'_>,
    device_path: &str,
    target: usize,
    before_read: &mut dyn FnMut(),
) -> Result<(u8, usize)> {
    let start = Instant::now();
    let mut peak = 0u16;
    let mut frames = 0usize;

    while frames < target && start.elapsed() < Y16_CALIBRATION_BUDGET {
        before_read();
        match stream.next() {
            Ok(buf) => {
                peak = peak.max(preprocess::y16_peak(buf));
                frames += 1;
            }
            Err(e) => {
                return Err(FacelockError::Camera(format!(
                    "{device_path}: Y16 calibration failed after {frames} frame(s): {e}"
                )));
            }
        }
    }

    if frames == 0 {
        return Err(FacelockError::Camera(format!(
            "{device_path}: Y16 calibration failed: no frame arrived within the \
             calibration budget"
        )));
    }

    // A burst cut short by the wall-clock budget pins the scale from however
    // few frames arrived, and at one frame that is the single-frame AGC race
    // the burst exists to avoid. It was decided on less evidence than
    // intended, and nothing else says so: a mid-range peak off one dark frame
    // takes the `Normal` arm below and logs nothing.
    if frames < target {
        tracing::warn!(
            device = %device_path,
            frames,
            target,
            elapsed_ms = start.elapsed().as_millis() as u64,
            "Y16 calibration burst ended early: pinned the session scale from \
             fewer frames than intended, so the camera's exposure may not have \
             settled. Set the quirk's y16_bit_depth for this device to pin the \
             scale from hardware instead."
        );
    }

    let (shift, verdict) = preprocess::y16_calibration(peak);
    match verdict {
        preprocess::Y16Calibration::LowRange => tracing::warn!(
            device = %device_path,
            peak,
            frames,
            "Y16 scale calibrated to 8-bit: no sample above 255 during calibration. \
             Correct for a true 8-bit sensor, but a covered or unlit camera at open \
             looks identical and makes later frames clip to white. Set the quirk's \
             y16_bit_depth for this device to pin the scale from hardware instead."
        ),
        preprocess::Y16Calibration::Saturated => tracing::warn!(
            device = %device_path,
            peak,
            frames,
            "Y16 calibration saturated the 16-bit container: an IR glint or hot pixel \
             at open pins a scale that darkens every later frame. Set the quirk's \
             y16_bit_depth for this device to pin the scale from hardware instead."
        ),
        preprocess::Y16Calibration::Normal => {}
    }
    tracing::info!(device = %device_path, shift, peak, frames, "Y16 session scale pinned");
    Ok((shift, frames))
}

/// A capture stream on either V4L2 API, behind one frame-reading interface.
/// Most cameras are single-planar (the `v4l` crate's stream); some SoC camera
/// subsystems expose only multi-planar nodes ([`mplane`]).
enum FrameStream<'a> {
    Single(Stream<'a>),
    Multi(mplane::Stream),
}

impl FrameStream<'_> {
    /// The next frame's bytes, waiting up to `CAPTURE_TIMEOUT`.
    fn next(&mut self) -> std::io::Result<&[u8]> {
        match self {
            FrameStream::Single(s) => s.next().map(|(buf, _meta)| buf),
            FrameStream::Multi(s) => s.next_frame(),
        }
    }
}

/// Bytes per row facelock's converters assume for an uncompressed format.
/// `None` for compressed formats, whose `bytesperline` is not a row size.
fn expected_stride(format: &str, width: u32) -> Option<u32> {
    match format {
        "GREY" | "NV12" => Some(width),
        "Y16" | "YUYV" => Some(width * 2),
        _ => None,
    }
}

/// Expand a GREY frame to packed RGB, dropping the row padding an ISP node
/// may add past `width` (`stride` is the delivered bytesperline).
fn grey_to_rgb(buf: &[u8], width: usize, height: usize, stride: usize) -> Result<Vec<u8>> {
    let needed = match height {
        0 => Some(0),
        h => stride.checked_mul(h - 1).and_then(|n| n.checked_add(width)),
    };
    let short = || {
        FacelockError::Camera(format!(
            "GREY frame too short: {} bytes for {width}x{height} (stride {stride})",
            buf.len()
        ))
    };
    if stride < width || needed.is_none_or(|n| buf.len() < n) {
        return Err(short());
    }
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in buf.chunks(stride.max(1)).take(height) {
        let row = row.get(..width).ok_or_else(short)?;
        for &p in row {
            rgb.extend_from_slice(&[p, p, p]);
        }
    }
    Ok(rgb)
}

use crate::ir_emitter;
use crate::ir_emitter::{EmitterRefresher, EmitterXuInfo};
use crate::ir_led::IrLed;
use crate::mplane;
use crate::preprocess;
use crate::quirks::{Quirk, QuirksDb};
use facelock_core::types::CameraCaps;

/// A V4L2 camera for frame capture.
pub struct Camera<'a> {
    stream: FrameStream<'a>,
    width: u32,
    height: u32,
    format: String,
    /// Bytes per row as delivered; larger than the packed row size on ISP
    /// nodes that pad lines (GREY only).
    stride: u32,
    rotation: u16,
    /// Device path, stored for IR emitter cleanup on drop.
    device_path: String,
    /// Whether the IR emitter was activated and should be disabled on drop.
    ir_emitter_active: bool,
    /// Emitter XU info, stored for disable on drop when the quirk ref is gone.
    emitter_xu_info: Option<EmitterXuInfo>,
    /// Re-asserts the emitter from the frame loop, for firmware that clears
    /// the control shortly after each write (`emitter_xu_refresh_ms`). `None`
    /// when the quirk configures no refresh, and cleared after a failed
    /// refresh so one error is logged once rather than per frame.
    emitter_refresher: Option<EmitterRefresher>,
    /// LED class illuminator lit while the camera is open (`device.ir_led`);
    /// switched off on drop.
    ir_led: Option<IrLed>,
    /// Capabilities computed at construction — see `crate::caps` (gap D8).
    caps: CameraCaps,
    /// Y16 -> 8-bit shift. A verified quirk pins it at open; an unverified Y16
    /// leaves it absent until the first non-auth capture calibrates it. Auth
    /// rejects the unverified capability before capture. Once present it is
    /// never recomputed per frame:
    /// a per-frame scale is contrast normalization upstream of the IR texture
    /// check (see `docs/security.md` §1.C).
    ///
    /// Scoped to this `Camera` value, which is what makes it safe under the
    /// daemon's warm camera hold (ADR 008 §4): a hold reuses this same struct,
    /// so the scale it pinned stays pinned; a reopen constructs a new `Camera`
    /// and recalibrates. Nothing carries a scale across a reopen.
    y16_shift: Option<u8>,
    /// Number of frames used if a non-auth caller first captures from an
    /// unverified Y16 stream.
    y16_calibration_frames: usize,
    /// Effective warmup (quirk, else config). Callers subtract a pending burst
    /// from their warmup discard, so a burst the budget cut short tops up to
    /// this itself.
    warmup_frames: u32,
}

impl<'a> Camera<'a> {
    /// Resolve, interrogate and open a camera in one step. If `config.path`
    /// is `None`, auto-detects the best available camera. The matched quirk
    /// and the capabilities both come from the resolution — callers that need
    /// the caps *before* opening (pre-flight gates) use
    /// [`crate::caps::ResolvedCamera`] directly and open from that.
    pub fn open(config: &DeviceConfig, quirks: &QuirksDb) -> Result<Camera<'static>> {
        crate::caps::ResolvedCamera::resolve(config, quirks)?.open(config)
    }

    /// Open a camera device with the given configuration and pre-computed
    /// capabilities (from [`crate::caps::ResolvedCamera`] — the one place
    /// caps are derived, so an arbitrary caller cannot assert caps a device
    /// never demonstrated).
    ///
    /// When a `quirk` is provided, its overrides take precedence:
    /// - `format_preference` is prepended to the format priority list.
    /// - `warmup_frames` replaces `config.warmup_frames`.
    /// - `rotation` replaces `config.rotation`.
    /// - `y16_bit_depth` pins verified Y16 scale, skipping non-auth frame
    ///   calibration.
    pub(crate) fn open_resolved(
        config: &DeviceConfig,
        quirk: Option<&Quirk>,
        caps: CameraCaps,
    ) -> Result<Camera<'static>> {
        let device_path = match config.path {
            Some(ref p) => p.clone(),
            None => {
                let info = crate::device::auto_detect_device()?;
                info.path
            }
        };

        let dev = Device::with_path(&device_path)
            .map_err(|e| FacelockError::Camera(format!("failed to open {device_path}: {e}")))?;

        // Verify VIDEO_CAPTURE capability
        let v4l_caps = dev.query_caps().map_err(|e| {
            FacelockError::Camera(format!("failed to query caps for {device_path}: {e}"))
        })?;
        let mplane_only = mplane::is_mplane_only(&v4l_caps);
        if !mplane_only
            && !v4l_caps
                .capabilities
                .contains(v4l::capability::Flags::VIDEO_CAPTURE)
        {
            return Err(FacelockError::Camera(format!(
                "{device_path}: not a video capture device",
            )));
        }

        // Select format by DECODABLE_FORMATS priority. If a quirk specifies a
        // format_preference, prepend it to the priority list. A device that
        // advertises no decodable format (e.g. a raw Bayer sensor node) fails
        // here with an actionable error.
        let formats: Vec<v4l::FourCC> = if mplane_only {
            mplane::enum_formats(&dev).map(|list| list.into_iter().map(|f| f.fourcc).collect())
        } else {
            dev.enum_formats()
                .map(|list| list.into_iter().map(|f| f.fourcc).collect())
        }
        .map_err(|e| FacelockError::Camera(format!("failed to enum formats: {e}")))?;

        let available: Vec<String> = formats.iter().map(|&f| normalize_fourcc(f)).collect();
        let selected_fourcc = select_format_for_quirk(quirk, &available)
            .map(|idx| formats[idx])
            .ok_or_else(|| {
                FacelockError::Camera(format!(
                    "{device_path}: no decodable pixel format — device advertises [{}] but \
                     facelock supports [{}]. Raw sensor nodes (e.g. Intel IPU6/IPU7) cannot \
                     be used directly; set device.path to a processed camera instead \
                     (see docs/compatibility.md)",
                    available.join(", "),
                    DECODABLE_FORMATS.join(", "),
                ))
            })?;

        // Set format with resolution capped at 640x480, respecting max_height
        let max_h = config.max_height.min(480);
        let max_w = 640u32;

        let fmt = if config.keep_format {
            // The pipeline is configured externally; use it as it stands.
            // Only this branch reads the current format: a multi-plane format
            // left behind by another app must not stop negotiation below.
            let current = if mplane_only {
                mplane::get_format(&dev)
            } else {
                dev.format().map(|f| mplane::Format {
                    width: f.width,
                    height: f.height,
                    fourcc: f.fourcc,
                    stride: f.stride,
                })
            };
            let fmt =
                current.map_err(|e| FacelockError::Camera(format!("failed to get format: {e}")))?;
            if !DECODABLE_FORMATS.contains(&normalize_fourcc(fmt.fourcc).as_str()) {
                return Err(FacelockError::Camera(format!(
                    "{device_path}: keep_format is set but the current format {} is not \
                     decodable",
                    normalize_fourcc(fmt.fourcc)
                )));
            }
            fmt
        } else if mplane_only {
            mplane::set_format(&dev, selected_fourcc, max_w, max_h)
                .map_err(|e| FacelockError::Camera(format!("failed to set format: {e}")))?
        } else {
            let mut want = dev
                .format()
                .map_err(|e| FacelockError::Camera(format!("failed to get format: {e}")))?;
            want.fourcc = selected_fourcc;
            want.width = max_w;
            want.height = max_h;
            let set = dev
                .set_format(&want)
                .map_err(|e| FacelockError::Camera(format!("failed to set format: {e}")))?;
            mplane::Format {
                width: set.width,
                height: set.height,
                fourcc: set.fourcc,
                stride: set.stride,
            }
        };

        let width = fmt.width;
        let height = fmt.height;
        let format_str = normalize_fourcc(fmt.fourcc);
        // The verdict in `caps.is_ir` was formed from the quirk; the format
        // negotiated just now is what the node will actually deliver. A
        // platform-quirk IR node must deliver a mono format or it is not IR.
        check_platform_ir_format(quirk, caps.is_ir, &format_str, &device_path)?;
        let mut caps = caps;
        // A V4L2 driver may negotiate a different FourCC than requested. The
        // open camera's auth boundary must describe what frames actually use,
        // not what interrogation predicted before `VIDIOC_S_FMT`.
        caps.ir_texture_scale = ir_texture_scale_for_format(&format_str, quirk);
        tracing::info!(
            device = %device_path,
            format = %format_str,
            width,
            height,
            "camera format negotiated"
        );

        // The converters index rows by pixel width. ISP devices can pad
        // bytesperline, which would shear every decoded frame silently.
        if let Some(expected) = expected_stride(&format_str, width)
            && fmt.stride != expected
            // Padded GREY rows are repacked in capture_rgb.
            && !(format_str == "GREY" && fmt.stride > expected)
        {
            return Err(FacelockError::Camera(format!(
                "{device_path}: {format_str} bytesperline is {} but facelock expects {expected} \
                     for {width} pixels — padded strides are not supported",
                fmt.stride
            )));
        }

        // Create MMAP stream with `MMAP_BUFFERS` buffers and a capture timeout
        let stream = if mplane_only {
            FrameStream::Multi(
                mplane::Stream::with_buffers(&dev, MMAP_BUFFERS, CAPTURE_TIMEOUT)
                    .map_err(|e| FacelockError::Camera(format!("failed to create stream: {e}")))?,
            )
        } else {
            let mut stream = Stream::with_buffers(&dev, Type::VideoCapture, MMAP_BUFFERS)
                .map_err(|e| FacelockError::Camera(format!("failed to create stream: {e}")))?;
            stream.set_timeout(CAPTURE_TIMEOUT);
            FrameStream::Single(stream)
        };

        // Extract emitter XU info from quirk once for enable, refresh, and Drop.
        let emitter_xu_info = quirk.and_then(EmitterXuInfo::from_quirk);

        // Attempt to enable IR emitter if configured, and only on a node
        // classified IR. This one gate is also what arms the refresher and the
        // disable on drop, so all three act on the IR node alone: a USB-ID quirk
        // also matches the RGB node of the same device, whose unit IDs name
        // different controls. The node is opened once for the initial write,
        // and that descriptor is kept as the refresher's when the quirk sets a
        // refresh interval (see `capture_rgb`).
        let (ir_emitter_active, emitter_refresher) = match emitter_xu_info
            .as_ref()
            .filter(|_| emitter_allowed(config.ir_emitter, caps.is_ir))
        {
            Some(info) => match EmitterRefresher::open_and_enable(&device_path, info) {
                Ok(refresher) => {
                    tracing::info!("IR emitter enabled on {device_path}");
                    if let Some(interval) = info.refresh {
                        tracing::info!(
                            "IR emitter on {device_path} re-asserted every {} ms while streaming",
                            interval.as_millis()
                        );
                    }
                    (true, refresher)
                }
                Err(e) => {
                    tracing::warn!("failed to enable IR emitter on {device_path}: {e}");
                    (false, None)
                }
            },
            None => {
                if config.ir_emitter && emitter_xu_info.is_some() && !caps.is_ir {
                    tracing::info!(
                        "device.ir_emitter is set but {device_path} is not classified as an IR \
                         node; leaving the quirk's emitter control alone"
                    );
                } else if config.ir_emitter && caps.is_ir {
                    tracing::debug!("no controllable IR emitter on {device_path}");
                }
                (false, None)
            }
        };

        let ir_led = config
            .ir_led
            .as_deref()
            .and_then(|spec| match IrLed::on(spec) {
                Ok(led) => {
                    tracing::info!("IR LED {} lit for {device_path}", led.path().display());
                    Some(led)
                }
                Err(e) => {
                    tracing::warn!("failed to light IR LED for {device_path}: {e}");
                    None
                }
            });

        // Pin verified Y16 scale at open. An unverified stream stays
        // uncalibrated until a non-auth caller asks for a frame: auth can then
        // reject negotiated-format drift without capturing calibration data.
        let y16_shift = if format_str == "Y16" {
            match quirk_y16_shift(quirk) {
                Some(shift) => {
                    tracing::info!(device = %device_path, shift, "Y16 session scale from quirk bit depth");
                    Some(shift)
                }
                None => None,
            }
        } else {
            Some(0)
        };
        let warmup_frames = quirk
            .and_then(|q| q.warmup_frames)
            .unwrap_or(config.warmup_frames);
        let y16_calibration_frames = y16_calibration_frames(warmup_frames);

        // Apply quirk overrides for rotation (warmup_frames is handled by the caller
        // since Camera::open doesn't consume warmup frames itself; a pending Y16
        // calibration burst counts toward it via `pending_settle_frames`).
        let rotation = quirk.and_then(|q| q.rotation).unwrap_or(config.rotation);
        if let Some(q) = quirk
            && (q.rotation.is_some() || q.warmup_frames.is_some() || q.format_preference.is_some())
        {
            tracing::info!(
                rotation = ?q.rotation,
                warmup_frames = ?q.warmup_frames,
                format_preference = ?q.format_preference,
                "applied quirk overrides for {device_path}"
            );
        }

        Ok(Camera {
            stream,
            width,
            height,
            format: format_str,
            stride: fmt.stride,
            rotation,
            device_path,
            ir_emitter_active,
            emitter_xu_info,
            emitter_refresher,
            ir_led,
            caps,
            y16_shift,
            y16_calibration_frames,
            warmup_frames,
        })
    }

    /// Capabilities computed at construction. See [`CameraCaps`].
    pub fn capabilities(&self) -> &CameraCaps {
        &self.caps
    }

    /// Return the negotiated pixel format string (e.g. "MJPG", "YUYV", "GREY").
    pub fn format(&self) -> &str {
        &self.format
    }

    /// Capture a single frame with preprocessing (RGB + raw grayscale).
    /// CLAHE is not applied here — callers that need it (e.g. IR texture checks)
    /// should run `preprocess::clahe()` on `frame.gray` themselves.
    pub fn capture(&mut self) -> Result<Frame> {
        let (rgb, width, height) = self.capture_rgb()?;

        // Convert to grayscale (no CLAHE — deferred to callers that need it)
        let gray = preprocess::rgb_to_gray(&rgb, width, height);

        Ok(Frame {
            rgb,
            gray,
            width,
            height,
        })
    }

    /// Capture a frame and return only the RGB data, skipping grayscale
    /// conversion and CLAHE. Use this for preview where no face detection runs.
    pub fn capture_rgb_only(&mut self) -> Result<Frame> {
        let (rgb, width, height) = self.capture_rgb()?;

        Ok(Frame {
            rgb,
            gray: Vec::new(),
            width,
            height,
        })
    }

    /// Internal: capture and convert to RGB, applying downscale and rotation.
    fn capture_rgb(&mut self) -> Result<(Vec<u8>, u32, u32)> {
        if self.format == "Y16" && self.y16_shift.is_none() {
            // Authentication checks `caps.ir_texture_scale` before any
            // capture. This lazy path exists for enrollment/preview/bench
            // conversion only and never upgrades the capability to verified.
            let refresher = &mut self.emitter_refresher;
            let device_path = self.device_path.as_str();
            let (shift, frames) = calibrate_y16_shift(
                &mut self.stream,
                device_path,
                self.y16_calibration_frames,
                &mut || refresh_emitter(refresher, device_path),
            )?;
            self.y16_shift = Some(shift);
            for _ in 0..warmup_top_up(frames, self.warmup_frames) {
                refresh_emitter(&mut self.emitter_refresher, &self.device_path);
                self.stream.next().map_err(|e| {
                    FacelockError::Camera(format!("warmup after Y16 calibration failed: {e}"))
                })?;
            }
        }

        // Keep a self-clearing emitter lit. Every dequeue is preceded by this
        // check (calibration and its top-up above, and the frame below), so the
        // write cadence follows frame consumption.
        refresh_emitter(&mut self.emitter_refresher, &self.device_path);

        // stream.next() uses the v4l built-in poll with CAPTURE_TIMEOUT.
        // If the camera stops producing frames, this returns TimedOut error
        // instead of blocking forever.
        let buf = self
            .stream
            .next()
            .map_err(|e| FacelockError::Camera(format!("capture failed: {e}")))?;

        let rgb: Vec<u8> = match self.format.as_str() {
            "GREY" => grey_to_rgb(
                buf,
                self.width as usize,
                self.height as usize,
                self.stride as usize,
            )?,
            "Y16" => {
                // 16-bit grayscale -> 8-bit at the session-fixed scale, replicated 3x
                let shift = self.y16_shift.ok_or_else(|| {
                    FacelockError::Camera("Y16 conversion scale was not initialized".into())
                })?;
                let gray = preprocess::y16_to_gray(buf, shift);
                let mut rgb = Vec::with_capacity(gray.len() * 3);
                for &p in &gray {
                    rgb.push(p);
                    rgb.push(p);
                    rgb.push(p);
                }
                rgb
            }
            "YUYV" => preprocess::yuyv_to_rgb(buf, self.width, self.height),
            "NV12" => preprocess::nv12_to_rgb(buf, self.width, self.height).ok_or_else(|| {
                FacelockError::Camera(format!(
                    "NV12 frame too short: {} bytes for {}x{}",
                    buf.len(),
                    self.width,
                    self.height
                ))
            })?,
            "MJPG" => {
                let reader = ImageReader::with_format(Cursor::new(buf), image::ImageFormat::Jpeg)
                    .decode()
                    .map_err(|e| FacelockError::Camera(format!("MJPG decode failed: {e}")))?;
                reader.to_rgb8().into_raw()
            }
            other => {
                return Err(FacelockError::Camera(format!(
                    "unsupported format: {other}"
                )));
            }
        };

        let mut width = self.width;
        let mut height = self.height;
        let mut rgb = rgb;

        // Downscale if needed
        if height > self.height {
            let img = image::RgbImage::from_raw(width, height, rgb)
                .ok_or_else(|| FacelockError::Camera("failed to create image for resize".into()))?;
            let aspect = width as f64 / height as f64;
            let new_h = self.height;
            let new_w = (new_h as f64 * aspect) as u32;
            let resized =
                image::imageops::resize(&img, new_w, new_h, image::imageops::FilterType::Triangle);
            width = new_w;
            height = new_h;
            rgb = resized.into_raw();
        }

        // Apply rotation
        if self.rotation != 0 {
            let img = image::RgbImage::from_raw(width, height, rgb).ok_or_else(|| {
                FacelockError::Camera("failed to create image for rotation".into())
            })?;
            let rotated = match self.rotation {
                90 => image::imageops::rotate90(&img),
                180 => image::imageops::rotate180(&img),
                270 => image::imageops::rotate270(&img),
                _ => img,
            };
            width = rotated.width();
            height = rotated.height();
            rgb = rotated.into_raw();
        }

        Ok((rgb, width, height))
    }
}

/// Check if a frame is too dark to process.
///
/// A free function, not a `CameraSource` method: darkness is a property of a
/// frame, and hanging it off the trait was what made the trait non-object-safe
/// (`where Self: Sized`).
///
/// The thresholds are always passed in, from `device.dark_threshold` and
/// `device.dark_pixel_value`. There is deliberately no default-threshold
/// variant: one existed, hardcoding the same 0.6/10 the config defaults to,
/// which is a second source of truth that drifts silently the day those
/// defaults change.
///
/// Uses both a per-pixel threshold check and mean brightness:
/// - If the fraction of pixels below `dark_value` exceeds `threshold`, the frame is dark.
/// - If the mean brightness is below 20.0, the frame is dark (catches uniformly dim frames).
pub fn is_dark_with_config(frame: &Frame, threshold: f32, dark_value: u8) -> bool {
    if frame.gray.is_empty() {
        return false;
    }
    // Per-pixel dark ratio
    let dark_count = frame.gray.iter().filter(|&&p| p < dark_value).count();
    let dark_ratio = dark_count as f32 / frame.gray.len() as f32;
    if dark_ratio >= threshold {
        return true;
    }
    // Mean brightness check (catches uniformly dim frames)
    let sum: u64 = frame.gray.iter().map(|&p| p as u64).sum();
    let mean = sum as f32 / frame.gray.len() as f32;
    mean < 20.0
}

impl Drop for Camera<'_> {
    fn drop(&mut self) {
        // Out first, ahead of the stream and the other fields.
        drop(self.ir_led.take());
        if self.ir_emitter_active
            && let Some(ref xu_info) = self.emitter_xu_info
        {
            match ir_emitter::disable_emitter_with_info(&self.device_path, xu_info) {
                Ok(()) => tracing::debug!("IR emitter disabled on {}", self.device_path),
                Err(e) => {
                    tracing::warn!("failed to disable IR emitter on {}: {e}", self.device_path)
                }
            }
        }
    }
}

impl CameraSource for Camera<'_> {
    fn capabilities(&self) -> &CameraCaps {
        Camera::capabilities(self)
    }

    fn capture(&mut self) -> Result<Frame> {
        Camera::capture(self)
    }

    fn capture_rgb_only(&mut self) -> Result<Frame> {
        Camera::capture_rgb_only(self)
    }

    fn pending_settle_frames(&self) -> u32 {
        pending_calibration_frames(&self.format, self.y16_shift, self.y16_calibration_frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fourccs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn select_format_prefers_priority_order() {
        // Device advertises MJPG and YUYV: YUYV wins (earlier in priority).
        let available = fourccs(&["MJPG", "YUYV"]);
        assert_eq!(select_format(DECODABLE_FORMATS, &available), Some(1));
        // GREY beats everything.
        let available = fourccs(&["MJPG", "YUYV", "GREY"]);
        assert_eq!(select_format(DECODABLE_FORMATS, &available), Some(2));
    }

    #[test]
    fn select_format_picks_nv12_over_mjpg() {
        let available = fourccs(&["MJPG", "NV12"]);
        assert_eq!(select_format(DECODABLE_FORMATS, &available), Some(1));
    }

    #[test]
    fn normalize_fourcc_strips_v4l2_padding() {
        // v4l reports "Y16 " with its FourCC trailing space; every comparison
        // downstream expects the normalized form.
        let available = vec![normalize_fourcc(v4l::format::FourCC::new(b"Y16 "))];
        assert_eq!(available[0], "Y16");
        assert_eq!(select_format(DECODABLE_FORMATS, &available), Some(0));
    }

    #[test]
    fn decodable_formats_negotiation_order_is_pinned() {
        // Changing this order changes the documented negotiation contract —
        // update docs/contracts.md with it.
        assert_eq!(DECODABLE_FORMATS, &["GREY", "Y16", "YUYV", "NV12", "MJPG"]);
    }

    #[test]
    fn grey_to_rgb_replicates_a_packed_frame() {
        let rgb = grey_to_rgb(&[1, 2, 3, 4], 2, 2, 2).unwrap();
        assert_eq!(rgb, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
    }

    #[test]
    fn grey_to_rgb_drops_row_padding() {
        // 2x2 frame delivered with a 4-byte stride (Qualcomm CAMSS pads rows);
        // the last row may stop at the image width.
        let buf = [1, 2, 0xee, 0xee, 3, 4];
        let rgb = grey_to_rgb(&buf, 2, 2, 4).unwrap();
        assert_eq!(rgb, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
    }

    #[test]
    fn grey_to_rgb_rejects_a_short_frame() {
        assert!(grey_to_rgb(&[1, 2, 0, 0, 3], 2, 2, 4).is_err());
        assert!(grey_to_rgb(&[1, 2, 3, 4], 4, 1, 2).is_err());
    }

    #[test]
    fn expected_stride_is_the_row_size_of_uncompressed_formats() {
        assert_eq!(expected_stride("GREY", 640), Some(640));
        assert_eq!(expected_stride("NV12", 640), Some(640));
        assert_eq!(expected_stride("Y16", 640), Some(1280));
        assert_eq!(expected_stride("YUYV", 640), Some(1280));
        assert_eq!(expected_stride("MJPG", 640), None);
    }

    #[test]
    fn select_format_rejects_undecodable_only_device() {
        // Raw Bayer IPU7 node (issue #89): nothing decodable -> None, so
        // Camera::open fails fast instead of negotiating an unusable format.
        let available = fourccs(&["SGRBG10", "SGBRG10"]);
        assert_eq!(select_format(DECODABLE_FORMATS, &available), None);
    }

    #[test]
    fn select_format_quirk_preference_first() {
        let mut preferred = vec!["MJPG"];
        preferred.extend_from_slice(DECODABLE_FORMATS);
        let available = fourccs(&["GREY", "MJPG"]);
        assert_eq!(select_format(&preferred, &available), Some(1));
    }

    fn quirk_with_format(format_preference: &str) -> Quirk {
        Quirk {
            vendor_id: None,
            product_id: None,
            name_pattern: None,
            modalias: None,
            node_name: None,
            force_ir: None,
            emitter_xu_guid: None,
            emitter_xu_selector: None,
            emitter_xu_unit: None,
            emitter_xu_value: None,
            emitter_xu_refresh_ms: None,
            warmup_frames: None,
            format_preference: Some(format_preference.into()),
            y16_bit_depth: None,
            rotation: None,
            notes: None,
        }
    }

    fn platform_ir_quirk() -> Quirk {
        Quirk {
            modalias: Some("auxiliary:intel_ipu6.isys".into()),
            node_name: Some("Intel IPU6 ISYS Capture 0".into()),
            force_ir: Some(true),
            ..quirk_with_format("GREY")
        }
    }

    #[test]
    fn platform_ir_quirk_requires_a_mono_negotiated_format() {
        let quirk = platform_ir_quirk();
        for mono in ["GREY", "Y16", "Y8", "Y10", "Y12"] {
            assert!(
                check_platform_ir_format(Some(&quirk), true, mono, "/dev/video1").is_ok(),
                "{mono} is mono"
            );
        }
        for colour in ["YUYV", "NV12", "MJPG"] {
            let err = check_platform_ir_format(Some(&quirk), true, colour, "/dev/video1")
                .expect_err("a colour format behind a platform IR verdict fails closed");
            let msg = err.to_string();
            assert!(msg.contains(colour), "names the format: {msg}");
            assert!(
                msg.contains("platform:auxiliary:intel_ipu6.isys/Intel IPU6 ISYS Capture 0"),
                "names the quirk: {msg}"
            );
        }
    }

    #[test]
    fn mono_gate_only_applies_to_a_platform_ir_verdict() {
        // No quirk, or a quirk that is not platform-keyed, is untouched: a
        // USB-ID or name-pattern quirk keeps its existing authority.
        assert!(check_platform_ir_format(None, true, "YUYV", "/dev/video0").is_ok());
        let usb = Quirk {
            vendor_id: Some("046d".into()),
            product_id: Some("085e".into()),
            force_ir: Some(true),
            ..quirk_with_format("GREY")
        };
        assert!(check_platform_ir_format(Some(&usb), true, "YUYV", "/dev/video0").is_ok());
        let name = Quirk {
            name_pattern: Some("(?i)generic.*".into()),
            force_ir: Some(true),
            ..quirk_with_format("GREY")
        };
        assert!(check_platform_ir_format(Some(&name), true, "YUYV", "/dev/video0").is_ok());
        // A platform quirk on a node that did not classify IR (force_ir
        // false, or an uncorroborated verdict) has nothing to gate.
        let platform = platform_ir_quirk();
        assert!(check_platform_ir_format(Some(&platform), false, "YUYV", "/dev/video1").is_ok());
        let not_ir = Quirk {
            force_ir: Some(false),
            ..platform_ir_quirk()
        };
        assert!(check_platform_ir_format(Some(&not_ir), true, "YUYV", "/dev/video1").is_ok());
    }

    #[test]
    fn quirk_format_preference_accepts_decodable() {
        let quirk = quirk_with_format("GREY");
        assert_eq!(quirk_format_preference(Some(&quirk)), Some("GREY"));
        assert_eq!(quirk_format_preference(None), None);
    }

    #[test]
    fn quirk_format_preference_accepts_the_padded_v4l2_spelling() {
        // `config/quirks.d/00-defaults.toml` writes `format_preference = "Y16 "`
        // for the three RealSense entries. `QuirksDb::load_file` normalizes it,
        // but this predicate must not DEPEND on that having happened: an exact
        // comparison here would turn a regression in the loader into three
        // silently-dropped IR-sensor preferences plus a misleading "not a
        // decodable format" warning.
        let quirk = quirk_with_format("Y16 ");
        assert_eq!(quirk_format_preference(Some(&quirk)), Some("Y16"));
    }

    #[test]
    fn quirk_y16_shift_uses_declared_bit_depth() {
        let mut quirk = quirk_with_format("Y16");
        quirk.y16_bit_depth = Some(10);
        assert_eq!(quirk_y16_shift(Some(&quirk)), Some(2));
        quirk.y16_bit_depth = Some(16);
        assert_eq!(quirk_y16_shift(Some(&quirk)), Some(8));
    }

    #[test]
    fn quirk_y16_shift_absent_falls_back_to_calibration() {
        // No quirk, and a quirk without the field, both leave non-auth burst
        // calibration in charge without verifying authentication scale.
        assert_eq!(quirk_y16_shift(None), None);
        assert_eq!(quirk_y16_shift(Some(&quirk_with_format("Y16"))), None);
    }

    #[test]
    fn y16_calibration_frames_follows_declared_warmup() {
        // Default burst when the effective warmup is shorter.
        assert_eq!(y16_calibration_frames(0), Y16_CALIBRATION_FRAMES);
        assert_eq!(y16_calibration_frames(2), Y16_CALIBRATION_FRAMES);
        assert_eq!(y16_calibration_frames(1), 8);
        // A longer warmup — a quirk's (RealSense SR300, 10) or a user's
        // `device.warmup_frames` (20) — gets a burst that covers it.
        assert_eq!(y16_calibration_frames(10), 10);
        assert_eq!(y16_calibration_frames(20), 20);
    }

    /// A burst that reached its target owes nothing; one the budget cut short
    /// tops up to the full warmup, never past it.
    #[test]
    fn a_truncated_burst_tops_up_to_the_warmup() {
        assert_eq!(warmup_top_up(y16_calibration_frames(2), 2), 0);
        assert_eq!(warmup_top_up(y16_calibration_frames(20), 20), 0);
        // 15 fps sensor, warmup 20: ~15 frames fit the 1 s budget.
        assert_eq!(warmup_top_up(15, 20), 5);
        assert_eq!(warmup_top_up(1, 2), 1);
    }

    /// Only an unpinned Y16 scale has a burst ahead of its next capture; a
    /// quirk-pinned Y16 and every other format leave the warmup to the caller.
    #[test]
    fn only_an_unpinned_y16_scale_has_calibration_frames_pending() {
        assert_eq!(pending_calibration_frames("Y16", None, 10), 10);
        assert_eq!(pending_calibration_frames("Y16", Some(2), 10), 0);
        assert_eq!(pending_calibration_frames("GREY", Some(0), 10), 0);
        assert_eq!(pending_calibration_frames("YUYV", Some(0), 10), 0);
    }

    #[test]
    fn quirk_y16_shift_ignores_impossible_bit_depth() {
        let mut quirk = quirk_with_format("Y16");
        quirk.y16_bit_depth = Some(24);
        assert_eq!(quirk_y16_shift(Some(&quirk)), None);
        quirk.y16_bit_depth = Some(4);
        assert_eq!(quirk_y16_shift(Some(&quirk)), None);
    }

    #[test]
    fn actual_negotiated_format_controls_y16_texture_scale_provenance() {
        use facelock_core::types::IrTextureScale;

        let mut quirk = quirk_with_format("Y16");
        quirk.y16_bit_depth = Some(12);
        assert_eq!(
            ir_texture_scale_for_format("GREY", Some(&quirk)),
            IrTextureScale::NotY16,
            "a driver that negotiates GREY must not inherit Y16 requirements"
        );
        assert_eq!(
            ir_texture_scale_for_format("Y16", Some(&quirk)),
            IrTextureScale::VerifiedY16 { bit_depth: 12 }
        );

        quirk.y16_bit_depth = Some(17);
        assert_eq!(
            ir_texture_scale_for_format("Y16", Some(&quirk)),
            IrTextureScale::UnverifiedY16,
            "an invalid raw quirk value is provenance, not verification"
        );
    }

    #[test]
    fn quirk_format_preference_ignores_undecodable() {
        // A quirk naming a format facelock cannot decode would otherwise win
        // negotiation and then fail every capture.
        let quirk = quirk_with_format("SGRBG10");
        assert_eq!(quirk_format_preference(Some(&quirk)), None);
    }

    #[test]
    fn all_black_frame_is_dark_with_config() {
        let frame = Frame {
            rgb: vec![0; 30],
            gray: vec![0; 10],
            width: 5,
            height: 2,
        };
        assert!(is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn bright_frame_is_not_dark_with_config() {
        let frame = Frame {
            rgb: vec![128; 30],
            gray: vec![128; 10],
            width: 5,
            height: 2,
        };
        assert!(!is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn custom_threshold_below_cutoff() {
        // 50% dark pixels (5/10), 60% threshold = not dark by ratio
        // but mean = (5*5 + 5*128)/10 = 66.5 > 20 so not dark by mean either
        let mut gray = vec![128u8; 10];
        for p in gray.iter_mut().take(5) {
            *p = 5;
        }
        let frame = Frame {
            rgb: vec![0; 30],
            gray,
            width: 5,
            height: 2,
        };
        assert!(!is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn custom_threshold_above_cutoff() {
        // 70% dark pixels (7/10), 60% threshold = dark by ratio
        let mut gray = vec![128u8; 10];
        for p in gray.iter_mut().take(7) {
            *p = 5;
        }
        let frame = Frame {
            rgb: vec![0; 30],
            gray,
            width: 5,
            height: 2,
        };
        assert!(is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn dim_frame_caught_by_mean_brightness() {
        // All pixels at 15 (above dark_value=10) so ratio=0, but mean=15 < 20
        let frame = Frame {
            rgb: vec![0; 30],
            gray: vec![15; 10],
            width: 5,
            height: 2,
        };
        assert!(is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn empty_gray_is_not_dark_with_config() {
        let frame = Frame {
            rgb: vec![0; 30],
            gray: vec![],
            width: 5,
            height: 2,
        };
        assert!(!is_dark_with_config(&frame, 0.6, 10));
    }

    #[test]
    fn emitter_is_driven_only_on_an_ir_node_that_asked_for_it() {
        assert!(emitter_allowed(true, true));
        // A quirk matches every node of a USB device; the RGB node must be left
        // alone even when the user enabled the emitter.
        assert!(!emitter_allowed(true, false));
        assert!(!emitter_allowed(false, true));
        assert!(!emitter_allowed(false, false));
    }

    /// A refresher aimed at `/dev/null`: opens fine, and the XU ioctl on it
    /// always fails, which is exactly the "write failed" case.
    fn failing_refresher(interval: std::time::Duration) -> Option<EmitterRefresher> {
        let info = EmitterXuInfo {
            xu_unit: 5,
            selector: 2,
            enable_value: 8,
            refresh: Some(interval),
        };
        EmitterRefresher::new("/dev/null", &info).expect("open /dev/null")
    }

    #[test]
    fn repeated_failed_refreshes_disarm_the_refresher() {
        let interval = crate::ir_emitter::MIN_REFRESH_INTERVAL;
        let mut refresher = failing_refresher(interval);
        assert!(refresher.is_some());

        let base = Instant::now();
        // Transient failures below the limit leave the refresher armed.
        for attempt in 1..MAX_CONSECUTIVE_REFRESH_FAILURES {
            refresh_emitter_at(&mut refresher, "/dev/null", base + interval * attempt);
            assert!(
                refresher.is_some(),
                "failure {attempt}/{MAX_CONSECUTIVE_REFRESH_FAILURES} should keep refresher armed"
            );
        }

        // Hitting the consecutive failure limit disarms it.
        refresh_emitter_at(
            &mut refresher,
            "/dev/null",
            base + interval * MAX_CONSECUTIVE_REFRESH_FAILURES,
        );
        assert!(
            refresher.is_none(),
            "consecutive failures at the limit must end refreshing"
        );
        // And a camera with no refresher left is a no-op, not a panic.
        refresh_emitter_at(
            &mut refresher,
            "/dev/null",
            base + interval * (MAX_CONSECUTIVE_REFRESH_FAILURES + 1),
        );
        assert!(refresher.is_none());
    }

    #[test]
    fn a_refresh_that_is_not_due_leaves_the_refresher_in_place() {
        // Not due, so no ioctl is attempted and nothing can fail.
        let mut refresher = failing_refresher(std::time::Duration::from_secs(3600));
        refresh_emitter_at(&mut refresher, "/dev/null", Instant::now());
        assert!(refresher.is_some());
    }

    #[test]
    #[ignore]
    fn camera_open_and_capture() {
        let config = DeviceConfig {
            path: Some("/dev/video0".into()),
            max_height: 480,
            rotation: 0,
            warmup_frames: 5,
            dark_threshold: 0.6,
            dark_pixel_value: 10,
            ir_emitter: false,
            ir_led: None,
            camera_release_secs: 5,
            camera_release_after_success_secs: 0,
            keep_format: false,
        };
        let mut cam = Camera::open(&config, &QuirksDb::load()).expect("failed to open camera");
        let frame = cam.capture().expect("failed to capture frame");
        assert!(frame.width > 0);
        assert!(frame.height > 0);
        assert_eq!(frame.rgb.len(), (frame.width * frame.height * 3) as usize);
        assert_eq!(frame.gray.len(), (frame.width * frame.height) as usize);
    }
}
