//! The experimental "minimize into the dock" animation: MacDock's Genie effect, run as a helper process.
//!
//! WHY A PROCESS OF ITS OWN. The effect is MacDock's `Genie.cs` (C#, WinForms), moved here almost unchanged: it keeps a
//! screen copy of the window, flies it into the dock icon on a layered window and restores it from the same copy. Rustyfiles
//! cannot link C#, so `tools/genie-helper` builds the helper and the dock starts it with the dock: `rustyfiles-genie.exe
//! --parent <pid>`. It is a personal experiment, not part of a release.
//!
//! WHO ANSWERS WHAT. The helper knows nothing about this dock. It asks two things over the message below, on its own thread,
//! while an effect starts:
//!
//! * the window's dock icon centre (screen px), from the same table the shell hook answers `HSHELL_GETMINRECT` with
//!   (`shellhook::set_min_targets`; the middle island tells it every time its rest layout changes);
//! * the island window to slide under (the top-level window at that icon, else the home dock's island).
//!
//! The dock also calls it before its own click actions: minimising a dock icon goes through the helper's stand-in (so the
//! window is never blank), and restoring one plays the flight out first and only then shows the window.
//!
//! WHO ACTIVATES A RESTORED WINDOW. The helper puts the window back without activating it, then posts `RustyfilesGenieRestored` to
//! the query window; this process, the one that received the user's click, brings the window forward exactly as it does for any
//! other click on an icon. An activation attempted by the helper is refused (it never received the click), and Windows answers it by
//! flashing the window's taskbar button — which the shell reports as `HSHELL_FLASH`, the same message an app asking for attention
//! sends, so the app's dock icon would show a notification dot that no application sent.
//!
//! WHERE IT IS. `RUSTYFILES_GENIE_HELPER` names the exe; with nothing there, `rustyfiles-genie.exe` next to the program, and
//! then `target/debug/../../tools/genie-helper/rustyfiles-genie.exe` for a build straight from the tree. Off entirely when the
//! exe is not there: nothing in the dock changes for anyone who has not built it.
//!
//! WHETHER IT RUNS. With the dock and only with the dock: the same process is started beside Explorer (`--dock`) and by the guard
//! as the shell at sign-in (`--shell`), and both play the effect. While the helper is up this process answers `HSHELL_GETMINRECT`
//! with TRUE (the attention window beside Explorer, the shell hook with no Explorer), so Windows drops its own minimize flight
//! instead of playing it under the effect. Nothing happens when the exe is not there: the native animation stays.
//!
//! NOT PART OF THE SHELL HAND-OFF, AND NO SETTING. The helper leaves Windows' own animations alone except for the windows it
//! calms (`DWMWA_TRANSITIONS_FORCEDISABLED`, one at a time), and it exits with the dock process (`--parent`).

use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static STARTED: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false); // the dock is ending: the watch thread must not start the helper again
static HELPER: Mutex<Option<Child>> = Mutex::new(None);
/// The middle island window of each dock, by `MonId` code: where a string of the effect slides under.
static DOCKS: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());

fn query_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("RustyfilesGenieQuery")) })
}

fn request_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("RustyfilesGenieRequest")) })
}

/// Posted by the helper once a restored window is on screen but not activated (see the module comment): the dock brings it forward.
fn restored_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("RustyfilesGenieRestored")) })
}

/// The helper's exe: the environment variable, else next to this program, else the tree's tools folder (a `cargo run` build).
fn helper_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RUSTYFILES_GENIE_HELPER") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let beside = dir.join("rustyfiles-genie.exe");
    if beside.is_file() {
        return Some(beside);
    }
    let tree = dir.join("..").join("..").join("tools").join("genie-helper").join("rustyfiles-genie.exe");
    tree.is_file().then_some(tree)
}

