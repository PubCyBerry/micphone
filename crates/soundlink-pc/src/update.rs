//! Gets new releases from GitHub over WinHTTP and replaces the running executable with them.
//!
//! Windows does not let a running executable be deleted or overwritten, but it can be renamed. The new file
//! takes over the path, so the shortcut, the startup entry and the firewall rule stay valid.

use core::ffi::c_void;
use core::ptr::{null, null_mut};
use std::io::{self, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use soundlink_core::crypto::sha256;
use soundlink_core::update::{Release, Status, Task, Updates, DOWNLOAD_URL, LATEST_URL, MAX_BYTES, USER_AGENT};

const FILE: &str = "soundlink-pc.exe";
/// Tells the new version that it replaces one that is about to end.
pub const UPDATED_ARG: &str = "--updated";

/// A phone that connects again after a restart takes a few seconds, so a minute without one is enough.
static UPDATES: Mutex<Updates> = Mutex::new(Updates::new(60));
/// Neither a phone nor an open window needs the app.
static UNUSED: AtomicBool = AtomicBool::new(false);
static IN_TRAY: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
static REPLACED: AtomicBool = AtomicBool::new(false);

fn updates() -> MutexGuard<'static, Updates> {
    UPDATES.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

pub fn status() -> Status {
    updates().status
}

/// Starts what is due without the user. `automatic` allows to install while nobody uses the app.
pub fn follow(automatic: bool, in_tray: bool, connected: bool) {
    let unused = in_tray && !connected;
    UNUSED.store(unused, Ordering::Relaxed);
    IN_TRAY.store(in_tray, Ordering::Relaxed);
    let task = updates().due(now(), automatic && unused);
    run(task, false);
}

/// Checks, or installs what was found.
pub fn press() {
    let task = updates().press();
    run(task, true);
}

/// Whether a step the user asked for has failed since the last call.
pub fn take_failure() -> bool {
    FAILED.swap(false, Ordering::Relaxed)
}

/// Whether the new version has started and waits for this one to end.
pub fn is_replaced() -> bool {
    REPLACED.load(Ordering::Relaxed)
}

fn run(task: Option<Task>, asked: bool) {
    let Some(task) = task else { return };
    let spawned = thread::Builder::new().name("soundlink-update".into()).spawn(move || {
        let told = match task {
            Task::Check => {
                let answer = fetch(LATEST_URL, 1 << 20, |_| ()).ok();
                let newest = answer.and_then(|json| Release::parse(&String::from_utf8_lossy(&json), FILE));
                updates().checked(newest, now())
            }
            Task::Install(release) => match install(&release, asked) {
                Ok(()) => {
                    REPLACED.store(true, Ordering::Relaxed);
                    false
                }
                Err(_) => updates().failed(now()),
            },
        };
        FAILED.fetch_or(told, Ordering::Relaxed);
    });
    if spawned.is_err() {
        updates().failed(now());
    }
}

fn install(release: &Release, asked: bool) -> io::Result<()> {
    let url = format!("{DOWNLOAD_URL}/v{}/{FILE}", release.version);
    let exe = fetch(&url, release.size as usize, |bytes| {
        updates().received(bytes);
    })?;
    if sha256(&[&exe]) != release.sha256 || !exe.starts_with(b"MZ") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // A phone may have connected during the download.
    if !asked && !UNUSED.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    updates().installing();
    let path = std::env::current_exe()?;
    replace(&path, &exe)?;
    start_or_restore(&path, start_new_version)
}

fn replaced_path(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

fn replace(exe: &Path, bytes: &[u8]) -> io::Result<()> {
    let (new, old) = (exe.with_extension("new"), replaced_path(exe));
    let mut file = std::fs::File::create(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old)?;
    std::fs::rename(&new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe);
    })
}

/// Runs `start` a few times, because a virus scanner can hold on to a new file. Puts the replaced executable
/// back when nothing helps, so that Windows does not find a broken one at the next sign-in.
fn start_or_restore(exe: &Path, start: impl Fn() -> io::Result<()>) -> io::Result<()> {
    const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });
    for _ in 0..4 {
        if start().is_ok() {
            return Ok(());
        }
        thread::sleep(PAUSE);
    }
    start().inspect_err(|_| {
        let _ = std::fs::rename(replaced_path(exe), exe);
    })
}

