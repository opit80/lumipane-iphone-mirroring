use super::{Finding, Level, Probe, native};
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

pub(super) static PROBES: &[Probe] = &[
    Probe {
        id: "versions",
        title: "Versions",
        check: versions,
    },
    Probe {
        id: "usb",
        title: "usbmuxd",
        check: usb,
    },
    Probe {
        id: "lockdown",
        title: "System pairing records",
        check: lockdown,
    },
    Probe {
        id: "pairing",
        title: "Lumipane pairing records",
        check: own_pairing,
    },
    Probe {
        id: "remote-pairing",
        title: "RemotePairing records",
        check: remote_pairing,
    },
    Probe {
        id: "avahi",
        title: "Avahi",
        check: avahi,
    },
    Probe {
        id: "firewall",
        title: "firewalld / mDNS",
        check: firewall,
    },
    Probe {
        id: "route",
        title: "Default route",
        check: route,
    },
    Probe {
        id: "ffmpeg",
        title: "FFmpeg library",
        check: native::ffmpeg,
    },
    Probe {
        id: "hevc",
        title: "HEVC decoder",
        check: native::hevc,
    },
    Probe { id: "cuda", title: "FFmpeg CUDA", check: native::cuda },
    Probe { id: "vaapi", title: "FFmpeg VAAPI", check: native::vaapi },
    Probe { id: "vulkan", title: "FFmpeg Vulkan", check: native::vulkan },
    Probe {
        id: "wgpu",
        title: "wgpu adapters",
        check: adapters,
    },
    Probe {
        id: "session",
        title: "Window session",
        check: session,
    },
    Probe {
        id: "x11",
        title: "X11",
        check: x11,
    },
    Probe {
        id: "audio",
        title: "CPAL audio",
        check: native::audio,
    },
    Probe {
        id: "portal",
        title: "Desktop portal",
        check: portal,
    },
];

fn command(program: &str, args: &[&str]) -> std::io::Result<Output> {
    // These commands only query state; never invoke a shell or request sudo.
    // They inherit the probe's process group and its parent's hard deadline.
    Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
}

fn output_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn versions() -> Result<Vec<Finding>> {
    let mut rows = vec![Finding::new(
        Level::Ok,
        "Lumipane",
        env!("CARGO_PKG_VERSION"),
        "None",
    )];
    match command("uname", &["-sr"]) {
        Ok(output) if output.status.success() => rows.push(Finding::new(
            Level::Ok,
            "Kernel",
            output_text(&output),
            "None",
        )),
        _ => rows.push(Finding::new(
            Level::Warning,
            "Kernel",
            "uname unavailable",
            "Install the system core utilities",
        )),
    }
    rows.push(match fs::read_to_string("/etc/os-release") {
        Ok(distro) => match pretty_name(&distro) {
            Some(name) => Finding::new(Level::Ok, "Distribution", name, "None"),
            None => Finding::new(
                Level::Warning,
                "Distribution",
                "PRETTY_NAME missing",
                "Check /etc/os-release",
            ),
        },
        Err(error) => Finding::new(
            Level::Warning,
            "Distribution",
            error.to_string(),
            "Check /etc/os-release permissions",
        ),
    });
    Ok(rows)
}

fn pretty_name(text: &str) -> Option<&str> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))?
        .trim();
    Some(
        value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value),
    )
}

fn abbreviated(udid: &str) -> String {
    let chars: Vec<_> = udid.chars().collect();
    if chars.len() <= 10 {
        return "<short identifier>".into();
    }
    format!(
        "{}…{}",
        chars[..6].iter().collect::<String>(),
        chars[chars.len() - 4..].iter().collect::<String>()
    )
}

