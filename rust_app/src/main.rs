#![cfg_attr(not(test), windows_subsystem = "windows")]

mod config;
mod hidpp;
mod json;
mod monitor;
mod mouse;
mod updater;
mod wv2;

use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::ffi::c_void;
use std::fs;
use std::io::{self, Write};
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use config::{
    atomic_write_text, data_dir, exe_dir, icons_dir, load_config, load_state,
    migrate_legacy_data_if_needed, normalize_tab_order, save_config, save_state, validate_config,
    AlertStateMap, AppConfig,
};
use hidpp::{HidppController, HidppSnapshot};
use json::{parse_json, JsonVal};
use monitor::{
    append_history_with_status, evaluate_device, format_device_name, load_history,
    merge_device_batteries, parse_report_rate_hz, read_all_mouse_batteries_fast,
    send_windows_toast, BatteryHealth, DeviceBattery, DischargeSession, HistoryRec,
};
use mouse::{
    detect_connection_type, get_autostart_enabled, get_idle_seconds, get_pointer_speed,
    get_primary_work_area, get_swap_buttons, get_wheel_scroll_lines, is_foreground_game,
    is_windows_light_theme, open_folder, open_lghub, open_url, pick_file_dialog,
    read_windows_accent_hex, set_autostart_enabled, set_enhance_pointer_precision,
    set_pointer_speed, set_swap_buttons, set_wheel_scroll_lines, to_wide,
};
use updater::{
    check_for_update, cleanup_old_update_artifacts, download_and_apply_update, UpdateCheckResult,
    APP_VERSION,
};
use wv2::{
    com_add_ref, com_release, find_embedded_browser_webview_dll, new_com_callback,
    CreateWv2EnvInternalFn, EventToken, HResult, Handle, Hmodule, Hwnd, ICoreWebView2,
    ICoreWebView2Controller, ICoreWebView2Environment, ICoreWebView2Settings,
    ICoreWebView2WebMessageReceivedEventArgs, Rect, IID_CTRL_HANDLER, IID_ENV_HANDLER,
    IID_MSG_HANDLER, LOAD_WITH_ALTERED_SEARCH_PATH,
};

static UI_HTML: &str = include_str!("ui.html");
static G502X_PNG: &[u8] = include_bytes!("../../g502x_plus.png");
static GENERIC_MOUSE_PNG: &[u8] = include_bytes!("../../generic_mouse.png");

const WM_NULL: u32 = 0x0000;
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_PAINT: u32 = 0x000F;
const WM_CLOSE: u32 = 0x0010;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_TRAYICON: u32 = 0x8001;
const WM_APP_SHOW: u32 = 0x8002;
const WM_APP_UPDATE_READY: u32 = 0x8003;
const WM_APP_UPDATE_CHECK_DONE: u32 = 0x8004;
const WM_APP_UPDATE_APPLY_DONE: u32 = 0x8005;
const WM_APP_FALLBACK_BALLOON: u32 = 0x8006;
const WM_APP_HID_SCAN_DONE: u32 = 0x8007;
const WM_APP_HID_SNAP_READY: u32 = 0x8008;

static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static WINDOW_DPI: AtomicU32 = AtomicU32::new(96);

const TRAY_ID: u32 = 1;
const TIMER_TICK_1S: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_HID_FAST: usize = 3;
const CMD_TRAY_OPEN: usize = 5001;
const CMD_TRAY_REFRESH: usize = 5002;
const CMD_TRAY_TEST: usize = 5003;
const CMD_TRAY_GHUB: usize = 5004;
const CMD_TRAY_EXIT: usize = 5005;

const WS_OVERLAPPED: u32 = 0x00000000;
const WS_CAPTION: u32 = 0x00C00000;
const WS_SYSMENU: u32 = 0x00080000;
const WS_MINIMIZEBOX: u32 = 0x00020000;
const WS_THICKFRAME: u32 = 0x00040000;
const WS_MAXIMIZEBOX: u32 = 0x00010000;
#[allow(dead_code)]
const CW_USEDEFAULT: i32 = -2147483648i32;
const SW_HIDE: i32 = 0;
const SW_SHOWNORMAL: i32 = 1;
const SW_SHOW: i32 = 5;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_INFO: u32 = 0x10;
const NIIF_INFO: u32 = 0x01;
const MF_STRING: u32 = 0x0000;
const MF_SEPARATOR: u32 = 0x0800;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const TH32CS_SNAPPROCESS: u32 = 0x00000002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

#[repr(C)]
#[derive(Default)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Handle,
    h_icon: Handle,
    h_cursor: Handle,
    hbr_background: Handle,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: Handle,
}

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MinMaxInfo {
    pt_reserved: Point,
    pt_max_size: Point,
    pt_max_position: Point,
    pt_min_track_size: Point,
    pt_max_track_size: Point,
}

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
    l_private: u32,
}

#[repr(C)]
struct PaintStruct {
    hdc: Handle,
    f_erase: i32,
    rc_paint: Rect,
    f_restore: i32,
    f_inc_update: i32,
    rgb_reserved: [u8; 32],
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    h_wnd: Hwnd,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: Handle,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: Handle,
}

#[repr(C)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    bmi_header: BitmapInfoHeader,
    bmi_colors: [u32; 1],
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: Handle,
    hbm_color: Handle,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hmodule;
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Hmodule;
    fn GetProcAddress(hm: Hmodule, proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(hm: Hmodule) -> i32;
    fn K32GetProcessMemoryInfo(process: Handle, pmc: *mut ProcessMemoryCountersEx, cb: u32) -> i32;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Process32FirstW(snap: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snap: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn CloseHandle(h: Handle) -> i32;
    fn SetProcessWorkingSetSize(h: Handle, min: usize, max: usize) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(ex: u32, cls: *const u16, title: *const u16, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: Handle, inst: Handle, param: *mut c_void) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: Hwnd) -> i32;
    fn BeginPaint(hwnd: Hwnd, ps: *mut PaintStruct) -> Handle;
    fn EndPaint(hwnd: Hwnd, ps: *const PaintStruct) -> i32;
    fn GetClientRect(hwnd: Hwnd, rc: *mut Rect) -> i32;
    fn FillRect(hdc: Handle, rc: *const Rect, br: Handle) -> i32;
    fn DrawTextW(hdc: Handle, text: *const u16, len: i32, rc: *mut Rect, fmt: u32) -> i32;
    fn GetDC(hwnd: Hwnd) -> Handle;
    fn ReleaseDC(hwnd: Hwnd, hdc: Handle) -> i32;
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn PostQuitMessage(code: i32);
    fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min_f: u32, max_f: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn IsWindow(hwnd: Hwnd) -> i32;
    fn IsWindowVisible(hwnd: Hwnd) -> i32;
    fn InvalidateRect(hwnd: Hwnd, rc: *const Rect, erase: i32) -> i32;
    fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    fn SetTimer(hwnd: Hwnd, id: usize, elapse: u32, func: *const c_void) -> usize;
    fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
    fn GetCursorPos(pt: *mut Point) -> i32;
    fn CreatePopupMenu() -> Handle;
    fn AppendMenuW(menu: Handle, flags: u32, id: usize, item: *const u16) -> i32;
    fn TrackPopupMenu(menu: Handle, flags: u32, x: i32, y: i32, res: i32, hwnd: Hwnd, rc: *const Rect) -> i32;
    fn DestroyMenu(menu: Handle) -> i32;
    fn LoadCursorW(inst: Handle, name: *const u16) -> Handle;
    fn LoadIconW(inst: Handle, name: *const u16) -> Handle;
    fn DestroyIcon(icon: Handle) -> i32;
    fn CreateIconIndirect(info: *const IconInfo) -> Handle;
    fn AdjustWindowRectEx(rc: *mut Rect, style: u32, menu: i32, ex_style: u32) -> i32;
    fn MulDiv(num: i32, mul: i32, div: i32) -> i32;
    fn FindWindowW(cls: *const u16, title: *const u16) -> Hwnd;
    fn PostMessageW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> i32;
    fn RegisterWindowMessageW(str_p: *const u16) -> u32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> Handle;
    fn DeleteObject(obj: Handle) -> i32;
    fn CreateCompatibleDC(hdc: Handle) -> Handle;
    fn DeleteDC(hdc: Handle) -> i32;
    fn CreateDIBSection(hdc: Handle, bmi: *const BitmapInfo, usage: u32, bits: *mut *mut c_void, sec: Handle, off: u32) -> Handle;
    fn CreateBitmap(w: i32, h: i32, planes: u32, bpp: u32, bits: *const c_void) -> Handle;
    fn SelectObject(hdc: Handle, obj: Handle) -> Handle;
    fn CreateFontW(h: i32, w: i32, esc: i32, ori: i32, weight: i32, it: u32, ul: u32, so: u32, cs: u32, op: u32, cp: u32, q: u32, pf: u32, face: *const u16) -> Handle;
    fn SetBkMode(hdc: Handle, mode: i32) -> i32;
    fn SetTextColor(hdc: Handle, color: u32) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(msg: u32, data: *const NotifyIconDataW) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HResult;
    fn CoUninitialize();
    fn CoTaskMemFree(pv: *mut c_void);
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(hwnd: Hwnd, attr: u32, val: *const c_void, sz: u32) -> HResult;
}

struct AppState {
    hwnd: Hwnd,
    smoke_test: bool,
    cfg: AppConfig,
    alert_state: AlertStateMap,
    history: Vec<HistoryRec>,
    devices: Vec<DeviceBattery>,
    selected_slug: String,
    active_dev: DeviceBattery,
    cached_icon_slug: String,
    cached_icon_url: String,
    cached_conn_str: String,
    cached_conn_charging: Option<bool>,
    hidpp: HidppController,
    hid_snap: HidppSnapshot,

    // Evaluated metrics
    drain_rate: f64,
    is_learned: bool,
    sessions_used: usize,
    total_discharge_pct: i32,
    time_left_str: String,
    power_mw: Option<f64>,
    evening_status: String,
    health: BatteryHealth,
    recent_sessions: Vec<DischargeSession>,
    pending_active_secs: f64,
    last_game_accel_state: Option<bool>,
    last_battery_bar_key: Option<(i32, bool)>,
    was_idle_for_rgb: bool,
    tick_counter: u32,

    // Diagnostics & OS state
    pointer_speed: i32,
    scroll_lines: i32,
    swap_buttons: bool,
    autostart: bool,
    idle_seconds: f64,
    exe_bytes: u64,
    ws_kb: u64,
    priv_kb: u64,
    child_count: u64,
    child_ws_kb: u64,
    child_priv_kb: u64,
    start_instant: Option<Instant>,
    launch_ms: f64,
    launch_captured: bool,
    update_status: String,
    pending_update: Option<UpdateCheckResult>,
    last_bg_update_check_s: f64,
    toast_msg: Option<String>,

    // Tray & WebView2
    tray_icon: Handle,
    tray_added: bool,
    last_tray_pct: i32,
    last_tray_col: String,
    wv2_module: Hmodule,
    wv2_env: ICoreWebView2Environment,
    wv2_ctrl: ICoreWebView2Controller,
    wv2_view: ICoreWebView2,
    msg_token: EventToken,
    has_msg_token: bool,
    wv2_creating: bool,
    wv2_last_hr: HResult,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            hwnd: null_mut(),
            smoke_test: false,
            cfg: AppConfig::default(),
            alert_state: Vec::new(),
            history: Vec::new(),
            devices: Vec::new(),
            selected_slug: String::new(),
            active_dev: DeviceBattery {
                device: String::new(),
                display_name: "No Mouse Detected".into(),
                percentage: None,
                is_charging: false,
                source: "None".into(),
                connection: "Not Connected".into(),
                vendor_id: 0x046D,
                product_id: 0,
            },
            cached_icon_slug: String::new(),
            cached_icon_url: String::new(),
            cached_conn_str: "Not Connected".into(),
            cached_conn_charging: None,
            hidpp: HidppController::default(),
            hid_snap: HidppSnapshot::default(),
            drain_rate: 1.5,
            is_learned: false,
            sessions_used: 0,
            total_discharge_pct: 0,
            time_left_str: "--".into(),
            power_mw: None,
            evening_status: "unknown".into(),
            health: BatteryHealth {
                status: "calibrating".into(),
                advertised_mah: 500,
                advertised_mwh: 1900.0,
                charge_cycles: 0.0,
                active_cycles: 0.0,
                est_capacity_mah: None,
                est_capacity_mwh: None,
                health_pct: None,
            },
            recent_sessions: Vec::new(),
            pending_active_secs: 0.0,
            last_game_accel_state: None,
            last_battery_bar_key: None,
            was_idle_for_rgb: false,
            tick_counter: 0,
            pointer_speed: 10,
            scroll_lines: 3,
            swap_buttons: false,
            autostart: false,
            idle_seconds: 0.0,
            exe_bytes: 0,
            ws_kb: 0,
            priv_kb: 0,
            child_count: 0,
            child_ws_kb: 0,
            child_priv_kb: 0,
            start_instant: None,
            launch_ms: 0.0,
            launch_captured: false,
            update_status: String::new(),
            pending_update: None,
            last_bg_update_check_s: 0.0,
            toast_msg: None,
            tray_icon: null_mut(),
            tray_added: false,
            last_tray_pct: -999,
            last_tray_col: String::new(),
            wv2_module: null_mut(),
            wv2_env: null_mut(),
            wv2_ctrl: null_mut(),
            wv2_view: null_mut(),
            msg_token: EventToken::default(),
            has_msg_token: false,
            wv2_creating: false,
            wv2_last_hr: 0,
        }
    }
}

