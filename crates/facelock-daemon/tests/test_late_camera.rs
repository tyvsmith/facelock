//! A camera that could not be interrogated when the daemon started is asked
//! again before each authentication, so a capture node that appears a moment
//! later (a media-controller pipeline a udev rule finishes wiring after the
//! daemon is up) does not fail `require_ir` until a restart.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use facelock_core::config::Config;
use facelock_core::types::CameraCaps;
use facelock_daemon::cancel::CancelToken;
use facelock_daemon::handler::{
    AuthIntent, DaemonResponse, DeviceProbe, Handler, ProbeBackoff, ProbedDevice,
};
use facelock_daemon::rate_limit::RateLimiter;
use facelock_store::FaceStore;
use facelock_test_support::fixtures;
use facelock_test_support::{MockCamera, MockFaceEngine};

/// See `test_authenticate_ssh_gate.rs`: named for `clippy::type_complexity`.
type MockCameraFactory = Box<dyn Fn(&Config) -> Result<MockCamera, String> + Send + Sync>;

fn config() -> Config {
    Config::parse(
        r#"
[recognition]
threshold = 0.45
timeout_secs = 1

[security]
require_ir = true
require_frame_variance = false
require_landmark_liveness = false
abort_if_ssh = false
abort_if_lid_closed = false

[encryption]
method = "none"

[audit]
enabled = false
"#,
    )
    .unwrap()
}

/// What the probe reports on a given call.
#[derive(Clone, Copy)]
enum Answer {
    /// The device cannot be queried yet.
    Missing,
    /// The device answers, but not as IR (its pipeline is not set up yet).
    NotIr,
    /// The device answers as IR.
    Ir,
}

/// A handler built with the non-IR caps the daemon falls back to, and a
/// probe that answers `script[n]` on its n-th call (the last entry repeats).
/// No backoff between probes, so every refused attempt asks; the default
/// backoff has its own test.
fn handler(script: &[Answer], calls: Arc<AtomicUsize>) -> Handler<MockCamera, MockFaceEngine> {
    handler_with(config(), script, calls)
        .with_device_probe_backoff(ProbeBackoff::new(Duration::ZERO, Duration::ZERO))
}

fn handler_with(
    config: Config,
    script: &[Answer],
    calls: Arc<AtomicUsize>,
) -> Handler<MockCamera, MockFaceEngine> {
    let emb = fixtures::known_embedding(1);
    let store = FaceStore::open_memory().unwrap();
    store
        .add_model("alice", "front", &emb, "test-embedder")
        .unwrap();
    let rate_limiter = RateLimiter::new(
        config.security.rate_limit.max_attempts,
        config.security.rate_limit.window_secs,
    );
    let factory: MockCameraFactory = Box::new(|_| Ok(MockCamera::bright(64, 64, 60)));
    let script = script.to_vec();
    let probe: DeviceProbe = Box::new(move || {
        let call = calls.fetch_add(1, Ordering::SeqCst);
        let answer = script[call.min(script.len() - 1)];
        let is_ir = match answer {
            Answer::Missing => return None,
            Answer::NotIr => false,
            Answer::Ir => true,
        };
        Some(ProbedDevice {
            name: "late camera".into(),
            caps: CameraCaps {
                is_ir,
                ..Default::default()
            },
            warmup_frames_override: None,
        })
    });
    Handler::new(
        config,
        MockFaceEngine::one_face(emb),
        store,
        rate_limiter,
        CameraCaps::default(),
        Some(factory),
        None,
    )
    .unwrap()
    .with_device_probe(probe)
}

/// The tests in this binary run one at a time. The journal test captures
/// `tracing` with a thread-local subscriber, and the same callsites firing
/// on other test threads with no subscriber race it: the capture then comes
/// back empty now and then.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn ir_refused(response: &DaemonResponse) -> bool {
    matches!(response, DaemonResponse::Error { message } if message.contains("IR camera required"))
}

fn authenticate(handler: &mut Handler<MockCamera, MockFaceEngine>, user: &str) -> DaemonResponse {
    handler.handle_authenticate(user.into(), AuthIntent::Test, &CancelToken::new())
}