fn usb() -> Result<Vec<Finding>> {
    let address = std::env::var("USBMUXD_SOCKET_ADDRESS")
        .unwrap_or_else(|_| device::conn::USBMUXD_ADDR.into());
    let mut rows = Vec::new();
    if let Some(path) = address.strip_prefix("UNIX:") {
        match fs::metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                rows.push(Finding::new(Level::Ok, "usbmuxd socket", &address, "None"))
            }
            Ok(_) => rows.push(Finding::new(
                Level::Error,
                "usbmuxd socket",
                "Endpoint is not a Unix socket",
                "Correct USBMUXD_SOCKET_ADDRESS",
            )),
            Err(error) => rows.push(Finding::new(
                Level::Error,
                "usbmuxd socket",
                error.to_string(),
                "Install/start usbmuxd or correct USBMUXD_SOCKET_ADDRESS",
            )),
        }
    }
    // zbus 5.19's public runtime bridge supplies the Tokio reactor needed by
    // device::conn, which already uses idevice's ListDevices client. No device
    // tunnel, pairing or Listen subscription is opened here.
    let result = zbus::block_on(device::conn::usb_devices());
    match result {
        Ok(devices) => {
            rows.push(Finding::new(Level::Ok, "usbmuxd connection / ListDevices", &address, "None"));
            let ids = devices.iter().map(|device| abbreviated(&device.udid)).collect::<Vec<_>>().join(", ");
            rows.push(Finding::new(if devices.is_empty() { Level::Warning } else { Level::Ok },
                "USB devices", format!("{} USB device(s){}", devices.len(), if ids.is_empty() { String::new() } else { format!(": {ids}") }),
                if devices.is_empty() { "Connect and unlock the iPhone, tap Trust if prompted" } else { "None" }));
        }
        Err(error) => rows.push(Finding::new(Level::Error, "usbmuxd ListDevices", format!("{error:#}"), "Check usbmuxd, socket permissions and USBMUXD_SOCKET_ADDRESS. Unlock/reconnect the phone")),
    }
    Ok(rows)
}

fn records(path: &Path, extension: &str, title: &str) -> Finding {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => {
            return Finding::new(
                if error.kind() == std::io::ErrorKind::NotFound {
                    Level::Warning
                } else {
                    Level::Error
                },
                title,
                format!("{}: {error}", path.display()),
                "Check directory permissions. Pair and trust the iPhone if no records exist. Do not delete existing records",
            );
        }
    };
    let mut readable = 0;
    let mut inaccessible = 0;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                inaccessible += 1;
                continue;
            }
        };
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != extension) {
            continue;
        }
        // Do not print filenames or record contents (certificates/private keys).
        if fs::metadata(&path).is_ok_and(|meta| meta.is_file()) && File::open(&path).is_ok() {
            readable += 1;
        } else {
            inaccessible += 1;
        }
    }
    Finding::new(
        if inaccessible > 0 {
            Level::Error
        } else if readable == 0 {
            Level::Warning
        } else {
            Level::Ok
        },
        title,
        format!(
            "{}: {readable} readable, {inaccessible} inaccessible .{extension} record(s)",
            path.display()
        ),
        if inaccessible > 0 {
            "Check access permissions without making private pairing records world-readable"
        } else if readable == 0 {
            "Pair and trust the iPhone if needed. Keep any existing records"
        } else {
            "None (readability only, trust validity requires the phone)"
        },
    )
}

fn lockdown() -> Result<Vec<Finding>> {
    Ok(vec![records(
        Path::new("/var/lib/lockdown"),
        "plist",
        "System pairing records",
    )])
}

fn readonly_data_dir() -> PathBuf {
    device::paths::data_dir_read_only()
}

fn own_pairing() -> Result<Vec<Finding>> {
    Ok(vec![records(
        &readonly_data_dir().join("pairing"),
        "plist",
        "Lumipane pairing records",
    )])
}

fn remote_pairing() -> Result<Vec<Finding>> {
    Ok(vec![records(
        &readonly_data_dir().join("wifi"),
        "rppairing",
        "RemotePairing records",
    )])
}

