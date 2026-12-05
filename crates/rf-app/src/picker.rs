//! rustyfiles as the Open / Save dialog of other apps (see crates/rf-dialog). The DLL in the
//! app starts `rustyfiles --pick <pipe>`; we read its request from the pipe, open a normal
//! rustyfiles window with a strip at the bottom (name, file type, OK / Cancel) and write the
//! answer back. Opening a file in that window (double click, Enter) picks it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::Location;
use rustyfiles_dialog::proto::{
    CDCS_ENABLED, CDCS_VISIBLE, CollectedProperty, Control, ControlItem, ControlKind, Filter, FOS_CREATEPROMPT,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_FORCEPREVIEWPANEON, FOS_FORCESHOWHIDDEN, FOS_HIDEPINNEDPLACES,
    FOS_NODEREFERENCELINKS, FOS_NOREADONLYRETURN, FOS_NOTESTFILECREATE, FOS_NOVALIDATE, FOS_PATHMUSTEXIST, FOS_SHAREAWARE,
    FOS_STRICTFILETYPES, Mode, PickEvent, PickUpdate, Place, Request, Response, first_ext, matches, read_msg, write_msg,
};

use crate::folder_view::FolderView;
use crate::t;
use crate::theme::{self, Palette};
use crate::workspace::Workspace;

/// Single-instance message: "pick this pipe's request".
pub const PICK_PREFIX: &str = "\u{1}pick:";

/// At most this many folders of rustyfiles' windows come into the dialog as tabs.
const MORE_TABS: usize = 12;

/// Where the keyboard is in the dialog's strip (the app's own controls and the action row), as
/// Windows' own dialog moves it with Tab. The name box and the file list keep their own focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keyed {
    /// One of the app's controls, by id.
    Control(u32),
    /// The file type box.
    Filter,
    /// Open / Save.
    Ok,
    /// Cancel.
    Cancel,
    /// A collected property field (`SetCollectedProperties`), by index in the app's order.
    Property(usize),
}

/// The strip's stops in Tab order: the app's visible, enabled controls in the app's order, then
/// the file type (when there is one), Open and Cancel. An `EnableOpenDropDown` control is the
/// Open / Save button itself, so it is not a stop of its own. Pure; the keyboard walks this list.
pub(crate) fn key_stops(controls: &[Control], has_filter: bool) -> Vec<Keyed> {
    let mut stops = Vec::new();
    for c in controls {
        if !control_visible(c) || !control_enabled(c) {
            continue;
        }
        if matches!(
            c.kind,
            ControlKind::Text | ControlKind::Separator | ControlKind::GroupStart | ControlKind::GroupEnd | ControlKind::DropDown
        ) {
            continue;
        }
        stops.push(Keyed::Control(c.id));
    }
    if has_filter {
        stops.push(Keyed::Filter);
    }
    stops.push(Keyed::Ok);
    stops.push(Keyed::Cancel);
    stops
}

/// `SetNavigationRoot`: whether `target` is `root` or below it. An empty root allows every
/// folder. Windows paths compare without case; separators are normalised. Pure.
pub(crate) fn under_root(root: &str, target: &Path) -> bool {
    if root.trim().is_empty() {
        return true;
    }
    let key = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\").trim_end_matches('\\').to_string();
    let root = key(Path::new(root));
    let target = key(target);
    target == root || target.strip_prefix(&root).is_some_and(|rest| rest.starts_with('\\'))
}

/// What a folder the app was asked about (`OnFolderChanging`) is for: the view moves to it, a
/// tab comes to the front, or the history moves. The answer carries this back to the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NavAction {
    /// The ordinary case: the view goes to the folder.
    GoTo,
    /// Bring tab `index` (whose folder is the one asked about) to the front.
    Activate(usize),
    Back,
    Forward,
    /// `jump(back, n)` from the history buttons' menus.
    Jump(bool, usize),
}

/// The name the DLL parses back into the item the app was asked about: a file-system folder's
/// path, or a shell folder's desktop-absolute parsing name. Other locations (Home, Search, a
/// tag) are not folder changes Windows' dialog asks about. Pure.
pub(crate) fn nav_key(target: &Location) -> Option<String> {
    match target {
        Location::Path(path) => Some(path.to_string_lossy().into_owned()),
        Location::Shell { parsing, .. } => Some(parsing.clone()),
        _ => None,
    }
}

pub struct PickSession {
    pub req: Request,
    /// Taken by the answer: each request is answered exactly once.
    pipe: RefCell<Option<File>>,
    pub name: Entity<InputState>,
    /// 1-based, as in the request.
    pub filter_ix: Cell<u32>,
    /// The file type list as the app last set it (`SetFileTypes`, also while open).
    filters: RefCell<Vec<Filter>>,
    /// The Open / Save button's words as the app last set them (`SetOkButtonLabel`).
    ok_text: RefCell<String>,
    /// `SetDefaultExtension` as it stands (a Save name with no extension takes it).
    default_ext: RefCell<String>,
    /// The selection the name box was last filled from.
    last_selection: RefCell<Vec<PathBuf>>,
    /// The user has picked something in the list (a click in it, the arrow keys there). Until then a Save dialog's name box keeps
    /// the name the app gave: a file the list selected by itself (the one saved last time, say) took its place, and a browser's
    /// next download was saved over the file before it (issue 389).
    pub touched: Cell<bool>,
    _sub: RefCell<Option<Subscription>>,
    /// Where the Open / Save button was last drawn, for Windows' "Snap To" (issue 148).
    pub ok_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The controls the app added with `IFileDialogCustomize`, in its order. The DLL sends the
    /// request's copy and every change the app makes while the dialog is open.
    pub controls: RefCell<Vec<Control>>,
    /// The edit boxes' text fields, by control id (made with the window).
    edits: RefCell<HashMap<u32, Entity<InputState>>>,
    /// `SetCollectedProperties`: one field per property, in the app's order, with the label,
    /// hint and value the DLL sent.
    props: RefCell<Vec<(CollectedProperty, Entity<InputState>)>>,
    /// Keeps the edit boxes' event subscriptions alive.
    _edit_subs: RefCell<Vec<Subscription>>,
    /// Text the app set while the dialog is open: applied on the next draw, where a Window is at hand.
    pending_text: RefCell<Vec<(u32, String)>>,
    /// What the picker last told the app, so only changes are sent.
    last_live: RefCell<LiveSent>,
    /// `SetCancelButtonLabel`: the Cancel button's words (empty: the picker's own).
    cancel_label: RefCell<String>,
    /// `SetFileNameLabel` while the dialog is open, applied on the next draw (needs a Window).
    pending_file_name_label: RefCell<Option<String>>,
    /// `SetOptions`' `FOS_*` bits as they stand now (the app may change them while open).
    options: Cell<u32>,
    /// Windows' "Hide folders" / "Browse folders" switch: whether the folder view (sidebar and
    /// file list) is shown. It is a layout switch, not a filter and not a COM option.
    /// Disabled with `BROWSE_FOLDERS_ENABLED`, but kept (with its collapsed workspace layout)
    /// for a possible future enable; do not remove it as unused.
    folders_visible: Cell<bool>,
    /// A folder change waiting for the app's `OnFolderChanging` answer, the view it came from,
    /// and what the change is (the view moves, a tab comes to the front, the history moves).
    /// The whole `Location` is kept: a shell folder has no file-system path, and the move must
    /// go back to the same namespace item the app was asked about.
    pending_nav: RefCell<
        Option<(
            Location,
            WeakEntity<crate::folder_view::FolderView>,
            NavAction,
        )>,
    >,
    /// A Save target waiting for the app's `OnOverwrite` answer.
    pending_save: RefCell<Option<PathBuf>>,
    /// A Save target waiting for the app's `OnFileOk` before the create question (`FOS_CREATEPROMPT`).
    pending_file_ok: RefCell<Option<PathBuf>>,
    /// Open paths waiting for the app's `OnShareViolation` answer.
    pending_share: RefCell<Option<Vec<PathBuf>>>,
    /// Whether an item's volume supports previous versions (NTFS), by path: Windows' split
    /// button offers that command only there. `None` is a query still being answered off the UI
    /// thread. Asked in the background when one item is selected.
    prev_versions: std::sync::Arc<(
        std::sync::Mutex<HashMap<PathBuf, Option<bool>>>,
        std::sync::Condvar,
    )>,
    /// A folder's listing waiting for the app's `IShellItemFilter` answer (`SetFilter`).
    pending_filter: RefCell<Option<(String, WeakEntity<crate::folder_view::FolderView>)>>,
    /// Where the keyboard is in the dialog's strip (`None`: not there), drawn as a ring.
    pub keyed: Cell<Option<Keyed>>,
    /// The item the keyboard is on in a menu (the arrows move it; Space or Enter reports it), as
    /// the index of a visible, enabled item.
    keyed_item: Cell<u32>,
    /// The window's keystroke interceptor: it sees the dialog's keys before any key binding
    /// (Tab, Space, Enter and the arrows belong to the app's controls, not to the window).
    _keys: RefCell<Option<Subscription>>,
    /// This picker window (the interceptor runs for every window of the thread).
    window_id: WindowId,
    /// `AddPlace`: the app's places in the sidebar (top or bottom), in the app's order.
    pub places: RefCell<Vec<Place>>,
    /// `SetNavigationRoot`: navigation stays in this folder and below it (empty: no limit).
    navigation_root: RefCell<String>,
    /// Whether the app has an `IShellItemFilter` now (`SetFilter`, also while the dialog is open).
    has_filter: Cell<bool>,
    /// The last drawn list of each menu / split Open button, keyed by control id: the keyboard
    /// opens the same popup a click does (`select_box::KeyOpener`).
    key_openers: RefCell<HashMap<u32, crate::select_box::KeyOpener>>,
    /// The name box's history, by file-type index (read from Windows' `OpenSavePidlMRU` when the
    /// drop-down is first asked for).
    name_mru: RefCell<HashMap<u32, Vec<PathBuf>>>,
    /// The name box's drop-down as last drawn, for Alt+Down / F4.
    pub(crate) name_history_opener: RefCell<Option<crate::select_box::KeyOpener>>,
}

/// The live state the app can ask for in its event handlers (`GetFolder`, `GetResults`, ...).
#[derive(Default, Clone, PartialEq, Eq)]
struct LiveSent {
    folder: String,
    selection: Vec<String>,
    file_name: String,
    index: u32,
}

impl PickSession {
    /// The patterns of the chosen file type ("" = all files).
    pub fn patterns(&self) -> String {
        self.filters.borrow().get(self.filter_ix.get().saturating_sub(1) as usize).map(|f| f.spec.clone()).unwrap_or_default()
    }

    /// The Open / Save button's words as they stand (the app's `SetOkButtonLabel`, also while open).
    pub(crate) fn ok_button_text(&self) -> SharedString {
        let label = self.ok_text.borrow();
        if !label.trim().is_empty() {
            return label.replace('&', "").into();
        }
        match self.req.mode {
            Mode::Open => t!("Aç"),
            Mode::Save => t!("Kaydet"),
            Mode::Folder => t!("Klasörü seç"),
        }
        .into()
    }

    /// Whether the dialog has a file type list now.
    pub(crate) fn has_file_types(&self) -> bool {
        !self.filters.borrow().is_empty()
    }

    /// The name box's history for the chosen file type, newest first, as Windows' own name combo
    /// shows it (the `OpenSavePidlMRU` list of that type).
    pub(crate) fn name_history(&self) -> Vec<PathBuf> {
        let index = self.filter_ix.get();
        if let Some(paths) = self.name_mru.borrow().get(&index) {
            return paths.clone();
        }
        let paths = crate::dialog_mru::recent_paths(&self.patterns());
        self.name_mru.borrow_mut().insert(index, paths.clone());
        paths
    }

    /// What the user typed into the collected property fields (`SetCollectedProperties`), for
    /// the answer's `GetProperties`.
    /// One collected property's field, by index.
    pub(crate) fn prop_input(&self, i: usize) -> Option<Entity<InputState>> {
        self.props.borrow().get(i).map(|(_, e)| e.clone())
    }

    /// How many collected property fields the dialog shows.
    pub(crate) fn prop_count(&self) -> usize {
        self.props.borrow().len()
    }

    /// The collected property fields as the strip draws them: the label and the input.
    pub(crate) fn prop_fields(&self) -> Vec<(String, Entity<InputState>)> {
        self.props
            .borrow()
            .iter()
            .map(|(p, e)| {
                let label = if p.label.trim().is_empty() { p.canonical.clone() } else { p.label.clone() };
                (label, e.clone())
            })
            .collect()
    }

    pub(crate) fn collected_values(&self, cx: &App) -> Vec<CollectedProperty> {
        self.props
            .borrow()
            .iter()
            .map(|(p, input)| CollectedProperty {
                canonical: p.canonical.clone(),
                label: String::new(),
                invitation: String::new(),
                value: input.read(cx).value().to_string(),
                vt: p.vt,
            })
            .collect()
    }

    pub fn folders_only(&self) -> bool {
        self.req.mode == Mode::Folder
    }

    /// Tells the DLL what the user just did with one of the app's controls: it passes it on to the
    /// app's `IFileDialogEvents` / `IFileDialogControlEvents` sinks.
    pub(crate) fn send_event(&self, event: PickEvent) {
        if let Some(pipe) = self.pipe.borrow_mut().as_mut() {
            if let Err(e) = write_msg(pipe, &event) {
                dialog_log(&format!("app picker: an event to the app did not go through: {e}"));
            }
        }
    }

    fn control(&self, id: u32) -> Option<Control> {
        self.controls.borrow().iter().find(|c| c.id == id).cloned()
    }

    fn control_enabled(&self, id: u32) -> bool {
        self.control(id).is_some_and(|c| c.state & CDCS_ENABLED != 0)
    }

    /// Asks the app before the view moves (`OnFolderChanging`). Returns true when the move has
    /// to wait for the answer. An older DLL does not understand the event, so the view moves at
    /// once. A shell folder is asked about too, by its parsing name (the DLL makes the item).
    pub(crate) fn request_folder_change(
        &self,
        target: &Location,
        view: WeakEntity<crate::folder_view::FolderView>,
    ) -> bool {
        self.request_folder_change_action(target, view, NavAction::GoTo)
    }

    /// Asks the app before the window changes its folder in some other way: a tab coming to the
    /// front, Back / Forward. Same event and answer as an ordinary navigation.
    pub(crate) fn request_folder_change_action(
        &self,
        target: &Location,
        view: WeakEntity<crate::folder_view::FolderView>,
        action: NavAction,
    ) -> bool {
        if !self.req.live_events {
            return false;
        }
        let Some(folder) = nav_key(target) else {
            return false;
        };
        if self
            .pending_nav
            .borrow()
            .as_ref()
            .is_some_and(|(asked, _, _)| nav_key(asked).as_deref() == Some(folder.as_str()))
        {
            return true;
        }
        *self.pending_nav.borrow_mut() = Some((target.clone(), view, action));
        self.send_event(PickEvent::FolderChanging { folder });
        true
    }

    pub(crate) fn take_pending_nav(
        &self,
    ) -> Option<(
        Location,
        WeakEntity<crate::folder_view::FolderView>,
        NavAction,
    )> {
        self.pending_nav.borrow_mut().take()
    }

    pub(crate) fn take_pending_save(&self) -> Option<PathBuf> {
        self.pending_save.borrow_mut().take()
    }

    pub(crate) fn take_pending_file_ok(&self) -> Option<PathBuf> {
        self.pending_file_ok.borrow_mut().take()
    }

    pub(crate) fn take_pending_share(&self) -> Option<Vec<PathBuf>> {
        self.pending_share.borrow_mut().take()
    }

    /// Starts asking whether `path` supports previous versions (a normal local NTFS item and a
    /// junction do; FAT/exFAT, an online-only cloud placeholder such as a WPS cloud file, a
    /// deleted path, or a shell item without a path does not). The query runs off the UI thread,
    /// so opening the list never waits for it; the answer is kept for the dialog's lifetime and
    /// a path already asked about is not asked again.
    pub(crate) fn prefetch_previous_versions(&self, path: &Path) {
        let mut known = self
            .prev_versions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if known.contains_key(path) {
            return;
        }
        known.insert(path.to_path_buf(), None);
        drop(known);
        let target = path.to_path_buf();
        let cache = self.prev_versions.clone();
        rf_win::sta::run(move |_| {
            let available = rf_win::fileinfo::supports_previous_versions(&target);
            let mut known = cache.0.lock().unwrap_or_else(|e| e.into_inner());
            known.insert(target, Some(available));
            cache.1.notify_all();
        });
    }

    /// Whether the item's volume supports previous versions. If the list is opened before the
    /// background query finished, wait for it briefly: the first open then shows the item only
    /// when the volume really has that page, rather than showing it and losing it on the next
    /// open. A query that does not answer in time leaves the item in.
    pub(crate) fn previous_versions_available(&self, path: &Path) -> bool {
        let (lock, ready) = &*self.prev_versions;
        if !lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(path)
        {
            self.prefetch_previous_versions(path);
        }
        let known = lock.lock().unwrap_or_else(|e| e.into_inner());
        match known.get(path).copied() {
            Some(Some(available)) => available,
            Some(None) => {
                let (known, _) = ready
                    .wait_timeout(known, std::time::Duration::from_millis(200))
                    .unwrap_or_else(|e| e.into_inner());
                match known.get(path) {
                    Some(Some(available)) => *available,
                    _ => true,
                }
            }
            None => true,
        }
    }

    /// Asks the app's `IShellItemFilter` (`SetFilter`) which of a folder's items to hide.
    pub(crate) fn request_filter(&self, folder: &str, paths: Vec<String>, view: WeakEntity<crate::folder_view::FolderView>) {
        if !self.has_filter.get() {
            return;
        }
        *self.pending_filter.borrow_mut() = Some((folder.to_string(), view));
        self.send_event(PickEvent::FilterCheck { folder: folder.to_string(), paths });
    }

    pub(crate) fn take_pending_filter(&self) -> Option<(String, WeakEntity<crate::folder_view::FolderView>)> {
        self.pending_filter.borrow_mut().take()
    }

    /// The folder whose listing the filter answer being awaited belongs to (not taken: an
    /// answer for the folder just left must not consume the next folder's question).
    pub(crate) fn pending_filter(&self) -> Option<(String, WeakEntity<crate::folder_view::FolderView>)> {
        self.pending_filter.borrow().clone()
    }

    /// Moves the strip's keyboard highlight; a control change puts the highlight back on the
    /// first item of the new control (a menu's arrow keys do not carry over).
    pub(crate) fn set_keyed(&self, keyed: Option<Keyed>) {
        if self.keyed.get() != keyed {
            self.keyed_item.set(0);
        }
        self.keyed.set(keyed);
    }

    /// The app's edit box that has the keyboard, as the stop its id stands for.
    pub(crate) fn focused_edit(&self, window: &Window, cx: &App) -> Option<Keyed> {
        if let Some(edit) = self.edits.borrow().iter().find(|(_, e)| e.read(cx).focus_handle(cx).is_focused(window)) {
            return Some(Keyed::Control(*edit.0));
        }
        self.props.borrow().iter().position(|(_, e)| e.read(cx).focus_handle(cx).is_focused(window)).map(Keyed::Property)
    }

    /// One of the app's edit boxes, by control id.
    pub(crate) fn edit(&self, id: u32) -> Option<Entity<InputState>> {
        self.edits.borrow().get(&id).cloned()
    }

    /// `SetNavigationRoot`: whether the view may go to `path`.
    pub(crate) fn allows_navigation(&self, path: &Path) -> bool {
        under_root(&self.navigation_root.borrow(), path)
    }

    /// `SetNavigationRoot` for a shell folder, which has no path: the parsing name must be the
    /// root or lie under it. Without a root the view may go anywhere. Windows' own
    /// previous-versions command reaches its results folder even under a navigation root, so
    /// that system location is exempt (measured with `--native`).
    pub(crate) fn allows_shell_navigation(&self, parsing: &str) -> bool {
        if rf_win::fileinfo::is_previous_versions_parsing(parsing) {
            return true;
        }
        let root = self.navigation_root.borrow();
        root.trim().is_empty() || under_root(&root, Path::new(parsing))
    }

    pub(crate) fn navigation_root(&self) -> String {
        self.navigation_root.borrow().clone()
    }

    /// `FOS_FORCESHOWHIDDEN`: the picker's list shows hidden and system files whatever its own
    /// settings say.
    pub(crate) fn force_show_hidden(&self) -> bool {
        self.options.get() & FOS_FORCESHOWHIDDEN != 0
    }

    /// `FOS_FORCEPREVIEWPANEON`: the preview pane starts open.
    pub(crate) fn force_preview_pane(&self) -> bool {
        self.options.get() & FOS_FORCEPREVIEWPANEON != 0
    }

    /// Whether the folder view (sidebar and file list) is shown.
    pub(crate) fn folders_visible(&self) -> bool {
        self.folders_visible.get()
    }

    /// The user collapsed or reopened the folder view.
    pub(crate) fn set_folders_visible(&self, visible: bool) {
        self.folders_visible.set(visible);
    }

    /// `FOS_HIDEPINNEDPLACES`: the sidebar leaves the user's pinned folders out.
    pub(crate) fn hide_pinned_places(&self) -> bool {
        self.options.get() & FOS_HIDEPINNEDPLACES != 0
    }

    pub(crate) fn has_filter(&self) -> bool {
        self.has_filter.get()
    }

    /// The way a menu or the split Open / Save button opens its list from the keyboard (as last
    /// drawn).
    pub(crate) fn key_opener(&self, id: u32) -> Option<crate::select_box::KeyOpener> {
        self.key_openers.borrow().get(&id).cloned()
    }

    /// `SetFilter` arrived: the listing on screen is filtered from now on (the views ask again).
    pub(crate) fn note_filter_set(&self) {
        self.has_filter.set(true);
    }