/// Starts the helper (once) and the window that answers its questions. Nothing happens when the exe is not built.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    if std::env::var("RUSTYFILES_GENIE").is_ok_and(|v| v.trim() == "0") {
        log::info!("genie: RUSTYFILES_GENIE=0: the effect stays off");
        return;
    }
    let Some(path) = helper_path() else {
        log::info!("genie: no rustyfiles-genie.exe (build tools/genie-helper, or set RUSTYFILES_GENIE_HELPER); the native minimize animation stays");
        return;
    };
    // The helper is the minimize animation from now on: Windows' own flight would play under it. Beside Explorer the dock's
    // attention window answers `HSHELL_GETMINRECT` with TRUE, and with no Explorer this process's shell hook does.
    crate::dock::attention::genie_owns_minimize(true);
    crate::shellhost::shellhook::genie_owns_minimize(true);
    spawn_query_window();
    launch_helper(&path);
    // The helper is a program of its own (MacDock's C#): if it dies, every effect would stop without a word. Watch it, and
    // start it again. (It also unwinds what the dead one left behind when it installs.)
    let watched = path.clone();
    let _ = std::thread::Builder::new().name("rf-genie-watch".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if STOPPED.load(Ordering::SeqCst) {
                return;
            }
            if helper_window().is_invalid() {
                log::warn!("genie: the helper is gone (it crashed); starting it again");
                *HELPER.lock().unwrap_or_else(|p| p.into_inner()) = None;
                launch_helper(&watched);
            }
        }
    });
}

fn launch_helper(path: &std::path::Path) {
    match std::process::Command::new(path).arg("--parent").arg(std::process::id().to_string()).spawn() {
        Ok(child) => {
            log::info!("genie: helper started: {}", path.display());
            *HELPER.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);
        }
        Err(e) => log::warn!("genie: the helper could not start ({}): {e}", path.display()),
    }
}

/// Stops the helper (the dock is ending, or it was reloaded off).
pub fn stop() {
    STOPPED.store(true, Ordering::SeqCst);
    // Windows' own flight is the one seen again once the helper is gone.
    crate::dock::attention::genie_owns_minimize(false);
    crate::shellhost::shellhook::genie_owns_minimize(false);
    let child = HELPER.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(mut child) = child {
        // Ask it to put back what it changed (windows it calmed, the session's animation switch), as MacDock's Uninstall does.
        let helper = helper_window();
        if !helper.is_invalid() {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW};
            let mut answer = 0usize;
            unsafe { SendMessageTimeoutW(helper, request_message(), WPARAM(3), LPARAM(0), SMTO_ABORTIFHUNG, 4000, Some(&mut answer)) };
        }
        // Then make sure it is gone (a hung helper must not outlive the dock).
        let _ = child.kill();
        let _ = child.wait();
        log::info!("genie: helper stopped");
    }
    DOCKS.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

/// The middle island window of the dock on `mon` (an `isize`: the rest of rf-win's window handles). 0: that dock is gone.
pub fn set_dock(mon: u32, hwnd: isize) {
    let mut docks = DOCKS.lock().unwrap_or_else(|p| p.into_inner());
    docks.retain(|(m, _)| *m != mon);
    if hwnd != 0 {
        docks.push((mon, hwnd));
    }
}

fn helper_window() -> windows::Win32::Foundation::HWND {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    use windows::core::{PCWSTR, w};
    // By title, not class: the helper's window is a WinForms window (its class name is WinForms' own).
    unsafe { FindWindowW(PCWSTR::null(), w!("rustyfiles genie helper")) }.ok().filter(|h| !h.is_invalid()).unwrap_or_default()
}

fn request(op: usize, hwnd: isize) -> bool {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW};
    let helper = helper_window();
    if helper.is_invalid() {
        return false;
    }
    let mut answer = 0usize;
    let sent = unsafe { SendMessageTimeoutW(helper, request_message(), WPARAM(op), LPARAM(hwnd), SMTO_ABORTIFHUNG, 2000, Some(&mut answer)) };
    sent.0 != 0 && answer != 0
}

