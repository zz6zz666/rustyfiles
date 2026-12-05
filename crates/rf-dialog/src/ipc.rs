//! Inside the calling app: hand the request to rustyfiles and wait for the answer without
//! freezing the app (its messages keep being pumped while the user picks).

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HMODULE, HWND, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ASFW_ANY, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};
use windows::core::{HSTRING, PCWSTR};

use crate::proto::{PickEvent, PickUpdate, Request, Response};

/// How long rustyfiles may take to pick up the request (a cold start is well under a second).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The folder this DLL was loaded from (rustyfiles.exe sits next to it).
fn own_dir() -> Option<PathBuf> {
    unsafe {
        let mut m = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(own_dir as *const c_void as *const u16),
            &mut m,
        )
        .ok()?;
        let mut buf = vec![0u16; 32768];
        let n = GetModuleFileNameW(Some(m), &mut buf) as usize;
        if n == 0 {
            return None;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..n])).parent().map(|p| p.to_path_buf())
    }
}

/// Whether this process runs elevated. An elevated host's picker cannot hand its request to a
/// running rustyfiles of another integrity: Everything's Open dialog waited the full connect
/// timeout and fell back to Windows' dialog. Such a picker gets an instance of its own.
fn elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits for `event` while dispatching the thread's messages. `false` on timeout or WM_QUIT.
fn pump_until(event: HANDLE, timeout: Option<Duration>) -> bool {
    let start = Instant::now();
    loop {
        let left = timeout.map(|t| t.saturating_sub(start.elapsed()));
        if left == Some(Duration::ZERO) {
            return false;
        }
        let ms = left.map_or(u32::MAX, |l| l.as_millis().min(u32::MAX as u128 - 1) as u32);
        let r = unsafe { MsgWaitForMultipleObjectsEx(Some(&[event]), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if r == WAIT_OBJECT_0 {
            return true;
        }
        if r.0 == WAIT_OBJECT_0.0 + 1 {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        // the app is quitting: give the message back and stop waiting
                        PostQuitMessage(msg.wParam.0 as i32);
                        return false;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            continue;
        }
        return false; // timeout or failure
    }
}

/// Takes back an overlapped operation on `pipe` that is still running, and waits until the system is done with `ov` (and with the
/// buffer it was given). Call it before `ov` or its buffer goes out of scope with the operation unfinished.
///
/// WHY (issue 1126, a private review: "on ConnectNamedPipe timeout or WM_QUIT, pick()/io() return without calling CancelIoEx +
/// GetOverlappedResult(..., true)"). A pending read, write or connect keeps the addresses it was given; returning from the
/// function that owns them on a timeout or on the app's WM_QUIT left the kernel free to write into a stack that was already reused,
/// inside the app that asked for the dialog. Cancelled and waited for, nothing is written after the return.
fn abandon(pipe: HANDLE, ov: &OVERLAPPED) {
    let mut n = 0u32;
    // SAFETY: `ov` is the OVERLAPPED of the operation started on `pipe`; both outlive these two calls, and the wait returns only once
    // the system no longer uses them
    unsafe {
        let _ = CancelIoEx(pipe, Some(ov));
        let _ = GetOverlappedResult(pipe, ov, &mut n, true);
    }
}

/// Overlapped read/write of exactly `buf.len()` bytes, pumping messages meanwhile.
fn io(pipe: HANDLE, event: HANDLE, buf: &mut [u8], write: bool) -> bool {
    let mut done = 0usize;
    while done < buf.len() {
        let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
        let mut n = 0u32;
        let r = unsafe {
            if write {
                WriteFile(pipe, Some(&buf[done..]), Some(&mut n), Some(&mut ov))
            } else {
                ReadFile(pipe, Some(&mut buf[done..]), Some(&mut n), Some(&mut ov))
            }
        };
        match r {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if !pump_until(event, None) {
                    // (the app is quitting, or the wait failed: the read or write still holds `ov` and `buf`, see `abandon`)
                    abandon(pipe, &ov);
                    return false;
                }
                if unsafe { GetOverlappedResult(pipe, &ov, &mut n, false) }.is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if n == 0 {
            return false;
        }
        done += n as usize;
    }
    true
}

/// 128 bits no other program can guess, for the pipe's name (a private security report: a name of the app's process id and a counter
/// could be guessed, and another program connected first to hand the app a forged answer).
fn unguessable() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = |salt: u64| {
        // (each RandomState has keys of its own, drawn from the system's random source)
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.finish()
    };
    format!("{:016x}{:016x}", half(1), half(2))
}

/// The image of the process at the other end of `pipe`, when it can be asked.
fn client_image(pipe: HANDLE) -> Option<PathBuf> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let mut pid = 0u32;
    unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }.ok()?;
    let h = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    // (a sidecar can name the picker with `.` components or another spelling: compare the
    // canonical paths, and by name when one of them no longer exists)
    let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (a, b) = (canon(a), canon(b));
    a.to_string_lossy().trim_start_matches(r"\\?\").eq_ignore_ascii_case(b.to_string_lossy().trim_start_matches(r"\\?\"))
}

/// Asks rustyfiles. `None`: it couldn't be reached or broke off (the caller shows Windows'
/// own dialog instead). While the picker is open, `on_event` is called for each action it reports;
/// `set_update` hands the caller the pipe's other direction, so the app's setters can reach the
/// picker (an old picker never sends events: its request has no controls).
pub fn pick(
    req: &mut Request,
    owner: HWND,
    before_request: impl FnOnce(&mut Request) -> bool,
    mut set_update: impl FnMut(Option<isize>),
    mut on_event: impl FnMut(PickEvent),
) -> Option<Response> {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!(r"\\.\pipe\rustyfiles-pick-{}-{}-{}", unsafe { GetCurrentProcessId() }, N.fetch_add(1, Ordering::Relaxed), unguessable());
    // Where the sidecar file says (the registered copy, and the tests' stand-in), else next to
    // the DLL (a dev build). The explicit sidecar wins: a test binary in `target\...\deps` sits
    // beside cargo's hard link of the real `rustyfiles.exe`.
    let dir = own_dir()?;
    let exe = std::fs::read_to_string(dir.join("rustyfiles-exe.txt"))
        .ok()
        .map(|s| {
            // (a sidecar may name it relative to the DLL: resolve against the DLL's folder)
            let p = PathBuf::from(s.trim());
            if p.is_absolute() { p } else { dir.join(p) }
        })
        .filter(|p| p.exists())
        .or_else(|| Some(dir.join("rustyfiles.exe")).filter(|p| p.exists()));
    let Some(exe) = exe else {
        crate::log(&format!("pick: no rustyfiles.exe found from {}", dir.display()));
        return None;
    };
    unsafe {
        let pipe = Handle(
            // (the first and only instance of the name, and not from another PC)
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 << 10,
                64 << 10,
                0,
                None,
            ),
        );
        if pipe.0.is_invalid() {
            return None;
        }
        // The other direction (what the app changes while the dialog is open) is a pipe of its
        // own: a blocking read and a write on one pipe object serialize, and the picker's first
        // write after a click waited for the reader thread's pending read (the window froze).
        let update_name = format!("{name}-u");
        let update = Handle(CreateNamedPipeW(
            &HSTRING::from(update_name.as_str()),
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 << 10,
            64 << 10,
            0,
            None,
        ));
        let event = Handle(CreateEventW(None, true, false, None).ok()?);
        // rustyfiles' window has to come to the front over this app
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let mut command = std::process::Command::new(&exe);
        command.args(["--pick", &name]);
        // an elevated host cannot hand the pick to the running, lower-integrity instance
        if elevated() {
            command.env("RUSTYFILES_MULTI_INSTANCE", "1");
        }
        // A DLL registered straight from a build tree (`target\release`): the picker must be this
        // build, not the installed one a fresh launch would forward to (and the pipe's other end
        // would not be this exe). An installed DLL and app always come as one version.
        if dir.components().any(|c| c.as_os_str().eq_ignore_ascii_case("target")) {
            command.env("RUSTYFILES_MULTI_INSTANCE", "1");
        }
        if let Err(e) = command.spawn() {
            crate::log(&format!("pick: can't start {}: {e}", exe.display()));
            return None;
        }

        let mut ov = OVERLAPPED { hEvent: event.0, ..Default::default() };
        match ConnectNamedPipe(pipe.0, Some(&mut ov)) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if !pump_until(event.0, Some(CONNECT_TIMEOUT)) {
                    crate::log("pick: rustyfiles didn't connect");
                    // (the connect still holds `ov` on this stack, see `abandon`)
                    abandon(pipe.0, &ov);
                    return None;
                }
            }
            Err(_) => return None,
        }
        let _ = owner;
        // only rustyfiles itself may answer (a private security report: another program that connected first could hand the app a
        // forged answer)
        match client_image(pipe.0) {
            Some(img) if same_file(&img, &exe) => {}
            other => {
                crate::log(&format!("pick: the pipe's other end is not rustyfiles ({:?}); Windows' dialog instead", other));
                return None;
            }
        }
        // The app's opening events run only once the picker is really there: if they end the
        // dialog, or if the picker could not start, Windows' dialog (if any) is shown without a
        // second round of events. The events may set what goes in the request.
        if !before_request(req) {
            crate::log("pick: the opening events ended the dialog; request not sent");
            return None;
        }
        let mut out = Vec::new();
        crate::proto::write_msg(&mut out, req).ok()?;
        crate::log("pick: request written");
        if !io(pipe.0, event.0, &mut out, true) {
            crate::log("pick: the request did not go through");
            return None;
        }
        // The picker opens this one right after reading the request; a picker that does not
        // know it (an older build) simply takes none of the updates.
        let mut update_connected = false;
        if !update.0.is_invalid() {
            let ev = Handle(CreateEventW(None, true, false, None).ok()?);
            let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            match ConnectNamedPipe(update.0, Some(&mut ov)) {
                Ok(()) => update_connected = true,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => update_connected = true,
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    if pump_until(ev.0, Some(Duration::from_secs(2))) {
                        let mut n = 0u32;
                        update_connected = GetOverlappedResult(update.0, &ov, &mut n, false).is_ok();
                    }
                }
                Err(_) => {}
            }
        }
        crate::log(&format!("pick: update pipe connected: {update_connected}"));
        set_update(update_connected.then_some(update.0.0 as isize));
        crate::log("pick: reading the picker");
        let answer = (|| -> Option<Response> {
            loop {
                crate::log("pick: waiting for a frame");
                let mut len = [0u8; 4];
                if !io(pipe.0, event.0, &mut len, false) {
                    crate::log("pick: the answer didn't arrive (pipe closed)");
                    return None;
                }
                let n = u32::from_le_bytes(len);
                if n > 16 << 20 {
                    return None;
                }
                let mut body = vec![0u8; n as usize];
                if !io(pipe.0, event.0, &mut body, false) {
                    return None;
                }
                let value: serde_json::Value = serde_json::from_slice(&body).ok()?;
                // While the dialog is open the picker reports actions; the last frame is the answer.
                if value.get("event").is_some() {
                    crate::log(&format!("pick: event frame of {} bytes", body.len()));
                    if let Ok(event) = serde_json::from_value::<PickEvent>(value) {
                        on_event(event);
                    }
                    continue;
                }
                crate::log(&format!("pick: answer of {} bytes", body.len()));
                return serde_json::from_value::<Response>(value).ok();
            }
        })();
        set_update(None);
        answer
    }
}

/// One update frame to the picker, for a setter the app calls while the dialog is open. `pipe`
/// is the session's handle (see [`pick`]); a failed write only means the picker is gone.
pub fn write_update(pipe: isize, update: &PickUpdate) {
    crate::log("pick: writing an update");
    let handle = HANDLE(pipe as *mut c_void);
    let Ok(body) = serde_json::to_vec(update) else { return };
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    let Ok(event) = (unsafe { CreateEventW(None, true, false, None) }) else { return };
    let ok = io(handle, event, &mut frame, true);
    unsafe {
        let _ = CloseHandle(event);
    }
    if !ok {
        crate::log("pick: an update to the picker did not go through");
    }
}
