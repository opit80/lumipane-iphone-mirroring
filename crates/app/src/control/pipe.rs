//! The control channel's named pipe: one per user and Windows session,
//! `\\.\pipe\Lumipane.Control.<session>.<user SID>`. Only that user can open
//! it (its DACL), never from another machine (PIPE_REJECT_REMOTE_CLIENTS),
//! and the terminal side checks that the pipe it reached is that user's
//! (its owner) before sending anything.

use std::{
    io::{self, Read, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    sync::mpsc,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SUCCESS, HANDLE, HLOCAL,
            LocalFree, WAIT_OBJECT_0, WIN32_ERROR,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
                SE_KERNEL_OBJECT,
            },
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
            TokenSessionId, TokenUser,
        },
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, WriteFile,
        },
        System::{
            Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_WAIT, WaitNamedPipeW,
            },
            Threading::{CreateEventW, GetCurrentProcess, INFINITE, OpenMutexW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject},
        },
    },
    core::{HSTRING, PWSTR, w},
};

use super::proto::{self, LineBuf, Reply, Request};

/// A terminal has this long to send its request once connected.
const REQUEST_TIME: Duration = Duration::from_secs(5);
/// Writing the answer, and then waiting for the terminal to hang up.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// This user's SID ("S-1-5-21-...") and Windows session.
fn identity() -> Option<(String, u32)> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let token = Owned(token);
        let mut needed = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            return None;
        }
        // u64s keep TOKEN_USER aligned.
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), needed, &mut needed).ok()?;
        let sid = sid_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)?;
        let mut session = 0u32;
        GetTokenInformation(token.0, TokenSessionId, Some((&raw mut session).cast()), 4, &mut needed).ok()?;
        Some((sid, session))
    }
}

fn sid_string(sid: PSID) -> Option<String> {
    unsafe {
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).ok()?;
        let s = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        s
    }
}

fn pipe_name(sid: &str, session: u32) -> String {
    format!(r"\\.\pipe\Lumipane.Control.{session}.{sid}")
}

/// Is a Lumipane window running in this session (its single-instance
/// mutex exists)? Only looks: never creates it.
fn instance_running() -> bool {
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!(r"Local\Lumipane.SingleInstance")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            // Access refused still means it exists.
            Err(e) => WIN32_ERROR::from_error(&e) != Some(ERROR_FILE_NOT_FOUND),
        }
    }
}

/// Printing from this GUI-subsystem program: use the parent's console
/// (cmd) unless the output already goes somewhere (Git Bash's pipes).
pub fn attach_console() {
    unsafe {
        let has = |which| GetStdHandle(which).is_ok_and(|h| !h.is_invalid());
        if !has(STD_OUTPUT_HANDLE) || !has(STD_ERROR_HANDLE) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Why the terminal side got no answer.
#[derive(Debug)]
pub enum Failure {
    NotRunning,
    /// Running, but no control pipe (yet).
    NoPipe,
    Channel(String),
}

/// Send one request to the running Lumipane and wait for its answer.
pub fn call(request: &Request) -> Result<Reply, Failure> {
    let line = request.encode().map_err(Failure::Channel)?;
    if !instance_running() {
        return Err(Failure::NotRunning);
    }
    let (sid, session) = identity().ok_or_else(|| Failure::Channel("couldn't read this user's identity".into()))?;
    match exchange(&pipe_name(&sid, session), &sid, line.as_bytes(), request.timeout()) {
        // It may have just quit.
        Err(Failure::NoPipe) if !instance_running() => Err(Failure::NotRunning),
        Err(Failure::NoPipe) => {
            Err(Failure::Channel("the running Lumipane does not take commands (an older build?). Restart it".into()))
        }
        r => r,
    }
}

/// Connect to `name`, send `line`, read one answer line within `limit`.
fn exchange(name: &str, sid: &str, line: &[u8], limit: Duration) -> Result<Reply, Failure> {
    let deadline = Instant::now() + limit;
    let mut pipe = loop {
        // Identification only: the other end can't act as this user.
        let opened = std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(name);
        match opened {
            Ok(f) => break f,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Failure::Channel("Lumipane is busy with another command".into()));
                }
                let _ = unsafe { WaitNamedPipeW(&HSTRING::from(name), left.as_millis().clamp(1, 60_000) as u32) };
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Failure::NoPipe),
            Err(e) => return Err(Failure::Channel(format!("couldn't reach Lumipane: {e}"))),
        }
    };
    if !owned_by(&pipe, sid) {
        return Err(Failure::Channel("the control pipe belongs to another user".into()));
    }
    pipe.write_all(line).map_err(|e| Failure::Channel(format!("couldn't send the request: {e}")))?;
    // A plain read can't time out: it waits on its own thread.
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("control-reply".into()).spawn(move || {
        let mut buf = LineBuf::new(proto::MAX_REPLY);
        let mut chunk = vec![0u8; 64 * 1024];
        let result = loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break Err("Lumipane hung up without an answer".to_string()),
                Ok(n) => {
                    if let Some(line) = buf.push(&chunk[..n]) {
                        break line;
                    }
                }
            }
        };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(line)) => Ok(proto::parse_reply(&line)),
        Ok(Err(e)) => Err(Failure::Channel(e)),
        Err(_) => Err(Failure::Channel(format!("no answer from Lumipane in {} s", limit.as_secs()))),
    }
}

