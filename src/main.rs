// LiveWall - lightweight Windows live wallpaper + transparent taskbar.
// shortcut: single monitor virtual-screen stretch only, no per-monitor DPI handling.
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, ReleaseDC, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OPENFILENAMEW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST};
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAYICON: u32 = WM_APP + 1;
const FRAME_TIMER_ID: usize = 1;
const WATCHDOG_TIMER_ID: usize = 2;
const WATCHDOG_MS: u32 = 1500;
const ID_CHOOSE: u32 = 1001;
const ID_STARTUP: u32 = 1002;
const ID_EXIT: u32 = 1003;

struct Frame {
    bgra: Vec<u8>,
    width: i32,
    height: i32,
    delay_ms: u32,
}

struct AppState {
    frames: Vec<Frame>,
    current: usize,
    elapsed_in_frame: Duration,
    last_tick: Instant,
    win_w: i32,
    win_h: i32,
    // The wallpaper surface window, parented into Explorer's WorkerW. Some
    // apps (display-settings changes, fullscreen games, sleep/wake) make
    // Explorer tear down and rebuild WorkerW, which silently destroys this
    // child window. The watchdog timer below notices and recreates it so
    // the wallpaper (and the tray icon, which lives on a separate, stable
    // controller window) keeps running instead of the whole app quitting.
    surface_hwnd: HWND,
    quitting: bool,
}

thread_local! {
    static STATE: RefCell<Option<AppState>> = RefCell::new(None);
}

fn config_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(appdata).join("livewall.cfg")
}

fn save_last_path(p: &str) {
    let _ = fs::write(config_path(), p);
}

fn load_last_path() -> Option<String> {
    fs::read_to_string(config_path()).ok().map(|s| s.trim().to_string())
}

/// Decode an image/gif file into BGRA frames. Falls back to a generated
/// gradient when `path` is None or decoding fails, so the app always has
/// something to show with zero bundled assets.
fn load_frames(path: Option<&str>) -> Vec<Frame> {
    if let Some(p) = path {
        if let Ok(bytes) = fs::read(p) {
            if p.to_lowercase().ends_with(".gif") {
                if let Ok(decoder) = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&bytes)) {
                    use image::AnimationDecoder;
                    if let Ok(frames) = decoder.into_frames().collect_frames() {
                        let mut out = Vec::new();
                        for f in frames {
                            let delay: Duration = f.delay().into();
                            let buf = f.into_buffer();
                            let (w, h) = (buf.width() as i32, buf.height() as i32);
                            let mut bgra = buf.into_raw();
                            rgba_to_bgra(&mut bgra);
                            out.push(Frame {
                                bgra,
                                width: w,
                                height: h,
                                delay_ms: delay.as_millis().max(20) as u32,
                            });
                        }
                        if !out.is_empty() {
                            return out;
                        }
                    }
                }
            } else if let Ok(img) = image::open(p) {
                let buf = img.to_rgba8();
                let (w, h) = (buf.width() as i32, buf.height() as i32);
                let mut bgra = buf.into_raw();
                rgba_to_bgra(&mut bgra);
                return vec![Frame { bgra, width: w, height: h, delay_ms: 1_000_000 }];
            }
        }
    }
    gradient_fallback()
}

fn rgba_to_bgra(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

fn gradient_fallback() -> Vec<Frame> {
    let (w, h) = (64i32, 64i32);
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            bgra[i] = (x * 255 / w) as u8; // B
            bgra[i + 1] = (y * 255 / h) as u8; // G
            bgra[i + 2] = 40; // R
            bgra[i + 3] = 255;
        }
    }
    vec![Frame { bgra, width: w, height: h, delay_ms: 1_000_000 }]
}

fn pick_file(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 512];
    let filter: Vec<u16> = "Images & GIFs\0*.gif;*.png;*.jpg;*.jpeg;*.bmp\0All Files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut ofn = OPENFILENAMEW::default();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = hwnd;
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrFile = PWSTR(buf.as_mut_ptr());
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST;
    unsafe {
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
            return Some(String::from_utf16_lossy(&buf[..end]));
        }
    }
    None
}

