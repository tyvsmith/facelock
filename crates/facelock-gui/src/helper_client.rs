use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;

use facelock_core::gui_protocol::{HelperAction, HelperRequest, HelperResponse};

struct HelperProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl HelperProcess {
    fn spawn() -> Result<Self> {
        let helper_path = resolve_helper_path();
        let mut cmd = if helper_path.starts_with("/usr/") {
            let mut c = Command::new("pkexec");
            c.arg(&helper_path);
            c
        } else if Path::new("/usr/libexec/facelock-gui-helper").is_file() {
            let mut c = Command::new("pkexec");
            c.arg("/usr/libexec/facelock-gui-helper");
            c
        } else {
            // Development build fallback: invoke sibling helper via pkexec or sudo.
            let mut c = Command::new("pkexec");
            c.arg(&helper_path);
            c
        };

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("failed to launch pkexec facelock-gui-helper")?;

        let stdin = child.stdin.take().context("missing helper stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing helper stdout")?);
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout,
        })
    }

    fn call_raw(&mut self, id: u64, action: HelperAction) -> Result<serde_json::Value> {
        let req = HelperRequest { id, action };
        let stdin = self.stdin.as_mut().context("helper stdin closed")?;
        serde_json::to_writer(&mut *stdin, &req)?;
        writeln!(&mut *stdin)?;
        stdin.flush()?;

        let mut line = String::new();
        let bytes = self.stdout.read_line(&mut line)?;
        if bytes == 0 {
            let status = self
                .child
                .try_wait()
                .ok()
                .flatten()
                .map(|s| s.to_string())
                .unwrap_or_else(|| "closed".to_string());
            bail!("administrator session closed ({status})");
        }

        let resp: HelperResponse<serde_json::Value> =
            serde_json::from_str(line.trim()).context("invalid response from helper")?;
        if !resp.ok {
            bail!(
                "{}",
                resp.error
                    .unwrap_or_else(|| "unknown helper error".to_string())
            );
        }
        Ok(resp.result.unwrap_or(serde_json::Value::Null))
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        // Close stdin first so pkexec/helper sees EOF and exits cleanly, since
        // an unprivileged caller cannot signal a root-owned pkexec child directly.
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1200);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = self.child.kill();
                    let _ = self.child.try_wait();
                    return;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
    }
}

fn resolve_helper_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("facelock-gui-helper");
        if sibling.is_file() {
            return sibling;
        }
    }
    let installed = Path::new("/usr/libexec/facelock-gui-helper");
    if installed.is_file() {
        return installed.to_path_buf();
    }
    PathBuf::from("/usr/libexec/facelock-gui-helper")
}

#[derive(Clone)]
pub struct HelperClient {
    inner: Arc<Mutex<Option<HelperProcess>>>,
    next_id: Arc<AtomicU64>,
}

impl Default for HelperClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HelperClient {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.inner
            .lock()
            .map(|mut guard| {
                if let Some(proc_ref) = guard.as_mut() {
                    matches!(proc_ref.child.try_wait(), Ok(None))
                } else {
                    false
                }
            })
            .unwrap_or(false)
    }

    pub fn disconnect(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut proc_ref) = guard.take() {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let _ = proc_ref.call_raw(id, HelperAction::ReleaseCamera);
            }
        }
    }

    pub fn call_json(&self, action: HelperAction) -> Result<serde_json::Value> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("helper mutex poisoned"))?;

        // Drop dead helper if it exited.
        if let Some(proc_ref) = guard.as_mut()
            && !matches!(proc_ref.child.try_wait(), Ok(None))
        {
            *guard = None;
        }

        if guard.is_none() {
            let proc_new = HelperProcess::spawn()?;
            *guard = Some(proc_new);
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let proc_ref = guard
            .as_mut()
            .context("helper session was not established")?;

        match proc_ref.call_raw(id, action) {
            Ok(val) => Ok(val),
            Err(err) => {
                // If transport died, clear cached process so next call can re-auth cleanly.
                if !matches!(proc_ref.child.try_wait(), Ok(None)) {
                    *guard = None;
                }
                Err(err)
            }
        }
    }

    pub fn call<T: DeserializeOwned>(&self, action: HelperAction) -> Result<T> {
        let val = self.call_json(action)?;
        serde_json::from_value(val).context("failed to decode helper response payload")
    }
}
