//! Who answers on 127.0.0.1:27015. Lumipane trusts that port as Apple's USB
//! service (usbmuxd): the device list, pairing records and every stream to a
//! USB device go through it. Loopback is shared by every account on the PC,
//! so when Apple's service isn't holding the port, another user's program
//! could, and would become "the iPhone" (receiving the clipboard and
//! keystrokes). So each connection is checked: the process listening on the
//! port must be Apple's.
//!
//! Two kinds count as Apple's:
//! - the "Apple Mobile Device Service" Windows service (iTunes, Apple Mobile
//!   Device Support), which only an administrator can install;
//! - the Microsoft Store app's own process (package family
//!   `AppleInc.AppleDevices_nzyj5cx40ttqa`), which runs as the signed-in user
//!   and has no Windows service. It is recognised by its package identity,
//!   or by its program being inside the package's install folder (under
//!   WindowsApps, which only the system writes to). It must run as this same
//!   user: another account's process is refused (and usually cannot even be
//!   opened).
//!
//! Adapted from upstream ca848a4 and 39d4652; upstream does not require the
//! same user.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE},
        NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER},
        Networking::WinSock::{AF_INET, AF_INET6},
        Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
        Storage::Packaging::Appx::{GetPackageFamilyName, GetPackagePathByFullName, GetPackagesByPackageFamily},
        System::{
            Services::{
                CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT,
                SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS_PROCESS,
            },
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

pub const PORT: u16 = 27015;

/// The Microsoft Store Apple Devices app.
const APPLE_DEVICES: &str = "AppleInc.AppleDevices_nzyj5cx40ttqa";

/// Part of the error when another program holds the port (the status page
/// matches it).
pub const NOT_APPLE: &str = "is held by another program, not Apple's USB service";

/// Fails unless Apple's USB service is what listens on the port:
/// `NotFound` when nothing listens, `PermissionDenied` when something else does.
pub fn check_listener() -> io::Result<()> {
    let Some(pid) = listener_pid(PORT)? else {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("nothing listens on 127.0.0.1:{PORT}")));
    };
    if service_pid() == Some(pid) || apple_devices_process(pid) {
        return Ok(());
    }
    // Name the program, so the user knows what to close.
    let who = open_process(pid)
        .and_then(|p| image(p.0))
        .map_or_else(|| format!("process {pid}"), |exe| format!("{exe}, process {pid}"));
    Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("127.0.0.1:{PORT} {NOT_APPLE} ({who})")))
}

/// The process that a connection to 127.0.0.1:`port` reaches: the one
/// bound to 127.0.0.1, else one bound to all addresses.
fn listener_pid(port: u16) -> io::Result<Option<u32>> {
    let rows = tcp_listeners()?;
    let on = |addr: [u8; 4]| rows.iter().find(|r| r.0 == addr && r.1 == port).map(|r| r.2);
    Ok(on([127, 0, 0, 1]).or_else(|| on([0, 0, 0, 0])))
}

/// IPv4 listening sockets: (address, port, owning process).
fn tcp_listeners() -> io::Result<Vec<([u8; 4], u16, u32)>> {
    listener_table(AF_INET.0 as u32).map(|buf| parse_table(as_bytes(&buf)))
}

/// The addresses (IPv4 and IPv6) TCP sockets listen on at `port` on this
/// PC. Local patch: the control channel's `--open-url` checks with it that
/// a dev server can be reached from the phone.
pub fn tcp_listen_addrs(port: u16) -> io::Result<Vec<IpAddr>> {
    let v4 = tcp_listeners()?.into_iter().filter(|r| r.1 == port).map(|r| IpAddr::V4(Ipv4Addr::from(r.0)));
    let v6 = parse_table6(as_bytes(&listener_table(AF_INET6.0 as u32)?));
    Ok(v4.chain(v6.into_iter().filter(|r| r.1 == port).map(|r| IpAddr::V6(Ipv6Addr::from(r.0)))).collect())
}

/// The raw listener table of one address family (u32s keep it aligned).
fn listener_table(family: u32) -> io::Result<Vec<u32>> {
    unsafe {
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0);
        // Sockets can open between the two calls: leave room, and retry.
        for _ in 0..4 {
            size += 4096;
            let mut buf = vec![0u32; size as usize / 4];
            let r = GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if r == 0 {
                return Ok(buf);
            }
            if r != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
        }
        Err(io::Error::other("the TCP table kept growing"))
    }
}

fn as_bytes(buf: &[u32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 4) }
}

/// A MIB_TCPTABLE_OWNER_PID: a u32 count, then rows of six u32s. Address
/// and port are in network byte order.
fn parse_table(bytes: &[u8]) -> Vec<([u8; 4], u16, u32)> {
    let row = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
    let Some(count) = bytes.get(..4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
        return Vec::new();
    };
    bytes[4..]
        .chunks_exact(row)
        .take(count)
        .map(|r| {
            let field = |i: usize| [r[i * 4], r[i * 4 + 1], r[i * 4 + 2], r[i * 4 + 3]];
            let addr = field(1);
            let port = u16::from_be_bytes([field(2)[0], field(2)[1]]);
            (addr, port, u32::from_ne_bytes(field(5)))
        })
        .collect()
}

