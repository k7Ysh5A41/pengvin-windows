//! Native Win32 `HWND` windowing, `WM_INPUT` Raw Input mouse/keyboard, borderless fullscreen,
//! and DisplayConfig HDR luminance queries for Windows x86-64.

#![allow(non_snake_case, dead_code)]

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};

use pengvin_probe::Mutex;

use crate::wayland::Luminance;
use crate::x11::Pointer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    Win32 {
        hwnd: *mut c_void,
        hinstance: *mut c_void,
    },
}

// SAFETY: HWND and HINSTANCE are process-wide OS window handles.
unsafe impl Send for NativeWindow {}
unsafe impl Sync for NativeWindow {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MONITORINFO {
    pub cbSize: u32,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WNDCLASSEXW {
    cbSize: u32,
    style: u32,
    lpfnWndProc: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: *mut c_void,
    hIcon: *mut c_void,
    hCursor: *mut c_void,
    hbrBackground: *mut c_void,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
    hIconSm: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MSG {
    hwnd: *mut c_void,
    message: u32,
    wParam: usize,
    lParam: isize,
    time: u32,
    pt: POINT,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RAWINPUTDEVICE {
    usUsagePage: u16,
    usUsage: u16,
    dwFlags: u32,
    hwndTarget: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RAWINPUTHEADER {
    dwType: u32,
    dwSize: u32,
    hDevice: *mut c_void,
    wParam: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RAWMOUSE {
    usFlags: u16,
    _pad: u16,
    ulButtons: u32,
    ulRawButtons: u32,
    lLastX: i32,
    lLastY: i32,
    ulExtraInformation: u32,
}

const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_ACTIVATE: u32 = 0x0006;
const WM_CLOSE: u32 = 0x0010;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WM_XBUTTONUP: u32 = 0x020C;

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const GWL_STYLE: i32 = -16;
const SWP_FRAMECHANGED: u32 = 0x0020;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOOWNERZORDER: u32 = 0x0200;
const SW_SHOW: i32 = 5;
const PM_REMOVE: u32 = 0x0001;
const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEMOUSE: u32 = 0;
const MOUSE_MOVE_ABSOLUTE: u16 = 0x01;

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;
    fn CreateWindowExA(
        ex_style: u32, class: *const u8, name: *const u8, style: u32,
        x: i32, y: i32, width: i32, height: i32,
        parent: usize, menu: usize, instance: usize, param: *mut c_void,
    ) -> usize;
    fn CreateWindowExW(
        dwExStyle: u32,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: u32,
        X: i32,
        Y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: *mut c_void,
        hMenu: *mut c_void,
        hInstance: *mut c_void,
        lpParam: *mut c_void,
    ) -> *mut c_void;
    fn DestroyWindow(hWnd: *mut c_void) -> i32;
    fn DefWindowProcW(hWnd: *mut c_void, Msg: u32, wParam: usize, lParam: isize) -> isize;
    fn ShowWindow(hWnd: *mut c_void, nCmdShow: i32) -> i32;
    fn PeekMessageW(lpMsg: *mut MSG, hWnd: *mut c_void, wMsgFilterMin: u32, wMsgFilterMax: u32, wRemoveMsg: u32) -> i32;
    fn TranslateMessage(lpMsg: *const MSG) -> i32;
    fn DispatchMessageW(lpMsg: *const MSG) -> isize;
    fn GetClientRect(hWnd: *mut c_void, lpRect: *mut RECT) -> i32;
    fn GetWindowRect(hWnd: *mut c_void, lpRect: *mut RECT) -> i32;
    fn ClientToScreen(hWnd: *mut c_void, lpPoint: *mut POINT) -> i32;
    fn GetSystemMetrics(nIndex: i32) -> i32;
    fn GetWindowLongPtrW(hWnd: *mut c_void, nIndex: i32) -> isize;
    fn SetWindowLongPtrW(hWnd: *mut c_void, nIndex: i32, dwNewLong: isize) -> isize;
    fn SetWindowPos(hWnd: *mut c_void, hWndInsertAfter: *mut c_void, X: i32, Y: i32, cx: i32, cy: i32, uFlags: u32) -> i32;
    fn MonitorFromWindow(hWnd: *mut c_void, dwFlags: u32) -> *mut c_void;
    fn GetMonitorInfoW(hMonitor: *mut c_void, lpmi: *mut MONITORINFO) -> i32;
    fn RegisterRawInputDevices(pRawInputDevices: *const RAWINPUTDEVICE, uiNumDevices: u32, cbSize: u32) -> i32;
    fn GetRawInputData(hRawInput: isize, uiCommand: u32, pData: *mut c_void, pcbSize: *mut u32, cbSizeHeader: u32) -> u32;
    fn GetCursorPos(lpPoint: *mut POINT) -> i32;
    fn ScreenToClient(hWnd: *mut c_void, lpPoint: *mut POINT) -> i32;
    fn SetCursorPos(X: i32, Y: i32) -> i32;
    fn ShowCursor(bShow: i32) -> i32;
    fn ClipCursor(lpRect: *const RECT) -> i32;
    fn GetAsyncKeyState(vKey: i32) -> i16;
    fn GetForegroundWindow() -> *mut c_void;
    fn PostQuitMessage(nExitCode: i32);
}

static HWND: AtomicUsize = AtomicUsize::new(0);
static HINST: AtomicUsize = AtomicUsize::new(0);
static FOCUSED: AtomicBool = AtomicBool::new(false);
static FULLSCREEN: Mutex<Option<bool>> = Mutex::new(None);
// Publish the two dimensions together so a resize cannot mix two WM_SIZE messages.
static CLIENT_SIZE: AtomicU64 = AtomicU64::new((1920 << 32) | 1080);

fn remember_client_size(w: u32, h: u32) {
    if w != 0 && h != 0 {
        CLIENT_SIZE.store((u64::from(w) << 32) | u64::from(h), Ordering::Release);
    }
}
static KEYS: std::sync::LazyLock<Mutex<HashSet<u8>>> = std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));
static DELTA_X: AtomicI32 = AtomicI32::new(0);
static DELTA_Y: AtomicI32 = AtomicI32::new(0);
static WHEEL: AtomicI32 = AtomicI32::new(0);
static MOUSE_BTNS: AtomicUsize = AtomicUsize::new(0);
static SAVED_RECT: Mutex<Option<RECT>> = Mutex::new(None);
static SAVED_STYLE: AtomicUsize = AtomicUsize::new(0);
static POINTER_LOCKED: AtomicBool = AtomicBool::new(false);
static LAYERED_GENERATION: AtomicU64 = AtomicU64::new(1);

unsafe extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_ACTIVATE => {
            FOCUSED.store((wparam & 0xFFFF) != 0, Ordering::Release);
            0
        }
        WM_SIZE => {
            remember_client_size(lparam as u32 & 0xffff, (lparam as u32) >> 16);
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = (wparam & 0xFF) as u8;
            KEYS.lock().unwrap_or_else(|e| e.into_inner()).insert(vk);
            0
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = (wparam & 0xFF) as u8;
            KEYS.lock().unwrap_or_else(|e| e.into_inner()).remove(&vk);
            0
        }
        WM_LBUTTONDOWN => { MOUSE_BTNS.fetch_or(1, Ordering::Relaxed); 0 }
        WM_LBUTTONUP => { MOUSE_BTNS.fetch_and(!1, Ordering::Relaxed); 0 }
        WM_MBUTTONDOWN => { MOUSE_BTNS.fetch_or(2, Ordering::Relaxed); 0 }
        WM_MBUTTONUP => { MOUSE_BTNS.fetch_and(!2, Ordering::Relaxed); 0 }
        WM_RBUTTONDOWN => { MOUSE_BTNS.fetch_or(4, Ordering::Relaxed); 0 }
        WM_RBUTTONUP => { MOUSE_BTNS.fetch_and(!4, Ordering::Relaxed); 0 }
        WM_XBUTTONDOWN => {
            let btn = ((wparam >> 16) & 0xFFFF) as u16;
            if btn == 1 { MOUSE_BTNS.fetch_or(8, Ordering::Relaxed); }
            if btn == 2 { MOUSE_BTNS.fetch_or(16, Ordering::Relaxed); }
            1
        }
        WM_XBUTTONUP => {
            let btn = ((wparam >> 16) & 0xFFFF) as u16;
            if btn == 1 { MOUSE_BTNS.fetch_and(!8, Ordering::Relaxed); }
            if btn == 2 { MOUSE_BTNS.fetch_and(!16, Ordering::Relaxed); }
            1
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32 / 120;
            WHEEL.fetch_add(delta, Ordering::Relaxed);
            0
        }
        WM_INPUT => {
            // Native high-frequency Raw Input mouse deltas (zero cursor-warp latency).
            let mut buf = [0u8; 64];
            let mut size = buf.len() as u32;
            let got = unsafe {
                GetRawInputData(
                    lparam,
                    RID_INPUT,
                    buf.as_mut_ptr().cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if got != u32::MAX && got as usize >= size_of::<RAWINPUTHEADER>() + size_of::<RAWMOUSE>() {
                let hdr = unsafe { buf.as_ptr().cast::<RAWINPUTHEADER>().read_unaligned() };
                if hdr.dwType == RIM_TYPEMOUSE {
                    let mouse = unsafe {
                        buf.as_ptr()
                            .add(size_of::<RAWINPUTHEADER>())
                            .cast::<RAWMOUSE>()
                            .read_unaligned()
                    };
                    if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE) == 0 {
                        DELTA_X.fetch_add(mouse.lLastX, Ordering::Relaxed);
                        DELTA_Y.fetch_add(mouse.lLastY, Ordering::Relaxed);
                    }
                }
            }
            0
        }
        WM_MOUSEMOVE => 0,
        WM_CLOSE => {
            crate::psm::end_title("window closed");
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            HWND.store(0, Ordering::Release);
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn ensure_window() -> Option<NativeWindow> {
    // The title and the Vulkan surface can both request the first window.
    static CREATING: Mutex<()> = Mutex::new(());
    let _creating = CREATING.lock().unwrap_or_else(|e| e.into_inner());
    let existing = HWND.load(Ordering::Acquire);
    if existing != 0 {
        return Some(NativeWindow::Win32 {
            hwnd: existing as *mut c_void,
            hinstance: HINST.load(Ordering::Acquire) as *mut c_void,
        });
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<Option<(usize, usize)>>(1);
    let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "win32 window", 0, move || {
        let class_name = pengvin_linux::winapi::to_wide("PengVInWindowClass");
        let title = pengvin_linux::winapi::to_wide("PengVIn");
        // SAFETY: gets current module handle and registers Win32 window class.
        let hinst = unsafe { pengvin_linux::winapi::GetModuleHandleW(std::ptr::null()) };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0x0020, // CS_OWNDC
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        unsafe { RegisterClassExW(&wc) };
        let (w, h) = crate::settings::settings()
            .fixed_output
            .unwrap_or_else(|| {
                let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280) as u32;
                let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720) as u32;
                (sw, sh)
            });
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0,
                0,
                w as i32,
                h as i32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            let _ = tx.send(None);
            return;
        }
        // Register Raw Input for low-latency relative mouse movement.
        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01, // Generic Desktop
            usUsage: 0x02,     // Mouse
            dwFlags: 0,
            hwndTarget: hwnd,
        };
        unsafe {
            RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32);
            ShowWindow(hwnd, SW_SHOW);
        }
        // CreateWindowExW takes outer dimensions. Vulkan presents into the
        // client area. Overwriting WM_SIZE with (w, h) here forced a new
        // swapchain on every frame until the first manual resize.
        let mut rect = RECT::default();
        // SAFETY: hwnd was just created on this thread and rect is writable.
        if unsafe { GetClientRect(hwnd, &mut rect) } != 0 {
            remember_client_size(rect.right.max(0) as u32, rect.bottom.max(0) as u32);
        }
        HINST.store(hinst as usize, Ordering::Release);
        HWND.store(hwnd as usize, Ordering::Release);
        FOCUSED.store(true, Ordering::Release);
        *FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::settings::settings().fullscreen);
        let _ = tx.send(Some((hwnd as usize, hinst as usize)));

