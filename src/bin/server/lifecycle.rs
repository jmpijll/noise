use std::{
    fs::{File, OpenOptions, TryLockError},
    net::SocketAddr,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use noise_relay::{identity, product};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(100);

// Publish a fresh file with private permissions before giving the handle to
// the child. chmod alone would leave earlier readers able to see new links.
// On Windows a fresh file inherits the user's state-directory permissions.
fn private_log(dir: &Path) -> Result<File> {
    let path = dir.join("host.log");
    let mut fresh = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fresh
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        ensure!(fresh.as_file().metadata()?.permissions().mode() & 0o777 == 0o600);
    }
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "host.log must be a regular file");
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let mut previous = options.open(&path)?;
            ensure!(previous.metadata()?.is_file());
            std::io::copy(&mut previous, fresh.as_file_mut())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    fresh.as_file().sync_all()?;
    Ok(fresh.persist(path)?)
}

#[cfg(windows)]
fn detach_stdio() -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    // An app invoking this CLI may supply inheritable pipes. An inherited
    // copy in the long-lived host prevents that app from ever seeing EOF,
    // even though the host's own stdin/stdout/stderr are redirected.
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // Each handle is borrowed from this launcher's standard streams.
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(std::io::Error::last_os_error()).context("detach launcher streams");
            }
        }
    }
    Ok(())
}

async fn operation_lock(dir: &Path) -> Result<File> {
    // Serialize start/stop across launcher instances. The host itself retains
    // its separate host.lock for its entire lifetime, including database writes.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("launcher.lock"))?;
    let deadline = Instant::now() + WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => sleep(POLL).await,
            Err(error) => return Err(error).context("another host start/stop is underway"),
        }
    }
}

async fn command(dir: &Path, op: &str) -> Result<Value> {
    let response = product::local_admin(dir, json!({"op": op})).await?;
    ensure!(
        response["ok"] == true,
        "local operator rejected {op}: {}",
        response["error"]
    );
    Ok(response["result"].clone())
}

pub(super) async fn status(dir: &Path) -> Result<Value> {
    identity::fingerprint(&dir.join("client"))?;
    if product::host_running(dir)? {
        command(dir, "status").await
    } else {
        Ok(json!({"state":"stopped"}))
    }
}

pub(super) async fn start(dir: &Path, address: SocketAddr) -> Result<Value> {
    product::setup::prepare(dir)?;
    let dir = dir
        .canonicalize()
        .context("open the initialized host directory")?;
    identity::fingerprint(&dir.join("client"))?;
    let _lock = operation_lock(&dir).await?;
    let deadline = Instant::now() + WAIT;
    let mut child = None::<std::process::Child>;
    loop {
        if product::host_running(&dir)? {
            if let Ok(Ok(mut status)) =
                timeout(Duration::from_secs(1), command(&dir, "status")).await
            {
                status["started"] = json!(
                    child
                        .as_ref()
                        .is_some_and(|p| Some(u64::from(p.id())) == status["process_id"].as_u64())
                );
                return Ok(status);
            }
        } else if child.is_none() {
            let mut process = Command::new(std::env::current_exe()?);
            process
                .arg("host")
                .arg(&dir)
                .arg(address.to_string())
                .stdin(Stdio::null());
            match private_log(&dir) {
                Ok(log) => {
                    process.stdout(log.try_clone()?).stderr(log);
                }
                Err(_) => {
                    // In particular, never fall back to appending to an
                    // unverified log or inheriting a launcher's stdout.
                    process.stdout(Stdio::null()).stderr(Stdio::null());
                    eprintln!(
                        "Noise could not create a private host.log. For an unclaimed server, run noise-server bootstrap \"{}\" after startup to get the owner invite.",
                        dir.display()
                    );
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                detach_stdio()?;
                process.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                process.process_group(0);
            }
            child = Some(process.spawn().context("launch background Noise host")?);
        }
        if let Some(child) = &mut child
            && let Some(exit) = child.try_wait()?
            && !product::host_running(&dir)?
        {
            bail!(
                "host exited with {exit}; see {}",
                dir.join("host.log").display()
            );
        }
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for host readiness; check host-status and {}",
            dir.join("host.log").display()
        );
        sleep(POLL).await;
    }
}

pub(super) async fn stop(dir: &Path) -> Result<Value> {
    identity::fingerprint(&dir.join("client"))?;
    let _lock = operation_lock(dir).await?;
    if product::host_running(dir)? {
        command(dir, "stop").await?;
        let deadline = Instant::now() + WAIT;
        while product::host_running(dir)? {
            ensure!(
                Instant::now() < deadline,
                "host acknowledged stop but still holds its state directory"
            );
            sleep(POLL).await;
        }
    }
    Ok(json!({"state":"stopped"}))
}