#[test]
fn a_camera_that_appears_after_startup_passes_the_ir_gate() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler(&[Answer::Missing, Answer::Ir], Arc::clone(&calls));

    let first = authenticate(&mut handler, "alice");
    assert!(
        ir_refused(&first),
        "still unqueryable: the gate fails closed, got {first:?}"
    );

    let second = authenticate(&mut handler, "alice");
    assert!(
        !ir_refused(&second),
        "the device answered IR, so its caps gate the attempt, got {second:?}"
    );
    assert!(handler.device_caps.is_ir);

    authenticate(&mut handler, "alice");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a probe that found an IR device is not run again"
    );
}

#[test]
fn a_device_that_answers_before_it_is_ir_is_asked_again() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler(&[Answer::NotIr, Answer::Ir], Arc::clone(&calls));

    let first = authenticate(&mut handler, "alice");
    assert!(
        ir_refused(&first),
        "a non-IR answer is refused, got {first:?}"
    );
    assert!(!handler.device_caps.is_ir);

    let second = authenticate(&mut handler, "alice");
    assert!(
        !ir_refused(&second),
        "a non-IR answer must not end the retries, got {second:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_device_that_never_answers_keeps_failing_closed() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler(&[Answer::Missing], Arc::clone(&calls));
    for _ in 0..3 {
        let response = authenticate(&mut handler, "alice");
        assert!(ir_refused(&response), "got {response:?}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3, "asked once per attempt");
}

/// With the default backoff, a probe that found no IR device is not run
/// again on the very next attempt: a camera that is simply not IR must not
/// be interrogated on every refused attempt.
#[test]
fn a_probe_that_missed_waits_before_asking_again() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler_with(config(), &[Answer::NotIr], Arc::clone(&calls));
    for _ in 0..3 {
        let response = authenticate(&mut handler, "alice");
        assert!(ir_refused(&response), "got {response:?}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "held by the backoff");
}

/// A request that was cancelled (suspend, ReleaseCamera, shutdown) is
/// refused without interrogating the device.
#[test]
fn a_cancelled_attempt_never_probes() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler(&[Answer::Ir], Arc::clone(&calls));
    let cancel = CancelToken::new();
    cancel.cancel();
    let response = handler.handle_authenticate("alice".into(), AuthIntent::Test, &cancel);
    assert!(ir_refused(&response), "got {response:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!handler.device_caps.is_ir);
}

#[test]
fn an_attempt_an_earlier_gate_refuses_never_touches_the_device() {
    let _serial = serial();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler(&[Answer::Ir], Arc::clone(&calls));

    // Nobody enrolled as bob: the enrollment gate refuses before the IR gate.
    let response = authenticate(&mut handler, "bob");
    assert!(!ir_refused(&response), "got {response:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!handler.device_caps.is_ir);
}

/// The journal, captured: a `tracing` writer into a shared buffer.
#[derive(Clone)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

/// While the probe is armed, a refused attempt still runs the gates once:
/// it is logged once and audited once. An RGB camera under `require_ir`
/// never answers IR, so the probe stays armed for the daemon's lifetime.
#[test]
fn a_refused_attempt_is_logged_and_audited_once_while_the_probe_is_armed() {
    let _serial = serial();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // A dedicated directory: write_audit_entry chmods the log's parent.
    let dir = std::env::temp_dir().join(format!(
        "facelock-late-camera-audit-{}-{unique}",
        std::process::id()
    ));
    let log_path = dir.join("audit.jsonl");
    let mut config = config();
    config.audit.enabled = true;
    config.audit.path = log_path.display().to_string();

    let calls = Arc::new(AtomicUsize::new(0));
    let mut handler = handler_with(config, &[Answer::NotIr], Arc::clone(&calls))
        .with_device_probe_backoff(ProbeBackoff::new(Duration::ZERO, Duration::ZERO));
    let capture = Capture(Arc::new(std::sync::Mutex::new(Vec::new())));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..2 {
            let response = authenticate(&mut handler, "alice");
            assert!(ir_refused(&response), "got {response:?}");
        }
        // An enrollment-gate refusal is audited once too, without the probe.
        authenticate(&mut handler, "bob");
    });

    let journal = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        journal
            .matches("IR camera required but device is not IR")
            .count(),
        2,
        "one refusal line per attempt:\n{journal}"
    );

    let log = std::fs::read_to_string(&log_path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(log.lines().count(), 3, "one entry per attempt:\n{log}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
