//! Start Apple Devices' USB service (usbmuxd on 127.0.0.1:27015) when it is
//! not running. The Microsoft Store app starts it from a startup task; with
//! that task turned off (Task Manager > Startup apps) nothing listens until the
//! Apple Devices window is opened, although the app is installed.

use std::{os::windows::process::CommandExt, process::Command, sync::Mutex, time::{Duration, Instant}};

use anyhow::{Result, anyhow};

use crate::conn::USBMUXD_ADDR;

/// Installed, but its USB service did not come up.
pub const NOT_RUNNING: &str = "Apple Devices' USB service is not running";
/// What the setup error says when the Store app is missing.
const NOT_INSTALLED: &str = "Apple Devices is not installed";

/// Run the package's own launcher inside the package, as its startup task
/// would. Exit 3: no Apple Devices package for this user.
const SCRIPT: &str = "$p = Get-AppxPackage -Name AppleInc.AppleDevices | Select-Object -First 1; \
    if (-not $p) { exit 3 }; \
    $app = (Get-AppxPackageManifest $p).Package.Applications.Application | Select-Object -First 1 -ExpandProperty Id; \
    Invoke-CommandInDesktopPackage -PackageFamilyName $p.PackageFamilyName -AppId $app \
    -Command (Join-Path $p.InstallLocation 'AppleMobileDeviceLauncher.exe')";

/// Setup retries every second; do not spawn PowerShell that often.
const RETRY_AFTER: Duration = Duration::from_secs(30);
const PORT_WAIT: Duration = Duration::from_secs(10);

static LAST: Mutex<Option<(Instant, Result<(), String>)>> = Mutex::new(None);

/// Ok once Apple's service listens on 27015, starting Apple Devices' if
/// nothing does. Another program on the port is an error: Apple's could not
/// bind it anyway, and Lumipane will not talk to that program (see amds).
pub(crate) async fn ensure() -> Result<()> {
    match crate::amds::check_listener() {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!("{e}");
            return Err(anyhow!(e));
        }
    }
    let recent = LAST.lock().unwrap().as_ref()
        .filter(|(at, _)| at.elapsed() < RETRY_AFTER)
        .map(|(_, result)| result.clone());
    let result = match recent {
        Some(Err(previous)) => Err(previous),
        // Started moments ago and gone again: report it, retry later.
        Some(Ok(())) => Err(NOT_RUNNING.into()),
        None => {
            let result = start().await;
            *LAST.lock().unwrap() = Some((Instant::now(), result.clone()));
            result
        }
    };
    result.map_err(|cause| anyhow!("{cause} (nothing listens on {USBMUXD_ADDR})"))
}

async fn start() -> Result<(), String> {
    tracing::info!("nothing listens on {USBMUXD_ADDR}; starting Apple Devices' USB service");
    let launch = tokio::task::spawn_blocking(|| {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", SCRIPT])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .output()
    }).await.map_err(|e| format!("{NOT_RUNNING}: {e}"))?;
    match launch {
        Ok(out) if out.status.code() == Some(3) => {
            tracing::warn!("Apple Devices package not found");
            return Err(NOT_INSTALLED.into());
        }
        Ok(out) if !out.status.success() => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            tracing::warn!(status = ?out.status, %stderr, "Apple Devices launcher failed");
            return Err(format!("{NOT_RUNNING}: {}", first_line(&stderr)));
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!("cannot run PowerShell to start Apple Devices' USB service: {e}");
            return Err(format!("{NOT_RUNNING}: {e}"));
        }
    }
    let deadline = Instant::now() + PORT_WAIT;
    while Instant::now() < deadline {
        if crate::amds::check_listener().is_ok() {
            tracing::info!("Apple Devices' USB service started");
            // The service lists a plugged-in iPhone a moment after it listens.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tracing::warn!("Apple Devices' launcher ran, but nothing listens on {USBMUXD_ADDR}");
    Err(NOT_RUNNING.into())
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("launcher failed").chars().take(120).collect()
}