fn avahi() -> Result<Vec<Finding>> {
    let output = match command("systemctl", &["is-active", "avahi-daemon.service"]) {
        Ok(output) => output,
        Err(error) => {
            return Ok(vec![Finding::new(
                Level::Warning,
                "Avahi",
                format!("Status unavailable: {error}"),
                "Check your mDNS responder. Avahi is optional for Lumipane's built-in discovery",
            )]);
        }
    };
    let status = output_text(&output);
    let status = if status.is_empty() {
        format!(
            "Status unavailable (systemctl {}), daemon state unknown",
            output.status
        )
    } else {
        status
    };
    Ok(vec![Finding::new(
        if output.status.success() {
            Level::Ok
        } else {
            Level::Warning
        },
        "Avahi",
        format!(
            "{} (informational, Lumipane also has built-in mDNS)",
            status
        ),
        if output.status.success() {
            "None"
        } else {
            "Check mDNS discovery if Wi-Fi devices are missing"
        },
    )])
}

fn firewall() -> Result<Vec<Finding>> {
    let state = match command("firewall-cmd", &["--state"]) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(vec![Finding::new(
                Level::Warning,
                "firewalld / mDNS",
                "firewall-cmd not installed, skipped",
                "Check any other firewall for UDP 5353 if Wi-Fi discovery fails",
            )]);
        }
        result => result.context("firewall-cmd --state")?,
    };
    if !state.status.success() {
        return Ok(vec![Finding::new(
            Level::Warning,
            "firewalld / mDNS",
            format!(
                "firewalld not running or inaccessible ({}), skipped",
                state.status
            ),
            "Check other firewalls or firewalld access if Wi-Fi discovery fails",
        )]);
    }
    let zone =
        command("firewall-cmd", &["--get-default-zone"]).context("query default firewall zone")?;
    let query = command("firewall-cmd", &["--query-service=mdns"])
        .context("query mdns in default firewall zone")?;
    let (level, detail) = match query.status.code() {
        Some(0) => (Level::Ok, "mdns service (UDP 5353) allowed"),
        Some(1) => (
            Level::Warning,
            "mdns service not allowed (a direct UDP rule may still allow it)",
        ),
        _ => (
            Level::Error,
            "mdns query failed, cannot determine UDP 5353 access",
        ),
    };
    Ok(vec![Finding::new(
        level,
        "firewalld / mDNS",
        format!("active · default zone {}: {detail}", output_text(&zone)),
        if level == Level::Ok {
            "Confirm the active network interface uses this zone if discovery fails"
        } else {
            "Allow mDNS/UDP 5353 in the network interface's active zone if Wi-Fi discovery fails"
        },
    )])
}

fn default_v4_interface(text: &str) -> Option<&str> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 8 || fields[1] != "00000000" || fields[7] != "00000000" {
                return None;
            }
            let flags = u32::from_str_radix(fields[3], 16).ok()?;
            if flags & 1 == 0 || flags & 0x200 != 0 {
                return None;
            }
            Some((fields[6].parse::<u32>().ok()?, fields[0]))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, interface)| interface)
}

fn default_v6_interface(text: &str) -> Option<&str> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 10
                || fields[0] != "00000000000000000000000000000000"
                || fields[1] != "00"
            {
                return None;
            }
            let flags = u32::from_str_radix(fields[8], 16).ok()?;
            // Ignore reject routes (RTF_REJECT), including the unreachable lo route.
            if flags & 1 == 0 || flags & 0x200 != 0 {
                return None;
            }
            Some((u32::from_str_radix(fields[5], 16).ok()?, fields[9]))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, interface)| interface)
}

fn route() -> Result<Vec<Finding>> {
    let v4 = fs::read_to_string("/proc/net/route").unwrap_or_default();
    let v6 = fs::read_to_string("/proc/net/ipv6_route").unwrap_or_default();
    let interfaces = [
        default_v4_interface(&v4).map(|name| format!("IPv4: {name}")),
        default_v6_interface(&v6).map(|name| format!("IPv6: {name}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    Ok(vec![Finding::new(
        if interfaces.is_empty() {
            Level::Warning
        } else {
            Level::Ok
        },
        "Default route",
        if interfaces.is_empty() {
            "No active default route found in /proc".into()
        } else {
            interfaces.join(", ")
        },
        "For Wi-Fi discovery, use the same LAN as the unlocked iPhone. Policy routing/VPN routes may differ",
    )])
}