    fn set_selected(&self, id: u32, item: u32) {
        if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
            c.selected = item;
        }
    }

    /// A setter the app called while the dialog is open (`SetControlState`, `SetControlLabel`, ...).
    pub(crate) fn apply_update(&self, update: PickUpdate) {
        match update {
            PickUpdate::ControlState { id, state } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.state = state;
                }
            }
            PickUpdate::ControlLabel { id, label } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.label = label;
                }
            }
            PickUpdate::ItemState { id, item, state } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    if let Some(i) = c.items.iter_mut().find(|i| i.id == item) {
                        i.state = state;
                    }
                }
            }
            PickUpdate::ItemText { id, item, label } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    if let Some(i) = c.items.iter_mut().find(|i| i.id == item) {
                        i.label = label;
                    }
                }
            }
            PickUpdate::Items { id, items } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.items = items;
                }
            }
            PickUpdate::Selected { id, item } => self.set_selected(id, item),
            PickUpdate::Checked { id, checked } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.checked = checked;
                }
            }
            PickUpdate::Text { id, text } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.text = text.clone();
                }
                self.pending_text.borrow_mut().push((id, text));
            }
            PickUpdate::AddControl { control } => {
                let mut controls = self.controls.borrow_mut();
                match controls.iter_mut().find(|c| c.id == control.id) {
                    Some(c) => *c = control,
                    None => controls.push(control),
                }
            }
            PickUpdate::Prominent { id } => {
                if let Some(c) = self.controls.borrow_mut().iter_mut().find(|c| c.id == id) {
                    c.prominent = true;
                }
            }
            // (`Title` and `FileName` act on the window; `Workspace::apply_pick_update` takes
            // them before this, like the answers below)
            PickUpdate::Title { .. } | PickUpdate::FileName { .. } | PickUpdate::Close => {}
            PickUpdate::OkLabel { label } => {
                dialog_log(&format!("app picker: ok label {label:?}"));
                *self.ok_text.borrow_mut() = label;
            }
            PickUpdate::FileTypes { filters, index } => {
                let count = filters.len();
                *self.filters.borrow_mut() = filters;
                self.filter_ix.set(if count == 0 { 1 } else { index.max(1).min(count as u32) });
                dialog_log(&format!("app picker: file types {count}, index {}", self.filter_ix.get()));
                // (the history belongs to the type; a new list may name different keys)
                self.name_mru.borrow_mut().clear();
            }
            PickUpdate::FileTypeIndex { index } => {
                let count = self.filters.borrow().len();
                self.filter_ix.set(if count == 0 { 1 } else { index.max(1).min(count as u32) });
                dialog_log(&format!("app picker: filter index {}", self.filter_ix.get()));
            }
            PickUpdate::DefaultExtension { ext } => *self.default_ext.borrow_mut() = ext,
            PickUpdate::CancelLabel { label } => *self.cancel_label.borrow_mut() = label,
            PickUpdate::FileNameLabel { label } => *self.pending_file_name_label.borrow_mut() = Some(label),
            PickUpdate::Options { options } => self.options.set(options),
            PickUpdate::Places { places } => *self.places.borrow_mut() = places,
            PickUpdate::NavigationRoot { root } => *self.navigation_root.borrow_mut() = root,
            PickUpdate::FilterSet => self.has_filter.set(true),
            // (the answers act on the window; `Workspace::apply_pick_update` takes them)
            PickUpdate::FolderChangingAnswer { .. }
            | PickUpdate::OverwriteAnswer { .. }
            | PickUpdate::FileOkAnswer { .. }
            | PickUpdate::ShareViolationAnswer { .. }
            | PickUpdate::FilterAnswer { .. } => {}
        }
    }

    /// Written right here, before the window closes: when rustyfiles was started only for this
    /// dialog it quits with its last window, and an answer left to another thread could be lost.
    /// The app is already waiting to read, so the write doesn't block.
    fn answer(&self, resp: Response) {
        if let Some(mut f) = self.pipe.borrow_mut().take() {
            if self.req.owner != 0 {
                let (top, taken) = rf_win::window::hand_foreground(self.req.owner);
                dialog_log(&format!("app picker: the foreground goes back to {top:#x} (owner {:#x}), taken: {taken}", self.req.owner));
            }
            if let Err(e) = write_msg(&mut f, &resp) {
                log::warn!("picker answer: {e}");
                // the app that asked is gone (crashed, ended): it disabled its window for the
                // dialog and can no longer enable it again; left so, that window ignored every
                // click (a Chrome window whose print to PDF ended mid-way)
                if self.req.owner != 0 {
                    rf_win::window::enable(self.req.owner);
                }
            }
        }
    }
}

impl Drop for PickSession {
    /// Whatever closed the window, the app must not wait forever: an unanswered request is
    /// cancelled.
    fn drop(&mut self) {
        if self.pipe.borrow().is_some() {
            // no cancel()/finish()/on_window_should_close ran: the window itself was destroyed
            dialog_log("app picker: window destroyed with no answer (the close came from outside)");
        }
        self.answer(Response { ok: false, paths: Vec::new(), filter_index: self.filter_ix.get(), windows: false, ..Default::default() });
    }
}

/// Whether `pipe` is a dialog's pipe as the dialog DLL names it: `\\.\pipe\rustyfiles-pick-` and then only letters, digits and dashes.
/// Anything else is not opened (a private security report: `--pick \\host\share\x` opened a file on another PC, sending it this user's
/// credentials, and any local path could be opened).
fn is_pick_pipe(pipe: &str) -> bool {
    const PREFIX: &str = r"\\.\pipe\rustyfiles-pick-";
    pipe.len() > PREFIX.len()
        && pipe.len() < 200
        && pipe[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && pipe[PREFIX.len()..].chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `--pick <pipe>` (or the same message from a second launch): read the request, open the window.
pub fn begin(pipe: String, cx: &mut App) {
    if !is_pick_pipe(&pipe) {
        log::warn!("picker request: not a dialog's pipe, ignored: {pipe:?}");
        return;
    }
    let task = cx.background_spawn(async move {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&pipe)?;
        let req: Request = read_msg(&mut f)?;
        Ok::<_, std::io::Error>((f, req, pipe))
    });
    cx.spawn(async move |cx| match task.await {
        Ok((f, req, pipe)) => {
            let updates = start_updates(&pipe);
            cx.update(|cx| open_window(f, req, updates, cx));
        }
        Err(e) => log::warn!("picker request: {e}"),
    })
    .detach();
}

/// The other direction of the session (what the app changes while the dialog is open:
/// `SetControlState`, `SetControlLabel`, ...), on a pipe of its own. The thread ends when the DLL
/// closes it.
fn start_updates(pipe: &str) -> Option<futures::channel::mpsc::UnboundedReceiver<PickUpdate>> {
    let mut f = std::fs::OpenOptions::new().read(true).open(format!("{pipe}-u")).ok()?;
    let (tx, rx) = futures::channel::mpsc::unbounded::<PickUpdate>();
    std::thread::Builder::new().name("pick-updates".into())
        .spawn(move || {
            while let Ok(update) = read_msg::<PickUpdate>(&mut f) {
                if tx.unbounded_send(update).is_err() {
                    break;
                }
            }
        })
        .ok()?;
    Some(rx)
}

/// Whether the app that asked takes a folder from its Open dialog too (`rustyfiles_dialog::proto::folder_label_from`).
fn takes_folders(req: &Request) -> bool {
    req.mode == Mode::Open && !req.folder_label.trim().is_empty()
}

/// In an Open dialog whose app also takes a folder: the folder the OK button answers with, when it answers with one. One selected
/// folder is it, whatever is left in the name box; with nothing selected and nothing typed it is the folder that is open (walk into
/// the project's folder and press the button). `current` is the folder as the DLL parses it: a path, or a shell folder's parsing
/// name. Selected or typed files stay files. Pure.
pub(crate) fn folder_choice(
    takes: bool,
    sel: &[(PathBuf, bool)],
    typed: &str,
    current: Option<&Path>,
) -> Option<PathBuf> {
    if !takes {
        return None;
    }
    match sel {
        [(p, true)] => Some(p.clone()),
        [] if typed.trim().is_empty() => current.map(Path::to_path_buf),
        _ => None,
    }
}

/// Writes `Settings::dialog_windows_apps` to the file the dialog DLL reads (issue 371). Off the interface's thread.
pub(crate) fn mirror_windows_apps(apps: Vec<String>) {
    std::thread::spawn(move || {
        let Some(path) = rustyfiles_dialog::proto::windows_apps_path() else { return };
        if apps.is_empty() && !path.exists() {
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&path, rustyfiles_dialog::proto::windows_apps_text(&apps)) {
            log::warn!("dialog app list: {e}");
        }
    });
}

/// "Use Windows' dialog for this app" (issue 371): the app is remembered, and this dialog is handed to Windows' own at once, set
/// up as the app asked.
fn use_windows_dialog(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    dialog_log("app picker: Windows' own dialog was chosen for this app");
    let key = app_key(&s.req);
    if !key.is_empty() {
        crate::settings::update(cx, move |st| {
            if !st.dialog_windows_apps.contains(&key) {
                st.dialog_windows_apps.push(key);
                st.dialog_windows_apps.sort();
            }
        });
    }
    s.answer(Response { ok: false, paths: Vec::new(), filter_index: s.filter_ix.get(), windows: true, ..Default::default() });
    Workspace::release_preview_host(window);
    window.remove_window();
}

/// The button for it, beside the pin; only when the dialog named its app.
fn windows_dialog_button(s: &PickSession, p: &Palette, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    use gpui_kit::assets::IconName as L;
    if app_key(&s.req).is_empty() {
        return None;
    }
    let app = s.req.app.trim().trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
    let tip: SharedString = format!("{} {app}", t!("Bundan sonra Windows'un penceresini kullan:")).into();
    Some(
        div()
            .id("pick-windows-dialog")
            .size(px(36.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .border_1()
            .border_color(p.border)
            .bg(p.card_bg)
            .hover(|d| d.bg(p.hover))
            .child(Icon::new(L::AppWindow).size(px(16.)).text_color(p.text_secondary))
            .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
            .on_click(cx.listener(|ws, _, window, cx| use_windows_dialog(ws, window, cx)))
            .into_any_element(),
    )
}

/// The app's key in `Settings::dialog_folders`: its program name in lower case (empty when the dialog did not say).
fn app_key(req: &Request) -> String {
    // `SetClientGuid`: a dialog with a GUID of its own keeps its state apart from the app's
    // other dialogs (Windows' own dialog works the same way).
    let guid = req.client_guid.trim().to_lowercase();
    if guid.is_empty() { req.app.trim().to_lowercase() } else { format!("guid:{guid}") }
}

/// The pin button of the dialog's strip: the app's Open / Save window always starts in the folder shown now, or (pressed again
/// there) starts where the app asks again. Only when the dialog named its app.
fn start_pin(ws: &Workspace, s: &PickSession, p: &Palette, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    use gpui_kit::assets::IconName as L;
    let key = app_key(&s.req);
    if key.is_empty() {
        return None;
    }
    let kept = cx
        .try_global::<crate::settings::Settings>()
        .and_then(|st| st.dialog_folders.get(&key).cloned());
    // The folder as the next Show reads it: a path, or a shell folder's parsing name (a phone's
    // storage). `picker_folder` is the latter already; a plain path comes back unchanged.
    let dir = ws.active_view().read(cx).picker_folder();
    let here = matches!((&kept, &dir), (Some(k), Some(d)) if k.eq_ignore_ascii_case(d));
    let app = s
        .req
        .app
        .trim()
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_string();
    let tip: SharedString = if here {
        format!("{} {app}", t!("Artık hep burada açılmasın:")).into()
    } else {
        format!("{} {app}", t!("Hep bu klasörde açılsın:")).into()
    };
    let (accent, icon_color) = (p.accent, p.text_secondary);
    Some(
        div()
            .id("pick-start-pin")
            .size(px(36.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .border_1()
            .border_color(p.border)
            .bg(p.card_bg)
            .hover(|d| d.bg(p.hover))
            .child(Icon::new(L::Pin).size(px(16.)).text_color(if here { accent } else { icon_color }))
            .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(w, cx))
            .on_click(move |_, _, cx| {
                let (key, dir) = (key.clone(), dir.clone());
                crate::settings::update(cx, move |st| {
                    if here {
                        st.dialog_folders.remove(&key);
                    } else if let Some(d) = dir {
                        st.dialog_folders.insert(key, d);
                    }
                });
            })
            .into_any_element(),
    )
}

pub(crate) fn mode_title(mode: Mode) -> &'static str {
    match mode {
        Mode::Open => t!("Aç"),
        Mode::Save => t!("Farklı kaydet"),
        Mode::Folder => t!("Klasör seç"),
    }
}

fn control_visible(c: &Control) -> bool {
    c.state & CDCS_VISIBLE != 0
}

fn control_enabled(c: &Control) -> bool {
    c.state & CDCS_ENABLED != 0
}

fn item_visible(i: &ControlItem) -> bool {
    i.state & CDCS_VISIBLE != 0
}

fn item_enabled(i: &ControlItem) -> bool {
    i.state & CDCS_ENABLED != 0
}

/// What the app can ask for in its event handlers (`GetFolder`, `GetResults`, `GetFileName`, ...):
/// the picker keeps the DLL's copy of that state current, one change at a time.
fn sync_live(ws: &Workspace, s: &PickSession, cx: &App) {
    let folder = ws
        .active_view()
        .read(cx)
        .picker_get_folder()
        .unwrap_or_default();
    let paths: Vec<String> = selection(ws, cx)
        .iter()
        .map(|(p, _)| p.to_string_lossy().into_owned())
        .collect();
    let file_name = s.name.read(cx).value().to_string();
    let index = s.filter_ix.get();
    let (selection_changed, folder_changed, name_changed, index_changed);
    {
        let mut last = s.last_live.borrow_mut();
        selection_changed = paths != last.selection;
        folder_changed = folder != last.folder;
        name_changed = file_name != last.file_name;
        index_changed = index != last.index;
        if selection_changed {
            last.selection = paths.clone();
        }
        if folder_changed {
            last.folder = folder.clone();
        }
        if name_changed {
            last.file_name = file_name.clone();
        }
        if index_changed {
            last.index = index;
        }
    }
    if index_changed {
        s.send_event(PickEvent::TypeChange { index });
    }
    if folder_changed {
        s.send_event(PickEvent::FolderChange { folder: folder.clone() });
    }
    if name_changed {
        s.send_event(PickEvent::FileName { name: file_name.clone() });
    }
    if selection_changed {
        s.send_event(PickEvent::SelectionChange { paths, folder, file_name });
    }
}

/// The custom control area's measurements, taken from Windows' own dialog at 100 % (the
/// `--native` probe in `control_probe` prints them): a 160 px text column, a 135 px control
/// column, and rows of 20–26 px. The structure matters (order, columns, direction), not the
/// exact skin.
const TEXT_COL_W: f32 = 160.;
const CTRL_COL_W: f32 = 135.;
const H_TEXT: f32 = 17.;
const H_PUSH: f32 = 26.;
const H_CHECK: f32 = 20.;
const H_COMBO: f32 = 25.;
const H_MENU: f32 = 23.;
const H_EDIT: f32 = 26.;

/// Windows' labels use `&` for a mnemonic and `&&` for a literal ampersand; the dialog shows the
/// text without the marker.
/// The name field's label: the app's `SetFileNameLabel` words, else the picker's own. Pure.
fn name_hint(req: &Request, label: &str) -> String {
    let label = label_text(label);
    if !label.trim().is_empty() {
        return label;
    }
    if req.mode == Mode::Folder { t!("Klasör:") } else { t!("Dosya adı:") }.trim_end_matches(':').to_string()
}

fn label_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What the name box's drop-down shows: Windows' history for the file type, with the text
/// currently in the box first when the history does not already carry it. Pure.
fn name_history_entries(typed: &str, mut history: Vec<PathBuf>) -> Vec<PathBuf> {
    if !typed.trim().is_empty() && !history.iter().any(|p| p.to_string_lossy().eq_ignore_ascii_case(typed)) {
        history.insert(0, PathBuf::from(typed));
    }
    history
}

#[cfg(test)]
mod name_history_tests {
    use super::name_history_entries;
    use std::path::PathBuf;

    #[test]
    fn the_typed_name_is_first_unless_the_history_has_it() {
        let two = PathBuf::from(r"D:\one\nb\two.nb");
        let one = PathBuf::from(r"D:\one\nb\one.nb");
        assert_eq!(name_history_entries("", vec![two.clone(), one.clone()]), [two.clone(), one.clone()]);
        assert_eq!(name_history_entries("typed.nb", vec![two.clone(), one.clone()]), [PathBuf::from("typed.nb"), two.clone(), one.clone()]);
        assert_eq!(name_history_entries(r"D:\ONE\NB\TWO.NB", vec![two.clone(), one.clone()]), [two, one]);
    }
}

/// The letter an app gave its control as a mnemonic: the first `&` not doubled (`&&` is a
/// literal ampersand, as in the label itself).
fn mnemonic(s: &str) -> Option<char> {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
            } else if let Some(next) = chars.next() {
                return Some(next);
            }
        }
    }
    None
}

/// The first shown, enabled control whose label has `key` as its mnemonic, as Windows' dialog
/// presses it on Alt+letter (`AddPushButton(id, "&Open")`). Pure.
pub(crate) fn mnemonic_control(controls: &[Control], key: char) -> Option<(u32, ControlKind)> {
    controls
        .iter()
        .filter(|c| c.state & (CDCS_ENABLED | CDCS_VISIBLE) == (CDCS_ENABLED | CDCS_VISIBLE))
        .find(|c| mnemonic(&c.label).is_some_and(|m| m.eq_ignore_ascii_case(&key) || m == key))
        .map(|c| (c.id, c.kind))
}

/// One of the app's push buttons. A `MakeProminent` button sits beside Open / Save but is an
/// ordinary command button there: only Open / Save is the dialog's primary action (two blue
/// buttons side by side read as two defaults).
fn push_button(c: &Control, keyed: Option<Keyed>, p: &Palette, cx: &mut Context<Workspace>) -> AnyElement {
    let (id, label, on, prominent) = (c.id, label_text(&c.label), control_enabled(c), c.prominent);
    let focused = keyed == Some(Keyed::Control(id));
    div()
        .id(("pick-ctl", id))
        .h(px(if prominent { 36. } else { H_PUSH }))
        .when(!prominent, |d| d.w_full())
        // the command area's buttons are the size of Open / Cancel (36 high, 104 wide)
        .min_w(px(if prominent { 104. } else { 0. }))
        .when(prominent, |d| d.px_4())
        .when(!prominent, |d| d.px_3())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .border_1()
        // (the strip's keyboard: a ring in the text's colour)
        .border_color(if focused { p.text } else { p.border })
        .when(focused, |d| d.border_2())
        .bg(p.card_bg)
        .when(!on, |d| d.opacity(0.4))
        .hover(|d| d.bg(p.hover))
        .child(label)
        .on_click(cx.listener(move |ws, _, _, _| {
            if let Some(s) = ws.picker()
                && s.control_enabled(id)
            {
                s.send_event(PickEvent::ButtonClicked { id });
            }
        }))
        .into_any_element()
}

