use std::time::Duration;

use anyhow::{Context, Result};
use facelock_core::Config;
use facelock_core::dbus_interface::{
    AuthResult, BUS_NAME, INTERFACE_NAME, OBJECT_PATH, PreviewFaceInfo,
};
use zbus::Proxy;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const ENROLL_MARGIN: Duration = Duration::from_secs(15);

async fn connect_proxy(timeout: Duration) -> Result<Proxy<'static>> {
    let conn = zbus::connection::Builder::system()
        .method_timeout(timeout)
        .build()
        .await
        .context("failed to connect to D-Bus system bus")?;
    Proxy::new_owned(conn, BUS_NAME, OBJECT_PATH, INTERFACE_NAME)
        .await
        .context("failed to create D-Bus proxy for org.facelock.Daemon")
}

pub fn ping() -> Result<String> {
    zbus::block_on(async {
        let proxy = connect_proxy(DEFAULT_TIMEOUT).await?;
        let reply: String = proxy.call("Ping", &()).await?;
        Ok(reply)
    })
}

pub fn is_daemon_reachable() -> bool {
    zbus::block_on(async {
        let Ok(conn) = zbus::Connection::system().await else {
            return false;
        };
        let Ok(dbus) = zbus::fdo::DBusProxy::new(&conn).await else {
            return false;
        };
        let Ok(name) = zbus::names::BusName::try_from(BUS_NAME) else {
            return false;
        };
        dbus.name_has_owner(name).await.unwrap_or(false)
    })
}

pub fn preview_detect_frame(user: &str) -> Result<(Vec<u8>, Vec<PreviewFaceInfo>)> {
    zbus::block_on(async {
        let proxy = connect_proxy(DEFAULT_TIMEOUT).await?;
        let reply: (Vec<u8>, Vec<PreviewFaceInfo>) =
            proxy.call("PreviewDetectFrame", &(user,)).await?;
        Ok(reply)
    })
}

pub fn release_camera() -> Result<()> {
    zbus::block_on(async {
        let proxy = connect_proxy(DEFAULT_TIMEOUT).await?;
        let _: () = proxy.call("ReleaseCamera", &()).await?;
        Ok(())
    })
}

pub fn enroll(user: &str, label: &str, config: &Config) -> Result<(u32, u32)> {
    let timeout = Duration::from_secs(config.enroll_timeout_secs() as u64) + ENROLL_MARGIN;
    zbus::block_on(async {
        let proxy = connect_proxy(timeout).await?;
        let reply: (u32, u32) = proxy.call("Enroll", &(user, label)).await?;
        Ok(reply)
    })
}

pub fn test_authenticate(user: &str, config: &Config) -> Result<AuthResult> {
    let timeout = Duration::from_secs(config.recognition.timeout_secs.max(5) as u64 + 10);
    zbus::block_on(async {
        let proxy = connect_proxy(timeout).await?;
        let reply: AuthResult = proxy.call("TestAuthenticate", &(user,)).await?;
        Ok(reply)
    })
}