static BG_UPDATE_RESULT: Mutex<Option<UpdateCheckResult>> = Mutex::new(None);
static MANUAL_CHECK_RESULT: Mutex<Option<UpdateCheckResult>> = Mutex::new(None);
static UPDATE_APPLY_RESULT: Mutex<Option<Result<String, String>>> = Mutex::new(None);
static FALLBACK_BALLOON_DATA: Mutex<Option<(String, String)>> = Mutex::new(None);
static HID_SCAN_RESULT: Mutex<Option<Vec<DeviceBattery>>> = Mutex::new(None);
static HID_SCAN_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static HID_SNAP_RESULT: Mutex<Option<HidppSnapshot>> = Mutex::new(None);
static HID_SNAP_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn spawn_async_hid_snapshot(hwnd: Hwnd) {
    if HID_SNAP_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let hwnd_val = hwnd as usize;
    thread::spawn(move || {
        let mut ctrl = HidppController::default();
        let snap = ctrl.read_snapshot();
        drop(ctrl);
        if let Ok(mut guard) = HID_SNAP_RESULT.lock() {
            *guard = Some(snap);
        }
        HID_SNAP_IN_FLIGHT.store(false, Ordering::Release);
        unsafe {
            let target = hwnd_val as Hwnd;
            if !target.is_null() && IsWindow(target) != 0 {
                PostMessageW(target, WM_APP_HID_SNAP_READY, 0, 0);
            }
        }
    });
}

fn spawn_async_hid_battery_scan(hwnd: Hwnd) {
    if HID_SCAN_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let hwnd_val = hwnd as usize;
    thread::spawn(move || {
        let extra: Vec<DeviceBattery> = hidpp::scan_hidpp_batteries()
            .into_iter()
            .map(|hr| DeviceBattery {
                device: hr.slug,
                display_name: hr.display_name,
                percentage: Some(hr.pct),
                is_charging: hr.is_charging,
                source: "hidpp".to_string(),
                connection: hr.connection,
                vendor_id: 0x046D,
                product_id: hr.product_id,
            })
            .collect();
        if let Ok(mut guard) = HID_SCAN_RESULT.lock() {
            *guard = Some(extra);
        }
        HID_SCAN_IN_FLIGHT.store(false, Ordering::Release);
        unsafe {
            let target = hwnd_val as Hwnd;
            if !target.is_null() && IsWindow(target) != 0 {
                PostMessageW(target, WM_APP_HID_SCAN_DONE, 0, 0);
            }
        }
    });
}

fn spawn_background_update_check(hwnd: Hwnd, update_source: Option<String>, delay_secs: u64) {
    let hwnd_val = hwnd as usize;
    thread::spawn(move || {
        if delay_secs > 0 {
            thread::sleep(Duration::from_secs(delay_secs));
        }
        let res = check_for_update(APP_VERSION, update_source.as_deref());
        if res.status == "update_available" {
            if let Ok(mut guard) = BG_UPDATE_RESULT.lock() {
                *guard = Some(res);
            }
            unsafe {
                let target = hwnd_val as Hwnd;
                if !target.is_null() && IsWindow(target) != 0 {
                    PostMessageW(target, WM_APP_UPDATE_READY, 0, 0);
                }
            }
        }
    });
}

thread_local! {
    static APP: RefCell<AppState> = RefCell::new(AppState::default());
}

fn resolve_theme(cfg: &AppConfig) -> String {
    if cfg.theme == "System" {
        if is_windows_light_theme() { "Light".into() } else { "Dark".into() }
    } else {
        cfg.theme.clone()
    }
}

fn tray_badge_hex(st: &AppState) -> &'static str {
    let Some(pct) = st.active_dev.percentage else {
        return "#64748B";
    };
    if st.active_dev.source == "None" {
        return "#64748B";
    }
    let light = resolve_theme(&st.cfg) == "Light";
    if pct <= st.cfg.critical_battery_threshold {
        if light { "#B3261E" } else { "#F87171" }
    } else if pct <= st.cfg.low_battery_threshold {
        if light { "#9A5400" } else if st.cfg.theme == "Matrix" { "#FACC15" } else { "#F59E0B" }
    } else if light {
        "#146C2E"
    } else if st.cfg.theme == "Matrix" {
        "#4ADE80"
    } else {
        "#22C55E"
    }
}

unsafe fn create_numeric_tray_icon(pct: i32, hex_col: &str) -> Handle {
    let rgb = u32::from_str_radix(hex_col.trim_start_matches('#'), 16).unwrap_or(0x22C55E);
    let (rr, gg, bb) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
    let lum = 0.2126 * (rr as f32) + 0.7152 * (gg as f32) + 0.0722 * (bb as f32);
    let txt_color: u32 = if lum < 145.0 {
        255 | (255 << 8) | (255 << 16)
    } else {
        11 | (17 << 8) | (32 << 16)
    };
    let size = 32i32;
    let bmi = BitmapInfo {
        bmi_header: BitmapInfoHeader {
            bi_size: size_of::<BitmapInfoHeader>() as u32,
            bi_width: size,
            bi_height: -size,
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        bmi_colors: [0],
    };

    let mut bits: *mut c_void = null_mut();
    let hdc_screen = GetDC(null_mut());
    let hdc_mem = CreateCompatibleDC(hdc_screen);
    let hbm_color = CreateDIBSection(hdc_screen, &bmi, 0, &mut bits, null_mut(), 0);
    let hbm_mask = CreateBitmap(size, size, 1, 1, null());
    let old_bmp = SelectObject(hdc_mem, hbm_color);

    if !bits.is_null() {
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                let (dx, dy) = ((x as f32 + 0.5) - 16.0, (y as f32 + 0.5) - 16.0);
                px[(y * size + x) as usize] = if (dx * dx + dy * dy) <= 14.5 * 14.5 {
                    (0xFFu32 << 24) | (rr << 16) | (gg << 8) | bb
                } else {
                    0
                };
            }
        }
    }

    SetBkMode(hdc_mem, 1);
    SetTextColor(hdc_mem, txt_color);
    let face = to_wide("Segoe UI");
    let f_h = if pct < 0 || pct >= 100 { -12 } else { -15 };
    let hf = CreateFontW(f_h, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 5, 32, face.as_ptr());
    let old_font = SelectObject(hdc_mem, hf);
    let label = if pct < 0 {
        "--".to_string()
    } else {
        pct.clamp(0, 100).to_string()
    };
    let num_w = to_wide(&label);
    let mut tr = Rect { left: 0, top: 0, right: size, bottom: size };
    DrawTextW(hdc_mem, num_w.as_ptr(), -1, &mut tr, 0x01 | 0x04 | 0x20);
    if !bits.is_null() {
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                let (dx, dy) = ((x as f32 + 0.5) - 16.0, (y as f32 + 0.5) - 16.0);
                let idx = (y * size + x) as usize;
                if (dx * dx + dy * dy) <= 14.5 * 14.5 {
                    if (px[idx] >> 24) == 0 {
                        px[idx] |= 0xFF000000;
                    }
                } else {
                    px[idx] = 0;
                }
            }
        }
    }
    SelectObject(hdc_mem, old_font);
    DeleteObject(hf);
    SelectObject(hdc_mem, old_bmp);

    let ii = IconInfo { f_icon: 1, x_hotspot: 0, y_hotspot: 0, hbm_mask, hbm_color };
    let hicon = CreateIconIndirect(&ii);
    DeleteObject(hbm_mask);
    DeleteObject(hbm_color);
    DeleteDC(hdc_mem);
    ReleaseDC(null_mut(), hdc_screen);
    if hicon.is_null() { LoadIconW(null_mut(), 32512usize as *const u16) } else { hicon }
}

fn sync_tray_icon(st: &mut AppState, remove_now: bool) {
    if st.hwnd.is_null() {
        return;
    }
    unsafe {
        let mut nid: NotifyIconDataW = zeroed();
        nid.cb_size = size_of::<NotifyIconDataW>() as u32;
        nid.h_wnd = st.hwnd;
        nid.u_id = TRAY_ID;
        if remove_now {
            if st.tray_added {
                Shell_NotifyIconW(NIM_DELETE, &nid);
                st.tray_added = false;
            }
            if !st.tray_icon.is_null() {
                DestroyIcon(st.tray_icon);
                st.tray_icon = null_mut();
            }
            return;
        }

        let ipct: i32 = match st.active_dev.percentage {
            Some(p) if st.active_dev.source != "None" => p.round() as i32,
            _ => -1,
        };
        let col = tray_badge_hex(st).to_string();
        if st.tray_icon.is_null() || st.last_tray_pct != ipct || st.last_tray_col != col {
            let next = create_numeric_tray_icon(ipct, &col);
            if !st.tray_icon.is_null() {
                DestroyIcon(st.tray_icon);
            }
            st.tray_icon = next;
            st.last_tray_pct = ipct;
            st.last_tray_col = col;
        }
        nid.u_flags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        nid.u_callback_message = WM_TRAYICON;
        nid.h_icon = st.tray_icon;
        let tip = match st.active_dev.percentage {
            None => "Mouse Battery & Control • No wireless mouse detected".to_string(),
            Some(_) if st.active_dev.source == "None" => {
                "Mouse Battery & Control • No wireless mouse detected".to_string()
            }
            Some(_) if st.active_dev.is_charging => {
                format!("{}: {}% • Charging", st.active_dev.display_name, ipct)
            }
            Some(_) => format!("{}: {}% • ~{} left", st.active_dev.display_name, ipct, st.time_left_str),
        };
        for (i, code) in to_wide(&tip).into_iter().take(128).enumerate() {
            nid.sz_tip[i] = code;
        }
        if !st.tray_added {
            if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                st.tray_added = true;
            }
        } else {
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

fn send_tray_balloon(st: &mut AppState, title: &str, body: &str) {
    if !st.tray_added {
        sync_tray_icon(st, false);
    }
    unsafe {
        let mut nid: NotifyIconDataW = zeroed();
        nid.cb_size = size_of::<NotifyIconDataW>() as u32;
        nid.h_wnd = st.hwnd;
        nid.u_id = TRAY_ID;
        nid.u_flags = NIF_INFO;
        nid.dw_info_flags = NIIF_INFO;
        for (i, c) in to_wide(title).into_iter().take(64).enumerate() {
            nid.sz_info_title[i] = c;
        }
        for (i, c) in to_wide(body).into_iter().take(256).enumerate() {
            nid.sz_info[i] = c;
        }
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn measure_memory(st: &mut AppState) {
    st.child_count = 0;
    st.child_ws_kb = 0;
    st.child_priv_kb = 0;
    unsafe {
        let mut pmc: ProcessMemoryCountersEx = zeroed();
        pmc.cb = size_of::<ProcessMemoryCountersEx>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
            st.ws_kb = (pmc.working_set_size / 1024) as u64;
            st.priv_kb = (pmc.private_usage / 1024) as u64;
        }

        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == (-1isize as Handle) {
            return;
        }
        let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut pe: ProcessEntry32W = zeroed();
        pe.dw_size = size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                children_map.entry(pe.th32_parent_process_id).or_default().push(pe.th32_process_id);
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);

        let root = GetCurrentProcessId();
        let mut frontier = vec![root];
        let mut desc = Vec::new();
        let mut i = 0;
        while i < frontier.len() {
            if let Some(kids) = children_map.get(&frontier[i]) {
                for &k in kids {
                    if k != frontier[i] && !frontier.contains(&k) {
                        frontier.push(k);
                        desc.push(k);
                    }
                }
            }
            i += 1;
        }
        for pid in desc {
            let hp = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !hp.is_null() {
                let mut cpmc: ProcessMemoryCountersEx = zeroed();
                cpmc.cb = size_of::<ProcessMemoryCountersEx>() as u32;
                if K32GetProcessMemoryInfo(hp, &mut cpmc, cpmc.cb) != 0 {
                    st.child_count += 1;
                    st.child_ws_kb += (cpmc.working_set_size / 1024) as u64;
                    st.child_priv_kb += (cpmc.private_usage / 1024) as u64;
                }
                CloseHandle(hp);
            }
        }
    }
}

fn read_os_mouse_state(st: &mut AppState) {
    st.pointer_speed = get_pointer_speed();
    st.scroll_lines = get_wheel_scroll_lines();
    st.swap_buttons = get_swap_buttons();
    st.autostart = get_autostart_enabled();
    st.idle_seconds = get_idle_seconds();
}

fn select_active_device(st: &mut AppState) {
    let chosen = if !st.selected_slug.is_empty() {
        st.devices.iter().find(|d| d.device == st.selected_slug).cloned()
    } else if let Some(ref f) = st.cfg.device_filter {
        st.devices.iter().find(|d| d.device.contains(f.as_str())).cloned()
    } else {
        None
    }
    .or_else(|| st.devices.first().cloned());

    if let Some(dev) = chosen {
        st.selected_slug = dev.device.clone();
        st.active_dev = dev;
    } else if let Some(last) = st.history.last() {
        st.active_dev = DeviceBattery {
            device: last.device.clone(),
            display_name: format_device_name(&last.device),
            percentage: Some(last.pct),
            is_charging: last.charging,
            source: "History".into(),
            connection: detect_connection_type(last.charging).1,
            vendor_id: 0x046D,
            product_id: 0,
        };
    } else {
        st.active_dev = DeviceBattery {
            device: String::new(),
            display_name: "No Mouse Detected".into(),
            percentage: None,
            is_charging: false,
            source: "None".into(),
            connection: "Not Connected".into(),
            vendor_id: 0x046D,
            product_id: 0,
        };
    }
}

fn eval_and_sync_state(st: &mut AppState, send_alerts: bool, save_history_sample: bool) {
    let eff_hz = st.hid_snap.report_rate_hz.or_else(|| Some(parse_report_rate_hz(&st.cfg.report_rate)));

    if save_history_sample && !st.smoke_test {
        let hz_val = eff_hz.unwrap_or(1000);
        if append_history_with_status(&st.active_dev, &mut st.history, st.cfg.max_history_days, hz_val, st.pending_active_secs) {
            st.pending_active_secs = 0.0;
        }
    }

    let ev = evaluate_device(&st.active_dev, &st.cfg, &st.history, &mut st.alert_state, eff_hz, send_alerts);
    st.drain_rate = ev.drain_rate;
    st.is_learned = ev.is_learned;
    st.sessions_used = ev.sessions_used;
    st.total_discharge_pct = ev.total_discharge_pct;
    st.time_left_str = ev.time_left_str;
    st.power_mw = ev.est_power_mw.map(|x| x.0);
    st.evening_status = ev.evening_status;
    st.health = ev.health;
    st.recent_sessions = ev.recent_sessions;
    if ev.notified {
        save_state(&st.alert_state);
    }
    if let Some((title, line1, line2)) = ev.toast_alert {
        let hwnd_val = st.hwnd as usize;
        let sound = st.cfg.notification_sound.clone();
        thread::spawn(move || {
            if !send_windows_toast(&title, &line1, &line2, &sound) {
                if let Ok(mut guard) = FALLBACK_BALLOON_DATA.lock() {
                    *guard = Some((title, line1));
                }
                unsafe {
                    let target = hwnd_val as Hwnd;
                    if !target.is_null() && IsWindow(target) != 0 {
                        PostMessageW(target, WM_APP_FALLBACK_BALLOON, 0, 0);
                    }
                }
            }
        });
    }

    if st.active_dev.percentage.is_none() || st.active_dev.source == "None" {
        st.cached_conn_str = "Not Connected".into();
        st.cached_conn_charging = None;
    } else if st.cached_conn_charging != Some(st.active_dev.is_charging) || st.cached_conn_str.is_empty() {
        st.cached_conn_str = detect_connection_type(st.active_dev.is_charging).1;
        st.cached_conn_charging = Some(st.active_dev.is_charging);
    }

    read_os_mouse_state(st);
    sync_tray_icon(st, false);
}

fn refresh_battery_and_eval(
    st: &mut AppState,
    send_alerts: bool,
    save_history_sample: bool,
    reload_history: bool,
    allow_hidpp_sync: bool,
) {
    if reload_history || st.history.is_empty() {
        st.history = load_history(st.cfg.max_history_days);
    }
    let mut all = read_all_mouse_batteries_fast(allow_hidpp_sync);
    all.retain(|d| !st.cfg.hidden_devices.contains(&d.device));
    st.devices = all;
    select_active_device(st);

    if !st.smoke_test && allow_hidpp_sync {
        st.hid_snap = st.hidpp.read_snapshot();
    }
    eval_and_sync_state(st, send_alerts, save_history_sample);
}

fn sync_titlebar_theme(st: &AppState) {
    if st.hwnd.is_null() {
        return;
    }
    let dark: i32 = if resolve_theme(&st.cfg) != "Light" { 1 } else { 0 };
    unsafe { DwmSetWindowAttribute(st.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const i32 as *const c_void, 4); }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[(n >> 18) & 63] as char);
        out.push(TBL[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TBL[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TBL[n & 63] as char } else { '=' });
    }
    out
}

fn normalize_icon_slug(slug: &str) -> String {
    let s = slug
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_");
    if s.is_empty() { "mouse".into() } else { s }
}

fn resolve_mouse_icon_data_url(slug: &str) -> String {
    let norm = normalize_icon_slug(slug);
    let base = exe_dir();
    let candidates = [
        icons_dir().join(format!("{}.png", norm)),
        base.join("icons").join(format!("{}.png", norm)),
        base.join(format!("{}.png", norm)),
    ];
    for path in &candidates {
        if let Ok(bytes) = fs::read(path) {
            if !bytes.is_empty() && bytes.len() <= 2_000_000 {
                let mime = if bytes.starts_with(&[0xFF, 0xD8]) {
                    "image/jpeg"
                } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
                    "image/webp"
                } else {
                    "image/png"
                };
                return format!("data:{};base64,{}", mime, base64_encode(&bytes));
            }
        }
    }
    let embedded = if norm.contains("g502x") { G502X_PNG } else { GENERIC_MOUSE_PNG };
    format!("data:image/png;base64,{}", base64_encode(embedded))
}

