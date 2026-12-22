//! The flock inode is permanent. Only its holder may bind/remove the IPC socket.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{File, Metadata, OpenOptions, Permissions},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_TOKEN: usize = 4096;
const IO_TIMEOUT: Duration = Duration::from_millis(500);
const RETRY: Duration = Duration::from_millis(20);
static INSTANCE: Mutex<Option<Owner>> = Mutex::new(None);

// These Linux ABI calls avoid adding a dependency solely for peer credentials
// and process-exit cleanup. Rust statics do not run their Drop implementations.
unsafe extern "C" {
    fn geteuid() -> u32;
    fn getsockopt(fd: i32, level: i32, option: i32, value: *mut Peer, len: *mut u32) -> i32;
    fn atexit(callback: extern "C" fn()) -> i32;
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn connect(fd: i32, address: *const SocketAddress, length: u32) -> i32;
}

fn uid() -> u32 {
    // SAFETY: geteuid has no arguments and no memory safety preconditions.
    unsafe { geteuid() }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Activation {
    desktop_startup_id: Option<String>,
    xdg_activation_token: Option<String>,
}

impl Activation {
    pub(super) fn from_env() -> Self {
        let get = |name| {
            std::env::var(name)
                .ok()
                .filter(|s| valid_token(s) && s != "0")
        };
        Self {
            desktop_startup_id: get("DESKTOP_STARTUP_ID"),
            xdg_activation_token: get("XDG_ACTIVATION_TOKEN"),
        }
    }

    pub(super) fn startup_id(&self) -> Option<&str> {
        // A real X11 startup ID takes precedence on our forced X11 backend.
        // Retain the opaque Wayland token unchanged when it is all we received;
        // this is only an X11 hint, not an xdg_activation_v1.activate call.
        self.desktop_startup_id
            .as_deref()
            .or(self.xdg_activation_token.as_deref())
    }

    fn write_to(&self, mut writer: impl Write) -> Result<()> {
        writer.write_all(b"MRA1")?;
        for token in [&self.desktop_startup_id, &self.xdg_activation_token] {
            let bytes = token.as_deref().unwrap_or_default().as_bytes();
            ensure!(
                bytes.is_empty() || (valid_token(std::str::from_utf8(bytes)?) && bytes != b"0"),
                "invalid activation token"
            );
            writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
            writer.write_all(bytes)?;
        }
        Ok(())
    }

    fn read_from(mut reader: impl Read) -> Result<Self> {
        let mut magic = [0; 4];
        reader.read_exact(&mut magic)?;
        ensure!(&magic == b"MRA1", "unsupported activation request");
        let mut token = || -> Result<Option<String>> {
            let mut length = [0; 4];
            reader.read_exact(&mut length)?;
            let length = u32::from_be_bytes(length) as usize;
            ensure!(length <= MAX_TOKEN, "activation token exceeds size limit");
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes)?;
            if bytes.is_empty() {
                return Ok(None);
            }
            let value = String::from_utf8(bytes)?;
            ensure!(
                valid_token(&value) && value != "0",
                "invalid activation token"
            );
            Ok(Some(value))
        };
        Ok(Self {
            desktop_startup_id: token()?,
            xdg_activation_token: token()?,
        })
    }
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_TOKEN && !value.contains('\0')
}

pub(super) fn startup_time(id: &str) -> Option<u32> {
    // The last _TIME suffix is authoritative, including timestamp wrap and 0.
    let (_, time) = id.rsplit_once("_TIME")?;
    if time.is_empty() || !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    time.parse().ok()
}

pub(super) fn startup_remove(id: &str) -> Vec<u8> {
    let escaped = id.replace('\\', "\\\\").replace('"', "\\\"");
    format!("remove: ID=\"{escaped}\"\0").into_bytes()
}