/// Whether the helper took this window's minimize (it plays the effect and minimizes it itself). False: the caller minimizes.
pub fn try_minimize(hwnd: isize) -> bool {
    if hwnd == 0 || helper_window().is_invalid() {
        return false;
    }
    request(1, hwnd)
}

/// Turns around the effect still in flight for `hwnd` (a click that lands while the minimize or restore is running). True when
/// the helper took the click; the caller then does nothing else.
pub fn toggle(hwnd: isize) -> bool {
    if hwnd == 0 || helper_window().is_invalid() {
        return false;
    }
    request(4, hwnd)
}

/// Whether the helper took this window's restore (it flies the copy out and restores the window itself). False: the caller
/// restores it now. Only a minimized window is taken.
pub fn try_restore(hwnd: isize) -> bool {
    if hwnd == 0 || helper_window().is_invalid() {
        return false;
    }
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    let iconic = unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(h) }.as_bool();
    iconic && request(2, hwnd)
}

/// The hidden window the helper asks, on a thread of its own (the message loop answers `FindWindow` and the two questions).
fn spawn_query_window() {
    let _ = query_message();
    let _ = restored_message();
    if let Err(e) = std::thread::Builder::new().name("rf-genie-query".into()).spawn(run_query_window) {
        log::warn!("genie: the query window thread did not start: {e}");
    }
}

fn run_query_window() {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, MSG, RegisterClassExW, TranslateMessage, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::w;
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class = w!("RustyfilesGenieQueryWnd");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(query_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = match CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("genie: the query window: {e}");
                return;
            }
        };
        log::info!("genie: query window ready ({:#x})", hwnd.0 as isize);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn query_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
    if msg == restored_message() {
        // The helper has the window back on screen without activating it; the click that started the restore came to this
        // process, so it takes the foreground here (the path every other click on an icon uses). Never let the helper try it
        // from there: Windows refuses and flashes the window's taskbar button, which reads as a notification.
        let target = lp.0 as isize;
        if target != 0 {
            let _ = std::thread::Builder::new().name("rf-genie-activate".into()).spawn(move || super::launch::activate(target));
        }
        return LRESULT(0);
    }
    if msg != query_message() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let target = wp.0 as isize;
    let answer = match lp.0 {
        0 => match crate::shellhost::shellhook::target_point(target) {
            Some((x, y)) => ((x as i64) << 32) | (y as u32 as i64),
            None => 0,
        },
        1 => dock_for(target) as i64,
        _ => 0,
    };
    LRESULT(answer as isize)
}

/// The island window a window's effect slides under: the island at its dock icon when that is one of this process's
/// windows, else the middle island on the window's monitor, else any island. It MUST be one of ours: the effect's layer
/// is stacked just below it, and under an ordinary window (the desktop, an app that happens to be at that point) the layer
/// would leave the topmost band and other windows would paint over the animation.
fn dock_for(target: isize) -> isize {
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetWindowThreadProcessId, WindowFromPoint};
    if target != 0
        && let Some((x, y)) = crate::shellhost::shellhook::target_point(target)
    {
        let under = unsafe { WindowFromPoint(POINT { x, y }) };
        if !under.is_invalid() {
            let root = unsafe { GetAncestor(under, GA_ROOT) };
            let mut pid = 0u32;
            if !root.is_invalid() {
                unsafe { GetWindowThreadProcessId(root, Some(&mut pid)) };
            }
            if pid != 0 && pid == std::process::id() {
                return root.0 as isize;
            }
        }
    }
    let mon = if target != 0 { unsafe { MonitorFromWindow(HWND(target as *mut _), MONITOR_DEFAULTTONEAREST) } } else { Default::default() };
    let docks = DOCKS.lock().unwrap_or_else(|p| p.into_inner());
    let own = |h: isize| !mon.0.is_null() && unsafe { MonitorFromWindow(HWND(h as *mut _), MONITOR_DEFAULTTONEAREST) } == mon;
    docks.iter().find(|(_, h)| own(*h)).or_else(|| docks.iter().min_by_key(|(m, _)| *m)).map_or(0, |(_, h)| *h)
}