/// The square of a check box, drawn the way Windows' dialog draws one: a small bordered box
/// with an accent fill and a check mark when on.
fn checkbox_mark(on: bool, p: &Palette, size: f32) -> Div {
    use gpui_kit::assets::IconName as L;
    div()
        .size(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .border_color(if on { p.accent } else { p.border })
        .when(on, |d| d.bg(p.accent))
        .children(on.then(|| {
            Icon::new(L::Check)
                .size(px(size * 0.7))
                .text_color(p.accent_text)
        }))
}

/// One of the app's check boxes, drawn like Windows' own: a square check box and its label.
fn check_button(
    c: &Control,
    keyed: Option<Keyed>,
    p: &Palette,
    rem: Pixels,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let (id, label, checked, on, prominent) = (
        c.id,
        label_text(&c.label),
        c.checked,
        control_enabled(c),
        c.prominent,
    );
    let focused = keyed == Some(Keyed::Control(id));
    // Follow the window's text scale (rems), as the label does: the panel's classic box is the
    // size of `text_sm`, the command area's modern one of `1.25rem`.
    let marker = if prominent {
        rems(1.25).to_pixels(rem)
    } else {
        rems(0.875).to_pixels(rem)
    };
    h_flex()
        .id(("pick-ctl", id))
        .gap_1p5()
        .h(px(if prominent { 36. } else { H_CHECK + 4. }))
        .px_1()
        .rounded(theme::RADIUS_SM)
        // the command area gives it a 150 px slot (measured from Windows' own dialog)
        .when(prominent, |d| d.min_w(px(150.)))
        .items_center()
        .text_sm()
        // (the command area's controls use the button row's larger text, as Windows' do)
        .when(prominent, |d| d.text_base())
        .text_color(p.text_secondary)
        // (the strip's keyboard: a ring in the text's colour around the check box and label)
        .when(focused, |d| d.border_1().border_color(p.text))
        .when(!on, |d| d.opacity(0.4))
        .hover(|d| d.bg(p.hover))
        // Windows draws a prominent check box (the command area, beside Open / Save) larger
        // than one in the panel above the name box.
        .child(checkbox_mark(checked, p, f32::from(marker)))
        .child(label)
        .on_click(cx.listener(move |ws, _, _, cx| {
            let Some(s) = ws.picker() else { return };
            if !s.control_enabled(id) {
                return;
            }
            let now = {
                let mut controls = s.controls.borrow_mut();
                let Some(c) = controls.iter_mut().find(|c| c.id == id) else { return };
                c.checked = !c.checked;
                c.checked
            };
            s.send_event(PickEvent::CheckToggled { id, checked: now });
            cx.notify();
        }))
        .into_any_element()
}

/// A combo box or a menu: the choices open in the select box's popup. A combo keeps the picked
/// item; a menu only reports it, as Windows' dialog does. (`EnableOpenDropDown` is the Open /
/// Save button itself; `split_ok_button` draws it.)
fn choice_control(c: &Control, s: &Rc<PickSession>, p: &Palette, cx: &mut Context<Workspace>, compact: Option<(f32, f32)>) -> AnyElement {
    let (id, kind, selected, on) = (c.id, c.kind, c.selected, control_enabled(c));
    let items: Vec<ControlItem> = c.items.iter().filter(|i| item_visible(i)).cloned().collect();
    let focused = s.keyed.get() == Some(Keyed::Control(id));
    let a_menu = kind == ControlKind::Menu;
    let label = if focused && a_menu {
        // (the highlight's item, so the arrows' choice is visible before Space / Enter reports it)
        let usable: Vec<&ControlItem> = items.iter().filter(|i| item_enabled(i)).collect();
        usable.get(s.keyed_item.get() as usize).map(|i| label_text(&i.label)).unwrap_or_default()
    } else {
        match kind {
            ControlKind::ComboBox => c.items.iter().find(|i| i.id == selected).map(|i| label_text(&i.label)).unwrap_or_default(),
            _ => label_text(&c.label),
        }
    };
    let height = match compact {
        Some((_, h)) => h,
        None => match kind {
            ControlKind::Menu => H_MENU,
            _ => H_COMBO,
        },
    };
    let me = cx.entity().downgrade();
    let choices = move |_: &App| {
        items
            .iter()
            .map(|item| {
                let me = me.clone();
                let item_id = item.id;
                crate::select_box::Choice::new(label_text(&item.label), item_id == selected, move |_window, cx| {
                    if let Some(ws) = me.upgrade() {
                        ws.update(cx, |ws, cx| {
                            if let Some(s) = ws.picker()
                                && s.control_enabled(id)
                            {
                                // Only a combo box keeps the picked item; a menu only reports
                                // it (as Windows' dialog does).
                                if matches!(kind, ControlKind::ComboBox) {
                                    s.set_selected(id, item_id);
                                }
                                s.send_event(PickEvent::ItemSelected { id, item: item_id });
                            }
                            cx.notify();
                        });
                    }
                })
            })
            .collect()
    };
    let key = format!("pick-ctl-{id}");
    // The dialog's `OnControlActivating`: Windows' own dialog raises it for an AddMenu control
    // when its menu opens, before the picked item's event.
    let activating_session = s.clone();
    let activating = move |_window: &mut Window, _cx: &mut App| {
        if activating_session.control_enabled(id) {
            activating_session.send_event(PickEvent::ControlActivating { id });
        }
    };
    // Windows: AddComboBox is the bordered field; AddMenu is a borderless menu button.
    let field = if kind == ControlKind::Menu {
        let (field, opener) = crate::select_box::select_box_plain_activating_keyed(key, p, label, height, activating, choices);
        // (Space / Enter or an arrow opens this very list, as Windows' dialog opens a menu)
        s.key_openers.borrow_mut().insert(id, opener);
        field
    } else if a_menu {
        let (field, opener) = crate::select_box::select_box_fill_activating_keyed(key, p, label, height, activating, choices);
        s.key_openers.borrow_mut().insert(id, opener);
        field
    } else {
        let (field, opener) = crate::select_box::select_box_fill_keyed(key, p, label, height, choices);
        s.key_openers.borrow_mut().insert(id, opener);
        field
    };
    let wrap = match compact {
        Some((w, _)) => div().w(px(w)),
        None => div().w_full(),
    };
    wrap.when(!on, |d| d.opacity(0.4))
        // (the strip's keyboard: a ring in the text's colour around the field)
        .when(focused, |d| d.rounded(theme::RADIUS_SM).border_1().border_color(p.text))
        .child(field)
        .into_any_element()
}

/// A radio button list: Windows stacks the choices vertically in the control column. rustyfiles
/// draws each choice as a row with a dot, the selected row tinted (no ring around the dot).
fn radio_control(c: &Control, keyed: Option<Keyed>, p: &Palette, cx: &mut Context<Workspace>) -> AnyElement {
    let (id, selected, on) = (c.id, c.selected, control_enabled(c));
    let focused = keyed == Some(Keyed::Control(id));
    let mut choices = Vec::new();
    for item in c.items.iter().filter(|i| item_visible(i)) {
        let (item_id, label, enabled) = (item.id, label_text(&item.label), item_enabled(item) && on);
        let picked = item_id == selected;
        choices.push(
            h_flex()
                .id(("pick-ctl-item", ((id as u64) << 32) | u64::from(item_id)))
                .w_full()
                .h(px(24.))
                .px_2()
                .gap_2()
                .rounded(theme::RADIUS_SM)
                .items_center()
                .text_sm()
                .cursor_pointer()
                .when(picked, |d| d.bg(p.selection))
                .when(!picked, |d| d.hover(|s| s.bg(p.hover)))
                .when(!enabled, |d| d.opacity(0.4))
                .child(div().size(px(8.)).rounded_full().bg(if picked { p.accent } else { p.border }))
                .child(label)
                .on_click(cx.listener(move |ws, _, _, cx| {
                    let Some(s) = ws.picker() else { return };
                    if !s.control_enabled(id) {
                        return;
                    }
                    s.set_selected(id, item_id);
                    s.send_event(PickEvent::ItemSelected { id, item: item_id });
                    cx.notify();
                }))
                .into_any_element(),
        );
    }
    v_flex()
        .id(("pick-ctl", id))
        .w_full()
        .gap_0()
        .when(!on, |d| d.opacity(0.4))
        // (the strip's keyboard: a ring in the text's colour around the list)
        .when(focused, |d| d.rounded(theme::RADIUS_SM).border_1().border_color(p.text).p(px(1.)))
        .children(choices)
        .into_any_element()
}

/// The visible `EnableOpenDropDown` control: Windows attaches its items to the Open / Save
/// button, so it is not drawn as a separate field. `None` when it is hidden or absent.
fn split_dropdown(s: &PickSession) -> Option<Control> {
    s.controls.borrow().iter().find(|c| c.kind == ControlKind::DropDown && control_visible(c)).cloned()
}

/// The split button's words: the selected item, else the first visible one, else the app's
/// label for the control (Windows shows the first item and overrides `SetOkButtonLabel`).
fn dropdown_label(c: &Control) -> String {
    let item = c.items.iter().find(|i| i.id == c.selected && item_visible(i)).or_else(|| c.items.iter().find(|i| item_visible(i)));
    item.map(|i| label_text(&i.label)).filter(|l| !l.trim().is_empty()).unwrap_or_else(|| label_text(&c.label))
}

/// Windows' left part of the split Open / Save button uses the first item when nothing has been
/// chosen yet; the app reads the same id back from `GetSelectedControlItem` in `OnFileOk`.
fn ensure_dropdown_selection(s: &PickSession) {
    let Some(c) = split_dropdown(s) else { return };
    // (an item the app or the user already chose stays: only an empty or unusable selection
    // falls back to the first usable item)
    if c.selected != 0 && c.items.iter().any(|i| i.id == c.selected && item_visible(i) && item_enabled(i)) {
        return;
    }
    let usable = c.items.iter().find(|i| item_visible(i) && item_enabled(i)).or_else(|| c.items.iter().find(|i| item_visible(i)));
    let Some(item) = usable.map(|i| i.id) else { return };
    s.set_selected(c.id, item);
    s.send_event(PickEvent::ItemSelected { id: c.id, item });
}

/// Windows' split Open / Save button for `EnableOpenDropDown`: the left part is the dialog's
/// primary action, the arrow opens the app's items. Choosing an item sets the selection the app
/// reads in `GetSelectedControlItem` and answers the dialog, as Windows' dialog does; opening
/// the list is the only `OnControlActivating` (there is no `OnItemSelected`). When one
/// normal file-system item on an NTFS volume is selected (not a cloud placeholder or other
/// reparse point), Windows' own "Show previous versions" item is appended; choosing it moves the
/// dialog itself to the shell's Previous Versions results folder and leaves the dialog open.
fn split_ok_button(
    s: &Rc<PickSession>,
    drop: &Control,
    previous: Option<PathBuf>,
    fallback: SharedString,
    focused: bool,
    ok_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    p: &Palette,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    use gpui_kit::assets::IconName as L;
    let id = drop.id;
    let on = control_enabled(drop);
    let label: SharedString = {
        let words = dropdown_label(drop);
        if words.trim().is_empty() { fallback } else { words.into() }
    };
    let activating_session = s.clone();
    let activating: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |_window, _cx| {
        if activating_session.control_enabled(id) {
            activating_session.send_event(PickEvent::ControlActivating { id });
        }
    });
    let choices_session = s.clone();
    let me = cx.entity().downgrade();
    let choices = move |_cx: &App| -> Vec<crate::select_box::Choice> {
        let Some(c) = choices_session.control(id) else { return Vec::new() };
        let mut choices: Vec<crate::select_box::Choice> = c
            .items
            .iter()
            .filter(|i| item_visible(i))
            .map(|item| {
                let item_id = item.id;
                let enabled = item_enabled(item);
                let me = me.clone();
                crate::select_box::Choice::new(label_text(&item.label), item.id == c.selected, move |window, cx| {
                    if !enabled {
                        return;
                    }
                    if let Some(ws) = me.upgrade() {
                        ws.update(cx, |ws, cx| {
                            if let Some(s) = ws.picker()
                                && s.control_enabled(id)
                            {
                                s.set_selected(id, item_id);
                                s.send_event(PickEvent::ItemSelected { id, item: item_id });
                                accept(ws, window, cx);
                            }
                            cx.notify();
                        });
                    }
                })
            })
            .collect();
        // Windows adds its own previous-versions command to this list when one file-system item
        // is selected and the shell offers that verb (a deleted item or a FAT volume has no
        // previous-versions page).
        if let Some(path) = previous.clone()
            && choices_session.previous_versions_available(&path)
        {
            // (a divider only when there are app items above it)
            let divider = !choices.is_empty();
            let me = me.clone();
            let item = crate::select_box::Choice::new(
                t!("Önceki sürümleri göster"),
                false,
                move |_window, cx| {
                    let target = path.clone();
                    let Some(parsing) = rf_win::fileinfo::previous_versions_parsing_name(&target)
                    else {
                        return;
                    };
                    let fallback = target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let display = rf_win::sta::call(std::time::Duration::from_secs(1), {
                        let parsing = parsing.clone();
                        move || rf_win::shellfolder::display_name(&parsing)
                    })
                    .flatten()
                    .unwrap_or(fallback);
                    if let Some(ws) = me.upgrade() {
                        ws.update(cx, |ws, cx| {
                            let view = ws.active_view();
                            view.update(cx, |view, cx| {
                                view.navigate(
                                    Location::Shell {
                                        parsing,
                                        name: display,
                                    },
                                    cx,
                                )
                            });
                        });
                    }
                },
            )
            .with_icon(L::ClockArrowLeft);
            choices.push(if divider { item.with_divider() } else { item });
        }
        choices
    };
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let opener = crate::select_box::opener_for(format!("pick-ok-drop-{id}"), bounds.clone(), Some(activating.clone()), choices);
    s.key_openers.borrow_mut().insert(id, opener.clone());
    let arrow_opener = opener.clone();
    let primary = cx.entity().downgrade();
    let drop_bounds = bounds.clone();
    h_flex()
        .id("pick-ok")
        .relative()
        .h(px(36.))
        .min_w(px(104.))
        .flex_shrink_0()
        .rounded(theme::RADIUS_SM)
        .bg(p.accent)
        .text_color(p.accent_text)
        .font_weight(FontWeight::SEMIBOLD)
        .when(!on, |d| d.opacity(0.4))
        .when(focused, |d| d.border_2().border_color(p.text))
        .child(canvas(move |b, _, _| { ok_at.set(Some(b)); drop_bounds.set(b); }, |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .child(
            div()
                .id("pick-ok-primary")
                .flex_1()
                .h_full()
                .pl_4()
                .pr_2()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|d| d.opacity(0.9))
                .on_click(move |_, window, cx| {
                    if let Some(ws) = primary.upgrade() {
                        ws.update(cx, |ws, cx| accept(ws, window, cx));
                    }
                })
                .child(label),
        )
        .child(div().w(px(1.)).h(px(20.)).flex_shrink_0().bg(p.accent_text).opacity(0.35))
        .child(
            div()
                .id("pick-ok-arrow")
                .w(px(28.))
                .h_full()
                .flex()
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(!on, |d| d.cursor_default())
                .when(on, |d| d.hover(|d| d.opacity(0.9)).on_click(move |_, window, cx| arrow_opener.open(window, cx)))
                .child(Icon::new(L::ChevronDown).size(px(14.))),
        )
        .into_any_element()
}

/// One of the app's edit boxes: its text field and the events the app gets from it. Used for
/// the boxes in the request and for one the app adds while the dialog is open.
pub(crate) fn add_pick_edit(ws: &mut Workspace, id: u32, text: String, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let state = cx.new(|cx| InputState::new(window, cx).default_value(text));
    let sub = cx.subscribe_in(&state, window, {
        let s = s.clone();
        move |_ws: &mut Workspace, state, ev: &InputEvent, _window, cx| match ev {
            InputEvent::Focus => s.send_event(PickEvent::ControlActivating { id }),
            InputEvent::Change | InputEvent::Blur => {
                s.send_event(PickEvent::EditText { id, text: state.read(cx).value().to_string() });
            }
            _ => {}
        }
    });
    s.edits.borrow_mut().insert(id, state);
    s._edit_subs.borrow_mut().push(sub);
    cx.notify();
}

/// An edit box: the input the app can also write into while the dialog is open.
fn edit_control(c: &Control, s: &PickSession, p: &Palette) -> AnyElement {
    let edit = s.edits.borrow().get(&c.id).cloned();
    let label = label_text(&c.label);
    let on = control_enabled(c);
    let mut column = v_flex().w_full().gap_1().when(!on, |d| d.opacity(0.4));
    if !label.is_empty() {
        column = column.child(div().text_xs().text_color(p.text_secondary).child(label));
    }
    match edit {
        Some(edit) => column
            .child(
                div()
                    .w_full()
                    .h(px(H_EDIT))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .border_1()
                    .border_color(p.border)
                    .child(crate::text_menu::input(&edit).appearance(false)),
            )
            .into_any_element(),
        None => column.into_any_element(),
    }
}

/// Whether a visual group (the `StartVisualGroup` at `start`) contains a control worth showing:
/// Windows shows no label for an empty group.
/// Whether the group starting at `start` has a visible control that stays in the band. A group
/// whose only control went to the command area shows its label there instead (Windows puts the
/// label left of that lone control).
fn group_has_panel_content(controls: &[Control], start: usize, lone: bool) -> bool {
    let mut depth = 0usize;
    for c in &controls[start + 1..] {
        match c.kind {
            ControlKind::GroupStart => depth += 1,
            ControlKind::GroupEnd => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ if control_visible(c)
                && placement(c.kind, c.prominent, lone) == Placement::Panel =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// Where Windows puts one of the app's controls. Pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    /// The band above the name field.
    Panel,
    /// The row beside Open / Save.
    Command,
}

fn command_kind(kind: ControlKind) -> bool {
    matches!(kind, ControlKind::PushButton | ControlKind::CheckButton | ControlKind::ComboBox | ControlKind::Menu)
}

/// Windows' placement rule, measured with every combination in the `--native` probe: a push
/// button, check box, combo box or menu goes to the command area only when it is the dialog's
/// single visible control - a visual group does not keep it in the band; as soon as there is a
/// second visible control, every one of them stays in the band. `MakeProminent` moves any of
/// those four kinds beside Open / Save at any count; an `EnableOpenDropDown` control is the
/// Open / Save button itself. Text, edit boxes, radio lists and separators are never command
/// controls.
fn placement(kind: ControlKind, prominent: bool, lone: bool) -> Placement {
    let command = kind == ControlKind::DropDown || (command_kind(kind) && (prominent || lone));
    if command { Placement::Command } else { Placement::Panel }
}

/// Whether the control set has exactly one visible control that is not group marker or an
/// `EnableOpenDropDown` drop-down. That single control is the one Windows puts beside Open /
/// Save; a drop-down does not count because it is the Open / Save button itself.
fn lone_band_control(controls: &[Control]) -> bool {
    let mut count = 0;
    for c in controls {
        if !control_visible(c) || matches!(c.kind, ControlKind::GroupStart | ControlKind::GroupEnd | ControlKind::DropDown) {
            continue;
        }
        count += 1;
        if count > 1 { return false; }
    }
    count == 1
}

/// One row of the panel: a group label, a separator, or a control in the 135 px column.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PanelRow {
    /// Windows draws no label for a group with no visible controls in it.
    GroupLabel(String),
    Separator,
    Control(Control),
}

/// What the panel shows, in the app's order: the text controls (Windows' narrow left column,
/// or side-by-side cells when there is nothing else) and the control column's rows. Pure;
/// `controls_panel` only renders it.
#[derive(Debug, Default, PartialEq, Eq)]
struct PanelPlan {
    texts: Vec<String>,
    rows: Vec<PanelRow>,
}

fn panel_plan(controls: &[Control]) -> PanelPlan {
    let mut plan = PanelPlan::default();
    let lone = lone_band_control(controls);
    for (i, c) in controls.iter().enumerate() {
        if !control_visible(c) {
            continue;
        }
        if placement(c.kind, c.prominent, lone) == Placement::Command {
            continue;
        }
        match c.kind {
            ControlKind::Text => plan.texts.push(label_text(&c.label)),
            ControlKind::GroupEnd => {}
            ControlKind::GroupStart => {
                if group_has_panel_content(controls, i, lone) {
                    plan.rows.push(PanelRow::GroupLabel(label_text(&c.label)));
                }
            }
            ControlKind::Separator => plan.rows.push(PanelRow::Separator),
            ControlKind::DropDown => {}
            ControlKind::PushButton
            | ControlKind::CheckButton
            | ControlKind::ComboBox
            | ControlKind::Menu
            | ControlKind::RadioButtonList
            | ControlKind::EditBox => plan.rows.push(PanelRow::Control(c.clone())),
        }
    }
    plan
}

/// The app's controls above the name field, in Windows' own arrangement (from the `--native`
/// reference): text controls in a narrow left column, every other control in a vertical 135 px
/// column, a group's label at the top of the group; `MakeProminent`'s buttons go beside Open.
fn controls_panel(
    s: &Rc<PickSession>,
    keyed: Option<Keyed>,
    p: &Palette,
    rem: Pixels,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let controls = s.controls.borrow().clone();
    let plan = panel_plan(&controls);
    if plan.texts.is_empty() && plan.rows.is_empty() {
        return None;
    }
    // With texts alone, Windows lays them out side by side (one 135 px cell each); beside
    // other controls they form the left text column.
    if plan.rows.is_empty() {
        let cells = plan.texts.into_iter().map(|t| {
            div().w(px(CTRL_COL_W)).min_h(px(H_TEXT)).text_sm().text_color(p.text_secondary).child(t).into_any_element()
        });
        return Some(h_flex().w_full().items_start().gap_6().children(cells).into_any_element());
    }
    let text_col = (!plan.texts.is_empty()).then(|| {
        let cells = plan.texts.into_iter().map(|t| {
            div().w(px(TEXT_COL_W)).min_h(px(H_TEXT)).text_sm().text_color(p.text_secondary).child(t).into_any_element()
        });
        v_flex().w(px(TEXT_COL_W)).gap_0().children(cells).into_any_element()
    });
    let rows = plan.rows.into_iter().map(|row| match row {
        PanelRow::GroupLabel(label) => {
            div().w_full().pt_1().text_xs().text_color(p.text_secondary).child(label).into_any_element()
        }
        PanelRow::Separator => div().w_full().h(px(1.)).bg(p.divider).into_any_element(),
        PanelRow::Control(c) => match c.kind {
            ControlKind::PushButton => push_button(&c, keyed, p, cx),
            ControlKind::CheckButton => check_button(&c, keyed, p, rem, cx),
            ControlKind::ComboBox | ControlKind::Menu => choice_control(&c, s, p, cx, None),
            ControlKind::RadioButtonList => radio_control(&c, keyed, p, cx),
            ControlKind::EditBox => edit_control(&c, s, p),
            _ => div().into_any_element(),
        },
    });
    let cols = h_flex()
        .w_full()
        .items_start()
        .gap_6()
        .children(text_col)
        .child(v_flex().w(px(CTRL_COL_W)).gap_1().children(rows));
    Some(cols.into_any_element())
}

/// The command area beside Open / Save, in Windows' own pattern: a lone push button, check box,
/// combo box or menu, or any of those made prominent. With a second visible control the band is
/// used instead. A group label whose only control is here is drawn left of it, as Windows'
/// dialog does. (`EnableOpenDropDown` is the Open / Save button itself and is skipped here.)
fn command_controls(
    s: &Rc<PickSession>,
    keyed: Option<Keyed>,
    p: &Palette,
    rem: Pixels,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    let controls = s.controls.borrow().clone();
    let lone = lone_band_control(&controls);
    let mut group: Option<(usize, String)> = None;
    let mut group_label_drawn = false;
    let mut out = Vec::new();
    for (i, c) in controls.iter().enumerate() {
        match c.kind {
            ControlKind::GroupStart => {
                group = Some((i, label_text(&c.label)));
                group_label_drawn = false;
            }
            ControlKind::GroupEnd => group = None,
            _ => {}
        }
        if !control_visible(c) {
            continue;
        }
        // (`EnableOpenDropDown` is the Open / Save button itself, drawn in the action row below)
        if c.kind == ControlKind::DropDown {
            continue;
        }
        if placement(c.kind, c.prominent, lone) != Placement::Command {
            continue;
        }
        if let Some((start, label)) = &group
            && !group_label_drawn
            && !group_has_panel_content(&controls, *start, lone)
        {
            out.push(div().text_xs().text_color(p.text_secondary).child(label.clone()).into_any_element());
            group_label_drawn = true;
        }
        match c.kind {
            ControlKind::PushButton => {
                // (command-area sizes, whatever the app called MakeProminent for)
                let mut cc = c.clone();
                cc.prominent = true;
                out.push(push_button(&cc, keyed, p, cx));
            }
            ControlKind::CheckButton => {
                let mut cc = c.clone();
                cc.prominent = true;
                out.push(check_button(&cc, keyed, p, rem, cx));
            }
            // (36 high like Open / Cancel and the file type box; wide enough for the label)
            ControlKind::ComboBox => out.push(choice_control(c, s, p, cx, Some((180., 36.)))),
            ControlKind::Menu => out.push(choice_control(c, s, p, cx, Some((104., 36.)))),
            _ => {}
        }
    }
    out
}

/// The size the user left the dialog at, else room for the list and the preview side by side: 1100x700, at most 70 % of the screen
/// (issue 89: 1240x780 up to 85 % covered nearly all of a 1080p laptop's screen at its usual scaling).
pub(crate) fn picker_size(display: Option<DisplayId>, cx: &App) -> Size<Pixels> {
    let on = display.and_then(|id| cx.displays().into_iter().find(|d| d.id() == id)).or_else(|| cx.primary_display());
    let screen = on.map(|d| d.bounds().size).unwrap_or(size(px(1920.), px(1080.)));
    picker_size_for(cx.global::<crate::settings::Settings>().picker_size, screen)
}

/// The display the window `owner` is on (a display's id is its monitor's handle), when the toolkit lists it.
fn owner_display(owner: isize, cx: &App) -> Option<DisplayId> {
    if owner == 0 {
        return None;
    }
    let id = DisplayId::new(rf_win::dock::monitors::monitor_of_window(owner)? as u64);
    cx.displays().into_iter().any(|d| d.id() == id).then_some(id)
}

fn picker_size_for(kept: Option<[u16; 2]>, screen: Size<Pixels>) -> Size<Pixels> {
    match kept {
        // (a size kept on a bigger screen still fits this one)
        Some([w, h]) => size(px(f32::from(w)).min(screen.width * 0.95).max(px(640.)), px(f32::from(h)).min(screen.height * 0.95).max(px(400.))),
        None => size(px(1100.).min(screen.width * 0.7), px(700.).min(screen.height * 0.7)),
    }
}

#[cfg(test)]
mod control_tests {
    // (not `super::*`: GPUI's own `test` attribute would come with it)
    use super::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOREADONLYRETURN, FOS_SHAREAWARE,
        FOS_STRICTFILETYPES, Keyed, PanelPlan, PanelRow, Placement, ShareStep, app_key,
        group_has_panel_content, is_filesystem_path, key_stops, label_text, lone_band_control,
        mnemonic, mnemonic_control, option_problem, panel_plan, path_file_name, placement,
        share_step, under_root,
    };
    use rustyfiles_dialog::proto::{
        CDCS_ENABLED, CDCS_ENABLEDVISIBLE, CDCS_VISIBLE, Control, ControlKind,
    };
    use std::path::{Path, PathBuf};

    fn c(id: u32, kind: ControlKind) -> Control {
        Control { id, kind, label: format!("label {id}"), state: CDCS_ENABLEDVISIBLE, ..Default::default() }
    }

    fn hidden(mut c: Control) -> Control {
        c.state = CDCS_ENABLED;
        c
    }

    #[test]
    fn labels_drop_mnemonics_but_keep_a_literal_ampersand() {
        assert_eq!(label_text("&Open"), "Open");
        assert_eq!(label_text("Save && Close"), "Save & Close");
        assert_eq!(label_text("a&b"), "ab");
        assert_eq!(label_text("&"), "");
        assert_eq!(label_text("&&&x"), "&x");
        assert_eq!(label_text("plain"), "plain");
    }

    #[test]
    fn the_mnemonic_is_the_letter_after_the_first_single_ampersand() {
        assert_eq!(mnemonic("&Open"), Some('O'));
        assert_eq!(mnemonic("Save && Close"), None, "a literal ampersand is not a mnemonic");
        assert_eq!(mnemonic("Save && &Close"), Some('C'));
        assert_eq!(mnemonic("a&b"), Some('b'));
        assert_eq!(mnemonic("&&&x"), Some('x'));
        assert_eq!(mnemonic("plain"), None);

        let mut button = c(1, ControlKind::PushButton);
        button.label = "&Open".into();
        let mut check = c(2, ControlKind::CheckButton);
        check.label = "&Other".into();
        assert_eq!(mnemonic_control(&[button.clone(), check.clone()], 'o'), Some((1, ControlKind::PushButton)));
        assert_eq!(mnemonic_control(&[button.clone(), check.clone()], 'O'), Some((1, ControlKind::PushButton)), "case does not matter");
        assert_eq!(mnemonic_control(&[button.clone(), check], 'z'), None);

        // (a control that is not shown or not enabled is not reached)
        let mut hidden = button.clone();
        hidden.state = CDCS_ENABLED;
        assert_eq!(mnemonic_control(&[hidden], 'o'), None, "a hidden control is not reached");
        let mut disabled = c(2, ControlKind::CheckButton);
        disabled.label = "&Other".into();
        disabled.state = CDCS_VISIBLE;
        assert_eq!(mnemonic_control(&[disabled], 'o'), None);
    }

    #[test]
    fn placement_follows_windows_rules() {
        for kind in [ControlKind::PushButton, ControlKind::CheckButton, ControlKind::ComboBox, ControlKind::Menu] {
            assert_eq!(placement(kind, false, false), Placement::Panel, "{kind:?} among other controls");
            assert_eq!(placement(kind, false, true), Placement::Command, "{kind:?} as the only control");
            assert_eq!(placement(kind, true, false), Placement::Command, "{kind:?} made prominent");
            assert_eq!(placement(kind, true, true), Placement::Command, "{kind:?} alone and prominent");
        }
        for kind in [
            ControlKind::RadioButtonList,
            ControlKind::EditBox,
            ControlKind::Text,
            ControlKind::Separator,
            ControlKind::GroupStart,
            ControlKind::GroupEnd,
        ] {
            assert_eq!(placement(kind, false, false), Placement::Panel, "{kind:?}");
            assert_eq!(placement(kind, true, false), Placement::Panel, "{kind:?}, prominent");
            assert_eq!(placement(kind, false, true), Placement::Panel, "{kind:?}, the only control");
        }
        assert_eq!(placement(ControlKind::DropDown, false, false), Placement::Command, "the split drop-down is the Open / Save button");
        assert_eq!(placement(ControlKind::DropDown, false, true), Placement::Command, "the split drop-down is the Open / Save button");
    }

    #[test]
    fn strict_types_and_read_only_answers_are_refused() {
        let txt = std::path::PathBuf::from(r"C:\pictures\a.txt");
        assert!(
            option_problem(
                FOS_STRICTFILETYPES,
                "*.md",
                std::slice::from_ref(&txt),
                path_file_name
            )
            .is_some(),
            "a .txt under a *.md filter"
        );
        assert!(
            option_problem(
                FOS_STRICTFILETYPES,
                "*.txt",
                std::slice::from_ref(&txt),
                path_file_name
            )
            .is_none(),
            "a matching type"
        );
        assert!(
            option_problem(
                FOS_STRICTFILETYPES,
                "",
                std::slice::from_ref(&txt),
                path_file_name
            )
            .is_none(),
            "no filter to enforce"
        );

        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rf-picker-ro-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ro.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(
            option_problem(
                FOS_NOREADONLYRETURN,
                "",
                std::slice::from_ref(&file),
                path_file_name
            )
            .is_none(),
            "a writable file"
        );
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions.clone()).unwrap();
        assert!(
            option_problem(
                FOS_NOREADONLYRETURN,
                "",
                std::slice::from_ref(&file),
                path_file_name
            )
            .is_some(),
            "a read-only file"
        );
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(&file, permissions);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_file_system_paths_pass_forcefilesystem() {
        assert!(is_filesystem_path(Path::new(r"C:\a.txt")));
        assert!(is_filesystem_path(Path::new(r"\\server\share\a.txt")));
        assert!(is_filesystem_path(Path::new(r"\\?\C:\a.txt")));
        assert!(is_filesystem_path(Path::new(r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a.txt")));
        assert!(!is_filesystem_path(Path::new("ftp://example.com/a.txt")));
        assert!(!is_filesystem_path(Path::new("shell:RecycleBinFolder")));
        assert!(!is_filesystem_path(Path::new(r"\\.\PhysicalDrive0")));
        assert!(!is_filesystem_path(Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolume1\a.txt")));

        let ftp = PathBuf::from("ftp://example.com/a.txt");
        assert!(
            option_problem(
                FOS_FORCEFILESYSTEM,
                "",
                std::slice::from_ref(&ftp),
                path_file_name
            )
            .is_some()
        );
        assert!(
            option_problem(
                FOS_FORCEFILESYSTEM,
                "",
                std::slice::from_ref(&PathBuf::from(r"C:\a.txt")),
                path_file_name
            )
            .is_none()
        );
        // A shell item has no path to stat; its shown name is what the type filter sees.
        let shell =
            PathBuf::from(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_1\IMG_0001.jpg");
        assert!(!is_filesystem_path(&shell));
        assert!(
            option_problem(
                FOS_FILEMUSTEXIST,
                "*.jpg",
                std::slice::from_ref(&shell),
                path_file_name
            )
            .is_none()
        );
        assert!(
            option_problem(
                FOS_STRICTFILETYPES,
                "*.png",
                std::slice::from_ref(&shell),
                |_| "IMG_0001.jpg".to_string()
            )
            .is_some(),
            "a phone photo under a *.png filter"
        );
        assert!(
            option_problem(
                FOS_STRICTFILETYPES,
                "*.jpg",
                std::slice::from_ref(&shell),
                |_| "IMG_0001.jpg".to_string()
            )
            .is_none(),
            "a matching phone photo"
        );
    }

    #[test]
    fn file_must_exist_refuses_a_name_that_is_no_longer_there() {
        let missing = std::env::temp_dir().join(format!("rf-picker-missing-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        assert!(
            option_problem(
                FOS_FILEMUSTEXIST,
                "",
                std::slice::from_ref(&missing),
                path_file_name
            )
            .is_some()
        );
        let dir = std::env::temp_dir();
        assert!(
            option_problem(
                FOS_FILEMUSTEXIST,
                "",
                std::slice::from_ref(&dir),
                path_file_name
            )
            .is_none(),
            "a folder is an existing item"
        );
    }

    #[test]
    fn a_held_file_is_asked_about_only_under_shareaware() {
        assert_eq!(share_step(true, 0, false), ShareStep::Answer, "a file nobody holds");
        assert_eq!(share_step(true, FOS_SHAREAWARE, false), ShareStep::Answer);
        assert_eq!(share_step(true, FOS_SHAREAWARE, true), ShareStep::Ask, "Windows asks when FOS_SHAREAWARE is set");
        assert_eq!(share_step(true, 0, true), ShareStep::Warn, "without the bit the dialog shows its own message");
        assert_eq!(share_step(false, FOS_SHAREAWARE, true), ShareStep::Warn, "an old DLL has no OnShareViolation");
    }

    #[test]
    fn a_drop_down_is_not_the_band_control_that_decides_the_lone_rule() {
        let push = c(1, ControlKind::PushButton);
        let text = c(2, ControlKind::Text);
        let drop = c(3, ControlKind::DropDown);
        assert!(!lone_band_control(&[]));
        assert!(lone_band_control(&[push.clone()]));
        assert!(!lone_band_control(&[push.clone(), text]));
        assert!(!lone_band_control(&[drop.clone()]), "a lone drop-down is already a command, not a band control");
        assert!(lone_band_control(&[drop, push.clone()]), "one band control beside a drop-down");
        assert!(!lone_band_control(&[hidden(push)]), "a hidden control is not laid out");
        assert!(lone_band_control(&[c(1, ControlKind::GroupStart), c(2, ControlKind::PushButton), c(3, ControlKind::GroupEnd)]));
        assert!(lone_band_control(&[c(1, ControlKind::Separator)]), "a separator counts as a control");
    }

    #[test]
    fn an_empty_group_shows_no_label() {
        let controls = [c(1, ControlKind::GroupStart), c(2, ControlKind::GroupEnd)];
        assert_eq!(panel_plan(&controls), PanelPlan::default(), "an empty group draws nothing");

        let controls = [c(1, ControlKind::GroupStart), hidden(c(2, ControlKind::PushButton)), c(3, ControlKind::GroupEnd)];
        assert!(panel_plan(&controls).rows.is_empty(), "only hidden controls: still empty");

        let controls = [c(1, ControlKind::GroupStart), c(2, ControlKind::EditBox), c(3, ControlKind::GroupEnd)];
        assert_eq!(
            panel_plan(&controls).rows,
            [PanelRow::GroupLabel("label 1".into()), PanelRow::Control(c(2, ControlKind::EditBox))],
            "the label is the group's first row, then its controls"
        );
    }

    #[test]
    fn a_lone_grouped_command_control_leaves_the_panel_to_the_command_area() {
        let controls = [c(1, ControlKind::GroupStart), c(2, ControlKind::PushButton), c(3, ControlKind::GroupEnd)];
        assert_eq!(panel_plan(&controls), PanelPlan::default(), "Windows puts the lone button and its group label beside Open");
        assert!(!group_has_panel_content(&controls, 0, lone_band_control(&controls)), "no band row: the label travels with the button");
        let panel = [c(1, ControlKind::GroupStart), c(2, ControlKind::EditBox), c(3, ControlKind::GroupEnd)];
        assert!(group_has_panel_content(&panel, 0, lone_band_control(&panel)), "an edit box keeps the group in the band");
    }

    #[test]
    fn a_second_control_keeps_a_command_kind_in_the_band() {
        let controls = [c(1, ControlKind::PushButton), c(2, ControlKind::Text)];
        let plan = panel_plan(&controls);
        assert_eq!(plan.texts, ["label 2"]);
        assert_eq!(plan.rows, [PanelRow::Control(c(1, ControlKind::PushButton))], "two controls: the band, not beside Open");
    }

    #[test]
    fn a_nested_empty_group_shows_no_label() {
        let controls = [
            c(1, ControlKind::GroupStart),
            c(2, ControlKind::GroupStart),
            c(3, ControlKind::GroupEnd),
            c(4, ControlKind::EditBox),
            c(5, ControlKind::GroupEnd),
        ];
        let labels: Vec<String> = panel_plan(&controls)
            .rows
            .into_iter()
            .filter_map(|r| match r {
                PanelRow::GroupLabel(label) => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["label 1"], "only the group with a control in it gets a label");
    }

    #[test]
    fn a_lone_text_control_is_laid_out_alone() {
        // text is never a command control, so a lone text stays in the band and has no column
        // beside it: Windows draws lone texts side by side, which `controls_panel` does for an
        // empty `rows`.
        let plan = panel_plan(&[c(1, ControlKind::Text)]);
        assert_eq!(plan.texts, ["label 1"]);
        assert!(plan.rows.is_empty(), "{plan:?}");
    }

    #[test]
    fn texts_form_the_left_column_beside_panel_controls() {
        let controls = [
            c(4, ControlKind::GroupStart),
            c(1, ControlKind::Text),
            c(2, ControlKind::PushButton),
            c(5, ControlKind::GroupEnd),
            c(3, ControlKind::Text),
        ];
        let plan = panel_plan(&controls);
        assert_eq!(plan.texts, ["label 1", "label 3"], "texts stay in the left column, in order");
        assert_eq!(
            plan.rows,
            [PanelRow::GroupLabel("label 4".into()), PanelRow::Control(c(2, ControlKind::PushButton))],
            "the grouped button stays in the panel"
        );
    }

    #[test]
    fn hidden_controls_are_not_planned() {
        let controls = [hidden(c(1, ControlKind::PushButton)), c(2, ControlKind::Text), c(3, ControlKind::Separator)];
        let plan = panel_plan(&controls);
        assert_eq!(plan.texts, ["label 2"]);
        assert_eq!(plan.rows, [PanelRow::Separator], "a hidden control leaves no row");
    }

    #[test]
    fn a_client_guid_keeps_a_dialogs_state_on_its_own() {
        use rustyfiles_dialog::proto::Request;
        let mut req = Request { app: r"C:\Apps\Editor.exe".into(), ..Default::default() };
        assert_eq!(app_key(&req), r"c:\apps\editor.exe", "without a GUID the app names the state");
        req.client_guid = "A1B2".into();
        assert_eq!(app_key(&req), "guid:a1b2", "a GUID keeps this dialog's folder apart");
        req.app.clear();
        assert_eq!(app_key(&req), "guid:a1b2", "the GUID is enough");
    }

    #[test]
    fn the_navigation_root_keeps_the_view_inside_it() {
        assert!(under_root("", Path::new(r"D:\anything")), "no root: every folder");
        assert!(under_root(r"C:\Project", Path::new(r"C:\Project")), "the root itself");
        assert!(under_root(r"C:\Project", Path::new(r"C:\Project\src\main.rs")), "below it");
        assert!(under_root(r"C:\Project\", Path::new(r"c:\project\SRC")), "case and a trailing separator do not matter");
        assert!(!under_root(r"C:\Project", Path::new(r"C:\Project2")), "a name that only starts the same");
        assert!(!under_root(r"C:\Project", Path::new(r"C:\")), "above it");
        assert!(!under_root(r"C:\Project", Path::new(r"D:\Project")), "another drive");
    }

    #[test]
    fn the_strips_tab_order_follows_the_apps_controls() {
        let disabled = |mut c: Control| {
            c.state = CDCS_VISIBLE;
            c
        };
        let controls = [
            c(1, ControlKind::GroupStart),
            c(2, ControlKind::Text),
            c(3, ControlKind::PushButton),
            hidden(c(4, ControlKind::CheckButton)),
            disabled(c(5, ControlKind::ComboBox)),
            c(6, ControlKind::EditBox),
            c(7, ControlKind::GroupEnd),
            c(8, ControlKind::RadioButtonList),
            c(9, ControlKind::DropDown),
        ];
        assert_eq!(
            key_stops(&controls, true),
            [Keyed::Control(3), Keyed::Control(6), Keyed::Control(8), Keyed::Filter, Keyed::Ok, Keyed::Cancel],
            "visible, enabled controls with a keyboard, in the app's order; the split drop-down is Open itself, then the file type, Open, Cancel"
        );
        assert_eq!(key_stops(&[], false), [Keyed::Ok, Keyed::Cancel], "no app controls and no file type");
    }

    #[test]
    fn a_prominent_control_leaves_its_group_for_the_command_area() {
        let mut prominent = c(2, ControlKind::PushButton);
        prominent.prominent = true;
        let controls = [c(1, ControlKind::GroupStart), prominent, c(3, ControlKind::Text), c(4, ControlKind::GroupEnd)];
        let plan = panel_plan(&controls);
        assert_eq!(plan.texts, ["label 3"]);
        assert_eq!(plan.rows, [PanelRow::GroupLabel("label 1".into())], "the group is not empty, but its button is a command");
    }
}

#[cfg(test)]
mod size_tests {
    #[test]
    fn only_a_dialogs_pipe_is_opened() {
        assert!(super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-1234-0-0123456789abcdef0123456789abcdef"));
        assert!(!super::is_pick_pipe(r"\\host\share\x"));
        assert!(!super::is_pick_pipe(r"C:\Users\me\secret.txt"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\rustyfiles-pick-..\x"));
        assert!(!super::is_pick_pipe(r"\\.\pipe\other"));
    }

    // (not `super::*`: GPUI's own `test` attribute would come with it)
    use super::picker_size_for;
    use gpui_kit::{px, size};

    #[test]
    fn the_dialog_opens_at_the_size_it_was_left_at_within_the_screen() {
        let laptop = size(px(1280.), px(720.));
        let first = picker_size_for(None, laptop);
        assert!(first.width <= px(896.) && first.height <= px(504.), "at most 70 % of a 1080p laptop at 150 %: {first:?}");
        assert_eq!(picker_size_for(None, size(px(2560.), px(1440.))), size(px(1100.), px(700.)));
        assert_eq!(picker_size_for(Some([900, 560]), laptop), size(px(900.), px(560.)));
        let big = picker_size_for(Some([2400, 1300]), laptop);
        assert!(big.width <= px(1216.) && big.height <= px(684.), "{big:?}");
    }
}

/// The folders the window may start in, the first one that exists wins: the one pinned for the app, then the app's own choice; when
/// the app named no folder itself (only a default), the folder it was last finished in comes before that default. Pure.
///
/// WHY (HANO on Discord, 2026-12-05: "possible to have the file save the previous folder for open and save dialogs?"). Windows' own
/// dialog keeps, per program, the folder it was last used in, and starts there when the program asks for no folder. rustyfiles'
/// window read that memory (the DLL's `GetFolder` fallback) but a pick made in it never updated it, so an app kept opening where
/// Windows' dialog had last been, days ago.
fn start_folders(pinned: Option<String>, last: Option<String>, req: &Request) -> Vec<String> {
    let mut out: Vec<String> = pinned.into_iter().collect();
    if req.folder_from_app == Some(false) {
        out.extend(last);
    }
    out.extend(req.folder.clone());
    out
}

/// The folder a finished pick is remembered by: the folder itself when one was picked, else the folder of the first file.
fn finished_folder(mode: Mode, paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    if mode == Mode::Folder || first.is_dir() { Some(first.clone()) } else { first.parent().map(Path::to_path_buf) }
}

fn open_window(
    pipe: File,
    req: Request,
    updates: Option<futures::channel::mpsc::UnboundedReceiver<PickUpdate>>,
    cx: &mut App,
) {
    crate::preview_trace::process_facts("picker: window requested");
    dialog_log(&format!("app picker: window requested at {} ms", rf_win::process_age_ms()));
    let key = app_key(&req);
    // `ClearClientData`: the dialog's last folder is forgotten (as Windows forgets its cache)
    if req.clear_client_data {
        crate::settings::update(cx, |s| {
            s.dialog_folders.remove(&key);
        });
    }
    // (bounded: a folder on a place that has to wake up first, a WSL distribution, must not hold the dialog's window back)
    let (pinned, last) = cx.try_global::<crate::settings::Settings>().map_or((None, None), |s| {
        let key = app_key(&req);
        (s.dialog_folders.get(&key).cloned(), s.dialog_last_folders.get(&key).cloned())
    });
    // the folder pinned for this app comes first, then the app's own choice (the one it was last
    // finished in before that, when the app only named a default), and the folder resolves the way
    // a shell place does (a phone's storage, a library, `::{GUID}`), not only as a path
    let start = start_folders(pinned, last, &req)
        .into_iter()
        .find_map(|s| {
            // This PC / the Recycle Bin: our own pages for the shell's two well-known roots.
            if let Some(loc) = Location::from_shell_name(&s) {
                return Some(loc);
            }
            let p = PathBuf::from(&s);
            if crate::is_dir_bounded(p.clone(), std::time::Duration::from_secs(2)) != Some(false) {
                return Some(Location::Path(p));
            }
            // A shell folder without a path (a phone's storage, a library, Network): ask the
            // shell, off the UI thread and bounded, as the app's `SetFolder` gave its item.
            if let Some(place) = crate::shell_place_bounded(&s, std::time::Duration::from_secs(3)) {
                return Some(Location::Shell {
                    parsing: place.parsing,
                    name: place.name,
                });
            }
            // The shell may be slow to wake a device, or its enumerator check may time out: a
            // `::{GUID}` / `shell:` argument is still the item the app asked to start in.
            let low = s.to_ascii_lowercase();
            (low.starts_with("::{") || low.starts_with("shell:")).then(|| Location::Shell {
                name: rf_win::shellfolder::last_segment(&s).to_string(),
                parsing: s,
            })
        })
        .unwrap_or(Location::Home);
    dialog_log(&format!(
        "app picker: starts at {start:?} (app asked for {:?})",
        req.folder
    ));
    let title = {
        let base = if req.title.trim().is_empty() { mode_title(req.mode).to_string() } else { req.title.clone() };
        if req.app.is_empty() { base } else { format!("{base} — {}", req.app.trim_end_matches(".exe")) }
    };
    let owner = req.owner;
    // On the monitor of the window that asked, as Windows' own dialog is (issue 1022: an app on the second monitor got its Open
    // dialog in the middle of the primary one). Without an owner, or with one whose monitor the toolkit does not list: the primary.
    let display = owner_display(owner, cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, picker_size(display, cx), cx))),
        display_id: display,
        window_min_size: Some(size(px(640.), px(400.))),
        window_background: crate::theme::window_material(WindowBackgroundAppearance::MicaBackdrop),
        ..gpui_kit::component::TitleBar::window_options()
    };
    // the folders open in rustyfiles' own windows come along as tabs (issue 226), after the one the dialog starts in
    let start_path = start.path().map(Path::to_path_buf);
    let others: Vec<PathBuf> = crate::workspace::open_folders(cx)
        .into_iter()
        .filter(|p| start_path.as_ref().is_none_or(|s| !s.as_os_str().eq_ignore_ascii_case(p.as_os_str())))
        // `SetNavigationRoot`: a tab outside the root would be a way around it
        .filter(|p| under_root(&req.navigation_root, p))
        .take(MORE_TABS)
        .collect();
    let pipe = RefCell::new(Some(pipe));
    let shown_hwnd = Rc::new(Cell::new(0isize));
    let sh = shown_hwnd.clone();
    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(&title);
        let hwnd = crate::look::window::hwnd_of(window);
        sh.set(hwnd);
        if owner != 0 {
            // stays above the app that asked, like its own dialog would
            rf_win::window::set_owner(hwnd, owner);
        }
        if owner != 0 && rf_win::window::owner_chain_topmost(owner) {
            // the app's window is "always on top" (Prism's Download File dialog, a screenshot window): a normal window, however far
            // forward, stays under it. Windows' own dialog would be topmost with its owner, so ours is too (it goes away with the picker).
            let _ = rf_win::window::set_topmost(hwnd, true);
            dialog_log("app picker: owner is always on top, picker made topmost");
        }
        dialog_log(&format!("app picker: owner topmost: {}, window topmost: {}", owner != 0 && rf_win::window::is_topmost(owner), rf_win::window::is_topmost(hwnd)));
        rf_win::window::bring_to_front(hwnd);
        dialog_log(&format!("app picker: shown at {} ms", rf_win::process_age_ms()));
        if owner != 0 {
            // setting the owner did not move us above it (see raise_above_owner)
            dialog_log(&format!("app picker: shown, above its owner: {:?}", rf_win::window::is_above(hwnd, owner)));
            raise_off_thread(hwnd);
        }
        let pipe = pipe.borrow_mut().take();
        cx.new(|cx| {
            let mut ws = Workspace::new(Some(start), None, window, cx);
            for p in others {
                ws.add_quiet_tab(Location::Path(p), window, cx);
            }
            // (the box's own words, shown while it is empty: the strip has no label beside it any more)
            let hint = name_hint(&req, &req.file_name_label);
            let name = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(req.file_name.clone()));
            // `SetCollectedProperties`: the fields the Save dialog shows for the app's properties
            // (the type's own defaults are not added: Windows' dialog added none for the types
            // tried).
            let props: Vec<(CollectedProperty, Entity<InputState>)> = req
                .collected
                .iter()
                .map(|p| {
                    let hint = if p.invitation.trim().is_empty() { p.label.clone() } else { p.invitation.clone() };
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(p.value.clone()));
                    (p.clone(), input)
                })
                .collect();
            // (what the app was told is on screen when the picker opens: only later changes are events)
            let live0 = LiveSent {
                folder: req.folder.clone().unwrap_or_default(),
                selection: Vec::new(),
                file_name: req.file_name.clone(),
                index: req.filter_index.max(1),
            };
            let places0 = req.places.clone();
            let root0 = req.navigation_root.clone();
            let filter0 = req.has_filter;
            let session = Rc::new(PickSession {
                filter_ix: Cell::new(req.filter_index.max(1)),
                filters: RefCell::new(req.filters.clone()),
                ok_text: RefCell::new(req.ok_label.clone()),
                default_ext: RefCell::new(req.default_ext.clone()),
                controls: RefCell::new(req.controls.clone()),
                cancel_label: RefCell::new(req.cancel_label.clone()),
                options: Cell::new(req.options),
                folders_visible: Cell::new(true),
                req,
                pipe: RefCell::new(pipe),
                name: name.clone(),
                last_selection: RefCell::new(Vec::new()),
                touched: Cell::new(false),
                _sub: RefCell::new(None),
                ok_at: Rc::new(Cell::new(None)),
                edits: RefCell::new(HashMap::new()),
                props: RefCell::new(props),
                _edit_subs: RefCell::new(Vec::new()),
                pending_text: RefCell::new(Vec::new()),
                last_live: RefCell::new(live0),
                pending_file_name_label: RefCell::new(None),
                pending_nav: RefCell::new(None),
                pending_save: RefCell::new(None),
                pending_file_ok: RefCell::new(None),
                pending_share: RefCell::new(None),
                prev_versions: std::sync::Arc::new((
                    std::sync::Mutex::new(HashMap::new()),
                    std::sync::Condvar::new(),
                )),
                pending_filter: RefCell::new(None),
                keyed: Cell::new(None),
                keyed_item: Cell::new(0),
                _keys: RefCell::new(None),
                window_id: window.window_handle().window_id(),
                places: RefCell::new(places0),
                navigation_root: RefCell::new(root0),
                has_filter: Cell::new(filter0),
                key_openers: RefCell::new(HashMap::new()),
                name_mru: RefCell::new(HashMap::new()),
                name_history_opener: RefCell::new(None),
            });
            let sub = cx.subscribe_in(&name, window, |ws: &mut Workspace, name, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::PressEnter { .. } => accept(ws, window, cx),
                    // A wildcard typed here filters the list (Enter applies it). Text that is not
                    // one, such as the name a selection put in the box, takes the filter away.
                    InputEvent::Change => {
                        if ws.picker().is_some_and(|s| s.req.mode == Mode::Open) {
                            let text = name.read(cx).value().to_string();
                            // (only a wildcard applied with Enter filters; taking the wildcard out of the box takes the filter away)
                            if !text.trim().contains(['*', '?']) {
                                ws.active_view().update(cx, |v, cx| v.set_picker_pattern(None, cx));
                            }
                        }
                    }
                    _ => {}
                }
            });
            *session._sub.borrow_mut() = Some(sub);
            let save = session.req.mode == Mode::Save;
            let ok_at = session.ok_at.clone();
            ws.set_picker(session, window, cx);
            if let Some(s) = ws.picker() {
                // The wrapper's `IOleWindow::GetWindow` answers the picker's own window once it
                // exists. Only a DLL that asked for it (the request flag) gets the event.
                if s.req.window_events {
                    s.send_event(PickEvent::Window { hwnd });
                }
                let this_window = s.window_id;
                let me = cx.entity().downgrade();
                // Before any key binding: the strip's keys (Tab between the app's controls, the
                // file type, Open and Cancel; Space / Enter; the arrows; Escape) go to the
                // dialog, not to the window's own shortcuts.
                let sub = cx.intercept_keystrokes(move |ev, window, cx| {
                    if window.window_handle().window_id() != this_window {
                        return;
                    }
                    // (one of the dialog's own questions is up: Escape and Enter are its own)
                    if crate::prompt::showing(cx) {
                        return;
                    }
                    let k = ev.keystroke.clone();
                    // (the window's own root is gpui_kit's `Root` around this workspace, so the
                    // workspace is updated with the window at hand, not `update_in`)
                    let handled = me.update(cx, |ws, cx| ws.picker_key(k, window, cx)).unwrap_or(false);
                    if handled {
                        cx.stop_propagation();
                    }
                });
                *s._keys.borrow_mut() = Some(sub);
            }
            // The app's own edit boxes, each an input of its own (and any it adds later).
            let boxes: Vec<(u32, String)> = ws
                .picker()
                .map(|s| {
                    s.controls
                        .borrow()
                        .iter()
                        .filter(|c| c.kind == ControlKind::EditBox)
                        .map(|c| (c.id, c.text.clone()))
                        .collect()
                })
                .unwrap_or_default();
            for (id, text) in boxes {
                add_pick_edit(&mut ws, id, text, window, cx);
            }
            // Windows' "Snap To" (Mouse settings: "Automatically move pointer to the default button in a dialog box"): its own Open
            // and Save dialogs put the pointer on their Open / Save button, and a browser's "Save as" through ours did not (issue 148,
            // "this works for deleting or renaming items, but not ... when the save download window appears"). Once the dialog is
            // drawn and in place, as the app's own questions do (`prompt::show`).
            if rf_win::sysparams::snap_to_default_button() {
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                        let _ = cx.update(|window, _| {
                            let Some(b) = ok_at.get() else { return };
                            let k = window.scale_factor();
                            let c = b.center();
                            rf_win::sysparams::put_pointer_in(crate::look::window::hwnd_of(window), (f32::from(c.x) * k).round() as i32, (f32::from(c.y) * k).round() as i32);
                        });
                    })
                    .detach();
            }
            // Save: the name is what the user came to type, so the box has the keyboard with the name selected up to its extension,
            // as in Windows' own dialog; nothing had it, and typing went nowhere (Discord, 2026-11-23). On the next frame: a focus
            // target that is not part of the frame being drawn is dropped by GPUI.
            if save {
                cx.on_next_frame(window, move |_, window, cx| {
                    name.update(cx, |s, cx| {
                        let text = s.value().to_string();
                        let stem = text.rfind('.').filter(|&i| i > 0).unwrap_or(text.len());
                        s.focus(window, cx);
                        s.set_selected_range(0..stem, cx);
                    });
                });
            } else {
                // Open / pick a folder: the list has the keyboard, as in Windows' own dialog: the arrows move in it, Enter opens a
                // folder, and Enter on nothing is the OK button (issue 1237: with nothing focused, Enter went nowhere and "Select
                // Folder" needed the mouse)
                let view = ws.active_view();
                cx.on_next_frame(window, move |_, window, cx| {
                    view.read(cx).focus_handle(cx).focus(window, cx);
                });
            }
            crate::preview_trace::mark("picker: workspace built");
            // What the app changes while its dialog is open (`SetControlState`, answers to
            // `OnFolderChanging` / `OnOverwrite`, ...), applied with the window at hand.
            if let Some(mut updates) = updates {
                cx.spawn_in(window, async move |this, cx| {
                    use futures::StreamExt;
                    while let Some(update) = updates.next().await {
                        if this.update_in(cx, |ws, window, cx| ws.apply_pick_update(update, window, cx)).is_err() {
                            break;
                        }
                    }
                    // The pipe ended without an answer: the app (with the DLL in it) is gone,
                    // and Windows' own dialog, in the caller's process, would have gone with
                    // it. Leaving it on screen would hold a window no one can answer.
                    let _ = this.update_in(cx, |ws, window, _| host_gone(ws, window));
                })
                .detach();
            }
            ws
        })
    });
    let picker = match opened {
        Ok(picker) => picker,
        Err(e) => {
            log::error!("picker window: {e:#}");
            return;
        }
    };
    // The app that asked can go away while its dialog is up (it crashed, or was ended): its window goes with it, and the dialog
    // stayed on the screen with nobody left to answer (seen on 2026-12-04, with a test program closed under its Open dialog: two
    // such windows were still there minutes later). Windows closes a dialog with its owner; ours belongs to another process, so
    // it looks for the owner itself and leaves with it.
    if owner != 0 {
        let shown = shown_hwnd.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let hwnd = shown.get();
                if hwnd != 0 && !rf_win::window::exists(hwnd) {
                    break;
                }
                if !rf_win::window::exists(owner) {
                    dialog_log("app picker: the window that asked is gone, the picker closes");
                    let (handle, workspace) = &picker;
                    let _ = handle.update(cx, |_, window, cx| workspace.update(cx, |ws, _| cancel(ws, window)));
                    break;
                }
            }
        })
        .detach();
    }
    // Asked from a background process (Chrome's file dialog helper), Windows may refuse the
    // switch while the window is still being shown: try again once it is on screen.
    cx.spawn(async move |cx| {
        let mut waited = 0;
        let mut retries = 0;
        for ms in [50u64, 250, 600, 1200] {
            cx.background_executor().timer(std::time::Duration::from_millis(ms)).await;
            waited += ms;
            let hwnd = shown_hwnd.get();
            if !should_retry_picker_front(hwnd, rf_win::window::foreground(), rf_win::window::app_in_front()) {
                break;
            }
            log::info!("picker: not in front after {ms} ms, bringing it forward");
            retries += 1;
            rf_win::window::bring_to_front(hwnd);
        }
        let hwnd = shown_hwnd.get();
        // next to the dialog DLL's own lines: a picker that opened behind is visible there
        dialog_log(&format!(
            "app picker: owner 0x{owner:x}, in front: {}, {retries} retries in {waited} ms",
            hwnd != 0 && rf_win::window::is_foreground(hwnd)
        ));
        // Chrome: the picker is in front at first, yet users find it behind Chrome afterwards.
        // For the next 10 s, every change of what is in front, whether the picker still has its
        // owner and lies above it: which window takes over, and when, is in the log.
        let mut last = String::new();
        let mut lines = 0;
        let mut t = waited;
        while hwnd != 0 && t < 10_000 && lines < 20 {
            cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            t += 100;
            if !rf_win::window::exists(hwnd) {
                dialog_log(&format!("app picker: closed at {t} ms, its owner there: {}", owner != 0 && rf_win::window::exists(owner)));
                break;
            }
            // For the first seconds, whoever puts the app back over the picker (the app's own
            // activation, a late show) is answered: the picker goes back above it — unless another
            // window of ours (such as a newly opened main window, issue 658) now holds the front.
            if owner != 0 && t <= 3_000 && !rf_win::window::app_in_front() && rf_win::window::is_above(hwnd, owner) == Some(false) {
                dialog_log(&format!("app picker at {t} ms: under its owner again, raised"));
                raise_off_thread(hwnd);
            }
            let front = rf_win::window::foreground();
            let state = format!(
                "front {}, picker's owner 0x{:x}, picker above its owner: {:?}",
                if front == hwnd { "picker".to_string() } else { rf_win::window::describe(front) },
                rf_win::window::owner_of(hwnd),
                if owner != 0 { rf_win::window::is_above(hwnd, owner) } else { None },
            );
            if state != last {
                dialog_log(&format!("app picker at {t} ms: {state}"));
                last = state;
                lines += 1;
            }
        }
    })
    .detach();
}

/// Whether the picker's startup retry loop should keep pulling the dialog back to the front.
/// Stops once the picker itself or another window of our own process (such as a newly opened
/// RustyFiles window from "Open in New Window", issue 658) already holds the foreground.
fn should_retry_picker_front(picker_hwnd: isize, front_hwnd: isize, front_is_our_app: bool) -> bool {
    picker_hwnd != 0 && front_hwnd != picker_hwnd && !front_is_our_app
}

#[cfg(test)]
mod front_retry_tests {
    use super::should_retry_picker_front;

    #[test]
    fn stops_retrying_once_picker_or_another_rustyfiles_window_is_in_front() {
        assert!(!should_retry_picker_front(0, 100, false), "invalid picker hwnd");
        assert!(!should_retry_picker_front(42, 42, true), "picker itself is foreground");
        assert!(!should_retry_picker_front(42, 99, true), "another RustyFiles window is foreground");
        assert!(should_retry_picker_front(42, 99, false), "host app or another app is foreground");
        assert!(should_retry_picker_front(42, 0, false), "nothing is foreground");
    }
}

/// Raises the picker above its owner on a short-lived thread: the owner moves with it, and a
/// hung owner would block the caller (measured: 7.7 s), here the whole file manager.
fn raise_off_thread(hwnd: isize) {
    let _ = std::thread::Builder::new().name("picker-raise".into()).spawn(move || rf_win::window::raise_above_owner(hwnd));
}

/// The selected entries of the current folder, with whether each is a folder.
fn selection(ws: &Workspace, cx: &App) -> Vec<(PathBuf, bool)> {
    ws.active_view().read(cx).picker_selection_with_kind(cx)
}

/// The item Windows' "Show previous versions" command acts on: exactly one selected
/// file-system item, file or folder. A shell item (a phone's file, say) has no Windows
/// previous-versions page. Pure.
fn previous_versions_target(selection: &[(PathBuf, bool)]) -> Option<PathBuf> {
    match selection {
        [(path, _)] if is_filesystem_path(path) => Some(path.clone()),
        _ => None,
    }
}

fn names_text_for(paths: &[PathBuf], name: impl Fn(&Path) -> String) -> String {
    match paths {
        [one] => name(one),
        _ => paths.iter().map(|p| format!("\"{}\"", name(p))).collect::<Vec<_>>().join(" "),
    }
}

#[cfg(test)]
fn names_text(paths: &[PathBuf]) -> String {
    names_text_for(paths, |p| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

/// `"a.txt" "b.txt"` or `a.txt` → names.
fn parse_names(text: &str) -> Vec<String> {
    let t = text.trim();
    if !t.contains('"') {
        return if t.is_empty() { Vec::new() } else { vec![t.to_string()] };
    }
    t.split('"').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

fn resolve(dir: Option<&Path>, name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    dir.map(|d| d.join(name))
}

/// The extension a typed name without one gets when saving: the chosen file type's (issue 424: "JPEG" chosen and "photo" typed
/// came back as photo.png, the app's default), else the app's default, else none ("All files").
pub(crate) fn save_ext(spec: &str, default_ext: &str) -> Option<String> {
    first_ext(spec).or_else(|| (!default_ext.is_empty()).then(|| default_ext.to_string()))
}

/// The name box's text after the file type changed from `old` to `new`, as Windows' own dialog does it: a name ending in one of the
/// old type's extensions gets the new type's first one ("photo.png" → "photo.jpg"). `None`: the text stays (no extension, one of
/// another type, or a type with no extension of its own such as "All files").
pub(crate) fn renamed_for_type(name: &str, old: &str, new: &str) -> Option<String> {
    let to = first_ext(new)?;
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.eq_ignore_ascii_case(&to) {
        return None;
    }
    let of_old = old.split(';').map(str::trim).filter_map(|p| p.strip_prefix("*.")).any(|e| e.eq_ignore_ascii_case(ext));
    of_old.then(|| format!("{stem}.{to}"))
}

/// Keeps the name box in step with the selection (files when opening or saving, a folder when
/// picking one).
fn sync_name(ws: &Workspace, s: &PickSession, window: &mut Window, cx: &mut App) {
    let view = ws.active_view();
    let sel = selection(ws, cx);
    let wanted: Vec<PathBuf> = sel.iter().filter(|(_, dir)| *dir == (s.req.mode == Mode::Folder)).map(|(p, _)| p.clone()).collect();
    // An app that takes a folder too: a folder selected after a file takes the file's name out of the box, so that the box and the
    // button ("Select Folder") do not say two things.
    if takes_folders(&s.req) && matches!(sel.as_slice(), [(_, true)]) && !s.last_selection.borrow().is_empty() {
        s.last_selection.borrow_mut().clear();
        s.name.update(cx, |st, cx| st.set_value("", window, cx));
        return;
    }
    if s.req.mode == Mode::Save && !s.touched.get() {
        // (taken as seen: only a selection the user makes from now on fills the box)
        *s.last_selection.borrow_mut() = wanted;
        return;
    }
    if wanted.is_empty() || *s.last_selection.borrow() == wanted {
        return;
    }
    *s.last_selection.borrow_mut() = wanted.clone();
    let view = view.read(cx);
    let text = names_text_for(&wanted, |p| view.picker_display_name(p).unwrap_or_default());
    s.name.update(cx, |st, cx| st.set_value(text, window, cx));
}

/// The paths an Open dialog answers with. Windows returns a `.lnk` shortcut's target, not the
/// link file, unless `FOS_NODEREFERENCELINKS` says to return the link itself. A link that cannot
/// be read (or whose target is gone) stays the link, as Windows leaves it. Pure except for the
/// link read. (Folder pickers never hand out a `.lnk`: only files are selected there.)
pub(crate) fn open_answer(s: &PickSession, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if s.req.mode != Mode::Open || s.options.get() & FOS_NODEREFERENCELINKS != 0 {
        return paths;
    }
    paths
        .into_iter()
        .map(|p| {
            let is_lnk = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
            if !is_lnk {
                return p;
            }
            match rf_win::shortcut::resolve(&p) {
                Ok(info) if !info.target.as_os_str().is_empty() && info.target.exists() => info.target,
                _ => p,
            }
        })
        .collect()
}

/// An Open dialog answers files. A shortcut whose target is a folder is walked into when it is
/// the only choice; in a multi answer Windows leaves it out (measured: a folder link plus a file
/// answers the file alone). An app that takes folders (`folder_label`) gets the folder too.
fn open_files(answer: Vec<PathBuf>, takes_folders: bool) -> Vec<PathBuf> {
    if takes_folders { answer } else { answer.into_iter().filter(|p| !p.is_dir()).collect() }
}

pub(crate) fn finish(ws: &mut Workspace, paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    finish_with(ws, paths, false, false, window, cx);
}

/// An Open dialog that answers a folder because its app takes folders (`folder_label`): the
/// folder is not a name for the file-name history (`OpenSavePidlMRU`).
pub(crate) fn finish_folder(
    ws: &mut Workspace,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    finish_with(ws, paths, false, true, window, cx);
}

/// A Save answered after the picker had already asked the app's `OnFileOk` (before the create
/// question): the DLL must not ask it a second time.
pub(crate) fn finish_file_ok(
    ws: &mut Workspace,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) {
    finish_with(ws, paths, true, false, window, cx);
}

/// The Save dialog's create question (`FOS_CREATEPROMPT`). `file_ok`: the app's `OnFileOk` was
/// asked before it and accepted, so the answer must not ask it a second time.
pub(crate) fn show_create_prompt(
    target: PathBuf,
    file_ok: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dialog_log(&format!("app picker: create prompt for {target:?}"));
    let ws_handle = cx.entity().downgrade();
    // (after this key or click: the question may open a window of its own, which cannot be made
    // while the event that asked for it still holds the app)
    window.defer(cx, move |window, cx| {
        crate::prompt::show(
            t!("{name} dosyası yok. Oluşturulsun mu?").replace("{name}", &name),
            None,
            None,
            vec![
                crate::prompt::Button::new(t!("Oluştur"), crate::prompt::Kind::Primary, move |_, window, cx| {
                    dialog_log("app picker: create prompt accepted");
                    if let Some(ws) = ws_handle.upgrade() {
                        let p = target.clone();
                        ws.update(cx, |ws, cx| {
                            if file_ok {
                                finish_file_ok(ws, vec![p], window, cx);
                            } else {
                                finish(ws, vec![p], window, cx);
                            }
                        });
                    }
                    Ok(())
                }),
                crate::prompt::Button::new(t!("İptal"), crate::prompt::Kind::Normal, |_, _, _| {
                    dialog_log("app picker: create prompt declined");
                    Ok(())
                }),
            ],
            window,
            cx,
        );
    });
}

/// Whether the answer joins the name box's history. Windows adds a single answered file; a
/// folder picker has no name box, an Open dialog answering a folder (its app takes folders) has
/// no file name either, and a multi-file answer (two or more names in the box) is not one name
/// to offer. Measured on Windows' own Open dialog: one file is written, two are not.
fn answer_joins_history(mode: Mode, paths: &[PathBuf], folder_answer: bool) -> bool {
    mode != Mode::Folder && !folder_answer && paths.len() == 1
}

fn finish_with(
    ws: &mut Workspace,
    paths: Vec<PathBuf>,
    file_ok: bool,
    folder_answer: bool,
    window: &mut Window,
    cx: &mut App,
) {
    dialog_log("app picker: the picked paths are the answer");
    // The native name combo's history: a file this dialog answers is one of the names it offers
    // next time (the same `OpenSavePidlMRU` lists Windows' own dialog keeps).
    if ws
        .picker()
        .is_some_and(|s| answer_joins_history(s.req.mode, &paths, folder_answer))
    {
        crate::dialog_mru::remember(&paths);
    }
    if let Some(s) = ws.picker() {
        // the folder this app was last finished in, for the next time it asks for none itself
        let key = app_key(&s.req);
        if let Some(dir) = finished_folder(s.req.mode, &paths).filter(|_| !key.is_empty()) {
            crate::settings::update(cx, move |st| {
                st.dialog_last_folders.insert(key, dir.display().to_string());
            });
        }
        s.answer(Response {
            ok: true,
            paths: paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
            filter_index: s.filter_ix.get(),
            windows: false,
            collected: s.collected_values(cx),
            file_ok,
        });
    }
    Workspace::release_preview_host(window);
    window.remove_window();
}

pub(crate) fn cancel(ws: &mut Workspace, window: &mut Window) {
    dialog_log("app picker: cancel asked (Escape or the Cancel button)");
    answer_cancel(ws);
    Workspace::release_preview_host(window);
    window.remove_window();
}

/// The window is closing anyway (X, Alt+F4): just tell the app.
pub(crate) fn answer_cancel(ws: &mut Workspace) {
    if let Some(s) = ws.picker() {
        s.answer(Response { ok: false, paths: Vec::new(), filter_index: s.filter_ix.get(), windows: false, ..Default::default() });
    }
}

/// The app that asked ended while its dialog was open (`begin`'s update pipe closed without an
/// answer): the dialog goes with it, as Windows' own dialog goes with the caller's process.
fn host_gone(ws: &mut Workspace, window: &mut Window) {
    dialog_log("app picker: the app ended; the dialog closes");
    answer_cancel(ws);
    Workspace::release_preview_host(window);
    window.remove_window();
}

/// Space / Enter on the strip's highlighted stop, as Windows' own dialog does: a push button is
/// pressed, a check box toggled, a radio list's or combo box's choice reported, a menu's
/// highlighted item reported, an edit box given the keyboard.
pub(crate) fn activate_keyed(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    let Some(keyed) = s.keyed.get() else { return };
    match keyed {
        Keyed::Ok => accept(ws, window, cx),
        Keyed::Cancel => cancel(ws, window),
        // (the arrows change the file type; there is nothing for Space to open)
        Keyed::Filter => {}
        // (a collected property field takes the keyboard)
        Keyed::Property(i) => {
            s.set_keyed(None);
            let input = s.prop_input(i);
            if let Some(input) = input {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        }
        Keyed::Control(id) => {
            let Some(c) = s.control(id) else { return };
            if !s.control_enabled(id) {
                return;
            }
            match c.kind {
                ControlKind::PushButton => s.send_event(PickEvent::ButtonClicked { id }),
                ControlKind::CheckButton => {
                    let now = {
                        let mut controls = s.controls.borrow_mut();
                        let Some(c) = controls.iter_mut().find(|c| c.id == id) else { return };
                        c.checked = !c.checked;
                        c.checked
                    };
                    s.send_event(PickEvent::CheckToggled { id, checked: now });
                }
                // (Space / Enter opens the combo's list, as a click does; the arrows still
                // change the choice in the field)
                ControlKind::ComboBox => {
                    if let Some(opener) = s.key_opener(id) {
                        opener.open(window, cx);
                    } else {
                        let item = s.control(id).map(|c| c.selected).unwrap_or(0);
                        if item != 0 {
                            s.send_event(PickEvent::ItemSelected { id, item });
                        }
                    }
                }
                // (the arrows move the choice; Space / Enter report it, as a click would)
                ControlKind::RadioButtonList => {
                    let item = s.control(id).map(|c| c.selected).unwrap_or(0);
                    if item != 0 {
                        s.send_event(PickEvent::ItemSelected { id, item });
                    }
                }
                ControlKind::Menu | ControlKind::DropDown => {
                    // Space / Enter opens the list as a click does, the keyboard moving in the
                    // popup (Windows' dialog does the same; `OnControlActivating` is told as it opens).
                    if let Some(opener) = s.key_opener(id) {
                        opener.open(window, cx);
                    } else {
                        // (drawn without a list to open: report the highlighted item, as before)
                        let items: Vec<u32> = c.items.iter().filter(|i| item_visible(i) && item_enabled(i)).map(|i| i.id).collect();
                        if let Some(item) = items.get(s.keyed_item.get() as usize) {
                            s.send_event(PickEvent::ControlActivating { id });
                            s.send_event(PickEvent::ItemSelected { id, item: *item });
                        }
                    }
                }
                ControlKind::EditBox => {
                    // (the box's own text field takes the keyboard; Tab goes on from it)
                    s.set_keyed(None);
                    let edit = s.edits.borrow().get(&id).cloned();
                    if let Some(edit) = edit {
                        edit.update(cx, |state, cx| state.focus(window, cx));
                    }
                }
                _ => {}
            }
            cx.notify();
        }
    }
}

/// An arrow key on the strip's highlighted stop. True when the stop used it (the file type, a
/// radio list, a combo box, a menu, or the split Open / Save button's Down); the caller then
/// keeps the key from the list below.
pub(crate) fn keyed_arrow(ws: &mut Workspace, delta: isize, window: &mut Window, cx: &mut Context<Workspace>) -> bool {
    let Some(s) = ws.picker() else { return false };
    let Some(keyed) = s.keyed.get() else { return false };
    match keyed {
        Keyed::Filter => {
            let n = s.filters.borrow().len() as isize;
            if n < 2 {
                return true;
            }
            let now = s.filter_ix.get() as isize - 1;
            let next = (now + delta).rem_euclid(n) + 1;
            if next != s.filter_ix.get() as isize {
                ws.set_pick_filter(next as u32, window, cx);
            }
            true
        }
        Keyed::Control(id) => {
            let Some(c) = s.control(id) else { return false };
            if !s.control_enabled(id) {
                return true;
            }
            let items: Vec<u32> = c.items.iter().filter(|i| item_visible(i) && item_enabled(i)).map(|i| i.id).collect();
            if items.is_empty() {
                return true;
            }
            let len = items.len() as isize;
            match c.kind {
                // (the choice follows the arrows, as in Windows' combo box and radio list)
                ControlKind::RadioButtonList | ControlKind::ComboBox => {
                    let now = items.iter().position(|i| *i == c.selected).unwrap_or(0) as isize;
                    let item = items[(now + delta).rem_euclid(len) as usize];
                    s.set_selected(id, item);
                    s.send_event(PickEvent::ItemSelected { id, item });
                }
                // (a menu: the arrow opens its list, as in Windows' dialog; without a list drawn,
                // the highlight moves in the button and Space / Enter reports it)
                ControlKind::Menu | ControlKind::DropDown => {
                    if let Some(opener) = s.key_opener(id) {
                        opener.open(window, cx);
                        return true;
                    }
                    let now = isize::try_from(s.keyed_item.get()).unwrap_or(0);
                    let item = (now + delta).rem_euclid(len);
                    s.keyed_item.set(item as u32);
                }
                _ => return false,
            }
            cx.notify();
            true
        }
        // (Down on Windows' split Open / Save button opens its list; Space / Enter is the
        // primary action, handled by `activate_keyed`)
        Keyed::Ok => {
            if delta > 0
                && let Some(drop) = split_dropdown(&s)
                && let Some(opener) = s.key_opener(drop.id)
            {
                opener.open(window, cx);
                return true;
            }
            false
        }
        Keyed::Cancel | Keyed::Property(_) => false,
    }
}

/// Whether a path is in the file-system namespace: a drive or UNC path, including `\\?\`
/// long-path and volume forms. `ftp://`, `shell:` and `\\.\` device paths are not. Pure.
pub(crate) fn is_filesystem_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) | Prefix::UNC(_, _) | Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(_, _) => true,
            Prefix::Verbatim(_) => !path.as_os_str().to_string_lossy().to_ascii_lowercase().starts_with(r"\\?\globalroot"),
            _ => false,
        },
        _ => false,
    }
}

/// The name shown for an answered path. A file-system item uses its last segment; a shell item
/// (a phone's file) has a parsing name whose last segment may be an internal id, so the caller
/// passes the listing's shown name where it has one.
pub(crate) fn path_file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The name the listing shows for an answer. A shell item resolved from a typed relative path
/// is not among the rows on screen, and its parsing name often ends in an internal id: ask the
/// shell for its display name, as the previous-versions command does.
fn answer_display_name(view: &crate::folder_view::FolderView, path: &Path) -> String {
    if let Some(name) = view.picker_display_name(path) {
        return name;
    }
    if !is_filesystem_path(path) {
        let parsing = path.to_string_lossy().into_owned();
        if let Some(name) = rf_win::sta::call(std::time::Duration::from_secs(1), move || {
            rf_win::shellfolder::display_name(&parsing)
        })
        .flatten()
        {
            return name;
        }
    }
    path_file_name(path)
}

/// `FOS_STRICTFILETYPES`, `FOS_NOREADONLYRETURN`, `FOS_FORCEFILESYSTEM` and
/// `FOS_FILEMUSTEXIST` on an Open dialog's answer: the message that stops the pick, if any.
/// `name_of` is the name the listing shows for a path (a shell item's shown name can differ
/// from the last segment of its parsing name). Pure.
fn option_problem(
    options: u32,
    spec: &str,
    paths: &[PathBuf],
    name_of: impl Fn(&Path) -> String,
) -> Option<&'static str> {
    if options & FOS_FORCEFILESYSTEM != 0 && paths.iter().any(|p| !is_filesystem_path(p)) {
        return Some(t!("Erişim reddedildi"));
    }
    // A shell item (a phone's file, say) has no file-system path to stat: its presence is the
    // listing it came from. The type filter still looks at its shown name, as Windows' dialog
    // does for every file it answers.
    if options & FOS_FILEMUSTEXIST != 0
        && paths
            .iter()
            .any(|p| is_filesystem_path(p) && !p.is_file() && !p.is_dir())
    {
        return Some(t!("Dosya bulunamadı. Adı ve klasörü denetleyin."));
    }
    if options & FOS_STRICTFILETYPES != 0 && !spec.trim().is_empty() {
        let wrong = paths.iter().any(|p| !matches(spec, &name_of(p)));
        if wrong {
            return Some(t!("Seçilen dosya seçili türe uymuyor."));
        }
    }
    if options & FOS_NOREADONLYRETURN != 0
        && paths.iter().any(|p| {
            is_filesystem_path(p) && std::fs::metadata(p).is_ok_and(|m| m.permissions().readonly())
        })
    {
        return Some(t!("Salt okunur dosyalar döndürülemez."));
    }
    None
}

/// What the Save dialog refuses in a name before it answers it, unless `FOS_NOVALIDATE` is set:
/// the characters a Windows file name cannot hold, the names the system keeps for devices, one
/// that is too long. (A trailing dot or space is not refused: Windows drops it from the answer;
/// see `trim_name_end`.) Pure.
fn name_problem(name: &str) -> Option<&'static str> {
    const INVALID: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    if name.chars().any(|c| INVALID.contains(&c) || (c as u32) < 0x20) {
        return Some(t!("Dosya adı geçersiz. Şu karakterleri içeremez: \\ / : * ? \" < > |."));
    }
    if name.encode_utf16().count() > 255 {
        return Some(t!("Dosya adı çok uzun."));
    }
    // (`CON` and `CON.txt` are both the console: the system looks at the part before the dot)
    const DEVICES: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
        "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d)) {
        return Some(t!("Bu ad Windows tarafından ayrılmıştır; başka bir ad deneyin."));
    }
    None
}

