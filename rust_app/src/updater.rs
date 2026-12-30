use std::env;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use crate::config::exe_dir;
use crate::json::parse_json;
use crate::mouse::to_wide;

pub const APP_VERSION: &str = "3.0.5";

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x00800000;
const INTERNET_DEFAULT_HTTPS_PORT: u16 = 443;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x20000000;
const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
const MAX_DOWNLOAD_BYTES: usize = 50 * 1024 * 1024;

#[link(name = "kernel32")]
extern "system" {
    fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    fn GetCurrentProcessId() -> u32;
}

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(ua: *const u16, access_type: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> *mut c_void;
    fn WinHttpSetTimeouts(internet: *mut c_void, resolve_ms: i32, connect_ms: i32, send_ms: i32, recv_ms: i32) -> i32;
    fn WinHttpConnect(sess: *mut c_void, server: *const u16, port: u16, res: u32) -> *mut c_void;
    fn WinHttpOpenRequest(conn: *mut c_void, verb: *const u16, obj: *const u16, ver: *const u16, ref_p: *const u16, acc: *const *const u16, flags: u32) -> *mut c_void;
    fn WinHttpSendRequest(req: *mut c_void, hdrs: *const u16, hdr_len: u32, opt: *const c_void, opt_len: u32, total: u32, ctx: usize) -> i32;
    fn WinHttpReceiveResponse(req: *mut c_void, res: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(req: *mut c_void, level: u32, name: *const u16, buf: *mut c_void, len: *mut u32, idx: *mut u32) -> i32;
    fn WinHttpQueryDataAvailable(req: *mut c_void, avail: *mut u32) -> i32;
    fn WinHttpReadData(req: *mut c_void, buf: *mut u8, to_read: u32, read: *mut u32) -> i32;
    fn WinHttpCloseHandle(h: *mut c_void) -> i32;
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptOpenAlgorithmProvider(alg: *mut *mut c_void, id: *const u16, imp: *const u16, flags: u32) -> i32;
    fn BCryptCloseAlgorithmProvider(alg: *mut c_void, flags: u32) -> i32;
    fn BCryptCreateHash(alg: *mut c_void, hash: *mut *mut c_void, obj: *mut u8, obj_len: u32, sec: *const u8, sec_len: u32, flags: u32) -> i32;
    fn BCryptHashData(hash: *mut c_void, input: *const u8, in_len: u32, flags: u32) -> i32;
    fn BCryptFinishHash(hash: *mut c_void, out: *mut u8, out_len: u32, flags: u32) -> i32;
    fn BCryptDestroyHash(hash: *mut c_void) -> i32;
}

pub fn sha256_hex(data: &[u8]) -> Option<String> {
    unsafe {
        let alg_id = to_wide("SHA256");
        let mut h_alg: *mut c_void = null_mut();
        if BCryptOpenAlgorithmProvider(&mut h_alg, alg_id.as_ptr(), null(), 0) < 0 || h_alg.is_null() {
            return None;
        }
        let mut h_hash: *mut c_void = null_mut();
        let ok = if BCryptCreateHash(h_alg, &mut h_hash, null_mut(), 0, null(), 0, 0) >= 0 && !h_hash.is_null() {
            let mut digest = [0u8; 32];
            let res = if BCryptHashData(h_hash, data.as_ptr(), data.len() as u32, 0) >= 0
                && BCryptFinishHash(h_hash, digest.as_mut_ptr(), 32, 0) >= 0
            {
                let mut s = String::with_capacity(64);
                for b in digest {
                    s.push_str(&format!("{:02x}", b));
                }
                Some(s)
            } else {
                None
            };
            BCryptDestroyHash(h_hash);
            res
        } else {
            None
        };
        BCryptCloseAlgorithmProvider(h_alg, 0);
        ok
    }
}

pub fn parse_sha256_hex(raw: &str) -> Option<String> {
    let clean = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim())
        .to_ascii_lowercase();
    if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(clean)
    } else {
        None
    }
}

pub fn parse_sha256_from_sums(text: &str, target_filename: &str) -> Option<String> {
    let target_lower = target_filename.to_ascii_lowercase();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hex_part) = parts.next().and_then(parse_sha256_hex) else {
            continue;
        };
        let rest = parts.next().unwrap_or("").trim().trim_start_matches('*');
        if rest.is_empty() {
            return Some(hex_part);
        }
        let fname = Path::new(rest)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(rest)
            .to_ascii_lowercase();
        if fname == target_lower {
            return Some(hex_part);
        }
    }
    None
}

