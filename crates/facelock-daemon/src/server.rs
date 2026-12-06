//! The `org.facelock.Daemon` D-Bus server: per-method authorization,
//! caller-identity resolution, capture-slot contention control, live config
//! reload, idle timeout, and the serve loop.
//!
//! This lives in the daemon library (not the `facelock` binary) so the
//! authorization layer is reachable from integration tests (D6). Process
//! concerns stay with the binary: the root check, tracing init, and
//! constructing the production handler — the server receives a built handler
//! plus an injected rebuild recipe ([`HandlerRebuild`]) for the live reload.

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use facelock_camera::Camera;
use facelock_core::dbus_interface::{
    AuthResult, BUS_NAME, DeviceInfo, ModelInfo, OBJECT_PATH, PreviewFaceInfo,
};
use facelock_core::notify::{Notifier, NotifierFactory, NotifyEvent, notify_desktop_if_enabled};
use facelock_core::traits::{CameraSource, FaceProcessor};
use facelock_face::FaceEngine;
use futures_util::StreamExt;
use nix::unistd::{Uid, User};
use tracing::{error, info, warn};
use zbus::{fdo, interface, object_server::SignalEmitter};

use crate::auth::{ErrorKind, LidSource, PreCheckContext};
use crate::cancel::CancelToken;
use crate::handler::{AuthIntent, CAMERA_POLL_INTERVAL, DaemonRequest, DaemonResponse, Handler};

/// Production type alias for the handler with real Camera and FaceEngine.
pub type ProductionHandler = Handler<Camera<'static>, FaceEngine>;

/// Rebuilds the handler from the on-disk config. Injected by the binary
/// (which owns config parsing and handler construction) and invoked by the
/// live config reload when the config file's mtime advances. `None` disables
/// live reload (tests).
pub type HandlerRebuild<C, E> = Box<dyn Fn() -> Result<Handler<C, E>, String> + Send + Sync>;

/// [`HandlerRebuild`] with the production camera and engine.
pub type ProductionRebuild = HandlerRebuild<Camera<'static>, FaceEngine>;

/// Capability probe for integrations that require daemon-side remote-session
/// enforcement from a D-Bus ProcessFD.
pub const DBUS_PROCESSFD_SESSION_GATE: bool = true;

/// Deliberately uniform authorization error for a remote caller and for an
/// identity whose local-session provenance cannot be established. Detailed
/// causes belong in the privileged daemon journal, not on the unprivileged
/// wire.
pub const PROCESS_PROVENANCE_DENIED_MESSAGE: &str =
    "Authenticate requires a live local caller process";

/// Whole-operation deadline for credentials, ProcessFD, and login1
/// provenance. This stays below the PAM client's D-Bus method timeout so the
/// daemon can return its uniform fail-closed denial itself.
const PROCESS_PROVENANCE_TIMEOUT: Duration = Duration::from_secs(4);

/// Cancellation is an atomic flag/epoch rather than an async notification;
/// poll it cheaply while an async D-Bus provenance request is outstanding.
const PROCESS_PROVENANCE_CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Deadline for the logind lid read, deliberately shorter than
/// [`PROCESS_PROVENANCE_TIMEOUT`].
///
/// The lid gate applies to root, so it is additive to the request budget of
/// a PAM `sudo` attempt, which previously paid no pre-flight D-Bus cost at
/// all. The PAM client's method deadline is `recognition.timeout_secs + 5`,
/// and exceeding it is `PAM_AUTH_ERR` rather than the `PAM_IGNORE` this
/// gate's own refusal produces — so a slow logind must cost a fast in-band
/// refusal, never the client's whole budget. One local property read on the
/// system bus does not need seconds.
const LID_STATE_TIMEOUT: Duration = Duration::from_secs(1);

/// What a transport that wired up no session check reports. The SSH gate
/// reads it as "unverifiable" and denies.
const SESSION_CHECK_UNSUPPLIED: &str = "D-Bus caller process provenance was not supplied";

/// What a transport that wired up no lid check reports. The lid gate reads
/// it as [`LidSource::Unavailable`], which falls back to procfs and refuses
/// only if that is blind too.
const LID_CHECK_UNSUPPLIED: &str = "D-Bus caller lid state was not supplied";

/// systemd-logind's bus address. The daemon reaches it for three unrelated
/// facts: a caller's session (`GetSessionByPID`, or `ListSessions` for a
/// user-manager caller), suspend/resume (`PrepareForSleep`), and the lid
/// (`LidClosed`).
const LOGIND_SERVICE: &str = "org.freedesktop.login1";
const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
const LOGIND_SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";

/// The lid property behind `security.abort_if_lid_closed` on the daemon
/// path. Boolean, change-emitting, readable by root without any bus-policy
/// change.
const LOGIND_LID_PROPERTY: &str = "LidClosed";

type BoolCheckFuture = Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>;
type BoolCheck = Box<dyn FnOnce() -> BoolCheckFuture + Send>;

/// One out-of-band fact an `Authenticate` needs that the synchronous handler
/// cannot establish for itself, plus the deadline it must answer within.
///
/// Both facts are D-Bus reads — the caller's logind session, and (since
/// issue #385) logind's lid state — so both are resolved *outside* the
/// handler mutex and consumed inside it.
struct BoundedCheck {
    check: BoolCheck,
    timeout: Duration,
}

impl BoundedCheck {
    /// A check whose answer the caller supplies as a plain future.
    fn new<F, Fut>(check: F, timeout: Duration) -> Self
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<bool, String>> + Send + 'static,
    {
        Self {
            check: Box::new(move || Box::pin(check())),
            timeout,
        }
    }

    /// A check the transport did not wire up. Every consumer treats the
    /// error as "unresolved", which is the fail-closed reading for the
    /// session gate and sends the lid gate to its procfs fallback. The
    /// deadline is never reached: the future is already `Ready`.
    fn unsupplied(reason: &'static str) -> Self {
        Self::new(
            move || async move { Err(reason.to_string()) },
            PROCESS_PROVENANCE_TIMEOUT,
        )
    }
}

/// Everything one `Authenticate` must learn from the system bus before it may
/// take the handler mutex.
struct AuthenticateChecks {
    silent: bool,
    /// Is the caller's logind session remote? Consumed by `abort_if_ssh`.
    session_is_remote: BoundedCheck,
    /// Does logind report the lid closed? Consumed by
    /// `abort_if_lid_closed`, which the daemon cannot answer from `/proc`
    /// (issue #385).
    lid_is_closed: BoundedCheck,
}