pub fn already_running() -> bool {
    let mut owner = INSTANCE.lock().unwrap();
    if owner.is_some() {
        return false;
    }
    let dir = device::paths::data_dir();
    let acquire = || -> Result<Instance> {
        std::fs::create_dir_all(&dir)?;
        check_directory(&dir)?;
        acquire_instance(&dir.join("instance.lock"))
    };
    match acquire() {
        Ok(Instance::Acquired(file)) => {
            let start = || -> Result<Owner> {
                let server = Server::start(&dir, &file, activate)?;
                // SAFETY: callback is a process-lifetime function, takes no
                // borrowed state, and never unwinds across the C boundary.
                ensure!(
                    unsafe { atexit(cleanup) } == 0,
                    "cannot register instance cleanup"
                );
                Ok(Owner {
                    server,
                    _file: file,
                })
            };
            match start() {
                Ok(instance) => {
                    *owner = Some(instance);
                    false
                }
                Err(e) => {
                    eprintln!("Cannot start Lumipane activation IPC: {e:#}");
                    true
                }
            }
        }
        Ok(Instance::Running(pid)) => {
            let request = Activation::from_env();
            if let Err(e) = forward(&dir, pid, &request) {
                // Logging is deliberately not initialized in the second copy.
                eprintln!("Cannot notify running Lumipane: {e:#}");
            }
            true
        }
        Err(e) => {
            eprintln!("Cannot acquire Lumipane instance lock: {e:#}");
            true
        }
    }
}

fn activate(request: &Activation, stop: &AtomicBool) -> Result<()> {
    // already_running runs before winit creates the window. Keep an early
    // second launch pending on this worker only.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        if super::activate_instance(std::process::id(), request)? {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Lumipane window not ready for activation"
        );
        thread::sleep(RETRY);
    }
}

#[cfg(test)]
pub(super) fn test_server(dir: &Path, lock: &File) -> Result<impl Drop> {
    Server::start(dir, lock, activate)
}

struct Owner {
    // Stop/join and unlink before releasing the lock, even on normal exit.
    server: Server,
    _file: File,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.server.stop();
    }
}
extern "C" fn cleanup() {
    if let Ok(mut owner) = INSTANCE.lock() {
        owner.take();
    }
}

pub(super) enum Instance {
    Acquired(File),
    Running(Option<u32>),
}

pub(super) fn acquire_instance(path: &Path) -> Result<Instance> {
    let mut file = open_lock(path)?;
    match file.try_lock() {
        Ok(()) => {
            // Never unlink: other processes may already hold this inode open.
            file.set_len(0)?;
            write!(file, "{}", std::process::id())?;
            file.flush()?;
            Ok(Instance::Acquired(file))
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(Instance::Running(read_pid(&file)?)),
        Err(e) => Err(e.into()),
    }
}

fn open_lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(0x20000 | 0x800)
        .open(path)?; // O_NOFOLLOW | O_NONBLOCK
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == uid() && metadata.nlink() == 1,
        "instance lock must be a regular file owned by the current user"
    );
    file.set_permissions(Permissions::from_mode(0o600))?;
    Ok(file)
}

fn read_pid(file: &File) -> Result<Option<u32>> {
    let mut text = String::new();
    file.take(64).read_to_string(&mut text)?;
    Ok(text.trim().parse().ok().filter(|p| *p != 0))
}

fn check_directory(dir: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(dir)?;
    ensure!(
        metadata.is_dir() && metadata.uid() == uid() && metadata.mode() & 0o022 == 0,
        "instance directory must be owned by the current user and not writable by others"
    );
    Ok(())
}

#[repr(C)]
#[derive(Default)]
struct Peer {
    pid: i32,
    uid: u32,
    gid: u32,
}

fn check_peer(peer: &Peer, expected_pid: Option<u32>) -> Result<()> {
    ensure!(
        peer.uid == uid() && peer.pid > 0,
        "activation IPC peer is not the current user"
    );
    if let Some(pid) = expected_pid {
        ensure!(
            peer.pid as u32 == pid,
            "activation IPC peer is not the lock owner"
        );
    }
    Ok(())
}

