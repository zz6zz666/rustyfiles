//! Maps rustyfiles_dialog.dll into the programs that use Windows' old dialog APIs, so their
//! `GetOpenFileName` / `SHBrowseForFolder` calls open the rustyfiles picker. The hook procedure
//! lives in the DLL; this program only installs it and keeps a message queue alive.
//!
//! Usage: `rustyfiles-dialog-hook.exe <rustyfiles_dialog.dll> [seconds]`
//!
//! 64-bit programs need this 64-bit injector and the 64-bit DLL; 32-bit programs need the 32-bit
//! pair. A 64-bit hook cannot be injected into a 32-bit program.
//!
//! Installing a system-wide hook is deliberately opt-in: nothing runs this program unless the
//! user starts it, and the DLL never patches a program whose environment turns the dialogs off.

use std::time::{Duration, Instant};

use windows::core::{PCWSTR, s, w};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HINSTANCE, HANDLE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, HOOKPROC, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_GETMESSAGE,
};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dll) = args.next() else {
        eprintln!("usage: rustyfiles-dialog-hook.exe <rustyfiles_dialog.dll> [seconds]");
        std::process::exit(2);
    };
    let seconds: Option<u64> = args.next().and_then(|s| s.parse().ok());

    // One injector of each bitness is enough: a second one would only install a second hook for the
    // same DLL. The logon task and a manual start can race, and the task can fire twice.
    let mutex_name = if cfg!(target_pointer_width = "64") {
        w!("Local\\rustyfiles-legacy-dialog-hook-x64")
    } else {
        w!("Local\\rustyfiles-legacy-dialog-hook-x86")
    };
    let _mutex = unsafe { CreateMutexW(None, true, mutex_name) };
    if let Ok(_handle) = _mutex {
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            println!("legacy dialog hook is already running");
            return;
        }
    }

    let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    let module = match unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
        Ok(module) => module,
        Err(e) => {
            eprintln!("can't load {dll}: {e}");
            std::process::exit(1);
        }
    };
    let Some(function) = (unsafe { GetProcAddress(module, s!("RustyfilesLegacyHookProc")) }) else {
        eprintln!("{dll} does not export the hook procedure");
        std::process::exit(1);
    };
    let procedure: HOOKPROC = Some(unsafe { std::mem::transmute::<_, unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT>(function) });

    // a global hook belongs to a thread with a message queue
    let mut message = MSG::default();
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };

    let hook = match unsafe { SetWindowsHookExW(WH_GETMESSAGE, procedure, Some(HINSTANCE(module.0)), 0) } {
        Ok(hook) => hook,
        Err(e) => {
            eprintln!("can't install the hook: {e}");
            std::process::exit(1);
        }
    };
    println!("legacy dialog hook installed (pid {})", std::process::id());

    let deadline = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    loop {
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                break;
            }
        }
        unsafe { MsgWaitForMultipleObjectsEx(None::<&[HANDLE]>, 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    }

    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
}