impl AuthenticateChecks {
    /// Neither fact wired up: both gates, if installed, refuse.
    fn unsupplied(session_reason: &'static str, lid_reason: &'static str) -> Self {
        Self {
            silent: false,
            session_is_remote: BoundedCheck::unsupplied(session_reason),
            lid_is_closed: BoundedCheck::unsupplied(lid_reason),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ProcessProvenanceError {
    #[error("D-Bus credentials omitted ProcessFD")]
    Missing,
    #[error("invalid D-Bus ProcessFD: {0}")]
    Invalid(String),
    #[error("D-Bus ProcessFD no longer identifies a live process")]
    Dead,
    #[error("logind session lookup failed: {0}")]
    SessionLookup(String),
}

fn pid_from_pidfd(process_fd: BorrowedFd<'_>) -> Result<u32, ProcessProvenanceError> {
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", process_fd.as_raw_fd()))
        .map_err(|error| ProcessProvenanceError::Invalid(error.to_string()))?;
    let value = fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .map(str::trim)
        .ok_or_else(|| {
            ProcessProvenanceError::Invalid(
                "descriptor is not a Linux process file descriptor".to_owned(),
            )
        })?;
    if value == "-1" {
        return Err(ProcessProvenanceError::Dead);
    }

    let pid = value
        .parse::<u32>()
        .map_err(|error| ProcessProvenanceError::Invalid(error.to_string()))?;
    if pid == 0 {
        return Err(ProcessProvenanceError::Invalid(
            "pidfd reported PID 0".to_owned(),
        ));
    }
    Ok(pid)
}

fn pidfd_is_live(process_fd: BorrowedFd<'_>) -> Result<bool, ProcessProvenanceError> {
    let mut poll_fd = libc::pollfd {
        fd: process_fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll_fd` points to one initialized pollfd for the duration of
    // the non-blocking call, and the borrowed descriptor outlives the call.
    let result = unsafe { libc::poll(&mut poll_fd, 1, 0) };
    if result < 0 {
        return Err(ProcessProvenanceError::Invalid(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    if poll_fd.revents & libc::POLLNVAL != 0 {
        return Err(ProcessProvenanceError::Invalid(
            "descriptor was closed".to_owned(),
        ));
    }
    Ok(result == 0)
}

async fn stable_process_session_is_remote<L, A, Fut>(
    pid: u32,
    mut process_is_live: A,
    lookup_session: L,
) -> Result<bool, ProcessProvenanceError>
where
    L: FnOnce(u32) -> Fut,
    A: FnMut() -> Result<bool, ProcessProvenanceError>,
    Fut: Future<Output = Result<bool, String>>,
{
    if !process_is_live()? {
        return Err(ProcessProvenanceError::Dead);
    }
    let remote = lookup_session(pid)
        .await
        .map_err(ProcessProvenanceError::SessionLookup)?;
    if !process_is_live()? {
        return Err(ProcessProvenanceError::Dead);
    }
    Ok(remote)
}

async fn processfd_session_is_remote<L, Fut>(
    credentials: &zbus::fdo::ConnectionCredentials,
    lookup_session: L,
) -> Result<bool, ProcessProvenanceError>
where
    L: FnOnce(u32) -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    let process_fd = credentials
        .process_fd()
        .ok_or(ProcessProvenanceError::Missing)?
        .as_fd();
    let pid = pid_from_pidfd(process_fd)?;
    stable_process_session_is_remote(pid, || pidfd_is_live(process_fd), lookup_session).await
}

async fn logind_session_is_remote(
    connection: &zbus::Connection,
    pid: u32,
    caller_uid: u32,
) -> Result<bool, String> {
    let manager = zbus::Proxy::new(
        connection,
        LOGIND_SERVICE,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await
    .map_err(|error| format!("create logind manager proxy: {error}"))?;
    let session_path: zbus::OwnedObjectPath = match manager.call("GetSessionByPID", &(pid,)).await {
        Ok(path) => path,
        // Only "this PID has no session" earns the user-manager fallback
        // (issue #397). Any other logind failure stays fail-closed.
        Err(error) if is_no_session_for_pid(&error) => {
            return user_manager_session_is_remote(
                caller_uid,
                || systemd_unit_by_pid(connection, pid),
                |owner_uid| logind_user_sessions(connection, owner_uid),
            )
            .await;
        }
        Err(error) => return Err(format!("logind GetSessionByPID({pid}) failed: {error}")),
    };
    let session = zbus::Proxy::new(
        connection,
        LOGIND_SERVICE,
        session_path,
        LOGIND_SESSION_INTERFACE,
    )
    .await
    .map_err(|error| format!("create logind session proxy: {error}"))?;
    session
        .get_property("Remote")
        .await
        .map_err(|error| format!("read logind session Remote property: {error}"))
}

/// logind's answer when a PID lives outside every session scope, such as a
/// process under `user@UID.service`.
const LOGIND_NO_SESSION_FOR_PID: &str = "org.freedesktop.login1.NoSessionForPID";

const SYSTEMD_SERVICE: &str = "org.freedesktop.systemd1";
const SYSTEMD_MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
const SYSTEMD_UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";

fn is_no_session_for_pid(error: &zbus::Error) -> bool {
    matches!(error, zbus::Error::MethodError(name, _, _) if name.as_str() == LOGIND_NO_SESSION_FOR_PID)
}

/// The facts the `NoSessionForPID` fallback reads for one of a user's logind
/// sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UserSessionFacts {
    remote: bool,
    seat: String,
    kind: String,
    active: bool,
}

impl UserSessionFacts {
    /// An active, seated, local Wayland, X11 or text-console session.
    /// `Active = true` only means the session is foreground on its seat; a
    /// locked, unattended screen satisfies it too. Whether anyone is present
    /// is the camera's job.
    fn is_active_local(&self) -> bool {
        !self.remote
            && !self.seat.is_empty()
            && matches!(self.kind.as_str(), "wayland" | "x11" | "tty")
            && self.active
    }
}

/// Why the `NoSessionForPID` fallback refused. Each variant is a distinct
/// journal reason so the log says which rule fired.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum UserManagerRefusal {
    #[error("no logind session and caller is not in user@{uid}.service: {detail}")]
    NotInUserManager { uid: u32, detail: String },
    #[error(
        "no logind session and root caller is in neither a user manager nor a system service: {detail}"
    )]
    RootNotInSystemService { detail: String },
    #[error("no logind session and unit lookup failed for caller UID {uid}: {detail}")]
    UnitLookupFailed { uid: u32, detail: String },
    #[error("caller is in user@{uid}.service but user {uid} has no active local session")]
    NoActiveLocalSession { uid: u32 },
}

/// What a session-less caller's systemd unit establishes.
#[derive(Debug, PartialEq, Eq)]
enum UnitProvenance {
    /// The caller runs under `user@<owner_uid>.service`; that user's
    /// sessions decide.
    UserManager { owner_uid: u32 },
    /// A UID 0 caller in a system service: a display-manager greeter's PAM
    /// worker, `login` before `pam_systemd` registers its session, a
    /// socket-activated polkit helper. Root system services are trusted
    /// callers.
    RootSystemService,
}

/// The UID in a canonical `user@<uid>.service` unit name.
fn user_manager_owner(unit: &str) -> Option<u32> {
    let uid = unit
        .strip_prefix("user@")?
        .strip_suffix(".service")?
        .parse::<u32>()
        .ok()?;
    (unit == format!("user@{uid}.service")).then_some(uid)
}

/// Classify a session-less caller by its systemd unit. A non-root caller
/// must be in exactly its own `user@<uid>.service`. Root may also be in
/// another user's manager (`sudo` typed into a terminal the user manager
/// started), which defers to that user's sessions, or in a system service.
fn classify_caller_unit(caller_uid: u32, unit: &str) -> Result<UnitProvenance, UserManagerRefusal> {
    let detail = || format!("caller unit is {unit:?}");
    match user_manager_owner(unit) {
        Some(owner_uid) if owner_uid == caller_uid || caller_uid == 0 => {
            Ok(UnitProvenance::UserManager { owner_uid })
        }
        Some(_) => Err(UserManagerRefusal::NotInUserManager {
            uid: caller_uid,
            detail: detail(),
        }),
        None if caller_uid != 0 => Err(UserManagerRefusal::NotInUserManager {
            uid: caller_uid,
            detail: detail(),
        }),
        None if is_system_service(unit) => Ok(UnitProvenance::RootSystemService),
        None => Err(UserManagerRefusal::RootNotInSystemService { detail: detail() }),
    }
}

/// A system manager `.service` unit that is not a user manager and not the
/// SSH daemon. Scopes (`session-N.scope`, `init.scope`) and slices are not
/// services. OpenSSH's unit (`sshd.service`, or `ssh.service` on Debian and
/// Ubuntu) and its per-connection `sshd@…` / `ssh@…` instances run a PAM
/// stack for a remote login before any logind session exists; that caller
/// is remote by definition, so it never earns the system-service trust.
fn is_system_service(unit: &str) -> bool {
    unit.strip_suffix(".service").is_some_and(|stem| {
        !stem.is_empty()
            && !stem.starts_with("user@")
            && !matches!(stem, "sshd" | "ssh")
            && !stem.starts_with("sshd@")
            && !stem.starts_with("ssh@")
    })
}

/// Accept a user-manager caller only while the manager's owner has at least
/// one active local session. Other sessions, remote ones included, are not
/// considered: `abort_if_ssh` is about the caller, not the machine.
fn check_user_manager_sessions(
    owner_uid: u32,
    sessions: &[UserSessionFacts],
) -> Result<(), UserManagerRefusal> {
    if sessions.iter().any(UserSessionFacts::is_active_local) {
        Ok(())
    } else {
        Err(UserManagerRefusal::NoActiveLocalSession { uid: owner_uid })
    }
}

/// The `NoSessionForPID` fallback: `Ok(false)` (local) when the caller runs
/// in a user manager [`classify_caller_unit`] admits and that manager's owner
/// passes [`check_user_manager_sessions`], or is a root system service;
/// otherwise an error naming the rule. Sessions are read only for a
/// user-manager caller.
async fn user_manager_session_is_remote<U, UFut, S, SFut>(
    caller_uid: u32,
    unit_by_pid: U,
    user_sessions: S,
) -> Result<bool, String>
where
    U: FnOnce() -> UFut,
    UFut: Future<Output = Result<String, String>>,
    S: FnOnce(u32) -> SFut,
    SFut: Future<Output = Result<Vec<UserSessionFacts>, String>>,
{
    let unit = unit_by_pid().await.map_err(|detail| {
        UserManagerRefusal::UnitLookupFailed {
            uid: caller_uid,
            detail,
        }
        .to_string()
    })?;
    let owner_uid =
        match classify_caller_unit(caller_uid, &unit).map_err(|refusal| refusal.to_string())? {
            UnitProvenance::RootSystemService => return Ok(false),
            UnitProvenance::UserManager { owner_uid } => owner_uid,
        };
    let sessions = user_sessions(owner_uid)
        .await
        .map_err(|error| format!("enumerate logind sessions for UID {owner_uid}: {error}"))?;
    check_user_manager_sessions(owner_uid, &sessions).map_err(|refusal| refusal.to_string())?;
    Ok(false)
}

/// The system manager's unit name for `pid`. A process anywhere under a
/// user manager's delegated subtree resolves to `user@UID.service`.
async fn systemd_unit_by_pid(connection: &zbus::Connection, pid: u32) -> Result<String, String> {
    let manager = zbus::Proxy::new(
        connection,
        SYSTEMD_SERVICE,
        SYSTEMD_MANAGER_PATH,
        SYSTEMD_MANAGER_INTERFACE,
    )
    .await
    .map_err(|error| format!("create systemd manager proxy: {error}"))?;
    let unit_path: zbus::OwnedObjectPath = manager
        .call("GetUnitByPID", &(pid,))
        .await
        .map_err(|error| format!("systemd GetUnitByPID({pid}) failed: {error}"))?;
    let unit = uncached_proxy(
        connection,
        SYSTEMD_SERVICE,
        unit_path,
        SYSTEMD_UNIT_INTERFACE,
    )
    .await
    .map_err(|error| format!("create systemd unit proxy: {error}"))?;
    unit.get_property("Id")
        .await
        .map_err(|error| format!("read systemd unit Id property: {error}"))
}

/// Every logind session belonging to `uid`, with the facts the fallback
/// decides on.
async fn logind_user_sessions(
    connection: &zbus::Connection,
    uid: u32,
) -> Result<Vec<UserSessionFacts>, String> {
    let manager = zbus::Proxy::new(
        connection,
        LOGIND_SERVICE,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await
    .map_err(|error| format!("create logind manager proxy: {error}"))?;
    // (session id, uid, user name, seat id, session object path)
    let listed: Vec<(String, u32, String, String, zbus::OwnedObjectPath)> = manager
        .call("ListSessions", &())
        .await
        .map_err(|error| format!("logind ListSessions failed: {error}"))?;
    let mut sessions = Vec::new();
    for (id, session_uid, _, seat, path) in listed {
        if session_uid != uid {
            continue;
        }
        let session = uncached_proxy(connection, LOGIND_SERVICE, path, LOGIND_SESSION_INTERFACE)
            .await
            .map_err(|error| format!("create logind session {id} proxy: {error}"))?;
        let remote = session
            .get_property("Remote")
            .await
            .map_err(|error| format!("read logind session {id} Remote: {error}"))?;
        let kind = session
            .get_property("Type")
            .await
            .map_err(|error| format!("read logind session {id} Type: {error}"))?;
        let active = session
            .get_property("Active")
            .await
            .map_err(|error| format!("read logind session {id} Active: {error}"))?;
        sessions.push(UserSessionFacts {
            remote,
            seat,
            kind,
            active,
        });
    }
    Ok(sessions)
}

/// A per-request proxy that issues narrow `Get`s rather than subscribing to
/// `PropertiesChanged` and pulling `GetAll` (see [`logind_lid_is_closed`]).
async fn uncached_proxy<'a>(
    connection: &zbus::Connection,
    destination: &'static str,
    path: zbus::OwnedObjectPath,
    interface: &'static str,
) -> zbus::Result<zbus::Proxy<'a>> {
    zbus::proxy::Builder::<zbus::Proxy>::new(connection)
        .destination(destination)
        .path(path)
        .interface(interface)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

/// Read the lid from logind rather than from `/proc/acpi/button/lid`.
///
/// The packaged unit sets `ProcSubset=pid`, so `/proc/acpi` is not in the
/// daemon's mount namespace and the shared procfs resolver reports "no lid
/// device" on every laptop — `abort_if_lid_closed` never fired for a D-Bus
/// caller (issue #385). `org.freedesktop.login1.Manager.LidClosed` survives
/// that sandbox: it is an ordinary property read on the system bus, which
/// the daemon already uses for `GetSessionByPID` and `PrepareForSleep`, so
/// no unit and no bus-policy change is involved. A machine with no lid
/// reports `false`, the same reading the procfs resolver gives a desktop.
async fn logind_lid_is_closed(connection: &zbus::Connection) -> Result<bool, String> {
    // `CacheProperties::No` is load-bearing, not tidiness. zbus defaults a
    // proxy to `Lazily`, where the first `get_property` adds a
    // `PropertiesChanged` match rule and issues a full `GetAll` on the
    // interface, and never falls back to the narrow `Get` if that fails. On
    // a per-request proxy that is match-rule churn on every authentication,
    // and it widens the failure surface of the gate from "LidClosed is
    // unreadable" to "any property on logind's Manager is unreadable".
    let manager = zbus::proxy::Builder::<zbus::Proxy>::new(connection)
        .destination(LOGIND_SERVICE)
        .path(LOGIND_MANAGER_PATH)
        .interface(LOGIND_MANAGER_INTERFACE)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("create logind manager proxy: {error}"))?;
    manager
        .get_property(LOGIND_LID_PROPERTY)
        .await
        .map_err(|error| format!("read logind LidClosed property: {error}"))
}

async fn caller_session_is_remote(
    connection: &zbus::Connection,
    sender: Option<zbus::names::OwnedUniqueName>,
    caller_uid: u32,
) -> Result<bool, String> {
    let sender = sender.ok_or_else(|| "D-Bus message omitted its sender".to_owned())?;
    let dbus = zbus::fdo::DBusProxy::new(connection)
        .await
        .map_err(|error| format!("create D-Bus credentials proxy: {error}"))?;
    let credentials = dbus
        .get_connection_credentials(zbus::names::BusName::from(sender.inner().clone()))
        .await
        .map_err(|error| format!("GetConnectionCredentials({sender}) failed: {error}"))?;
    processfd_session_is_remote(&credentials, |pid| {
        logind_session_is_remote(connection, pid, caller_uid)
    })
    .await
    .map_err(|error| error.to_string())
}

/// Failures bringing up or running the D-Bus server.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error(transparent)]
    Bus(#[from] zbus::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The daemon is still holding a capability it promised to drop before
    /// serving anyone. See [`drop_capabilities_or_refuse`].
    #[error("refusing to serve authentications: {0}")]
    Capabilities(String),
}

/// Maximum time to wait for the handler mutex before returning a "busy" error.
/// This prevents D-Bus clients from hanging indefinitely if a previous auth
/// call is stuck (e.g., camera blocking on DQBUF).
const HANDLER_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the suspend path waits for the handler mutex after cancelling.
/// A cancelled request exits within one frame, so this is generous; when it
/// runs out the camera is left to close on the request's own return rather
/// than blocking the suspend transition any longer.
const SUSPEND_RELEASE_WAIT: Duration = Duration::from_secs(1);

/// Authorized non-root `Authenticate` calls may arrive in a burst this large
/// before the server-local availability gate starts rejecting them.
///
/// This is deliberately distinct from `[security.rate_limit]`: that
/// persistent, per-target-user limiter bounds biometric guesses and only
/// charges a camera-backed failure where a face was detected. This monotonic,
/// per-caller-UID gate bounds daemon ingress before reload, SQLite, audit and
/// capture work, so it charges every authorized non-root request regardless
/// of how cheaply the request later rejects.
const INGRESS_BURST: u32 = 10;

/// One ingress token is restored per elapsed second.
const INGRESS_REFILL: Duration = Duration::from_secs(1);

/// A fully idle bucket carries no useful state once it could have refilled
/// the complete burst, so discard it on the next ingress check.
const INGRESS_BUCKET_TTL: Duration = Duration::from_secs(INGRESS_BURST as u64);

/// Hard memory ceiling for per-UID state. Evicting the least-recently-seen
/// bucket at the ceiling keeps memory bounded; aggregate many-UID admission
/// policy is intentionally deferred to #219.
const MAX_INGRESS_BUCKETS: usize = 1024;

#[derive(Debug)]
struct IngressBucket {
    tokens: u32,
    last_refill: Instant,
    last_seen: Instant,
}

#[derive(Debug, Default)]
struct IngressState {
    buckets: HashMap<u32, IngressBucket>,
}

/// Server-local availability limiter for authorized non-root
/// `Authenticate` calls.
#[derive(Debug, Default)]
struct IngressLimiter {
    state: Mutex<IngressState>,
}

impl IngressLimiter {
    fn check_and_charge(&self, uid: u32) -> bool {
        self.check_and_charge_at(uid, Instant::now())
    }

    fn check_and_charge_at(&self, uid: u32, now: Instant) -> bool {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => {
                tracing::error!(uid, "ingress limiter state poisoned; rejecting request");
                return false;
            }
        };
        state.buckets.retain(|_, bucket| {
            now.saturating_duration_since(bucket.last_seen) < INGRESS_BUCKET_TTL
        });

        if !state.buckets.contains_key(&uid)
            && state.buckets.len() >= MAX_INGRESS_BUCKETS
            && let Some(oldest_uid) = state
                .buckets
                .iter()
                .min_by_key(|(_, bucket)| bucket.last_seen)
                .map(|(uid, _)| *uid)
        {
            state.buckets.remove(&oldest_uid);
        }

        let bucket = state.buckets.entry(uid).or_insert(IngressBucket {
            tokens: INGRESS_BURST,
            last_refill: now,
            last_seen: now,
        });
        bucket.last_seen = now;

        let elapsed = now.saturating_duration_since(bucket.last_refill);
        let refill_units = elapsed.as_nanos() / INGRESS_REFILL.as_nanos();
        if refill_units >= u128::from(INGRESS_BURST) {
            bucket.tokens = INGRESS_BURST;
            bucket.last_refill = now;
        } else if refill_units > 0 {
            let refill_units = refill_units as u32;
            bucket.tokens = bucket
                .tokens
                .saturating_add(refill_units)
                .min(INGRESS_BURST);
            bucket.last_refill += INGRESS_REFILL * refill_units;
        }

        if bucket.tokens == 0 {
            return false;
        }
        bucket.tokens -= 1;
        true
    }

    #[cfg(test)]
    fn bucket_count(&self) -> usize {
        match self.state.lock() {
            Ok(state) => state.buckets.len(),
            Err(poisoned) => poisoned.into_inner().buckets.len(),
        }
    }
}

/// Try to acquire the handler mutex with a timeout.
/// Uses try_lock in a polling loop to avoid blocking the thread indefinitely.
fn lock_handler_with_timeout<H>(
    handler: &Mutex<H>,
) -> std::result::Result<MutexGuard<'_, H>, fdo::Error> {
    lock_handler_with_timeout_before_capture(handler, None)
}

/// Lock the handler for authentication preflight without queueing behind an
/// in-flight capture. The ordinary handler timeout still applies when a
/// short non-capture operation owns the mutex.
fn lock_handler_with_timeout_before_capture<'a, H>(
    handler: &'a Mutex<H>,
    capture: Option<(&CaptureSlot, &str)>,
) -> std::result::Result<MutexGuard<'a, H>, fdo::Error> {
    let deadline = Instant::now() + HANDLER_LOCK_TIMEOUT;
    let mut waited = false;
    loop {
        match handler.try_lock() {
            Ok(guard) => {
                if waited {
                    warn!("handler lock acquired after waiting");
                }
                return Ok(guard);
            }
            Err(TryLockError::Poisoned(e)) => {
                error!("handler mutex poisoned (previous operation panicked), recovering");
                return Ok(e.into_inner());
            }
            Err(TryLockError::WouldBlock) => {
                if let Some((slot, operation)) = capture
                    && slot.is_busy()
                {
                    return Err(slot.busy_error(operation));
                }
                if !waited {
                    warn!("handler lock contention — waiting for previous operation");
                    waited = true;
                }
                if Instant::now() >= deadline {
                    error!(
                        "handler lock timeout after {HANDLER_LOCK_TIMEOUT:?} — previous operation is stuck"
                    );
                    return Err(fdo::Error::Failed(
                        "daemon busy: previous operation timed out".into(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Tracks whether a camera-capture operation is currently in flight.
///
/// Camera captures serialize on the handler mutex; without this guard a
/// second caller would queue on that mutex for up to `HANDLER_LOCK_TIMEOUT`
/// (10s), letting any authorized caller stall others (local DoS). The slot
/// lets capture methods reject concurrent requests immediately with a
/// "daemon busy" error instead. Callers (PAM, CLI) treat that like any other
/// daemon error and degrade to password auth — never a lockout. Per-user
/// rate limiting is unaffected; this is orthogonal contention control.
#[derive(Debug, Default)]
struct CaptureSlot {
    busy: AtomicBool,
    #[cfg(test)]
    acquisitions: AtomicU64,
}

impl CaptureSlot {
    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn busy_error(&self, operation: &str) -> fdo::Error {
        warn!(
            operation = operation,
            "capture already in flight — rejecting immediately with busy"
        );
        fdo::Error::Failed(format!(
            "daemon busy: another capture operation is in progress ({operation} rejected)"
        ))
    }

    /// Try to claim the capture slot. Returns a RAII guard on success, or an
    /// immediate "daemon busy" error if another capture is already in flight.
    fn try_acquire(self: &Arc<Self>, operation: &str) -> fdo::Result<CaptureGuard> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            #[cfg(test)]
            self.acquisitions.fetch_add(1, Ordering::Relaxed);
            Ok(CaptureGuard(Arc::clone(self)))
        } else {
            Err(self.busy_error(operation))
        }
    }

    #[cfg(test)]
    fn acquisition_count(&self) -> u64 {
        self.acquisitions.load(Ordering::Relaxed)
    }
}

/// RAII guard for [`CaptureSlot`]; releases the slot when dropped
/// (including on panic unwind inside a blocking task).
#[derive(Debug)]
struct CaptureGuard(Arc<CaptureSlot>);

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
    }
}

/// The cancel token of the request currently holding the capture slot, if
/// any — the one handle suspend, `ReleaseCamera` and shutdown have on
/// whatever is in flight.
///
/// They cannot reach it any other way: cancelling means setting a flag the
/// running request reads, and the running request is holding the handler
/// mutex, so anything that has to take that mutex first is already too late.
/// Hence a slot of its own, guarded by a mutex held only long enough to clone
/// a token out of it — never across a capture, never nested inside the
/// handler lock.
///
/// The generation counter is what makes a *stale* token harmless. Requests
/// overlap at the edges (one is delivering its notification while the next
/// has already claimed the capture slot), so "clear the slot when my request
/// ends" must mean "clear it only if it is still mine". Without that, a
/// finishing request would clear its successor's entry and the next
/// `ReleaseCamera` would find an empty slot and cancel nothing.
#[derive(Clone, Debug, Default)]
pub struct CurrentRequest(Arc<CurrentRequestInner>);

#[derive(Debug, Default)]
struct CurrentRequestInner {
    slot: Mutex<Option<(u64, CancelToken)>>,
    generation: AtomicU64,
    /// Global cancel events observed while no request owned the capture slot.
    /// Authentication preflight snapshots this value, then publishes its
    /// token only if no cancel landed before capture admission.
    cancellation_epoch: AtomicU64,
}

impl CurrentRequest {
    /// Publish `token` as the in-flight request's, until the returned guard
    /// drops. Called once the request is certain to run — after
    /// authorization, after the capture slot is claimed — so a rejected call
    /// never displaces the request it was rejected in favour of.
    fn install(&self, token: CancelToken) -> CurrentRequestGuard {
        let generation = self.0.generation.fetch_add(1, Ordering::Relaxed) + 1;
        *self.lock() = Some((generation, token));
        CurrentRequestGuard {
            current: self.clone(),
            generation,
        }
    }

    fn cancellation_epoch(&self) -> u64 {
        self.0.cancellation_epoch.load(Ordering::Acquire)
    }

    /// Whether suspend, `ReleaseCamera` or shutdown has cancelled since
    /// `checkpoint`: the same test [`Self::install_unless_cancelled_since`]
    /// applies at capture admission, for work that comes before it.
    fn cancelled_since(&self, checkpoint: u64) -> bool {
        self.cancellation_epoch() != checkpoint
    }

    /// Publish a request that spent time in camera-independent preflight, but
    /// only if suspend, `ReleaseCamera`, or shutdown did not cancel between
    /// its checkpoint and capture admission.
    ///
    /// Both this check and [`Self::cancel`] serialize on `slot`: whichever
    /// wins is definitive. If install wins, the later cancel reaches the
    /// token; if cancel wins, this method marks the token before returning.
    fn install_unless_cancelled_since(
        &self,
        token: CancelToken,
        checkpoint: u64,
    ) -> Option<CurrentRequestGuard> {
        let mut slot = self.lock();
        if self.0.cancellation_epoch.load(Ordering::Acquire) != checkpoint {
            token.cancel();
            return None;
        }

        let generation = self.0.generation.fetch_add(1, Ordering::Relaxed) + 1;
        *slot = Some((generation, token));
        Some(CurrentRequestGuard {
            current: self.clone(),
            generation,
        })
    }

    /// Cancel whatever is in flight. Lock-free from the request's point of
    /// view (this mutex is not the handler's), and a no-op when the slot is
    /// empty — nothing is running, so there is nothing to stop.
    pub fn cancel(&self) {
        let slot = self.lock();
        self.0.cancellation_epoch.fetch_add(1, Ordering::AcqRel);
        if let Some((_, token)) = slot.as_ref() {
            token.cancel();
        }
    }

    /// A poisoned slot is recovered rather than propagated: the only code
    /// that holds this lock stores or clones, so a poisoned mutex means some
    /// *other* thread panicked, and refusing to cancel over it would leave
    /// the camera streaming into a suspend.
    fn lock(&self) -> MutexGuard<'_, Option<(u64, CancelToken)>> {
        match self.0.slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

async fn wait_for_provenance_cancellation(
    cancel: CancelToken,
    current: CurrentRequest,
    cancellation_checkpoint: u64,
) {
    loop {
        if cancel.is_cancelled() || current.cancellation_epoch() != cancellation_checkpoint {
            return;
        }
        tokio::time::sleep(PROCESS_PROVENANCE_CANCEL_POLL_INTERVAL).await;
    }
}

/// Why a [`BoundedCheck`] produced no answer.
///
/// The two are not interchangeable. `Unresolved` is a fault in the thing
/// being asked, which each gate turns into its own refusal. `Cancelled`
/// means nobody is waiting for this request any more (suspend,
/// `ReleaseCamera`, shutdown, caller departure) and says nothing about the
/// lid or the caller's session, so it must not be recorded as if it did.
#[derive(Debug)]
enum CheckFailure {
    Cancelled,
    Unresolved(String),
}

impl std::fmt::Display for CheckFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckFailure::Cancelled => f.write_str("cancelled"),
            CheckFailure::Unresolved(reason) => f.write_str(reason),
        }
    }
}

async fn run_bounded_check(
    what: &str,
    bounded: BoundedCheck,
    cancel: CancelToken,
    current: CurrentRequest,
    cancellation_checkpoint: u64,
) -> Result<bool, CheckFailure> {
    let BoundedCheck { check, timeout } = bounded;
    tokio::select! {
        biased;
        _ = wait_for_provenance_cancellation(cancel, current, cancellation_checkpoint) => {
            Err(CheckFailure::Cancelled)
        }
        result = tokio::time::timeout(timeout, check()) => {
            match result {
                Ok(Ok(answer)) => Ok(answer),
                Ok(Err(reason)) => Err(CheckFailure::Unresolved(reason)),
                Err(_) => Err(CheckFailure::Unresolved(format!(
                    "{what} exceeded its {timeout:?} deadline"
                ))),
            }
        }
    }
}

/// [`run_bounded_check`] when `required`, otherwise `None` with the check
/// dropped unrun — a gate the installed configuration disabled must cost no
/// D-Bus round trip at all.
async fn maybe_check(
    required: bool,
    what: &str,
    bounded: BoundedCheck,
    cancel: &CancelToken,
    current: &CurrentRequest,
    cancellation_checkpoint: u64,
) -> Option<Result<bool, CheckFailure>> {
    if !required {
        return None;
    }
    Some(
        run_bounded_check(
            what,
            bounded,
            cancel.clone(),
            current.clone(),
            cancellation_checkpoint,
        )
        .await,
    )
}

/// Clears the [`CurrentRequest`] slot when its request ends — but only if the
/// slot still names that request (see the generation counter above).
struct CurrentRequestGuard {
    current: CurrentRequest,
    generation: u64,
}

impl Drop for CurrentRequestGuard {
    fn drop(&mut self) {
        let mut slot = self.current.lock();
        if slot
            .as_ref()
            .is_some_and(|(installed, _)| *installed == self.generation)
        {
            *slot = None;
        }
    }
}

/// A running watch on the caller's bus name, aborted when the request that
/// registered it ends.
///
/// The guard matters as much as the watch: without it a watch would outlive
/// its request and cancel *the next one* when the previous caller finally
/// exited.
struct CallerWatch(tokio::task::JoinHandle<()>);

impl Drop for CallerWatch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Cancel the in-flight request when the caller's D-Bus connection
/// disappears.
///
/// This is what makes an abandoned authentication *visible* to the daemon
/// (ADR 008 §5). A screen locker that aborts PAM because the password was
/// typed first, a killed `sudo`, a crashed client — all of them drop their
/// bus connection, and the bus broadcasts `NameOwnerChanged` with an empty
/// new owner. Without this, the daemon cannot tell that from a slow user and
/// keeps the camera (and the IR emitter) running to `timeout_secs`.
///
/// Best-effort by design: if the subscription cannot be set up, this logs and
/// returns `None`, and that request is bounded by its timeout exactly as
/// every request was before. A client that dies *before* the subscription is
/// established is missed the same way — accepted, since the alternative is
/// synchronizing every method call with the bus.
async fn watch_caller_departure(
    connection: &zbus::Connection,
    sender: Option<&zbus::names::UniqueName<'_>>,
    cancel: CancelToken,
) -> Option<CallerWatch> {
    let sender = sender?.to_string();

    let proxy = match fdo::DBusProxy::new(connection).await {
        Ok(proxy) => proxy,
        Err(e) => {
            warn!(
                sender,
                "cannot watch caller for departure ({e}); request is timeout-bounded"
            );
            return None;
        }
    };
    // Arg-0 match: the bus filters to this name, so every event on the
    // stream is about our caller and nothing else.
    let mut stream = match proxy
        .receive_name_owner_changed_with_args(&[(0, sender.as_str())])
        .await
    {
        Ok(stream) => stream,
        Err(e) => {
            warn!(
                sender,
                "cannot watch caller for departure ({e}); request is timeout-bounded"
            );
            return None;
        }
    };

    let watched = sender.clone();
    Some(CallerWatch(tokio::spawn(async move {
        while let Some(signal) = stream.next().await {
            let Ok(args) = signal.args() else { continue };
            let name = args.name().to_string();
            let new_owner = args.new_owner().as_ref().map(|owner| owner.to_string());
            if caller_departed(&watched, &name, new_owner.as_deref()) {
                info!(
                    sender = watched,
                    "caller disconnected, cancelling in-flight request"
                );
                cancel.cancel();
                return;
            }
        }
    })))
}

/// Does this `NameOwnerChanged` event mean the watched caller is gone?
///
/// Two conditions, both required. The name must be the one we registered
/// for — the bus's arg-0 match already guarantees that, and checking it again
/// here is what makes "one request's watch never cancels another's" a
/// property of this crate rather than of a match rule. And the new owner must
/// be absent: an empty new owner is a departure, a different one is a
/// handover of a well-known name, which is not our caller leaving.
fn caller_departed(watched: &str, name: &str, new_owner: Option<&str>) -> bool {
    name == watched && new_owner.is_none_or(str::is_empty)
}

/// Raw camera frames require privilege: only root gets them. When frames are
/// not allowed the bytes are stripped — the caller gets detection and
/// recognition metadata only, never raw camera/IR imagery. Per-method
/// authorization already confines the preview methods to root; this strip is
/// the regression hedge that keeps imagery out of a non-root reply anyway.
fn sanitize_preview_jpeg(jpeg_data: Vec<u8>, allow_frames: bool) -> Vec<u8> {
    if allow_frames { jpeg_data } else { Vec::new() }
}

/// A resolved D-Bus caller: the UID the bus daemon vouches for
/// (`GetConnectionUnixUser`) and its resolved username. Public (with public
/// fields) so integration tests can drive the method-level entry points with
/// synthetic identities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CallerIdentity {
    pub uid: u32,
    pub username: Option<String>,
}

impl CallerIdentity {
    fn display_name(&self) -> String {
        self.username
            .clone()
            .unwrap_or_else(|| format!("UID {}", self.uid))
    }
}

async fn resolve_caller_identity(
    hdr: &zbus::message::Header<'_>,
    connection: &zbus::Connection,
) -> fdo::Result<CallerIdentity> {
    let sender = hdr
        .sender()
        .ok_or_else(|| fdo::Error::Failed("no sender in D-Bus message".into()))?;

    let dbus_proxy = fdo::DBusProxy::new(connection)
        .await
        .map_err(|e| fdo::Error::Failed(format!("failed to create DBus proxy: {e}")))?;
    let uid = dbus_proxy
        .get_connection_unix_user(sender.as_ref().into())
        .await
        .map_err(|e| fdo::Error::Failed(format!("failed to get caller UID: {e}")))?;

    let username = uid_to_username(uid);
    Ok(CallerIdentity { uid, username })
}

/// Declare the D-Bus method vocabulary once: the variants, their wire names,
/// and [`Method::ALL`] all come from this single list.
///
/// The matrix tests iterate `ALL`, so `ALL` being *complete* is what makes
/// them mean anything — and a hand-written second copy of the variant list is
/// exactly the thing that drifts. Generating it removes the possibility: a
/// method added here lands in `ALL` and in `name()` or does not exist. (Drift
/// could only ever under-test, since [`Method::scope`]'s catch-all keeps an
/// unlisted method root-only, but a test that claims completeness should have
/// it.)
macro_rules! declare_methods {
    ($($variant:ident => $wire:literal,)+) => {
        /// Every method on the `org.facelock.Daemon` D-Bus interface. Keep in
        /// sync with the `#[interface]` block below — the one direction no
        /// type can enforce, and what
        /// `interface_methods_and_the_authz_matrix_are_the_same_set` pins by
        /// parsing this file. This enum plus [`Method::scope`] is the
        /// authorization matrix; the in-module unit tests pin the table
        /// itself, and tests/server_authz.rs exercises it through the
        /// method-level entry points (D6).
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        enum Method {
            $($variant,)+
        }

        impl Method {
            /// Every variant, complete by construction — see
            /// [`declare_methods`].
            #[cfg(test)]
            const ALL: &'static [Method] = &[$(Method::$variant,)+];

            /// The wire name, which is what denial messages and capture-slot
            /// contention errors quote.
            fn name(self) -> &'static str {
                match self {
                    $(Method::$variant => $wire,)+
                }
            }
        }
    };
}

declare_methods! {
    Authenticate => "Authenticate",
    AuthenticateSilent => "AuthenticateSilent",
    TestAuthenticate => "TestAuthenticate",
    Enroll => "Enroll",
    ListModels => "ListModels",
    RemoveModel => "RemoveModel",
    ClearModels => "ClearModels",
    PreviewFrame => "PreviewFrame",
    PreviewDetectFrame => "PreviewDetectFrame",
    ListDevices => "ListDevices",
    ReleaseCamera => "ReleaseCamera",
    Ping => "Ping",
    Shutdown => "Shutdown",
}

impl Method {
    fn is_authentication(self) -> bool {
        matches!(self, Self::Authenticate | Self::AuthenticateSilent)
    }

    /// Authorization target for each method.
    ///
    /// `Authenticate` and `AuthenticateSilent` are user-scoped: screen lockers run
    /// their PAM stack as the user, so a user must be able to request
    /// authentication for themselves — that is architecture, not policy.
    /// Everything else is root-only. In particular `PreviewDetectFrame`,
    /// which runs per-frame with no rate limit, must never be reachable by
    /// an unprivileged caller: together with score redaction this closes the
    /// similarity hill-climbing oracle by construction. The catch-all arm
    /// makes any future method root-only until it is deliberately opened up.
    ///
    /// `TestAuthenticate` is listed explicitly rather than left to the
    /// catch-all: it is the entry point that does *not* charge the rate
    /// limit, so its root-only scope is the whole reason it is safe to
    /// offer, not an incidental default.
    fn scope(self) -> Scope {
        match self {
            Method::Authenticate | Method::AuthenticateSilent => Scope::UserScoped,
            Method::TestAuthenticate => Scope::Root,
            _ => Scope::Root,
        }
    }
}

/// Who may call a D-Bus method. The bus policy admits root to the whole
/// interface and every local user to the two authentication methods; this
/// in-daemon check (keyed on the caller UID from `GetConnectionUnixUser`) is
/// the per-method decision, and for `Authenticate` it is the boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scope {
    /// Root only.
    Root,
    /// Root, or a non-root caller acting on their own username.
    UserScoped,
}

/// The single per-method authorization decision point. `target_user` is the
/// username a user-scoped method acts on; root-scoped methods ignore it.
/// Fails closed: a user-scoped call without a target user is denied.
fn authorize_method(
    caller: &CallerIdentity,
    method: Method,
    target_user: Option<&str>,
) -> fdo::Result<()> {
    match method.scope() {
        Scope::Root => require_root(caller, method.name()),
        Scope::UserScoped => {
            let user = target_user.ok_or_else(|| {
                fdo::Error::Failed(format!("{} requires a target user", method.name()))
            })?;
            require_user_authorized(caller, user, method.name())
        }
    }
}

fn require_root(caller: &CallerIdentity, operation: &str) -> fdo::Result<()> {
    if caller.uid == 0 {
        return Ok(());
    }

    let caller_name = caller.display_name();
    warn!(
        operation = operation,
        caller_uid = caller.uid,
        caller_name = %caller_name,
        "D-Bus caller not authorized for privileged operation"
    );
    Err(fdo::Error::AccessDenied(format!(
        "{operation} requires root (caller: '{caller_name}', UID {})",
        caller.uid
    )))
}

fn require_user_authorized(
    caller: &CallerIdentity,
    user: &str,
    operation: &str,
) -> fdo::Result<()> {
    if caller.uid == 0 {
        return Ok(());
    }

    let caller_name = caller.username.clone().ok_or_else(|| {
        fdo::Error::Failed(format!("failed to resolve UID {} to username", caller.uid))
    })?;

    if caller_name == user {
        return Ok(());
    }

    warn!(
        operation = operation,
        caller_uid = caller.uid,
        caller_name = %caller_name,
        requested_user = %user,
        "D-Bus caller not authorized to act on behalf of requested user"
    );
    Err(fdo::Error::AccessDenied(format!(
        "{operation} not authorized: caller '{caller_name}' (UID {}) cannot act as '{user}'",
        caller.uid
    )))
}

fn uid_to_username(uid: u32) -> Option<String> {
    User::from_uid(Uid::from_raw(uid))
        .ok()
        .flatten()
        .map(|user| user.name)
}

/// Current time as seconds since an arbitrary epoch (Instant-based).
/// Used for idle timeout tracking without wall-clock dependency.
fn now_secs() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let epoch = EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_secs()
}

