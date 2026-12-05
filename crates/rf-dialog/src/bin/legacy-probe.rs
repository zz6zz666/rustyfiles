//! A stand-in for a program that uses Windows' old dialog API: it pumps one message (which is
//! where the injected hook patches this program) and then calls `GetOpenFileNameW`. Exit code 0
//! means the dialog answered, 1 means it was cancelled or failed.

use windows::core::{PCSTR, PCWSTR, PSTR, PWSTR, w};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameA, GetOpenFileNameW, OFN_ALLOWMULTISELECT, OPENFILENAMEA, OPENFILENAMEW};
use windows::Win32::UI::Shell::{BROWSEINFOW, ILFree, SHBrowseForFolderW, SHGetPathFromIDListW};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PostThreadMessageW, WM_NULL};

fn main() {
    use std::io::Write as _;
    println!("probe start pid={}", std::process::id());
    let _ = std::io::stdout().flush();
    // the DLL is mapped in when this thread first asks for a message
    unsafe {
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, Default::default(), Default::default());
        let mut message = MSG::default();
        let _ = GetMessageW(&mut message, None, 0, 0);
    }

    if std::env::args().any(|a| a == "--folder") {
        let mut display = vec![0u16; 260];
        let mut info: BROWSEINFOW = unsafe { std::mem::zeroed() };
        info.pszDisplayName = PWSTR(display.as_mut_ptr());
        info.lpszTitle = w!("legacy folder probe");
        info.ulFlags = 0x40;
        let pidl = unsafe { SHBrowseForFolderW(&info) };
        if pidl.is_null() {
            println!("folder cancelled");
            std::process::exit(1);
        }
        let mut path = [0u16; 260];
        let ok = unsafe { SHGetPathFromIDListW(pidl, &mut path) }.as_bool();
        unsafe { ILFree(Some(pidl)) };
        let end = path.iter().position(|&c| c == 0).unwrap_or(0);
        println!("folder ok={} path={}", ok, String::from_utf16_lossy(&path[..end]));
        std::process::exit(if ok { 0 } else { 1 });
    }

    if std::env::args().any(|a| a == "--ansi") {
        let filter: Vec<u8> = b"All files\0*.*\0\0".to_vec();
        let mut path = vec![0u8; 1024];
        let mut ofn: OPENFILENAMEA = unsafe { std::mem::zeroed() };
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEA>() as u32;
        ofn.lpstrFile = PSTR(path.as_mut_ptr());
        ofn.nMaxFile = path.len() as u32;
        ofn.lpstrFilter = PCSTR(filter.as_ptr());
        ofn.lpstrTitle = PCSTR(b"legacy probe ansi\0".as_ptr());
        let ok = unsafe { GetOpenFileNameA(&mut ofn) };
        let end = path.iter().position(|&c| c == 0).unwrap_or(0);
        println!("ansi ok={} file={}", ok.as_bool(), String::from_utf8_lossy(&path[..end]));
        std::process::exit(if ok.as_bool() { 0 } else { 1 });
    }

    let filter: Vec<u16> = "All files\0*.*\0\0".encode_utf16().collect();
    let mut path = vec![0u16; 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFile = PWSTR(path.as_mut_ptr());
    ofn.nMaxFile = path.len() as u32;
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrTitle = w!("legacy probe");
    if std::env::args().any(|a| a == "--multi") {
        let mut flags = ofn.Flags;
        flags |= OFN_ALLOWMULTISELECT;
        ofn.Flags = flags;
    }

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if std::env::args().any(|a| a == "--multi") {
        let mut parts = path.split(|&c| c == 0).map(String::from_utf16_lossy);
        let first = parts.next().unwrap_or_default();
        let rest: Vec<String> = parts.take_while(|p| !p.is_empty()).collect();
        println!("multi ok={} dir={first} names={rest:?}", ok.as_bool());
        std::process::exit(if ok.as_bool() { 0 } else { 1 });
    }
    println!("returned ok={}", ok.as_bool());
    let _ = std::io::stdout().flush();
    let end = path.iter().position(|&c| c == 0).unwrap_or(0);
    println!("ok={} file={}", ok.as_bool(), String::from_utf16_lossy(&path[..end]));
    let _ = std::io::stdout().flush();
    std::process::exit(if ok.as_bool() { 0 } else { 1 });
}