fn downsample_history_for_ui<'a>(records: &[&'a HistoryRec]) -> Vec<&'a HistoryRec> {
    if records.is_empty() {
        return Vec::new();
    }
    let latest_ts = records.last().map(|h| h.ts_sec).unwrap_or(0.0);
    let recent_cutoff = latest_ts - 86400.0;
    let mut older: Vec<&HistoryRec> = Vec::new();
    let mut recent: Vec<&HistoryRec> = Vec::new();
    for &r in records {
        if r.ts_sec < recent_cutoff {
            older.push(r);
        } else {
            recent.push(r);
        }
    }
    let mut older_kept: Vec<&HistoryRec> = Vec::new();
    for &r in &older {
        let keep = match older_kept.last() {
            None => true,
            Some(prev) => {
                (r.pct.round() as i32) != (prev.pct.round() as i32)
                    || r.charging != prev.charging
                    || (r.ts_sec - prev.ts_sec) >= 1800.0
            }
        };
        if keep {
            older_kept.push(r);
        }
    }
    let max_older = 1200usize.saturating_sub(recent.len()).max(2);
    if older_kept.len() > max_older {
        let mut thinned = Vec::with_capacity(max_older);
        let last_idx = older_kept.len() - 1;
        for i in 0..max_older {
            let idx = if i == max_older - 1 {
                last_idx
            } else {
                (i * last_idx) / (max_older - 1)
            };
            thinned.push(older_kept[idx]);
        }
        older_kept = thinned;
    }
    let mut out = older_kept;
    out.extend(recent);
    out
}

