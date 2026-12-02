use crate::{detect::{self, Program, Scan, Source}, tracker::{self, Found, Project, Release, Result}};
use std::{cmp::Ordering, ffi::{OsStr, OsString}, fs, mem::size_of, os::windows::ffi::{OsStrExt, OsStringExt}, path::{Path, PathBuf}, ptr::{null, null_mut}, sync::mpsc::{self, Receiver, Sender}, thread, time::{Duration, Instant}};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED},
    System::SystemServices::{SS_CENTERIMAGE, SS_ICON, SS_NOPREFIX, SS_PATHELLIPSIS, SS_WHITERECT},
    UI::{Controls::{*, Dialogs::*}, Input::KeyboardAndMouse::{EnableWindow, GetFocus}, HiDpi::{GetDpiForSystem, GetDpiForWindow}, Shell::*, WindowsAndMessaging::*},
};

const APP: &str = env!("CARGO_PKG_NAME");
const TRAY: u32 = WM_APP + 1;
const ACTION: u32 = WM_APP + 2;
/// Notification code we post ourselves when the list selection changes.
const SELECTION_CHANGED: usize = 1;

// Window size limits and default size, in device-independent pixels (96 DPI).
const MIN_WIDTH: i32 = 690;
const MIN_HEIGHT: i32 = 672;
const START_WIDTH: i32 = 780;
const START_HEIGHT: i32 = 722;

// Commands.
const ADD: usize = 101;
const CHECK: usize = 102;
const INSTALL: usize = 103;
const DOWNLOAD: usize = 104;
const MARK: usize = 105;
const REMOVE: usize = 106;
const QUIT: usize = 107;
const HIDE: usize = 108;
const STARTUP: usize = 109;
const LIST: usize = 110;
const ASSETS: usize = 111;
const INPUT: usize = 112;
const PRERELEASE: usize = 113;
const CHANGE_FOLDER: usize = 114;
const OPEN_FOLDER: usize = 115;
const SEARCH: usize = 116;
const TRACK: usize = 117;
const VIEW: usize = 118;
const BACK: usize = 119;
const LOCATE: usize = 121;
const SET_APP: usize = 122;
const OPEN_APP: usize = 123;
const CLEAR_APP: usize = 124;
/// Posted to ourselves after the window moves to a monitor with another scale.
const RESCALE: usize = 120;
/// What the dialog keyboard handling sends for Enter and Escape.
const ENTER: usize = IDOK as usize;
const ESCAPE: usize = IDCANCEL as usize;
// Static labels (not commands, but they need IDs to be found for layout and text).
const LABEL_LIST: usize = 201;
const LABEL_ASSET: usize = 202;
const DETAILS: usize = 203;
const STATUS: usize = 204;
const APP_ICON_ID: usize = 1; // resource ID winresource gives the embedded icon
const ICON: usize = 205;
const TITLE: usize = 206;
const SUBTITLE: usize = 207;
const FOLDER: usize = 208;
const INPUT_FRAME: usize = 209;

// Column headings for the two things the list can show.
const PROJECT_COLUMNS: [&str; 4] = ["Project", "Installed", "Latest", "Status"];
const SEARCH_COLUMNS: [&str; 4] = ["Repository", "Language", "Stars", "Last update"];
/// Controls that only apply to one of those views.
const PROJECT_ONLY: [usize; 11] = [LOCATE, SET_APP, OPEN_APP, CLEAR_APP, LABEL_ASSET, ASSETS, INSTALL, DOWNLOAD, MARK, REMOVE, CHECK];
const SEARCH_ONLY: [usize; 2] = [TRACK, BACK];

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn string_from(h: HWND) -> String {
    unsafe {
        let mut buffer = vec![0; GetWindowTextLengthW(h) as usize + 1];
        let n = GetWindowTextW(h, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..n as usize])
    }
}
fn caption(h: HWND, s: &str) { unsafe { SetWindowTextW(h, wide(s).as_ptr()); } }
pub fn alert(s: &str) { unsafe { MessageBoxW(null_mut(), wide(s).as_ptr(), wide(APP).as_ptr(), MB_ICONERROR); } }
fn confirm(h: HWND, s: &str) -> bool {
    unsafe { MessageBoxW(h, wide(s).as_ptr(), wide(APP).as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES }
}

/// Shows the Windows folder chooser. Returns None if the user cancels.
fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    let title = wide(title);
    unsafe {
        let mut info: BROWSEINFOW = std::mem::zeroed();
        info.hwndOwner = owner;
        info.lpszTitle = title.as_ptr();
        info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let item = SHBrowseForFolderW(&info);
        if item.is_null() { return None; }
        let mut path = [0u16; MAX_PATH as usize];
        let found = SHGetPathFromIDListW(item, path.as_mut_ptr()) != 0;
        CoTaskMemFree(item as _);
        let length = path.iter().position(|&c| c == 0)?;
        found.then(|| PathBuf::from(OsString::from_wide(&path[..length])))
    }
}

/// Asks for the program file of a portable app. Returns None if the user cancels.
fn pick_program(owner: HWND) -> Option<PathBuf> {
    let title = wide("Choose the installed program file");
    let filter: Vec<u16> = "Programs (*.exe, *.dll)\0*.exe;*.dll\0All files\0*.*\0\0".encode_utf16().collect();
    let mut path = vec![0u16; 32768];
    unsafe {
        let mut dialog: OPENFILENAMEW = std::mem::zeroed();
        dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        dialog.hwndOwner = owner;
        dialog.lpstrTitle = title.as_ptr();
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = path.as_mut_ptr();
        dialog.nMaxFile = path.len() as u32;
        dialog.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
        if GetOpenFileNameW(&mut dialog) == 0 { return None; }
    }
    let length = path.iter().position(|&c| c == 0)?;
    Some(PathBuf::from(OsString::from_wide(&path[..length])))
}

/// Opens a folder or web address with whatever Windows uses for it.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