/// Encode a recoverable authentication error into the `AuthResult` wire
/// format (`model_id == -2`, `label` = error message) instead of a D-Bus
/// error.
///
/// A D-Bus error reply makes clients treat the daemon as broken: the PAM
/// module would fall back to a fresh root oneshot attempt, silently
/// escalating past daemon-side state such as rate limiting. In-band encoding
/// lets the PAM client classify the error (rate limited → PAM_AUTH_ERR,
/// everything else → PAM_IGNORE) without retrying.
/// See docs/contracts.md ("Authenticate error encoding").
fn recoverable_auth_error(message: String) -> AuthResult {
    AuthResult {
        matched: false,
        model_id: -2,
        label: message,
        similarity: 0.0,
    }
}

/// `model_id` for an unmatched attempt in which the detector saw nobody (and
/// for the pre-camera gates, which reject before a face could be seen).
const NO_MATCH_NO_FACE: i32 = -1;

/// `model_id` for an unmatched attempt in which the detector *did* see a face.
///
/// PAM needs this distinction to choose `PAM_AUTH_ERR` (we looked at you and
/// said no) over `PAM_IGNORE` (we have no opinion), and it cannot read it off
/// `similarity`, which is redacted to `0.0` for every non-root caller — so a
/// hyprlock user's genuine no-match used to be indistinguishable from an empty
/// frame (#108's N12, deferred to #109 and never carried).
///
/// A pre-`-4` PAM module decodes this as a plain no-match (its `match` falls
/// through to the same arm as `-1`), so the sentinel is safe to emit at a
/// daemon that is newer than the installed module.
const NO_MATCH_FACE_SEEN: i32 = -4;

/// The `model_id` field for a [`MatchResult`] on the wire.
///
/// A matched attempt carries the winning model's id; an unmatched one carries
/// the sentinel that says whether a face was there at all.
fn wire_model_id(result: &facelock_core::types::MatchResult) -> i32 {
    match result.model_id {
        Some(id) => id as i32,
        None if result.face_detected && !result.matched => NO_MATCH_FACE_SEEN,
        None => NO_MATCH_NO_FACE,
    }
}

/// The `org.facelock.Daemon` service.
///
/// Generic over the handler's camera and engine so integration tests can
/// construct it around mocks ([`FacelockService::new`]) and drive the
/// method-level entry points (`*_as`) with synthetic caller identities (D6).
/// The `#[interface]` block below binds the production types and owns only
/// the zbus glue: caller-identity resolution and signal emission.
pub struct FacelockService<C, E>
where
    C: CameraSource + Send + 'static,
    E: FaceProcessor + Send + 'static,
{
    handler: Arc<Mutex<Handler<C, E>>>,
    /// Timestamp of last D-Bus method call (seconds since daemon start).
    last_activity: Arc<AtomicU64>,
    /// Config file mtime when the handler was last built.
    /// Used to detect config changes and reload on next request.
    config_mtime: Arc<Mutex<Option<std::time::SystemTime>>>,
    /// In-flight guard for camera-capture operations (DoS control).
    capture_slot: Arc<CaptureSlot>,
    /// Cheap per-caller availability gate in front of every shared auth-path
    /// resource. Root is exempt at the call site: UID 0 is trusted, and one
    /// root bucket would couple PAM authentications for every target user.
    ingress_limiter: IngressLimiter,
    /// The cancel token of the request currently holding that capture slot,
    /// so suspend, `ReleaseCamera` and shutdown can stop it **without taking
    /// the handler mutex** — which is exactly what the request being
    /// cancelled is holding (ADR 008 §5).
    current: CurrentRequest,
    /// Builds per-user notifiers for auth outcomes. Injected from `main` so
    /// the server never names the delivery implementation (D9) — a
    /// prerequisite for moving this server out of facelock-cli.
    notifier_factory: NotifierFactory,
    /// Rebuilds the handler from on-disk config for the live reload. `None`
    /// disables reload (tests).
    rebuild: Option<HandlerRebuild<C, E>>,
}

