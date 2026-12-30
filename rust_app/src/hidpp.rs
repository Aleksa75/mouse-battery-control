use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

pub type Handle = *mut c_void;

pub const LOGITECH_VID: u16 = 0x046D;
const HIDPP_LONG_REPORT_ID: u8 = 0x11;
const HIDPP_LONG_LEN: usize = 20;
const SW_ID: u8 = 0x0A;

const FEAT_FW_VERSION: u16 = 0x0003;
const FEAT_DEVICE_NAME: u16 = 0x0005;
const FEAT_BATTERY_STATUS: u16 = 0x1000;
const FEAT_UNIFIED_BATTERY: u16 = 0x1004;
const FEAT_ADJUSTABLE_DPI: u16 = 0x2201;
const FEAT_REPORT_RATE: u16 = 0x8060;
const FEAT_RGB_EFFECTS: u16 = 0x8071;
const FEAT_PERKEY_LIGHTING: u16 = 0x8081;
const FEAT_ONBOARD_PROFILES: u16 = 0x8100;

const DIGCF_PRESENT: u32 = 0x00000002;
const DIGCF_DEVICEINTERFACE: u32 = 0x00000010;
const GENERIC_READ: u32 = 0x80000000;
const GENERIC_WRITE: u32 = 0x40000000;
const FILE_SHARE_READ: u32 = 0x00000001;
const FILE_SHARE_WRITE: u32 = 0x00000002;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_OVERLAPPED: u32 = 0x40000000;
const INVALID_HANDLE: Handle = (-1isize) as Handle;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

#[repr(C)]
struct SpDeviceInterfaceData {
    cb_size: u32,
    interface_class_guid: Guid,
    flags: u32,
    reserved: usize,
}

#[repr(C)]
struct HiddAttributes {
    size: u32,
    vendor_id: u16,
    product_id: u16,
    version_number: u16,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: Handle,
}

#[link(name = "hid")]
extern "system" {
    fn HidD_GetHidGuid(hid_guid: *mut Guid);
    fn HidD_GetAttributes(hid_dev: Handle, attrs: *mut HiddAttributes) -> u8;
    fn HidD_GetPreparsedData(hid_dev: Handle, pp_data: *mut Handle) -> u8;
    fn HidD_FreePreparsedData(pp_data: Handle) -> u8;
    fn HidD_GetProductString(hid_dev: Handle, buf: *mut u16, buf_bytes: u32) -> u8;
    fn HidP_GetCaps(pp_data: Handle, caps_buf: *mut u16) -> i32;
}