fn build_ui_state_json(st: &mut AppState) -> String {
    measure_memory(st);
    if st.cached_icon_slug != st.active_dev.device || st.cached_icon_url.is_empty() {
        st.cached_icon_url = resolve_mouse_icon_data_url(&st.active_dev.device);
        st.cached_icon_slug = st.active_dev.device.clone();
    }
    let dev_slug = &st.active_dev.device;
    let mut dev_hist: Vec<&HistoryRec> = st.history.iter().filter(|h| &h.device == dev_slug).collect();
    if dev_hist.is_empty() {
        dev_hist = st.history.iter().collect();
    }
    dev_hist = downsample_history_for_ui(&dev_hist);
    let hist_arr: Vec<JsonVal> = dev_hist
        .iter()
        .map(|h| {
            JsonVal::Obj(vec![
                ("pct".into(), JsonVal::Num(h.pct)),
                ("ts_sec".into(), JsonVal::Num(h.ts_sec)),
                ("charging".into(), JsonVal::Bool(h.charging)),
            ])
        })
        .collect();

    let devs_arr: Vec<JsonVal> = st
        .devices
        .iter()
        .map(|d| {
            JsonVal::Obj(vec![
                ("slug".into(), JsonVal::Str(d.device.clone())),
                ("display_name".into(), JsonVal::Str(d.display_name.clone())),
                ("pct".into(), JsonVal::Num(d.percentage.unwrap_or(0.0).round())),
            ])
        })
        .collect();

    let sess_arr: Vec<JsonVal> = st
        .recent_sessions
        .iter()
        .map(|s| {
            JsonVal::Obj(vec![
                ("t1_sec".into(), JsonVal::Num(s.t1_sec)),
                ("end_label".into(), JsonVal::Str(s.end_label.clone())),
                ("start_pct".into(), JsonVal::Num(s.start_pct as f64)),
                ("end_pct".into(), JsonVal::Num(s.end_pct as f64)),
                ("duration_h".into(), JsonVal::Num(s.duration_h)),
                ("rate".into(), JsonVal::Num(s.rate)),
            ])
        })
        .collect();

    let health_obj = JsonVal::Obj(vec![
        ("status".into(), JsonVal::Str(st.health.status.clone())),
        ("charge_cycles".into(), JsonVal::Num(st.health.charge_cycles)),
        ("active_cycles".into(), JsonVal::Num(st.health.active_cycles)),
        (
            "est_capacity_mah".into(),
            st.health.est_capacity_mah.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
        (
            "est_capacity_mwh".into(),
            st.health.est_capacity_mwh.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
        (
            "health_pct".into(),
            st.health.health_pct.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
    ]);

    let hid_obj = JsonVal::Obj(vec![
        ("connected".into(), JsonVal::Bool(st.hid_snap.connected)),
        ("firmware".into(), JsonVal::Str(st.hid_snap.firmware.clone())),
        ("dpi".into(), st.hid_snap.dpi.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null)),
        (
            "report_rate_hz".into(),
            st.hid_snap.report_rate_hz.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
        (
            "onboard_mode".into(),
            st.hid_snap.onboard_mode.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
        (
            "onboard_profile".into(),
            st.hid_snap.onboard_profile.map(|v| JsonVal::Num(v as f64)).unwrap_or(JsonVal::Null),
        ),
        ("profile_count".into(), JsonVal::Num(st.hid_snap.profile_count.max(1) as f64)),
        ("has_rgb".into(), JsonVal::Bool(st.hid_snap.has_rgb)),
        ("has_perkey_rgb".into(), JsonVal::Bool(st.hid_snap.has_perkey_rgb)),
        ("perkey_zone_count".into(), JsonVal::Num(st.hid_snap.perkey_zone_count as f64)),
    ]);

    let conn_str = st.cached_conn_str.clone();
    let win_acc = read_windows_accent_hex()
        .map(JsonVal::Str)
        .unwrap_or(JsonVal::Null);
    let toast_val = st.toast_msg.take().map(JsonVal::Str).unwrap_or(JsonVal::Null);

    JsonVal::Obj(vec![
        ("config".into(), st.cfg.to_json_val()),
        ("resolved_theme".into(), JsonVal::Str(resolve_theme(&st.cfg))),
        ("custom_accent_hex".into(), win_acc),
        ("device_name".into(), JsonVal::Str(st.active_dev.display_name.clone())),
        ("device_icon".into(), JsonVal::Str(st.cached_icon_url.clone())),
        (
            "battery_pct".into(),
            st.active_dev.percentage.map(JsonVal::Num).unwrap_or(JsonVal::Null),
        ),
        ("charging".into(), JsonVal::Bool(st.active_dev.is_charging)),
        ("source".into(), JsonVal::Str(st.active_dev.source.clone())),
        ("connection".into(), JsonVal::Str(conn_str)),
        ("evening_status".into(), JsonVal::Str(st.evening_status.clone())),
        ("time_left_str".into(), JsonVal::Str(st.time_left_str.clone())),
        ("drain_rate".into(), JsonVal::Num(st.drain_rate)),
        ("is_learned".into(), JsonVal::Bool(st.is_learned)),
        ("sessions_used".into(), JsonVal::Num(st.sessions_used as f64)),
        ("total_discharge_pct".into(), JsonVal::Num(st.total_discharge_pct as f64)),
        ("power_mw".into(), st.power_mw.map(JsonVal::Num).unwrap_or(JsonVal::Null)),
        ("idle_seconds".into(), JsonVal::Num(st.idle_seconds)),
        ("pointer_speed".into(), JsonVal::Num(st.pointer_speed as f64)),
        ("scroll_lines".into(), JsonVal::Num(st.scroll_lines as f64)),
        ("swap_buttons".into(), JsonVal::Bool(st.swap_buttons)),
        ("autostart".into(), JsonVal::Bool(st.autostart)),
        ("exe_bytes".into(), JsonVal::Num(st.exe_bytes as f64)),
        ("ws_kb".into(), JsonVal::Num(st.ws_kb as f64)),
        ("priv_kb".into(), JsonVal::Num(st.priv_kb as f64)),
        ("child_count".into(), JsonVal::Num(st.child_count as f64)),
        ("child_ws_kb".into(), JsonVal::Num(st.child_ws_kb as f64)),
        ("child_priv_kb".into(), JsonVal::Num(st.child_priv_kb as f64)),
        ("launch_ms".into(), JsonVal::Num(st.launch_ms)),
        ("update_status".into(), JsonVal::Str(st.update_status.clone())),
        (
            "pending_update".into(),
            match st.pending_update {
                Some(ref u) => JsonVal::Obj(vec![
                    ("version".into(), JsonVal::Str(u.latest_version.clone())),
                    ("has_direct_download".into(), JsonVal::Bool(!u.asset_url.is_empty())),
                    ("html_url".into(), JsonVal::Str(u.html_url.clone())),
                ]),
                None => JsonVal::Null,
            },
        ),
        ("toast".into(), toast_val),
        ("devices".into(), JsonVal::Arr(devs_arr)),
        ("history".into(), JsonVal::Arr(hist_arr)),
        ("recent_sessions".into(), JsonVal::Arr(sess_arr)),
        ("health".into(), health_obj),
        ("hidpp".into(), hid_obj),
    ])
    .to_compact_string()
}

fn push_state_to_webview(st: &mut AppState) {
    if st.wv2_view.is_null() {
        return;
    }
    let payload = build_ui_state_json(st);
    let w = to_wide(&payload);
    unsafe {
        ((*(*st.wv2_view)).post_web_message_as_json)(st.wv2_view, w.as_ptr());
    }
}

fn push_tick_to_webview(st: &AppState) {
    if st.wv2_view.is_null() {
        return;
    }
    let payload = JsonVal::Obj(vec![
        ("tick".into(), JsonVal::Bool(true)),
        ("idle_seconds".into(), JsonVal::Num(st.idle_seconds)),
        ("ws_kb".into(), JsonVal::Num(st.ws_kb as f64)),
        ("priv_kb".into(), JsonVal::Num(st.priv_kb as f64)),
        ("child_count".into(), JsonVal::Num(st.child_count as f64)),
        ("child_ws_kb".into(), JsonVal::Num(st.child_ws_kb as f64)),
        ("child_priv_kb".into(), JsonVal::Num(st.child_priv_kb as f64)),
    ])
    .to_compact_string();
    let w = to_wide(&payload);
    unsafe {
        ((*(*st.wv2_view)).post_web_message_as_json)(st.wv2_view, w.as_ptr());
    }
}

fn reset_poll_timer(st: &AppState) {
    if !st.hwnd.is_null() {
        let ms = (st.cfg.poll_interval_minutes.clamp(1, 1440) as u32) * 60_000;
        unsafe {
            KillTimer(st.hwnd, TIMER_POLL);
            SetTimer(st.hwnd, TIMER_POLL, ms, null());
        }
    }
}

fn parse_hex_rgb(hex: &str) -> [u8; 3] {
    let clean = hex.trim().trim_start_matches('#');
    let rgb = u32::from_str_radix(clean, 16).unwrap_or(0x38BDF8);
    [((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8]
}

fn apply_configured_rgb_strip(st: &mut AppState) -> (bool, String) {
    let is_battery = st.cfg.rgb_strip_preset == "Battery";
    let colors: Vec<[u8; 3]> = if is_battery {
        let pct = st.active_dev.percentage.unwrap_or(50.0);
        let chg = st.active_dev.is_charging;
        st.last_battery_bar_key = Some((pct.round() as i32, chg));
        hidpp::compute_battery_bar_colors(pct, chg).to_vec()
    } else {
        let mut out = Vec::with_capacity(8);
        for i in 0..8 {
            let hx = st.cfg.rgb_strip_colors.get(i).map(String::as_str).unwrap_or("#38BDF8");
            out.push(parse_hex_rgb(hx));
        }
        out
    };
    let (ok, msg) = st.hidpp.set_rgb_per_led(&colors);
    if ok && is_battery {
        let pct = st.active_dev.percentage.unwrap_or(0.0).round() as i32;
        (true, format!("Battery Bar applied ({}%{})", pct, if st.active_dev.is_charging { ", charging" } else { "" }))
    } else {
        (ok, msg)
    }
}

fn maybe_update_battery_bar_rgb(st: &mut AppState) {
    if st.smoke_test
        || st.cfg.rgb_mode != "Strip"
        || !st.hid_snap.has_perkey_rgb
        || st.cfg.rgb_strip_preset != "Battery"
    {
        return;
    }
    if let Some(p) = st.active_dev.percentage {
        let key = (p.round() as i32, st.active_dev.is_charging);
        if st.last_battery_bar_key != Some(key) {
            let _ = apply_configured_rgb_strip(st);
        }
    }
}

fn handle_web_message(raw_json: &str) {
    let Ok(msg) = parse_json(raw_json) else { return; };
    let Some(cmd) = msg.get("cmd").and_then(|v| v.as_str()) else { return; };

    // Commands that run modal Win32 dialogs, external processes, or network I/O must not hold APP borrow
    // because modal loops / COM callbacks pump WM_TIMER / WM_PAINT and would re-enter APP.
    match cmd {
        "add_game" => {
            let hwnd = APP.with(|cell| cell.borrow().hwnd);
            if let Some(p) = pick_file_dialog(hwnd, false, "Select Game Executable (.exe)", &[("Executables", "*.exe")], "", "exe") {
                if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                    APP.with(|cell| {
                        let mut st = cell.borrow_mut();
                        if !st.cfg.auto_games.iter().any(|g| g.eq_ignore_ascii_case(fname)) {
                            st.cfg.auto_games.push(fname.to_string());
                            save_config(&st.cfg);
                        }
                        st.toast_msg = Some(format!("Added {} to Auto Game list", fname));
                        push_state_to_webview(&mut st);
                    });
                }
            }
            return;
        }
        "pick_mouse_icon" => {
            let (hwnd, slug) = APP.with(|cell| {
                let st = cell.borrow();
                (st.hwnd, st.active_dev.device.clone())
            });
            if let Some(p) = pick_file_dialog(
                hwnd,
                false,
                "Select Custom Mouse Icon",
                &[("Images", "*.png;*.jpg;*.jpeg;*.webp")],
                "",
                "png",
            ) {
                let norm = normalize_icon_slug(&slug);
                let dest = icons_dir().join(format!("{}.png", norm));
                let copied = fs::read(&p)
                    .ok()
                    .filter(|b| !b.is_empty() && b.len() <= 2_000_000)
                    .and_then(|bytes| {
                        if let Some(parent) = dest.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        fs::write(&dest, &bytes).ok()
                    })
                    .is_some();
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    if copied {
                        st.cached_icon_slug.clear();
                        st.cached_icon_url.clear();
                        st.toast_msg = Some("Custom mouse icon updated".into());
                    } else {
                        st.toast_msg = Some("Could not load icon (max 2 MB)".into());
                    }
                    push_state_to_webview(&mut st);
                });
            }
            return;
        }
        "export_cfg" => {
            let hwnd = APP.with(|cell| cell.borrow().hwnd);
            if let Some(p) = pick_file_dialog(hwnd, true, "Export Preferences", &[("JSON files", "*.json")], "mouse_battery_preferences.json", "json") {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    let txt = st.cfg.to_json_val().to_pretty_string() + "\n";
                    st.toast_msg = Some(if atomic_write_text(&p, &txt).is_ok() { "Preferences exported!".into() } else { "Export failed".into() });
                    push_state_to_webview(&mut st);
                });
            }
            return;
        }
        "import_cfg" => {
            let hwnd = APP.with(|cell| cell.borrow().hwnd);
            if let Some(p) = pick_file_dialog(hwnd, false, "Import Preferences", &[("JSON files", "*.json")], "", "json") {
                let raw = fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|r| parse_json(&r));
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    match raw.and_then(|v| validate_config(&v, &st.cfg, true)) {
                        Ok(next) => {
                            st.cfg = next;
                            save_config(&st.cfg);
                            sync_titlebar_theme(&st);
                            reset_poll_timer(&st);
                            refresh_battery_and_eval(&mut st, false, false, true, false);
                            st.toast_msg = Some("Preferences imported & validated!".into());
                        }
                        Err(err) => {
                            st.toast_msg = Some(format!("Rejected invalid config: {}", err));
                        }
                    }
                    push_state_to_webview(&mut st);
                });
            }
            return;
        }
        "check_update" => {
            let (hwnd, src) = APP.with(|cell| {
                let mut st = cell.borrow_mut();
                st.update_status = "Checking for updates...".into();
                push_state_to_webview(&mut st);
                (st.hwnd, st.cfg.update_source.clone())
            });
            let hwnd_val = hwnd as usize;
            thread::spawn(move || {
                let res = check_for_update(APP_VERSION, src.as_deref());
                if let Ok(mut guard) = MANUAL_CHECK_RESULT.lock() {
                    *guard = Some(res);
                }
                unsafe {
                    let target = hwnd_val as Hwnd;
                    if !target.is_null() && IsWindow(target) != 0 {
                        PostMessageW(target, WM_APP_UPDATE_CHECK_DONE, 0, 0);
                    }
                }
            });
            return;
        }
        "apply_update" => {
            let (hwnd, pending) = APP.with(|cell| {
                let st = cell.borrow();
                (st.hwnd, st.pending_update.clone())
            });
            let Some(upd) = pending else {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.toast_msg = Some("Click Check for Updates first.".into());
                    push_state_to_webview(&mut st);
                });
                return;
            };
            if upd.asset_url.is_empty() {
                if !upd.html_url.is_empty() {
                    open_url(hwnd, &upd.html_url);
                }
                return;
            }
            APP.with(|cell| {
                let mut st = cell.borrow_mut();
                st.update_status = "Downloading & verifying update...".into();
                push_state_to_webview(&mut st);
            });
            let hwnd_val = hwnd as usize;
            thread::spawn(move || {
                let res = download_and_apply_update(&upd.asset_url, &upd.expected_sha256);
                if let Ok(mut guard) = UPDATE_APPLY_RESULT.lock() {
                    *guard = Some(res);
                }
                unsafe {
                    let target = hwnd_val as Hwnd;
                    if !target.is_null() && IsWindow(target) != 0 {
                        PostMessageW(target, WM_APP_UPDATE_APPLY_DONE, 0, 0);
                    }
                }
            });
            return;
        }
        "lghub" => {
            let hwnd = APP.with(|cell| cell.borrow().hwnd);
            let ok = open_lghub(hwnd);
            APP.with(|cell| {
                let mut st = cell.borrow_mut();
                st.toast_msg = Some(if ok { "Launched Logitech G HUB".into() } else { "Logitech G HUB not found".into() });
                push_state_to_webview(&mut st);
            });
            return;
        }
        "open_folder" => {
            let hwnd = APP.with(|cell| cell.borrow().hwnd);
            let dir = data_dir();
            let _ = fs::create_dir_all(&dir);
            open_folder(hwnd, &dir);
            return;
        }
        "test_toast" => {
            let (hwnd, title, l1, l2, sound) = APP.with(|cell| {
                let mut st = cell.borrow_mut();
                let (title, l1, l2) = match st.active_dev.percentage {
                    Some(p) if st.active_dev.source != "None" => {
                        let pct = p.round() as i32;
                        (
                            format!("{} Battery: {}%", st.active_dev.display_name, pct),
                            format!("Estimated remaining: ~{}", st.time_left_str),
                            format!("Usage rate: {:.1}%/hr • Sound: {}", st.drain_rate, st.cfg.notification_sound),
                        )
                    }
                    _ => (
                        "Mouse Battery & Control".to_string(),
                        "Notifications are active".to_string(),
                        format!("Sound: {}", st.cfg.notification_sound),
                    ),
                };
                st.toast_msg = Some("Test notification sent!".into());
                push_state_to_webview(&mut st);
                (st.hwnd, title, l1, l2, st.cfg.notification_sound.clone())
            });
            let hwnd_val = hwnd as usize;
            thread::spawn(move || {
                if !send_windows_toast(&title, &l1, &l2, &sound) {
                    if let Ok(mut guard) = FALLBACK_BALLOON_DATA.lock() {
                        *guard = Some((title, l1));
                    }
                    unsafe {
                        let target = hwnd_val as Hwnd;
                        if !target.is_null() && IsWindow(target) != 0 {
                            PostMessageW(target, WM_APP_FALLBACK_BALLOON, 0, 0);
                        }
                    }
                }
            });
            return;
        }
        _ => {}
    }

    APP.with(|cell| {
        let mut st = cell.borrow_mut();
        match cmd {
            "ready" => {
                if !st.launch_captured {
                    if let Some(t0) = st.start_instant {
                        st.launch_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    }
                    st.launch_captured = true;
                }
                let hwnd = st.hwnd;
                let need_snap = !st.smoke_test && !st.hid_snap.connected;
                push_state_to_webview(&mut st);
                if need_snap {
                    spawn_async_hid_snapshot(hwnd);
                }
            }
            "refresh" => {
                let hwnd = st.hwnd;
                refresh_battery_and_eval(&mut st, false, true, true, false);
                if !st.smoke_test {
                    spawn_async_hid_snapshot(hwnd);
                    spawn_async_hid_battery_scan(hwnd);
                }
                st.toast_msg = Some("Refreshed battery status".into());
                push_state_to_webview(&mut st);
            }
            "unlock_matrix" => {
                let force = msg.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
                st.cfg.matrix_unlocked = true;
                let enter = force || st.cfg.theme != "Matrix";
                st.cfg.theme = if enter { "Matrix".into() } else { "Dark".into() };
                save_config(&st.cfg);
                sync_titlebar_theme(&st);
                sync_tray_icon(&mut st, false);
                st.toast_msg = Some(if enter {
                    "Wake up, Neo... Matrix theme unlocked!".into()
                } else {
                    "Switched back to Dark theme".into()
                });
                push_state_to_webview(&mut st);
            }
            "set_cfg" => {
                let key = msg.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let val = msg.get("value");
                match (key, val) {
                    ("theme", Some(v)) => {
                        if let Some(s) = v.as_str() {
                            st.cfg.theme = s.to_string();
                            if s == "Matrix" {
                                st.cfg.matrix_unlocked = true;
                            }
                            sync_titlebar_theme(&st);
                            sync_tray_icon(&mut st, false);
                        }
                    }
                    ("accent_mode", Some(v)) => if let Some(s) = v.as_str() { st.cfg.accent_mode = s.to_string(); },
                    ("language", Some(v)) => if let Some(s) = v.as_str() { st.cfg.language = s.to_string(); },
                    ("notification_sound", Some(v)) => if let Some(s) = v.as_str() { st.cfg.notification_sound = s.to_string(); },
                    ("evening_hour", Some(v)) => if let Some(n) = v.as_i64() { st.cfg.evening_hour = (n as i32).clamp(0, 23); },
                    ("low_battery_threshold", Some(v)) => if let Some(n) = v.as_f64() {
                        st.cfg.low_battery_threshold = n.clamp(st.cfg.critical_battery_threshold + 1.0, 100.0);
                        sync_tray_icon(&mut st, false);
                    },
                    ("critical_battery_threshold", Some(v)) => if let Some(n) = v.as_f64() {
                        st.cfg.critical_battery_threshold = n.clamp(1.0, st.cfg.low_battery_threshold - 1.0);
                        sync_tray_icon(&mut st, false);
                    },
                    ("cooldown_minutes", Some(v)) => if let Some(n) = v.as_i64() { st.cfg.cooldown_minutes = (n as i32).clamp(1, 1440); },
                    ("poll_interval_minutes", Some(v)) => if let Some(n) = v.as_i64() {
                        st.cfg.poll_interval_minutes = (n as i32).clamp(1, 1440);
                        reset_poll_timer(&st);
                    },
                    ("accel_mode", Some(v)) => if let Some(s) = v.as_str() {
                        st.cfg.accel_mode = s.to_string();
                        if s == "Off" { set_enhance_pointer_precision(false); }
                        else if s == "On" { set_enhance_pointer_precision(true); }
                        else { set_enhance_pointer_precision(!is_foreground_game(&st.cfg.auto_games)); }
                    },
                    _ => {}
                }
                save_config(&st.cfg);
                refresh_battery_and_eval(&mut st, false, false, false, false);
                push_state_to_webview(&mut st);
            }
            "toggle" => {
                match msg.get("key").and_then(|v| v.as_str()).unwrap_or("") {
                    "notifications_enabled" => st.cfg.notifications_enabled = !st.cfg.notifications_enabled,
                    "close_to_tray" => st.cfg.close_to_tray = !st.cfg.close_to_tray,
                    "start_minimized" => st.cfg.start_minimized = !st.cfg.start_minimized,
                    "complementary_accent" => st.cfg.complementary_accent = !st.cfg.complementary_accent,
                    "auto_fetch_mouse_icons" => st.cfg.auto_fetch_mouse_icons = !st.cfg.auto_fetch_mouse_icons,
                    "autostart" => {
                        let next = !st.autostart;
                        if set_autostart_enabled(next) { st.autostart = next; }
                    }
                    "swap_buttons" => {
                        let next = !st.swap_buttons;
                        set_swap_buttons(next);
                        st.swap_buttons = get_swap_buttons();
                    }
                    _ => {}
                }
                save_config(&st.cfg);
                push_state_to_webview(&mut st);
            }
            "remove_game" => {
                if let Some(name) = msg.get("name").and_then(|v| v.as_str()) {
                    st.cfg.auto_games.retain(|g| !g.eq_ignore_ascii_case(name));
                    save_config(&st.cfg);
                    st.toast_msg = Some(format!("Removed {} from Auto Game list", name));
                    push_state_to_webview(&mut st);
                }
            }
            "set_tab_order" => {
                if let Some(arr) = msg.get("order").and_then(|v| v.as_arr()) {
                    let next: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                    st.cfg.tab_order = normalize_tab_order(&next);
                    save_config(&st.cfg);
                    st.toast_msg = Some("Tab order saved".into());
                    push_state_to_webview(&mut st);
                }
            }
            "reset_tab_order" => {
                st.cfg.tab_order = normalize_tab_order(&[]);
                save_config(&st.cfg);
                st.toast_msg = Some("Tab order reset to default".into());
                push_state_to_webview(&mut st);
            }
            "select_device" => {
                if let Some(slug) = msg.get("slug").and_then(|v| v.as_str()) {
                    st.selected_slug = slug.to_string();
                    refresh_battery_and_eval(&mut st, false, false, false, false);
                    push_state_to_webview(&mut st);
                }
            }
            "hide_device" => {
                if let Some(slug) = msg.get("slug").and_then(|v| v.as_str()) {
                    if !st.cfg.hidden_devices.iter().any(|x| x == slug) {
                        st.cfg.hidden_devices.push(slug.to_string());
                        save_config(&st.cfg);
                    }
                    refresh_battery_and_eval(&mut st, false, false, false, false);
                    push_state_to_webview(&mut st);
                }
            }
            "restore_hidden" => {
                st.cfg.hidden_devices.clear();
                save_config(&st.cfg);
                refresh_battery_and_eval(&mut st, false, false, false, false);
                push_state_to_webview(&mut st);
            }
            "preset" => {
                if let Some(name) = msg.get("name").and_then(|v| v.as_str()) {
                    match name {
                        "gaming" => { set_pointer_speed(10); set_enhance_pointer_precision(false); set_wheel_scroll_lines(3); st.cfg.accel_mode = "Off".into(); }
                        "precision" => { set_pointer_speed(8); set_enhance_pointer_precision(false); set_wheel_scroll_lines(3); st.cfg.accel_mode = "Off".into(); }
                        "productivity" => { set_pointer_speed(14); set_enhance_pointer_precision(true); set_wheel_scroll_lines(6); st.cfg.accel_mode = "On".into(); }
                        _ => {}
                    }
                    save_config(&st.cfg);
                    read_os_mouse_state(&mut st);
                    st.toast_msg = Some(format!("Applied '{}' preset", name));
                    push_state_to_webview(&mut st);
                }
            }
            "mouse_spd" => {
                if let Some(v) = msg.get("value").and_then(|x| x.as_i64()) {
                    set_pointer_speed(v as i32);
                    read_os_mouse_state(&mut st);
                    push_state_to_webview(&mut st);
                }
            }
            "mouse_scr" => {
                if let Some(v) = msg.get("value").and_then(|x| x.as_i64()) {
                    set_wheel_scroll_lines(v as i32);
                    read_os_mouse_state(&mut st);
                    push_state_to_webview(&mut st);
                }
            }
            "hid_mode" => {
                let onboard = msg.get("mode").and_then(|v| v.as_str()) == Some("onboard");
                let ok = st.hidpp.set_onboard_mode(onboard);
                st.hid_snap = st.hidpp.read_snapshot();
                st.toast_msg = Some(if ok { format!("Mouse Mode: {}", if onboard { "Onboard" } else { "Host" }) } else { "HID++ mode switch unavailable".into() });
                push_state_to_webview(&mut st);
            }
            "hid_slot" => {
                if let Some(slot) = msg.get("slot").and_then(|v| v.as_i64()) {
                    let ok = st.hidpp.set_onboard_profile(slot as i32);
                    st.hid_snap = st.hidpp.read_snapshot();
                    st.toast_msg = Some(if ok { format!("Active Onboard Profile: Slot {}", slot) } else { "HID++ slot switch unavailable".into() });
                    push_state_to_webview(&mut st);
                }
            }
            "hid_dpi" => {
                if let Some(dpi) = msg.get("dpi").and_then(|v| v.as_i64()) {
                    let stage = msg.get("stage").and_then(|v| v.as_i64()).map(|n| n as usize);
                    let ok = st.hidpp.set_dpi(dpi as i32, stage);
                    st.hid_snap = st.hidpp.read_snapshot();
                    st.toast_msg = Some(if ok { format!("Hardware DPI set to {}", dpi) } else { "HID++ DPI unavailable".into() });
                    push_state_to_webview(&mut st);
                }
            }
            "hid_rate" => {
                if let Some(hz) = msg.get("hz").and_then(|v| v.as_i64()) {
                    let ok = st.hidpp.set_report_rate_hz(hz as i32);
                    if ok {
                        st.cfg.report_rate = format!("{} Hz", hz);
                        save_config(&st.cfg);
                    }
                    st.hid_snap = st.hidpp.read_snapshot();
                    st.toast_msg = Some(if ok { format!("Hardware Report Rate: {} Hz", hz) } else { "Switch to Host mode first to set rate".into() });
                    push_state_to_webview(&mut st);
                }
            }
            "hid_rgb" => {
                let mode = msg.get("mode").and_then(|v| v.as_str()).unwrap_or(&st.cfg.rgb_mode).to_string();
                if config::VALID_RGB_MODES.contains(&mode.as_str()) {
                    st.cfg.rgb_mode = mode.clone();
                }
                if let Some(hex_s) = msg.get("color").and_then(|v| v.as_str()) {
                    if config::is_valid_hex_color(hex_s) {
                        st.cfg.rgb_color = hex_s.to_ascii_uppercase();
                    }
                }
                if let Some(preset_s) = msg.get("preset").and_then(|v| v.as_str()) {
                    if config::VALID_RGB_STRIP_PRESETS.contains(&preset_s) {
                        st.cfg.rgb_strip_preset = preset_s.to_string();
                    }
                }
                if let Some(arr) = msg.get("strip_colors").and_then(|v| v.as_arr()) {
                    let mut parsed = Vec::with_capacity(8);
                    for item in arr.iter().take(8) {
                        if let Some(s) = item.as_str() {
                            if config::is_valid_hex_color(s) {
                                parsed.push(s.to_ascii_uppercase());
                            }
                        }
                    }
                    if parsed.len() == 8 {
                        st.cfg.rgb_strip_colors = parsed;
                    }
                }
                save_config(&st.cfg);

                let (_ok, diag) = if st.cfg.rgb_mode == "Strip" {
                    st.last_battery_bar_key = None;
                    apply_configured_rgb_strip(&mut st)
                } else {
                    st.last_battery_bar_key = None;
                    let [r, g, b] = parse_hex_rgb(&st.cfg.rgb_color);
                    let mode_str = st.cfg.rgb_mode.clone();
                    st.hidpp.set_rgb_mode(&mode_str, r, g, b)
                };
                st.toast_msg = Some(diag);
                push_state_to_webview(&mut st);
            }
            _ => {}
        }
    });
}