/// Starts the new version with the arguments of this one. It waits in `finish` until this one has ended.
fn start_new_version() -> io::Result<()> {
    let in_tray = IN_TRAY.load(Ordering::Relaxed);
    let args = std::env::args().skip(1).filter(|a| a != UPDATED_ARG && a != "--tray");
    let mode = [UPDATED_ARG, "--tray"].into_iter().take(1 + in_tray as usize);
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const SEM_FAILCRITICALERRORS: u32 = 1;
    // Windows would otherwise open a window about a file that it cannot run, and wait for an answer.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, null_mut()) };
    Command::new(std::env::current_exe()?)
        .args(args)
        .args(mode)
        .creation_flags(CREATE_NO_WINDOW)
        // The window has given up its console, and the handles left over from it can no longer be passed on.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// Removes the replaced executable, which only works once it has ended.
pub fn finish() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = replaced_path(&exe);
    for _ in 0..100 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn SetThreadErrorMode(mode: u32, old: *mut u32) -> i32;
}

#[link(name = "winhttp")]
#[allow(non_snake_case)]
extern "system" {
    fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> *mut c_void;
    fn WinHttpSetTimeouts(handle: *mut c_void, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
    fn WinHttpConnect(session: *mut c_void, server: *const u16, port: u16, reserved: u32) -> *mut c_void;
    fn WinHttpOpenRequest(
        connection: *mut c_void, verb: *const u16, path: *const u16, version: *const u16, referrer: *const u16,
        accept: *const *const u16, flags: u32,
    ) -> *mut c_void;
    fn WinHttpSendRequest(
        request: *mut c_void, headers: *const u16, headers_len: u32, body: *const c_void, body_len: u32, total: u32,
        context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        request: *mut c_void, what: u32, name: *const u16, out: *mut c_void, len: *mut u32, index: *mut u32,
    ) -> i32;
    fn WinHttpReadData(request: *mut c_void, out: *mut c_void, len: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> io::Result<Self> {
        if raw.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(raw)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn ok(result: i32) -> io::Result<()> {
    if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Downloads at most `limit` bytes from an `https` address. WinHTTP checks the certificate, follows
/// redirects only to `https` and uses the proxy of Windows. `progress` gets the number of bytes so far.
fn fetch(url: &str, limit: usize, progress: impl Fn(usize)) -> io::Result<Vec<u8>> {
    const AUTOMATIC_PROXY: u32 = 4;
    const HTTPS_PORT: u16 = 443;
    const SECURE: u32 = 0x0080_0000;
    const STATUS_CODE_AS_NUMBER: u32 = 19 | 0x2000_0000;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (host, path) = url.strip_prefix("https://").and_then(|u| u.split_once('/')).ok_or(io::ErrorKind::InvalidInput)?;
    unsafe {
        let session = Handle::new(WinHttpOpen(wide(USER_AGENT).as_ptr(), AUTOMATIC_PROXY, null(), null(), 0))?;
        ok(WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000))?;
        let connection = Handle::new(WinHttpConnect(session.0, wide(host).as_ptr(), HTTPS_PORT, 0))?;
        let (verb, path) = (wide("GET"), wide(&format!("/{path}")));
        let request =
            WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), SECURE);
        let request = Handle::new(request)?;
        ok(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        ok(WinHttpReceiveResponse(request.0, null_mut()))?;
        let (mut code, mut len) = (0u32, 4u32);
        let out = (&mut code as *mut u32).cast();
        ok(WinHttpQueryHeaders(request.0, STATUS_CODE_AS_NUMBER, null(), out, &mut len, null_mut()))?;
        if code != 200 {
            return Err(io::Error::other(format!("HTTP {code}")));
        }
        let mut body = Vec::new();
        let mut chunk = vec![0u8; 64 << 10];
        loop {
            let mut read = 0;
            ok(WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read))?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > limit.min(MAX_BYTES) {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            progress(body.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_and_the_old_one_kept_until_the_restart() {
        let dir = std::env::temp_dir().join(format!("soundlink-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, "1").unwrap();
        for next in ["2", "3"] {
            replace(&exe, next.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), next);
        }
        assert_eq!(std::fs::read_to_string(replaced_path(&exe)).unwrap(), "2");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_file(&exe).unwrap();
        assert!(replace(&exe, b"4").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_version_that_does_not_start_is_undone() {
        let dir = std::env::temp_dir().join(format!("soundlink-restore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        let tries = std::cell::Cell::new(0);
        let start = |works_at: u32| {
            std::fs::write(&exe, "1").unwrap();
            replace(&exe, b"2").unwrap();
            tries.set(0);
            let result = start_or_restore(&exe, || {
                tries.set(tries.get() + 1);
                if tries.get() < works_at { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(()) }
            });
            (result.is_ok(), tries.get(), std::fs::read_to_string(&exe).unwrap())
        };
        assert_eq!(start(1), (true, 1, "2".into()));
        assert_eq!(start(5), (true, 5, "2".into()));
        assert_eq!(start(6), (false, 5, "1".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_https_addresses_are_fetched() {
        for url in ["http://example.com/a", "file:///c:/a", "example.com"] {
            assert_eq!(fetch(url, 10, |_| ()).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }
}