/// The typed name of a Save dialog: Windows looks at its last part, since the box takes a full
/// path and a path relative to the folder on screen as well ("sub\file.txt" answers
/// "...\sub\file.txt"). Pure.
fn typed_name_problem(text: &str) -> Option<&'static str> {
    let name = Path::new(text).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| text.to_string());
    name_problem(&name)
}

/// The name Windows answers with when the typed one ends in dots or spaces: they are dropped
/// ("dot.txt." answers "...\dot.txt", as Windows' own Save dialog does). A name that is only
/// dots is left as typed. Pure.
fn trim_name_end(text: &str) -> &str {
    let t = text.trim_end_matches([' ', '.']);
    if t.is_empty() { text } else { t }
}

/// Windows' Save dialog tests that the named file can be created before it answers it
/// (`FOS_NOTESTFILECREATE` turns the test off): the folder may not be writable, the disk full,
/// the name held by another process. The file made for the test is removed at once, so a name
/// that did not exist still does not.
fn create_problem(target: &Path) -> Option<String> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(target) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(target);
            None
        }
        // (someone else made it while the question was asked: the file exists, so the test passed)
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            Some(t!("Dosya oluşturulamadı. Bu klasöre yazma izniniz olduğundan emin olun.").to_string())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(t!("Kaydedilecek klasör bulunamadı.").to_string()),
        Err(e) => Some(format!("{}\n\n{e}", t!("Dosya oluşturulamadı."))),
    }
}