fn on_web_message(_sender: *mut c_void, args_ptr: *mut c_void) -> HResult {
    if args_ptr.is_null() {
        return 0;
    }
    unsafe {
        let args = args_ptr as ICoreWebView2WebMessageReceivedEventArgs;
        let mut json_w: *mut u16 = null_mut();
        let hr = ((*(*args)).get_web_message_as_json)(args, &mut json_w);
        if hr >= 0 && !json_w.is_null() {
            let mut len = 0usize;
            while *json_w.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(json_w, len));
            CoTaskMemFree(json_w as *mut c_void);
            handle_web_message(&s);
        }
    }
    0
}

fn on_ctrl_created(hr_ptr: *mut c_void, ctrl_ptr: *mut c_void) -> HResult {
    let err = hr_ptr as usize as i32;
    APP.with(|cell| {
        let mut st = cell.borrow_mut();
        st.wv2_creating = false;
        if err < 0 || ctrl_ptr.is_null() {
            st.wv2_last_hr = if err < 0 { err } else { -1 };
            unsafe { InvalidateRect(st.hwnd, null(), 1); }
            return;
        }
        unsafe {
            let ctrl = ctrl_ptr as ICoreWebView2Controller;
            com_add_ref(ctrl_ptr);
            st.wv2_ctrl = ctrl;

            let mut rc = Rect::default();
            GetClientRect(st.hwnd, &mut rc);
            ((*(*ctrl)).put_bounds)(ctrl, &rc);
            ((*(*ctrl)).put_is_visible)(ctrl, 1);

            let mut view: ICoreWebView2 = null_mut();
            if ((*(*ctrl)).get_core_webview2)(ctrl, &mut view) >= 0 && !view.is_null() {
                st.wv2_view = view;
                let mut settings: ICoreWebView2Settings = null_mut();
                if ((*(*view)).get_settings)(view, &mut settings) >= 0 && !settings.is_null() {
                    ((*(*settings)).put_are_default_context_menus_enabled)(settings, 0);
                    ((*(*settings)).put_are_dev_tools_enabled)(settings, 0);
                    ((*(*settings)).put_is_status_bar_enabled)(settings, 0);
                    ((*(*settings)).put_is_zoom_control_enabled)(settings, 0);
                    com_release(settings as *mut c_void);
                }

                let mh = new_com_callback(IID_MSG_HANDLER, on_web_message);
                if ((*(*view)).add_web_message_received)(view, mh, &mut st.msg_token) >= 0 {
                    st.has_msg_token = true;
                }
                com_release(mh);

                let html_w = to_wide(UI_HTML);
                ((*(*view)).navigate_to_string)(view, html_w.as_ptr());
            }
        }
    });
    0
}

fn on_env_created(hr_ptr: *mut c_void, env_ptr: *mut c_void) -> HResult {
    let err = hr_ptr as usize as i32;
    let next: Option<(Hwnd, ICoreWebView2Environment)> = APP.with(|cell| {
        let mut st = cell.borrow_mut();
        unsafe {
            if err < 0 || env_ptr.is_null() || IsWindow(st.hwnd) == 0 {
                st.wv2_creating = false;
                st.wv2_last_hr = if err < 0 { err } else { -1 };
                InvalidateRect(st.hwnd, null(), 1);
                return None;
            }
            com_add_ref(env_ptr);
            let env = env_ptr as ICoreWebView2Environment;
            st.wv2_env = env;
            Some((st.hwnd, env))
        }
    });
    if let Some((hwnd, env)) = next {
        unsafe {
            let ch = new_com_callback(IID_CTRL_HANDLER, on_ctrl_created);
            let hr = ((*(*env)).create_core_webview2_controller)(env, hwnd, ch);
            com_release(ch);
            if hr < 0 {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.wv2_creating = false;
                    st.wv2_last_hr = hr;
                });
                InvalidateRect(hwnd, null(), 1);
            }
        }
    }
    0
}