fn startup_enabled() -> bool {
    std::process::Command::new("schtasks")
        .args(["/query", "/tn", "LiveWallpaper"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn set_startup(enable: bool) {
    if enable {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new("schtasks")
                .args([
                    "/create",
                    "/tn",
                    "LiveWallpaper",
                    "/tr",
                    &format!("\"{}\" --run", exe.display()),
                    "/sc",
                    "onlogon",
                    "/f",
                ])
                .output();
        }
    } else {
        let _ = std::process::Command::new("schtasks")
            .args(["/delete", "/tn", "LiveWallpaper", "/f"])
            .output();
    }
}

/// Undocumented SetWindowCompositionAttribute call to make the taskbar
/// transparent. shortcut: private Windows API, may stop working on a future
/// Windows update.
fn make_taskbar_transparent() {
    unsafe {
        let Ok(tray) = (|| -> windows::core::Result<HWND> { FindWindowW(w!("Shell_TrayWnd"), None) })() else {
            return;
        };
        if tray.0 == 0 {
            return;
        }
        let Ok(hmod) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(
            hmod,
            windows::core::s!("SetWindowCompositionAttribute"),
        ) else {
            return;
        };
        #[repr(C)]
        struct AccentPolicy {
            accent_state: u32,
            accent_flags: u32,
            gradient_color: u32,
            animation_id: u32,
        }
        #[repr(C)]
        struct WinCompAttrData {
            attrib: u32,
            data: *mut c_void,
            size_in_bytes: usize,
        }
        const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;
        const WCA_ACCENT_POLICY: u32 = 19;
        let mut policy = AccentPolicy {
            accent_state: ACCENT_ENABLE_TRANSPARENTGRADIENT,
            accent_flags: 0,
            gradient_color: 0,
            animation_id: 0,
        };
        let mut data = WinCompAttrData {
            attrib: WCA_ACCENT_POLICY,
            data: &mut policy as *mut _ as *mut c_void,
            size_in_bytes: std::mem::size_of::<AccentPolicy>(),
        };
        type SetWindowCompositionAttributeFn =
            unsafe extern "system" fn(HWND, *mut WinCompAttrData) -> i32;
        let func: SetWindowCompositionAttributeFn = std::mem::transmute(proc);
        func(tray, &mut data);
    }
}

/// Classic WorkerW trick: ask Progman to spawn a WorkerW behind the desktop
/// icons, then return it (or Progman itself as a fallback) as the parent for
/// our wallpaper window.
unsafe fn find_wallpaper_parent() -> HWND {
    let progman = FindWindowW(w!("Progman"), None).unwrap_or(HWND(0));
    if progman.0 == 0 {
        return HWND(0);
    }
    let mut result: usize = 0;
    SendMessageTimeoutW(
        progman,
        0x052C,
        WPARAM(0),
        LPARAM(0),
        SMTO_NORMAL,
        1000,
        Some(&mut result as *mut usize),
    );

    struct EnumCtx {
        found: HWND,
    }
    extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
        unsafe {
            let ctx = &mut *(lparam.0 as *mut EnumCtx);
            let shell_view = FindWindowExW(hwnd, HWND(0), w!("SHELLDLL_DefView"), None);
            if shell_view.unwrap_or(HWND(0)).0 != 0 {
                let worker = FindWindowExW(HWND(0), hwnd, w!("WorkerW"), None);
                if let Ok(w) = worker {
                    if w.0 != 0 {
                        ctx.found = w;
                        return windows::Win32::Foundation::BOOL(0); // stop enumerating
                    }
                }
            }
            windows::Win32::Foundation::BOOL(1)
        }
    }
    let mut ctx = EnumCtx { found: HWND(0) };
    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut EnumCtx as isize));
    if ctx.found.0 != 0 {
        ctx.found
    } else {
        progman
    }
}

unsafe fn draw_current_frame(hwnd: HWND) {
    STATE.with(|s| {
        let borrow = s.borrow();
        let Some(state) = borrow.as_ref() else { return };
        let frame = &state.frames[state.current];
        let hdc = GetDC(hwnd);
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: frame.width,
            biHeight: -frame.height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        StretchDIBits(
            hdc,
            0,
            0,
            state.win_w,
            state.win_h,
            0,
            0,
            frame.width,
            frame.height,
            Some(frame.bgra.as_ptr() as *const c_void),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        ReleaseDC(hwnd, hdc);
    });
}

/// (Re)creates the wallpaper surface window parented into the current
/// WorkerW/Progman and stores its handle in AppState. Safe to call again
/// after Explorer has destroyed the previous one.
unsafe fn create_surface_window(hinstance: windows::Win32::Foundation::HMODULE) -> HWND {
    let class_name = w!("LiveWallSurface");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(surface_wndproc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassW(&wc); // no-op (ERROR_CLASS_ALREADY_EXISTS) after the first call

    let parent = find_wallpaper_parent();
    let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    let style = if parent.0 != 0 { WS_CHILD | WS_VISIBLE } else { WS_POPUP | WS_VISIBLE };
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class_name,
        w!("LiveWall"),
        style,
        x,
        y,
        w,
        h,
        parent,
        None,
        hinstance,
        None,
    );
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            state.surface_hwnd = hwnd;
            state.win_w = w;
            state.win_h = h;
        }
    });
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    let _ = UpdateWindow(hwnd);
    hwnd
}