pub fn split_https_url(url: &str) -> Option<(String, String)> {
    let t = url.trim();
    if t.len() < 9 || !t.get(..8)?.eq_ignore_ascii_case("https://") {
        return None;
    }
    let rest = &t[8..];
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains('@') || host.contains('\\') {
        return None;
    }
    Some((host.to_string(), path.to_string()))
}

fn https_get(host: &str, path: &str, accept: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    unsafe {
        let ua = to_wide("MouseBatteryControl-Updater/3.0");
        let sess = WinHttpOpen(ua.as_ptr(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, null(), null(), 0);
        if sess.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        WinHttpSetTimeouts(sess, 10_000, 10_000, 15_000, 20_000);
        let whost = to_wide(host);
        let conn = WinHttpConnect(sess, whost.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0);
        if conn.is_null() {
            WinHttpCloseHandle(sess);
            return Err("WinHttpConnect failed".into());
        }
        let wverb = to_wide("GET");
        let wpath = to_wide(path);
        let req = WinHttpOpenRequest(conn, wverb.as_ptr(), wpath.as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE);
        let result = if req.is_null() {
            Err("WinHttpOpenRequest failed".into())
        } else {
            let hdr_str = format!("User-Agent: MouseBatteryControl-Updater/3.0\r\nAccept: {}\r\n", accept);
            let whdr = to_wide(&hdr_str);
            if WinHttpSendRequest(req, whdr.as_ptr(), whdr.len() as u32 - 1, null(), 0, 0, 0) != 0
                && WinHttpReceiveResponse(req, null_mut()) != 0
            {
                let mut status: u32 = 0;
                let mut slen: u32 = 4;
                let got_status = WinHttpQueryHeaders(
                    req,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    &mut status as *mut u32 as *mut c_void,
                    &mut slen,
                    null_mut(),
                );
                if got_status != 0 && status != 200 {
                    Err(format!("HTTPS request returned HTTP {}", status))
                } else {
                    let mut body = Vec::new();
                    let mut err_msg: Option<String> = None;
                    loop {
                        let mut avail = 0u32;
                        if WinHttpQueryDataAvailable(req, &mut avail) == 0 {
                            err_msg = Some("Connection interrupted while downloading.".into());
                            break;
                        }
                        if avail == 0 {
                            break;
                        }
                        if body.len().saturating_add(avail as usize) > max_bytes {
                            err_msg = Some("Download exceeds 50 MB size limit.".into());
                            break;
                        }
                        let mut chunk = vec![0u8; avail as usize];
                        let mut read_n = 0u32;
                        if WinHttpReadData(req, chunk.as_mut_ptr(), avail, &mut read_n) == 0 {
                            err_msg = Some("Connection interrupted while downloading.".into());
                            break;
                        }
                        if read_n == 0 {
                            break;
                        }
                        body.extend_from_slice(&chunk[..read_n as usize]);
                    }
                    if let Some(m) = err_msg { Err(m) } else { Ok(body) }
                }
            } else {
                Err("HTTPS request failed".into())
            }
        };
        if !req.is_null() {
            WinHttpCloseHandle(req);
        }
        WinHttpCloseHandle(conn);
        WinHttpCloseHandle(sess);
        result
    }
}

pub fn https_get_url(url: &str, accept: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let (host, path) = split_https_url(url).ok_or_else(|| "Only valid HTTPS update URLs are allowed.".to_string())?;
    https_get(&host, &path, accept, max_bytes)
}

pub fn parse_version(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let mut parts = [0u32; 3];
    for (i, tok) in clean.split('.').take(3).enumerate() {
        let digits: String = tok.chars().filter(|c| c.is_ascii_digit()).collect();
        parts[i] = digits.parse::<u32>().unwrap_or(0);
    }
    (parts[0], parts[1], parts[2])
}

#[derive(Clone, Debug)]
pub struct UpdateCheckResult {
    pub status: String, // "up_to_date" | "update_available" | "not_configured" | "error"
    pub latest_version: String,
    pub asset_url: String,
    pub html_url: String,
    pub expected_sha256: String,
    pub message: String,
}

fn err_result(msg: impl Into<String>) -> UpdateCheckResult {
    UpdateCheckResult {
        status: "error".into(),
        latest_version: String::new(),
        asset_url: String::new(),
        html_url: String::new(),
        expected_sha256: String::new(),
        message: msg.into(),
    }
}

pub fn check_for_update(current_ver: &str, source: Option<&str>) -> UpdateCheckResult {
    let Some(src) = source.map(str::trim).filter(|s| !s.is_empty()) else {
        return UpdateCheckResult {
            status: "not_configured".into(),
            latest_version: String::new(),
            asset_url: String::new(),
            html_url: String::new(),
            expected_sha256: String::new(),
            message: "No update source configured.".into(),
        };
    };

    if let Some(repo_raw) = src.strip_prefix("github:").or_else(|| src.strip_prefix("GITHUB:")) {
        let repo = repo_raw.trim_matches('/');
        let path = format!("/repos/{}/releases/latest", repo);
        let bytes = match https_get("api.github.com", &path, "application/vnd.github+json", 2 * 1024 * 1024) {
            Ok(b) => b,
            Err(e) => return err_result(format!("Update check failed: {}", e)),
        };
        let text = String::from_utf8_lossy(&bytes);
        let Ok(v) = parse_json(&text) else {
            return err_result("Invalid GitHub release JSON response.");
        };
        let tag = v
            .get("tag_name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim_start_matches(['v', 'V'])
            .to_string();
        if tag.is_empty() {
            let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or("No releases found");
            return err_result(msg);
        }
        let html_url = v
            .get("html_url")
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", repo));

        let assets = v.get("assets").and_then(|x| x.as_arr()).map(Vec::as_slice).unwrap_or(&[]);
        let exe_asset = assets
            .iter()
            .find(|a| {
                a.get("name")
                    .and_then(|n| n.as_str())
                    .map(|n| n.eq_ignore_ascii_case("MouseBatteryControl.exe"))
                    .unwrap_or(false)
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    a.get("name")
                        .and_then(|n| n.as_str())
                        .map(|n| n.to_ascii_lowercase().ends_with(".exe"))
                        .unwrap_or(false)
                })
            });

        let asset_name = exe_asset
            .and_then(|a| a.get("name").and_then(|n| n.as_str()))
            .unwrap_or("MouseBatteryControl.exe")
            .to_string();
        let asset_url = exe_asset
            .and_then(|a| a.get("browser_download_url").and_then(|u| u.as_str()))
            .unwrap_or("")
            .to_string();
        let mut expected_sha256 = exe_asset
            .and_then(|a| a.get("digest").and_then(|d| d.as_str()))
            .and_then(parse_sha256_hex)
            .unwrap_or_default();

        if parse_version(&tag) > parse_version(current_ver) {
            if expected_sha256.is_empty() && !asset_url.is_empty() {
                for a in assets {
                    let aname = a.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let alow = aname.to_ascii_lowercase();
                    if alow == "sha256sums.txt" || alow.ends_with(".sha256") || alow.ends_with(".sha256.txt") {
                        if let Some(surl) = a.get("browser_download_url").and_then(|u| u.as_str()) {
                            if let Ok(sb) = https_get_url(surl, "text/plain", 512 * 1024) {
                                let st = String::from_utf8_lossy(&sb);
                                if let Some(h) = parse_sha256_from_sums(&st, &asset_name) {
                                    expected_sha256 = h;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            return UpdateCheckResult {
                status: "update_available".into(),
                latest_version: tag.clone(),
                asset_url,
                html_url,
                expected_sha256,
                message: format!("Update v{} available! Click Install Update to apply automatically.", tag),
            };
        }
        return UpdateCheckResult {
            status: "up_to_date".into(),
            latest_version: tag,
            asset_url: String::new(),
            html_url,
            expected_sha256: String::new(),
            message: format!("Up to date (v{}).", current_ver),
        };
    }

    let local_manifest = Path::new(src).join("latest.json");
    if local_manifest.is_file() {
        if let Ok(raw) = fs::read_to_string(&local_manifest) {
            if let Ok(v) = parse_json(&raw) {
                let ver = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let raw_exe = v.get("exe_url").and_then(|x| x.as_str()).unwrap_or("MouseBatteryControl.exe");
                let exe_path = Path::new(raw_exe);
                let resolved = if exe_path.is_absolute() {
                    exe_path.to_path_buf()
                } else {
                    Path::new(src).join(exe_path)
                };
                let expected_sha256 = v
                    .get("sha256")
                    .and_then(|x| x.as_str())
                    .and_then(parse_sha256_hex)
                    .unwrap_or_default();
                if parse_version(&ver) > parse_version(current_ver) {
                    return UpdateCheckResult {
                        status: "update_available".into(),
                        latest_version: ver.clone(),
                        asset_url: resolved.to_string_lossy().to_string(),
                        html_url: src.to_string(),
                        expected_sha256,
                        message: format!("Update v{} found in local folder. Click Install Update.", ver),
                    };
                }
                return UpdateCheckResult {
                    status: "up_to_date".into(),
                    latest_version: ver,
                    asset_url: String::new(),
                    html_url: String::new(),
                    expected_sha256: String::new(),
                    message: format!("Up to date (v{}).", current_ver),
                };
            }
        }
    }

    UpdateCheckResult {
        status: "up_to_date".into(),
        latest_version: current_ver.to_string(),
        asset_url: String::new(),
        html_url: String::new(),
        expected_sha256: String::new(),
        message: format!("Running v{}.", current_ver),
    }
}

pub fn cleanup_old_update_artifacts() {
    let dir = exe_dir();
    let Ok(entries) = fs::read_dir(&dir) else { return; };
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else { continue; };
        let low = fname.to_ascii_lowercase();
        let is_old = (low.starts_with("mousebatterycontrol.old.") && low.ends_with(".exe"))
            || low == "mousebatterycontrol.exe.old"
            || low == "mousebatterycontrol.new.exe";
        if is_old {
            let _ = fs::remove_file(&p);
        }
    }
}

fn move_replace(src: &Path, dst: &Path) -> Result<(), String> {
    let src_w = to_wide(&src.to_string_lossy());
    let dst_w = to_wide(&dst.to_string_lossy());
    for attempt in 0..5 {
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        if attempt < 4 {
            thread::sleep(Duration::from_millis(25));
        }
    }
    Err(format!("Failed moving {} -> {}", src.display(), dst.display()))
}

pub fn swap_exe_files(current_exe: &Path, staged_new: &Path) -> Result<PathBuf, String> {
    let pid = unsafe { GetCurrentProcessId() };
    let stem = current_exe.file_stem().and_then(|s| s.to_str()).unwrap_or("MouseBatteryControl");
    let old_path = current_exe.with_file_name(format!("{}.old.{}.exe", stem, pid));
    let _ = fs::remove_file(&old_path);
    move_replace(current_exe, &old_path)?;
    if let Err(e) = move_replace(staged_new, current_exe) {
        let _ = move_replace(&old_path, current_exe);
        return Err(e);
    }
    Ok(old_path)
}

pub fn download_and_apply_update(asset_url: &str, expected_sha256: &str) -> Result<String, String> {
    let current_exe = env::current_exe().map_err(|e| format!("Failed locating current executable: {}", e))?;
    let is_remote = asset_url.trim().get(..8).map(|s| s.eq_ignore_ascii_case("https://")).unwrap_or(false);

    let expected = if is_remote {
        Some(parse_sha256_hex(expected_sha256).ok_or_else(|| {
            "Release asset is missing a SHA-256 checksum; refusing unverified download.".to_string()
        })?)
    } else {
        parse_sha256_hex(expected_sha256)
    };

    let bytes = if is_remote {
        https_get_url(asset_url, "application/octet-stream", MAX_DOWNLOAD_BYTES)?
    } else {
        fs::read(asset_url).map_err(|e| format!("Could not read local update file: {}", e))?
    };

    if bytes.len() < 4096 || &bytes[0..2] != b"MZ" {
        return Err("Downloaded file is not a valid Windows executable.".into());
    }

    if let Some(exp) = expected {
        let actual = sha256_hex(&bytes).ok_or_else(|| "SHA-256 verification failed.".to_string())?;
        if actual != exp {
            return Err("Update checksum mismatch — download aborted safely.".into());
        }
    }

    let app_dir = exe_dir();
    let staged_new = current_exe.with_file_name("MouseBatteryControl.new.exe");
    fs::write(&staged_new, &bytes).map_err(|e| format!("Failed writing staged update: {}", e))?;

    let old_path = match swap_exe_files(&current_exe, &staged_new) {
        Ok(p) => p,
        Err(e) => {
            let _ = fs::remove_file(&staged_new);
            return Err(e);
        }
    };

    match Command::new(&current_exe).arg("--after-update").current_dir(&app_dir).spawn() {
        Ok(_) => Ok("Update installed — restarting...".into()),
        Err(e) => {
            let _ = move_replace(&current_exe, &staged_new);
            let _ = move_replace(&old_path, &current_exe);
            let _ = fs::remove_file(&staged_new);
            Err(format!("Updated executable failed to start (rolled back): {}", e))
        }
    }
}