#[link(name = "setupapi")]
extern "system" {
    fn SetupDiGetClassDevsW(class_guid: *const Guid, enumerator: *const u16, hwnd: Handle, flags: u32) -> Handle;
    fn SetupDiEnumDeviceInterfaces(info: Handle, dev_info: *mut c_void, guid: *const Guid, idx: u32, if_data: *mut SpDeviceInterfaceData) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(info: Handle, if_data: *const SpDeviceInterfaceData, detail: *mut u8, sz: u32, req_sz: *mut u32, dev_info: *mut c_void) -> i32;
    fn SetupDiDestroyDeviceInfoList(info: Handle) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(name: *const u16, access: u32, share: u32, sa: *mut c_void, disp: u32, flags: u32, tmpl: Handle) -> Handle;
    fn ReadFile(h: Handle, buf: *mut u8, to_read: u32, read: *mut u32, ov: *mut Overlapped) -> i32;
    fn WriteFile(h: Handle, buf: *const u8, to_write: u32, written: *mut u32, ov: *mut Overlapped) -> i32;
    fn CreateEventW(sa: *mut c_void, manual_reset: i32, initial: i32, name: *const u16) -> Handle;
    fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
    fn GetOverlappedResult(h: Handle, ov: *mut Overlapped, bytes: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(h: Handle, ov: *mut Overlapped) -> i32;
    fn CloseHandle(h: Handle) -> i32;
    fn GetLastError() -> u32;
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct HidInterfaceInfo {
    path_w: Vec<u16>,
    path_key: String,
    product_name: String,
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage: u16,
}

fn enumerate_logitech_hidpp_interfaces() -> Vec<HidInterfaceInfo> {
    let mut out = Vec::new();
    unsafe {
        let mut hid_guid = Guid::default();
        HidD_GetHidGuid(&mut hid_guid);
        let hinfo = SetupDiGetClassDevsW(&hid_guid, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if hinfo.is_null() || hinfo == INVALID_HANDLE {
            return out;
        }

        let mut idx = 0u32;
        loop {
            let mut if_data: SpDeviceInterfaceData = zeroed();
            if_data.cb_size = size_of::<SpDeviceInterfaceData>() as u32;
            if SetupDiEnumDeviceInterfaces(hinfo, null_mut(), &hid_guid, idx, &mut if_data) == 0 {
                break;
            }
            idx += 1;

            let mut req_sz = 0u32;
            SetupDiGetDeviceInterfaceDetailW(hinfo, &if_data, null_mut(), 0, &mut req_sz, null_mut());
            if req_sz <= 8 || req_sz > 4096 {
                continue;
            }
            let mut detail_buf = vec![0u8; req_sz as usize];
            // x64 SP_DEVICE_INTERFACE_DETAIL_DATA_W cbSize is 8 bytes
            detail_buf[0] = 8;
            if SetupDiGetDeviceInterfaceDetailW(
                hinfo,
                &if_data,
                detail_buf.as_mut_ptr(),
                req_sz,
                &mut req_sz,
                null_mut(),
            ) == 0
            {
                continue;
            }

            let path_u16_len = (detail_buf.len() - 4) / 2;
            let mut path_w = Vec::with_capacity(path_u16_len);
            for i in 0..path_u16_len {
                let code = u16::from_le_bytes([detail_buf[4 + i * 2], detail_buf[4 + i * 2 + 1]]);
                path_w.push(code);
                if code == 0 {
                    break;
                }
            }
            if path_w.last() != Some(&0) {
                path_w.push(0);
            }
            let path_key = String::from_utf16_lossy(&path_w[..path_w.len().saturating_sub(1)]);

            let h = CreateFileW(
                path_w.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null_mut(),
                OPEN_EXISTING,
                0,
                null_mut(),
            );
            if h.is_null() || h == INVALID_HANDLE {
                continue;
            }

            let mut attrs = HiddAttributes {
                size: size_of::<HiddAttributes>() as u32,
                vendor_id: 0,
                product_id: 0,
                version_number: 0,
            };
            let mut matched = false;
            let mut usage_page = 0u16;
            let mut usage = 0u16;
            let mut prod_name = String::new();

            if HidD_GetAttributes(h, &mut attrs) != 0 && attrs.vendor_id == LOGITECH_VID {
                let mut pp: Handle = null_mut();
                if HidD_GetPreparsedData(h, &mut pp) != 0 && !pp.is_null() {
                    let mut caps = [0u16; 64];
                    if HidP_GetCaps(pp, caps.as_mut_ptr()) >= 0 {
                        usage = caps[0];
                        usage_page = caps[1];
                        if usage_page >= 0xFF00 {
                            matched = true;
                        }
                    }
                    HidD_FreePreparsedData(pp);
                }
                if matched {
                    let mut pbuf = [0u16; 128];
                    if HidD_GetProductString(h, pbuf.as_mut_ptr(), (pbuf.len() * 2) as u32) != 0 {
                        let n = pbuf.iter().position(|&c| c == 0).unwrap_or(0);
                        prod_name = String::from_utf16_lossy(&pbuf[..n]).trim().to_string();
                    }
                }
            }
            CloseHandle(h);

            if matched {
                out.push(HidInterfaceInfo {
                    path_w,
                    path_key,
                    product_name: prod_name,
                    vendor_id: attrs.vendor_id,
                    product_id: attrs.product_id,
                    usage_page,
                    usage,
                });
            }
        }
        SetupDiDestroyDeviceInfoList(hinfo);
    }

    // Prefer usage == 2 (HID++ long reports) first
    out.sort_by_key(|i| if i.usage == 2 { 0 } else { 1 });
    out
}

fn open_overlapped_rw(path_w: &[u16]) -> Option<Handle> {
    let h = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if h.is_null() || h == INVALID_HANDLE {
        None
    } else {
        Some(h)
    }
}

fn write_packet_ov(h: Handle, pkt: &[u8; HIDPP_LONG_LEN], timeout_ms: u32) -> bool {
    unsafe {
        let ev = CreateEventW(null_mut(), 1, 0, null());
        if ev.is_null() {
            return false;
        }
        let mut ov: Overlapped = zeroed();
        ov.h_event = ev;
        let mut written = 0u32;
        let ok = WriteFile(h, pkt.as_ptr(), pkt.len() as u32, &mut written, &mut ov);
        let success = if ok != 0 {
            true
        } else if GetLastError() == 997 /*ERROR_IO_PENDING*/ {
            if WaitForSingleObject(ev, timeout_ms) == 0 {
                GetOverlappedResult(h, &mut ov, &mut written, 0) != 0
            } else {
                CancelIoEx(h, &mut ov);
                false
            }
        } else {
            false
        };
        CloseHandle(ev);
        success
    }
}

fn read_packet_ov(h: Handle, out: &mut [u8; HIDPP_LONG_LEN], timeout_ms: u32) -> Option<usize> {
    unsafe {
        let ev = CreateEventW(null_mut(), 1, 0, null());
        if ev.is_null() {
            return None;
        }
        let mut ov: Overlapped = zeroed();
        ov.h_event = ev;
        let mut read_n = 0u32;
        let ok = ReadFile(h, out.as_mut_ptr(), out.len() as u32, &mut read_n, &mut ov);
        let got = if ok != 0 {
            Some(read_n as usize)
        } else if GetLastError() == 997 {
            if WaitForSingleObject(ev, timeout_ms) == 0 && GetOverlappedResult(h, &mut ov, &mut read_n, 0) != 0 {
                Some(read_n as usize)
            } else {
                CancelIoEx(h, &mut ov);
                None
            }
        } else {
            None
        };
        CloseHandle(ev);
        got
    }
}

fn hidpp_request_probe(h: Handle, dev_idx: u8, feat_idx: u8, func_id: u8, params: &[u8], timeout_ms: u32) -> (Option<[u8; HIDPP_LONG_LEN]>, bool) {
    let mut pkt = [0u8; HIDPP_LONG_LEN];
    pkt[0] = HIDPP_LONG_REPORT_ID;
    pkt[1] = dev_idx;
    pkt[2] = feat_idx;
    pkt[3] = ((func_id & 0x0F) << 4) | SW_ID;
    for (i, &b) in params.iter().take(HIDPP_LONG_LEN - 4).enumerate() {
        pkt[4 + i] = b;
    }
    if !write_packet_ov(h, &pkt, timeout_ms) {
        return (None, false);
    }
    for _ in 0..5 {
        let mut resp = [0u8; HIDPP_LONG_LEN];
        let Some(n) = read_packet_ov(h, &mut resp, timeout_ms) else {
            return (None, false);
        };
        if n >= 4 && (resp[0] == 0x10 || resp[0] == 0x11) && resp[1] == dev_idx {
            if resp[2] == 0xFF || resp[2] == 0x8F {
                return (None, true);
            }
            if resp[2] == feat_idx && (resp[3] & 0x0F) == SW_ID {
                return (Some(resp), true);
            }
        }
    }
    (None, false)
}

fn hidpp_request(h: Handle, dev_idx: u8, feat_idx: u8, func_id: u8, params: &[u8], timeout_ms: u32) -> Option<[u8; HIDPP_LONG_LEN]> {
    hidpp_request_probe(h, dev_idx, feat_idx, func_id, params, timeout_ms).0
}

fn read_device_name_0005(h: Handle, dev_idx: u8) -> (Option<String>, Option<u8>) {
    let Some(look) = hidpp_request(h, dev_idx, 0x00, 0x00, &[(FEAT_DEVICE_NAME >> 8) as u8, FEAT_DEVICE_NAME as u8], 100) else {
        return (None, None);
    };
    if look[4] == 0 {
        return (None, None);
    }
    let name_idx = look[4];
    let dev_type = hidpp_request(h, dev_idx, name_idx, 0x02, &[], 100).map(|r| r[4]);
    let Some(cnt_r) = hidpp_request(h, dev_idx, name_idx, 0x00, &[], 100) else {
        return (None, dev_type);
    };
    let char_count = (cnt_r[4] as usize).min(64);
    if char_count == 0 {
        return (None, dev_type);
    }
    let mut buf = Vec::new();
    let mut offset = 0u8;
    while buf.len() < char_count && (offset as usize) < 64 {
        let Some(cr) = hidpp_request(h, dev_idx, name_idx, 0x01, &[offset], 100) else {
            break;
        };
        let chunk = &cr[4..HIDPP_LONG_LEN];
        buf.extend_from_slice(chunk);
        offset = offset.saturating_add(chunk.len() as u8);
    }
    let limit = buf.len().min(char_count);
    let end = buf[..limit].iter().position(|&b| b == 0).unwrap_or(limit);
    let s = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (if s.is_empty() { None } else { Some(s) }, dev_type)
}

#[derive(Clone, Debug)]
pub struct HidppDeviceReading {
    pub slug: String,
    pub display_name: String,
    pub pct: f64,
    pub is_charging: bool,
    pub connection: String,
    pub product_id: u16,
}

pub fn scan_hidpp_batteries() -> Vec<HidppDeviceReading> {
    let mut results = Vec::new();
    let mut seen_slugs = HashSet::new();
    let mut seen_paths = HashSet::new();
    let non_mouse_types: [u8; 12] = [0, 1, 2, 6, 7, 8, 9, 10, 11, 12, 13, 14];

    for info in enumerate_logitech_hidpp_interfaces() {
        if !seen_paths.insert(info.path_key.clone()) {
            continue;
        }
        let Some(h) = open_overlapped_rw(&info.path_w) else {
            continue;
        };
        let mut iface_alive = false;
        for &dev_idx in &[0xFFu8, 0x01, 0x02, 0x03, 0x04] {
            let mut pct: Option<u8> = None;
            let mut charging = false;

            let (ul_opt, saw_hidpp) = hidpp_request_probe(
                h,
                dev_idx,
                0x00,
                0x00,
                &[(FEAT_UNIFIED_BATTERY >> 8) as u8, FEAT_UNIFIED_BATTERY as u8],
                45,
            );
            iface_alive |= saw_hidpp;

            if let Some(ul) = ul_opt {
                if ul[4] != 0 {
                    if let Some(st) = hidpp_request(h, dev_idx, ul[4], 0x01, &[], 45) {
                        if st[4] <= 100 {
                            pct = Some(st[4]);
                            charging = matches!(st[6], 1 | 2 | 3);
                        }
                    }
                } else {
                    // Device answered 0x1004 lookup with "not supported" — fall back to legacy 0x1000.
                    if let Some(bl) = hidpp_request(h, dev_idx, 0x00, 0x00, &[(FEAT_BATTERY_STATUS >> 8) as u8, FEAT_BATTERY_STATUS as u8], 45) {
                        if bl[4] != 0 {
                            if let Some(st) = hidpp_request(h, dev_idx, bl[4], 0x00, &[], 45) {
                                if st[4] <= 100 {
                                    pct = Some(st[4]);
                                    charging = matches!(st[6], 1 | 2 | 3);
                                }
                            }
                        }
                    }
                }
            }
            if !iface_alive && dev_idx == 0x01 {
                break;
            }
            let Some(p) = pct else { continue; };
            let (hw_name, dev_type) = read_device_name_0005(h, dev_idx);
            if let Some(dt) = dev_type {
                if non_mouse_types.contains(&dt) {
                    continue;
                }
            }
            let disp = hw_name
                .or_else(|| if info.product_name.is_empty() { None } else { Some(info.product_name.clone()) })
                .unwrap_or_else(|| format!("Logitech HID++ Mouse ({:04X})", info.product_id));
            let slug: String = disp
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string();
            let final_slug = if slug.is_empty() {
                format!("hidpp-{:04x}-{}", info.product_id, dev_idx)
            } else {
                slug
            };
            if !seen_slugs.insert(final_slug.clone()) {
                continue;
            }
            results.push(HidppDeviceReading {
                slug: final_slug,
                display_name: disp.to_ascii_uppercase(),
                pct: p as f64,
                is_charging: charging,
                connection: if dev_idx == 0xFF { "usb" } else { "lightspeed" }.to_string(),
                product_id: info.product_id,
            });
            if dev_idx == 0xFF {
                break;
            }
        }
        unsafe { CloseHandle(h); }
    }
    results
}

pub const G502X_VISUAL_TO_ZONE: [u8; 8] = [3, 4, 5, 6, 7, 2, 8, 1];

#[derive(Clone, Debug, Default)]
pub struct RgbClusterInfo {
    pub index: u8,
    pub off_idx: Option<u8>,
    pub static_idx: Option<u8>,
    pub breathing_idx: Option<u8>,
    pub cycle_idx: Option<u8>,
    pub cycle_is_sat: bool,
    pub effect_count: u8,
}

pub fn parse_8081_bitmap_page(page: u8, bitmap14: &[u8]) -> Vec<u8> {
    let mut zones = Vec::new();
    let start_bit: usize = if page == 0 { 1 } else { 0 };
    for bit_in_page in start_bit..112 {
        let byte_idx = bit_in_page / 8;
        let bit_idx = bit_in_page % 8;
        if byte_idx >= bitmap14.len() {
            break;
        }
        if (bitmap14[byte_idx] & (1u8 << bit_idx)) != 0 {
            let zone_id = (page as u16) * 112 + (bit_in_page as u16);
            if zone_id <= 255 {
                zones.push(zone_id as u8);
            }
        }
    }
    zones
}

#[allow(clippy::too_many_arguments)]
pub fn build_8071_effect_params(
    cluster_idx: u8,
    effect_idx: u8,
    effect_id: u16,
    r: u8,
    g: u8,
    b: u8,
    period_ms: u16,
    brightness: u8,
    persist: bool,
) -> [u8; 16] {
    let mut data = [0u8; 16];
    data[0] = cluster_idx;
    data[1] = effect_idx;
    let br = brightness.clamp(1, 100);
    let per = period_ms.to_be_bytes();
    match effect_id {
        0x0000 => {}
        0x0001 => {
            data[2] = r;
            data[3] = g;
            data[4] = b;
            if r != 0 || g != 0 || b != 0 {
                data[5] = 0x02;
            }
        }
        0x000A => {
            data[2] = r;
            data[3] = g;
            data[4] = b;
            data[5] = per[0];
            data[6] = per[1];
            data[8] = br;
        }
        0x0003 => {
            data[7] = per[0];
            data[8] = per[1];
            data[9] = br;
        }
        0x0015 => {
            data[3] = 0xFF;
            data[8] = per[0];
            data[9] = per[1];
            data[10] = br;
        }
        _ => {}
    }
    data[12] = if persist { 0x01 } else { 0x00 };
    data
}

pub fn compute_battery_bar_colors(pct: f64, charging: bool) -> [[u8; 3]; 8] {
    let mut out = [[0u8; 3]; 8];
    let p = pct.clamp(0.0, 100.0);
    let lit = if p > 0.0 {
        ((p / 100.0) * 8.0).ceil().clamp(1.0, 8.0) as usize
    } else {
        1
    };
    if charging {
        for i in 0..lit {
            out[i] = if i == lit - 1 { [110, 235, 255] } else { [0, 200, 255] };
        }
    } else {
        let base = if p <= 15.0 {
            [255, 32, 32]
        } else if p <= 35.0 {
            [255, 165, 0]
        } else {
            [34, 215, 96]
        };
        for slot in out.iter_mut().take(lit) {
            *slot = base;
        }
    }
    out
}

#[derive(Default, Clone, Debug)]
pub struct HidppSnapshot {
    pub connected: bool,
    pub firmware: String,
    pub dpi: Option<i32>,
    pub report_rate_hz: Option<i32>,
    pub onboard_mode: Option<i32>, // 1 = Onboard, 2 = Host
    pub onboard_profile: Option<i32>,
    pub profile_count: i32,
    pub has_rgb: bool,
    pub has_perkey_rgb: bool,
    pub perkey_zone_count: usize,
}

pub struct HidppController {
    handle: Option<Handle>,
    dev_idx: u8,
    fw_feat: Option<u8>,
    dpi_feat: Option<u8>,
    rate_feat: Option<u8>,
    rgb_feat: Option<u8>,
    perkey_feat: Option<u8>,
    onboard_feat: Option<u8>,
    rgb_cluster_list: Vec<RgbClusterInfo>,
    perkey_zones: Vec<u8>,
    profile_count: i32,
    fast_poll_fails: u8,
}

impl Default for HidppController {
    fn default() -> Self {
        Self {
            handle: None,
            dev_idx: 0x01,
            fw_feat: None,
            dpi_feat: None,
            rate_feat: None,
            rgb_feat: None,
            perkey_feat: None,
            onboard_feat: None,
            rgb_cluster_list: Vec::new(),
            perkey_zones: Vec::new(),
            profile_count: 5,
            fast_poll_fails: 0,
        }
    }
}

impl Drop for HidppController {
    fn drop(&mut self) {
        self.close();
    }
}

impl HidppController {
    pub fn is_connected(&self) -> bool {
        self.handle.is_some()
    }

    pub fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe { CloseHandle(h); }
        }
    }

    pub fn connect(&mut self) -> bool {
        self.close();
        for info in enumerate_logitech_hidpp_interfaces() {
            let Some(h) = open_overlapped_rw(&info.path_w) else {
                continue;
            };
            let mut iface_alive = false;
            for &idx in &[0x01u8, 0xFF, 0x02] {
                let (dr_opt, saw_hidpp) = hidpp_request_probe(
                    h,
                    idx,
                    0x00,
                    0x00,
                    &[(FEAT_ADJUSTABLE_DPI >> 8) as u8, FEAT_ADJUSTABLE_DPI as u8],
                    45,
                );
                iface_alive |= saw_hidpp;
                if let Some(dr) = dr_opt {
                    if dr[4] != 0 {
                        self.handle = Some(h);
                        self.dev_idx = idx;
                        self.dpi_feat = Some(dr[4]);
                        self.rate_feat = hidpp_request(h, idx, 0x00, 0x00, &[(FEAT_REPORT_RATE >> 8) as u8, FEAT_REPORT_RATE as u8], 45)
                            .and_then(|r| if r[4] != 0 { Some(r[4]) } else { None });
                        self.rgb_feat = hidpp_request(h, idx, 0x00, 0x00, &[(FEAT_RGB_EFFECTS >> 8) as u8, FEAT_RGB_EFFECTS as u8], 45)
                            .and_then(|r| if r[4] != 0 { Some(r[4]) } else { None });
                        self.rgb_cluster_list.clear();
                        if let Some(rf) = self.rgb_feat {
                            if let Some(ci) = hidpp_request(h, idx, rf, 0x00, &[0xFF, 0xFF, 0x00], 45) {
                                let cluster_count = ci[6].min(4);
                                for c in 0..cluster_count {
                                    let mut info_c = RgbClusterInfo {
                                        index: c,
                                        ..Default::default()
                                    };
                                    if let Some(cl_r) = hidpp_request(h, idx, rf, 0x00, &[c, 0xFF], 45) {
                                        let eff_cnt = cl_r[8].min(16);
                                        info_c.effect_count = eff_cnt;
                                        for j in 0..eff_cnt {
                                            if let Some(ef_r) = hidpp_request(h, idx, rf, 0x00, &[c, j, 0x00, 0x00], 45) {
                                                let eff_id = ((ef_r[6] as u16) << 8) | (ef_r[7] as u16);
                                                match eff_id {
                                                    0x0000 => info_c.off_idx = Some(j),
                                                    0x0001 => info_c.static_idx = Some(j),
                                                    0x000A => info_c.breathing_idx = Some(j),
                                                    0x0003 => {
                                                        info_c.cycle_idx = Some(j);
                                                        info_c.cycle_is_sat = false;
                                                    }
                                                    0x0015 if info_c.cycle_idx.is_none() => {
                                                        info_c.cycle_idx = Some(j);
                                                        info_c.cycle_is_sat = true;
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }
                                    }
                                    self.rgb_cluster_list.push(info_c);
                                }
                            }
                        }
                        self.fw_feat = hidpp_request(h, idx, 0x00, 0x00, &[(FEAT_FW_VERSION >> 8) as u8, FEAT_FW_VERSION as u8], 45)
                            .and_then(|r| if r[4] != 0 { Some(r[4]) } else { None });
                        self.perkey_feat = hidpp_request(h, idx, 0x00, 0x00, &[(FEAT_PERKEY_LIGHTING >> 8) as u8, FEAT_PERKEY_LIGHTING as u8], 45)
                            .and_then(|r| if r[4] != 0 { Some(r[4]) } else { None });
                        self.perkey_zones.clear();
                        if let Some(pk) = self.perkey_feat {
                            for page in 0..3u8 {
                                if let Some(pr) = hidpp_request(h, idx, pk, 0x00, &[0x00, page, 0x00], 45) {
                                    self.perkey_zones.extend(parse_8081_bitmap_page(page, &pr[6..20]));
                                }
                            }
                            self.perkey_zones.sort_unstable();
                            self.perkey_zones.dedup();
                        }
                        self.onboard_feat = hidpp_request(h, idx, 0x00, 0x00, &[(FEAT_ONBOARD_PROFILES >> 8) as u8, FEAT_ONBOARD_PROFILES as u8], 45)
                            .and_then(|r| if r[4] != 0 { Some(r[4]) } else { None });
                        self.profile_count = 5;
                        if let Some(ob) = self.onboard_feat {
                            if let Some(desc) = hidpp_request(h, idx, ob, 0x00, &[], 45) {
                                if (1..=5).contains(&desc[7]) {
                                    self.profile_count = desc[7] as i32;
                                }
                            }
                        }
                        self.fast_poll_fails = 0;
                        return true;
                    }
                }
                if !iface_alive && idx == 0xFF {
                    break;
                }
            }
            unsafe { CloseHandle(h); }
        }
        false
    }

    fn req(&mut self, feat: Option<u8>, func_id: u8, params: &[u8]) -> Option<[u8; HIDPP_LONG_LEN]> {
        let f = feat?;
        if self.handle.is_none() && !self.connect() {
            return None;
        }
        let h = self.handle?;
        if let Some(r) = hidpp_request(h, self.dev_idx, f, func_id, params, 150) {
            return Some(r);
        }
        if self.connect() {
            let h2 = self.handle?;
            return hidpp_request(h2, self.dev_idx, f, func_id, params, 150);
        }
        None
    }

    fn req_with_wake_retry(&mut self, feat: Option<u8>, func_id: u8, params: &[u8]) -> Option<[u8; HIDPP_LONG_LEN]> {
        if let Some(r) = self.req(feat, func_id, params) {
            return Some(r);
        }
        thread::sleep(Duration::from_millis(70));
        self.req(feat, func_id, params)
    }

    pub fn read_snapshot(&mut self) -> HidppSnapshot {
        if self.handle.is_none() && !self.connect() {
            return HidppSnapshot::default();
        }
        self.fast_poll_fails = 0;
        let mut snap = HidppSnapshot {
            connected: false,
            profile_count: self.profile_count,
            has_rgb: self.rgb_feat.is_some() || self.perkey_feat.is_some(),
            has_perkey_rgb: self.perkey_feat.is_some() && !self.perkey_zones.is_empty(),
            perkey_zone_count: self.perkey_zones.len(),
            ..Default::default()
        };
        if let Some(cnt_r) = self.req(self.fw_feat, 0x00, &[]) {
            for i in 0..cnt_r[4].min(8) {
                if let Some(fr) = self.req(self.fw_feat, 0x01, &[i]) {
                    if fr[4] == 0 {
                        let build = ((fr[10] as u16) << 8) | (fr[11] as u16);
                        snap.firmware = format!("{:x}.{:x}.{:x}", fr[8], fr[9], build);
                        break;
                    }
                }
            }
        }
        if let Some(dr) = self.req(self.dpi_feat, 0x02, &[0x00]) {
            snap.dpi = Some((((dr[5] as i32) << 8) | (dr[6] as i32)).clamp(100, 25600));
        }
        if let Some(rr) = self.req(self.rate_feat, 0x01, &[]) {
            if rr[4] > 0 {
                snap.report_rate_hz = Some((1000 / rr[4] as i32).max(125));
            }
        }
        if let Some(mr) = self.req(self.onboard_feat, 0x02, &[]) {
            snap.onboard_mode = Some(mr[4] as i32);
        }
        if let Some(pr) = self.req(self.onboard_feat, 0x04, &[]) {
            let slot = ((pr[4] as i32) << 8) | (pr[5] as i32);
            snap.onboard_profile = Some(if (1..=self.profile_count).contains(&slot) { slot } else { 1 });
        }
        snap.connected = self.handle.is_some()
            && (!snap.firmware.is_empty()
                || snap.dpi.is_some()
                || snap.report_rate_hz.is_some()
                || snap.onboard_mode.is_some());
        snap
    }

    pub fn poll_fast_state(&mut self) -> Option<(Option<i32>, Option<i32>)> {
        if self.fast_poll_fails >= 3 {
            return None;
        }
        let h = self.handle?;
        let dpi = self.dpi_feat.and_then(|df| {
            hidpp_request(h, self.dev_idx, df, 0x02, &[0x00], 35)
                .map(|dr| (((dr[5] as i32) << 8) | (dr[6] as i32)).clamp(100, 25600))
        });
        let profile = self.onboard_feat.and_then(|ob| {
            hidpp_request(h, self.dev_idx, ob, 0x04, &[], 35).map(|pr| {
                let slot = ((pr[4] as i32) << 8) | (pr[5] as i32);
                if (1..=self.profile_count).contains(&slot) { slot } else { 1 }
            })
        });
        if dpi.is_none() && profile.is_none() {
            self.fast_poll_fails = self.fast_poll_fails.saturating_add(1);
            return None;
        }
        self.fast_poll_fails = 0;
        Some((dpi, profile))
    }

    pub fn set_dpi(&mut self, dpi: i32, stage_idx: Option<usize>) -> bool {
        let clamped = dpi.clamp(100, 25600);
        if let Some(si) = stage_idx {
            if self.onboard_feat.is_some() {
                let _ = self.req(self.onboard_feat, 0x0B, &[(si.min(4)) as u8]);
            }
        }
        self.req(self.dpi_feat, 0x03, &[0x00, ((clamped >> 8) & 0xFF) as u8, (clamped & 0xFF) as u8]).is_some()
    }

    pub fn set_onboard_mode(&mut self, onboard: bool) -> bool {
        self.req(self.onboard_feat, 0x01, &[if onboard { 0x01 } else { 0x02 }]).is_some()
    }

    pub fn set_onboard_profile(&mut self, slot: i32) -> bool {
        let c = slot.clamp(1, self.profile_count) as u8;
        self.req(self.onboard_feat, 0x03, &[0x00, c]).is_some()
    }

    pub fn set_report_rate_hz(&mut self, hz: i32) -> bool {
        let ms = match hz {
            1000 => 1,
            500 => 2,
            250 => 4,
            _ => 8,
        };
        self.req(self.rate_feat, 0x02, &[ms]).is_some()
    }

    pub fn set_rgb_mode(&mut self, mode: &str, r: u8, g: u8, b: u8) -> (bool, String) {
        if self.handle.is_none() && !self.connect() {
            return (false, "Mouse is asleep or not connected".into());
        }
        let Some(rf) = self.rgb_feat else {
            return (false, "Device does not expose 0x8071 LIGHTSYNC RGB".into());
        };
        let api_mode = if mode.starts_with("Off") { "Off" } else { mode };

        // Claim SW control with flags=6 (effect engine stays live until commit) & wake RGB power
        let claim6 = self.req_with_wake_retry(Some(rf), 0x05, &[0x01, 0x03, 0x06]).is_some();
        let _ = self.req(Some(rf), 0x08, &[0x01, 0x01]);

        let fallback_cluster = [RgbClusterInfo {
            index: 0,
            off_idx: Some(0),
            static_idx: Some(1),
            breathing_idx: Some(2),
            cycle_idx: Some(3),
            cycle_is_sat: false,
            effect_count: 4,
        }];
        let clusters: &[RgbClusterInfo] = if self.rgb_cluster_list.is_empty() {
            &fallback_cluster
        } else {
            &self.rgb_cluster_list
        };

        let mut applied = false;
        for cl in clusters.iter().cloned().collect::<Vec<_>>() {
            let (eff_idx, eff_id) = match api_mode {
                "Off" => {
                    if let Some(i) = cl.off_idx { (i, 0x0000u16) }
                    else if let Some(i) = cl.static_idx { (i, 0x0001u16) }
                    else { continue; }
                }
                "Fixed" => {
                    let Some(i) = cl.static_idx else { continue; };
                    (i, 0x0001u16)
                }
                "Breathing" => {
                    let Some(i) = cl.breathing_idx else { continue; };
                    (i, 0x000Au16)
                }
                "Cycle" => {
                    let Some(i) = cl.cycle_idx else { continue; };
                    (i, if cl.cycle_is_sat { 0x0015u16 } else { 0x0003u16 })
                }
                _ => {
                    if let Some(i) = cl.off_idx { (i, 0x0000u16) } else { continue; }
                }
            };
            let period_ms = if api_mode == "Breathing" { 3000 } else { 5000 };
            let (rr, gg, bb) = if api_mode == "Off" { (0, 0, 0) } else { (r, g, b) };
            let params = build_8071_effect_params(
                cl.index,
                eff_idx,
                eff_id,
                rr,
                gg,
                bb,
                period_ms,
                100,
                true,
            );
            if self.req_with_wake_retry(Some(rf), 0x01, &params).is_some() {
                applied = true;
            }
        }

        // Upgrade SW control from flags=6 to flags=5 after effect commit
        let _ = self.req(Some(rf), 0x05, &[0x01, 0x03, 0x05]);

        if applied || claim6 {
            let msg = match api_mode {
                "Off" => "RGB turned Off".to_string(),
                "Fixed" => format!("RGB set to Fixed (#{:02X}{:02X}{:02X})", r, g, b),
                "Breathing" => format!("RGB set to Breathing (#{:02X}{:02X}{:02X})", r, g, b),
                "Cycle" => "RGB set to Color Cycle".to_string(),
                _ => format!("RGB set to {}", api_mode),
            };
            (applied, msg)
        } else {
            (false, "Mouse did not respond (wiggle mouse to wake)".into())
        }
    }

    pub fn set_rgb_per_led(&mut self, visual_colors: &[[u8; 3]]) -> (bool, String) {
        if self.handle.is_none() && !self.connect() {
            return (false, "Mouse is asleep or not connected".into());
        }
        let Some(pk) = self.perkey_feat else {
            return (false, "Device does not expose 0x8081 per-LED RGB".into());
        };
        if self.perkey_zones.is_empty() {
            return (false, "No 0x8081 LED zones reported by mouse".into());
        }
        if visual_colors.is_empty() {
            return (false, "No LED colors provided".into());
        }

        if let Some(rf) = self.rgb_feat {
            let _ = self.req_with_wake_retry(Some(rf), 0x05, &[0x01, 0x03, 0x06]);
            let _ = self.req(Some(rf), 0x08, &[0x01, 0x01]);
            // Observed G502 X Plus per-key takeover prep sequence
            let prep1: [u8; 16] = [
                0xFF, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x20, 0x64, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
            ];
            let oor_slot = self.rgb_cluster_list.first().map(|c| c.effect_count).unwrap_or(4).max(4);
            let prep2: [u8; 16] = [
                0xFF, oor_slot, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
            ];
            let _ = self.req(Some(rf), 0x01, &prep1);
            let _ = self.req(Some(rf), 0x01, &prep2);
        }

        let is_g502x_strip = self.perkey_zones.as_slice() == [1, 2, 3, 4, 5, 6, 7, 8] && visual_colors.len() == 8;
        let mut pairs: Vec<(u8, [u8; 3])> = Vec::with_capacity(visual_colors.len());
        if is_g502x_strip {
            for (i, &col) in visual_colors.iter().enumerate() {
                pairs.push((G502X_VISUAL_TO_ZONE[i], col));
            }
        } else {
            for (i, &zid) in self.perkey_zones.iter().enumerate() {
                let col = visual_colors[i % visual_colors.len()];
                pairs.push((zid, col));
            }
        }

        let mut wrote_any = false;
        for chunk in pairs.chunks(4) {
            let mut pkt = [0u8; 16];
            for (ci, &(zid, rgb)) in chunk.iter().enumerate() {
                pkt[ci * 4] = zid;
                pkt[ci * 4 + 1] = rgb[0];
                pkt[ci * 4 + 2] = rgb[1];
                pkt[ci * 4 + 3] = rgb[2];
            }
            if self.req_with_wake_retry(Some(pk), 0x01, &pkt).is_some() {
                wrote_any = true;
            }
        }

        let frame_end = [0u8; 16];
        let mut committed = self.req(Some(pk), 0x07, &frame_end).is_some();
        if !committed {
            thread::sleep(Duration::from_millis(20));
            committed = self.req(Some(pk), 0x07, &frame_end).is_some();
        }

        if let Some(rf) = self.rgb_feat {
            let _ = self.req(Some(rf), 0x05, &[0x01, 0x03, 0x05]);
        }

        if wrote_any && committed {
            (true, "Applied 8-LED strip pattern".into())
        } else {
            (false, "Mouse did not respond (wiggle mouse to wake)".into())
        }
    }
}