/// Wndproc for the wallpaper surface only: paints and otherwise does
/// nothing. It must NOT quit the app or free AppState on WM_DESTROY,
/// because Explorer destroys it whenever WorkerW gets rebuilt; the
/// controller's watchdog notices and recreates it.
extern "system" fn surface_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                draw_current_frame(hwnd);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Wndproc for the hidden controller window: owns the tray icon and both
/// timers. This window is never parented into Explorer, so it survives
/// WorkerW churn and keeps the tray icon and watchdog running.
extern "system" fn ctrl_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER => {
                let id = wparam.0;
                if id == FRAME_TIMER_ID {
                    let mut surface = HWND(0);
                    STATE.with(|s| {
                        if let Some(state) = s.borrow_mut().as_mut() {
                            if state.frames.len() > 1 {
                                let now = Instant::now();
                                state.elapsed_in_frame += now.duration_since(state.last_tick);
                                state.last_tick = now;
                                let delay = Duration::from_millis(state.frames[state.current].delay_ms as u64);
                                if state.elapsed_in_frame >= delay {
                                    state.elapsed_in_frame = Duration::ZERO;
                                    state.current = (state.current + 1) % state.frames.len();
                                    surface = state.surface_hwnd;
                                }
                            }
                        }
                    });
                    if surface.0 != 0 {
                        InvalidateRect(surface, None, false);
                    }
                } else if id == WATCHDOG_TIMER_ID {
                    let current = STATE.with(|s| s.borrow().as_ref().map(|st| st.surface_hwnd).unwrap_or(HWND(0)));
                    let alive = current.0 != 0 && IsWindow(current).as_bool();
                    if !alive {
                        let hinstance = GetModuleHandleW(None).unwrap();
                        create_surface_window(hinstance.into());
                    }
                }
                LRESULT(0)
            }
            WM_TRAYICON => {
                let event = lparam.0 as u32;
                if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                    let menu = CreatePopupMenu().unwrap_or(HMENU(0));
                    let _ = AppendMenuW(menu, MF_STRING, ID_CHOOSE as usize, w!("Choose image/GIF..."));
                    let label = if startup_enabled() {
                        w!("Disable start with Windows")
                    } else {
                        w!("Enable start with Windows")
                    };
                    let _ = AppendMenuW(menu, MF_STRING, ID_STARTUP as usize, label);
                    let _ = AppendMenuW(menu, MF_STRING, ID_EXIT as usize, w!("Exit"));
                    let mut pt = windows::Win32::Foundation::POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = SetForegroundWindow(hwnd);
                    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
                    let _ = DestroyMenu(menu);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xffff) as u32;
                if id == ID_CHOOSE {
                    if let Some(path) = pick_file(hwnd) {
                        let surface = STATE.with(|s| {
                            let mut borrow = s.borrow_mut();
                            let state = borrow.as_mut().unwrap();
                            state.frames = load_frames(Some(&path));
                            state.current = 0;
                            state.elapsed_in_frame = Duration::ZERO;
                            state.surface_hwnd
                        });
                        save_last_path(&path);
                        if surface.0 != 0 {
                            InvalidateRect(surface, None, false);
                        }
                    }
                } else if id == ID_STARTUP {
                    set_startup(!startup_enabled());
                } else if id == ID_EXIT {
                    STATE.with(|s| {
                        if let Some(state) = s.borrow_mut().as_mut() {
                            state.quitting = true;
                        }
                    });
                    DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let mut nid = NOTIFYICONDATAW::default();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = hwnd;
                nid.uID = 1;
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                let surface = STATE.with(|s| s.borrow_mut().take().map(|st| st.surface_hwnd).unwrap_or(HWND(0)));
                if surface.0 != 0 && IsWindow(surface).as_bool() {
                    DestroyWindow(surface);
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--install") {
        set_startup(true);
        return;
    }
    if args.iter().any(|a| a == "--uninstall") {
        set_startup(false);
        return;
    }

    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap();

        make_taskbar_transparent();

        let file_arg = args.get(1).cloned().or_else(load_last_path);
        let frames = load_frames(file_arg.as_deref());
        STATE.with(|s| {
            *s.borrow_mut() = Some(AppState {
                frames,
                current: 0,
                elapsed_in_frame: Duration::ZERO,
                last_tick: Instant::now(),
                win_w: 0,
                win_h: 0,
                surface_hwnd: HWND(0),
                quitting: false,
            });
        });

        create_surface_window(hinstance.into());

        // Hidden controller window: owns the tray icon + timers, outlives
        // the wallpaper surface across WorkerW rebuilds.
        let ctrl_class = w!("LiveWallCtrl");
        let ctrl_wc = WNDCLASSW {
            lpfnWndProc: Some(ctrl_wndproc),
            hInstance: hinstance.into(),
            lpszClassName: ctrl_class,
            ..Default::default()
        };
        RegisterClassW(&ctrl_wc);
        let ctrl_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            ctrl_class,
            w!("LiveWallCtrl"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        );

        SetTimer(ctrl_hwnd, FRAME_TIMER_ID, 33, None);
        SetTimer(ctrl_hwnd, WATCHDOG_TIMER_ID, WATCHDOG_MS, None);

        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = ctrl_hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let tip: Vec<u16> = "LiveWall\0".encode_utf16().collect();
        for (i, c) in tip.iter().enumerate().take(nid.szTip.len()) {
            nid.szTip[i] = *c;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