/// The chosen file is open elsewhere without sharing it (`ERROR_SHARING_VIOLATION`).
fn sharing_violation(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).share_mode(0).open(path).err().is_some_and(|e| e.raw_os_error() == Some(32))
}

/// What an Open answer does about a file held by another process, as Windows' dialog does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareStep {
    /// Nothing is held: answer the file.
    Answer,
    /// `FOS_SHAREAWARE` and a live app: ask `OnShareViolation` and wait for its answer.
    Ask,
    /// The dialog's own message: the file is in use; the pick stays open.
    Warn,
}

/// Windows asks the app only when `FOS_SHAREAWARE` is set (measured with `--native
/// --share-aware`); without it, the dialog shows its own "file is in use" message and never
/// calls `OnShareViolation`. An old DLL (no live events) cannot ask either. Pure.
fn share_step(live_events: bool, options: u32, held: bool) -> ShareStep {
    if !held {
        ShareStep::Answer
    } else if live_events && options & FOS_SHAREAWARE != 0 {
        ShareStep::Ask
    } else {
        ShareStep::Warn
    }
}

/// Applies [`share_step`] to the paths about to be answered; sends the app's question when it
/// is the one to ask. The caller shows the warning or waits for the answer.
fn share_gate(s: &PickSession, paths: &[PathBuf]) -> ShareStep {
    let Some(p) = paths.iter().find(|p| sharing_violation(p)) else { return ShareStep::Answer };
    let step = share_step(s.req.live_events, s.options.get(), true);
    if step == ShareStep::Ask {
        *s.pending_share.borrow_mut() = Some(paths.to_vec());
        s.send_event(PickEvent::ShareViolationCheck { path: p.to_string_lossy().into_owned() });
    }
    step
}

