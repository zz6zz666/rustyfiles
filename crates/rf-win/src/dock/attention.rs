//! Which windows are asking for attention: the dock puts a dot on their app's icon until they are switched to.
//!
//! WHY (on the rustyfiles Discord: "it's hard to see when I get a notification. I'd love it if (1) or a dot could appear over the
//! application itself, so if I get a DM from discord I can see it"). A program that wants the user (Discord on a direct message, a
//! chat, a finished download) calls `FlashWindowEx`, and Windows' taskbar lights the program's button until the window is used. The
//! dock did not hear it.
//!
//! HOW. Windows tells every window registered with `RegisterShellHookWindow` (the message `RegisterWindowMessage("SHELLHOOK")`) about
//! it: `wParam = HSHELL_FLASH` with the window in `lParam`, and `HSHELL_WINDOWACTIVATED` / `HSHELL_RUDEAPPACTIVATED` when a window
//! comes to the front, `HSHELL_WINDOWDESTROYED` when it is gone. This works beside Explorer (it is told the same; nothing is taken from
//! it). A hidden window on a thread of its own listens for the life of the process and keeps the set of windows that flashed and have
//! not been brought forward since.
//!
//! THE TASKBAR THE DOCK HIDES. While Explorer's taskbar is hidden (`shell_hide_taskbar`), the place Windows would fly a minimized
//! window to is the button's, which is not on screen. For that time [`suppress_min_rect`] makes this hook answer `HSHELL_GETMINRECT`
//! with TRUE: a third-party answer cannot move that flight (its rectangle is ignored), but TRUE makes Windows drop it, so the window
//! fades instead of flying to a button nobody can see. It is not done while another shell owns the shell window, and it is put back
//! when Explorer's taskbar returns. The same answer is given while the genie helper plays the dock's own minimize effect, so that
//! Windows' flight does not show under it (with no Explorer that answer comes from this process's shell hook instead).
//!
//! ONLY THE SHELL'S OWN EVENTS. The dock's own work (minimizing, restoring, bringing a window forward) is not written into this set:
//! a dot appears when the shell reports a flash and goes when the shell reports the window activated or destroyed, nothing else. The
//! shell does not say who asked for a flash, so a guess at the click time (ignore this window for a while, drop its dot now) would
//! swallow real notifications and lose real dots; the dock's own actions are kept from causing a flash at all instead.
//!
//! NOT HEARD: the number badge Discord sets on its taskbar button (`ITaskbarList3::SetOverlayIcon`) goes to Explorer's taskbar alone.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::shellhost::appcmd::{Shell, shell_now};

const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_WINDOWACTIVATED: usize = 4;
const HSHELL_GETMINRECT: usize = 5;
const HSHELL_RUDEAPPACTIVATED: usize = 0x8004;
const HSHELL_FLASH: usize = 0x8006;

static WANTING: Mutex<Option<HashSet<isize>>> = Mutex::new(None);
static STARTED: OnceLock<()> = OnceLock::new();
static NOTIFY: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
/// Turned on while the dock hides Explorer's taskbar (see [`suppress_min_rect`]).
static SUPPRESS_MIN_RECT: AtomicBool = AtomicBool::new(false);
/// Turned on while the genie helper plays the minimize effect (see [`genie_owns_minimize`]).
static GENIE_MINIMIZE: AtomicBool = AtomicBool::new(false);

/// What one shell message does to the set of windows that want attention; `true` when the set changed. `foreground` is the window in
/// front when the message came: a window that flashes while it is in front is already seen.
pub fn apply(set: &mut HashSet<isize>, code: usize, hwnd: isize, foreground: isize) -> bool {
    match code {
        HSHELL_FLASH if hwnd != 0 && hwnd != foreground => set.insert(hwnd),
        HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED | HSHELL_WINDOWDESTROYED => set.remove(&hwnd),
        _ => false,
    }
}

/// Does window `hwnd` want attention?
pub fn wants(hwnd: isize) -> bool {
    WANTING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&hwnd))
}

/// While Explorer's taskbar is hidden: answer `HSHELL_GETMINRECT` with TRUE so that Windows drops the minimize flight
/// instead of flying the window to a button nobody can see. False: Explorer's own answer is used again.
pub fn suppress_min_rect(on: bool) {
    SUPPRESS_MIN_RECT.store(on, Ordering::Relaxed);
}