fn destroy_webview_host_detached() {
    let (hwnd, view, has_tok, tok, ctrl, env) = APP.with(|cell| {
        let mut st = cell.borrow_mut();
        let h = st.hwnd;
        let v = st.wv2_view;
        let ht = st.has_msg_token;
        let tk = st.msg_token;
        let c = st.wv2_ctrl;
        let e = st.wv2_env;
        st.wv2_view = null_mut();
        st.has_msg_token = false;
        st.wv2_ctrl = null_mut();
        st.wv2_env = null_mut();
        st.wv2_creating = false;
        (h, v, ht, tk, c, e)
    });
    unsafe {
        if !hwnd.is_null() {
            KillTimer(hwnd, TIMER_HID_FAST);
        }
        if !view.is_null() {
            if has_tok {
                ((*(*view)).remove_web_message_received)(view, tok);
            }
            com_release(view as *mut c_void);
        }
        if !ctrl.is_null() {
            ((*(*ctrl)).close)(ctrl);
            com_release(ctrl as *mut c_void);
        }
        if !env.is_null() {
            com_release(env as *mut c_void);
        }
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
    APP.with(|cell| measure_memory(&mut cell.borrow_mut()));
}

fn create_webview_host_detached() {
    let setup: Option<(Hwnd, CreateWv2EnvInternalFn)> = APP.with(|cell| {
        let mut st = cell.borrow_mut();
        if !st.wv2_view.is_null() || st.wv2_creating {
            return None;
        }
        let Some(dll) = find_embedded_browser_webview_dll() else {
            st.wv2_last_hr = 0x80070002u32 as i32;
            return None;
        };
        unsafe {
            if st.wv2_module.is_null() {
                let wdll = to_wide(&dll);
                st.wv2_module = LoadLibraryExW(wdll.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
            }
            if st.wv2_module.is_null() {
                st.wv2_last_hr = -1;
                return None;
            }
            let p = GetProcAddress(st.wv2_module, b"CreateWebViewEnvironmentWithOptionsInternal\0".as_ptr());
            if p.is_null() {
                st.wv2_last_hr = 0x8007007Fu32 as i32;
                return None;
            }
            st.wv2_creating = true;
            st.wv2_last_hr = 0;
            Some((st.hwnd, std::mem::transmute::<*const c_void, CreateWv2EnvInternalFn>(p)))
        }
    });

    let Some((hwnd, create_fn)) = setup else { return; };
    unsafe {
        SetTimer(hwnd, TIMER_HID_FAST, 350, null());
    }
    let base_udf = env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| env::temp_dir());
    let udf = base_udf.join("MouseBatteryControl_v3_WebView2");
    let _ = fs::create_dir_all(&udf);
    let udf_w = to_wide(&udf.to_string_lossy());
    unsafe {
        let eh = new_com_callback(IID_ENV_HANDLER, on_env_created);
        let hr = create_fn(1, 0, udf_w.as_ptr(), null_mut(), eh);
        com_release(eh);
        if hr < 0 {
            APP.with(|cell| {
                let mut st = cell.borrow_mut();
                st.wv2_creating = false;
                st.wv2_last_hr = hr;
            });
            InvalidateRect(hwnd, null(), 1);
        }
    }
}

unsafe fn show_tray_context_menu(hwnd: Hwnd) {
    let mut pt = Point::default();
    GetCursorPos(&mut pt);
    let menu = CreatePopupMenu();
    let s1 = to_wide("Open Dashboard & Settings");
    let s2 = to_wide("Refresh Now");
    let s3 = to_wide("Send Test Notification");
    let s4 = to_wide("Open Logitech G HUB");
    let s5 = to_wide("Quit");
    AppendMenuW(menu, MF_STRING, CMD_TRAY_OPEN, s1.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_TRAY_REFRESH, s2.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_TRAY_TEST, s3.as_ptr());
    AppendMenuW(menu, MF_STRING, CMD_TRAY_GHUB, s4.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, CMD_TRAY_EXIT, s5.as_ptr());
    SetForegroundWindow(hwnd);
    TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

unsafe extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_GETMINMAXINFO => {
            if lp != 0 {
                let mmi = &mut *(lp as *mut MinMaxInfo);
                let dpi = WINDOW_DPI.load(Ordering::Relaxed).max(96) as i32;
                mmi.pt_min_track_size.x = MulDiv(560, dpi, 96);
                mmi.pt_min_track_size.y = MulDiv(640, dpi, 96);
                return 0;
            }
            0
        }
        WM_SIZE => {
            APP.with(|cell| {
                let st = cell.borrow();
                if !st.wv2_ctrl.is_null() {
                    let rc = Rect {
                        left: 0,
                        top: 0,
                        right: (lp & 0xFFFF) as i16 as i32,
                        bottom: ((lp >> 16) & 0xFFFF) as i16 as i32,
                    };
                    ((*(*st.wv2_ctrl)).put_bounds)(st.wv2_ctrl, &rc);
                }
            });
            0
        }
        WM_PAINT => {
            let mut ps: PaintStruct = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = Rect::default();
            GetClientRect(hwnd, &mut rc);
            let bg = CreateSolidBrush(15 | (17 << 8) | (23 << 16));
            FillRect(hdc, &rc, bg);
            DeleteObject(bg);
            SetBkMode(hdc, 1);
            SetTextColor(hdc, 243 | (244 << 8) | (246 << 16));
            let hr = APP.with(|cell| cell.borrow().wv2_last_hr);
            let txt = if hr < 0 {
                format!("WebView2 initialization failed (HRESULT 0x{:08X}).", hr as u32)
            } else {
                format!("Loading Mouse Battery & Control v{}...", APP_VERSION)
            };
            let w = to_wide(&txt);
            DrawTextW(hdc, w.as_ptr(), -1, &mut rc, 0x01 | 0x04 | 0x10);
            EndPaint(hwnd, &ps);
            0
        }
        WM_TIMER => {
            APP.with(|cell| {
                let mut st = cell.borrow_mut();
                if wp == TIMER_TICK_1S {
                    st.idle_seconds = get_idle_seconds();
                    st.tick_counter = st.tick_counter.wrapping_add(1);
                    if st.idle_seconds < 15.0 {
                        st.pending_active_secs += 1.0;
                    }
                    if st.cfg.accel_mode == "Auto" {
                        let desired_accel = !is_foreground_game(&st.cfg.auto_games);
                        if st.last_game_accel_state != Some(desired_accel) {
                            set_enhance_pointer_precision(desired_accel);
                            st.last_game_accel_state = Some(desired_accel);
                        }
                    }
                    if !st.smoke_test && st.cfg.rgb_mode == "Strip" && st.hid_snap.has_perkey_rgb {
                        if st.idle_seconds >= 65.0 {
                            st.was_idle_for_rgb = true;
                        } else if st.was_idle_for_rgb && st.idle_seconds < 5.0 {
                            st.was_idle_for_rgb = false;
                            let _ = apply_configured_rgb_strip(&mut st);
                        }
                    }
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                        if st.tick_counter % 5 == 0 {
                            measure_memory(&mut st);
                        }
                        push_tick_to_webview(&st);
                    }
                } else if wp == TIMER_HID_FAST {
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() && st.hid_snap.connected {
                        if let Some((dpi_opt, prof_opt)) = st.hidpp.poll_fast_state() {
                            let mut changed = false;
                            if let Some(d) = dpi_opt {
                                if st.hid_snap.dpi != Some(d) {
                                    st.hid_snap.dpi = Some(d);
                                    changed = true;
                                }
                            }
                            if let Some(p) = prof_opt {
                                if st.hid_snap.onboard_profile != Some(p) {
                                    st.hid_snap.onboard_profile = Some(p);
                                    changed = true;
                                }
                            }
                            if changed {
                                push_state_to_webview(&mut st);
                            }
                        }
                    }
                } else if wp == TIMER_POLL {
                    refresh_battery_and_eval(&mut st, true, true, true, false);
                    maybe_update_battery_bar_rgb(&mut st);
                    if st.devices.is_empty() {
                        spawn_async_hid_battery_scan(hwnd);
                    }
                    let now_s = monitor::now_epoch_secs();
                    if now_s - st.last_bg_update_check_s >= 21600.0 {
                        st.last_bg_update_check_s = now_s;
                        spawn_background_update_check(hwnd, st.cfg.update_source.clone(), 0);
                    }
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                        push_state_to_webview(&mut st);
                    }
                }
            });
            0
        }
        WM_TRAYICON => {
            let ev = (lp & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                if IsWindowVisible(hwnd) != 0 {
                    destroy_webview_host_detached();
                    ShowWindow(hwnd, SW_HIDE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                    SetForegroundWindow(hwnd);
                    create_webview_host_detached();
                }
            } else if ev == WM_RBUTTONUP {
                show_tray_context_menu(hwnd);
            }
            0
        }
        WM_APP_SHOW => {
            ShowWindow(hwnd, SW_SHOW);
            SetForegroundWindow(hwnd);
            create_webview_host_detached();
            0
        }
        WM_APP_UPDATE_READY => {
            let ready = BG_UPDATE_RESULT.lock().ok().and_then(|mut g| g.take());
            if let Some(res) = ready {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.update_status = res.message.clone();
                    st.pending_update = Some(res);
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                        push_state_to_webview(&mut st);
                    }
                });
            }
            0
        }
        WM_APP_UPDATE_CHECK_DONE => {
            let done = MANUAL_CHECK_RESULT.lock().ok().and_then(|mut g| g.take());
            if let Some(res) = done {
                if res.status == "update_available" && res.asset_url.is_empty() && !res.html_url.is_empty() {
                    open_url(hwnd, &res.html_url);
                }
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.pending_update = if res.status == "update_available" { Some(res.clone()) } else { None };
                    st.update_status = res.message.clone();
                    st.toast_msg = Some(res.message);
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                        push_state_to_webview(&mut st);
                    }
                });
            }
            0
        }
        WM_APP_UPDATE_APPLY_DONE => {
            let res = UPDATE_APPLY_RESULT.lock().ok().and_then(|mut g| g.take());
            if let Some(outcome) = res {
                match outcome {
                    Ok(msg_str) => {
                        APP.with(|cell| {
                            let mut st = cell.borrow_mut();
                            st.update_status = msg_str.clone();
                            st.toast_msg = Some(msg_str);
                            if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                                push_state_to_webview(&mut st);
                            }
                        });
                        if !hwnd.is_null() {
                            DestroyWindow(hwnd);
                        }
                    }
                    Err(err_str) => {
                        APP.with(|cell| {
                            let mut st = cell.borrow_mut();
                            st.update_status = err_str.clone();
                            st.toast_msg = Some(err_str);
                            if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                                push_state_to_webview(&mut st);
                            }
                        });
                    }
                }
            }
            0
        }
        WM_APP_FALLBACK_BALLOON => {
            if let Some((title, body)) = FALLBACK_BALLOON_DATA.lock().ok().and_then(|mut g| g.take()) {
                APP.with(|cell| send_tray_balloon(&mut cell.borrow_mut(), &title, &body));
            }
            0
        }
        WM_APP_HID_SCAN_DONE => {
            if let Some(extra) = HID_SCAN_RESULT.lock().ok().and_then(|mut g| g.take()) {
                if !extra.is_empty() {
                    APP.with(|cell| {
                        let mut st = cell.borrow_mut();
                        let prev_src = st.active_dev.source.clone();
                        let prev_pct = st.active_dev.percentage;
                        let prev_pid = st.active_dev.product_id;
                        let prev_len = st.devices.len();
                        let filtered_extra: Vec<DeviceBattery> = extra
                            .into_iter()
                            .filter(|d| !st.cfg.hidden_devices.contains(&d.device))
                            .collect();
                        let merged = merge_device_batteries(std::mem::take(&mut st.devices), filtered_extra);
                        st.devices = merged;
                        select_active_device(&mut st);
                        let changed = st.devices.len() != prev_len
                            || st.active_dev.source != prev_src
                            || st.active_dev.percentage != prev_pct
                            || st.active_dev.product_id != prev_pid;
                        if changed {
                            eval_and_sync_state(&mut st, false, true);
                            if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                                push_state_to_webview(&mut st);
                            }
                        }
                    });
                }
            }
            0
        }
        WM_APP_HID_SNAP_READY => {
            if let Some(snap) = HID_SNAP_RESULT.lock().ok().and_then(|mut g| g.take()) {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.hid_snap = snap;
                    if st.hid_snap.connected && !st.hidpp.is_connected() {
                        let _ = st.hidpp.connect();
                    }
                    maybe_update_battery_bar_rgb(&mut st);
                    if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                        push_state_to_webview(&mut st);
                    }
                });
            }
            0
        }
        WM_COMMAND => {
            let cmd = wp & 0xFFFF;
            match cmd {
                CMD_TRAY_OPEN => {
                    ShowWindow(hwnd, SW_SHOW);
                    SetForegroundWindow(hwnd);
                    create_webview_host_detached();
                }
                CMD_TRAY_REFRESH => {
                    APP.with(|cell| {
                        let mut st = cell.borrow_mut();
                        refresh_battery_and_eval(&mut st, false, true, true, false);
                        if !st.smoke_test {
                            spawn_async_hid_snapshot(hwnd);
                            spawn_async_hid_battery_scan(hwnd);
                        }
                        if IsWindowVisible(hwnd) != 0 && !st.wv2_view.is_null() {
                            push_state_to_webview(&mut st);
                        }
                    });
                }
                CMD_TRAY_TEST => handle_web_message("{\"cmd\":\"test_toast\"}"),
                CMD_TRAY_GHUB => { open_lghub(hwnd); }
                CMD_TRAY_EXIT => {
                    destroy_webview_host_detached();
                    APP.with(|cell| sync_tray_icon(&mut cell.borrow_mut(), true));
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            let hide = APP.with(|cell| {
                let st = cell.borrow();
                !st.smoke_test && st.cfg.close_to_tray
            });
            destroy_webview_host_detached();
            if hide {
                ShowWindow(hwnd, SW_HIDE);
            } else {
                APP.with(|cell| sync_tray_icon(&mut cell.borrow_mut(), true));
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            destroy_webview_host_detached();
            APP.with(|cell| sync_tray_icon(&mut cell.borrow_mut(), true));
            PostQuitMessage(0);
            0
        }
        _ => {
            let tc = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
            if tc != 0 && msg == tc {
                APP.with(|cell| {
                    let mut st = cell.borrow_mut();
                    st.tray_added = false;
                    sync_tray_icon(&mut st, false);
                });
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
    }
}

fn main() {
    let start_instant = Instant::now();
    let smoke_test = env::args().any(|a| a == "--smoke-test");
    let after_update = env::args().any(|a| a == "--after-update");
    if !smoke_test {
        migrate_legacy_data_if_needed();
    }
    let first_run = !config::config_path().is_file();
    cleanup_old_update_artifacts();

    unsafe {
        CoInitializeEx(null_mut(), 2);
        let user32_name = to_wide("user32.dll");
        let u32_mod = GetModuleHandleW(user32_name.as_ptr());
        if !u32_mod.is_null() {
            let p_dpi = GetProcAddress(u32_mod, b"SetProcessDpiAwarenessContext\0".as_ptr());
            if !p_dpi.is_null() {
                let set_dpi: unsafe extern "system" fn(Handle) -> i32 = std::mem::transmute(p_dpi);
                set_dpi((-4isize) as Handle);
            }
        }
    }

    let cls_w = to_wide("MBC_v3_RustWebView2_Wnd");
    if !smoke_test {
        let mut existing = unsafe { FindWindowW(cls_w.as_ptr(), null()) };
        if after_update && !existing.is_null() {
            for _ in 0..80 {
                thread::sleep(Duration::from_millis(50));
                existing = unsafe { FindWindowW(cls_w.as_ptr(), null()) };
                if existing.is_null() {
                    break;
                }
            }
        }
        if !existing.is_null() {
            unsafe {
                PostMessageW(existing, WM_APP_SHOW, 0, 0);
                CoUninitialize();
            }
            return;
        }
    }

    let exe_bytes = env::current_exe().ok().and_then(|p| fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);

    APP.with(|cell| {
        let mut st = cell.borrow_mut();
        st.smoke_test = smoke_test;
        st.exe_bytes = exe_bytes;
        st.start_instant = Some(start_instant);
        st.cfg = load_config();
        if first_run && !smoke_test {
            save_config(&st.cfg);
        }
        st.alert_state = load_state();
        refresh_battery_and_eval(&mut st, false, true, true, false);
    });

    let hwnd = unsafe {
        let tc_name = to_wide("TaskbarCreated");
        WM_TASKBAR_CREATED.store(RegisterWindowMessageW(tc_name.as_ptr()), Ordering::Relaxed);

        let hinst = GetModuleHandleW(null());
        let app_ico = LoadIconW(hinst, 1usize as *const u16);
        let icon = if app_ico.is_null() { LoadIconW(null_mut(), 32512usize as *const u16) } else { app_ico };
        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            lpfn_wnd_proc: Some(wnd_proc),
            h_instance: hinst,
            h_icon: icon,
            h_icon_sm: icon,
            h_cursor: LoadCursorW(null_mut(), 32512usize as *const u16),
            lpsz_class_name: cls_w.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_THICKFRAME | WS_MAXIMIZEBOX;
        let mut dpi = 96i32;
        let user32_name = to_wide("user32.dll");
        let u32_mod = GetModuleHandleW(user32_name.as_ptr());
        if !u32_mod.is_null() {
            let p_sys = GetProcAddress(u32_mod, b"GetDpiForSystem\0".as_ptr());
            if !p_sys.is_null() {
                let get_dpi: unsafe extern "system" fn() -> u32 = std::mem::transmute(p_sys);
                dpi = (get_dpi() as i32).max(96);
            }
        }
        WINDOW_DPI.store(dpi as u32, Ordering::Relaxed);
        let mut wr = Rect {
            left: 0,
            top: 0,
            right: MulDiv(680, dpi, 96),
            bottom: MulDiv(820, dpi, 96),
        };
        AdjustWindowRectEx(&mut wr, style, 0, 0);
        let (wl, wt, wr_x, wb) = get_primary_work_area();
        let max_w = (wr_x - wl - 24).max(520);
        let max_h = (wb - wt - 24).max(580);
        let win_w = (wr.right - wr.left).min(max_w);
        let win_h = (wr.bottom - wr.top).min(max_h);
        let cx = wl + ((wr_x - wl) - win_w).max(0) / 2;
        let cy = wt + ((wb - wt) - win_h).max(0) / 2;

        let title = to_wide(&format!("Mouse Battery & Control v{}", APP_VERSION));
        CreateWindowExW(
            0,
            cls_w.as_ptr(),
            title.as_ptr(),
            style,
            if smoke_test { 5000 } else { cx },
            if smoke_test { 5000 } else { cy },
            win_w,
            win_h,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        )
    };

    APP.with(|cell| {
        let mut st = cell.borrow_mut();
        st.hwnd = hwnd;
        sync_titlebar_theme(&st);
        sync_tray_icon(&mut st, false);
    });

    if smoke_test {
        let dll = find_embedded_browser_webview_dll();
        let wv2_found = dll.is_some();
        let mut wv2_entry = false;
        if let Some(dpath) = dll {
            unsafe {
                let wd = to_wide(&dpath);
                let hm = LoadLibraryExW(wd.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
                if !hm.is_null() {
                    wv2_entry = !GetProcAddress(hm, b"CreateWebViewEnvironmentWithOptionsInternal\0".as_ptr()).is_null();
                    FreeLibrary(hm);
                }
            }
        }
        APP.with(|cell| {
            let mut st = cell.borrow_mut();
            measure_memory(&mut st);
            let pct = st.active_dev.percentage.unwrap_or(0.0);
            let line = format!(
                "{{\"variant\": \"MouseBatteryControl_v3_Rust_WebView2\", \"version\": \"{}\", \"exe_bytes\": {}, \"ws_kb\": {}, \"priv_kb\": {}, \"battery_pct\": {:.1}, \"samples\": {}, \"wv2_dll_found\": {}, \"wv2_entry_found\": {}, \"ok\": true}}",
                APP_VERSION, st.exe_bytes, st.ws_kb, st.priv_kb, pct, st.history.len(), wv2_found, wv2_entry
            );
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{}", line);
            let _ = out.flush();
            sync_tray_icon(&mut st, true);
        });
        unsafe { DestroyWindow(hwnd); }
    } else {
        let quiet_start = (!after_update && !first_run && APP.with(|cell| cell.borrow().cfg.start_minimized))
            || env::args().any(|a| a == "--minimized" || a == "--tray");
        if after_update {
            APP.with(|cell| {
                cell.borrow_mut().toast_msg = Some(format!("Updated to v{}!", APP_VERSION));
            });
        }
        if !quiet_start {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNORMAL);
                UpdateWindow(hwnd);
            }
            create_webview_host_detached();
        }
        let bg_src = APP.with(|cell| {
            let mut st = cell.borrow_mut();
            reset_poll_timer(&st);
            st.last_bg_update_check_s = monitor::now_epoch_secs();
            st.cfg.update_source.clone()
        });
        spawn_background_update_check(hwnd, bg_src, 3);
        spawn_async_hid_battery_scan(hwnd);
        unsafe {
            SetTimer(hwnd, TIMER_TICK_1S, 1000, null());
            let mut msg: Msg = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    APP.with(|cell| {
        let mut st = cell.borrow_mut();
        st.hidpp.close();
        if !st.wv2_module.is_null() {
            unsafe { FreeLibrary(st.wv2_module); }
            st.wv2_module = null_mut();
        }
    });
    unsafe { CoUninitialize(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_escapes() {
        let obj = JsonVal::Obj(vec![
            ("msg".into(), JsonVal::Str("hello \"world\"\nline2".into())),
            ("num".into(), JsonVal::Num(85.5)),
            ("ok".into(), JsonVal::Bool(true)),
        ]);
        let s = obj.to_compact_string();
        let parsed = parse_json(&s).expect("parse");
        assert_eq!(parsed.get("msg").and_then(|v| v.as_str()), Some("hello \"world\"\nline2"));
        assert_eq!(parsed.get("num").and_then(|v| v.as_f64()), Some(85.5));
        assert_eq!(parsed.get("ok").and_then(|v| v.as_bool()), Some(true));
    }

    #[test]
    fn config_strict_rejects_bad_evening_hour_and_nonnumeric_poll() {
        let base = AppConfig::default();
        let bad_hr = parse_json("{\"evening_hour\": 24}").unwrap();
        assert!(validate_config(&bad_hr, &base, true).is_err());

        let bad_poll = parse_json("{\"poll_interval_minutes\": \"five\"}").unwrap();
        assert!(validate_config(&bad_poll, &base, true).is_err());

        let bad_crit = parse_json("{\"low_battery_threshold\": 15, \"critical_battery_threshold\": 25}").unwrap();
        assert!(validate_config(&bad_crit, &base, true).is_err());
    }

    #[test]
    fn atomic_write_preserves_valid_content() {
        let tmp = env::temp_dir().join("mbc_rust_atomic_test.json");
        atomic_write_text(&tmp, "{\"ok\":true}\n").expect("write 1");
        atomic_write_text(&tmp, "{\"ok\":false}\n").expect("write 2");
        let got = fs::read_to_string(&tmp).expect("read");
        let _ = fs::remove_file(&tmp);
        assert_eq!(got, "{\"ok\":false}\n");
    }

    #[test]
    fn drain_rate_and_health_calculations() {
        let t1 = monitor::now_epoch_secs();
        let t0 = t1 - 7200.0;
        let hist = vec![
            HistoryRec { ts: "2026-11-20T10:00:00+00:00".into(), ts_sec: t0, device: "g502".into(), pct: 90.0, charging: false, rate_hz: Some(1000), active_s: None },
            HistoryRec { ts: "2026-11-20T12:00:00+00:00".into(), ts_sec: t1, device: "g502".into(), pct: 86.0, charging: false, rate_hz: Some(1000), active_s: Some(3600.0) },
        ];
        let (rate, learned, sess) = monitor::estimate_drain_rate("g502", &hist, 1.5, Some(1000));
        assert!(learned);
        assert_eq!(sess, 1);
        assert!((rate - 2.0).abs() < 0.05);

        let health = monitor::compute_battery_health("g502", &hist, 500, true);
        assert_eq!(health.status, "calibrating");
        assert!((health.charge_cycles - 0.04).abs() < 0.001);
    }

    #[test]
    fn version_ordering() {
        assert!(updater::parse_version("v3.0.5") > updater::parse_version("v3.0.4"));
        assert!(updater::parse_version("v3.0.4") > updater::parse_version("v3.0.3"));
        assert!(updater::parse_version("v3.0.3") > updater::parse_version("v3.0.2"));
        assert!(updater::parse_version("v3.0.2") > updater::parse_version("v3.0.1"));
        assert!(updater::parse_version("v3.0.1") > updater::parse_version("3.0.0"));
        assert_eq!(updater::parse_version("3.0.0"), updater::parse_version("v3.0.0"));
    }

    #[test]
    fn alert_eval_returns_toast_payload_with_cooldown() {
        let mut cfg = AppConfig::default();
        cfg.notifications_enabled = true;
        cfg.low_battery_threshold = 20.0;
        cfg.critical_battery_threshold = 10.0;
        cfg.cooldown_minutes = 60;
        let mut alerts = Vec::new();
        let dev = DeviceBattery {
            device: "g502x-plus".into(),
            display_name: "G502X PLUS".into(),
            percentage: Some(15.0),
            is_charging: false,
            source: "lghub".into(),
            connection: "LIGHTSPEED".into(),
            vendor_id: 0x046D,
            product_id: 0,
        };
        let ev1 = monitor::evaluate_device_at_hour(&dev, &cfg, &[], &mut alerts, Some(1000), true, 12.0);
        assert!(ev1.notified);
        assert!(ev1.toast_alert.is_some());
        let (title, _, _) = ev1.toast_alert.unwrap();
        assert!(title.contains("15%"));

        let ev2 = monitor::evaluate_device_at_hour(&dev, &cfg, &[], &mut alerts, Some(1000), true, 12.0);
        assert!(!ev2.notified);
        assert!(ev2.toast_alert.is_none());
    }

    #[test]
    fn merge_device_batteries_deduplicates_and_enriches_hidpp() {
        let base = vec![DeviceBattery {
            device: "g502x-plus".into(),
            display_name: "G502X PLUS".into(),
            percentage: None,
            is_charging: false,
            source: "lghub".into(),
            connection: "lightspeed".into(),
            vendor_id: 0x046D,
            product_id: 0,
        }];
        let extra = vec![
            DeviceBattery {
                device: "g502x-plus".into(),
                display_name: "G502X PLUS".into(),
                percentage: Some(74.0),
                is_charging: true,
                source: "hidpp".into(),
                connection: "usb".into(),
                vendor_id: 0x046D,
                product_id: 0xC095,
            },
            DeviceBattery {
                device: "pro-x-superlight-2".into(),
                display_name: "PRO X SUPERLIGHT 2".into(),
                percentage: Some(91.0),
                is_charging: false,
                source: "hidpp".into(),
                connection: "lightspeed".into(),
                vendor_id: 0x046D,
                product_id: 0xC54D,
            },
        ];
        let merged = merge_device_batteries(base, extra);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].percentage, Some(74.0));
        assert!(merged[0].is_charging);
        assert_eq!(merged[0].product_id, 0xC095);
        assert_eq!(merged[1].device, "pro-x-superlight-2");
        assert_eq!(merged[1].percentage, Some(91.0));
    }

    #[test]
    fn json_malformed_surrogate_does_not_panic() {
        let v = parse_json("\"\\uD800\\u0041\"").expect("parse malformed surrogate");
        let s = v.as_str().unwrap();
        assert!(s.contains('\u{FFFD}'));
        assert!(s.ends_with('A'));
    }

    #[test]
    fn evaluate_device_handles_offline_charging_and_evening_hour() {
        let mut cfg = AppConfig::default();
        cfg.evening_hour = 22;
        let mut alert_state = Vec::new();
        let offline = DeviceBattery {
            device: String::new(),
            display_name: "No Mouse Detected".into(),
            percentage: None,
            is_charging: false,
            source: "None".into(),
            connection: "Not Connected".into(),
            vendor_id: 0x046D,
            product_id: 0,
        };
        let ev_off = monitor::evaluate_device_at_hour(&offline, &cfg, &[], &mut alert_state, None, false, 18.0);
        assert_eq!(ev_off.time_left_str, "--");
        assert_eq!(ev_off.evening_status, "unknown");
        assert!(ev_off.reason.is_none());

        let charging = DeviceBattery {
            device: "g502x-plus".into(),
            display_name: "G502X PLUS".into(),
            percentage: Some(40.0),
            is_charging: true,
            source: "lghub".into(),
            connection: "LIGHTSPEED (Charging via USB)".into(),
            vendor_id: 0x046D,
            product_id: 0,
        };
        let ev_chg = monitor::evaluate_device_at_hour(&charging, &cfg, &[], &mut alert_state, Some(1000), false, 18.0);
        assert_eq!(ev_chg.time_left_str, "Charging");
        assert_eq!(ev_chg.evening_status, "charging");
        assert!(ev_chg.reason.is_none());

        let dis = DeviceBattery {
            is_charging: false,
            percentage: Some(9.0),
            ..charging
        };
        // At 18:00 with evening_hour 22 (4h left) and usable 4% / 0.74%/hr > 4h if high? Force higher default drain or lower pct:
        cfg.default_drain_rate_pct_per_hour = 2.0;
        let dis2 = DeviceBattery {
            percentage: Some(30.0),
            source: "Custom".into(),
            ..dis
        };
        // Wait: (30 - 5) / 2.0 = 12.5h -> still past 22:00 at 18:00; with 10% -> (10-5)/2 = 2.5h < 4h!
        let dis_short = DeviceBattery {
            percentage: Some(12.0),
            source: "Custom".into(),
            ..dis2
        };
        // (12 - 5) / 2.0 = 3.5h < 4.0h until 22:00 at local_hour 18.0 (wait: low_battery_threshold is 20 so reason is "low" unless pct=25 & drain=10)
        let ev_wont = monitor::evaluate_device_at_hour(&dis_short, &cfg, &[], &mut alert_state, None, false, 18.0);
        assert_eq!(ev_wont.evening_status, "wont_last");

        cfg.default_drain_rate_pct_per_hour = 10.0;
        let dis_even = DeviceBattery {
            percentage: Some(25.0),
            ..dis_short
        };
        // (25 - 5) / 10.0 = 2.0h < 4.0h until 22:00, and pct 25 > low 20 -> reason == Some("evening")
        let ev_even = monitor::evaluate_device_at_hour(&dis_even, &cfg, &[], &mut alert_state, None, false, 18.0);
        assert_eq!(ev_even.evening_status, "wont_last");
        assert_eq!(ev_even.reason.as_deref(), Some("evening"));
    }

    #[test]
    fn history_append_records_live_changes_and_skips_offline_fallback() {
        let tmp = env::temp_dir().join("mbc_rust_hist_append_test.jsonl");
        let _ = fs::remove_file(&tmp);
        let mut hist = vec![HistoryRec {
            ts: "2026-11-21T19:00:00+00:00".into(),
            ts_sec: monitor::now_epoch_secs() - 20.0 * 86400.0,
            device: "g502x-plus".into(),
            pct: 91.0,
            charging: false,
            rate_hz: Some(1000),
            active_s: None,
        }];

        let mut dev = monitor::DeviceBattery {
            device: "g502x-plus".into(),
            display_name: "G502X PLUS".into(),
            percentage: Some(6.0),
            is_charging: false,
            source: "History".into(),
            connection: "lightspeed".into(),
            vendor_id: 0x046D,
            product_id: 0,
        };
        assert!(!monitor::append_history_to_path(&tmp, &dev, &mut hist, 30, 1000, 0.0));
        assert!(!tmp.exists());

        dev.source = "lghub".into();
        assert!(monitor::append_history_to_path(&tmp, &dev, &mut hist, 30, 1000, 0.0));
        assert_eq!(hist.last().map(|h| h.pct), Some(6.0));
        assert!(!monitor::append_history_to_path(&tmp, &dev, &mut hist, 30, 1000, 0.0));

        dev.percentage = Some(5.0);
        assert!(monitor::append_history_to_path(&tmp, &dev, &mut hist, 30, 1000, 0.0));
        assert_eq!(hist.last().map(|h| h.pct), Some(5.0));

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn tab_migration_and_matrix_easter_egg_flag() {
        let base = AppConfig::default();
        assert!(!base.matrix_unlocked);
        let migrated = config::normalize_tab_order(&[
            "Dashboard".into(),
            "Sync & Backup".into(),
            "Notifications".into(),
        ]);
        assert_eq!(migrated, vec!["Dashboard", "Settings", "Notifications", "Mouse Control"]);

        let mat = parse_json("{\"theme\":\"Matrix\"}").unwrap();
        let parsed = validate_config(&mat, &base, false).unwrap();
        assert!(parsed.matrix_unlocked);
    }

    #[test]
    fn updater_sha256_url_and_atomic_swap() {
        assert_eq!(
            updater::sha256_hex(b"abc").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            updater::split_https_url("https://github.com/Aleksa75/mouse-battery-control/releases/latest"),
            Some(("github.com".into(), "/Aleksa75/mouse-battery-control/releases/latest".into()))
        );
        assert!(updater::split_https_url("http://insecure.example/x").is_none());

        let sums = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef  other.exe\n\
                    4a5fb97e74ec162e31cb73701bd85128034a828f96d6790d3bbea39ecd5778cc *MouseBatteryControl.exe\n";
        assert_eq!(
            updater::parse_sha256_from_sums(sums, "MouseBatteryControl.exe").as_deref(),
            Some("4a5fb97e74ec162e31cb73701bd85128034a828f96d6790d3bbea39ecd5778cc")
        );

        let cur = env::temp_dir().join("mbc_swap_test.exe");
        let stg = env::temp_dir().join("mbc_swap_test.new.exe");
        fs::write(&cur, b"old-binary").unwrap();
        fs::write(&stg, b"new-binary").unwrap();
        let old = updater::swap_exe_files(&cur, &stg).expect("swap");
        assert_eq!(fs::read(&cur).unwrap(), b"new-binary");
        assert_eq!(fs::read(&old).unwrap(), b"old-binary");
        assert!(!stg.exists());
        let _ = fs::remove_file(&cur);
        let _ = fs::remove_file(&old);
    }

    #[test]
    fn history_downsampler_preserves_30_days_and_quiet_start_default() {
        assert!(AppConfig::default().start_minimized);

        let base_ts = 1_790_000_000.0_f64;
        let total = 30 * 24 * 12; // 8,640 5-minute samples across 30 days
        let mut records = Vec::with_capacity(total);
        for i in 0..total {
            let pct = 100.0 - ((i % 100) as f64);
            records.push(HistoryRec {
                ts: String::new(),
                ts_sec: base_ts + (i as f64) * 300.0,
                device: "g502x-plus".into(),
                pct,
                charging: false,
                rate_hz: Some(1000),
                active_s: None,
            });
        }
        let refs: Vec<&HistoryRec> = records.iter().collect();
        let ds = downsample_history_for_ui(&refs);
        assert!(ds.len() <= 1200);
        assert_eq!(ds.first().unwrap().ts_sec, records.first().unwrap().ts_sec);
        assert_eq!(ds.last().unwrap().ts_sec, records.last().unwrap().ts_sec);
        let cutoff_24h = records.last().unwrap().ts_sec - 86400.0;
        let recent_cnt = ds.iter().filter(|h| h.ts_sec >= cutoff_24h).count();
        assert!(recent_cnt >= 280);
    }

    #[test]
    fn appdata_migration_copies_and_merges_without_data_loss() {
        let root = env::temp_dir().join("mbc_appdata_migration_test");
        let _ = fs::remove_dir_all(&root);
        let leg = root.join("legacy_downloads");
        let tgt = root.join("appdata_target");
        fs::create_dir_all(leg.join("icons")).unwrap();

        fs::write(leg.join("config.json"), "{\"theme\":\"Light\"}\n").unwrap();
        fs::write(leg.join("state.json"), "{\"g502\":{\"last_pct\":18}}\n").unwrap();
        fs::write(leg.join("icons").join("g502x_plus.png"), b"pngdata").unwrap();
        let h_old = "{\"ts\":\"2026-12-01T10:00:00+00:00\",\"device\":\"g502\",\"pct\":80}\n\
                     {\"ts\":\"2026-12-02T10:00:00+00:00\",\"device\":\"g502\",\"pct\":70}\n";
        fs::write(leg.join("history.jsonl"), h_old).unwrap();

        // Simulate target already having one overlapping sample + one newer sample
        fs::create_dir_all(&tgt).unwrap();
        let h_cur = "{\"ts\":\"2026-12-02T10:00:00+00:00\",\"device\":\"g502\",\"pct\":70}\n\
                     {\"ts\":\"2026-12-14T12:00:00+00:00\",\"device\":\"g502\",\"pct\":50}\n";
        fs::write(tgt.join("history.jsonl"), h_cur).unwrap();

        config::migrate_legacy_data_from(&leg, &tgt);

        assert_eq!(fs::read_to_string(tgt.join("config.json")).unwrap(), "{\"theme\":\"Light\"}\n");
        assert_eq!(fs::read_to_string(tgt.join("state.json")).unwrap(), "{\"g502\":{\"last_pct\":18}}\n");
        assert_eq!(fs::read(tgt.join("icons").join("g502x_plus.png")).unwrap(), b"pngdata");

        let merged = fs::read_to_string(tgt.join("history.jsonl")).unwrap();
        let lines: Vec<&str> = merged.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("2026-12-01T10:00:00+00:00"));
        assert!(lines[1].contains("2026-12-02T10:00:00+00:00"));
        assert!(lines[2].contains("2026-12-14T12:00:00+00:00"));
        assert!(tgt.join(".migrated_dirs").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hidpp_8071_effect_payload_encoding() {
        let off = hidpp::build_8071_effect_params(0, 0, 0x0000, 0xFF, 0x00, 0x00, 0, 100, true);
        assert_eq!(off[0], 0);
        assert_eq!(off[1], 0);
        assert_eq!(off[12], 1);

        let st_red = hidpp::build_8071_effect_params(0, 1, 0x0001, 0xFF, 0x00, 0x00, 0, 100, true);
        assert_eq!(&st_red[0..6], &[0, 1, 0xFF, 0x00, 0x00, 0x02]);
        assert_eq!(st_red[12], 1);

        let st_blk = hidpp::build_8071_effect_params(0, 1, 0x0001, 0, 0, 0, 0, 100, true);
        assert_eq!(st_blk[5], 0x00);

        let br = hidpp::build_8071_effect_params(0, 2, 0x000A, 0x00, 0x80, 0xFF, 3000, 100, true);
        assert_eq!(&br[0..9], &[0, 2, 0x00, 0x80, 0xFF, 0x0B, 0xB8, 0x00, 0x64]);
        assert_eq!(br[12], 1);

        let cyc = hidpp::build_8071_effect_params(0, 3, 0x0003, 0, 0, 0, 5000, 100, true);
        assert_eq!(&cyc[7..10], &[0x13, 0x88, 0x64]);
        assert_eq!(cyc[12], 1);

        let cyc_sat = hidpp::build_8071_effect_params(0, 3, 0x0015, 0, 0, 0, 5000, 80, true);
        assert_eq!(cyc_sat[3], 0xFF);
        assert_eq!(&cyc_sat[8..11], &[0x13, 0x88, 80]);
        assert_eq!(cyc_sat[12], 1);
    }

    #[test]
    fn hidpp_8081_bitmap_and_battery_bar_mapping() {
        let mut bm = [0u8; 14];
        bm[0] = 0xFF;
        bm[1] = 0x01;
        // Skip zone 0 on page 0 -> should yield 1..=8
        assert_eq!(hidpp::parse_8081_bitmap_page(0, &bm), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(hidpp::G502X_VISUAL_TO_ZONE, [3, 4, 5, 6, 7, 2, 8, 1]);

        let low = hidpp::compute_battery_bar_colors(10.0, false);
        assert_eq!(low[0], [255, 32, 32]);
        assert_eq!(low[1], [0, 0, 0]);

        let mid = hidpp::compute_battery_bar_colors(30.0, false);
        assert_eq!(mid[0], [255, 165, 0]);
        assert_eq!(mid[2], [255, 165, 0]);
        assert_eq!(mid[3], [0, 0, 0]);

        let high = hidpp::compute_battery_bar_colors(100.0, false);
        assert!(high.iter().all(|&c| c == [34, 215, 96]));

        let chg = hidpp::compute_battery_bar_colors(50.0, true);
        assert_eq!(chg[0], [0, 200, 255]);
        assert_eq!(chg[3], [110, 235, 255]);
        assert_eq!(chg[4], [0, 0, 0]);
    }

    #[test]
    fn config_persists_rgb_mode_and_strip_colors() {
        let base = AppConfig::default();
        assert_eq!(base.rgb_mode, "Fixed");
        assert_eq!(base.rgb_color, "#38BDF8");
        assert_eq!(base.rgb_strip_colors.len(), 8);

        let raw = parse_json(
            "{\"rgb_mode\":\"Strip\",\"rgb_color\":\"#ff0080\",\"rgb_strip_preset\":\"Battery\",\
              \"rgb_strip_colors\":[\"#ff0000\",\"#ff8800\",\"#ffff00\",\"#00ff00\",\"#00ffff\",\"#0088ff\",\"#8800ff\",\"#ff00ff\"]}"
        ).unwrap();
        let cfg = validate_config(&raw, &base, true).expect("valid rgb config");
        assert_eq!(cfg.rgb_mode, "Strip");
        assert_eq!(cfg.rgb_color, "#FF0080");
        assert_eq!(cfg.rgb_strip_preset, "Battery");
        assert_eq!(cfg.rgb_strip_colors[0], "#FF0000");

        let bad = parse_json("{\"rgb_color\":\"not-a-color\"}").unwrap();
        assert!(validate_config(&bad, &base, true).is_err());
    }
}