/// A MIB_TCP6TABLE_OWNER_PID: a u32 count, then rows of a 16-byte address,
/// its scope, the port (network order), the remote side, state and process.
fn parse_table6(bytes: &[u8]) -> Vec<([u8; 16], u16, u32)> {
    let row = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
    let Some(count) = bytes.get(..4).map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) as usize) else {
        return Vec::new();
    };
    bytes[4..]
        .chunks_exact(row)
        .take(count)
        .map(|r| {
            let mut addr = [0u8; 16];
            addr.copy_from_slice(&r[..16]);
            let port = u16::from_be_bytes([r[20], r[21]]);
            (addr, port, u32::from_ne_bytes([r[52], r[53], r[54], r[55]]))
        })
        .collect()
}

/// The process of the running Apple Mobile Device Service, if installed.
fn service_pid() -> Option<u32> {
    unsafe {
        let scm = Service(OpenSCManagerW(None, None, SC_MANAGER_CONNECT).ok()?);
        let svc = Service(OpenServiceW(scm.0, w!("Apple Mobile Device Service"), SERVICE_QUERY_STATUS).ok()?);
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0u32;
        let buf = std::slice::from_raw_parts_mut((&raw mut status).cast::<u8>(), std::mem::size_of::<SERVICE_STATUS_PROCESS>());
        QueryServiceStatusEx(svc.0, SC_STATUS_PROCESS_INFO, Some(buf), &mut needed).ok()?;
        (status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0).then_some(status.dwProcessId)
    }
}

/// Whether `pid` is the Apple Devices app's process, running as this user:
/// with the package's identity, or its program inside the package's folder.
fn apple_devices_process(pid: u32) -> bool {
    // Another account's process normally refuses even this: not Apple's.
    let Some(process) = open_process(pid) else { return false };
    let packaged = package_family(process.0).is_some_and(|f| f.eq_ignore_ascii_case(APPLE_DEVICES))
        || image(process.0).is_some_and(|exe| package_paths(APPLE_DEVICES).iter().any(|dir| inside(&exe, dir)));
    packaged && same_user(process.0)
}

/// A process opened only to read its program, package and user.
fn open_process(pid: u32) -> Option<Owned> {
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok().map(Owned) }
}

/// The full path of a process's program.
fn image(process: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()? };
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Whether `path` is in the folder `dir` (or below it).
fn inside(path: &str, dir: &str) -> bool {
    let (path, dir) = (path.to_lowercase(), dir.trim_end_matches('\\').to_lowercase());
    path.strip_prefix(&dir).is_some_and(|rest| rest.starts_with('\\'))
}

/// Where each installed package of the family is, as Windows records it.
fn package_paths(family: &str) -> Vec<String> {
    let family = HSTRING::from(family);
    let (mut count, mut len) = (0u32, 0u32);
    unsafe {
        if GetPackagesByPackageFamily(&family, &mut count, None, &mut len, None) != ERROR_INSUFFICIENT_BUFFER {
            return Vec::new(); // none installed
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(&family, &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr())))
            != ERROR_SUCCESS
        {
            return Vec::new();
        }
        names
            .iter()
            .take(count as usize)
            .filter_map(|name| {
                let name = PCWSTR(name.0);
                let mut len = 0u32;
                if GetPackagePathByFullName(name, &mut len, None) != ERROR_INSUFFICIENT_BUFFER {
                    return None;
                }
                let mut path = vec![0u16; len as usize];
                if GetPackagePathByFullName(name, &mut len, Some(PWSTR(path.as_mut_ptr()))) != ERROR_SUCCESS {
                    return None;
                }
                let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                Some(String::from_utf16_lossy(&path[..end]))
            })
            .collect()
    }
}

/// The package family of a process; None when it isn't packaged.
fn package_family(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let r = unsafe { GetPackageFamilyName(process, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    // `len` counts the terminating NUL.
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())]))
}