fn peer(stream: &UnixStream, expected_pid: Option<u32>) -> Result<()> {
    let mut credentials = Peer::default();
    let mut length = std::mem::size_of::<Peer>() as u32;
    // SAFETY: Linux SO_PEERCRED (SOL_SOCKET=1, option=17) writes a ucred to
    // correctly sized initialized storage; stream's descriptor remains alive.
    let result = unsafe { getsockopt(stream.as_raw_fd(), 1, 17, &mut credentials, &mut length) };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ensure!(
        length as usize == std::mem::size_of::<Peer>(),
        "invalid peer credentials"
    );
    check_peer(&credentials, expected_pid)
}

fn socket_metadata(path: &Path) -> Result<Metadata> {
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.file_type().is_socket() && metadata.uid() == uid(),
        "activation path is not a socket owned by the current user"
    );
    Ok(metadata)
}

#[repr(C)]
struct SocketAddress {
    family: u16,
    path: [u8; 108],
}

fn connect_socket(path: &Path) -> std::io::Result<UnixStream> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.len() >= 108 || bytes.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "activation socket path is too long or contains NUL",
        ));
    }
    // AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK. A full listen
    // backlog must not block the second process or the stale-socket probe.
    // SAFETY: socket has no pointer arguments; a successful fd is newly owned.
    let fd = unsafe { socket(1, 1 | 0x80000 | 0x800, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a fresh, exclusively owned AF_UNIX stream descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    let mut address = SocketAddress {
        family: 1,
        path: [0; 108],
    };
    address.path[..bytes.len()].copy_from_slice(bytes);
    // SAFETY: sockaddr_un's Linux layout is family + 108 path bytes. The
    // length includes the family and NUL-terminated path within this storage.
    if unsafe { connect(fd, &address, (2 + bytes.len() + 1) as u32) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    stream.set_nonblocking(false)?;
    Ok(stream)
}

struct SocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}
impl SocketPath {
    fn new(path: PathBuf) -> Result<Self> {
        let metadata = socket_metadata(&path)?;
        Ok(Self {
            path,
            dev: metadata.dev(),
            ino: metadata.ino(),
        })
    }
}
impl Drop for SocketPath {
    fn drop(&mut self) {
        if let Ok(metadata) = socket_metadata(&self.path)
            && metadata.dev() == self.dev
            && metadata.ino() == self.ino
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

struct Server {
    _socket: SocketPath,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start(
        dir: &Path,
        lock: &File,
        mut activate: impl FnMut(&Activation, &AtomicBool) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        check_directory(dir)?;
        // A clone shares this open file description/flock. Keep it in the
        // worker as well, so it can never outlive ownership of the lock inode.
        let lock = lock.try_clone()?;
        let path = dir.join("instance.sock");
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                socket_metadata(&path)?; // Never unlink regular files/symlinks/foreign sockets.
                match connect_socket(&path) {
                    Ok(_) => anyhow::bail!("activation socket still has a live listener"),
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(e) => return Err(e.into()),
                }
                std::fs::remove_file(&path)?; // Safe only while holding instance.lock.
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let listener = UnixListener::bind(&path).context("bind activation socket")?;
        let socket = SocketPath::new(path)?;
        // No connections are accepted before mode 0600 is in place; SO_PEERCRED
        // is checked before any bytes are read, including bind/chmod racers.
        std::fs::set_permissions(&socket.path, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::Builder::new()
            .name("lumipane-activation".into())
            .spawn(move || {
                let _lock = lock;
                while !stopping.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut receive = || -> Result<Activation> {
                                peer(&stream, None)?;
                                stream.set_read_timeout(Some(IO_TIMEOUT))?;
                                stream.set_write_timeout(Some(IO_TIMEOUT))?;
                                let request = Activation::read_from(RequestReader {
                                    stream: &mut stream,
                                    deadline: Instant::now() + IO_TIMEOUT,
                                })?;
                                stream.write_all(b"1")?; // Accepted; WM acceptance is asynchronous.
                                Ok(request)
                            };
                            match receive() {
                                Ok(request) => {
                                    if let Err(e) = activate(&request, &stopping) {
                                        tracing::warn!("Lumipane activation failed: {e:#}");
                                    }
                                }
                                Err(e) => tracing::debug!("Rejected activation IPC request: {e:#}"),
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(RETRY)
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(e) => {
                            tracing::warn!("Lumipane activation listener failed: {e}");
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            _socket: socket,
            stop,
            worker: Some(worker),
        })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    } // socket guard unlinks after worker exits.
}

// Bound the entire packet, not each read: a slow client must not keep the
// single worker (or shutdown's join) busy indefinitely by trickling bytes.
struct RequestReader<'a> {
    stream: &'a mut UnixStream,
    deadline: Instant,
}
impl Read for RequestReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "activation request timed out")
            })?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

pub(super) fn forward(dir: &Path, pid: Option<u32>, request: &Activation) -> Result<()> {
    check_directory(dir)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    // The first process may hold the lock before publishing its PID/socket.
    loop {
        let attempt = || -> Result<()> {
            let lock = open_lock(&dir.join("instance.lock"))?;
            ensure!(
                matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
                "instance lock no longer held"
            );
            let current_pid = read_pid(&lock)?.context("instance owner PID not ready")?;
            if let Some(pid) = pid {
                ensure!(pid == current_pid, "instance owner changed");
            }
            let metadata = socket_metadata(&dir.join("instance.sock"))?;
            ensure!(
                metadata.mode() & 0o777 == 0o600,
                "activation socket mode must be 0600"
            );
            let mut stream = connect_socket(&dir.join("instance.sock"))?;
            peer(&stream, Some(current_pid))?; // Do not disclose tokens to a forged/stale socket.
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            stream.set_read_timeout(Some(IO_TIMEOUT))?;
            request.write_to(&mut stream)?;
            let mut ack = [0];
            stream.read_exact(&mut ack)?;
            ensure!(ack == *b"1", "activation IPC request not accepted");
            Ok(())
        };
        match attempt() {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => thread::sleep(RETRY),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "lumipane-ipc-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn lock(&self) -> File {
            let Instance::Acquired(file) = acquire_instance(&self.0.join("instance.lock")).unwrap()
            else {
                panic!("new instance lock");
            };
            file
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn request() -> Activation {
        Activation {
            desktop_startup_id: Some("plasma/launch with \\\"quotes_TIME4294967295".into()),
            xdg_activation_token: Some("opaque-kwin-token".into()),
        }
    }

    #[test]
    fn activation_packet_roundtrips_both_tokens_and_prefers_x11_id() {
        for request in [
            request(),
            Activation::default(),
            Activation {
                desktop_startup_id: None,
                xdg_activation_token: Some("kwin-1".into()),
            },
        ] {
            let mut packet = Vec::new();
            request.write_to(&mut packet).unwrap();
            let decoded = Activation::read_from(packet.as_slice()).unwrap();
            assert_eq!(decoded, request);
            assert_eq!(
                decoded.startup_id(),
                request
                    .desktop_startup_id
                    .as_deref()
                    .or(request.xdg_activation_token.as_deref())
            );
        }
    }

    #[test]
    fn activation_packet_rejects_malformed_truncated_and_oversized_input() {
        let mut packet = Vec::new();
        request().write_to(&mut packet).unwrap();
        for end in 0..packet.len() {
            assert!(
                Activation::read_from(&packet[..end]).is_err(),
                "truncation at {end}"
            );
        }
        packet[0] = b'?';
        assert!(Activation::read_from(packet.as_slice()).is_err());
        let mut oversized = b"MRA1".to_vec();
        oversized.extend_from_slice(&((MAX_TOKEN + 1) as u32).to_be_bytes());
        assert!(
            Activation::read_from(oversized.as_slice())
                .unwrap_err()
                .to_string()
                .contains("size limit")
        );
        for bad in [vec![0], vec![0xff], b"0".to_vec()] {
            let mut packet = b"MRA1".to_vec();
            packet.extend_from_slice(&(bad.len() as u32).to_be_bytes());
            packet.extend_from_slice(&bad);
            packet.extend_from_slice(&0u32.to_be_bytes());
            assert!(Activation::read_from(packet.as_slice()).is_err());
        }
        let too_long = Activation {
            desktop_startup_id: Some("a".repeat(MAX_TOKEN + 1)),
            ..Default::default()
        };
        assert!(too_long.write_to(Vec::new()).is_err());
    }

    #[test]
    fn launch_timestamp_preserves_zero_and_wrap_and_rejects_invalid_suffixes() {
        assert_eq!(startup_time("host_TIME42"), Some(42));
        assert_eq!(startup_time("host_TIME41_more_TIME0"), Some(0));
        assert_eq!(startup_time("host_TIME4294967295"), Some(u32::MAX));
        for id in [
            "kwin-7",
            "host_TIME",
            "host_TIME-1",
            "host_TIME+1",
            "host_TIME42tail",
            "host_TIME4294967296",
        ] {
            assert_eq!(startup_time(id), None, "{id}");
        }
    }

    #[test]
    fn startup_remove_escapes_id_and_terminates_chunked_utf8_message() {
        let message = startup_remove("space \"quote\" \\ Türkçe_TIME1234");
        assert_eq!(
            std::str::from_utf8(&message).unwrap(),
            "remove: ID=\"space \\\"quote\\\" \\\\ Türkçe_TIME1234\"\0"
        );
        assert_eq!(message.iter().filter(|b| **b == 0).count(), 1);
        assert_eq!(message.last(), Some(&0));
        assert!(message.chunks(20).count() > 1);
    }

    #[test]
    fn peer_identity_requires_same_uid_and_verified_owner_pid() {
        let peer = Peer {
            pid: 123,
            uid: uid(),
            gid: 0,
        };
        assert!(check_peer(&peer, None).is_ok());
        assert!(check_peer(&peer, Some(123)).is_ok());
        assert!(check_peer(&peer, Some(124)).is_err());
        assert!(
            check_peer(
                &Peer {
                    uid: uid().wrapping_add(1),
                    ..peer
                },
                None
            )
            .is_err()
        );
        assert!(check_peer(&Peer { pid: 0, ..peer }, None).is_err());
    }

    #[test]
    fn lock_rejects_symlinks_and_hardlinks_without_modifying_their_target() {
        let dir = TempDir::new();
        let target = dir.0.join("unrelated");
        let path = dir.0.join("instance.lock");
        std::fs::write(&target, b"preserve").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(acquire_instance(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&target, &path).unwrap();
        assert!(acquire_instance(&path).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"preserve");
    }

    #[test]
    fn unsafe_directory_and_non_socket_paths_are_rejected() {
        let dir = TempDir::new();
        check_directory(&dir.0).unwrap();
        std::fs::set_permissions(&dir.0, Permissions::from_mode(0o777)).unwrap();
        assert!(check_directory(&dir.0).is_err());
        std::fs::set_permissions(&dir.0, Permissions::from_mode(0o700)).unwrap();
        let path = dir.0.join("instance.sock");
        std::fs::write(&path, "preserve").unwrap();
        assert!(socket_metadata(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&dir.0, &path).unwrap();
        assert!(socket_metadata(&path).is_err());
        assert!(check_directory(&path).is_err());
    }

    #[test]
    fn socket_address_rejects_overlong_and_nul_paths_before_connecting() {
        assert_eq!(
            connect_socket(Path::new(&"x".repeat(108)))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            connect_socket(Path::new("bad\0path")).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[test]
    #[ignore = "requires Unix socket bind/connect, including a second process; forbidden by some sandboxes"]
    fn unix_ipc_authenticates_forwards_and_cleans_up_stale_socket() {
        const CHILD_DIR: &str = "MIRROR_TEST_ACTIVATION_IPC_CHILD";
        // Re-enter this test in another process to exercise real SO_PEERCRED.
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            forward(Path::new(&dir), None, &request()).unwrap();
            return;
        }
        let dir = TempDir::new();
        let holder = dir.lock();
        let path = dir.0.join("instance.sock");
        let stale = UnixListener::bind(&path).unwrap();
        drop(stale);
        let (tx, rx) = std::sync::mpsc::channel();
        let server = Server::start(&dir.0, &holder, move |request, _| {
            tx.send(request.clone()).unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(socket_metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(
            Server::start(&dir.0, &holder, |_, _| Ok(())).is_err(),
            "must not unlink a live listener"
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "linux::platform::instance::tests::unix_ipc_authenticates_forwards_and_cleans_up_stale_socket", "--ignored"])
            .env(CHILD_DIR, &dir.0).output().unwrap();
        assert!(
            child.status.success(),
            "child: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), request());

        // A PID forged in the locked metadata must not receive tokens.
        std::fs::write(
            dir.0.join("instance.lock"),
            (std::process::id() + 1).to_string(),
        )
        .unwrap();
        assert!(forward(&dir.0, None, &request()).is_err());
        assert!(rx.try_recv().is_err());
        std::fs::write(dir.0.join("instance.lock"), std::process::id().to_string()).unwrap();

        // A stalled client expires; the next complete request still succeeds.
        let mut stalled = UnixStream::connect(&path).unwrap();
        stalled.write_all(b"M").unwrap();
        thread::sleep(IO_TIMEOUT + RETRY * 3);
        forward(&dir.0, None, &Activation::default()).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Activation::default()
        );
        drop(server);
        assert!(!path.exists(), "normal shutdown must unlink socket");
        assert!(matches!(
            acquire_instance(&dir.0.join("instance.lock")).unwrap(),
            Instance::Running(_)
        ));
        drop(holder);
        assert!(matches!(
            acquire_instance(&dir.0.join("instance.lock")).unwrap(),
            Instance::Acquired(_)
        ));
    }

    #[test]
    #[ignore = "requires Unix socket bind; forbidden by some sandboxes"]
    fn unix_ipc_cleanup_preserves_replaced_socket_path() {
        let dir = TempDir::new();
        let holder = dir.lock();
        let server = Server::start(&dir.0, &holder, |_, _| Ok(())).unwrap();
        let path = dir.0.join("instance.sock");
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "replacement").unwrap();
        drop(server);
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    #[ignore = "requires Unix socket bind in a second process to verify atexit cleanup"]
    fn unix_ipc_normal_process_exit_unlinks_socket() {
        const CHILD: &str = "MIRROR_TEST_ACTIVATION_EXIT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(!already_running());
            let socket = device::paths::data_dir().join("instance.sock");
            assert_eq!(socket_metadata(&socket).unwrap().mode() & 0o777, 0o600);
            return; // INSTANCE is static: cleanup must run via atexit, not Drop.
        }
        let dir = TempDir::new();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linux::platform::instance::tests::unix_ipc_normal_process_exit_unlinks_socket",
                "--ignored",
            ])
            .env(CHILD, "1")
            .env("XDG_DATA_HOME", &dir.0)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "child: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        let data = dir.0.join("Lumipane");
        assert!(
            data.join("instance.lock").exists(),
            "child must have run the real ownership path"
        );
        assert!(
            !data.join("instance.sock").exists(),
            "atexit must unlink the socket"
        );
        assert!(matches!(
            acquire_instance(&data.join("instance.lock")).unwrap(),
            Instance::Acquired(_)
        ));
    }
}