/// Files opened in the window (double click, Enter on the list). None: Enter on the list with nothing selected, which is the OK
/// button (issue 1237).
pub(crate) fn picked(ws: &mut Workspace, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    if paths.is_empty() {
        return accept(ws, window, cx);
    }
    match s.req.mode {
        Mode::Folder => {}
        Mode::Open => {
            let paths = open_answer(&s, if s.req.multi { paths } else { paths.into_iter().take(1).collect() });
            if let [one] = paths.as_slice()
                && one.is_dir()
            {
                let to = one.clone();
                ws.active_view().update(cx, |v, cx| v.navigate(Location::Path(to), cx));
                s.name.update(cx, |st, cx| st.set_value("", window, cx));
                return;
            }
            // (a folder link among several: Windows answers the files only)
            let paths = open_files(paths, takes_folders(&s.req));
            if paths.is_empty() {
                return;
            }
            let view = ws.active_view();
            if let Some(msg) = option_problem(s.options.get(), &s.patterns(), &paths, |p| {
                answer_display_name(&view.read(cx), p)
            }) {
                return tell(msg, window, cx);
            }
            match share_gate(&s, &paths) {
                ShareStep::Answer => {}
                ShareStep::Ask => return,
                ShareStep::Warn => return tell(t!("Dosya başka bir program tarafından kullanılıyor."), window, cx),
            }
            finish(ws, paths, window, cx);
        }
        // saving over an existing file: the same question as the button
        Mode::Save => {
            if let Some(p) = paths.into_iter().next() {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                s.name.update(cx, |st, cx| st.set_value(name, window, cx));
                accept(ws, window, cx);
            }
        }
    }
}

/// OK button / Enter in the name box.
/// Whether every part of `target` after its drive or share is a name Windows allows: none of `: * ? " < > |`, and not ending in a dot
/// or a space (File Explorer's and Windows' own dialog's rule).
fn valid_save_target(target: &Path) -> bool {
    target.components().all(|c| match c {
        std::path::Component::Normal(n) => {
            let n = n.to_string_lossy();
            !n.contains([':', '*', '?', '"', '<', '>', '|']) && !n.ends_with('.') && !n.ends_with(' ')
        }
        _ => true,
    })
}