/// Whether `process` runs as the same user as Lumipane.
fn same_user(process: HANDLE) -> bool {
    let (Some(theirs), Some(ours)) = (token_user(process), token_user(unsafe { GetCurrentProcess() })) else {
        return false;
    };
    unsafe {
        let theirs = (*theirs.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let ours = (*ours.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        EqualSid(theirs, ours).is_ok()
    }
}

/// The TOKEN_USER of a process's token (u64s keep it aligned).
fn token_user(process: HANDLE) -> Option<Vec<u64>> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned(token);
        let mut needed = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), needed, &mut needed).ok()?;
        Some(buf)
    }
}

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tcp_table_is_read_in_network_order() {
        let mut t = Vec::new();
        t.extend_from_slice(&2u32.to_ne_bytes());
        for (addr, port, pid) in [([127u8, 0, 0, 1], 27015u16, 5620u32), ([0, 0, 0, 0], 8765, 42)] {
            t.extend_from_slice(&2u32.to_ne_bytes()); // state: listen
            t.extend_from_slice(&addr);
            let p = port.to_be_bytes();
            t.extend_from_slice(&[p[0], p[1], 0, 0]);
            t.extend_from_slice(&[0; 8]); // remote address and port
            t.extend_from_slice(&pid.to_ne_bytes());
        }
        assert_eq!(parse_table(&t), vec![([127, 0, 0, 1], 27015, 5620), ([0, 0, 0, 0], 8765, 42)]);
    }

    #[test]
    fn the_ipv6_tcp_table_is_read_in_network_order() {
        let mut t = Vec::new();
        t.extend_from_slice(&1u32.to_ne_bytes());
        let mut addr = [0u8; 16];
        addr[15] = 1;
        t.extend_from_slice(&addr);
        t.extend_from_slice(&0u32.to_ne_bytes()); // scope
        t.extend_from_slice(&[0x0B, 0xB8, 0, 0]); // port 3000
        t.extend_from_slice(&[0; 24]); // remote address, scope and port
        t.extend_from_slice(&2u32.to_ne_bytes()); // state: listen
        t.extend_from_slice(&77u32.to_ne_bytes());
        assert_eq!(t.len(), 4 + std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>());
        assert_eq!(parse_table6(&t), vec![(addr, 3000, 77)]);
    }

    #[test]
    fn listen_addresses_cover_both_families() {
        let v4 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = v4.local_addr().unwrap().port();
        assert_eq!(tcp_listen_addrs(port).unwrap(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        // IPv6 can be off on a test machine: only checked when it binds.
        if let Ok(v6) = std::net::TcpListener::bind("[::1]:0") {
            let port = v6.local_addr().unwrap().port();
            assert!(tcp_listen_addrs(port).unwrap().contains(&IpAddr::V6(Ipv6Addr::LOCALHOST)));
        }
    }

    /// On a PC with Apple's service running: `cargo test -p device amds -- --ignored`.
    #[test]
    #[ignore]
    fn apple_service_passes_on_this_pc() {
        check_listener().unwrap();
    }

    #[test]
    fn a_listener_is_traced_to_its_process() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert_eq!(listener_pid(port).unwrap(), Some(std::process::id()));
        drop(l);
        assert_eq!(listener_pid(port).unwrap(), None);
    }

    #[test]
    fn an_unpackaged_process_of_ours_is_not_apple_devices() {
        // Same user, but no package: a program merely run by this user
        // and holding the port is not taken for Apple's.
        assert!(same_user(unsafe { GetCurrentProcess() }));
        assert_eq!(package_family(unsafe { GetCurrentProcess() }), None);
        assert!(!apple_devices_process(std::process::id()));
        assert!(!apple_devices_process(0));
    }

    #[test]
    fn inside_means_in_the_folder() {
        let dir = r"C:\Program Files\WindowsApps\AppleInc.AppleDevices_1.1792.39681.0_x64__nzyj5cx40ttqa";
        assert!(inside(&format!(r"{dir}\AMDS\AppleMobileDeviceProcess.exe"), dir));
        assert!(inside(&format!(r"{}\x.exe", dir.to_uppercase()), dir), "paths compare without case");
        assert!(inside(&format!(r"{dir}\x.exe"), &format!(r"{dir}\")), "a trailing backslash on the folder");
        assert!(!inside(&format!(r"{dir}x\x.exe"), dir), "a folder whose name only starts the same");
        assert!(!inside(dir, dir), "the folder itself is no program in it");
        assert!(!inside(r"C:\Users\me\AppleMobileDeviceProcess.exe", dir));
    }

    #[test]
    fn our_own_program_is_named() {
        let exe = open_process(std::process::id()).and_then(|p| image(p.0)).unwrap();
        assert!(exe.to_lowercase().ends_with(".exe"), "{exe}");
    }

    /// The package checks against a packaged process every Windows 11 PC
    /// runs: `cargo test -p device amds -- --ignored`.
    #[test]
    #[ignore]
    fn a_packaged_process_is_found_in_its_folder() {
        const START: &str = "Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy";
        let out = std::process::Command::new("tasklist")
            .args(["/fi", "imagename eq StartMenuExperienceHost.exe", "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        let line = String::from_utf8_lossy(&out.stdout);
        let pid: u32 = line.split(',').nth(1).unwrap().trim_matches('"').parse().unwrap();
        let p = open_process(pid).unwrap();
        assert_eq!(package_family(p.0).as_deref(), Some(START));
        let exe = image(p.0).unwrap();
        assert!(package_paths(START).iter().any(|dir| inside(&exe, dir)), "{exe} is in the package's folder");
        assert!(package_paths("Nobody.NoSuchApp_0000000000000").is_empty());
    }

    #[test]
    fn this_pc_answers_without_errors() {
        // Whatever this machine runs, the lookups themselves must work.
        assert!(tcp_listeners().is_ok());
        let _ = service_pid();
    }
}