/// Whether the pipe's owner is this user (a pipe another account created
/// first under this name is not Lumipane's).
fn owned_by(pipe: &std::fs::File, sid: &str) -> bool {
    unsafe {
        let mut owner = PSID::default();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let r = GetSecurityInfo(
            HANDLE(pipe.as_raw_handle()),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        );
        if r != ERROR_SUCCESS {
            return false;
        }
        let same = sid_string(owner).is_some_and(|s| s == sid);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        same
    }
}

/// Start answering terminals: each request goes to `handle` (which waits
/// for the event loop), one terminal at a time.
pub fn serve(handle: impl Fn(Request) -> Reply + Send + 'static) -> io::Result<()> {
    let (sid, session) = identity().ok_or_else(|| io::Error::other("couldn't read this user's identity"))?;
    let io = Io::create(&pipe_name(&sid, session), &sid)?;
    std::thread::Builder::new().name("control".into()).spawn(move || io.run(handle))?;
    Ok(())
}

/// Overlapped I/O on the server's pipe, so every wait has a limit.
struct Io {
    pipe: HANDLE,
    event: HANDLE,
}

// Only the server thread uses them.
unsafe impl Send for Io {}

impl Drop for Io {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.pipe);
            let _ = CloseHandle(self.event);
        }
    }
}