pub(crate) fn accept(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    // (the split Open / Save button reports its first item when the user has not chosen one)
    ensure_dropdown_selection(&s);
    let view = ws.active_view();
    let dir = view.read(cx).current_dir();
    // The folder the dialog is in as the DLL can parse it: a path, or a shell folder's parsing
    // name. It is what OK answers with when the app takes a folder and nothing is chosen.
    let folder_now = view.read(cx).picker_folder().map(PathBuf::from);
    let text = s.name.read(cx).value().trim().to_string();
    let sel = selection(ws, cx);
    let navigate =
        |ws: &mut Workspace, to: PathBuf, window: &mut Window, cx: &mut Context<Workspace>| {
            // (a folder of a shell namespace — a phone's, say — has no file-system path: the view
            // walks into the shell item the row stands for, not into a path made of its name)
            ws.active_view()
                .update(cx, |v, cx| v.picker_navigate_path(&to, cx));
            s.name.update(cx, |st, cx| st.set_value("", window, cx));
        };
    match s.req.mode {
        Mode::Folder => {
            // `FOS_PICKFOLDERS` with `FOS_ALLOWMULTISELECT`: every selected item is a folder,
            // and Windows answers all of them.
            if s.req.multi && sel.len() > 1 && sel.iter().all(|(_, is_folder)| *is_folder) {
                let folders: Vec<PathBuf> = sel.iter().map(|(p, _)| p.clone()).collect();
                if s.options.get() & FOS_FORCEFILESYSTEM != 0
                    && folders.iter().any(|p| !is_filesystem_path(p))
                {
                    return tell(t!("Erişim reddedildi"), window, cx);
                }
                return finish(ws, folders, window, cx);
            }
            let chosen = match sel.as_slice() {
                [(p, true)] => Some(p.clone()),
                _ => {
                    // (a shell folder's child is resolved through its listing: it has no path)
                    let typed = (!text.is_empty())
                        .then(|| {
                            view.read(cx)
                                .picker_resolve_name(&text)
                                .filter(|(_, is_folder)| *is_folder)
                                .map(|(p, _)| p)
                        })
                        .flatten();
                    typed
                        .or_else(|| {
                            resolve(dir.as_deref(), &text)
                                .filter(|p| !text.is_empty() && p.is_dir())
                        })
                        .or(folder_now.clone())
                }
            };
            match chosen {
                Some(p) if s.options.get() & FOS_FORCEFILESYSTEM != 0 && !is_filesystem_path(&p) => {
                    tell(t!("Erişim reddedildi"), window, cx)
                }
                Some(p) => finish(ws, vec![p], window, cx),
                None => tell(t!("Bir klasöre girin ya da bir klasör seçin."), window, cx),
            }
        }
        Mode::Open => {
            // (an app that takes a folder as well, such as IntelliJ IDEA opening a project)
            if let Some(folder) =
                folder_choice(takes_folders(&s.req), &sel, &text, folder_now.as_deref())
            {
                if s.options.get() & FOS_FORCEFILESYSTEM != 0 && !is_filesystem_path(&folder) {
                    return tell(t!("Erişim reddedildi"), window, cx);
                }
                return finish_folder(ws, vec![folder], window, cx);
            }
            let files: Vec<PathBuf> = sel
                .iter()
                .filter(|(_, d)| !d)
                .map(|(p, _)| p.clone())
                .collect();
            let expected = {
                let selected = view.read(cx);
                names_text_for(&files, |p| {
                    selected.picker_display_name(p).unwrap_or_default()
                })
            };
            if !files.is_empty() && text == expected {
                let answer = open_answer(
                    &s,
                    if s.req.multi {
                        files
                    } else {
                        files.into_iter().take(1).collect()
                    },
                );
                // (a shortcut to a folder, chosen alone: walk into it, as Windows' dialog does)
                if !s.req.multi
                    && let [one] = answer.as_slice()
                    && one.is_dir()
                {
                    return navigate(ws, one.clone(), window, cx);
                }
                let answer = open_files(answer, takes_folders(&s.req));
                if answer.is_empty() {
                    return;
                }
                if let Some(msg) = option_problem(s.options.get(), &s.patterns(), &answer, |p| {
                    answer_display_name(&view.read(cx), p)
                }) {
                    return tell(msg, window, cx);
                }
                match share_gate(&s, &answer) {
                    ShareStep::Answer => {}
                    ShareStep::Ask => return,
                    ShareStep::Warn => return tell(t!("Dosya başka bir program tarafından kullanılıyor."), window, cx),
                }
                return finish(ws, answer, window, cx);
            }
            // (as in Windows' dialog, what the typed names end in is dropped: "a.txt." opens a.txt)
            let names: Vec<String> = parse_names(&text).iter().map(|n| trim_name_end(n).to_string()).collect();
            if names.is_empty() {
                if let [(p, true)] = sel.as_slice() {
                    navigate(ws, p.clone(), window, cx);
                }
                return;
            }
            // A wildcard is a pattern for the list, as in Windows' dialog: the matching files
            // stay in the folder on screen (folders stay too; the name box keeps the pattern).
            if names.iter().any(|n| n.contains(['*', '?'])) {
                let pattern = names.iter().filter(|n| n.contains(['*', '?'])).map(String::as_str).collect::<Vec<_>>().join(";");
                ws.active_view().update(cx, |v, cx| v.set_picker_pattern(Some(pattern), cx));
                return;
            }
            // The same name check as Save (`FOS_NOVALIDATE` leaves it out). A wildcard is a
            // pattern for the list, not a name, and is not one Windows reports as invalid.
            if s.options.get() & FOS_NOVALIDATE == 0 {
                if let Some(msg) = names.iter().filter(|n| !n.contains(['*', '?'])).find_map(|n| typed_name_problem(n)) {
                    return tell(msg, window, cx);
                }
            }
            // A shell folder has no path to join a typed name to: the name is resolved through
            // the shell folder's own listing, as Windows' dialog does. If any name is not in the
            // listing, the ordinary path resolution reports it as missing.
            let shell_typed: Option<Vec<(PathBuf, bool)>> =
                if matches!(view.read(cx).location(), Location::Shell { .. }) {
                    let v: Vec<_> = names
                        .iter()
                        .filter_map(|n| view.read(cx).picker_resolve_name(n))
                        .collect();
                    (v.len() == names.len()).then_some(v)
                } else {
                    None
                };
            if let Some(items) = &shell_typed
                && let [(p, true)] = items.as_slice()
            {
                return navigate(ws, p.clone(), window, cx);
            }
            let targets: Vec<PathBuf> = match &shell_typed {
                Some(items) => items
                    .iter()
                    .filter(|(_, is_folder)| takes_folders(&s.req) || !*is_folder)
                    .map(|(p, _)| p.clone())
                    .collect(),
                None => names
                    .iter()
                    .filter_map(|n| resolve(dir.as_deref(), n))
                    .collect(),
            };
            // `FOS_PATHMUSTEXIST`: the folder part of a typed path must exist, even when the file
            // itself need not (`FOS_FILEMUSTEXIST` off). A shell item has no file-system parent
            // to stat.
            if s.options.get() & FOS_PATHMUSTEXIST != 0
                && targets.iter().any(|t| {
                    is_filesystem_path(t) && !t.parent().is_some_and(|parent| parent.is_dir())
                })
            {
                return tell(t!("Dosya bulunamadı. Adı ve klasörü denetleyin."), window, cx);
            }
            // (a `.lnk` is answered as its target; a target that is a folder is walked into, as
            // Windows' dialog does)
            let targets = open_answer(&s, targets);
            if let [one] = targets.as_slice() {
                if one.is_dir() {
                    return navigate(ws, one.clone(), window, cx);
                }
            }
            let targets = open_files(targets, takes_folders(&s.req));
            if targets.is_empty()
                || (s.options.get() & FOS_FILEMUSTEXIST != 0
                    && targets
                        .iter()
                        .any(|t| is_filesystem_path(t) && !t.is_file() && !t.is_dir()))
            {
                return tell(t!("Dosya bulunamadı. Adı ve klasörü denetleyin."), window, cx);
            }
            let answer = if s.req.multi {
                targets
            } else {
                targets.into_iter().take(1).collect()
            };
            if let Some(msg) = option_problem(s.options.get(), &s.patterns(), &answer, |p| {
                answer_display_name(&view.read(cx), p)
            }) {
                return tell(msg, window, cx);
            }
            match share_gate(&s, &answer) {
                ShareStep::Answer => {}
                ShareStep::Ask => return,
                ShareStep::Warn => return tell(t!("Dosya başka bir program tarafından kullanılıyor."), window, cx),
            }
            finish(ws, answer, window, cx);
        }
        Mode::Save => {
            // (Windows drops the dots and spaces a name ends in before it answers it)
            let text = trim_name_end(&text).to_string();
            if text.is_empty() {
                return;
            }
            // An MTP device's storage (or a folder inside it) has no file-system path. Windows'
            // own Save dialog refuses every MTP location; the picker intentionally allows Save
            // inside the storage, by making the empty item through the shell and answering it.
            // The device root itself (no storage chosen) keeps Windows' message.
            let location_now = view.read(cx).location().clone();
            if let Location::Shell { parsing, .. } = &location_now
                && rf_win::shellfolder::is_portable_storage(parsing)
            {
                if s.options.get() & FOS_FORCEFILESYSTEM != 0 {
                    return tell(t!("Erişim reddedildi"), window, cx);
                }
                let mut file_name = Path::new(&text)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| text.clone());
                if s.options.get() & FOS_NOVALIDATE == 0 {
                    if let Some(msg) = typed_name_problem(&file_name) {
                        return tell(msg, window, cx);
                    }
                }
                if Path::new(&file_name).extension().is_none() {
                    if let Some(ext) = save_ext(&s.patterns(), &s.default_ext.borrow()) {
                        file_name.push('.');
                        file_name.push_str(&ext);
                    }
                }
                match rf_win::fileops::new_file_in_shell_folder(parsing, &file_name) {
                    Ok(child) => {
                        dialog_log(&format!("app picker: saved on a portable device as {}", child.parsing));
                        return finish(ws, vec![PathBuf::from(child.parsing)], window, cx);
                    }
                    Err(e) => {
                        dialog_log(&format!("app picker: making a file on a portable device failed: {e:#}"));
                        return tell(
                            &format!("{}\n\n{e}", t!("Dosya oluşturulamadı.")),
                            window,
                            cx,
                        );
                    }
                }
            }
            let Some(mut target) = resolve(dir.as_deref(), &text) else {
                // Another shell folder without a file-system path (a network computer, a
                // library): keep Windows' message. A device root is the same case: no storage
                // has been chosen, so there is nowhere to put the file.
                let msg = if matches!(location_now, Location::Shell { .. }) {
                    t!("Buraya kaydedilemez. Lütfen başka bir konum seçin.")
                } else {
                    t!("Önce kaydedilecek klasörü açın.")
                };
                return tell(msg, window, cx);
            };
            if s.options.get() & FOS_FORCEFILESYSTEM != 0 && !is_filesystem_path(&target) {
                return tell(t!("Erişim reddedildi"), window, cx);
            }
            if target.is_dir() {
                return navigate(ws, target, window, cx);
            }
            // a name Windows does not allow: said here, the dialog stays open (issue 1315: "Paper title: subtitle.pdf" was handed to the
            // browser, which saved nothing and said nothing; a colon even names an NTFS stream)
            if !valid_save_target(&target) {
                return tell(t!("Dosya adı şu karakterleri içeremez: \\ / : * ? \" < > | ve nokta ile bitemez."), window, cx);
            }
            if target.extension().is_none() {
                let ext = save_ext(&s.patterns(), &s.default_ext.borrow());
                if let Some(ext) = ext {
                    target.set_extension(ext);
                }
            }
            // The dialog's own look at the name (`FOS_NOVALIDATE` leaves it to the app).
            if s.options.get() & FOS_NOVALIDATE == 0 {
                if let Some(msg) = typed_name_problem(&text) {
                    return tell(msg, window, cx);
                }
            }
            // `FOS_PATHMUSTEXIST`: the folder the name goes in must exist. The create test below
            // reports it too, but only when `FOS_NOTESTFILECREATE` is off.
            if s.options.get() & FOS_PATHMUSTEXIST != 0
                && !target.parent().is_some_and(|parent| parent.is_dir())
            {
                return tell(t!("Kaydedilecek klasör bulunamadı."), window, cx);
            }
            dialog_log(&format!("app picker: save target {target:?}, exists: {}", target.exists()));
            if target.exists() {
                // The app is asked first (`OnOverwrite`); its answer decides.
                if s.req.live_events {
                    *s.pending_save.borrow_mut() = Some(target.clone());
                    s.send_event(PickEvent::OverwriteCheck { path: target.to_string_lossy().into_owned() });
                    return;
                }
                return continue_save(ws, &s, target, window, cx);
            }
            // Windows' Save dialog tests a new name by creating it (`FOS_NOTESTFILECREATE`
            // leaves the test out): the folder's permission or the disk decides before the app
            // hears anything.
            if s.options.get() & FOS_NOTESTFILECREATE == 0 {
                if let Some(msg) = create_problem(&target) {
                    dialog_log(&format!("app picker: create test failed for {target:?}: {msg}"));
                    return tell(&msg, window, cx);
                }
            }
            // FOS_CREATEPROMPT: Windows' Save dialog asks before it answers a name that does not
            // exist yet. Windows asks `OnFileOk` before this question; a DLL that understands
            // `FileOkCheck` is asked now, and the question follows its yes.
            if s.options.get() & FOS_CREATEPROMPT != 0 {
                if s.req.file_ok_events {
                    *s.pending_file_ok.borrow_mut() = Some(target.clone());
                    s.send_event(PickEvent::FileOkCheck { path: target.to_string_lossy().into_owned() });
                    return;
                }
                // (an older DLL: the create question first; its OnFileOk follows the answer)
                show_create_prompt(target, false, window, cx);
                return;
            }
            finish(ws, vec![target], window, cx);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddressFileAction {
    Finish(PathBuf),
    ConfirmOverwrite { target: PathBuf, parent: Option<PathBuf>, name: String },
    Navigate(PathBuf),
}

pub(crate) fn address_file_action(mode: Mode, overwrite_prompt: bool, path: PathBuf) -> AddressFileAction {
    match mode {
        Mode::Open => AddressFileAction::Finish(path),
        Mode::Save if !overwrite_prompt => AddressFileAction::Finish(path),
        Mode::Save => AddressFileAction::ConfirmOverwrite {
            parent: path.parent().map(Path::to_path_buf),
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            target: path,
        },
        Mode::Folder => AddressFileAction::Navigate(path.parent().map(Path::to_path_buf).unwrap_or(path)),
    }
}

pub(crate) fn pick_address_file(ws: &mut Workspace, tab: Entity<FolderView>, path: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(s) = ws.picker() else { return };
    match address_file_action(s.req.mode, s.req.overwrite_prompt, path) {
        AddressFileAction::Finish(target) => {
            // (Open: a typed or pasted `.lnk` is answered as its target, unless the app asked for the link itself)
            let paths = open_answer(&s, vec![target]);
            if s.req.mode == Mode::Open
                && let Some(msg) =
                    option_problem(s.options.get(), &s.patterns(), &paths, path_file_name)
            {
                return tell(msg, window, cx);
            }
            finish(ws, paths, window, cx)
        }
        AddressFileAction::ConfirmOverwrite { target, parent, name } => {
            if let Some(parent) = parent {
                let same_dir = tab.read(cx).current_dir().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(parent.as_os_str()));
                if same_dir {
                    if !name.is_empty() {
                        tab.update(cx, |v, cx| v.select_now(name.clone(), cx));
                    }
                } else {
                    if !name.is_empty() {
                        tab.update(cx, |v, _| v.set_reselect(name.clone()));
                    }
                    tab.update(cx, |v, cx| v.navigate(Location::Path(parent), cx));
                }
            }
            s.touched.set(true);
            *s.last_selection.borrow_mut() = vec![target.clone()];
            s.name.update(cx, |st, cx| st.set_value(name, window, cx));
            confirm_overwrite(target, window, cx);
        }
        AddressFileAction::Navigate(dir) => {
            tab.update(cx, |v, cx| v.navigate(Location::Path(dir), cx));
            if ws.active_view() == tab {
                ws.focus_active(window, cx);
            }
        }
    }
}

fn confirm_overwrite(target: PathBuf, window: &mut Window, cx: &mut Context<Workspace>) {
    dialog_log(&format!("app picker: overwrite prompt for {target:?}"));
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ws_handle = cx.entity().downgrade();
    let t2 = target.clone();
    crate::prompt::show(
        format!("{name} {}", t!("zaten var.")),
        Some(t!("Değiştirmek istiyor musunuz?").to_string()),
        None,
        vec![
            crate::prompt::Button::new(t!("Değiştir"), crate::prompt::Kind::Primary, move |_, window, cx| {
                if let Some(ws) = ws_handle.upgrade() {
                    let p = t2.clone();
                    ws.update(cx, |ws, cx| finish(ws, vec![p], window, cx));
                }
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

/// After the app was asked (`OnOverwrite`), or when it cannot be (an older DLL): the picker's
/// own overwrite prompt when `FOS_OVERWRITEPROMPT` is set, else the answer.
pub(crate) fn continue_save(
    ws: &mut Workspace,
    s: &Rc<PickSession>,
    target: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // (a new DLL sends the option bits; an older one only the request's yes/no)
    let prompt = if s.req.live_events {
        s.options.get() & rustyfiles_dialog::proto::FOS_OVERWRITEPROMPT != 0
    } else {
        s.req.overwrite_prompt
    };
    if target.exists() && prompt {
        dialog_log(&format!("app picker: overwrite prompt for {target:?}"));
        let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ws_handle = cx.entity().downgrade();
        let t2 = target.clone();
        crate::prompt::show(
            format!("{name} {}", t!("zaten var.")),
            Some(t!("Değiştirmek istiyor musunuz?").to_string()),
            None,
            vec![
                crate::prompt::Button::new(t!("Değiştir"), crate::prompt::Kind::Primary, move |_, window, cx| {
                    if let Some(ws) = ws_handle.upgrade() {
                        let p = t2.clone();
                        ws.update(cx, |ws, cx| finish(ws, vec![p], window, cx));
                    }
                    Ok(())
                }),
                crate::prompt::Button::cancel(),
            ],
            window,
            cx,
        );
        return;
    }
    finish(ws, vec![target], window, cx);
}

pub(crate) fn tell(msg: &str, window: &mut Window, cx: &mut App) {
    // (the tests wait for this line: a question is an overlay here, with no window to find)
    dialog_log(&format!("app picker: message: {msg}"));
    crate::prompt::show(msg.to_string(), None, None, vec![crate::prompt::Button::new(t!("Tamam"), crate::prompt::Kind::Primary, |_, _, _| Ok(()))], window, cx);
}

/// The strip at the bottom of the window.
/// Windows' "Hide folders" / "Browse folders" switch (bottom left of its Open / Save dialog):
/// it collapses or reopens the folder view (the navigation pane and the file list), leaving the
/// name, file type and the app's controls. It is a layout switch, not a filter: the selection,
/// the options and the answer stay as they were.
///
/// Measured on Windows' own dialogs: the switch is in the Save dialog (plain or with the app's
/// controls), and a plain Open dialog does not have it. The folder picker has none either.
///
/// KEPT, BUT DELIBERATELY DISABLED. Windows' `FOS_DEFAULTNOMINIMODE` is not supported as of
/// Windows 7, and the collapsed layout adds a second, awkward dialog geometry for little value.
/// The implementation is retained on purpose (this switch, the session's `folders_visible`, the
/// collapsed workspace layout and its resize handling) so the feature can be turned on again
/// without rewriting it. Do not delete it as dead code; flip this constant instead.
const BROWSE_FOLDERS_ENABLED: bool = false;

fn shows_browse_folders(mode: Mode) -> bool {
    BROWSE_FOLDERS_ENABLED && mode == Mode::Save
}

/// The switch itself. Only reached when `BROWSE_FOLDERS_ENABLED` is turned on; kept with the
/// full collapse/expand implementation on purpose (see `shows_browse_folders`).
fn browse_folders_toggle(
    s: &Rc<PickSession>,
    p: &Palette,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    use gpui_kit::assets::IconName as L;
    let visible = s.folders_visible();
    let session = s.clone();
    let label: SharedString = if visible {
        t!("Klasörleri gizle")
    } else {
        t!("Klasörlere göz at")
    }
    .into();
    h_flex()
        .id("pick-browse-folders")
        .h(px(30.))
        .px_2()
        .gap_1p5()
        .flex_shrink_0()
        .items_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .text_color(p.text_secondary)
        .cursor_pointer()
        .hover(|d| d.bg(p.hover))
        .child(
            Icon::new(if visible {
                L::ChevronUp
            } else {
                L::ChevronDown
            })
            .size(px(14.))
            .text_color(p.text_secondary),
        )
        .child(label)
        .on_click(cx.listener(move |_, _, window, cx| {
            let next = !session.folders_visible();
            session.set_folders_visible(next);
            // (a maximized window keeps its size: there is no height to shrink there)
            if !window.is_maximized() {
                let width = window.bounds().size.width;
                let height = if next {
                    crate::picker::picker_size(None, cx).height
                } else {
                    px(460.)
                };
                window.resize(size(width, height));
            }
            cx.notify();
        }))
        .into_any_element()
}

pub(crate) fn footer(
    ws: &mut Workspace,
    s: &Rc<PickSession>,
    p: &Palette,
    side_used: f32,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    sync_name(ws, s, window, cx);
    // Text the app wrote into one of its edit boxes while the dialog is open.
    for (id, text) in std::mem::take(&mut *s.pending_text.borrow_mut()) {
        let edit = s.edits.borrow().get(&id).cloned();
        if let Some(edit) = edit {
            edit.update(cx, |state, cx| state.set_value(text, window, cx));
        }
    }
    // The name field's label (`SetFileNameLabel`) the app changed while the dialog is open.
    if let Some(label) = s.pending_file_name_label.borrow_mut().take() {
        let hint = name_hint(&s.req, &label);
        s.name.update(cx, |state, cx| state.set_placeholder(hint, window, cx));
    }
    // What the app may ask for in its handlers: the folder, selection, name and type on screen.
    sync_live(ws, s, cx);
    // (the strip's keyboard ring is shown while the strip has the keyboard; a click in the list
    // takes it away without a redraw of the session)
    let keyed = if ws.picker_focus.is_focused(window) { s.keyed.get() } else { None };
    // The button says what it will do: the app's own words for a folder while a folder is what OK answers with
    let ok: SharedString = {
        let folder_now = ws.active_view().read(cx).picker_folder().map(PathBuf::from);
        let typed = s.name.read(cx).value().to_string();
        match folder_choice(
            takes_folders(&s.req),
            &selection(ws, cx),
            &typed,
            folder_now.as_deref(),
        ) {
            Some(_) => s.req.folder_label.replace('&', "").into(),
            None => s.ok_button_text(),
        }
    };
    // file type: a select box, like the ones in Settings
    let filters_now = s.filters.borrow().clone();
    let filter = (!filters_now.is_empty() && s.req.mode != Mode::Folder).then(|| {
        let current: SharedString =
            filters_now.get(s.filter_ix.get().saturating_sub(1) as usize).map(|f| f.name.clone()).unwrap_or_default().into();
        let me = cx.entity().downgrade();
        let filters = filters_now.clone();
        let sel = s.filter_ix.get();
        // 36 px like the name field and the buttons beside it
        div()
            .w(px(240.))
            .flex_shrink(1.)
            .min_w(px(140.))
            // (the strip's keyboard: a ring in the text's colour around the field)
            .when(keyed == Some(Keyed::Filter), |d| d.rounded(theme::RADIUS_SM).border_1().border_color(p.text).p(px(1.)))
            .child(crate::select_box::select_box_h("pick-filter", p, current, 36., move |_| {
            filters
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let me = me.clone();
                    crate::select_box::Choice::new(f.name.clone(), sel == i as u32 + 1, move |window, cx| {
                        if let Some(ws) = me.upgrade() {
                            ws.update(cx, |ws, cx| ws.set_pick_filter(i as u32 + 1, window, cx));
                        }
                    })
                })
                .collect()
        }))
    });
    // `SetCancelButtonLabel`: the app's words for Cancel, else the picker's own.
    let cancel_label: SharedString = {
        let words = label_text(&s.cancel_label.borrow());
        if words.trim().is_empty() { t!("İptal").into() } else { words.into() }
    };
    let button = |id: &'static str, label: SharedString, primary: bool, focused: bool| {
        div()
            .id(id)
            .h(px(36.))
            .min_w(px(104.))
            .px_4()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .cursor_pointer()
            .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).font_weight(FontWeight::SEMIBOLD).hover(|d| d.opacity(0.9)))
            .when(!primary, |d| d.border_1().border_color(p.border).bg(p.card_bg).hover(|d| d.bg(p.hover)))
            // (the strip's keyboard: a ring in the text's colour around it)
            .when(focused, |d| d.border_2().border_color(p.text))
            .child(label)
    };
    // Two rows, as Windows' own dialog has them: the name over the whole width (it had what the type box and the buttons left over,
    // less its label), then the window's switches, the file type, and the buttons at the right.
    //   [ 🗎 name ……………………………………………………… ]
    //   [pin][Windows]  [ file type ▾ ]        [ Save ] [ Cancel ]
    use gpui_kit::assets::IconName as L;
    let icon = if s.req.mode == Mode::Folder { L::Folder } else { L::File };
    let prefix = div().pl_1().pr_1().text_color(p.text_secondary).child(Icon::new(icon).size(px(15.)));
    // The name box's own drop-down: Windows' name combo lists the files of this type used before,
    // from its `OpenSavePidlMRU` history. Choosing one puts its path in the box (the Save / Open
    // answer resolves an absolute path), as the native combo does.
    let name_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let name_seen = name_bounds.clone();
    let history_session = s.clone();
    let name_me = cx.entity().downgrade();
    let name_choices = move |cx: &App| -> Vec<crate::select_box::Choice> {
        let typed = history_session.name.read(cx).value().to_string();
        let paths = name_history_entries(&typed, history_session.name_history());
        paths
            .into_iter()
            .map(|path| {
                let text = path.to_string_lossy().into_owned();
                let me = name_me.clone();
                crate::select_box::Choice::new(text.clone(), false, move |window, cx| {
                    dialog_log(&format!("app picker: name history chose {text}"));
                    if let Some(ws) = me.upgrade() {
                        ws.update(cx, |ws, cx| {
                            if let Some(s) = ws.picker() {
                                let text = text.clone();
                                s.name.update(cx, |state, cx| {
                                    state.set_value(text, window, cx);
                                    state.focus(window, cx);
                                });
                                s.touched.set(true);
                            }
                            cx.notify();
                        });
                    }
                })
            })
            .collect()
    };
    let name_opener = crate::select_box::opener_for_no_search(
        "pick-name-mru",
        name_bounds.clone(),
        None,
        name_choices,
    );
    let arrow_opener = name_opener.clone();
    *s.name_history_opener.borrow_mut() = Some(name_opener);
    // (a folder picker's box is a folder, not a file name: Windows' name combo history does not belong there)
    let name_arrow = (s.req.mode != Mode::Folder).then(|| {
        div()
            .id("pick-name-mru")
            .w(px(28.))
            .h(px(30.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .hover(|d| d.bg(p.pressed))
            .child(Icon::new(L::ChevronDown).size(px(14.)).text_color(p.text_secondary))
            .on_click(move |_, window, cx| arrow_opener.open(window, cx))
    });
    let name_row = h_flex()
        .w_full()
        .h(px(36.))
        .px_2()
        .items_center()
        .relative()
        .rounded(theme::RADIUS_SM)
        .bg(p.hover)
        .border_1()
        .border_color(p.border)
        // (first, so it is under the box and the arrow: it only records where the field is drawn)
        .child(canvas(move |b, _, _| name_seen.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
        .child(div().flex_1().min_w_0().child(crate::text_menu::input(&s.name).appearance(false).prefix(prefix)))
        .children(name_arrow);
    // The app's own controls (see `IFileDialogCustomize`): a row above the name field, and the
    // prominent ones beside Open / Save, as Windows' dialog arranges them.
    let rem = window.rem_size();
    let panel = controls_panel(s, keyed, p, rem, cx);
    let command = command_controls(s, keyed, p, rem, cx);
    // `SetCollectedProperties`: a label and a field per property, above the bottom row. The fields
    // flow across the strip: up to three of a comfortable width per row, all the same width, and the
    // fields that do not fit start a new row. (Windows flows its own too; its field sizes are its own,
    // so the width and the count here are this strip's.)
    const FIELD_GAP: f32 = 12.;
    const MIN_FIELD: f32 = 300.;
    // (the strip starts after the sidebar and has 16 px of its own on both sides)
    let available = (f32::from(window.bounds().size.width) - side_used - 32.).max(0.);
    let columns = (((available + FIELD_GAP) / (MIN_FIELD + FIELD_GAP)).floor() as usize).clamp(1, 3);
    let field_width = ((available - FIELD_GAP * (columns - 1) as f32) / columns as f32).max(MIN_FIELD);
    let mut property_fields: Vec<AnyElement> = s
        .prop_fields()
        .into_iter()
        .enumerate()
        .map(|(i, (label, input))| {
            let focused = keyed == Some(Keyed::Property(i));
            h_flex()
                .w(px(field_width))
                .flex_shrink_0()
                .gap_2()
                .items_center()
                // (the field shows the caret while it has the keyboard; the ring is the stop)
                .when(focused, |d| d.rounded(theme::RADIUS_SM).border_1().border_color(p.text))
                // (Windows' label column is 173 physical px at 150 %, i.e. 115 logical, with an
                // 8 px gap: a longer label wraps inside the same column.)
                .child(div().w(px(115.)).flex_shrink_0().text_sm().text_color(p.text_secondary).child(label))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h(px(36.))
                        .px_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.hover)
                        .border_1()
                        .border_color(p.border)
                        .child(crate::text_menu::input(&input).appearance(false)),
                )
                .into_any_element()
        })
        .collect();
    let mut property_rows: Vec<AnyElement> = Vec::new();
    while !property_fields.is_empty() {
        let take = columns.min(property_fields.len());
        let row: Vec<AnyElement> = property_fields.drain(..take).collect();
        property_rows.push(h_flex().w_full().gap_3().items_start().children(row).into_any_element());
    }
    // The strip's rows: name, then the collected property fields, then the bottom action row. The file
    // type stays in that bottom row with rustyfiles' own switches and Open / Save, as Windows' Open
    // dialog places it: a property field must not push it up into the middle of the strip.
    let split = split_dropdown(&s);
    // Windows' split Open / Save list carries its own previous-versions command for one
    // selected file-system item (a file or a folder).
    let selection_now = selection(ws, cx);
    // (only a dialog with the split list can show that command: a plain Open / Save must not
    // build shell menus for a list it does not have)
    let previous = split
        .as_ref()
        .and_then(|_| previous_versions_target(&selection_now));
    if let Some(path) = &previous {
        // (the shell's answer comes while the list stays closed; opening it never waits)
        s.prefetch_previous_versions(path);
    }
    // The pin and the "Windows dialog" button are rustyfiles' own window switches, not
    // `IFileDialogCustomize` controls: no app layout may move them. They always go in the bottom
    // action row, with the file type and Open / Save.
    let mut left_parts: Vec<AnyElement> = Vec::new();
    // Windows' own Save dialog has this switch at the bottom left; a plain Open dialog does not.
    if shows_browse_folders(s.req.mode) {
        left_parts.push(browse_folders_toggle(s, p, cx));
    }
    left_parts.extend(start_pin(ws, s, p, cx));
    left_parts.extend(windows_dialog_button(s, p, cx));
    let mut type_parts: Vec<AnyElement> = Vec::new();
    if let Some(filter) = filter {
        type_parts.push(filter.into_any_element());
    }
    let ok_control: AnyElement = match split {
        // (`EnableOpenDropDown`: the app's items live on the Open / Save button)
        Some(drop) => split_ok_button(&s, &drop, previous, ok, keyed == Some(Keyed::Ok), s.ok_at.clone(), p, cx),
        None => {
            // (where it is drawn, for "Snap To")
            let at = s.ok_at.clone();
            button("pick-ok", ok, true, keyed == Some(Keyed::Ok))
                .relative()
                .child(canvas(move |b, _, _| at.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .on_click(cx.listener(|ws, _, window, cx| accept(ws, window, cx)))
                .into_any_element()
        }
    };
    let cancel_control = button("pick-cancel", cancel_label, false, keyed == Some(Keyed::Cancel))
        .on_click(cx.listener(|ws, _, window, _| cancel(ws, window)))
        .into_any_element();
    let action_row = h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .children(left_parts)
        .children(type_parts)
        .child(div().flex_1())
        .children(command)
        .child(ok_control)
        .child(cancel_control);
    v_flex()
        .w_full()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .gap_2p5()
        .border_t_1()
        .border_color(p.divider)
        // over glass this strip (name field, file type, buttons) has a wash of its own, as the window's layers are thin there
        .bg(p.bar_bg)
        .children(panel)
        .child(name_row)
        .children(property_rows)
        .child(action_row)
        // (the strip's own focus target: when the keyboard is on one of its controls, typing
        // goes nowhere instead of into the name box)
        .track_focus(&ws.picker_focus)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // not `super::*`: gpui's `test` macro would shadow the built-in one
    use super::{
        BROWSE_FOLDERS_ENABLED, answer_joins_history, folder_choice, name_problem, names_text,
        nav_key, parse_names, previous_versions_target, renamed_for_type, resolve, save_ext,
        shows_browse_folders, trim_name_end, typed_name_problem, valid_save_target,
    };
    use rustyfiles_dialog::proto::Mode;

    /// Issue 1315: a name Windows does not allow ("Paper title: subtitle.pdf") is refused with a word in the dialog, as Windows' own
    /// dialog does, instead of being handed to the app; the drive's colon of a full path is fine.
    #[test]
    fn a_save_name_with_a_character_windows_refuses_is_not_taken() {
        use std::path::Path;
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\Paper title: subtitle.pdf")));
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\a?.pdf")));
        assert!(!valid_save_target(Path::new(r"C:\Users\me\Downloads\rapor.")));
        assert!(valid_save_target(Path::new(r"C:\Users\me\Downloads\Paper title - subtitle.pdf")));
        assert!(valid_save_target(Path::new(r"\\server\share\a b.pdf")));
    }

    #[test]
    fn the_hide_folders_switch_is_kept_but_disabled() {
        // The implementation stays for a future enable; the constant is the switch.
        assert!(!BROWSE_FOLDERS_ENABLED, "the collapsed Save dialog is not offered");
        assert!(!shows_browse_folders(Mode::Save));
        assert!(!shows_browse_folders(Mode::Open));
        assert!(!shows_browse_folders(Mode::Folder));
    }

    #[test]
    fn previous_versions_is_for_one_file_system_item_file_or_folder() {
        let file = (PathBuf::from(r"C:\a\one.txt"), false);
        let folder = (PathBuf::from(r"C:\a\folder"), true);
        assert_eq!(
            previous_versions_target(std::slice::from_ref(&file)),
            Some(file.0.clone())
        );
        assert_eq!(
            previous_versions_target(std::slice::from_ref(&folder)),
            Some(folder.0.clone()),
            "a folder has previous versions too"
        );
        assert_eq!(
            previous_versions_target(&[file.clone(), folder.clone()]),
            None,
            "one item only"
        );
        let shell = (
            PathBuf::from(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_1\IMG.jpg"),
            false,
        );
        assert_eq!(
            previous_versions_target(std::slice::from_ref(&shell)),
            None,
            "no Windows previous-versions page"
        );
    }

    #[test]
    fn a_shell_folder_is_asked_about_by_its_parsing_name() {
        let parsing = r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_1\Internal storage";
        assert_eq!(
            nav_key(&rf_core::Location::Shell {
                parsing: parsing.into(),
                name: "Phone".into()
            }),
            Some(parsing.into())
        );
        assert_eq!(
            nav_key(&rf_core::Location::Path(PathBuf::from(r"C:\Windows"))),
            Some(r"C:\Windows".into())
        );
        assert_eq!(
            nav_key(&rf_core::Location::Home),
            None,
            "Home is not a folder change the app is asked about"
        );
        assert_eq!(nav_key(&rf_core::Location::RecycleBin), None);
    }

    #[test]
    fn only_a_single_answered_file_joins_the_name_history() {
        let one = PathBuf::from(r"C:\a\one.txt");
        let two = PathBuf::from(r"C:\a\two.txt");
        assert!(answer_joins_history(
            Mode::Open,
            std::slice::from_ref(&one),
            false
        ));
        assert!(answer_joins_history(
            Mode::Save,
            std::slice::from_ref(&one),
            false
        ));
        assert!(
            !answer_joins_history(Mode::Open, &[one.clone(), two], false),
            "two names are not one history entry"
        );
        assert!(
            !answer_joins_history(Mode::Folder, std::slice::from_ref(&one), false),
            "a folder picker has no name box"
        );
        assert!(
            !answer_joins_history(Mode::Open, std::slice::from_ref(&one), true),
            "a folder answer has no file name"
        );
        assert!(!answer_joins_history(Mode::Open, &[], false));
    }

    /// Issue 424: the chosen file type decides the extension, as in Windows' own dialog.
    #[test]
    fn the_chosen_file_type_gives_the_extension() {
        assert_eq!(save_ext("*.jpg;*.jpeg", "png").as_deref(), Some("jpg"), "the chosen type over the app's default");
        assert_eq!(save_ext("*.*", "png").as_deref(), Some("png"), "All files: the app's default");
        assert_eq!(save_ext("*.*", ""), None);
        assert_eq!(renamed_for_type("photo.png", "*.png", "*.jpg;*.jpeg").as_deref(), Some("photo.jpg"));
        assert_eq!(renamed_for_type("photo.PNG", "*.png", "*.jpg").as_deref(), Some("photo.jpg"));
        assert_eq!(renamed_for_type("photo", "*.png", "*.jpg"), None, "no extension: it is added when saving");
        assert_eq!(renamed_for_type("notes.txt", "*.png", "*.jpg"), None, "an extension of another type stays");
        assert_eq!(renamed_for_type("photo.png", "*.png", "*.*"), None, "All files has no extension of its own");
        assert_eq!(renamed_for_type("my.photo.png", "*.png", "*.webp").as_deref(), Some("my.photo.webp"));
    }
    use std::path::{Path, PathBuf};

    #[test]
    fn an_app_that_takes_folders_gets_the_selected_folder_or_the_open_one() {
        let dir = Path::new(r"C:\projeler");
        let folder = (PathBuf::from(r"C:\projeler\uygulama"), true);
        let file = (PathBuf::from(r"C:\projeler\pom.xml"), false);
        // one selected folder: that folder, also with a file's name still in the box
        assert_eq!(folder_choice(true, &[folder.clone()], "", Some(dir)), Some(folder.0.clone()));
        assert_eq!(folder_choice(true, &[folder.clone()], "pom.xml", Some(dir)), Some(folder.0.clone()));
        // nothing selected and nothing typed: the folder that is open
        assert_eq!(
            folder_choice(true, &[], "  ", Some(dir)),
            Some(dir.to_path_buf())
        );
        assert_eq!(
            folder_choice(true, &[], "", None),
            None,
            "no folder is open (a list of drives)"
        );
        // a shell folder is named by its parsing name, which is what the DLL can parse back
        let shell = Path::new("::{00000000-0000-0000-0000-000000000000}\\Phone");
        assert_eq!(
            folder_choice(true, &[], "", Some(shell)),
            Some(shell.to_path_buf())
        );
        // files stay files: a selected one, a typed one, several things selected
        assert_eq!(folder_choice(true, &[file.clone()], "pom.xml", Some(dir)), None);
        assert_eq!(folder_choice(true, &[], "pom.xml", Some(dir)), None);
        assert_eq!(folder_choice(true, &[folder.clone(), file.clone()], "", Some(dir)), None);
        // an ordinary Open dialog never answers with a folder
        assert_eq!(folder_choice(false, &[folder], "", Some(dir)), None);
        assert_eq!(folder_choice(false, &[], "", Some(dir)), None);
    }

    #[test]
    fn names_round_trip() {
        let ps = vec![PathBuf::from(r"C:\a\bir.txt"), PathBuf::from(r"C:\a\iki dosya.txt")];
        assert_eq!(names_text(&ps), "\"bir.txt\" \"iki dosya.txt\"");
        assert_eq!(parse_names(&names_text(&ps)), vec!["bir.txt", "iki dosya.txt"]);
        assert_eq!(parse_names("  rapor.pdf "), vec!["rapor.pdf"]);
        assert!(parse_names("").is_empty());
        assert_eq!(resolve(Some(Path::new(r"C:\a")), "b.txt"), Some(PathBuf::from(r"C:\a\b.txt")));
        assert_eq!(resolve(None, r"D:\x.txt"), Some(PathBuf::from(r"D:\x.txt")));
        assert_eq!(resolve(None, "x.txt"), None);
    }

    #[test]
    fn address_file_action_handles_open_save_and_folder_modes() {
        use super::{AddressFileAction, address_file_action};
        use rustyfiles_dialog::proto::Mode;

        let xpi = PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions\Picket Domain Router-2.0.3.xpi");
        let zip = PathBuf::from(r"C:\Users\tb\archive.zip");
        assert_eq!(address_file_action(Mode::Open, true, xpi.clone()), AddressFileAction::Finish(xpi.clone()));
        assert_eq!(address_file_action(Mode::Open, false, zip.clone()), AddressFileAction::Finish(zip));
        assert_eq!(address_file_action(Mode::Save, false, xpi.clone()), AddressFileAction::Finish(xpi.clone()));
        assert_eq!(
            address_file_action(Mode::Save, true, xpi.clone()),
            AddressFileAction::ConfirmOverwrite {
                target: xpi.clone(),
                parent: Some(PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions")),
                name: "Picket Domain Router-2.0.3.xpi".into(),
            }
        );
        assert_eq!(
            address_file_action(Mode::Folder, false, xpi),
            AddressFileAction::Navigate(PathBuf::from(r"C:\Users\tb\Documents\firefox-extensions"))
        );
    }

    /// The Save dialog's own look at the name, as Windows does it (`FOS_NOVALIDATE` skips it).
    #[test]
    fn save_names_are_checked_as_windows_does() {
        for ok in ["photo.png", "iki dosya.txt", "CONSOLE.txt", "café.txt", "a.b.c", "COM10.txt", "dot.txt.", "trail.txt "] {
            assert_eq!(name_problem(ok), None, "{ok:?} is a name Windows accepts");
        }
        for bad in ["a<b.txt", "a>b", "a:b", "a*b", "a?b", "a\"b", "a|b", "a\u{7}b", "CON", "con.txt", "LPT9.doc", "NUL "] {
            assert!(name_problem(bad).is_some(), "{bad:?} is not a name Windows accepts");
        }
        assert!(name_problem(&"a".repeat(256)).is_some(), "a name of 256 units is too long");
        assert_eq!(name_problem(&"a".repeat(255)), None, "255 is the most a name may have");

        // (a full path is taken as it stands; a relative path may hold separators too, as in
        // Windows' own dialog: only the last part is the name)
        assert_eq!(typed_name_problem(r"C:\temp\photo.png"), None);
        assert!(typed_name_problem(r"C:\temp\a?.png").is_some());
        assert_eq!(typed_name_problem(r"sub\photo.png"), None);
        assert_eq!(typed_name_problem(r"sub/photo.png"), None);
        assert!(typed_name_problem(r"sub\a?.png").is_some());
        assert_eq!(typed_name_problem("photo.png"), None);

        // (Windows drops what a name ends in; a name of dots only is left alone)
        assert_eq!(trim_name_end("dot.txt."), "dot.txt");
        assert_eq!(trim_name_end("trail.txt "), "trail.txt");
        assert_eq!(trim_name_end("a. . ."), "a");
        assert_eq!(trim_name_end("."), ".");
        assert_eq!(trim_name_end(".."), "..");
        assert_eq!(trim_name_end(r"sub\file.txt."), r"sub\file.txt");
    }
}

/// Appends a line to `%LOCALAPPDATA%/rustyfiles/dialog.log` (where the dialog DLL logs).
pub(crate) fn dialog_log(line: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let path = PathBuf::from(dir).join("rustyfiles").join("dialog.log");
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&path) {
        let _ = writeln!(f, "{secs} rustyfiles[{}] app {} {line}", std::process::id(), env!("CARGO_PKG_VERSION"));
    }
}

#[cfg(test)]
mod start_folder_tests {
    use super::{finished_folder, start_folders};
    use rustyfiles_dialog::proto::{Mode, Request};
    use std::path::PathBuf;

    fn req(folder: Option<&str>, from_app: Option<bool>) -> Request {
        Request { folder: folder.map(Into::into), folder_from_app: from_app, ..Default::default() }
    }

    /// HANO on Discord: an app that names no folder of its own starts where the last pick for it ended.
    #[test]
    fn the_last_folder_comes_before_a_default_but_not_before_the_apps_choice_or_a_pin() {
        let last = || Some(r"D:\Projects".to_string());
        assert_eq!(start_folders(None, last(), &req(Some(r"C:\Users\me\Documents"), Some(false))), [r"D:\Projects", r"C:\Users\me\Documents"]);
        assert_eq!(start_folders(None, last(), &req(Some(r"C:\Work"), Some(true))), [r"C:\Work"], "the app's own folder wins");
        assert_eq!(start_folders(Some(r"E:\Pinned".into()), last(), &req(None, Some(false))), [r"E:\Pinned", r"D:\Projects"]);
        assert_eq!(start_folders(None, last(), &req(Some(r"C:\Old"), None)), [r"C:\Old"], "an older DLL: as before");
    }

    #[test]
    fn a_pick_is_remembered_by_its_folder() {
        let dir = std::env::temp_dir();
        assert_eq!(finished_folder(Mode::Open, &[dir.join("rapor.pdf")]), Some(dir.clone()));
        assert_eq!(finished_folder(Mode::Save, &[dir.join("new.txt")]), Some(dir.clone()));
        assert_eq!(finished_folder(Mode::Folder, &[dir.join("x")]), Some(dir.join("x")));
        assert_eq!(finished_folder(Mode::Open, &[]), None::<PathBuf>);
    }
}