fn open_target(owner: HWND, target: &OsStr) -> Result<()> {
    let path: Vec<u16> = target.encode_wide().chain(Some(0)).collect();
    let code = unsafe { ShellExecuteW(owner, wide("open").as_ptr(), path.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    // ShellExecuteW reports success with a value above 32.
    if code as usize <= 32 { return Err("Windows could not open it.".into()); }
    Ok(())
}

/// Current DPI of a window (falls back to 96 if the window has no handle yet).
fn dpi_of(h: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(h) } as i32;
    if dpi > 0 { dpi } else { 96 }
}
/// Converts a device-independent value to physical pixels for the given DPI.
fn px(value: i32, dpi: i32) -> i32 { value * dpi / 96 }

unsafe extern "system" fn wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => { PostMessageW(h, ACTION, w, l); 0 }
            WM_NOTIFY => {
                let header = &*(l as *const NMHDR);
                if header.idFrom == LIST && header.code == LVN_ITEMCHANGED {
                    let change = &*(l as *const NMLISTVIEW);
                    let selection_flipped = (change.uOldState ^ change.uNewState) & LVIS_SELECTED != 0;
                    if change.uChanged & LVIF_STATE != 0 && selection_flipped {
                        PostMessageW(h, ACTION, LIST | (SELECTION_CHANGED << 16), 0);
                    }
                    0
                } else {
                    DefWindowProcW(h, msg, w, l)
                }
            }
            WM_SIZE => { if w as u32 != SIZE_MINIMIZED { layout(h); } 0 }
            WM_GETMINMAXINFO => {
                let info = &mut *(l as *mut MINMAXINFO);
                let dpi = dpi_of(h);
                info.ptMinTrackSize = POINT { x: px(MIN_WIDTH, dpi), y: px(MIN_HEIGHT, dpi) };
                0
            }
            WM_DPICHANGED => {
                let r = &*(l as *const RECT);
                SetWindowPos(h, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                PostMessageW(h, ACTION, RESCALE, 0);
                0
            }
            WM_CLOSE => { PostMessageW(h, ACTION, HIDE, 0); 0 }
            WM_DESTROY => { PostQuitMessage(0); 0 }
            TRAY if matches!(l as u32, WM_LBUTTONUP | WM_RBUTTONUP | NIN_BALLOONUSERCLICK) => {
                ShowWindow(h, SW_RESTORE); SetForegroundWindow(h); 0
            }
            _ => DefWindowProcW(h, msg, w, l)
        }
    }
}