fn adapters() -> Result<Vec<Finding>> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    if adapters.is_empty() {
        return Ok(vec![Finding::new(
            Level::Error,
            "wgpu adapters",
            "No graphics adapters found",
            "Install a Vulkan driver and allow access to the GPU device nodes",
        )]);
    }
    let mut rows = Vec::new();
    let mut vulkan = false;
    for adapter in adapters {
        let info = adapter.get_info();
        vulkan |= info.backend == wgpu::Backend::Vulkan;
        rows.push(Finding::new(
            if info.device_type == wgpu::DeviceType::Cpu {
                Level::Warning
            } else {
                Level::Ok
            },
            "wgpu adapter",
            format!(
                "{:?}: {} · driver={} {} · type={:?}",
                info.backend, info.name, info.driver, info.driver_info, info.device_type
            ),
            if info.device_type == wgpu::DeviceType::Cpu {
                "Software adapter. Install/enable the hardware Vulkan driver for smooth playback"
            } else {
                "None (enumeration does not prove video decode or window presentation)"
            },
        ));
    }
    if !vulkan {
        rows.push(Finding::new(
            Level::Error,
            "Vulkan rendering",
            "No Vulkan adapter found",
            "Install the Vulkan loader and the driver for your GPU",
        ));
    }
    Ok(rows)
}

fn session() -> Result<Vec<Finding>> {
    let display = std::env::var("DISPLAY").unwrap_or_default();
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    Ok(vec![Finding::new(
        if display.is_empty() {
            Level::Error
        } else {
            Level::Ok
        },
        "Window session",
        format!(
            "DISPLAY={} · WAYLAND_DISPLAY={}",
            if display.is_empty() {
                "<unset>"
            } else {
                &display
            },
            if wayland.is_empty() {
                "<unset>"
            } else {
                &wayland
            }
        ),
        if display.is_empty() {
            "Run in an X11 desktop or enable XWayland in your Wayland session. Lumipane requires X11"
        } else {
            "None, Lumipane uses X11 even in a Wayland session"
        },
    )])
}

fn xft_dpi(resources: &str) -> Option<f64> {
    resources.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim() != "Xft.dpi" {
            return None;
        }
        value
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
    })
}

fn x11() -> Result<Vec<Finding>> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt},
    };
    // A dedicated connection avoids platform::x11's shared global state.
    let (conn, screen) = x11rb::connect(None).context("connect to DISPLAY")?;
    let setup = conn.setup();
    let is_xwayland = conn.query_extension(b"XWAYLAND")?.reply()?.present;
    let mut rows = vec![Finding::new(
        Level::Ok,
        "X server",
        format!(
            "{} · vendor={} · release={}",
            if is_xwayland {
                "XWayland (XWAYLAND extension)"
            } else {
                "X11 (XWayland not confirmed)"
            },
            String::from_utf8_lossy(&setup.vendor),
            setup.release_number
        ),
        "None",
    )];
    for (name, wire_name) in [
        ("SHM", "MIT-SHM"),
        ("Present", "Present"),
        ("XFixes", "XFIXES"),
        ("Shape", "SHAPE"),
        ("RandR", "RANDR"),
        ("Render", "RENDER"),
    ] {
        // A bad extension reply must not discard the other extension results.
        let result = conn
            .query_extension(wire_name.as_bytes())
            .map_err(anyhow::Error::from)
            .and_then(|cookie| cookie.reply().map_err(anyhow::Error::from));
        rows.push(match result {
            Ok(reply) => Finding::new(
                if reply.present {
                    Level::Ok
                } else {
                    Level::Warning
                },
                &format!("X11 {name}"),
                if reply.present {
                    "available"
                } else {
                    "unavailable"
                },
                if reply.present {
                    "None"
                } else {
                    "Enable this X server extension. Related desktop functionality may be limited"
                },
            ),
            Err(error) => Finding::new(
                Level::Warning,
                &format!("X11 {name}"),
                error.to_string(),
                "Check the X server extension configuration",
            ),
        });
    }
    let root = setup.roots[screen].root;
    let resources = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            262144,
        )
        .map_err(anyhow::Error::from)
        .and_then(|cookie| cookie.reply().map_err(anyhow::Error::from));
    rows.push(match resources {
        Ok(resources) => match xft_dpi(&String::from_utf8_lossy(&resources.value)) {
            Some(dpi) => Finding::new(
                Level::Ok,
                "Xft.dpi",
                format!("{dpi} DPI · scale {:.2}x", dpi / 96.0),
                "Check desktop scaling if pointer/window geometry looks wrong",
            ),
            None => Finding::new(
                Level::Warning,
                "Xft.dpi",
                "Not set or invalid. X11 default is commonly 96 DPI / 1x",
                "Check the desktop's Xft.dpi and fractional scaling settings",
            ),
        },
        Err(error) => Finding::new(
            Level::Warning,
            "Xft.dpi",
            error.to_string(),
            "Check X11 resource access and desktop scaling settings",
        ),
    });
    Ok(rows)
}