impl Io {
    /// The pipe's only instance (failing if anyone holds the name already).
    fn create(name: &str, sid: &str) -> io::Result<Self> {
        let event = unsafe { Owned(CreateEventW(None, true, false, None)?) };
        let pipe = unsafe {
            // Owned by this user, and only this user may open it.
            let mut sd = PSECURITY_DESCRIPTOR::default();
            let sddl = HSTRING::from(format!("O:{sid}D:P(A;;GA;;;{sid})"));
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let pipe = CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                Some(&sa),
            );
            let error = io::Error::last_os_error();
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            if pipe.is_invalid() {
                return Err(error);
            }
            pipe
        };
        let event = std::mem::ManuallyDrop::new(event);
        Ok(Self { pipe, event: event.0 })
    }

    /// Answer terminals, one at a time, for ever.
    fn run(self, handle: impl Fn(Request) -> Reply) {
        loop {
            match self.connect() {
                Ok(()) => {
                    if let Err(e) = self.converse(&handle) {
                        tracing::debug!("control: {e}");
                    }
                }
                Err(e) => {
                    tracing::warn!("control: waiting for a terminal failed: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(self.pipe);
            }
        }
    }

    fn connect(&self) -> io::Result<()> {
        let mut ov = OVERLAPPED { hEvent: self.event, ..Default::default() };
        let started = unsafe { ConnectNamedPipe(self.pipe, Some(&mut ov)) };
        // A terminal that came between creating and waiting is connected already.
        if let Err(e) = &started
            && WIN32_ERROR::from_error(e) == Some(ERROR_PIPE_CONNECTED)
        {
            return Ok(());
        }
        self.finish(&mut ov, started, None).map(|_| ())
    }

    /// One terminal: its request, the answer, then wait for it to hang up
    /// (disconnecting first would throw the unread answer away).
    fn converse(&self, handle: &impl Fn(Request) -> Reply) -> io::Result<()> {
        let deadline = Instant::now() + REQUEST_TIME;
        let mut buf = LineBuf::default();
        let mut chunk = [0u8; 1024];
        let line = loop {
            let n = self.read(&mut chunk, deadline.saturating_duration_since(Instant::now()))?;
            if let Some(line) = buf.push(&chunk[..n]) {
                break line;
            }
        };
        let reply = match line.and_then(|l| Request::parse(&l)) {
            Ok(request) => handle(request),
            Err(e) => Err(format!("bad request: {e}")),
        };
        self.write(proto::encode_reply(&reply).as_bytes())?;
        // Whatever else it sent (an over-long line's rest) is read and dropped.
        let until = Instant::now() + ANSWER_TIME;
        while self.read(&mut chunk, until.saturating_duration_since(Instant::now())).is_ok() {}
        Ok(())
    }

    fn read(&self, buf: &mut [u8], limit: Duration) -> io::Result<usize> {
        let mut ov = OVERLAPPED { hEvent: self.event, ..Default::default() };
        let started = unsafe { ReadFile(self.pipe, Some(buf), None, Some(&mut ov)) };
        let n = self.finish(&mut ov, started, Some(limit))? as usize;
        if n == 0 {
            // A zero-byte write; nothing to add. Don't spin on it.
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(n)
    }

    fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let mut ov = OVERLAPPED { hEvent: self.event, ..Default::default() };
        let started = unsafe { WriteFile(self.pipe, Some(bytes), None, Some(&mut ov)) };
        let n = self.finish(&mut ov, started, Some(ANSWER_TIME))?;
        if n as usize == bytes.len() { Ok(()) } else { Err(io::Error::other("short write")) }
    }

    /// Wait for an overlapped operation (`limit` None: for ever); on time
    /// out it is cancelled.
    fn finish(&self, ov: &mut OVERLAPPED, started: windows::core::Result<()>, limit: Option<Duration>) -> io::Result<u32> {
        unsafe {
            if let Err(e) = started {
                if WIN32_ERROR::from_error(&e) != Some(ERROR_IO_PENDING) {
                    return Err(e.into());
                }
                let ms = limit.map_or(INFINITE, |d| d.as_millis().min(u32::MAX as u128 - 1) as u32);
                if WaitForSingleObject(self.event, ms) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(self.pipe, Some(ov));
                    let mut n = 0;
                    let _ = GetOverlappedResult(self.pipe, ov, &mut n, true);
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            let mut n = 0;
            GetOverlappedResult(self.pipe, ov, &mut n, false)?;
            Ok(n)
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
    fn the_pipe_name_is_per_user_and_session() {
        let (sid, session) = identity().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        let name = pipe_name(&sid, session);
        assert!(name.starts_with(r"\\.\pipe\Lumipane.Control.") && name.ends_with(&sid));
    }

    /// A server on a pipe of its own (not the real one, which a running
    /// Lumipane may hold), answering with what it was asked.
    fn test_server(tag: &str) -> (String, String) {
        let (sid, _) = identity().unwrap();
        let name = format!(r"\\.\pipe\Lumipane.ControlTest.{}.{tag}", std::process::id());
        let io = Io::create(&name, &sid).unwrap();
        // The name is taken now: a second server can't squat on it.
        assert!(Io::create(&name, &sid).is_err());
        std::thread::spawn(move || {
            io.run(|r| match r {
                Request::OpenUrl(u) if u.contains("fail") => Err("it failed".into()),
                Request::OpenUrl(u) => Ok(proto::done(format!("opened {u}"), serde_json::json!({ "url": u }))),
                Request::Screenshot(p) => Ok(proto::done(format!("saved {} 2x2", p.display()), serde_json::Value::Null)),
                _ => Err("not in this test".into()),
            })
        });
        (name, sid)
    }

    /// The answer's message, or the error.
    fn send(name: &str, sid: &str, line: &[u8]) -> Result<String, String> {
        exchange(name, sid, line, Duration::from_secs(5)).unwrap().map(|data| data["message"].as_str().unwrap().to_string())
    }

    #[test]
    fn requests_get_their_answers_over_the_pipe() {
        let (name, sid) = test_server("answers");
        let open = Request::OpenUrl("http://192.168.1.20:3000/".into()).encode().unwrap();
        assert_eq!(send(&name, &sid, open.as_bytes()), Ok("opened http://192.168.1.20:3000/".into()));
        assert_eq!(send(&name, &sid, b"open-url http://x/fail\r\n"), Err("it failed".into()));
        assert_eq!(send(&name, &sid, b"screenshot C:\\a b.png\n"), Ok("saved C:\\a b.png 2x2".into()));
    }

    #[test]
    fn garbage_gets_an_error_and_the_server_carries_on() {
        let (name, sid) = test_server("garbage");
        assert!(send(&name, &sid, b"\x00\x01\xff\n").is_err());
        assert!(send(&name, &sid, b"GET / HTTP/1.1\r\n").unwrap_err().contains("unknown request"));
        assert!(send(&name, &sid, &vec![b'a'; proto::MAX_LINE + 10]).unwrap_err().contains("too long"));
        // A terminal that connects and leaves without a word, or says half
        // a line and goes.
        for partial in [&b""[..], b"open-url http://x"] {
            let mut f = loop {
                match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
                    Ok(f) => break f,
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => unsafe {
                        let _ = WaitNamedPipeW(&HSTRING::from(&name), 5000);
                    },
                    Err(e) => panic!("{e}"),
                }
            };
            f.write_all(partial).unwrap();
            drop(f);
        }
        assert_eq!(send(&name, &sid, b"open-url http://x/\n"), Ok("opened http://x/".into()));
    }

    #[test]
    fn a_missing_pipe_is_reported_as_such() {
        let (sid, _) = identity().unwrap();
        let r = exchange(r"\\.\pipe\Lumipane.ControlTest.nobody-here", &sid, b"open-url http://x/\n", Duration::from_secs(1));
        assert!(matches!(r, Err(Failure::NoPipe)), "{r:?}");
    }

    #[test]
    fn a_pipe_of_someone_else_is_not_trusted() {
        let (name, _) = test_server("owner");
        // As if this user had another SID: the owner check refuses.
        let r = exchange(&name, "S-1-5-21-1-2-3-4", b"open-url http://x/\n", Duration::from_secs(5));
        assert!(matches!(&r, Err(Failure::Channel(e)) if e.contains("another user")), "{r:?}");
    }
}
