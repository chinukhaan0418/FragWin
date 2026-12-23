#![windows_subsystem = "windows"]

use std::{cell::RefCell, path::PathBuf};
use windows::core::{s, w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Storage::StorageFile;
use windows::System::UserProfile::LockScreen;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY: u32 = WM_APP + 1;
const CHOOSE: usize = 1;
const STOP: usize = 2;
const TASKBAR: usize = 3;
const AUTOSTART: usize = 4;
const LOCK: usize = 5;
const EXIT: usize = 6;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

#[derive(Default)]
struct App {
    video: String,
    clear_taskbar: bool,
    screens: Vec<Screen>,
    monitors: Vec<RECT>,
    /// Exists while the taskbar should be clear; tap.dll watches for it.
    clear_event: Option<HANDLE>,
    /// The Explorer taskbar thread that already has tap.dll.
    hooked: u32,
}

/// One wallpaper window and player per monitor.
struct Screen {
    area: RECT,
    wall: HWND,
    /// None while the screen is covered, to free the video's memory.
    player: Option<IMFPMediaPlayer>,
}

thread_local!(static APP: RefCell<App> = RefCell::default());

fn config_path() -> PathBuf {
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("fragwin");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.txt")
}

fn save(app: &App) {
    let _ = std::fs::write(config_path(), format!("{}\n{}\n", app.video, app.clear_taskbar as u8));
}

fn load(app: &mut App) {
    let text = std::fs::read_to_string(config_path()).unwrap_or_default();
    let mut lines = text.lines();
    app.video = lines.next().unwrap_or("").to_string();
    app.clear_taskbar = lines.next() == Some("1");
    // Older versions could fade the taskbar; put it back to solid once.
    if lines.next() == Some("1") {
        unsafe { unfade_taskbar() };
        save(app);
    }
}

// ---------- wallpaper ----------

unsafe extern "system" fn find_worker(top: HWND, out: LPARAM) -> BOOL {
    if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
        if let Ok(worker) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
            *(out.0 as *mut HWND) = worker;
        }
    }
    true.into()
}

unsafe extern "system" fn wall_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

/// Creates a window that sits behind the desktop icons, covering one monitor.
unsafe fn create_wall(area: RECT) -> Option<HWND> {
    let progman = FindWindowW(w!("Progman"), None).ok()?;
    SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);

    // Windows 11 24H2+ keeps the icon view inside Progman; older builds use a WorkerW.
    let icons = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).ok();
    let parent = if icons.is_some() {
        progman
    } else {
        let mut worker = HWND::default();
        let _ = EnumWindows(Some(find_worker), LPARAM(&mut worker as *mut _ as isize));
        if worker.is_invalid() { return None; }
        worker
    };

    let mut origin = [POINT { x: area.left, y: area.top }];
    MapWindowPoints(None, Some(parent), &mut origin);
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_NOACTIVATE, w!("fragwinWall"), w!(""),
        WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
        origin[0].x, origin[0].y, area.right - area.left, area.bottom - area.top,
        Some(parent), None, None, None,
    ).ok()?;
    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
    if let Some(icons) = icons {
        let _ = SetWindowPos(hwnd, Some(icons), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    Some(hwnd)
}

unsafe extern "system" fn add_monitor(_: HMONITOR, _: HDC, rect: *mut RECT, out: LPARAM) -> BOOL {
    (*(out.0 as *mut Vec<RECT>)).push(*rect);
    true.into()
}

unsafe fn monitors() -> Vec<RECT> {
    let mut list: Vec<RECT> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(add_monitor), LPARAM(&mut list as *mut _ as isize));
    list
}

unsafe fn close_screens(app: &mut App) {
    for screen in app.screens.drain(..) {
        if let Some(player) = screen.player { let _ = player.Shutdown(); }
        let _ = DestroyWindow(screen.wall);
    }
}

unsafe fn stop_video(app: &mut App) {
    close_screens(app);
    // Repaint the normal wallpaper.
    let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, None, SPIF_SENDCHANGE);
}

unsafe fn start_video(app: &mut App) {
    close_screens(app);
    app.monitors = monitors();
    if app.video.is_empty() || !PathBuf::from(&app.video).exists() { return; }
    let url = HSTRING::from(app.video.as_str());
    for area in app.monitors.clone() {
        let Some(wall) = create_wall(area) else { continue };
        match make_player(&url, wall) {
            Some(player) => app.screens.push(Screen { area, wall, player: Some(player) }),
            None => { let _ = DestroyWindow(wall); }
        }
    }
}

unsafe fn make_player(url: &HSTRING, wall: HWND) -> Option<IMFPMediaPlayer> {
    let mut player = None;
    MFPCreateMediaPlayer(url, true, MFP_OPTION_NONE, None, Some(wall), Some(&mut player)).ok()?;
    let player = player?;
    let _ = player.SetMute(true);
    Some(player)
}