/// Positions every control for the current client size. Controls are looked up by ID,
/// so the window procedure can call this without holding any state.
fn layout(h: HWND) {
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(h, &mut rc);
        let dpi = dpi_of(h);
        // Work in device-independent units so the arithmetic is the same at every scale.
        let width = (rc.right - rc.left) * 96 / dpi;
        let height = (rc.bottom - rc.top) * 96 / dpi;
        const M: i32 = 16;
        let inner = width - 2 * M;

        // Bottom-up: footer, status, action buttons, file picker, details.
        let footer_y = height - M - 28;
        let status_y = footer_y - 12 - 40;
        let folder_y = status_y - 8 - 28;
        let actions_y = folder_y - 10 - 30;
        let asset_y = actions_y - 10 - 24;
        let asset_label_y = asset_y - 22;
        // Four lines of body text, with room for one to wrap.
        let details_y = asset_label_y - 8 - 96;
        let list_y = 160;
        let list_h = (details_y - 12 - list_y).max(80);

        let place = |id: usize, x: i32, y: i32, w: i32, hgt: i32| {
            MoveWindow(GetDlgItem(h, id as i32), px(x, dpi), px(y, dpi), px(w, dpi), px(hgt, dpi), 1);
        };

        place(ICON, M, 12, 44, 44);
        place(TITLE, M + 56, 6, inner - 56, 32);
        place(SUBTITLE, M + 56, 40, inner - 56, 20);
        // A single-line edit cannot centre its text, so a bordered white box frames it.
        let input_w = inner - 2 * (120 + 8);
        place(INPUT_FRAME, M, 69, input_w, 26);
        place(INPUT, M + 7, 72, input_w - 14, 20);
        place(SEARCH, width - M - 120 - 8 - 120, 68, 120, 28);
        place(ADD, width - M - 120, 68, 120, 28);
        place(PRERELEASE, M, 104, 320, 24);
        place(LABEL_LIST, M, 136, inner, 20);
        place(LIST, M, list_y, inner, list_h);
        place(DETAILS, M, details_y, inner - 2 * 120 - 16, 96);
        place(VIEW, width - M - 2 * 120 - 8, details_y, 120, 28);
        place(LOCATE, width - M - 120, details_y, 120, 28);
        place(SET_APP, width - M - 2 * 120 - 8, details_y + 32, 120, 28);
        place(OPEN_APP, width - M - 120, details_y + 32, 120, 28);
        place(CLEAR_APP, width - M - 2 * 120 - 8, details_y + 64, 120, 28);
        place(LABEL_ASSET, M, asset_label_y, inner, 20);
        place(ASSETS, M, asset_y, inner, 200); // drop-down height; buttons below sit on top of it
        place(INSTALL, M, actions_y, 140, 30);
        place(DOWNLOAD, M + 148, actions_y, 100, 30);
        place(MARK, M + 256, actions_y, 140, 30);
        place(CHECK, width - M - 120, actions_y, 120, 30);
        place(REMOVE, width - M - 120 - 8 - 100, actions_y, 100, 30);
        place(TRACK, M, actions_y, 140, 30);
        place(BACK, width - M - 180, actions_y, 180, 30);
        place(FOLDER, M, folder_y, inner - 2 * (110 + 8), 28);
        place(CHANGE_FOLDER, width - M - 110 - 8 - 110, folder_y, 110, 28);
        place(OPEN_FOLDER, width - M - 110, folder_y, 110, 28);
        place(STATUS, M, status_y, inner, 40);
        place(STARTUP, M, footer_y, 240, 28);
        place(QUIT, width - M - 100, footer_y, 100, 28);
        place(HIDE, width - M - 100 - 8 - 130, footer_y, 130, 28);

        fit_columns(h);
        // Repaint everything so no text is left behind at a control's old position.
        RedrawWindow(h, null(), null_mut(), RDW_ERASE | RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

/// Sizes the four list columns to fill the list; the name takes the spare width.
fn fit_columns(h: HWND) {
    unsafe {
        let list = GetDlgItem(h, LIST as i32);
        let dpi = dpi_of(h);
        // The client area already excludes the border and any vertical scroll bar.
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(list, &mut rc);
        let fixed = [124, 124, 160].map(|width| px(width, dpi));
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, (rc.right - fixed.iter().sum::<i32>()) as isize);
        for (column, width) in fixed.iter().enumerate() {
            SendMessageW(list, LVM_SETCOLUMNWIDTH, column + 1, *width as isize);
        }
    }
}

/// Loads the embedded app icon into the header at the window's scale.
fn set_header_icon(h: HWND) {
    unsafe {
        let size = px(40, dpi_of(h));
        let image = LoadImageW(GetModuleHandleW(null()), APP_ICON_ID as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
        let old = SendMessageW(GetDlgItem(h, ICON as i32), STM_SETICON, image as usize, 0);
        if old != 0 { DestroyIcon(old as HICON); }
    }
}

fn child(h: HWND, font: HFONT, class: &str, title: &str, id: usize, style: u32) -> HWND {
    unsafe {
        let c = CreateWindowExW(0, wide(class).as_ptr(), wide(title).as_ptr(), WS_VISIBLE | WS_CHILD | style,
            0, 0, 0, 0, h, id as HMENU, GetModuleHandleW(null()), null());
        SendMessageW(c, WM_SETFONT, font as usize, 1);
        c
    }
}

fn make_font(dpi: i32, points: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(-((points * dpi + 36) / 72), 0, 0, 0, weight, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, wide("Segoe UI").as_ptr())
    }
}

fn buffer<const N: usize>(s: &str) -> [u16;N] {
    let mut out = [0;N];
    for (dst, src) in out[..N-1].iter_mut().zip(s.encode_utf16()) { *dst = src; }
    out
}
fn tray(h: HWND, op: u32, message: Option<&str>) -> bool {
    unsafe {
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = h;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY;
        data.hIcon = LoadIconW(GetModuleHandleW(null()), APP_ICON_ID as *const u16);
        data.szTip = buffer(APP);
        if let Some(text) = message {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_INFO;
            data.szInfoTitle = buffer("New GitHub release");
            data.szInfo = buffer(text);
        }
        Shell_NotifyIconW(op, &data) != 0
    }
}

/// Version scans are optional extras: a failed one must not lose the main result.
type Scanned = std::result::Result<Scan, String>;
fn scan(files: &[String]) -> Scanned { detect::scan(files).map_err(|e| e.to_string()) }

/// An installation that ran, with the installed programs before and after it.
struct Opened { repo: String, tag: String, before: Scanned, after: Scanned }

enum Event {
    Added(String, bool, Release, Scanned),
    Checked(Vec<(String, std::result::Result<Release,String>)>, Scanned),
    File(PathBuf, Option<Opened>),
    Located(String, String, Scan),
    Extracted(String, String, PathBuf, Scanned),
    Found(String, Vec<Found>),
}

/// Describes a project's installed and status columns.
fn summary(p: &Project) -> (String, &'static str) {
    if let Some(version) = &p.detected {
        let status = match detect::compare(version, &p.release.tag_name) {
            Some(Ordering::Less) => "Update available",
            Some(_) => "Up to date",
            // The user's own record settles versions that cannot be compared.
            None if p.installed.as_ref() == Some(&p.release.tag_name) => "Up to date",
            None => "Check manually",
        };
        return (version.clone(), status);
    }
    match &p.installed {
        Some(tag) if tag == &p.release.tag_name => (tag.clone(), "Up to date"),
        Some(tag) => (tag.clone(), "Update available"),
        None => ("Not recorded".to_owned(), "Tracking"),
    }
}

struct Window {
    h: HWND,
    font: HFONT,
    title_font: HFONT,
    projects: Vec<Project>,
    /// The search text and results while the list shows GitHub search results.
    found: Option<(String, Vec<Found>)>,
    tx: Sender<Result<Event>>, rx: Receiver<Result<Event>>,
    busy: bool, next: Instant, tray_ready: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.font as _);
            DeleteObject(self.title_font as _);
        }
    }
}

