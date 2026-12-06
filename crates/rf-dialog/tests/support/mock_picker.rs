//! The stand-in picker, shared by the integration test (which re-runs itself with `--pick`)
//! and the manual `mock_picker` example. It reads the request, reports a scripted sequence of
//! user actions, records the updates the DLL sends back, and answers the request.

use std::io::Write;
use std::time::Duration;

use rustyfiles_dialog::proto::{PickEvent, PickUpdate, Request, Response, read_msg, write_msg};

pub fn run() {
    let mut args = std::env::args().skip(1);
    assert_eq!(args.next().as_deref(), Some("--pick"), "the DLL starts it with --pick");
    let pipe = args.next().expect("--pick <pipe>");
    let dir = std::path::PathBuf::from(std::env::var("RF_TEST_DIR").expect("RF_TEST_DIR"));
    let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&pipe).expect("connect");

    // (the opening events can end the dialog before the request: it is then never sent, and the
    // DLL closes the pipe)
    let Ok(req) = read_msg::<Request>(&mut f) else { return };
    std::fs::write(dir.join("request.json"), serde_json::to_vec_pretty(&req).unwrap()).unwrap();
    if req.window_events {
        write_msg(&mut f, &PickEvent::Window { hwnd: 0x1234 }).expect("the window event");
    }

    // What the app changes while the dialog is open comes on the session's other pipe.
    let updates_path = dir.join("updates.jsonl");
    let up = std::fs::OpenOptions::new().read(true).open(format!("{pipe}-u")).expect("the update pipe");
    let updates = std::thread::spawn(move || {
        let mut up = up;
        let mut text = String::new();
        while let Ok(update) = read_msg::<PickUpdate>(&mut up) {
            text.push_str(&serde_json::to_string(&update).unwrap());
            text.push('\n');
            let _ = std::fs::write(&updates_path, &text);
        }
    });

    // `RF_TEST_FILE_OK`: the app accepted the early `OnFileOk` (the Save create question's ask),
    // so the answer says the DLL must not ask it a second time.
    let file_ok = std::env::var_os("RF_TEST_FILE_OK").is_some();

    // `RF_TEST_CANCEL`: the user closes the dialog instead of choosing a file.
    if std::env::var_os("RF_TEST_CANCEL").is_some() {
        std::thread::sleep(Duration::from_millis(150));
        write_msg(&mut f, &Response { ok: false, paths: vec![], filter_index: 1, windows: false, ..Default::default() }).expect("the answer");
        drop(f);
        let _ = updates.join();
        return;
    }

    // The user: select a file, press the app's button, toggle its check box, pick combo item 2,
    // a radio item, a menu item and a drop-down item, type in the edit box, move to another
    // folder, change the file type.
    std::thread::sleep(Duration::from_millis(200));
    let mut send = |event: PickEvent| write_msg(&mut f, &event).expect("an event reaches the DLL");
    send(PickEvent::SelectionChange {
        paths: vec![r"C:\Windows\notepad.exe".into()],
        folder: r"C:\Windows".into(),
        file_name: "notepad.exe".into(),
    });
    send(PickEvent::ButtonClicked { id: 10 });
    send(PickEvent::CheckToggled { id: 11, checked: true });
    send(PickEvent::ItemSelected { id: 12, item: 2 });
    send(PickEvent::ItemSelected { id: 13, item: 1 });
    send(PickEvent::ItemSelected { id: 15, item: 1 });
    send(PickEvent::ItemSelected { id: 16, item: 2 });
    send(PickEvent::ControlActivating { id: 14 });
    send(PickEvent::EditText { id: 14, text: "typed".into() });
    send(PickEvent::FolderChange { folder: r"C:\Windows\System32".into() });
    send(PickEvent::TypeChange { index: 2 });
    // The app's own answers: navigating into System32 is refused, overwriting notepad.exe is
    // accepted, overwriting win.ini is refused (the same for a sharing violation).
    send(PickEvent::FolderChanging { folder: r"C:\Windows".into() });
    send(PickEvent::FolderChanging { folder: r"C:\Windows\System32".into() });
    send(PickEvent::OverwriteCheck { path: r"C:\Windows\notepad.exe".into() });
    send(PickEvent::OverwriteCheck { path: r"C:\Windows\win.ini".into() });
    // (the Save create question's `OnFileOk`, asked before the question)
    send(PickEvent::FileOkCheck { path: r"C:\Windows\notepad.exe".into() });
    send(PickEvent::ShareViolationCheck { path: r"C:\Windows\notepad.exe".into() });
    send(PickEvent::ShareViolationCheck { path: r"C:\Windows\win.ini".into() });
    // The app's IShellItemFilter hides win.ini from the listing.
    send(PickEvent::FilterCheck {
        folder: r"C:\Windows".into(),
        paths: vec![r"C:\Windows\notepad.exe".into(), r"C:\Windows\win.ini".into()],
    });
    std::thread::sleep(Duration::from_millis(400));

    write_msg(&mut f, &Response { ok: true, paths: vec![r"C:\Windows\notepad.exe".into()], filter_index: 2, windows: false, file_ok, ..Default::default() })
        .expect("the answer");
    drop(f);
    let _ = updates.join();
    let _ = std::io::stdout().flush();
}