/// The monitor that another program covers completely, so its video can pause.
unsafe fn covered_monitor() -> Option<RECT> {
    let fg = GetForegroundWindow();
    let mut class = [0u16; 32];
    let n = GetClassNameW(fg, &mut class) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    if fg.is_invalid() || class == "Progman" || class == "WorkerW" { return None; }
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() { return None; }
    let area = info.rcMonitor;
    let mut r = RECT::default();
    let full = GetWindowRect(fg, &mut r).is_ok()
        && r.left <= area.left && r.top <= area.top && r.right >= area.right && r.bottom >= area.bottom;
    (IsZoomed(fg).as_bool() || full).then_some(area)
}

unsafe fn tick_video(app: &mut App) {
    if app.video.is_empty() { return; }
    // Monitors changed or Explorer restarted: rebuild the windows.
    if app.monitors != monitors()
        || app.screens.iter().any(|s| !IsWindow(Some(s.wall)).as_bool())
        || app.screens.is_empty()
    {
        start_video(app);
        return;
    }
    let covered = covered_monitor();
    for screen in &mut app.screens {
        if covered == Some(screen.area) {
            // Covered: unload the video completely.
            if let Some(player) = screen.player.take() {
                let _ = player.Shutdown();
                let _ = ShowWindow(screen.wall, SW_HIDE);
            }
        } else if let Some(player) = &screen.player {
            // Fill the whole screen: no black bars around the video.
            let _ = player.SetAspectRatioMode(MFVideoARMode_None.0 as u32);
            if player.GetState() == Ok(MFP_MEDIAPLAYER_STATE_STOPPED) {
                let _ = player.Play(); // loop
            }
        } else {
            let _ = ShowWindow(screen.wall, SW_SHOWNA);
            screen.player = make_player(&HSTRING::from(app.video.as_str()), screen.wall);
        }
    }
}

// ---------- taskbar ----------

#[repr(C)]
struct AccentPolicy { state: u32, flags: u32, color: u32, animation: u32 }
#[repr(C)]
struct CompositionData { attribute: u32, data: *mut AccentPolicy, size: usize }

unsafe fn set_taskbar(clear: bool) {
    let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
    let Some(address) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return };
    type SetAttribute = unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;
    let call: SetAttribute = std::mem::transmute(address);
    let mut accent = AccentPolicy { state: if clear { 2 } else { 0 }, flags: 2, color: 0, animation: 0 };
    let mut data = CompositionData { attribute: 19, data: &mut accent, size: size_of::<AccentPolicy>() };
    if let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) { let _ = call(bar, &mut data); }
    let mut previous = None;
    while let Ok(bar) = FindWindowExW(None, previous, w!("Shell_SecondaryTrayWnd"), None) {
        let _ = call(bar, &mut data);
        previous = Some(bar);
    }
}

/// Built from tap.cpp before `cargo build`.
const TAP: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tap.dll"));

/// Loads tap.dll into Explorer, which is what Windows 11 needs.
unsafe fn inject(thread: u32, bar: HWND) -> Option<()> {
    let path = config_path().with_file_name(format!("tap-{}.dll", TAP.len()));
    if !path.exists() { std::fs::write(&path, TAP).ok()?; }
    let module = LoadLibraryW(&HSTRING::from(path.as_os_str())).ok()?;
    let proc = GetProcAddress(module, s!("FragHook"))?;
    type Hook = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;
    let proc: Hook = std::mem::transmute(proc);
    let hook = SetWindowsHookExW(WH_CALLWNDPROC, Some(proc), Some(module.into()), thread).ok()?;
    SendMessageTimeoutW(bar, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, None);
    let _ = UnhookWindowsHookEx(hook);
    Some(())
}

unsafe fn update_taskbar(app: &mut App) {
    set_taskbar(app.clear_taskbar);
    if !app.clear_taskbar {
        if let Some(event) = app.clear_event.take() { let _ = CloseHandle(event); }
        return;
    }
    if app.clear_event.is_none() {
        app.clear_event = CreateEventW(None, true, false, w!("fragwin-clear")).ok();
    }
    if let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) {
        let thread = GetWindowThreadProcessId(bar, None);
        if thread != app.hooked && inject(thread, bar).is_some() { app.hooked = thread; }
    }
}

/// Undoes the old fade, so the taskbar icons are fully solid again.
unsafe fn unfade_taskbar() {
    let restore = |bar: HWND| {
        let style = GetWindowLongPtrW(bar, GWL_EXSTYLE);
        let _ = SetLayeredWindowAttributes(bar, COLORREF(0), 255, LWA_ALPHA);
        SetWindowLongPtrW(bar, GWL_EXSTYLE, style & !(WS_EX_LAYERED.0 as isize));
    };
    if let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) { restore(bar); }
    let mut previous = None;
    while let Ok(bar) = FindWindowExW(None, previous, w!("Shell_SecondaryTrayWnd"), None) {
        restore(bar);
        previous = Some(bar);
    }
}