        let mut msg = MSG::default();
        loop {
            while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if HWND.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
    let (h, i) = rx.recv().ok()??;
    Some(NativeWindow::Win32 {
        hwnd: h as *mut c_void,
        hinstance: i as *mut c_void,
    })
}

pub fn title_window() -> Option<NativeWindow> {
    let h = HWND.load(Ordering::Acquire);
    if h != 0 {
        Some(NativeWindow::Win32 {
            hwnd: h as *mut c_void,
            hinstance: HINST.load(Ordering::Acquire) as *mut c_void,
        })
    } else {
        ensure_window()
    }
}

pub fn with_probe_surface<R>(f: impl FnOnce(NativeWindow) -> R) -> Option<R> {
    title_window().map(f)
}

pub fn display_luminances() -> Result<Vec<(Luminance, String)>, String> {
    const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
    const DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME: u32 = 2;
    const DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO: u32 = 9;
    const DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL: u32 = 11;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Luid {
        low_part: u32,
        high_part: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct DisplayConfigDeviceInfoHeader {
        info_type: u32,
        size: u32,
        adapter_id: Luid,
        id: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DisplayConfigTargetDeviceName {
        header: DisplayConfigDeviceInfoHeader,
        flags: u32,
        output_technology: u32,
        edid_manufacture_id: u16,
        edid_product_code_id: u16,
        connector_instance: u32,
        monitor_friendly_device_name: [u16; 64],
        monitor_device_path: [u16; 128],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct DisplayConfigGetAdvancedColorInfo {
        header: DisplayConfigDeviceInfoHeader,
        value: u32,
        color_encoding: u32,
        bits_per_color_channel: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct DisplayConfigSdrWhiteLevel {
        header: DisplayConfigDeviceInfoHeader,
        sdr_white_level: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct DisplayConfigPathInfo {
        source_info: [u32; 5],
        target_adapter_id: Luid,
        target_id: u32,
        target_rest: [u32; 9],
        flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DisplayConfigModeInfo([u8; 64]);

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDisplayConfigBufferSizes(
            flags: u32,
            num_path_array_elements: *mut u32,
            num_mode_info_array_elements: *mut u32,
        ) -> i32;
        fn QueryDisplayConfig(
            flags: u32,
            num_path_array_elements: *mut u32,
            path_array: *mut DisplayConfigPathInfo,
            num_mode_info_array_elements: *mut u32,
            mode_info_array: *mut DisplayConfigModeInfo,
            current_topology_id: *mut u32,
        ) -> i32;
        fn DisplayConfigGetDeviceInfo(request_packet: *mut DisplayConfigDeviceInfoHeader) -> i32;
    }

    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    let mut out = Vec::new();
    // SAFETY: queries active display topology and HDR metadata from user32.dll.
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) }
        == 0
        && num_paths > 0
    {
        let mut paths = vec![DisplayConfigPathInfo::default(); num_paths as usize];
        let mut modes = vec![DisplayConfigModeInfo([0u8; 64]); num_modes as usize];
        if unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut num_paths,
                paths.as_mut_ptr(),
                &mut num_modes,
                modes.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            for path in &paths[..num_paths as usize] {
                let mut name_req = DisplayConfigTargetDeviceName {
                    header: DisplayConfigDeviceInfoHeader {
                        info_type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                        size: size_of::<DisplayConfigTargetDeviceName>() as u32,
                        adapter_id: path.target_adapter_id,
                        id: path.target_id,
                    },
                    flags: 0,
                    output_technology: 0,
                    edid_manufacture_id: 0,
                    edid_product_code_id: 0,
                    connector_instance: 0,
                    monitor_friendly_device_name: [0u16; 64],
                    monitor_device_path: [0u16; 128],
                };
                let label = if unsafe { DisplayConfigGetDeviceInfo(&mut name_req.header) } == 0 {
                    let end = name_req
                        .monitor_friendly_device_name
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(64);
                    let s = String::from_utf16_lossy(&name_req.monitor_friendly_device_name[..end]);
                    if s.is_empty() {
                        "Windows Display".to_owned()
                    } else {
                        s
                    }
                } else {
                    "Windows Display".to_owned()
                };

                let mut color = DisplayConfigGetAdvancedColorInfo {
                    header: DisplayConfigDeviceInfoHeader {
                        info_type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                        size: size_of::<DisplayConfigGetAdvancedColorInfo>() as u32,
                        adapter_id: path.target_adapter_id,
                        id: path.target_id,
                    },
                    ..Default::default()
                };
                let hdr_enabled = unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0
                    && (color.value & 0x2) != 0;

                let reference_nits = if hdr_enabled {
                    let mut white = DisplayConfigSdrWhiteLevel {
                        header: DisplayConfigDeviceInfoHeader {
                            info_type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                            size: size_of::<DisplayConfigSdrWhiteLevel>() as u32,
                            adapter_id: path.target_adapter_id,
                            id: path.target_id,
                        },
                        sdr_white_level: 1000,
                    };
                    if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0
                        && white.sdr_white_level > 0
                    {
                        (white.sdr_white_level as f32 / 1000.0) * 80.0
                    } else {
                        203.0
                    }
                } else {
                    200.0
                };
                let max_nits = if hdr_enabled { 1000.0 } else { 200.0 };
                let min_nits = if hdr_enabled { 0.01 } else { 0.05 };
                out.push((
                    Luminance {
                        min: Some(min_nits),
                        max: Some(max_nits),
                        reference: Some(reference_nits),
                        target_min: Some(min_nits),
                        target_max: Some(max_nits),
                        max_cll: hdr_enabled.then_some(max_nits),
                        max_fall: hdr_enabled.then_some(reference_nits),
                        // PQ (2084) = 1 when Windows Advanced Color / HDR is enabled.
                        transfer: hdr_enabled.then_some(1),
                    },
                    label,
                ));
            }
        }
    }

    if out.is_empty() {
        out.push((
            Luminance {
                min: Some(0.05),
                max: Some(200.0),
                reference: Some(200.0),
                target_min: Some(0.05),
                target_max: Some(200.0),
                max_cll: None,
                max_fall: None,
                transfer: None,
            },
            "Primary Windows Display".to_owned(),
        ));
    }
    Ok(out)
}

pub fn screen_size() -> Option<(u32, u32)> {
    // SAFETY: GetSystemMetrics takes integer indices.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    (w > 0 && h > 0).then_some((w as u32, h as u32))
}

pub fn fullscreen() -> Option<bool> {
    *FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn set_fullscreen(fs: bool) {
    let hwnd = HWND.load(Ordering::Acquire) as *mut c_void;
    if hwnd.is_null() {
        return;
    }
    let mut cur = FULLSCREEN.lock().unwrap_or_else(|e| e.into_inner());
    if *cur == Some(fs) {
        return;
    }
    *cur = Some(fs);
    drop(cur);
    // SAFETY: borderless fullscreen toggle on our own HWND.
    unsafe {
        if fs {
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect);
            *SAVED_RECT.lock().unwrap_or_else(|e| e.into_inner()) = Some(rect);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SAVED_STYLE.store(style as usize, Ordering::Release);
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE) as isize);
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi) != 0 {
                let r = mi.rcMonitor;
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER,
                );
            }
        } else {
            let style = SAVED_STYLE.load(Ordering::Acquire);
            if style != 0 {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            }
            if let Some(r) = *SAVED_RECT.lock().unwrap_or_else(|e| e.into_inner()) {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

pub fn client_size() -> Option<(u32, u32)> {
    let size = CLIENT_SIZE.load(Ordering::Acquire);
    let (w, h) = ((size >> 32) as u32, size as u32);
    (w > 0 && h > 0).then_some((w, h))
}

pub fn size_line() -> Option<String> {
    let (w, h) = client_size()?;
    Some(format!("{w}x{h}"))
}

pub fn focused() -> bool {
    let h = HWND.load(Ordering::Acquire);
    if h == 0 {
        return false;
    }
    FOCUSED.load(Ordering::Acquire) || unsafe { GetForegroundWindow() as usize } == h
}

pub fn keys_down() -> Vec<u8> {
    KEYS.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
}

pub fn key_down(vk: u8) -> bool {
    unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
}

pub fn key_letter(vk: u8) -> Option<u8> {
    (b'A'..=b'Z').contains(&vk).then_some(vk.to_ascii_lowercase())
}

pub fn key_text(vk: u8, shift: bool) -> Option<char> {
    match vk {
        b'A'..=b'Z' => Some(if shift { vk as char } else { (vk + 32) as char }),
        b'0'..=b'9' => Some(vk as char),
        0x20 => Some(' '),
        _ => None,
    }
}

pub fn pointer() -> Option<Pointer> {
    let hwnd = HWND.load(Ordering::Acquire) as *mut c_void;
    if hwnd.is_null() {
        return None;
    }
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    unsafe {
        if GetCursorPos(&mut pt) == 0 || ScreenToClient(hwnd, &mut pt) == 0 || GetClientRect(hwnd, &mut rc) == 0 {
            return None;
        }
    }
    let btns = MOUSE_BTNS.load(Ordering::Relaxed);
    Some(Pointer {
        x: pt.x,
        y: pt.y,
        width: rc.right - rc.left,
        height: rc.bottom - rc.top,
        buttons: [btns & 1 != 0, btns & 2 != 0, btns & 4 != 0],
        side: [btns & 8 != 0, btns & 16 != 0],
        same_screen: true,
    })
}

pub fn take_wheel() -> i32 {
    WHEEL.swap(0, Ordering::Relaxed)
}

pub fn warp_pointer(x: i32, y: i32) -> Option<(i32, i32)> {
    let hwnd = HWND.load(Ordering::Acquire) as *mut c_void;
    if hwnd.is_null() {
        return None;
    }
    let mut pt = POINT { x, y };
    unsafe {
        ClientToScreen(hwnd, &mut pt);
        SetCursorPos(pt.x, pt.y);
    }
    Some((x, y))
}

pub fn hide_cursor(hidden: bool) {
    unsafe { ShowCursor(if hidden { 0 } else { 1 }) };
}

pub fn set_pointer_locked(locked: bool) {
    POINTER_LOCKED.store(locked, Ordering::Release);
    set_pointer_confined(locked);
    hide_cursor(locked);
}

pub fn set_cursor_position_hint(_x: f64, _y: f64) -> bool {
    true
}

pub fn set_pointer_confined(confined: bool) -> bool {
    let hwnd = HWND.load(Ordering::Acquire) as *mut c_void;
    if !confined || hwnd.is_null() {
        unsafe { ClipCursor(std::ptr::null()) };
        return true;
    }
    let mut rc = RECT::default();
    unsafe {
        if GetClientRect(hwnd, &mut rc) == 0 {
            return false;
        }
        let mut tl = POINT { x: rc.left, y: rc.top };
        let mut br = POINT { x: rc.right, y: rc.bottom };
        ClientToScreen(hwnd, &mut tl);
        ClientToScreen(hwnd, &mut br);
        let clip = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
        ClipCursor(&clip) != 0
    }
}

pub fn take_pointer_delta() -> Option<(i32, i32)> {
    let dx = DELTA_X.swap(0, Ordering::Relaxed);
    let dy = DELTA_Y.swap(0, Ordering::Relaxed);
    (dx != 0 || dy != 0).then_some((dx, dy))
}

#[derive(Clone, Debug)]
pub struct LayeredFrame {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
    pub generation: u64,
}

pub fn layered_ever_published() -> bool {
    false
}

pub fn layered_generation() -> u64 {
    LAYERED_GENERATION.load(Ordering::Acquire)
}

pub fn layered_surfaces() -> Vec<(Arc<LayeredFrame>, i32, i32)> {
    Vec::new()
}

pub fn layered_surface(_hwnd: usize) -> Option<Arc<LayeredFrame>> {
    None
}

// Win32 user32 exports used by the title PE image.

// Like the Unix host, give the title's top-level ANSI window the same
// identity as the surface. Leave child, plugin and utility windows native.
unsafe extern "win64" fn win_create_window_ex_a(
    ex_style: u32, class: *const u8, name: *const u8, style: u32,
    x: i32, y: i32, width: i32, height: i32,
    parent: usize, menu: usize, instance: usize, param: *mut c_void,
) -> usize {
    const WS_CHILD: u32 = 0x4000_0000;
    if parent == 0 && style & WS_CHILD == 0 && !name.is_null()
        // SAFETY: CreateWindowExA requires a NUL-terminated title when non-null.
        && unsafe { std::ffi::CStr::from_ptr(name.cast()) } == c"Americas"
        && let Some(NativeWindow::Win32 { hwnd, .. }) = title_window()
    {
        tracing::info!("Windows: sharing the PengVIn window with Americas");
        return hwnd as usize;
    }
    // SAFETY: pass the original arguments through to the matching user32 API.
    unsafe { CreateWindowExA(ex_style, class, name, style, x, y, width, height, parent, menu, instance, param) }
}
extern "win64" fn win_get_client_rect(_hwnd: usize, rect: *mut RECT) -> i32 {
    if rect.is_null() {
        return 0;
    }
    let (w, h) = client_size().unwrap_or((1920, 1080));
    unsafe {
        *rect = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
    }
    1
}

extern "win64" fn win_get_window_rect(hwnd: usize, rect: *mut RECT) -> i32 {
    win_get_client_rect(hwnd, rect)
}

extern "win64" fn win_get_foreground_window() -> usize {
    HWND.load(Ordering::Acquire)
}

extern "win64" fn win_get_key_state(vk: i32) -> i16 {
    unsafe { GetAsyncKeyState(vk) }
}

extern "win64" fn win_get_async_key_state(vk: i32) -> i16 {
    unsafe { GetAsyncKeyState(vk) }
}

extern "win64" fn win_show_cursor(show: i32) -> i32 {
    unsafe { ShowCursor(show) }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    match name {
        "CreateWindowExA" => Some(win_create_window_ex_a as *const () as usize),
        "GetClientRect" => Some(win_get_client_rect as *const () as usize),
        "GetWindowRect" => Some(win_get_window_rect as *const () as usize),
        "GetForegroundWindow" => Some(win_get_foreground_window as *const () as usize),
        "GetKeyState" => Some(win_get_key_state as *const () as usize),
        "GetAsyncKeyState" => Some(win_get_async_key_state as *const () as usize),
        "ShowCursor" => Some(win_show_cursor as *const () as usize),
        _ => {
            // Fall back to real user32.dll for any non-intercepted window query.
            let cname = std::ffi::CString::new(name).ok()?;
            let h = unsafe { pengvin_linux::winapi::GetModuleHandleA(b"user32.dll\0".as_ptr()) };
            if h.is_null() {
                return None;
            }
            let p = unsafe { pengvin_linux::winapi::GetProcAddress(h, cname.as_ptr().cast()) };
            (!p.is_null()).then_some(p as usize)
        }
    }
}