impl<C, E> FacelockService<C, E>
where
    C: CameraSource + Send + 'static,
    E: FaceProcessor + Send + 'static,
{
    /// Construct the service around a built handler. [`run_dbus_server`]
    /// does this with production types; integration tests with mocks.
    pub fn new(
        handler: Handler<C, E>,
        startup_config_mtime: Option<std::time::SystemTime>,
        rebuild: Option<HandlerRebuild<C, E>>,
        notifier_factory: NotifierFactory,
    ) -> Self {
        Self {
            handler: Arc::new(Mutex::new(handler)),
            last_activity: Arc::new(AtomicU64::new(now_secs())),
            config_mtime: Arc::new(Mutex::new(startup_config_mtime)),
            capture_slot: Arc::new(CaptureSlot::default()),
            ingress_limiter: IngressLimiter::default(),
            // The slot starts empty: nothing is in flight, so there is
            // nothing to cancel. It survives a config reload untouched
            // because it holds a *request's* token, not the handler's — and
            // reload only runs between requests anyway.
            current: CurrentRequest::default(),
            notifier_factory,
            rebuild,
        }
    }

    /// The in-flight request's cancel token, for the suspend watcher
    /// `run_dbus_server` spawns and for the tests that stand in for it.
    pub fn current_request(&self) -> CurrentRequest {
        self.current.clone()
    }

    /// Check if the config file has been modified since the handler was built.
    /// If so, reload config, rebuild the engine/store/handler, and swap it in.
    /// Called at the start of authenticate and enroll — the two methods that
    /// depend on cached ONNX models and config values.
    fn maybe_reload_handler(&self) {
        // No rebuild recipe injected (tests): live reload is disabled.
        if self.rebuild.is_none() {
            return;
        }
        let config_path = facelock_core::paths::config_path();
        let current_mtime = std::fs::metadata(&config_path)
            .and_then(|m| m.modified())
            .ok();

        self.maybe_reload_handler_at(current_mtime);
    }

    /// Rebuild for one observed config mtime.
    ///
    /// The observed mtime is claimed before the rebuild starts, including
    /// when that rebuild fails. A broken config therefore costs at most one
    /// rebuild attempt until the file changes again; concurrent requests
    /// cannot all observe the same stale cached value and rebuild in
    /// parallel. The old handler remains active on failure, so auth keeps
    /// degrading through its established password fallback.
    fn maybe_reload_handler_at(&self, current_mtime: Option<std::time::SystemTime>) {
        let Some(rebuild) = self.rebuild.as_ref() else {
            return;
        };

        // A poisoned lock is not a reason to reload: keep serving with the
        // handler already built. Claim the mtime while holding this lock so
        // exactly one concurrent caller can pay for a given rebuild attempt.
        let needs_reload = match self.config_mtime.lock() {
            Ok(mut stored) => {
                let changed =
                    matches!((*stored, current_mtime), (Some(old), Some(new)) if new > old);
                if changed {
                    *stored = current_mtime;
                }
                changed
            }
            Err(_) => false,
        };

        if !needs_reload {
            return;
        }

        info!("config file changed, reloading");

        let new_handler = match rebuild() {
            Ok(handler) => handler,
            Err(e) => {
                warn!("failed to reload config: {e} — continuing with old config");
                return;
            }
        };

        // Re-check the claim after the potentially slow rebuild. A later
        // mtime may have been claimed and installed while this one was still
        // building; installing this stale result would reactivate older
        // security config and suppress correction until another file change.
        //
        // Keep config_mtime locked through the handler swap. This establishes
        // the only nested order used here: config_mtime -> handler. No path
        // takes these locks in the opposite order.
        let stored = match self.config_mtime.lock() {
            Ok(stored) => stored,
            Err(_) => {
                error!("config mtime lock poisoned after rebuild — discarding rebuilt handler");
                return;
            }
        };
        if *stored != current_mtime {
            info!("discarding stale handler rebuild after a newer config change");
            return;
        }

        // Recover a poisoned handler mutex just as request dispatch does: the
        // rebuild is still current, so leaving the old handler behind after
        // claiming this mtime would suppress every retry until another file
        // change.
        match self.handler.lock() {
            Ok(mut guard) => *guard = new_handler,
            Err(poisoned) => *poisoned.into_inner() = new_handler,
        }

        info!("handler reloaded with new config");
    }

    // ------------------------------------------------------------------
    // Method-level entry points (D6): everything each wire method does
    // except zbus mechanics — activity/reload bookkeeping, authorization,
    // capture-slot contention, handler dispatch, response mapping, and
    // similarity redaction. `caller` arrives resolved, so integration tests
    // exercise the full path with synthetic identities; production resolves
    // it from the message header in the `#[interface]` glue below.
    // ------------------------------------------------------------------

    /// The real-authentication entry point: every PAM stack, every locker,
    /// the polkit agent. A failed attempt ALWAYS charges the rate-limit
    /// budget, whatever the caller's UID.
    ///
    /// It used to charge only non-root callers, on the theory that a root
    /// caller must be root-only `facelock test` (N11). That inference was
    /// wrong in the direction that matters: `sudo` is setuid-root, and
    /// `login`, `su` and root-run greeters run their PAM stack as root too,
    /// so real failed authentications arrived here as UID 0 and were never
    /// charged. The diagnostic carve-out now lives in
    /// [`FacelockService::test_authenticate_as`], where it is asked for
    /// explicitly instead of inferred.
    ///
    /// `cancel` is this request's token and nobody else's — the glue mints it
    /// per call and subscribes the caller-departure watch to it, so a second
    /// caller (even one about to be denied) can neither clear it nor have its
    /// own departure land on this request (ADR 008 §5).
    pub async fn authenticate_as(
        &self,
        caller: CallerIdentity,
        user: &str,
        cancel: CancelToken,
    ) -> fdo::Result<AuthResult> {
        self.run_authentication(
            caller,
            user,
            Method::Authenticate,
            AuthIntent::Authenticate,
            cancel,
            AuthenticateChecks::unsupplied(SESSION_CHECK_UNSUPPLIED, LID_CHECK_UNSUPPLIED),
        )
        .await
    }

    /// `Authenticate` with a lazy ProcessFD-backed session check. The check
    /// is invoked, for every caller including root, only when the installed
    /// configuration enables `abort_if_ssh`; otherwise it is dropped without
    /// lookup.
    pub async fn authenticate_as_with_session_check<F, Fut>(
        &self,
        caller: CallerIdentity,
        user: &str,
        cancel: CancelToken,
        session_check: F,
    ) -> fdo::Result<AuthResult>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<bool, String>> + Send + 'static,
    {
        self.authenticate_as_with_checks(caller, user, cancel, session_check, || async {
            Err(LID_CHECK_UNSUPPLIED.to_string())
        })
        .await
    }

    /// `Authenticate` with both out-of-band checks supplied: the caller's
    /// logind session (for `abort_if_ssh`) and the lid (for
    /// `abort_if_lid_closed`). Each is invoked only when the installed
    /// configuration enables its gate, and neither runs under the handler
    /// mutex. This is what the `#[interface]` glue calls.
    pub async fn authenticate_as_with_checks<F, Fut, L, LFut>(
        &self,
        caller: CallerIdentity,
        user: &str,
        cancel: CancelToken,
        session_check: F,
        lid_check: L,
    ) -> fdo::Result<AuthResult>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<bool, String>> + Send + 'static,
        L: FnOnce() -> LFut + Send + 'static,
        LFut: Future<Output = Result<bool, String>> + Send + 'static,
    {
        self.authenticate_as_with_checks_timeout(
            caller,
            user,
            cancel,
            PROCESS_PROVENANCE_TIMEOUT,
            false,
            session_check,
            lid_check,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn authenticate_as_with_checks_timeout<F, Fut, L, LFut>(
        &self,
        caller: CallerIdentity,
        user: &str,
        cancel: CancelToken,
        check_timeout: Duration,
        silent: bool,
        session_check: F,
        lid_check: L,
    ) -> fdo::Result<AuthResult>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<bool, String>> + Send + 'static,
        L: FnOnce() -> LFut + Send + 'static,
        LFut: Future<Output = Result<bool, String>> + Send + 'static,
    {
        self.run_authentication(
            caller,
            user,
            if silent {
                Method::AuthenticateSilent
            } else {
                Method::Authenticate
            },
            AuthIntent::Authenticate,
            cancel,
            AuthenticateChecks {
                silent,
                session_is_remote: BoundedCheck::new(session_check, check_timeout),
                lid_is_closed: BoundedCheck::new(lid_check, LID_STATE_TIMEOUT),
            },
        )
        .await
    }

    /// The root-only diagnostic entry point behind `facelock test` (N11,
    /// issue #96). Same authentication, same reply shape, two deliberate
    /// differences: a failed attempt charges no rate-limit budget, and the
    /// SSH/lid physical-presence gates are skipped — an admin who is already
    /// root may legitimately diagnose recognition over SSH or with the lid
    /// closed on a docked laptop. Everything else (`disabled`, enrollment,
    /// the rate-limit *check*, `require_ir`) still applies.
    ///
    /// Root-only is what makes that safe, and it is enforced by the same
    /// table-driven [`authorize_method`] as every other privileged method.
    pub async fn test_authenticate_as(
        &self,
        caller: CallerIdentity,
        user: &str,
        cancel: CancelToken,
    ) -> fdo::Result<AuthResult> {
        self.run_authentication(
            caller,
            user,
            Method::TestAuthenticate,
            AuthIntent::Test,
            cancel,
            AuthenticateChecks::unsupplied(
                "TestAuthenticate does not resolve caller session provenance",
                "TestAuthenticate does not resolve the lid",
            ),
        )
        .await
    }

    /// The body both authentication entry points share, so the diagnostic
    /// method cannot drift from the real one: same authorization table, same
    /// capture slot, same handler call, same recoverable-error encoding, same
    /// notification, same redaction. `Authenticate` additionally owns the
    /// non-root caller-provenance boundary above handler preflight. Only
    /// `method` (which authorization applies) and `intent` (what the attempt
    /// costs and which gates run) otherwise differ.
    async fn run_authentication(
        &self,
        caller: CallerIdentity,
        user: &str,
        method: Method,
        intent: AuthIntent,
        cancel: CancelToken,
        checks: AuthenticateChecks,
    ) -> fdo::Result<AuthResult> {
        authorize_method(&caller, method, Some(user))?;
        if method.is_authentication()
            && caller.uid != 0
            && !self.ingress_limiter.check_and_charge(caller.uid)
        {
            warn!(
                caller_uid = caller.uid,
                user, "Authenticate ingress rate limited before shared work"
            );
            return Ok(recoverable_auth_error(ErrorKind::RateLimited.render("")));
        }
        // Busy rejections are charged above, but they should not refresh the
        // idle timer, trigger config reload, or queue for the handler mutex.
        if self.capture_slot.is_busy() {
            return Err(self.capture_slot.busy_error(method.name()));
        }
        let cancellation_checkpoint = self.current.cancellation_epoch();
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        self.maybe_reload_handler();
        let caller_uid = caller.uid;
        let caller_is_root = caller.uid == 0;
        let handler = self.handler.clone();
        let capture_slot = Arc::clone(&self.capture_slot);
        let current = self.current.clone();
        let operation = method.name();

        // Snapshot only the installed environment-gate policy under the
        // handler mutex. Credentials, login1 sessions and the login1 lid are
        // asynchronous D-Bus operations; awaiting any of them while retaining
        // this guard would let a stalled system-bus peer pin all later
        // handler operations and shutdown.
        let (provenance_required, lid_required) = if method.is_authentication() {
            let handler = Arc::clone(&handler);
            let capture_slot = Arc::clone(&capture_slot);
            tokio::task::spawn_blocking(move || {
                let handler = lock_handler_with_timeout_before_capture(
                    &handler,
                    Some((capture_slot.as_ref(), operation)),
                )?;
                Ok::<(bool, bool), fdo::Error>((
                    handler.config.security.abort_if_ssh,
                    handler.config.security.abort_if_lid_closed,
                ))
            })
            .await
            .map_err(|error| fdo::Error::Failed(format!("task join error: {error}")))??
        } else {
            (false, false)
        };

        // Independent reads against the same bus: overlap them so enabling
        // both gates costs one deadline, not two.
        let (provenance, lid) = tokio::join!(
            maybe_check(
                provenance_required,
                "caller session provenance",
                checks.session_is_remote,
                &cancel,
                &current,
                cancellation_checkpoint,
            ),
            maybe_check(
                lid_required,
                "lid state",
                checks.lid_is_closed,
                &cancel,
                &current,
                cancellation_checkpoint,
            ),
        );

        // A cancelled lid read is not a lid fault: nobody is waiting for this
        // request any more. Answer with the frozen `cancelled` class rather
        // than charging the gate for a system event, the same reply the
        // handler gives when capture is cancelled.
        let lid_cancelled = matches!(lid, Some(Err(CheckFailure::Cancelled)));

        let pre_check_context = if method.is_authentication() {
            // An `Err` here is a lid the daemon could not establish, and a
            // `None` is a gate that was off when the policy was snapshotted
            // and may have been switched on since. `pre_check` refuses on
            // either — but only if `abort_if_lid_closed` is still installed
            // when it runs, under the guard below.
            let lid_source = match &lid {
                Some(Ok(closed)) => LidSource::Resolved(*closed),
                Some(Err(CheckFailure::Unresolved(reason))) => {
                    warn!(caller_uid, user, reason, "lid state unavailable");
                    LidSource::Unavailable
                }
                Some(Err(CheckFailure::Cancelled)) | None => LidSource::Unavailable,
            };
            PreCheckContext::daemon_authenticate(lid_source)
        } else {
            intent.pre_check_context()
        };

        let notifier_factory = self.notifier_factory.clone();
        let user = user.to_string();
        let result = tokio::task::spawn_blocking(move || {
            // Keep this guard across both phases. A config reload cannot swap
            // in a new handler after the gates passed but before capture.
            let mut handler = lock_handler_with_timeout_before_capture(
                &handler,
                Some((capture_slot.as_ref(), operation)),
            )?;
            if method.is_authentication() && handler.config.security.abort_if_ssh {
                match provenance {
                    Some(Ok(false)) => {}
                    Some(Ok(true)) => {
                        warn!(
                            caller_uid,
                            user, "remote login session denied for Authenticate"
                        );
                        return Err(fdo::Error::AccessDenied(
                            PROCESS_PROVENANCE_DENIED_MESSAGE.to_string(),
                        ));
                    }
                    Some(Err(reason)) => {
                        warn!(
                            caller_uid,
                            user,
                            reason = %reason,
                            "caller session provenance unavailable"
                        );
                        return Err(fdo::Error::AccessDenied(
                            PROCESS_PROVENANCE_DENIED_MESSAGE.to_string(),
                        ));
                    }
                    None => {
                        // The installed policy changed from disabled to
                        // enabled while this request was outside the lock.
                        // Never perform provenance I/O under the guard and
                        // never admit a request that was not checked under
                        // the policy now governing capture.
                        warn!(
                            caller_uid,
                            user,
                            "caller session provenance unavailable after abort_if_ssh was enabled"
                        );
                        return Err(fdo::Error::AccessDenied(
                            PROCESS_PROVENANCE_DENIED_MESSAGE.to_string(),
                        ));
                    }
                }
            }
            // After the session gate, so a remote caller still gets the
            // uniform provenance denial rather than learning that its
            // request happened to be cancelled.
            if lid_cancelled && handler.config.security.abort_if_lid_closed {
                info!(caller_uid, user, "lid read cancelled, abandoning request");
                return Ok(recoverable_auth_error(
                    crate::auth::CANCELLED_MESSAGE.to_string(),
                ));
            }
            // Preflight may interrogate a camera that was not classified IR
            // at startup; not for a request cancelled since its checkpoint.
            let may_probe =
                || !cancel.is_cancelled() && !current.cancelled_since(cancellation_checkpoint);
            let response = if let Some(response) = handler.preflight_authenticate_with_context(
                &user,
                intent,
                pre_check_context,
                &may_probe,
            ) {
                response
            } else {
                // Only a request whose camera-independent gates passed may
                // become the in-flight capture. A competing request can race
                // the early busy check, so the atomic claim remains required.
                let capture_guard = capture_slot.try_acquire(operation)?;
                // Suspend, ReleaseCamera or shutdown can land while preflight
                // holds the handler but has not claimed the capture slot. The
                // epoch handoff makes that cancel visible before CameraLease
                // considers opening a device.
                let current_guard =
                    current.install_unless_cancelled_since(cancel.clone(), cancellation_checkpoint);
                let response =
                    handler.handle_authenticate_prechecked(user.clone(), intent, &cancel);
                drop(current_guard);
                drop(capture_guard);
                response
            };
            // Notification settings come from the handler's config — the
            // freshest parse, since maybe_reload_handler ran at method entry.
            // No mid-request file re-read (D7).
            let notify_config = handler.config.notification.clone();
            drop(handler);
            match response {
                DaemonResponse::AuthResult(result) => {
                    // Desktop notification, delivered as root via setpriv. NOT
                    // fire-and-forget: the delivery path runs the helper with
                    // `Command::output()`, which waits for the child, and this
                    // runs before the reply below is built — so an auth reply
                    // waits on it. The `Notifier` contract is that delivery
                    // must not FAIL an authentication (errors are logged and
                    // swallowed); staying cheap enough not to delay one is an
                    // obligation of the implementation, not a guarantee of
                    // this call site.
                    notify_auth_outcome(
                        &notify_config,
                        notifier_factory(&user).as_ref(),
                        &result,
                        checks.silent,
                    );

                    Ok(AuthResult {
                        matched: result.matched,
                        model_id: wire_model_id(&result),
                        label: result.label.unwrap_or_default(),
                        similarity: result.similarity as f64,
                    })
                }
                DaemonResponse::Suppressed => {
                    // No enrolled models + suppress_unknown enabled.
                    // Return model_id=-3 as a marker so the PAM module
                    // can map this to PAM_AUTHINFO_UNAVAIL.
                    Ok(AuthResult {
                        matched: false,
                        model_id: -3,
                        label: String::new(),
                        similarity: 0.0,
                    })
                }
                DaemonResponse::Error { message } => Ok(recoverable_auth_error(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?;

        // The similarity score is root-only (a hill-climbing oracle
        // otherwise); the score has already reached the audit log unredacted
        // inside the handler.
        result.map(|auth| auth.redact_similarity_unless_root(caller_is_root))
    }

    /// `cancel` is this request's own token; see [`Self::authenticate_as`].
    pub async fn enroll_as(
        &self,
        caller: CallerIdentity,
        user: &str,
        label: &str,
        cancel: CancelToken,
    ) -> fdo::Result<(u32, u32)> {
        authorize_method(&caller, Method::Enroll, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        self.maybe_reload_handler();
        let capture_guard = self.capture_slot.try_acquire("Enroll")?;
        // Same ordering rule as `run_authentication`: authorized and holding
        // the capture slot, therefore this is the request in flight.
        let _current = self.current.install(cancel.clone());
        let handler = self.handler.clone();
        let user = user.to_string();
        let label = label.to_string();
        tokio::task::spawn_blocking(move || {
            let _capture_guard = capture_guard;
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::Enroll { user, label };
            let response = handler.handle_with_cancel(request, &cancel);
            match response {
                DaemonResponse::Enrolled {
                    model_id,
                    embedding_count,
                } => Ok((model_id, embedding_count)),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn list_models_as(
        &self,
        caller: CallerIdentity,
        user: &str,
    ) -> fdo::Result<Vec<ModelInfo>> {
        authorize_method(&caller, Method::ListModels, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let handler = self.handler.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::ListModels { user };
            let response = handler.handle(request);
            match response {
                DaemonResponse::Models(models) => Ok(models
                    .into_iter()
                    .map(|m| ModelInfo {
                        id: m.id,
                        user: m.user,
                        label: m.label,
                        created_at: m.created_at,
                        embedder_model: m.embedder_model,
                        // D-Bus has no Option: empty string == NULL/legacy.
                        device_id: m.device_id.unwrap_or_default(),
                        key_id: m.key_id.unwrap_or_default(),
                    })
                    .collect()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn remove_model_as(
        &self,
        caller: CallerIdentity,
        user: &str,
        model_id: u32,
    ) -> fdo::Result<()> {
        authorize_method(&caller, Method::RemoveModel, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let handler = self.handler.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::RemoveModel { user, model_id };
            let response = handler.handle(request);
            match response {
                // C8 (Phase E): the wire reply is unit, so "removed" and
                // "nothing to remove" are indistinguishable to the caller.
                DaemonResponse::Removed => Ok(()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn clear_models_as(&self, caller: CallerIdentity, user: &str) -> fdo::Result<()> {
        authorize_method(&caller, Method::ClearModels, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let handler = self.handler.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::ClearModels { user };
            let response = handler.handle(request);
            match response {
                DaemonResponse::Removed => Ok(()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn preview_frame_as(&self, caller: CallerIdentity) -> fdo::Result<Vec<u8>> {
        authorize_method(&caller, Method::PreviewFrame, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let capture_guard = self.capture_slot.try_acquire("PreviewFrame")?;
        let handler = self.handler.clone();
        tokio::task::spawn_blocking(move || {
            let _capture_guard = capture_guard;
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::PreviewFrame;
            let response = handler.handle(request);
            match response {
                DaemonResponse::Frame { jpeg_data } => Ok(jpeg_data),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn preview_detect_frame_as(
        &self,
        caller: CallerIdentity,
        user: &str,
    ) -> fdo::Result<(Vec<u8>, Vec<PreviewFaceInfo>)> {
        // Root-only: preview runs per-frame with neither pre_check nor the
        // rate limiter, so for any weaker caller this method would be a
        // continuous similarity feed at camera framerate.
        authorize_method(&caller, Method::PreviewDetectFrame, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let caller_is_root = caller.uid == 0;

        let capture_guard = self.capture_slot.try_acquire("PreviewDetectFrame")?;
        let handler = self.handler.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let _capture_guard = capture_guard;
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::PreviewDetectFrame { user };
            let response = handler.handle(request);
            match response {
                DaemonResponse::DetectFrame { jpeg_data, faces } => {
                    let jpeg_data = sanitize_preview_jpeg(jpeg_data, caller_is_root);
                    let face_infos: Vec<PreviewFaceInfo> = faces
                        .into_iter()
                        .map(|f| {
                            PreviewFaceInfo {
                                x: f.x as f64,
                                y: f.y as f64,
                                width: f.width as f64,
                                height: f.height as f64,
                                confidence: f.confidence as f64,
                                similarity: f.similarity as f64,
                                recognized: f.recognized,
                            }
                            // Defense in depth: authorization above already
                            // restricts this method to root, but the score
                            // must stay redacted even if that ever regresses.
                            .redact_similarity_unless_root(caller_is_root)
                        })
                        .collect();
                    Ok((jpeg_data, face_infos))
                }
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn list_devices_as(&self, caller: CallerIdentity) -> fdo::Result<Vec<DeviceInfo>> {
        authorize_method(&caller, Method::ListDevices, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        let handler = self.handler.clone();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::ListDevices;
            let response = handler.handle(request);
            match response {
                // C9 (Phase E): the wire DeviceInfo carries no formats, so
                // per-device format/resolution detail is dropped here.
                DaemonResponse::Devices(devices) => Ok(devices
                    .into_iter()
                    .map(|d| DeviceInfo {
                        path: d.path,
                        name: d.name,
                        driver: d.driver,
                        is_ir: d.is_ir,
                    })
                    .collect()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn release_camera_as(&self, caller: CallerIdentity) -> fdo::Result<()> {
        authorize_method(&caller, Method::ReleaseCamera, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        // Cancel the in-flight request before queuing for the handler mutex.
        // If a capture is in flight it holds that mutex, so the store below is
        // the only thing that reaches it — and it is what lets the lock be
        // acquired at all, within one frame instead of at `timeout_secs`.
        self.current.cancel();
        let handler = self.handler.clone();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            let request = DaemonRequest::ReleaseCamera;
            let response = handler.handle(request);
            match response {
                DaemonResponse::Ok => Ok(()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }

    pub async fn ping_as(&self, caller: CallerIdentity) -> fdo::Result<String> {
        authorize_method(&caller, Method::Ping, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        Ok("pong".to_string())
    }

    pub async fn shutdown_as(&self, caller: CallerIdentity) -> fdo::Result<()> {
        authorize_method(&caller, Method::Shutdown, None)?;
        self.last_activity.store(now_secs(), Ordering::Relaxed);
        // Same reason as `ReleaseCamera`: stop the capture before waiting on
        // the mutex it is holding.
        self.current.cancel();
        let handler = self.handler.clone();
        tokio::task::spawn_blocking(move || {
            let mut handler = lock_handler_with_timeout(&handler)?;
            match handler.handle(DaemonRequest::Shutdown) {
                DaemonResponse::Ok => Ok(()),
                DaemonResponse::Error { message } => Err(fdo::Error::Failed(message)),
                other => Err(fdo::Error::Failed(format!(
                    "unexpected response: {other:?}"
                ))),
            }
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("task join error: {e}")))?
    }
}

impl FacelockService<Camera<'static>, FaceEngine> {
    async fn authenticate_request(
        &self,
        hdr: zbus::message::Header<'_>,
        connection: &zbus::Connection,
        ctxt: SignalEmitter<'_>,
        user: &str,
        silent: bool,
    ) -> fdo::Result<AuthResult> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        let caller_uid = caller.uid;
        let sender = hdr.sender().map(|sender| sender.to_owned().into());
        let session_connection = connection.clone();
        let lid_connection = connection.clone();
        // One token for this call and nothing else. zbus dispatches each
        // method in its own task, so anything shared between calls is shared
        // between *concurrent* calls: a token owned by the service could be
        // cleared out from under an in-flight request by a second caller, and
        // a departure watch subscribed against it would cancel whoever
        // happened to be running when some other client exited. Minted fresh
        // here, watched here, and passed down — nobody else can reach it
        // (ADR 008 §5).
        let cancel = CancelToken::new();
        let _watch = watch_caller_departure(connection, hdr.sender(), cancel.clone()).await;
        let result = self
            .authenticate_as_with_checks_timeout(
                caller,
                user,
                cancel,
                PROCESS_PROVENANCE_TIMEOUT,
                silent,
                move || async move {
                    caller_session_is_remote(&session_connection, sender, caller_uid).await
                },
                move || async move { logind_lid_is_closed(&lid_connection).await },
            )
            .await;

        // Emit auth_attempted signal (best-effort, don't fail auth if signal
        // fails). The payload deliberately carries no similarity score — the
        // raw biometric score is a spoof-tuning oracle for anyone able to
        // receive the broadcast; `matched` + user is enough for consumers.
        if let Ok(ref auth_result) = result {
            let _ = Self::auth_attempted(&ctxt, user, auth_result.matched).await;
        }

        result
    }
}

#[interface(name = "org.facelock.Daemon")]
impl FacelockService<Camera<'static>, FaceEngine> {
    async fn authenticate(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        user: &str,
    ) -> fdo::Result<AuthResult> {
        self.authenticate_request(hdr, connection, ctxt, user, false)
            .await
    }

    async fn authenticate_silent(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        user: &str,
    ) -> fdo::Result<AuthResult> {
        self.authenticate_request(hdr, connection, ctxt, user, true)
            .await
    }

    /// The root-only diagnostic counterpart of `Authenticate`, behind
    /// `facelock test`. Identical wire shape (`s` in, `AuthResult` out,
    /// same `-1`/`-2`/`-3` sentinels) — see
    /// [`FacelockService::test_authenticate_as`] for the two behavioral
    /// differences.
    async fn test_authenticate(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(signal_emitter)] ctxt: SignalEmitter<'_>,
        user: &str,
    ) -> fdo::Result<AuthResult> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        let cancel = CancelToken::new();
        let _watch = watch_caller_departure(connection, hdr.sender(), cancel.clone()).await;
        let result = self.test_authenticate_as(caller, user, cancel).await;

        // Emitted for the same reason and with the same payload as
        // `Authenticate`'s: a camera-backed attempt happened for `user`.
        if let Ok(ref auth_result) = result {
            let _ = Self::auth_attempted(&ctxt, user, auth_result.matched).await;
        }

        result
    }

    async fn enroll(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        user: &str,
        label: &str,
    ) -> fdo::Result<(u32, u32)> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        // `facelock enroll` is a long capture loop; Ctrl-C on the CLI drops
        // its bus connection and must end it, not leave the camera running
        // to the enrollment deadline.
        let cancel = CancelToken::new();
        let _watch = watch_caller_departure(connection, hdr.sender(), cancel.clone()).await;
        self.enroll_as(caller, user, label, cancel).await
    }

    async fn list_models(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        user: &str,
    ) -> fdo::Result<Vec<ModelInfo>> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.list_models_as(caller, user).await
    }

    async fn remove_model(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        user: &str,
        model_id: u32,
    ) -> fdo::Result<()> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.remove_model_as(caller, user, model_id).await
    }

    async fn clear_models(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        user: &str,
    ) -> fdo::Result<()> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.clear_models_as(caller, user).await
    }

    async fn preview_frame(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<Vec<u8>> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.preview_frame_as(caller).await
    }

    async fn preview_detect_frame(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        user: &str,
    ) -> fdo::Result<(Vec<u8>, Vec<PreviewFaceInfo>)> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.preview_detect_frame_as(caller, user).await
    }

    async fn list_devices(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<Vec<DeviceInfo>> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.list_devices_as(caller).await
    }

    async fn release_camera(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<()> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.release_camera_as(caller).await
    }

    async fn ping(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<String> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.ping_as(caller).await
    }

    async fn shutdown(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> fdo::Result<()> {
        let caller = resolve_caller_identity(&hdr, connection).await?;
        self.shutdown_as(caller).await
    }

    /// Signal emitted after each authentication attempt.
    ///
    /// Carries only the user and the match outcome — never the raw
    /// similarity score (an information leak / spoof-tuning oracle).
    /// The bus policy additionally restricts who may receive this signal.
    #[zbus(signal)]
    async fn auth_attempted(
        emitter: &SignalEmitter<'_>,
        user: &str,
        matched: bool,
    ) -> zbus::Result<()>;
}

/// Map an auth outcome to its desktop notification and deliver it through
/// the injected notifier, honoring the notification config.
///
/// Pure decision + injected delivery: the tests below assert emit/no-emit
/// with a recording notifier; production passes the per-user desktop
/// notifier built by the injected [`NotifierFactory`].
fn notify_auth_outcome(
    config: &facelock_core::config::NotificationConfig,
    notifier: &dyn Notifier,
    result: &facelock_core::types::MatchResult,
    silent: bool,
) {
    let policy = if result.matched {
        config.notify_on_success
    } else {
        config.notify_on_failure
    };
    if !policy.enabled(silent) {
        return;
    }
    let event = if result.matched {
        NotifyEvent::Success {
            label: result.label.clone(),
            similarity: result.similarity,
        }
    } else {
        NotifyEvent::Failure {
            reason: "no match".into(),
        }
    };
    notify_desktop_if_enabled(config, notifier, &event);
}

/// Run the daemon's D-Bus server until shutdown (signal, D-Bus `Shutdown`,
/// or idle timeout). Blocking: builds its own multi-threaded tokio runtime.
///
/// Takes a [`CapabilitiesDropped`] because building that runtime is the point
/// of no return for the capability narrowing: `Builder::build()` spawns the
/// worker threads, each worker's blocking-pool threads descend from a worker,
/// and every D-Bus method body runs its real work on one of those. A thread
/// keeps the credentials it was created with, so a narrowing that happens
/// after this line reaches none of them. The token is the caller's proof it
/// happened before.
pub fn run(
    handler: ProductionHandler,
    idle_timeout_secs: u64,
    startup_config_mtime: Option<std::time::SystemTime>,
    rebuild: Option<ProductionRebuild>,
    notifier_factory: NotifierFactory,
    _narrowed: &CapabilitiesDropped,
) -> Result<(), ServerError> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(run_dbus_server(
        handler,
        idle_timeout_secs,
        startup_config_mtime,
        rebuild,
        notifier_factory,
    ))
}

/// Bitmask (low 32-bit word, caps 0-31) of the capabilities the daemon keeps
/// after startup: CAP_SETUID (bit 7) and CAP_SETGID (bit 6).
///
/// These two are required for the desktop-notification privilege-drop: the
/// daemon runs as root and execs `runuser`/`su` to `setgroups()` + `setuid()`
/// into the user's session bus (see `notifications.rs::send_as_user`). Under
/// `NoNewPrivileges` that exec cannot regain privilege, so the caps must be
/// retained — and held in the inheritable set so systemd `AmbientCapabilities`
/// survives the exec into the non-setuid `runuser`. Every other capability is
/// dropped. Factored into a pure `const fn` so the mask can be unit-tested
/// without calling `capset` (which needs privilege and may fail in CI).
const fn retained_capability_mask() -> u32 {
    // CAP_SETGID = 6, CAP_SETUID = 7.
    (1 << 7) | (1 << 6)
}

/// The part of [`retained_capability_mask`] this process can actually keep,
/// given what it currently holds as `permitted`.
///
/// `capset(2)` requires the new permitted set to be a subset of the old one,
/// and enforces it *wholesale*: a request naming one capability the process
/// does not have is rejected in its entirety and drops nothing at all. So the
/// retained mask cannot be requested absolutely. An operator who wants no
/// desktop notifications and writes a drop-in with
/// `CapabilityBoundingSet=CAP_CHOWN` + `AmbientCapabilities=` starts the
/// daemon with `permitted == {CAP_CHOWN}`; an absolute request for
/// `{CAP_SETUID, CAP_SETGID}` returns `EPERM`, `CAP_CHOWN` survives, the
/// read-back below calls that a violation, and `Restart=on-failure` turns a
/// legitimate narrower configuration into a permanent 3-second restart loop —
/// with the journal blaming the wrong thing.
///
/// Intersecting first makes the call only ever *remove*, so it cannot fail for
/// this reason, and a narrower-than-retained start lands in the "warn and
/// serve" branch the asymmetric policy describes instead of the fatal one.
/// Whatever comes back, `CAP_CHOWN` is not in it: the mask has no bit 0.
const fn capabilities_to_keep(permitted: u64) -> u32 {
    (permitted & retained_capability_mask() as u64) as u32
}

/// Proof that the capability narrowing has already run, on a thread that is an
/// ancestor of every thread the process goes on to create.
///
/// Linux capabilities and `PR_SET_NO_NEW_PRIVS` are per-*thread* attributes:
/// `capset(2)`/`prctl(2)` with `hdr.pid == 0` change the calling thread and
/// nothing else, and a thread that already exists keeps what it had for as
/// long as it lives. (This is why libcap ships `libpsx` to broadcast a
/// capability change across a process's threads.) Narrowing therefore has to
/// happen while the daemon is still single-threaded — before
/// `FaceEngine::load` brings up ONNX Runtime's intra-op pools and before
/// [`run`] builds the tokio runtime.
///
/// That ordering is not something [`run`] can verify for itself, and a
/// read-back cannot catch a mistake either: `capget(pid = 0)` inspects the one
/// thread that *did* drop, so the verification would be self-confirming. A
/// token only [`drop_capabilities_or_refuse`] can mint moves the requirement
/// to where the compiler checks it.
#[derive(Debug)]
pub struct CapabilitiesDropped(());

/// CAP_CHOWN's capability number.
///
/// Named because docs/security.md makes a promise about this one specifically:
/// the shipped unit puts CAP_CHOWN in the daemon's *bounding* set (never the
/// ambient set) for two startup-only chowns — `ensure_state_layout` and the
/// enrollment-marker reconcile (#137) — and the drop below is the whole of
/// what takes it away again before the first authentication.
const CAP_CHOWN: u32 = 0;

/// The capability sets a process actually holds, as read back from `capget`.
///
/// Each field is a mask over capability numbers 0-63: the two 32-bit words
/// `_LINUX_CAPABILITY_VERSION_3` uses, low word in the low half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HeldCapabilities {
    effective: u64,
    permitted: u64,
    inheritable: u64,
}

/// Capabilities held beyond [`retained_capability_mask`], across all three sets.
///
/// Zero means the daemon holds exactly what it promised to hold — nothing
/// wider. Deliberately one-sided: it answers "is anything *extra* still here?"
/// and never "are the retained caps present?". A daemon started under a
/// narrower capability set than the shipped unit grants (an operator edit, an
/// unusual container) holds *fewer* caps than the mask, which costs
/// notifications and nothing else — it is not a security failure and must not
/// stop the daemon.
///
/// The ambient set needs no separate check: the kernel clears a capability
/// from ambient the moment it leaves permitted or inheritable, so an ambient
/// cap that survived is a permitted cap that survived.
///
/// Pure so the policy is testable without privilege or syscalls — the same
/// reason [`retained_capability_mask`] is a `const fn`.
const fn capabilities_beyond_retained(held: HeldCapabilities) -> u64 {
    let want = retained_capability_mask() as u64;
    (held.effective | held.permitted | held.inheritable) & !want
}

/// Render a capability mask for a log line: the hex `capsh --decode=` takes,
/// with CAP_CHOWN called out by name when present because that is the one
/// docs/security.md names.
fn describe_capability_mask(mask: u64) -> String {
    if mask & (1u64 << CAP_CHOWN) != 0 {
        format!("{mask:#018x} (includes CAP_CHOWN)")
    } else {
        format!("{mask:#018x}")
    }
}

// capget/capset use syscall numbers directly since libc doesn't expose the cap
// structs on all platforms. Shared by the drop and by the read-back that
// verifies it.
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Default)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// `_LINUX_CAPABILITY_VERSION_3`. Two [`CapData`] words: caps 0-31, then 32-63.
const LINUX_CAP_V3: u32 = 0x2008_0522;

/// Drop every Linux capability except `keep`, and set PR_SET_NO_NEW_PRIVS.
///
/// By the time this runs the daemon has converged the state layout and the
/// enrollment markers — the only two things it ever needed `CAP_CHOWN` for —
/// so it no longer needs any elevated capability EXCEPT the two required to
/// drop privilege for desktop notifications (`runuser` →
/// `setgroups`/`setuid`). `keep` comes from [`capabilities_to_keep`] and is
/// therefore always a subset of what is currently permitted; it goes in the
/// effective, permitted, AND inheritable sets, and everything else is cleared.
///
/// **Per-thread.** `hdr.pid = 0` means the calling thread, so this narrows one
/// thread and every thread created from it afterwards — see
/// [`CapabilitiesDropped`] for why that constrains where it may be called.
///
/// Returns `Ok(())` on success. Callers must not treat an error as merely
/// advisory: [`drop_capabilities_or_refuse`] is the entry point, and it decides
/// what a failure costs by *reading back* what is actually held.
fn drop_capabilities(keep: u32) -> std::result::Result<(), String> {
    unsafe {
        // Prevent the process (and children) from ever gaining new privileges
        let ret = libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        if ret != 0 {
            return Err(format!(
                "prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // Retain `keep` — normally CAP_SETUID + CAP_SETGID, the two the
        // runuser/su notification privilege-drop needs; clear every other
        // capability. The retained bits go in effective, permitted, AND
        // inheritable — the inheritable set is what lets systemd
        // AmbientCapabilities keep these caps across the exec into the
        // non-setuid `runuser` under NoNewPrivileges. V3 uses two CapData
        // structs (caps 0-31 and 32-63); the retained caps (6, 7) live in the
        // low word, so the high word stays fully zeroed — which is also what
        // clears anything above 31.
        let mut header = CapHeader {
            version: LINUX_CAP_V3,
            pid: 0,
        };
        let mut data = [
            CapData {
                effective: keep,
                permitted: keep,
                inheritable: keep,
            },
            CapData {
                effective: 0,
                permitted: 0,
                inheritable: 0,
            },
        ];
        let ret = libc::syscall(
            libc::SYS_capset,
            &mut header as *mut CapHeader,
            data.as_mut_ptr(),
        );
        if ret != 0 {
            return Err(format!(
                "capset syscall failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

/// Ask the kernel which capabilities this process actually holds.
///
/// `capget` is in `@system-service`, so the unit's seccomp allowlist permits
/// it (docs/security.md, Phase 3).
fn read_capabilities() -> std::result::Result<HeldCapabilities, String> {
    let mut header = CapHeader {
        version: LINUX_CAP_V3,
        pid: 0,
    };
    let mut data = [CapData::default(), CapData::default()];
    // SAFETY: `header` and `data` are correctly sized and aligned for
    // _LINUX_CAPABILITY_VERSION_3, which requires exactly two CapData words.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_capget,
            &mut header as *mut CapHeader,
            data.as_mut_ptr(),
        )
    };
    if ret != 0 {
        return Err(format!(
            "capget syscall failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let word = |lo: u32, hi: u32| u64::from(lo) | (u64::from(hi) << 32);
    Ok(HeldCapabilities {
        effective: word(data[0].effective, data[1].effective),
        permitted: word(data[0].permitted, data[1].permitted),
        inheritable: word(data[0].inheritable, data[1].inheritable),
    })
}

/// Drop capabilities, verify the drop actually happened, and refuse to serve if
/// it did not.
///
/// **Call this from the daemon's main thread, before anything spawns a
/// thread.** The narrowing is per-thread and is inherited only forwards; see
/// [`CapabilitiesDropped`], the token this returns, which [`run`] demands.
///
/// This used to log `failed to drop capabilities (continuing)` and carry on.
/// That was tolerable while the dropped set held nothing the security model had
/// promised to remove — the two retained caps were the whole story, and a
/// failed drop cost only the "narrowed after init" nicety. It is not tolerable
/// now: the shipped unit's bounding set includes **CAP_CHOWN** for two
/// startup-only chowns (#137), and docs/security.md tells the reader it is
/// "never held while authenticating anyone". A warning cannot keep that
/// promise — a failed drop would leave the daemon serving every authentication
/// with `chown(2)` in reach, announced only in the journal.
///
/// So the guarantee is *checked* rather than assumed: `capget` reports what the
/// kernel really left behind, and anything beyond
/// [`retained_capability_mask`] ends startup. Verifying beats trusting
/// `capset`'s return code — it also catches a mask that stopped being what this
/// code thinks it is.
///
/// The refusal is deliberately narrow, and asymmetric:
///
/// - **Extra capabilities held → fatal.** The daemon exits before the first
///   authentication. PAM degrades to the password, exactly as it does when the
///   daemon is not running at all, so this is never a lockout — the same
///   trade `state_layout::ensure_state_layout` already makes a few lines
///   earlier in startup, and the same "fail closed" convention as the model
///   SHA-256 check.
/// - **Drop failed but nothing extra is held → warn and continue.** Nothing
///   about the security model is violated, and refusing here would turn an
///   operator's hardening edit into a daemon that will not run.
/// - **The read-back itself failed → fatal.** An unverifiable guarantee is not
///   a guarantee.
///
/// A daemon started under a narrower capability set than the shipped unit
/// grants reaches none of those branches any more: [`capabilities_to_keep`]
/// asks only for capabilities the process already has, so the drop succeeds
/// and simply keeps less.
pub fn drop_capabilities_or_refuse() -> std::result::Result<CapabilitiesDropped, ServerError> {
    let refuse = |m: String| ServerError::Capabilities(m);

    // Read before dropping: the request has to be a subset of what is already
    // permitted or the kernel rejects it wholesale and nothing is dropped.
    let before = read_capabilities()
        .map_err(|e| refuse(format!("could not read the capabilities to drop: {e}")))?;
    let keep = capabilities_to_keep(before.permitted);
    let dropped = drop_capabilities(keep);

    let held = read_capabilities().map_err(|e| {
        refuse(format!(
            "could not verify that capabilities were dropped: {e}"
        ))
    })?;
    let extra = capabilities_beyond_retained(held);
    if extra != 0 {
        let why = match &dropped {
            Ok(()) => "the drop reported success".to_string(),
            Err(e) => format!("the drop failed: {e}"),
        };
        return Err(refuse(format!(
            "still holding capabilities that must be dropped before serving: {} ({why})",
            describe_capability_mask(extra)
        )));
    }

    match dropped {
        Ok(()) if keep == retained_capability_mask() => info!(
            "narrowed to CAP_SETUID+CAP_SETGID for the notification privilege-drop before any \
             other thread exists; verified all others dropped (including CAP_CHOWN) and set \
             no-new-privs"
        ),
        Ok(()) => warn!(
            "started under a narrower capability set than the shipped unit grants: kept {keep:#010x} \
             of the retained mask, so desktop notifications may not work. Everything else, \
             CAP_CHOWN included, is dropped and verified."
        ),
        Err(e) => warn!(
            "capability drop reported a failure, but nothing beyond the retained set is held — \
             desktop notifications may not work: {e}"
        ),
    }
    Ok(CapabilitiesDropped(()))
}

async fn run_dbus_server(
    handler: ProductionHandler,
    idle_timeout_secs: u64,
    startup_config_mtime: Option<std::time::SystemTime>,
    rebuild: Option<ProductionRebuild>,
    notifier_factory: NotifierFactory,
) -> Result<(), ServerError> {
    // Production builds the service through the same constructor the tests
    // use, so an invariant added to `new` cannot silently skip the only
    // instance that authenticates anyone. The struct literal this replaces
    // existed to keep the two handles below; cloning them back off the
    // service is what that cost.
    let service = FacelockService::new(handler, startup_config_mtime, rebuild, notifier_factory);
    let handler = service.handler.clone();
    let last_activity = service.last_activity.clone();
    let current_request = service.current_request();

    let _connection = zbus::connection::Builder::system()
        .name(BUS_NAME)
        .serve_at(OBJECT_PATH, service)
        .build()
        .await?;

    info!("facelock daemon running on D-Bus system bus as {BUS_NAME}");

    // The capability narrowing does NOT happen here. It used to, on the
    // reasoning that a failure after the bus name is claimed is one clients
    // pay for — but by this line the process is long since multi-threaded
    // (ONNX Runtime's intra-op pools, then every tokio worker), and the
    // narrowing only ever reaches the calling thread and its descendants. The
    // threads that actually serve `Authenticate` would have kept CAP_CHOWN for
    // the daemon's whole life, and the `capget` read-back — also per-thread —
    // would have inspected the one thread that did drop and confirmed itself.
    //
    // So it moved to the top of `commands::daemon::run`, before anything
    // spawns a thread, and `run` demands the `CapabilitiesDropped` token as
    // proof. The bus-name argument gets simpler rather than weaker: refusing
    // before the name is claimed means no client ever sees a half-privileged
    // daemon at all.

    // Spawn a background task to release the camera on system suspend.
    // Best-effort: if logind is unavailable, log a warning and continue.
    let handler_for_sleep = handler.clone();
    let current_for_sleep = current_request.clone();
    tokio::spawn(async move {
        if let Err(e) = watch_sleep_signals(handler_for_sleep, current_for_sleep).await {
            tracing::warn!("failed to watch logind sleep signals: {e}");
        }
    });

    // Wait for shutdown signal (SIGTERM or SIGINT)
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            info!("received SIGINT, shutting down");
        }
        _ = sigterm.recv() => {
            info!("received SIGTERM, shutting down");
        }
        _ = poll_shutdown(handler, last_activity, idle_timeout_secs) => {
            info!("shutdown requested via D-Bus or idle timeout, shutting down");
        }
    }

    info!("goodbye");
    Ok(())
}

/// Watch for logind `PrepareForSleep` signals.
///
/// On suspend (arg=true), release the camera so V4L2 handles don't go stale.
/// On resume (arg=false), just log — the camera will be re-acquired on demand.
///
/// Manual testing:
/// ```bash
/// # Start daemon, then:
/// sudo systemctl suspend
/// # After resume, check: journalctl -u facelock-daemon --since "5 min ago"
/// ```
async fn watch_sleep_signals(
    handler: Arc<Mutex<ProductionHandler>>,
    current: CurrentRequest,
) -> zbus::Result<()> {
    let connection = zbus::Connection::system().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        LOGIND_SERVICE,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await?;

    let mut stream = proxy.receive_signal("PrepareForSleep").await?;
    info!("watching logind PrepareForSleep signals for camera suspend/resume");

    while let Some(signal) = stream.next().await {
        let suspending: bool = signal.body().deserialize().unwrap_or(false);
        if suspending {
            // Lock-free and first: a capture in flight is holding the handler
            // mutex, so its token is the only thing that reaches it. This
            // replaces the old single `try_lock` that gave up with a "handler
            // busy" warning and left the camera streaming into suspend.
            current.cancel();
            let handler = handler.clone();
            let _ = tokio::task::spawn_blocking(move || {
                // The cancelled request exits within one frame and drops the
                // lock; wait about that long for it rather than giving up
                // immediately (ADR 008 §8).
                let deadline = Instant::now() + SUSPEND_RELEASE_WAIT;
                loop {
                    match handler.try_lock() {
                        Ok(mut h) => {
                            h.handle(DaemonRequest::ReleaseCamera);
                            info!("released camera for suspend");
                            return;
                        }
                        Err(TryLockError::Poisoned(e)) => {
                            e.into_inner().handle(DaemonRequest::ReleaseCamera);
                            info!("released camera for suspend (recovered poisoned lock)");
                            return;
                        }
                        Err(TryLockError::WouldBlock) => {
                            if Instant::now() >= deadline {
                                warn!(
                                    "could not release camera for suspend within {SUSPEND_RELEASE_WAIT:?}: \
                                     handler still busy (the camera closes when the request returns)"
                                );
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            })
            .await;
        } else {
            info!("resumed from suspend, camera will reacquire on demand");
        }
    }
    Ok(())
}

/// Poll the handler's shutdown_requested flag, idle camera release, and idle timeout.
/// All mutex access goes through spawn_blocking to avoid blocking the
/// tokio runtime (which would deadlock D-Bus method dispatch).
async fn poll_shutdown(
    handler: Arc<Mutex<ProductionHandler>>,
    last_activity: Arc<AtomicU64>,
    idle_timeout_secs: u64,
) {
    loop {
        tokio::time::sleep(CAMERA_POLL_INTERVAL).await;

        // Check idle timeout (0 = disabled)
        if idle_timeout_secs > 0 {
            let last = last_activity.load(Ordering::Relaxed);
            let now = now_secs();
            if now.saturating_sub(last) >= idle_timeout_secs {
                info!(
                    idle_secs = now.saturating_sub(last),
                    timeout = idle_timeout_secs,
                    "idle timeout reached, initiating shutdown"
                );
                return;
            }
        }

        let handler = handler.clone();
        let should_shutdown = tokio::task::spawn_blocking(move || {
            if let Ok(mut h) = handler.try_lock() {
                if h.shutdown_requested {
                    return true;
                }
                h.expire_camera(Instant::now());
            }
            false
        })
        .await
        .unwrap_or(false);

        if should_shutdown {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    use std::os::fd::{FromRawFd, OwnedFd};

    use facelock_core::config::{Config, NotificationConfig, NotificationMode};
    use facelock_core::notify::{Notifier, NullNotifier};
    use facelock_core::types::{CameraCaps, MatchResult};
    use facelock_store::FaceStore;
    use facelock_test_support::{MockCamera, MockFaceEngine, fixtures};

    fn caller(uid: u32, username: Option<&str>) -> CallerIdentity {
        CallerIdentity {
            uid,
            username: username.map(str::to_string),
        }
    }

    fn pidfd_for(pid: u32) -> OwnedFd {
        // SAFETY: pidfd_open returns a new owned descriptor on success. The
        // result is checked before ownership is constructed.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) as i32 };
        assert!(
            raw >= 0,
            "pidfd_open failed: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: `raw` is a fresh descriptor returned by pidfd_open above.
        unsafe { OwnedFd::from_raw_fd(raw) }
    }

    #[tokio::test]
    async fn processfd_credentials_fail_closed_when_the_fd_is_missing_or_invalid() {
        let missing = zbus::fdo::ConnectionCredentials::default();
        assert!(matches!(
            processfd_session_is_remote(&missing, |_| async { Ok(false) }).await,
            Err(ProcessProvenanceError::Missing)
        ));

        let regular: OwnedFd = tempfile::tempfile().expect("regular file").into();
        let invalid = zbus::fdo::ConnectionCredentials::default().set_process_fd(regular.into());
        assert!(matches!(
            processfd_session_is_remote(&invalid, |_| async { Ok(false) }).await,
            Err(ProcessProvenanceError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_live_processfd_is_the_only_source_of_the_logind_pid() {
        let credentials = zbus::fdo::ConnectionCredentials::default()
            .set_process_id(u32::MAX)
            .set_process_fd(pidfd_for(std::process::id()).into());

        let remote = processfd_session_is_remote(&credentials, |pid| async move {
            assert_eq!(pid, std::process::id());
            Ok(false)
        })
        .await
        .expect("live self pidfd");

        assert!(!remote);
    }

    #[tokio::test]
    async fn a_dead_processfd_fails_closed_before_logind_lookup() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn child");
        let process_fd = pidfd_for(child.id());
        child.kill().expect("kill child");
        child.wait().expect("reap child");
        let credentials =
            zbus::fdo::ConnectionCredentials::default().set_process_fd(process_fd.into());

        let result = processfd_session_is_remote(&credentials, |_| async {
            panic!("a dead identity must not reach logind")
        })
        .await;
        assert!(matches!(result, Err(ProcessProvenanceError::Dead)));
    }

    #[tokio::test]
    async fn death_during_lookup_cannot_authorize_a_reused_numeric_pid() {
        let mut liveness = VecDeque::from([true, false]);
        let result = stable_process_session_is_remote(
            4242,
            || Ok(liveness.pop_front().expect("two liveness checks")),
            |pid| async move {
                assert_eq!(pid, 4242);
                // Even if logind answered for a process that reused 4242,
                // the dead pidfd below must make this answer unusable.
                Ok(false)
            },
        )
        .await;

        assert!(matches!(result, Err(ProcessProvenanceError::Dead)));
        assert!(liveness.is_empty());
    }

    #[tokio::test]
    async fn stable_process_session_preserves_loginds_local_or_remote_answer() {
        assert!(
            !stable_process_session_is_remote(10, || Ok(true), |_| async { Ok(false) })
                .await
                .unwrap()
        );
        assert!(
            stable_process_session_is_remote(11, || Ok(true), |_| async { Ok(true) })
                .await
                .unwrap()
        );
    }

    fn session(remote: bool, seat: &str, kind: &str, active: bool) -> UserSessionFacts {
        UserSessionFacts {
            remote,
            seat: seat.to_owned(),
            kind: kind.to_owned(),
            active,
        }
    }

    fn local_wayland() -> UserSessionFacts {
        session(false, "seat0", "wayland", true)
    }

    /// The `class=manager` session logind creates for `user@UID.service`.
    fn manager_session() -> UserSessionFacts {
        session(false, "", "unspecified", true)
    }

    async fn fallback(
        unit: Result<&'static str, &'static str>,
        sessions: Vec<UserSessionFacts>,
    ) -> Result<bool, String> {
        user_manager_session_is_remote(
            1000,
            || async move { unit.map(str::to_owned).map_err(str::to_owned) },
            |owner_uid| async move {
                assert_eq!(owner_uid, 1000);
                Ok(sessions)
            },
        )
        .await
    }

    fn method_error(name: &str) -> zbus::Error {
        let message = zbus::Message::method_call("/org/freedesktop/login1", "GetSessionByPID")
            .build(&())
            .expect("method call message");
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name).expect("error name"),
            Some("PID 4242 does not belong to any known session".to_owned()),
            message,
        )
    }

    #[test]
    fn only_no_session_for_pid_earns_the_user_manager_fallback() {
        assert!(is_no_session_for_pid(&method_error(
            "org.freedesktop.login1.NoSessionForPID"
        )));
        assert!(!is_no_session_for_pid(&method_error(
            "org.freedesktop.DBus.Error.AccessDenied"
        )));
        assert!(!is_no_session_for_pid(&method_error(
            "org.freedesktop.login1.NoSuchSession"
        )));
        assert!(!is_no_session_for_pid(&zbus::Error::InvalidReply));
    }

    #[tokio::test]
    async fn user_manager_caller_with_an_active_local_session_is_local() {
        for local in [
            local_wayland(),
            session(false, "seat0", "x11", true),
            // A local text console.
            session(false, "seat0", "tty", true),
        ] {
            assert_eq!(
                fallback(
                    Ok("user@1000.service"),
                    vec![local.clone(), manager_session()]
                )
                .await,
                Ok(false),
                "{local:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_remote_session_beside_a_local_desktop_does_not_refuse() {
        // `abort_if_ssh` is about the caller; other sessions are not consulted.
        for remote in [
            session(true, "", "tty", true),
            session(true, "", "tty", false),
        ] {
            assert_eq!(
                fallback(Ok("user@1000.service"), vec![local_wayland(), remote]).await,
                Ok(false)
            );
        }
    }

    #[tokio::test]
    async fn a_failed_unit_lookup_refuses_without_enumerating_sessions() {
        let result = user_manager_session_is_remote(
            1000,
            || async { Err("systemd GetUnitByPID(4242) failed: NoUnitForPID".to_owned()) },
            |_| async { panic!("sessions must not be read for an unresolved unit") },
        )
        .await;
        let reason = result.expect_err("no unit refuses");
        assert!(reason.starts_with("no logind session and unit lookup failed for caller UID 1000"));
        assert!(reason.contains("NoUnitForPID"));
        assert!(!reason.contains("not in user@1000.service"));
    }

    #[tokio::test]
    async fn a_unit_other_than_the_callers_user_manager_refuses() {
        for unit in [
            "sshd.service",
            "user@1001.service",
            "user@01000.service",
            "user@1000.service.d",
            "user-1000.slice",
            "session-3.scope",
            "",
        ] {
            let result = user_manager_session_is_remote(
                1000,
                || async move { Ok(unit.to_owned()) },
                |_| async { panic!("sessions must not be read for {unit:?}") },
            )
            .await;
            let reason = result.expect_err("foreign unit refuses");
            assert!(
                reason.starts_with("no logind session and caller is not in user@1000.service"),
                "{unit:?}: {reason}"
            );
        }
    }

    #[test]
    fn the_user_manager_unit_must_match_the_verified_caller_uid() {
        assert_eq!(
            classify_caller_unit(1000, "user@1000.service"),
            Ok(UnitProvenance::UserManager { owner_uid: 1000 })
        );
        assert!(matches!(
            classify_caller_unit(1001, "user@1000.service"),
            Err(UserManagerRefusal::NotInUserManager { uid: 1001, .. })
        ));
    }

    /// A display-manager greeter's PAM worker or `login` before its session
    /// is registered: root, no session, a system service.
    #[tokio::test]
    async fn a_root_system_service_with_no_session_is_local() {
        for unit in [
            "gdm.service",
            "sddm.service",
            "getty@tty1.service",
            "polkit-agent-helper@1.service",
        ] {
            let result = user_manager_session_is_remote(
                0,
                || async move { Ok(unit.to_owned()) },
                |_| async { panic!("sessions must not be read for a root system service") },
            )
            .await;
            assert_eq!(result, Ok(false), "{unit:?}");
        }
    }

    #[tokio::test]
    async fn a_root_caller_in_neither_a_user_manager_nor_a_system_service_refuses() {
        for unit in [
            "session-3.scope",
            "init.scope",
            "user-1000.slice",
            "sshd.service",
            "sshd@3-10.0.0.2:22-10.0.0.9:51234.service",
            "ssh.service",
            "ssh@7-10.0.0.2:22-10.0.0.9:51235.service",
            ".service",
            "",
        ] {
            let result = user_manager_session_is_remote(
                0,
                || async move { Ok(unit.to_owned()) },
                |_| async { panic!("sessions must not be read for {unit:?}") },
            )
            .await;
            let reason = result.expect_err("root outside a service refuses");
            assert!(
                reason.starts_with(
                    "no logind session and root caller is in neither a user manager nor a system service"
                ),
                "{unit:?}: {reason}"
            );
        }
    }

    /// `sudo` typed into a terminal the user manager started: root in
    /// `user@1000.service`, decided by user 1000's sessions.
    #[tokio::test]
    async fn a_root_caller_in_a_user_manager_defers_to_that_users_sessions() {
        let accepted = user_manager_session_is_remote(
            0,
            || async { Ok("user@1000.service".to_owned()) },
            |owner_uid| async move {
                assert_eq!(owner_uid, 1000);
                Ok(vec![local_wayland()])
            },
        )
        .await;
        assert_eq!(accepted, Ok(false));

        let refused = user_manager_session_is_remote(
            0,
            || async { Ok("user@1000.service".to_owned()) },
            |_| async { Ok(vec![manager_session()]) },
        )
        .await;
        assert_eq!(
            refused.expect_err("no local session refuses"),
            "caller is in user@1000.service but user 1000 has no active local session"
        );
    }

    #[tokio::test]
    async fn no_active_local_session_refuses() {
        let cases: [Vec<UserSessionFacts>; 6] = [
            // No sessions at all.
            vec![],
            // Only the user manager's own session.
            vec![manager_session()],
            // A graphical session on another VT.
            vec![session(false, "seat0", "wayland", false), manager_session()],
            // A graphical type with no seat.
            vec![session(false, "", "wayland", true)],
            // Unrecognised type on a seat.
            vec![session(false, "seat0", "mir", true)],
            // Only a remote session.
            vec![session(true, "", "tty", true)],
        ];
        for sessions in cases {
            let reason = fallback(Ok("user@1000.service"), sessions.clone())
                .await
                .expect_err("no active local session refuses");
            assert_eq!(
                reason, "caller is in user@1000.service but user 1000 has no active local session",
                "{sessions:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_session_enumeration_refuses() {
        let result = user_manager_session_is_remote(
            1000,
            || async { Ok("user@1000.service".to_owned()) },
            |_| async { Err("logind ListSessions failed: timeout".to_owned()) },
        )
        .await;
        assert!(
            result
                .expect_err("enumeration failure refuses")
                .contains("ListSessions")
        );
    }

    #[test]
    fn the_refusals_name_distinct_rules() {
        let reasons = [
            UserManagerRefusal::NotInUserManager {
                uid: 1000,
                detail: "caller unit is \"sshd.service\"".to_owned(),
            }
            .to_string(),
            UserManagerRefusal::RootNotInSystemService {
                detail: "caller unit is \"init.scope\"".to_owned(),
            }
            .to_string(),
            UserManagerRefusal::UnitLookupFailed {
                uid: 1000,
                detail: "systemd GetUnitByPID(4242) failed: timeout".to_owned(),
            }
            .to_string(),
            UserManagerRefusal::NoActiveLocalSession { uid: 1000 }.to_string(),
        ];
        assert!(reasons[0].contains("not in user@1000.service"));
        assert!(reasons[1].contains("neither a user manager nor a system service"));
        assert!(reasons[2].contains("unit lookup failed"));
        assert!(!reasons[2].contains("not in user@1000.service"));
        assert!(reasons[3].contains("no active local session"));
        for (i, a) in reasons.iter().enumerate() {
            for (j, b) in reasons.iter().enumerate() {
                assert!(i == j || a != b, "{a:?} == {b:?}");
            }
        }
    }

    fn mock_handler_with_timeout(timeout_secs: u32) -> Handler<MockCamera, MockFaceEngine> {
        let config = Config::parse(&format!(
            r#"
[recognition]
timeout_secs = {timeout_secs}

[security]
require_ir = false
require_frame_variance = false
abort_if_ssh = false
abort_if_lid_closed = false

[encryption]
method = "none"

[audit]
enabled = false
"#
        ))
        .expect("test config");
        let limiter = crate::rate_limit::RateLimiter::new(
            config.security.rate_limit.max_attempts,
            config.security.rate_limit.window_secs,
        );
        Handler::new(
            config,
            MockFaceEngine::no_faces(),
            FaceStore::open_memory().expect("in-memory store"),
            limiter,
            CameraCaps::default(),
            Some(Box::new(|_| Ok(MockCamera::bright(64, 64, 8)))),
            None,
        )
        .expect("mock handler")
    }

    fn mock_service_with_reload(
        startup_config_mtime: Option<std::time::SystemTime>,
        rebuild: Option<HandlerRebuild<MockCamera, MockFaceEngine>>,
    ) -> FacelockService<MockCamera, MockFaceEngine> {
        FacelockService::new(
            mock_handler_with_timeout(1),
            startup_config_mtime,
            rebuild,
            Arc::new(|_| Box::new(NullNotifier) as Box<dyn Notifier>),
        )
    }

    fn mock_service() -> FacelockService<MockCamera, MockFaceEngine> {
        mock_service_with_reload(None, None)
    }

    fn mock_service_with_remote_gate() -> FacelockService<MockCamera, MockFaceEngine> {
        let mut handler = mock_handler_with_timeout(1);
        handler.config.security.abort_if_ssh = true;
        FacelockService::new(
            handler,
            None,
            None,
            Arc::new(|_| Box::new(NullNotifier) as Box<dyn Notifier>),
        )
    }

    async fn wait_until_set(flag: &AtomicBool) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while !flag.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("session check should start");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_provenance_is_bounded_without_holding_the_handler() {
        let service = Arc::new(mock_service_with_remote_gate());
        let started = Arc::new(AtomicBool::new(false));
        let check_started = Arc::clone(&started);
        let authenticating = Arc::clone(&service);

        let auth = tokio::spawn(async move {
            authenticating
                .authenticate_as_with_checks_timeout(
                    caller(1000, Some("alice")),
                    "alice",
                    CancelToken::new(),
                    Duration::from_millis(100),
                    false,
                    move || async move {
                        check_started.store(true, Ordering::SeqCst);
                        std::future::pending::<Result<bool, String>>().await
                    },
                    // The lid gate is off in this fixture, so this is
                    // dropped unrun; only the session check stalls.
                    || async { Ok(false) },
                )
                .await
        });

        wait_until_set(&started).await;
        tokio::time::timeout(
            Duration::from_millis(50),
            service.list_models_as(caller(0, Some("root")), "alice"),
        )
        .await
        .expect("stalled provenance must not retain the handler")
        .expect("a later root operation remains authorized");

        let denied = tokio::time::timeout(Duration::from_secs(1), auth)
            .await
            .expect("provenance deadline must bound the request")
            .expect("authentication task must not panic");
        assert!(matches!(
            denied,
            Err(fdo::Error::AccessDenied(message))
                if message == PROCESS_PROVENANCE_DENIED_MESSAGE
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_cancels_a_stalled_provenance_check_without_waiting_for_its_deadline() {
        let service = Arc::new(mock_service_with_remote_gate());
        let started = Arc::new(AtomicBool::new(false));
        let check_started = Arc::clone(&started);
        let authenticating = Arc::clone(&service);

        let auth = tokio::spawn(async move {
            authenticating
                .authenticate_as_with_checks_timeout(
                    caller(1000, Some("alice")),
                    "alice",
                    CancelToken::new(),
                    Duration::from_secs(5),
                    false,
                    move || async move {
                        check_started.store(true, Ordering::SeqCst);
                        std::future::pending::<Result<bool, String>>().await
                    },
                    // The lid gate is off in this fixture, so this is
                    // dropped unrun; only the session check stalls.
                    || async { Ok(false) },
                )
                .await
        });

        wait_until_set(&started).await;
        tokio::time::timeout(
            Duration::from_millis(100),
            service.shutdown_as(caller(0, Some("root"))),
        )
        .await
        .expect("shutdown must not wait for stalled provenance")
        .expect("root shutdown remains authorized");

        let denied = tokio::time::timeout(Duration::from_millis(250), auth)
            .await
            .expect("shutdown must drop the stalled check before its deadline")
            .expect("authentication task must not panic");
        assert!(matches!(
            denied,
            Err(fdo::Error::AccessDenied(message))
                if message == PROCESS_PROVENANCE_DENIED_MESSAGE
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caller_cancellation_drops_a_stalled_provenance_check_before_its_deadline() {
        let service = Arc::new(mock_service_with_remote_gate());
        let started = Arc::new(AtomicBool::new(false));
        let check_started = Arc::clone(&started);
        let cancel = CancelToken::new();
        let request_cancel = cancel.clone();
        let authenticating = Arc::clone(&service);

        let auth = tokio::spawn(async move {
            authenticating
                .authenticate_as_with_checks_timeout(
                    caller(1000, Some("alice")),
                    "alice",
                    request_cancel,
                    Duration::from_secs(5),
                    false,
                    move || async move {
                        check_started.store(true, Ordering::SeqCst);
                        std::future::pending::<Result<bool, String>>().await
                    },
                    // The lid gate is off in this fixture, so this is
                    // dropped unrun; only the session check stalls.
                    || async { Ok(false) },
                )
                .await
        });

        wait_until_set(&started).await;
        cancel.cancel();

        let denied = tokio::time::timeout(Duration::from_millis(250), auth)
            .await
            .expect("caller cancellation must drop the stalled check")
            .expect("authentication task must not panic");
        assert!(matches!(
            denied,
            Err(fdo::Error::AccessDenied(message))
                if message == PROCESS_PROVENANCE_DENIED_MESSAGE
        ));
    }

    #[tokio::test]
    async fn denied_authenticate_does_not_refresh_daemon_activity() {
        let service = mock_service();
        service.last_activity.store(u64::MAX, Ordering::Relaxed);

        let denied = service
            .authenticate_as(caller(1000, Some("alice")), "bob", CancelToken::new())
            .await;

        assert!(matches!(denied, Err(fdo::Error::AccessDenied(_))));
        assert_eq!(
            service.last_activity.load(Ordering::Relaxed),
            u64::MAX,
            "a rejected caller must not keep the daemon alive"
        );
    }

    #[tokio::test]
    async fn denied_root_only_calls_do_not_refresh_daemon_activity() {
        let service = mock_service();

        service.last_activity.store(u64::MAX, Ordering::Relaxed);
        let denied_enroll = service
            .enroll_as(
                caller(1000, Some("alice")),
                "alice",
                "front",
                CancelToken::new(),
            )
            .await;
        assert!(matches!(denied_enroll, Err(fdo::Error::AccessDenied(_))));
        assert_eq!(service.last_activity.load(Ordering::Relaxed), u64::MAX);

        let denied_ping = service.ping_as(caller(1000, Some("alice"))).await;
        assert!(matches!(denied_ping, Err(fdo::Error::AccessDenied(_))));
        assert_eq!(
            service.last_activity.load(Ordering::Relaxed),
            u64::MAX,
            "authorization must precede activity mutation on every method"
        );
    }

    #[test]
    fn failed_reload_mtime_is_cached_until_the_file_changes_again() {
        let rebuilds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rebuild_count = Arc::clone(&rebuilds);
        let service = mock_service_with_reload(
            Some(std::time::SystemTime::UNIX_EPOCH),
            Some(Box::new(move || {
                rebuild_count.fetch_add(1, Ordering::SeqCst);
                Err("invalid replacement config".to_string())
            })),
        );
        let changed = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1);

        service.maybe_reload_handler_at(Some(changed));
        service.maybe_reload_handler_at(Some(changed));
        assert_eq!(
            rebuilds.load(Ordering::SeqCst),
            1,
            "one broken mtime must trigger at most one rebuild"
        );

        service.maybe_reload_handler_at(Some(changed + Duration::from_secs(1)));
        assert_eq!(
            rebuilds.load(Ordering::SeqCst),
            2,
            "a later mtime must permit one fresh rebuild attempt"
        );
    }

    #[test]
    fn an_older_slow_rebuild_cannot_overwrite_a_newer_installed_handler() {
        let t1_started = Arc::new(std::sync::Barrier::new(2));
        let release_t1 = Arc::new(std::sync::Barrier::new(2));
        let rebuilds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let service = Arc::new(mock_service_with_reload(
            Some(std::time::SystemTime::UNIX_EPOCH),
            Some(Box::new({
                let t1_started = Arc::clone(&t1_started);
                let release_t1 = Arc::clone(&release_t1);
                let rebuilds = Arc::clone(&rebuilds);
                move || match rebuilds.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        t1_started.wait();
                        release_t1.wait();
                        Ok(mock_handler_with_timeout(11))
                    }
                    1 => Ok(mock_handler_with_timeout(22)),
                    call => Err(format!("unexpected rebuild call {call}")),
                }
            })),
        ));
        let t1_mtime = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let t2_mtime = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(2);

        let slow_t1 = {
            let service = Arc::clone(&service);
            std::thread::spawn(move || service.maybe_reload_handler_at(Some(t1_mtime)))
        };
        t1_started.wait();

        service.maybe_reload_handler_at(Some(t2_mtime));
        assert_eq!(
            service
                .handler
                .lock()
                .expect("handler after t2")
                .config
                .recognition
                .timeout_secs,
            22,
            "the newer handler must install while t1 is still rebuilding"
        );

        release_t1.wait();
        slow_t1.join().expect("t1 rebuild thread");
        assert_eq!(
            service
                .handler
                .lock()
                .expect("handler after both rebuilds")
                .config
                .recognition
                .timeout_secs,
            22,
            "a completed stale rebuild must not replace the newer handler"
        );
    }

    #[test]
    fn ingress_allows_an_ordinary_burst_then_refills_monotonically() {
        let limiter = IngressLimiter::default();
        let started = Instant::now();

        for request in 0..INGRESS_BURST {
            assert!(
                limiter.check_and_charge_at(1000, started),
                "ordinary request {request} must fit in the burst"
            );
        }
        assert!(!limiter.check_and_charge_at(1000, started));
        assert!(limiter.check_and_charge_at(1000, started + INGRESS_REFILL));
        assert!(!limiter.check_and_charge_at(1000, started + INGRESS_REFILL));
    }

    #[test]
    fn ingress_bucket_storage_is_bounded_and_stale_entries_are_pruned() {
        let limiter = IngressLimiter::default();
        let started = Instant::now();

        for uid in 1..=(MAX_INGRESS_BUCKETS as u32 + 100) {
            assert!(limiter.check_and_charge_at(uid, started));
        }
        assert!(
            limiter.bucket_count() <= MAX_INGRESS_BUCKETS,
            "many local UIDs must not grow the daemon's memory without bound"
        );

        assert!(limiter.check_and_charge_at(50_000, started + INGRESS_BUCKET_TTL));
        assert_eq!(
            limiter.bucket_count(),
            1,
            "fully stale per-UID state must be discarded"
        );
    }

    #[test]
    fn poisoned_ingress_state_rejects_every_future_check_without_mutation() {
        let limiter = IngressLimiter::default();
        let started = Instant::now();
        assert!(limiter.check_and_charge_at(1000, started));

        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _state = limiter.state.lock().expect("unpoisoned ingress state");
            panic!("poison ingress state deliberately");
        }));
        assert!(poisoned.is_err());

        let before = {
            let state = limiter.state.lock().unwrap_err().into_inner();
            let bucket = state.buckets.get(&1000).expect("existing bucket");
            (state.buckets.len(), bucket.tokens, bucket.last_seen)
        };

        assert!(!limiter.check_and_charge_at(1000, started + INGRESS_REFILL));
        assert!(!limiter.check_and_charge_at(2000, started + INGRESS_REFILL));

        let after = {
            let state = limiter.state.lock().unwrap_err().into_inner();
            let bucket = state.buckets.get(&1000).expect("existing bucket");
            (state.buckets.len(), bucket.tokens, bucket.last_seen)
        };
        assert_eq!(
            after, before,
            "poisoned ingress state must remain untouched"
        );
    }

    #[tokio::test]
    async fn no_model_requests_are_charged_before_shared_authentication_work() {
        let service = mock_service();

        for request in 0..INGRESS_BURST {
            let reply = service
                .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
                .await
                .expect("an allowed no-model request is an in-band response");
            assert_eq!(reply.model_id, -1, "no-model request {request}: {reply:?}");
        }

        service.last_activity.store(u64::MAX, Ordering::Relaxed);
        let limited = service
            .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
            .await
            .expect("ingress saturation is an in-band rejection");
        assert_eq!(limited.model_id, -2);
        assert_eq!(limited.label, "rate limited");
        assert_eq!(
            service.last_activity.load(Ordering::Relaxed),
            u64::MAX,
            "saturation must reject before activity/reload/preflight/audit/capture"
        );
    }

    #[tokio::test]
    async fn no_model_preflight_rejects_without_claiming_the_capture_slot() {
        let service = mock_service();

        let reply = service
            .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
            .await
            .expect("no-model preflight is an in-band response");

        assert_eq!(reply.model_id, -1);
        assert_eq!(
            service.capture_slot.acquisition_count(),
            0,
            "camera-independent preflight must reject before capture admission"
        );
    }

    #[tokio::test]
    async fn root_and_denied_calls_do_not_consume_non_root_ingress_budget() {
        let service = mock_service();

        for _ in 0..=INGRESS_BURST {
            let root_reply = service
                .authenticate_as(caller(0, Some("root")), "alice", CancelToken::new())
                .await
                .expect("trusted root is exempt");
            assert_eq!(root_reply.model_id, -1);

            let denied = service
                .authenticate_as(caller(1000, Some("alice")), "bob", CancelToken::new())
                .await;
            assert!(matches!(denied, Err(fdo::Error::AccessDenied(_))));
        }

        let own = service
            .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
            .await
            .expect("denied calls must not spend alice's ingress budget");
        assert_eq!(own.model_id, -1);
    }

    #[tokio::test]
    async fn busy_rejections_spend_non_root_ingress_budget() {
        let service = Arc::new(mock_service());
        {
            let handler = service.handler.lock().expect("mock handler lock");
            handler
                .store
                .add_model(
                    "alice",
                    "front",
                    &fixtures::known_embedding(1),
                    "test-embedder",
                )
                .expect("enrolled test model");
        }

        let root_cancel = CancelToken::new();
        let root_request = {
            let service = Arc::clone(&service);
            let cancel = root_cancel.clone();
            tokio::spawn(async move {
                service
                    .authenticate_as(caller(0, Some("root")), "alice", cancel)
                    .await
            })
        };
        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while !service.capture_slot.is_busy() && Instant::now() < wait_deadline {
            tokio::task::yield_now().await;
        }
        assert!(service.capture_slot.is_busy(), "root capture did not start");

        for request in 0..INGRESS_BURST {
            let busy = service
                .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
                .await;
            assert!(
                matches!(busy, Err(fdo::Error::Failed(ref message)) if message.contains("daemon busy")),
                "busy rejection {request} was not preserved: {busy:?}"
            );
        }
        let limited = service
            .authenticate_as(caller(1000, Some("alice")), "alice", CancelToken::new())
            .await
            .expect("saturated ingress rejects in band");
        assert_eq!(limited.model_id, -2);
        assert_eq!(limited.label, "rate limited");

        root_cancel.cancel();
        root_request
            .await
            .expect("root task joined")
            .expect("root request returned in band");
    }

    #[test]
    fn bus_name_constants() {
        assert_eq!(BUS_NAME, "org.facelock.Daemon");
        assert_eq!(OBJECT_PATH, "/org/facelock/Daemon");
    }

    /// The one part of the lid gate that a mocked answer cannot check: that
    /// the four logind constants name something real and that `LidClosed`
    /// really is a boolean. Every other lid test injects the answer, so a
    /// typo in a constant or a wrong property type would reach production
    /// as `lid state unavailable` on every authentication.
    ///
    /// Ignored because it needs a live system bus with logind on it; CI's
    /// containers have neither. Run it on any machine that has them, laptop
    /// or desktop, with:
    ///
    /// ```text
    /// cargo test -p facelock-daemon --lib logind_lid -- --ignored --nocapture
    /// ```
    ///
    /// A desktop answers `false`, which is the same reading the procfs
    /// resolver gives when it finds no lid device. Only the `true` case
    /// needs a lid to shut.
    #[tokio::test]
    #[ignore = "needs a live system bus with logind"]
    async fn the_logind_lid_property_reads_on_a_real_bus() {
        let connection = zbus::Connection::system()
            .await
            .expect("connect to the system bus");
        let closed = logind_lid_is_closed(&connection)
            .await
            .expect("read LidClosed from logind");
        eprintln!("logind LidClosed = {closed}");
    }

    /// The one line that connects the logind resolver to the wire lives in
    /// the `#[interface]` block, which is implemented only for the
    /// production `Camera`/`FaceEngine` handler — no test can drive it, and
    /// every lid test injects its answer instead. Swap that argument for a
    /// constant and the whole suite stays green while `abort_if_lid_closed`
    /// loses its only real lid source, exactly as in issue #385. Parsing the
    /// source is how the repo pins structural facts a type cannot (same
    /// idiom as [`interface_methods_and_the_authz_matrix_are_the_same_set`]).
    #[test]
    fn the_wire_authenticate_passes_the_logind_lid_reader_to_the_gate() {
        let source = include_str!("server.rs");
        // Split needles so this test's own text is not what it finds.
        let header = concat!("async fn ", "authenticate_request(");
        assert_eq!(
            source.matches(header).count(),
            1,
            "the wire `authenticate` signature must be locatable exactly once"
        );
        let body = source
            .split_once(header)
            .map(|(_, after)| after)
            .and_then(|after| after.split_once("\n    /// "))
            .map(|(body, _)| body)
            .expect("the wire `authenticate` body, up to the next method's doc comment");
        assert!(
            body.contains(concat!("logind_lid", "_is_closed")),
            "wire Authenticate must hand the gate the logind lid reader, not a constant"
        );
        assert!(
            body.contains(concat!("authenticate_as", "_with_checks")),
            "wire Authenticate must go through the entry point that takes both checks"
        );
    }

    /// `run_authentication` keys the lid lookup on `Method::Authenticate`.
    /// A second method carrying `AuthIntent::Authenticate` would fall
    /// through to `intent.pre_check_context()`, whose `LidSource` is the
    /// in-process resolver the daemon's namespace cannot read: a real
    /// authentication with an inert lid gate and no compile error.
    #[test]
    fn only_the_authenticate_method_carries_the_real_authentication_intent() {
        let real: Vec<Method> = Method::ALL
            .iter()
            .copied()
            .filter(|method| matches!(intent_for_test(*method), Some(AuthIntent::Authenticate)))
            .collect();
        assert_eq!(
            real,
            vec![Method::Authenticate, Method::AuthenticateSilent],
            "a new Authenticate-intent method must also be given the lid lookup in run_authentication"
        );
    }

    /// The (method, intent) pairs `FacelockService` actually passes to
    /// `run_authentication`. Kept beside the assertion above so adding a
    /// third authentication entry point forces a decision here.
    fn intent_for_test(method: Method) -> Option<AuthIntent> {
        match method {
            Method::Authenticate | Method::AuthenticateSilent => Some(AuthIntent::Authenticate),
            Method::TestAuthenticate => Some(AuthIntent::Test),
            _ => None,
        }
    }

    /// The logind address is the whole contract with the lid, the way
    /// `/proc/acpi/button/lid` is for the in-process resolver: a typo here
    /// silently disables `abort_if_lid_closed` on every machine and nothing
    /// else notices — which is how issue #385 stayed invisible. Pinned as
    /// literals, not derived from the constants they check.
    #[test]
    fn the_daemon_reads_the_lid_from_logind_manager_lidclosed() {
        assert_eq!(LOGIND_SERVICE, "org.freedesktop.login1");
        assert_eq!(LOGIND_MANAGER_PATH, "/org/freedesktop/login1");
        assert_eq!(LOGIND_MANAGER_INTERFACE, "org.freedesktop.login1.Manager");
        assert_eq!(LOGIND_LID_PROPERTY, "LidClosed");
    }

    #[test]
    fn recoverable_auth_errors_are_encoded_in_band() {
        // Recoverable errors (rate limited, IR required, camera/storage
        // failures) must travel in the AuthResult wire format with
        // model_id == -2, not as D-Bus errors: a D-Bus error would make the
        // PAM client fall back to a fresh root oneshot attempt, silently
        // bypassing daemon-side state such as rate limiting.
        let result = recoverable_auth_error("rate limited".to_string());
        assert!(!result.matched);
        assert_eq!(result.model_id, -2);
        assert_eq!(result.label, "rate limited");
        assert_eq!(result.similarity, 0.0);
    }

    use facelock_test_support::RecordingNotifier;

    fn match_result(matched: bool) -> MatchResult {
        MatchResult {
            matched,
            model_id: matched.then_some(1),
            label: matched.then(|| "front".to_string()),
            similarity: 0.42,
            face_detected: true,
            failure_reason: None,
        }
    }

    fn desktop_config() -> NotificationConfig {
        NotificationConfig {
            mode: NotificationMode::Both,
            notify_prompt: true.into(),
            notify_on_success: true.into(),
            notify_on_failure: true.into(),
        }
    }

    #[test]
    fn auth_outcome_policies_gate_each_event_under_both_pam_flags() {
        use facelock_core::config::NotificationPolicy::{Off, On, System};
        for success in [On, Off, System] {
            for failure in [On, Off, System] {
                for matched in [true, false] {
                    for silent in [true, false] {
                        let recorder = RecordingNotifier::new();
                        let mut config = desktop_config();
                        config.notify_on_success = success;
                        config.notify_on_failure = failure;
                        notify_auth_outcome(&config, &recorder, &match_result(matched), silent);
                        let policy = if matched { success } else { failure };
                        assert_eq!(
                            recorder.events().len(),
                            usize::from(policy == On || (policy == System && !silent))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn system_policy_suppresses_silent_success_and_failure_popups() {
        for matched in [true, false] {
            let recorder = RecordingNotifier::new();
            let mut config = desktop_config();
            config.notify_on_success = facelock_core::config::NotificationPolicy::System;
            config.notify_on_failure = facelock_core::config::NotificationPolicy::System;
            notify_auth_outcome(&config, &recorder, &match_result(matched), true);
            assert!(recorder.events().is_empty());
        }
    }

    /// D9: a failed auth emits a Failure notification through the injected
    /// notifier when the config enables desktop failure notifications.
    #[test]
    fn failed_auth_emits_failure_notification_when_enabled() {
        let recorder = RecordingNotifier::new();
        notify_auth_outcome(&desktop_config(), &recorder, &match_result(false), false);
        assert_eq!(
            recorder.events(),
            vec![NotifyEvent::Failure {
                reason: "no match".into()
            }]
        );
    }

    /// D9: under the default config (terminal-only mode, and
    /// notify_on_failure = false) the same failed auth emits nothing.
    #[test]
    fn failed_auth_emits_nothing_under_default_config() {
        let recorder = RecordingNotifier::new();
        notify_auth_outcome(
            &NotificationConfig::default(),
            &recorder,
            &match_result(false),
            false,
        );
        assert_eq!(recorder.events(), vec![]);
    }

    /// A successful auth carries the label and similarity into the event.
    #[test]
    fn successful_auth_emits_success_event_with_match_data() {
        let recorder = RecordingNotifier::new();
        notify_auth_outcome(&desktop_config(), &recorder, &match_result(true), false);
        assert_eq!(
            recorder.events(),
            vec![NotifyEvent::Success {
                label: Some("front".into()),
                similarity: 0.42
            }]
        );
    }

    // --- Authorization matrix (N13) ---
    //
    // Authenticate and AuthenticateSilent are user-scoped; everything else is
    // root-only. These tests iterate Method::ALL, which `declare_methods!`
    // generates from the same list as the variants — so a new method really
    // cannot be added without landing in the matrix.

    /// The wire method set and the authorization matrix must be the same
    /// set. `Method` is what [`authorize_method`] keys on, and zbus derives
    /// the wire name from the `#[interface]` function name — nothing in the
    /// type system ties the two together, so a method added to the interface
    /// without a `Method` variant would be a wire method the matrix tests
    /// above never see. Parsing the source AST is how the repo pins structural
    /// facts a type cannot (same idiom as the CLI's backend-seam pins); the
    /// live introspection XML is unavailable here because `#[interface]` is
    /// implemented only for the production `Camera`/`FaceEngine` handler.
    #[test]
    fn interface_methods_and_the_authz_matrix_are_the_same_set() {
        let on_wire = interface_method_names(include_str!("server.rs"));
        let in_matrix: std::collections::BTreeSet<String> =
            Method::ALL.iter().map(|m| snake_case(m.name())).collect();
        assert_eq!(
            on_wire.len(),
            Method::ALL.len(),
            "the parser must recover exactly one wire method for every Method variant"
        );
        assert_eq!(
            on_wire, in_matrix,
            "every #[interface] method needs a Method variant (and vice versa) — \
             the authorization matrix is keyed on that enum"
        );
    }

    #[test]
    fn ast_guard_catches_unauthorized_methods_after_column_zero_brace() {
        let source = r#"
#[interface(name = "org.facelock.Daemon")]
impl SyntheticService {
    async fn authorized() {
        if true {
}
    }

    pub async fn unauthorized() {}
    pub(crate) async fn crate_visible() {}
    pub fn synchronous_unauthorized() {}
}
"#;
        let on_wire = interface_method_names(source);
        let synthetic_matrix: std::collections::BTreeSet<String> = ["authorized", "crate_visible"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let unauthorized: Vec<&str> = on_wire
            .difference(&synthetic_matrix)
            .map(String::as_str)
            .collect();
        assert_eq!(
            on_wire,
            [
                "authorized",
                "crate_visible",
                "synchronous_unauthorized",
                "unauthorized",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            "all methods must be recovered regardless of sync, visibility, or brace layout"
        );
        assert_eq!(
            unauthorized,
            ["synchronous_unauthorized", "unauthorized"],
            "the guard must expose sync and async wire methods with no authorization row"
        );
    }

    #[test]
    #[should_panic(expected = "zbus properties are not covered by the method authorization matrix")]
    fn ast_guard_refuses_unclassified_zbus_properties() {
        let source = r#"
#[interface(name = "org.facelock.Daemon")]
impl SyntheticService {
    #[zbus(property(emits_changed_signal = "false"))]
    fn status(&self) -> bool {
        true
    }
}
"#;
        let _ = interface_method_names(source);
    }

    fn interface_method_names(source: &str) -> std::collections::BTreeSet<String> {
        let file = syn::parse_file(source).expect("server source must parse as Rust");
        let mut interfaces = file.items.iter().filter_map(|item| match item {
            syn::Item::Impl(item_impl)
                if item_impl
                    .attrs
                    .iter()
                    .any(|attr| attr.path().is_ident("interface")) =>
            {
                Some(item_impl)
            }
            _ => None,
        });
        let interface = interfaces.next().expect("the #[interface] impl");
        assert!(
            interfaces.next().is_none(),
            "expected exactly one #[interface] impl"
        );

        interface
            .items
            .iter()
            .filter_map(|item| match item {
                syn::ImplItem::Fn(method) if !has_zbus_flag(method, "signal") => {
                    assert!(
                        !has_zbus_flag(method, "property"),
                        "zbus properties are not covered by the method authorization matrix"
                    );
                    Some(method.sig.ident.to_string())
                }
                _ => None,
            })
            .collect()
    }

    fn has_zbus_flag(method: &syn::ImplItemFn, flag: &str) -> bool {
        method.attrs.iter().any(|attr| {
            if !attr.path().is_ident("zbus") {
                return false;
            }
            attr.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .expect("#[zbus(...)] metadata must parse")
            .iter()
            .any(|meta| meta.path().is_ident(flag))
        })
    }

    /// The wire name in the snake_case form zbus derives for the
    /// `#[interface]` function, which is what the AST parser above compares
    /// against.
    fn snake_case(name: &str) -> String {
        let mut out = String::with_capacity(name.len() + 3);
        for (i, ch) in name.char_indices() {
            if ch.is_ascii_uppercase() {
                if i > 0 {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        }
        out
    }

    #[test]
    fn authz_matrix_root_is_allowed_everywhere() {
        let root = caller(0, Some("root"));
        for method in Method::ALL.iter().copied() {
            assert!(
                authorize_method(&root, method, Some("alice")).is_ok(),
                "root must be allowed to call {method:?}"
            );
        }
    }

    #[test]
    fn authz_matrix_every_method_is_root_only_except_authenticate() {
        for method in Method::ALL.iter().copied() {
            let expected = if method.is_authentication() {
                Scope::UserScoped
            } else {
                Scope::Root
            };
            assert_eq!(method.scope(), expected, "{method:?}");
        }
    }

    #[test]
    fn authz_matrix_non_root_is_denied_every_root_scoped_method() {
        let alice = caller(1000, Some("alice"));
        for method in Method::ALL.iter().copied() {
            if method.is_authentication() {
                continue;
            }
            let err = authorize_method(&alice, method, Some("alice")).unwrap_err();
            assert!(
                matches!(err, fdo::Error::AccessDenied(_)),
                "{method:?} must deny a non-root caller, got: {err:?}"
            );
        }
    }

    #[test]
    fn oracle_and_metadata_methods_deny_non_root() {
        // The methods N13 retargeted, pinned by name: PreviewDetectFrame is
        // the continuous score feed (no pre_check, no rate limit); the rest
        // were group- or user-reachable metadata surfaces.
        let alice = caller(1000, Some("alice"));
        for method in [
            Method::PreviewDetectFrame,
            Method::ListModels,
            Method::ListDevices,
            Method::Ping,
            Method::ReleaseCamera,
        ] {
            let err = authorize_method(&alice, method, Some("alice")).unwrap_err();
            assert!(
                matches!(err, fdo::Error::AccessDenied(_)),
                "{method:?} must deny a non-root caller"
            );
        }
    }

    #[test]
    fn authenticate_allows_non_root_caller_for_themselves() {
        assert!(
            authorize_method(
                &caller(1000, Some("alice")),
                Method::Authenticate,
                Some("alice")
            )
            .is_ok()
        );
    }

    #[test]
    fn authenticate_denies_non_root_caller_for_another_user() {
        let err = authorize_method(
            &caller(1000, Some("alice")),
            Method::Authenticate,
            Some("bob"),
        )
        .unwrap_err();
        assert!(matches!(err, fdo::Error::AccessDenied(_)));
    }

    #[test]
    fn authenticate_fails_closed_for_unresolvable_caller_username() {
        // A non-root caller whose UID cannot be resolved to a username can
        // never match the target user.
        assert!(
            authorize_method(&caller(1000, None), Method::Authenticate, Some("alice")).is_err()
        );
    }

    #[test]
    fn user_scoped_method_without_target_user_fails_closed() {
        assert!(authorize_method(&caller(0, Some("root")), Method::Authenticate, None).is_err());
        assert!(
            authorize_method(&caller(1000, Some("alice")), Method::Authenticate, None).is_err()
        );
    }

    #[test]
    fn capture_slot_grants_when_free() {
        let slot = Arc::new(CaptureSlot::default());
        assert!(slot.try_acquire("Authenticate").is_ok());
    }

    #[test]
    fn capture_slot_rejects_concurrent_capture_immediately() {
        let slot = Arc::new(CaptureSlot::default());
        let _guard = slot.try_acquire("Authenticate").expect("first acquire");
        let err = slot.try_acquire("Authenticate").unwrap_err();
        // Busy must surface as a plain daemon error so PAM degrades to
        // password (never a lockout), and the message must say "busy".
        match err {
            fdo::Error::Failed(msg) => assert!(msg.contains("busy"), "message: {msg}"),
            other => panic!("expected fdo::Error::Failed, got {other:?}"),
        }
    }

    #[test]
    fn capture_slot_frees_on_guard_drop() {
        let slot = Arc::new(CaptureSlot::default());
        let guard = slot.try_acquire("Authenticate").expect("first acquire");
        drop(guard);
        assert!(
            slot.try_acquire("Authenticate").is_ok(),
            "slot must be reusable after the previous capture finishes"
        );
    }

    #[test]
    fn preview_jpeg_stripped_when_frames_not_allowed() {
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        assert!(sanitize_preview_jpeg(jpeg, false).is_empty());
    }

    #[test]
    fn preview_jpeg_kept_when_frames_allowed() {
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        assert_eq!(sanitize_preview_jpeg(jpeg.clone(), true), jpeg);
    }

    // --- ADR 008 §5: caller departure ---

    /// The event that means "cancel": our caller's name lost its owner.
    #[test]
    fn an_empty_new_owner_for_the_watched_name_is_a_departure() {
        assert!(caller_departed(":1.42", ":1.42", None));
        assert!(caller_departed(":1.42", ":1.42", Some("")));
    }

    /// The one thing a per-request watch must never do: cancel somebody
    /// else's request. A `NameOwnerChanged` for any other name is ignored
    /// even if it reaches this stream.
    #[test]
    fn a_departure_of_another_name_cancels_nothing() {
        assert!(!caller_departed(":1.42", ":1.43", None));
        assert!(!caller_departed(":1.42", "org.freedesktop.login1", None));
    }

    /// A well-known name changing hands is not our caller leaving.
    #[test]
    fn a_handover_to_a_new_owner_is_not_a_departure() {
        assert!(!caller_departed(":1.42", ":1.42", Some(":1.99")));
    }

    /// End to end over the decision the watch task runs, with the token it
    /// would set: only the registered sender's departure cancels.
    #[test]
    fn only_the_registered_senders_departure_sets_the_token() {
        let cancel = CancelToken::new();
        for (name, new_owner) in [(":1.43", None), (":1.42", Some(":1.99"))] {
            if caller_departed(":1.42", name, new_owner) {
                cancel.cancel();
            }
        }
        assert!(!cancel.is_cancelled(), "an unrelated event cancelled us");

        if caller_departed(":1.42", ":1.42", None) {
            cancel.cancel();
        }
        assert!(cancel.is_cancelled());
    }

    /// Each caller's watch is subscribed against that caller's own token, so
    /// B leaving cannot end A's authentication. This is the shape of the
    /// glue, replayed: two requests, two tokens, one departure.
    #[test]
    fn one_callers_departure_never_cancels_anothers_request() {
        let alice = CancelToken::new();
        let bob = CancelToken::new();

        // Bob's watch fires. It holds only Bob's token.
        if caller_departed(":1.43", ":1.43", None) {
            bob.cancel();
        }

        assert!(bob.is_cancelled(), "Bob's own request must end");
        assert!(
            !alice.is_cancelled(),
            "Bob's departure reached Alice's in-flight authentication"
        );
    }

    // --- ADR 008 §5: the in-flight request slot ---

    /// Nothing running, nothing to stop. `ReleaseCamera` on an idle daemon
    /// must not leave a set flag lying around for the next request to find.
    #[test]
    fn cancelling_an_empty_slot_is_a_no_op() {
        let current = CurrentRequest::default();
        current.cancel();
        let next = CancelToken::new();
        let _guard = current.install(next.clone());
        assert!(
            !next.is_cancelled(),
            "a cancel with nothing in flight reached the next request"
        );
    }

    /// What suspend, `ReleaseCamera` and shutdown do: reach exactly the
    /// request that is running.
    #[test]
    fn cancel_reaches_the_installed_request() {
        let current = CurrentRequest::default();
        let in_flight = CancelToken::new();
        let _guard = current.install(in_flight.clone());
        current.cancel();
        assert!(in_flight.is_cancelled());
    }

    /// A request may pass camera-independent preflight without owning the
    /// capture slot yet. A suspend/release cancel in that window must be
    /// remembered so the delayed request cannot open the camera afterward.
    #[test]
    fn cancellation_during_preflight_prevents_delayed_capture_admission() {
        let current = CurrentRequest::default();
        let checkpoint = current.cancellation_epoch();
        current.cancel();

        let delayed = CancelToken::new();
        let admitted = current.install_unless_cancelled_since(delayed.clone(), checkpoint);

        assert!(admitted.is_none());
        assert!(
            delayed.is_cancelled(),
            "a delayed request must observe the cancel before camera acquire"
        );
    }

    /// The generation check. Requests overlap at the edges — one is still
    /// finishing while the next has claimed the capture slot — so the older
    /// guard's drop must not clear the newer entry, or the next cancellation
    /// would find the slot empty and stop nothing.
    #[test]
    fn a_finishing_request_never_clears_its_successors_slot() {
        let current = CurrentRequest::default();
        let first = CancelToken::new();
        let second = CancelToken::new();

        let first_guard = current.install(first.clone());
        let _second_guard = current.install(second.clone());
        drop(first_guard);

        current.cancel();
        assert!(
            second.is_cancelled(),
            "the request in flight was not reached"
        );
        assert!(
            !first.is_cancelled(),
            "a cancellation reached a request that had already finished"
        );
    }

    /// And the converse: once a request's guard has dropped with the slot
    /// still its own, the slot is empty — a stale token can never be
    /// cancelled in place of the next request's.
    #[test]
    fn a_finished_requests_token_is_not_left_in_the_slot() {
        let current = CurrentRequest::default();
        let finished = CancelToken::new();
        drop(current.install(finished.clone()));

        current.cancel();
        assert!(
            !finished.is_cancelled(),
            "a finished request stayed cancellable"
        );
    }

    #[test]
    fn retained_capability_mask_is_exactly_setuid_and_setgid() {
        // Cap bit numbers per <linux/capability.h>.
        const CAP_SETGID: u32 = 6;
        const CAP_SETUID: u32 = 7;
        const CAP_DAC_OVERRIDE: u32 = 1;
        const CAP_NET_RAW: u32 = 13;
        const CAP_SYS_ADMIN: u32 = 21;

        let mask = retained_capability_mask();

        // Exactly the two caps required for the runuser/su notification
        // privilege-drop are retained.
        assert_eq!(mask, (1 << CAP_SETUID) | (1 << CAP_SETGID));
        assert_eq!(mask, 0b1100_0000);

        // The two we want are present.
        assert_ne!(mask & (1 << CAP_SETUID), 0, "CAP_SETUID must be retained");
        assert_ne!(mask & (1 << CAP_SETGID), 0, "CAP_SETGID must be retained");

        // Dangerous caps are NOT retained.
        assert_eq!(
            mask & (1 << CAP_SYS_ADMIN),
            0,
            "CAP_SYS_ADMIN must be dropped"
        );
        assert_eq!(mask & (1 << CAP_NET_RAW), 0, "CAP_NET_RAW must be dropped");
        assert_eq!(
            mask & (1 << CAP_DAC_OVERRIDE),
            0,
            "CAP_DAC_OVERRIDE must be dropped"
        );

        // Exactly two bits set, and none in the high word (caps 32-63).
        assert_eq!(mask.count_ones(), 2);
    }

    // -----------------------------------------------------------------------
    // The capability drop is verified, not assumed (#137)
    // -----------------------------------------------------------------------

    /// Every set holding exactly the retained mask is the intended steady
    /// state: nothing extra, so nothing to refuse.
    #[test]
    fn a_clean_drop_leaves_nothing_beyond_the_retained_set() {
        let want = u64::from(retained_capability_mask());
        let held = HeldCapabilities {
            effective: want,
            permitted: want,
            inheritable: want,
        };
        assert_eq!(capabilities_beyond_retained(held), 0);
    }

    /// The deliberate asymmetry: holding *fewer* caps than the mask is not a
    /// violation. A daemon started under a narrower bounding set than the
    /// shipped unit grants (an operator edit, an unusual container) keeps less
    /// than the retained mask — that costs desktop notifications and nothing
    /// the security model promised, and must not stop it from serving.
    #[test]
    fn holding_fewer_caps_than_retained_is_not_a_violation() {
        // CAP_SETUID only: CAP_SETGID was never in the bounding set.
        let held = HeldCapabilities {
            effective: 1 << 7,
            permitted: 1 << 7,
            inheritable: 0,
        };
        assert_eq!(capabilities_beyond_retained(held), 0);
    }

    /// The realistic narrower shape, which is *not* a subset of the retained
    /// mask and so is not covered by the test above: an operator who wants no
    /// desktop notifications writes a drop-in with
    /// `CapabilityBoundingSet=CAP_CHOWN` and `AmbientCapabilities=`, and the
    /// daemon starts with `permitted == {CAP_CHOWN}` — narrower than the mask
    /// in one direction and wider in the other.
    ///
    /// Requesting the retained mask absolutely is `EPERM` here (the kernel
    /// requires the new permitted set to be a subset of the old), and `capset`
    /// rejects wholesale, so *nothing* would be dropped: CAP_CHOWN survives,
    /// the read-back calls it a violation, and `Restart=on-failure` flaps the
    /// daemon every `RestartSec` forever over a legitimate configuration.
    /// Intersecting first asks for nothing the process lacks.
    #[test]
    fn a_bounding_set_of_cap_chown_alone_narrows_to_nothing() {
        let permitted = 1u64 << CAP_CHOWN;

        // Pre-drop, this state *is* a violation — which is what makes the
        // wholesale-rejection failure mode fatal rather than merely untidy.
        let before = HeldCapabilities {
            effective: permitted,
            permitted,
            inheritable: 0,
        };
        assert_eq!(capabilities_beyond_retained(before), 1 << CAP_CHOWN);

        // The drop asks for nothing, so it cannot be refused, and clears
        // CAP_CHOWN on the way.
        let keep = capabilities_to_keep(permitted);
        assert_eq!(keep, 0, "must not request a capability the process lacks");

        let after = HeldCapabilities {
            effective: u64::from(keep),
            permitted: u64::from(keep),
            inheritable: u64::from(keep),
        };
        assert_eq!(capabilities_beyond_retained(after), 0);
    }

    /// `capset` requires the new permitted set to be a subset of the old one.
    /// The mask handed to it must satisfy that for *every* starting set, not
    /// just the shipped one — this is the property that keeps the drop from
    /// failing wholesale and dropping nothing.
    #[test]
    fn the_kept_mask_is_always_a_subset_of_what_is_already_permitted() {
        for permitted in [
            0,
            1 << CAP_CHOWN,
            u64::from(retained_capability_mask()),
            u64::from(retained_capability_mask()) | (1 << CAP_CHOWN), // the shipped unit
            1 << 7,                                                   // CAP_SETUID alone
            u64::MAX,                                                 // unconfined root
        ] {
            let keep = u64::from(capabilities_to_keep(permitted));
            assert_eq!(
                keep & !permitted,
                0,
                "kept {keep:#x} is not a subset of permitted {permitted:#x}"
            );
            assert_eq!(
                keep & !u64::from(retained_capability_mask()),
                0,
                "kept {keep:#x} reaches beyond the retained mask"
            );
            assert_eq!(
                keep & (1 << CAP_CHOWN),
                0,
                "CAP_CHOWN must never be kept, whatever the process started with"
            );
        }
    }

    /// The shipped configuration is unchanged by the intersection: bounding
    /// `CAP_SETUID CAP_SETGID CAP_CHOWN` with the first two ambient still keeps
    /// exactly the two the notification privilege-drop needs.
    #[test]
    fn the_shipped_unit_still_keeps_both_notification_caps() {
        let permitted = u64::from(retained_capability_mask()) | (1 << CAP_CHOWN);
        assert_eq!(capabilities_to_keep(permitted), retained_capability_mask());
    }

    /// **The load-bearing test.** CAP_CHOWN surviving in *any* of the three
    /// sets is the failure docs/security.md's "never held while authenticating
    /// anyone" claim is about. Checked per-set because they are not
    /// interchangeable: `permitted` is what `chown(2)` needs here, and
    /// `inheritable` is what an exec'd child could carry away.
    #[test]
    fn cap_chown_surviving_in_any_set_is_refused() {
        let want = u64::from(retained_capability_mask());
        let chown = 1u64 << CAP_CHOWN;
        for (label, held) in [
            (
                "effective",
                HeldCapabilities {
                    effective: want | chown,
                    permitted: want,
                    inheritable: want,
                },
            ),
            (
                "permitted",
                HeldCapabilities {
                    effective: want,
                    permitted: want | chown,
                    inheritable: want,
                },
            ),
            (
                "inheritable",
                HeldCapabilities {
                    effective: want,
                    permitted: want,
                    inheritable: want | chown,
                },
            ),
        ] {
            assert_eq!(
                capabilities_beyond_retained(held),
                chown,
                "CAP_CHOWN left in the {label} set was not detected"
            );
        }
    }

    /// A failed drop leaves *everything* — the case the old
    /// `warn!("failed to drop capabilities (continuing)")` waved through. Full
    /// root under the shipped bounding set is CAP_SETUID + CAP_SETGID +
    /// CAP_CHOWN, so the extra is exactly the capability the unit added.
    #[test]
    fn a_drop_that_did_not_happen_is_refused() {
        let bounding = u64::from(retained_capability_mask()) | (1 << CAP_CHOWN);
        let held = HeldCapabilities {
            effective: bounding,
            permitted: bounding,
            inheritable: bounding,
        };
        assert_eq!(capabilities_beyond_retained(held), 1 << CAP_CHOWN);
    }

    /// Capabilities above 31 live in the second `capget` word. Reading only
    /// the low word would silently ignore half the capability space.
    #[test]
    fn capabilities_in_the_high_word_are_not_missed() {
        // CAP_CHECKPOINT_RESTORE = 40.
        let high = 1u64 << 40;
        let held = HeldCapabilities {
            effective: 0,
            permitted: high,
            inheritable: 0,
        };
        assert_eq!(capabilities_beyond_retained(held), high);
    }

    /// The refusal has to be readable in a journal at 3am: a hex mask
    /// `capsh --decode=` accepts, and CAP_CHOWN spelled out because that is
    /// the capability the docs make a promise about.
    #[test]
    fn the_refusal_names_cap_chown() {
        let described = describe_capability_mask(1 << CAP_CHOWN);
        assert!(described.contains("CAP_CHOWN"), "got {described}");
        assert!(described.contains("0x"), "got {described}");
        assert!(
            !describe_capability_mask(1 << 21).contains("CAP_CHOWN"),
            "CAP_SYS_ADMIN must not be reported as CAP_CHOWN"
        );
    }

    /// Smoke test for the `capget` wiring itself — the struct layout and the
    /// two-word V3 read are the parts a unit test on masks cannot cover. Runs
    /// unprivileged: every process can read its own capability sets, and the
    /// kernel guarantees effective is a subset of permitted whatever they are.
    #[test]
    fn this_process_can_read_back_its_own_capabilities() {
        let held = read_capabilities().expect("capget on self must succeed");
        assert_eq!(
            held.effective & !held.permitted,
            0,
            "effective must be a subset of permitted; got {held:?}"
        );
    }

    /// This thread's `NoNewPrivs` bit, straight from `/proc`. `None` when
    /// `/proc` is not mounted or the field is absent.
    ///
    /// `/proc/thread-self` is the calling *thread*, not the process — which is
    /// the whole point of the test below, and the same distinction that makes
    /// `/proc/<pid>/status` (the main thread) the wrong thing to assert on a
    /// running daemon.
    fn no_new_privs() -> Option<bool> {
        let status = std::fs::read_to_string("/proc/thread-self/status").ok()?;
        let value = status.lines().find_map(|l| l.strip_prefix("NoNewPrivs:"))?;
        Some(value.trim() == "1")
    }

    fn set_no_new_privs() -> std::io::Result<()> {
        // SAFETY: PR_SET_NO_NEW_PRIVS takes no pointer arguments, and setting
        // it is unprivileged and always permitted.
        let ret = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        if ret != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// **The regression pin for the ordering.** Narrowing a process is a
    /// per-thread operation inherited only forwards, so *when* it happens
    /// decides *which* threads it reaches. This runs both orders against a
    /// real `tokio` multi-threaded runtime and shows the difference.
    ///
    /// Demonstrated with `PR_SET_NO_NEW_PRIVS` rather than `capset` because
    /// the two travel by the same mechanism — a `task_struct` field copied at
    /// `clone(2)` and never broadcast to siblings — and this is the half an
    /// unprivileged test can actually set. `/proc/<tid>/status` reports it per
    /// thread, exactly as it reports `CapPrm`, which is what
    /// `test/pkg-validate.sh` walks across `/proc/<pid>/task/*` on the running
    /// daemon.
    ///
    /// The whole experiment runs on a thread this test spawns: the bit is
    /// irreversible, so it must land somewhere the test owns rather than on a
    /// harness thread.
    #[test]
    fn only_threads_created_after_the_narrowing_inherit_it() {
        std::thread::spawn(|| {
            if no_new_privs() != Some(false) {
                // No /proc, or something already set it for this process tree.
                // Nothing left to demonstrate either way.
                return;
            }

            let build = || {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("multi-threaded runtime")
            };
            let worker_bit = |rt: &tokio::runtime::Runtime| {
                rt.block_on(async { tokio::spawn(async { no_new_privs() }).await.unwrap() })
            };

            // A runtime built BEFORE the narrowing: the order this code used
            // to have, where the drop sat after the bus name was claimed.
            let early = build();
            // Force its workers into existence now, as production does long
            // before that old drop site (models loaded, bus connected).
            early.block_on(async { tokio::spawn(async {}).await.unwrap() });

            set_no_new_privs().expect("PR_SET_NO_NEW_PRIVS is unprivileged");
            assert_eq!(no_new_privs(), Some(true), "the calling thread narrows");

            // A runtime built AFTER it: the order `commands::daemon::run` now
            // guarantees by demanding a `CapabilitiesDropped`.
            let late = build();

            assert_eq!(
                worker_bit(&early),
                Some(false),
                "a worker that existed before the narrowing kept the wider credentials. \
                 This is the defect: narrowing once the runtime is up reaches none of the \
                 threads that serve Authenticate, and a per-thread read-back cannot see it."
            );
            assert_eq!(
                worker_bit(&late),
                Some(true),
                "a worker created after the narrowing must inherit it"
            );
        })
        .join()
        .expect("experiment thread");
    }
}