// ---------- settings ----------

unsafe fn autostart_on() -> bool {
    RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("fragwin"), RRF_RT_REG_SZ, None, None, None).is_ok()
}

unsafe fn toggle_autostart() {
    if autostart_on() {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("fragwin"));
    } else if let Ok(exe) = std::env::current_exe() {
        let value: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("fragwin"), REG_SZ.0,
            Some(value.as_ptr().cast()), (value.len() * 2) as u32);
    }
}

unsafe fn pick_file(owner: HWND, filter: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: filter,
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !GetOpenFileNameW(&mut dialog).as_bool() { return None; }
    let end = buffer.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&buffer[..end]))
}

fn set_lock_screen(path: &str) -> windows::core::Result<()> {
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.get()?;
    LockScreen::SetImageFileAsync(&file)?.get()
}

// ---------- tray ----------

unsafe fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd, uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
        ..Default::default()
    };
    for (d, c) in data.szTip.iter_mut().zip("fragwin".encode_utf16()) { *d = c; }
    data
}

unsafe fn show_menu(hwnd: HWND) {
    // Copy state first: the menu runs its own message loop.
    let clear = APP.with_borrow(|a| a.clear_taskbar);
    let Ok(menu) = CreatePopupMenu() else { return };
    let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
    let _ = AppendMenuW(menu, MF_STRING, CHOOSE, w!("Choose video wallpaper..."));
    let _ = AppendMenuW(menu, MF_STRING, STOP, w!("Stop video wallpaper"));
    let _ = AppendMenuW(menu, MF_STRING, LOCK, w!("Set lock screen picture..."));
    let _ = AppendMenuW(menu, MF_STRING | check(clear), TASKBAR, w!("Transparent taskbar"));
    let _ = AppendMenuW(menu, MF_STRING | check(autostart_on()), AUTOSTART, w!("Start with Windows"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, EXIT, w!("Exit"));
    let mut point = POINT::default();
    let _ = GetCursorPos(&mut point);
    let _ = SetForegroundWindow(hwnd);
    let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, hwnd, None).0 as usize;
    let _ = DestroyMenu(menu);

    match choice {
        CHOOSE => {
            if let Some(path) = pick_file(hwnd, w!("Videos\0*.mp4;*.wmv;*.mov;*.avi\0\0")) {
                APP.with(|a| if let Ok(mut a) = a.try_borrow_mut() {
                    a.video = path;
                    save(&a);
                    start_video(&mut a);
                });
            }
        }
        STOP => APP.with_borrow_mut(|a| { a.video.clear(); save(a); stop_video(a); }),
        LOCK => {
            if let Some(path) = pick_file(hwnd, w!("Pictures\0*.jpg;*.jpeg;*.png;*.bmp\0\0")) {
                if set_lock_screen(&path).is_err() {
                    MessageBoxW(Some(hwnd), w!("Windows refused to change the lock screen picture."), w!("fragwin"), MB_ICONWARNING);
                }
            }
        }
        TASKBAR => APP.with_borrow_mut(|a| {
            a.clear_taskbar = !a.clear_taskbar;
            save(a);
            update_taskbar(a);
        }),
        AUTOSTART => toggle_autostart(),
        EXIT => { let _ = DestroyWindow(hwnd); }
        _ => {}
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        TRAY => {
            let event = lp.0 as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP { show_menu(hwnd); }
        }
        WM_TIMER => APP.with(|a| {
            if let Ok(mut a) = a.try_borrow_mut() {
                if a.clear_taskbar { update_taskbar(&mut a); }
                tick_video(&mut a);
                let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data(hwnd))
                    .as_bool() || Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd)).as_bool();
            }
        }),
        WM_DESTROY => {
            APP.with_borrow_mut(|a| {
                if a.clear_taskbar { set_taskbar(false); }
                stop_video(a);
            });
            let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hwnd));
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

fn main() -> windows::core::Result<()> {
    unsafe {
        let _mutex = CreateMutexW(None, false, w!("fragwin-single-instance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS { return Ok(()); }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        for (name, proc) in [
            (w!("fragwinMain"), main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            (w!("fragwinWall"), wall_proc),
        ] {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: name,
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                ..Default::default()
            });
        }
        let hwnd = CreateWindowExW(Default::default(), w!("fragwinMain"), w!("fragwin"), WS_OVERLAPPED,
            0, 0, 0, 0, None, None, Some(instance), None)?;
        let _ = Shell_NotifyIconW(NIM_ADD, &tray_data(hwnd));
        APP.with_borrow_mut(|a| {
            load(a);
            if a.clear_taskbar { update_taskbar(a); }
            start_video(a);
        });
        SetTimer(Some(hwnd), 1, 300, None);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}