fn portal() -> Result<Vec<Finding>> {
    let connection = zbus::blocking::Connection::session().context("connect to session D-Bus")?;
    let bus = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )?;
    let owner: String = match bus.call("GetNameOwner", &("org.freedesktop.portal.Desktop",)) {
        Ok(owner) => owner,
        Err(error) => {
            return Ok(vec![Finding::new(
                Level::Warning,
                "Desktop portal",
                format!("No running org.freedesktop.portal.Desktop owner: {error}"),
                "Check xdg-desktop-portal and the desktop backend. No portal was activated by this check",
            )]);
        }
    };
    // Address the unique owner, so disappearance cannot auto-activate a daemon.
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        owner.as_str(),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.DBus.Introspectable",
    )?;
    let xml: String = proxy.call("Introspect", &())?;
    let has_filechooser = xml.contains("\"org.freedesktop.portal.FileChooser\"")
        || xml.contains("'org.freedesktop.portal.FileChooser'");
    Ok(vec![
        Finding::new(
            Level::Ok,
            "Desktop portal",
            "org.freedesktop.portal.Desktop has a running session-bus owner",
            "None",
        ),
        Finding::new(
            if has_filechooser {
                Level::Ok
            } else {
                Level::Warning
            },
            "Portal FileChooser",
            if has_filechooser {
                "interface available"
            } else {
                "interface missing"
            },
            if has_filechooser {
                "None (no dialog was opened)"
            } else {
                "Install/configure the portal backend for your desktop, e.g. xdg-desktop-portal-kde"
            },
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_distro_dpi_and_redacts_identifiers() {
        assert_eq!(
            pretty_name("ID=arch\nPRETTY_NAME=\"CachyOS Linux\"\n"),
            Some("CachyOS Linux")
        );
        assert_eq!(pretty_name("PRETTY_NAME='A distro'"), Some("A distro"));
        assert_eq!(xft_dpi("other: 1\nXft.dpi:\t168\n"), Some(168.0));
        assert_eq!(xft_dpi("Xft.dpi: NaN"), None);
        assert_eq!(xft_dpi("Xft.dpi: -1"), None);
        assert_eq!(abbreviated("00008140-0011223344556677"), "000081…6677");
        assert!(!abbreviated("private").contains("private"));
    }

    #[test]
    fn selects_active_default_route_by_metric() {
        let routes = "Iface Destination Gateway Flags RefCnt Use Metric Mask\neth0 00000000 0100000A 0003 0 0 600 00000000\nwlan0 00000000 0100000A 0003 0 0 100 00000000\ndown0 00000000 0100000A 0002 0 0 0 00000000\nother 00000000 00000000 0001 0 0 0 000000FF\n";
        assert_eq!(default_v4_interface(routes), Some("wlan0"));
        assert_eq!(default_v4_interface("bad input"), None);
        let routes = "00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000000 00000000 00200200 lo\n00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000064 00000000 00000000 00000003 wlan0";
        assert_eq!(default_v6_interface(routes), Some("wlan0"));
    }

}