/// While the genie helper plays the minimize effect (experimental; `genie.rs`): answer `HSHELL_GETMINRECT` with TRUE so that
/// Windows drops its own flight and only the helper's animation is seen. False: the native flight is the one seen.
pub fn genie_owns_minimize(on: bool) {
    GENIE_MINIMIZE.store(on, Ordering::Relaxed);
}

/// Starts listening (once per process; later calls do nothing). `changed` is called on the listener's thread whenever a window starts
/// or stops wanting attention.
pub fn start(changed: impl Fn() + Send + Sync + 'static) {
    if STARTED.set(()).is_err() {
        return;
    }
    let _ = NOTIFY.set(Box::new(changed));
    if let Err(e) = std::thread::Builder::new().name("rf-dock-attention".into()).spawn(run) {
        log::warn!("dock: cannot listen for windows that ask for attention: {e}");
    }
}

fn message_id() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("SHELLHOOK")) })
}

fn run() {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetMessageW, MSG, RegisterClassExW, RegisterShellHookWindow, TranslateMessage, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::w;
    let _ = message_id();
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class = w!("RustyfilesDockAttention");
        let wc = WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassExW(&wc);
        let hwnd = match CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(hinst.into()), None) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("dock: the attention window: {e}");
                return;
            }
        };
        if !RegisterShellHookWindow(hwnd).as_bool() {
            log::warn!("dock: RegisterShellHookWindow failed; no dots for windows that ask for attention");
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: windows::Win32::Foundation::HWND, msg: u32, wp: windows::Win32::Foundation::WPARAM, lp: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetForegroundWindow, GetWindowRect, SHELLHOOKINFO};
    if msg != message_id() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    if wp.0 == HSHELL_GETMINRECT && (SUPPRESS_MIN_RECT.load(Ordering::Relaxed) || GENIE_MINIMIZE.load(Ordering::Relaxed)) && shell_now() == Shell::Explorer {
        // Explorer's taskbar is hidden, or the genie helper is flying the window itself: the rectangle Windows would use is
        // the hidden button's place. A third-party rectangle is ignored, but TRUE stops the native flight, so the window
        // fades instead of flying there (or does not fly twice). The window's own rectangle goes in so that an untouched
        // buffer is not left; DWM ignores it in practice.
        unsafe {
            let info = &mut *(lp.0 as *mut SHELLHOOKINFO);
            let _ = GetWindowRect(info.hwnd, &mut info.rc);
        }
        return LRESULT(1);
    }
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    let changed = {
        let mut guard = WANTING.lock().unwrap_or_else(|e| e.into_inner());
        apply(guard.get_or_insert_with(HashSet::new), wp.0, lp.0, front)
    };
    if changed {
        if wp.0 == HSHELL_FLASH {
            log::debug!("dock: window {:#x} asks for attention", lp.0);
        }
        if let Some(f) = NOTIFY.get() {
            f();
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_wants_attention_from_its_flash_until_it_comes_to_the_front_or_goes() {
        let mut s = HashSet::new();
        assert!(apply(&mut s, HSHELL_FLASH, 10, 99), "a window in the back flashes");
        assert!(!apply(&mut s, HSHELL_FLASH, 10, 99), "it flashes again: nothing new");
        assert!(!apply(&mut s, HSHELL_FLASH, 20, 20), "one that flashes while in front is already seen");
        assert!(!apply(&mut s, 6, 10, 99), "a plain redraw changes nothing");
        assert!(s.contains(&10) && !s.contains(&20));
        assert!(!apply(&mut s, HSHELL_WINDOWACTIVATED, 30, 30), "another window to the front");
        assert!(apply(&mut s, HSHELL_RUDEAPPACTIVATED, 10, 10), "the user switched to it");
        assert!(s.is_empty());
        apply(&mut s, HSHELL_FLASH, 11, 99);
        assert!(apply(&mut s, HSHELL_WINDOWDESTROYED, 11, 99), "a closed window wants nothing");
        assert!(!apply(&mut s, HSHELL_FLASH, 0, 99), "no window, no dot");
    }
}