impl Window {
    fn new(h: HWND, projects: Vec<Project>) -> Self {
        let dpi = dpi_of(h);
        let font = make_font(dpi, 10, FW_NORMAL as i32);
        let title_font = make_font(dpi, 16, FW_SEMIBOLD as i32);
        let make = |class, title, id, style: u32| child(h, font, class, title, id, WS_TABSTOP | style);

        // Header: the app icon (embedded from assets/app.ico), name and subtitle.
        child(h, font, "STATIC", "", ICON, SS_ICON as u32);
        set_header_icon(h);
        child(h, title_font, "STATIC", APP, TITLE, 0);
        child(h, font, "STATIC", "GitHub release tracker", SUBTITLE, 0);

        let frame = child(h, font, "STATIC", "", INPUT_FRAME, SS_WHITERECT | WS_BORDER | WS_CLIPSIBLINGS);
        make("EDIT", "", INPUT, ES_AUTOHSCROLL as u32);
        unsafe { SetWindowPos(frame, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
        make("BUTTON", "Search GitHub", SEARCH, 0);
        make("BUTTON", "Add project", ADD, 0);
        make("BUTTON", "Include prereleases", PRERELEASE, BS_AUTOCHECKBOX as u32);
        child(h, font, "STATIC", "", LABEL_LIST, SS_NOPREFIX);

        let list = make("SysListView32", "", LIST, WS_BORDER | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS);
        unsafe {
            SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0,
                (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        }
        for (column, title) in PROJECT_COLUMNS.iter().enumerate() {
            let mut text = wide(title);
            let mut col: LVCOLUMNW = unsafe { std::mem::zeroed() };
            col.mask = LVCF_TEXT | LVCF_WIDTH;
            col.cx = 120;
            col.pszText = text.as_mut_ptr();
            unsafe { SendMessageW(list, LVM_INSERTCOLUMNW, column, &col as *const _ as isize); }
        }

        child(h, font, "STATIC", "Windows file", LABEL_ASSET, 0);
        // Created before the buttons so the buttons sit on top of its drop-down area.
        make("COMBOBOX", "", ASSETS, WS_VSCROLL | CBS_DROPDOWNLIST as u32);
        child(h, font, "STATIC", "", DETAILS, SS_NOPREFIX);
        make("BUTTON", "Install / open ZIP", INSTALL, 0);
        make("BUTTON", "Download", DOWNLOAD, 0);
        make("BUTTON", "Mark as installed", MARK, 0);
        make("BUTTON", "Remove", REMOVE, 0);
        make("BUTTON", "Check updates", CHECK, 0);
        make("BUTTON", "Track project", TRACK, 0);
        make("BUTTON", "Open on GitHub", VIEW, 0);
        make("BUTTON", "Locate program", LOCATE, 0);
        make("BUTTON", "Set app folder", SET_APP, 0);
        make("BUTTON", "Open app folder", OPEN_APP, 0);
        make("BUTTON", "Clear app folder", CLEAR_APP, 0);
        make("BUTTON", "Back to tracked projects", BACK, 0);
        child(h, font, "STATIC", "", FOLDER, SS_PATHELLIPSIS | SS_NOPREFIX | SS_CENTERIMAGE);
        make("BUTTON", "Change folder", CHANGE_FOLDER, 0);
        make("BUTTON", "Open folder", OPEN_FOLDER, 0);
        child(h, font, "STATIC", "", STATUS, SS_NOPREFIX);
        make("BUTTON", "Start in tray at sign-in", STARTUP, BS_AUTOCHECKBOX as u32);
        make("BUTTON", "Hide to tray", HIDE, 0);
        make("BUTTON", "Quit", QUIT, 0);

        unsafe {
            SendMessageW(GetDlgItem(h, INPUT as i32), EM_SETCUEBANNER, 1,
                wide("Search GitHub, or paste owner/repo or a repository URL").as_ptr() as isize);
            let startup = GetDlgItem(h, STARTUP as i32);
            SendMessageW(startup, BM_SETCHECK,
                usize::from(tracker::startup_link().is_ok_and(|p| p.is_file())), 0);
        }

        let (tx, rx) = mpsc::channel();
        let app = Self {
            h, font, title_font, projects, found: None, tx, rx, busy: false, next: Instant::now(),
            tray_ready: tray(h, NIM_ADD, None),
        };
        layout(h);
        app.show_folder();
        app.render(None);
        app.say("Checks run hourly while the app is open. Closing the window keeps it in the notification area.");
        app
    }

    fn item(&self, id: usize) -> HWND { unsafe { GetDlgItem(self.h, id as i32) } }
    fn say(&self, text: &str) { caption(self.item(STATUS), text); }

    fn show_folder(&self) {
        let text = match tracker::download_dir() {
            Ok(dir) => format!("Downloads: {}", dir.display()),
            Err(e) => format!("Downloads: {e}"),
        };
        caption(self.item(FOLDER), &text);
    }

    fn selected(&self) -> Option<usize> {
        let index = unsafe {
            SendMessageW(self.item(LIST), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)
        };
        usize::try_from(index).ok().filter(|i| *i < self.rows())
    }

    fn rows(&self) -> usize {
        self.found.as_ref().map_or(self.projects.len(), |(_, found)| found.len())
    }

    fn render(&self, selected: Option<usize>) {
        let list = self.item(LIST);
        unsafe { SendMessageW(list, LVM_DELETEALLITEMS, 0, 0); }
        let headings = if self.found.is_some() { SEARCH_COLUMNS } else { PROJECT_COLUMNS };
        for (column, title) in headings.iter().enumerate() {
            let mut text = wide(title);
            let mut col: LVCOLUMNW = unsafe { std::mem::zeroed() };
            col.mask = LVCF_TEXT;
            col.pszText = text.as_mut_ptr();
            unsafe { SendMessageW(list, LVM_SETCOLUMNW, column, &col as *const _ as isize); }
        }
        let rows: Vec<[String; 4]> = match &self.found {
            Some((_, found)) => found.iter().map(|f| [
                f.full_name.clone(),
                f.language.clone().unwrap_or_default(),
                f.stargazers_count.to_string(),
                f.pushed_at.as_deref().unwrap_or("").chars().take(10).collect(),
            ]).collect(),
            None => self.projects.iter().map(|p| {
                let (installed, status) = summary(p);
                [p.repo.clone(), installed, p.release.tag_name.clone(), status.to_owned()]
            }).collect(),
        };
        for (row, [name, rest @ ..]) in rows.iter().enumerate() {
            let mut text = wide(name);
            let mut item: LVITEMW = unsafe { std::mem::zeroed() };
            item.mask = LVIF_TEXT;
            item.iItem = row as i32;
            item.pszText = text.as_mut_ptr();
            unsafe { SendMessageW(list, LVM_INSERTITEMW, 0, &item as *const _ as isize); }
            for (column, value) in (1..).zip(rest) {
                let mut value = wide(value);
                let mut sub: LVITEMW = unsafe { std::mem::zeroed() };
                sub.iSubItem = column;
                sub.pszText = value.as_mut_ptr();
                unsafe { SendMessageW(list, LVM_SETITEMTEXTW, row, &sub as *const _ as isize); }
            }
        }
        if let Some(row) = selected.filter(|row| *row < self.rows()) {
            let mut item: LVITEMW = unsafe { std::mem::zeroed() };
            item.state = LVIS_SELECTED | LVIS_FOCUSED;
            item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
            unsafe {
                SendMessageW(list, LVM_SETITEMSTATE, row, &item as *const _ as isize);
                SendMessageW(list, LVM_ENSUREVISIBLE, row, 0);
            }
        }
        for (ids, show) in [(&PROJECT_ONLY[..], self.found.is_none()), (&SEARCH_ONLY[..], self.found.is_some())] {
            for &id in ids { unsafe { ShowWindow(self.item(id), if show { SW_SHOW } else { SW_HIDE }); } }
        }
        fit_columns(self.h);
        self.sync();
    }

    /// Refreshes the file picker, button states and details for the current selection.
    fn sync(&self) {
        let selected = self.selected();
        let project = selected.filter(|_| self.found.is_none()).map(|i| &self.projects[i]);
        let result = selected.and_then(|i| self.found.as_ref().map(|(_, found)| &found[i]));
        let combo = self.item(ASSETS);
        unsafe {
            SendMessageW(combo, CB_RESETCONTENT, 0, 0);
            if let Some(p) = project {
                for asset in &p.release.assets {
                    let name = wide(&asset.name);
                    SendMessageW(combo, CB_ADDSTRING, 0, name.as_ptr() as isize);
                }
                let preferred = p.preferred().unwrap_or(usize::MAX);
                SendMessageW(combo, CB_SETCURSEL, preferred, 0);
            }
        }
        let has_asset = unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0) } >= 0;
        let assets = project.map_or(0, |p| p.release.assets.len());

        let idle = !self.busy;
        let has_project = selected.is_some();
        let set = |id: usize, on: bool| unsafe { EnableWindow(self.item(id), on as i32); };
        set(INPUT, idle);
        set(ADD, idle);
        set(SEARCH, idle);
        set(TRACK, idle && result.is_some());
        set(VIEW, selected.is_some());
        set(BACK, idle);
        set(PRERELEASE, idle);
        set(CHANGE_FOLDER, idle);
        set(LIST, idle);
        set(CHECK, idle && !self.projects.is_empty());
        set(ASSETS, idle && has_project && assets > 0);
        set(INSTALL, idle && has_project && has_asset);
        set(DOWNLOAD, idle && has_project && has_asset);
        // Marking has no effect while a comparable version is being detected.
        let known = project.is_some_and(|p| p.detected.as_ref()
            .is_some_and(|v| detect::compare(v, &p.release.tag_name).is_some()));
        set(MARK, idle && has_project && !known);
        set(LOCATE, idle && has_project);
        set(SET_APP, idle && has_project);
        set(OPEN_APP, project.is_some_and(|p| p.folder.is_some()));
        set(CLEAR_APP, idle && project.is_some_and(|p| p.folder.is_some()));
        set(REMOVE, idle && has_project);

        caption(self.item(LABEL_LIST), &match &self.found {
            Some((query, found)) => format!("Search results for \"{query}\" ({})", found.len()),
            None => "Tracked projects".to_owned(),
        });

        if let Some((_, found)) = &self.found {
            let details = match result {
                Some(f) => {
                    let archived = if f.archived { "   ·   Archived" } else { "" };
                    let mut about: String = f.description.as_deref().unwrap_or("No description.").chars().take(130).collect();
                    if f.description.as_ref().is_some_and(|d| d.chars().count() > 130) { about.push('…'); }
                    format!("{}{archived}\n{about}", f.full_name)
                }
                None if found.is_empty() => "No repositories matched. Try different words.".to_owned(),
                None => "Select a repository, then choose Track project.".to_owned(),
            };
            caption(self.item(DETAILS), &details);
            return;
        }

        let details = match project {
            None if self.projects.is_empty() =>
                "No projects yet. Search GitHub above, or paste a repository and choose Add project.".to_owned(),
            None => "Select a project to see its installed version, latest release and Windows files.".to_owned(),
            Some(p) => {
                let (mut installed, _) = summary(p);
                match &p.source {
                    Some(Source::Program(_)) => installed.push_str(" (from Windows)"),
                    Some(Source::File(path)) => {
                        let name = Path::new(path).file_name().unwrap_or_default().to_string_lossy();
                        if p.detected.is_some() { installed.push_str(&format!(" (from {name})")); }
                    }
                    None => {}
                }
                let channel = if p.prereleases { "Includes prereleases" } else { "Stable releases only" };
                let files = if p.release.assets.is_empty() {
                    "This release has no EXE, MSI or ZIP file, so only the version is tracked.".to_owned()
                } else {
                    "Choose the Windows file to follow. Install opens EXE and MSI files and ZIP archives.".to_owned()
                };
                let folder = match &p.folder {
                    Some(dir) => format!("App folder: {dir}\nA ZIP update is extracted into it, replacing files of the same name."),
                    None => "No app folder set. Choose Set app folder to extract ZIP updates into your portable app.".to_owned(),
                };
                format!("{}   ·   {}\nInstalled: {}   ·   Latest: {}\n{}\n{}", p.repo, channel, installed, p.release.tag_name, files, folder)
            }
        };
        caption(self.item(DETAILS), &details);
    }

    fn persist(&mut self, updated: Vec<Project>, selected: Option<usize>) -> Result<()> {
        tracker::save(&updated)?;
        self.projects = updated;
        // Leave search results alone; the projects are redrawn on the way back.
        if self.found.is_none() {
            self.render(selected.map(|i| i.min(self.projects.len().saturating_sub(1))));
        }
        Ok(())
    }

    fn work(&mut self, status: &str, action: impl FnOnce()->Result<Event> + Send + 'static) {
        self.busy = true;
        self.say(status);
        self.sync();
        let tx = self.tx.clone();
        thread::spawn(move || { let _ = tx.send(action()); });
    }

    fn refresh(&mut self) {
        self.next = Instant::now() + Duration::from_secs(3600);
        if self.projects.is_empty() { return; }
        let repos: Vec<_> = self.projects.iter().map(|p|(p.repo.clone(),p.prereleases)).collect();
        let files = detect::files(&self.projects);
        self.work("Checking GitHub releases…", move || {
            let results = repos.into_iter().map(|(r, prereleases)| {
                let result = tracker::latest(&r, prereleases).map_err(|e|e.to_string());
                (r,result)
            }).collect();
            Ok(Event::Checked(results, scan(&files)))
        });
    }

    /// Asks about programs that may be tracked projects. Nothing is asked while the
    /// window is hidden; the next check asks again.
    fn ask(&mut self, candidates: Vec<(String, Program)>) -> Result<()> {
        if unsafe { IsWindowVisible(self.h) } == 0 { return Ok(()); }
        for (repo, program) in candidates {
            let publisher = if program.publisher.is_empty() { String::new() } else { format!(" from {}", program.publisher) };
            let yes = confirm(self.h, &format!("Windows lists {} {}{publisher}.\n\nIs this your installed copy of {repo}? Choose Yes to follow its version.", program.name, program.version));
            let mut updated = self.projects.clone();
            if let Some(i) = updated.iter().position(|p| p.repo == repo) {
                detect::answer(&mut updated[i], &program, yes);
                let selected = self.selected().filter(|_| self.found.is_none());
                self.persist(updated, selected)?;
            }
        }
        Ok(())
    }

    fn add(&mut self, input: &str) -> Result<()> {
        let repo = tracker::repository(input)?;
        if self.projects.iter().any(|p|p.repo==repo) { return Err("You are already tracking this project.".into()); }
        let prereleases = unsafe {SendMessageW(self.item(PRERELEASE),BM_GETCHECK,0,0) == 1};
        self.work("Looking up the latest release…", move || {
            let release = tracker::latest(&repo, prereleases)?;
            Ok(Event::Added(repo,prereleases,release,scan(&[])))
        });
        Ok(())
    }

    fn search(&mut self) -> Result<()> {
        let query = string_from(self.item(INPUT)).trim().to_owned();
        if query.is_empty() { return Err("Type something to search for.".into()); }
        self.work("Searching GitHub…", move || {
            let found = tracker::search(&query)?;
            Ok(Event::Found(query, found))
        });
        Ok(())
    }

    /// Recreates fonts and the icon for a new display scale.
    fn rescale(&mut self) {
        let dpi = dpi_of(self.h);
        let old = [self.font, self.title_font];
        self.font = make_font(dpi, 10, FW_NORMAL as i32);
        self.title_font = make_font(dpi, 16, FW_SEMIBOLD as i32);
        unsafe {
            let mut c = GetWindow(self.h, GW_CHILD);
            while !c.is_null() {
                let font = if GetDlgCtrlID(c) == TITLE as i32 { self.title_font } else { self.font };
                SendMessageW(c, WM_SETFONT, font as usize, 1);
                c = GetWindow(c, GW_HWNDNEXT);
            }
            for font in old { DeleteObject(font as _); }
        }
        set_header_icon(self.h);
        layout(self.h);
    }

    fn action(&mut self, id: usize, code: usize) -> Result<()> {
        // The edit box reports focus and typing, which needs no response.
        if id == INPUT { return Ok(()); }
        if id == RESCALE { self.rescale(); return Ok(()); }
        if id == STARTUP {
            let button = self.item(STARTUP);
            let enable = unsafe {SendMessageW(button,BM_GETCHECK,0,0) == 1};
            if let Err(error) = tracker::set_startup(enable) {
                unsafe {SendMessageW(button,BM_SETCHECK,usize::from(!enable),0);}
                return Err(error);
            }
            self.say(if enable { "The app will start in the notification area at sign-in." } else { "Start at sign-in is off." });
            return Ok(());
        }
        if id == HIDE {
            if self.tray_ready { unsafe {ShowWindow(self.h,SW_HIDE);} }
            else { unsafe {ShowWindow(self.h,SW_MINIMIZE);} }
            return Ok(());
        }
        if id == OPEN_FOLDER {
            let dir = tracker::download_dir()?;
            fs::create_dir_all(&dir)?;
            return open_target(self.h, dir.as_os_str());
        }
        if id == OPEN_APP {
            let Some(dir) = self.selected().filter(|_| self.found.is_none()).and_then(|i| self.projects[i].folder.clone()) else {return Ok(())};
            if !Path::new(&dir).is_dir() { return Err("That folder no longer exists. Choose Set app folder to pick it again.".into()); }
            return open_target(self.h, OsStr::new(&dir));
        }
        if id == LIST {
            if code == SELECTION_CHANGED { self.sync(); }
            return Ok(());
        }
        if id == VIEW {
            if let Some(i) = self.selected() {
                let name = match &self.found {
                    Some((_, found)) => &found[i].full_name,
                    None => &self.projects[i].repo,
                };
                let repo = tracker::repository(name)?;
                open_target(self.h, OsStr::new(&format!("https://github.com/{repo}")))?;
            }
            return Ok(());
        }
        if id == ASSETS && code != CBN_SELCHANGE as usize { return Ok(()); }
        if self.busy {
            self.say("Still working on the last task. Please wait for it to finish.");
            return Ok(());
        }
        match id {
            QUIT => { unsafe {DestroyWindow(self.h);} }
            CHECK => self.refresh(),
            CHANGE_FOLDER => {
                if let Some(dir) = pick_folder(self.h, "Choose where obtanium-desktop saves downloads") {
                    tracker::set_download_dir(&dir)?;
                    self.show_folder();
                    self.say("New downloads go to this folder. Files already downloaded stay where they are.");
                }
            }
            ADD => self.add(&string_from(self.item(INPUT)))?,
            SEARCH => self.search()?,
            // Enter in the box adds a repository path or URL and searches for anything else.
            ENTER if unsafe { GetFocus() } == self.item(INPUT) => {
                let input = string_from(self.item(INPUT));
                if tracker::repository(&input).is_ok() { self.add(&input)?; } else { self.search()?; }
            }
            TRACK => {
                if let (Some(i), Some((_, found))) = (self.selected(), &self.found) {
                    let name = found[i].full_name.clone();
                    self.add(&name)?;
                }
            }
            // Escape also leaves the results.
            BACK | ESCAPE if self.found.is_some() => {
                self.found = None;
                self.render(None);
                self.say("");
            }
            CLEAR_APP => {
                let Some(i) = self.selected().filter(|_| self.found.is_none()) else {return Ok(())};
                if self.projects[i].folder.is_some() && confirm(self.h,&format!("Forget the app folder for {}? Files in it are not touched.",self.projects[i].repo)) {
                    let mut updated = self.projects.clone();
                    updated[i].folder = None;
                    self.persist(updated, Some(i))?;
                    self.say("App folder cleared.");
                }
            }
            SET_APP => {
                let Some(i) = self.selected().filter(|_| self.found.is_none()) else {return Ok(())};
                let title = format!("Choose the folder {} is saved in", self.projects[i].repo);
                if let Some(dir) = pick_folder(self.h, &title) {
                    let dir = dir.to_str().ok_or("That folder name cannot be saved.")?.to_owned();
                    let mut updated = self.projects.clone();
                    updated[i].folder = Some(dir);
                    self.persist(updated, Some(i))?;
                    self.say("App folder saved. Install on a ZIP release now extracts into it.");
                }
            }
            LOCATE => {
                let Some(i) = self.selected().filter(|_| self.found.is_none()) else {return Ok(())};
                let repo = self.projects[i].repo.clone();
                if let Some(path) = pick_program(self.h) {
                    let path = path.to_str().ok_or("That file name cannot be saved.")?.to_owned();
                    self.work("Reading the program's version…", move || {
                        let found = detect::scan(std::slice::from_ref(&path))?;
                        Ok(Event::Located(repo, path, found))
                    });
                }
            }
            INSTALL | DOWNLOAD | REMOVE | MARK | ASSETS => {
                let Some(i) = self.selected() else {return Ok(())};
                let mut updated = self.projects.clone();
                let p = &mut updated[i];
                match id {
                    REMOVE => {
                        if confirm(self.h,&format!("Stop tracking {}? Downloaded files are kept.",p.repo)) {
                            updated.remove(i);
                            self.persist(updated,Some(i))?;
                            self.say("Project removed.");
                        }
                    }
                    MARK => {
                        if confirm(self.h,&format!("Record {} as the version you have installed for {}?",p.release.tag_name,p.repo)) {
                            p.installed=Some(p.release.tag_name.clone());
                            self.persist(updated,Some(i))?;
                            self.say("Marked as installed.");
                        }
                    }
                    ASSETS => {
                        let idx = unsafe {SendMessageW(self.item(ASSETS),CB_GETCURSEL,0,0)} as usize;
                        if let Some(a) = p.release.assets.get(idx) {
                            p.preferred_name=Some(a.name.clone()); p.preferred_tag=p.release.tag_name.clone();
                            self.persist(updated,Some(i))?;
                        }
                    }
                    INSTALL | DOWNLOAD => {
                        let idx=unsafe {SendMessageW(self.item(ASSETS),CB_GETCURSEL,0,0)} as usize;
                        let a=p.release.assets.get(idx).ok_or("Choose a Windows file first. Supported files are EXE, MSI and ZIP.")?.clone();
                        let repo=p.repo.clone();
                        let tag=p.release.tag_name.clone();
                        let run=id==INSTALL;
                        if run && !confirm(self.h,&format!("Open {} from {} ({})? It is downloaded first if you do not have it yet.",a.name,repo,tag)) {return Ok(());}
                        let files=detect::files(&self.projects);
                        let lower=a.name.to_ascii_lowercase();
                        let kind=if lower.ends_with(".zip") {Some(true)} else if lower.ends_with(".exe") {Some(false)} else {None};
                        if let (true,Some(zip),Some(folder))=(run,kind,p.folder.clone()) {
                            if !Path::new(&folder).is_dir() { return Err("The app folder no longer exists. Choose Set app folder to pick it again.".into()); }
                            let target=match &p.source {
                                Some(Source::File(f)) if Path::new(f).parent().is_some_and(|d| same_path(d,Path::new(&folder))) => PathBuf::from(f),
                                _ => Path::new(&folder).join(&a.name),
                            };
                            let question=if zip {
                                format!("Extract {} ({}) into {}?\n\nFiles with the same names are replaced. Other files in the folder stay. Close the app first if it is running.",a.name,tag,folder)
                            } else {
                                format!("Copy {} ({}) into {} as {}?\n\nThis is treated as a portable program, not an installer. An existing file of that name is replaced. Close the app first if it is running.",a.name,tag,folder,target.file_name().unwrap_or_default().to_string_lossy())
                            };
                            if !confirm(self.h,&question) {return Ok(());}
                            self.work("Downloading and updating the app folder…",move || {
                                let path=tracker::fetch(&repo,&tag,&a)?;
                                if zip { tracker::extract_zip(&path,Path::new(&folder))?; } else { tracker::replace_file(&path,&target)?; }
                                Ok(Event::Extracted(repo,tag,path,scan(&files)))
                            });
                            return Ok(());
                        }
                        self.work("Getting the file…",move || {
                            let path=tracker::fetch(&repo,&tag,&a)?;
                            if !run { return Ok(Event::File(path,None)); }
                            let before=scan(&files);
                            tracker::install(&path)?;
                            let after=scan(&files);
                            Ok(Event::File(path,Some(Opened{repo,tag,before,after})))
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, event: Event) -> Result<()> {
        let selected = self.selected().filter(|_| self.found.is_none());
        let mut updated = self.projects.clone();
        match event {
            Event::Found(query, found) => {
                self.say(if found.is_empty() { "No matches." } else { "Search complete. Only projects with published releases can be tracked." });
                let first = (!found.is_empty()).then_some(0);
                self.found = Some((query, found));
                self.render(first);
            }
            Event::Added(repo,prereleases,release,scanned) => {
                let tag=release.tag_name.clone();
                let name=(release.assets.len()==1).then(|| release.assets[0].name.clone());
                let count=release.assets.len();
                updated.push(Project{repo:repo.clone(),prereleases,release,installed:None,preferred_name:name,preferred_tag:tag,
                    source:None,detected:None,declined:Vec::new(),folder:None});
                let i=updated.len()-1;
                let candidate=scanned.ok().and_then(|s| detect::apply(&mut updated[i],&s));
                self.found=None;
                self.persist(updated,Some(i))?;
                caption(self.item(INPUT),"");
                self.say(if count==0 {"Added. Tracking release tags only, because this release has no EXE, MSI or ZIP file."} else {"Project added. Choose the Windows file to follow."});
                self.ask(candidate.map(|c| (repo,c)).into_iter().collect())?;
            }
            Event::Checked(results,scanned) => {
                let mut notices = Vec::new();
                let mut errors=Vec::new();
                for (repo,result) in results {
                    if let Some(p)=updated.iter_mut().find(|p| p.repo==repo) {
                        match result {
                            Ok(release) => {
                                if release.tag_name!=p.release.tag_name { notices.push(format!("{} {}",repo,release.tag_name)); }
                                p.release=release;
                            }
                            Err(e)=>errors.push(format!("{repo}: {e}"))
                        }
                    }
                }
                let mut candidates=Vec::new();
                match scanned {
                    Ok(s) => for p in &mut updated {
                        if let Some(c)=detect::apply(p,&s) { candidates.push((p.repo.clone(),c)); }
                    },
                    Err(e) => errors.push(format!("Installed versions could not be read: {e}"))
                }
                self.persist(updated,selected)?;
                if !notices.is_empty() {tray(self.h,NIM_MODIFY,Some(&notices.join(", ")));}
                self.say(&if !errors.is_empty() { format!("Some checks failed. {}", errors.join(" ")) }
                    else if notices.is_empty() {"Check complete. Everything is up to date.".into()}
                    else {format!("New releases: {}",notices.join(", "))});
                self.ask(candidates)?;
            }
            Event::Located(repo,path,scanned) => {
                if let Some(i)=updated.iter().position(|p| p.repo==repo) {
                    if scanned.files.iter().all(|f| f.version.is_empty()) {
                        return Err("That file has no version information. Use Mark as installed instead.".into());
                    }
                    updated[i].source=Some(Source::File(path));
                    detect::apply(&mut updated[i],&scanned);
                    self.persist(updated,Some(i))?;
                    self.say("The installed version is now read from that file.");
                }
            }
            Event::Extracted(repo,tag,path,scanned) => {
                let Some(i) = updated.iter().position(|p| p.repo==repo) else { return Ok(()) };
                updated[i].installed=Some(tag.clone());
                if let Ok(s)=scanned { detect::apply(&mut updated[i],&s); }
                self.persist(updated,selected)?;
                self.say(&format!("Updated {repo} to {tag} in the app folder. The download is saved at {}",path.display()));
            }
            Event::File(path,opened) => {
                self.say(&format!("Saved to {}",path.display()));
                let Some(Opened{repo,tag,before,after}) = opened else { return Ok(()) };
                let Some(i) = updated.iter().position(|p| p.repo==repo) else { return Ok(()) };
                let candidate = match (before,after) {
                    (Ok(before),Ok(after)) => detect::apply_install(&mut updated[i],&before,&after),
                    (_,Ok(after)) => detect::apply(&mut updated[i],&after),
                    _ => None,
                };
                self.persist(updated,selected)?;
                self.ask(candidate.map(|c| (repo.clone(),c)).into_iter().collect())?;
                let Some(p) = self.projects.iter().find(|p| p.repo==repo) else { return Ok(()) };
                if let Some(version) = p.detected.as_ref().filter(|v| detect::compare(v,&tag).is_some()) {
                    self.say(&format!("Installed version of {repo}: {version}"));
                    return Ok(());
                }
                // Installers can spawn child processes or return success on cancellation.
                // Let the user confirm the outcome before advancing the installed tag.
                if confirm(self.h,&format!("Did you finish installing or extracting {repo} {tag}? Choose Yes to record this version.")) {
                    let mut updated = self.projects.clone();
                    if let Some(p) = updated.iter_mut().find(|p| p.repo==repo) {
                        p.installed=Some(tag);
                        self.persist(updated,selected)?;
                        self.say("Recorded as installed.");
                    }
                }
            }
        }
        Ok(())
    }

    fn tick(&mut self) {
        if let Ok(result)=self.rx.try_recv() {
            self.busy=false;
            self.sync();
            if let Err(e)=result.and_then(|event|self.finish(event)) {self.say(&format!("Error: {e}"));}
        }
        if !self.busy && Instant::now()>=self.next {self.refresh();}
    }
}

pub fn run() -> Result<()> {
    let dir=tracker::home()?;
    tracker::prepare_data_dir(&dir)?;
    let lock=fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("session.lock"))?;
    lock.try_lock().map_err(|_|"obtanium-desktop is already running. Open it from the notification area.")?;
    let projects=tracker::load()?;
    tracker::migrate_startup_link()?;
    unsafe {
        // The folder chooser needs COM on this thread.
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        });
        let class=wide(concat!(env!("CARGO_PKG_NAME"), ".Window"));
        let instance=GetModuleHandleW(null());
        let mut wc: WNDCLASSW=std::mem::zeroed();
        wc.hInstance=instance;
        wc.lpszClassName=class.as_ptr();
        wc.lpfnWndProc=Some(wndproc);
        wc.hCursor=LoadCursorW(null_mut(),IDC_ARROW);
        wc.hIcon=LoadIconW(instance,APP_ICON_ID as *const u16);
        wc.hbrBackground=(COLOR_BTNFACE+1) as HBRUSH;
        if RegisterClassW(&wc)==0 {return Err(std::io::Error::last_os_error().into());}
        let dpi=GetDpiForSystem() as i32;
        let h=CreateWindowExW(WS_EX_CONTROLPARENT,class.as_ptr(),wide(APP).as_ptr(),WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,CW_USEDEFAULT,px(START_WIDTH,dpi),px(START_HEIGHT,dpi),null_mut(),null_mut(),instance,null());
        if h.is_null() {return Err(std::io::Error::last_os_error().into());}
        let mut win=Window::new(h,projects);
        if !std::env::args().any(|a| a=="--tray") || !win.tray_ready { ShowWindow(h,SW_SHOW); }
        SetTimer(h,1,250,None);
        let mut msg: MSG=std::mem::zeroed();
        while GetMessageW(&mut msg,null_mut(),0,0)>0 {
            if msg.message==ACTION {
                if let Err(e)=win.action(msg.wParam & 0xffff,msg.wParam>>16) {win.say(&format!("Error: {e}"));}
            }
            // Only take our own timer. Controls rely on theirs to repaint, for example after being enabled.
            else if msg.message==WM_TIMER && msg.hwnd==h && msg.wParam==1 {win.tick();}
            else if IsDialogMessageW(h,&msg)==0 {TranslateMessage(&msg);DispatchMessageW(&msg);}
        }
        tray(h,NIM_DELETE,None);
    }
    Ok(())
}
