// What the ไลฟ์ tab can capture: screens, windows (with their handle for gfxcapture), cameras
// (DirectShow names from ffmpeg), microphones (WASAPI), and whether the card can encode with NVENC.
use crate::downloader::Tools;
use serde::Serialize;

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Devices {
    /// (ddagrab output index, "จอ 1 · 1920×1080")
    pub monitors: Vec<(u32, String)>,
    pub windows: Vec<String>,
    pub cameras: Vec<String>,
    pub mics: Vec<String>,
    pub nvenc: bool,
}

/// Video devices from `ffmpeg -list_devices true -f dshow -i dummy` (virtual cameras show as "none").
pub fn parse_dshow(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|l| l.trim_end().ends_with("(video)") || l.trim_end().ends_with("(none)"))
        .filter_map(|l| {
            let a = l.find('"')?;
            let b = l.rfind('"')?;
            (b > a + 1).then(|| l[a + 1..b].to_string())
        })
        .collect()
}

pub fn list(tools: &Tools) -> Devices {
    let ffmpeg = tools.ffmpeg_dir.as_ref().map(|d| d.join("ffmpeg.exe"));
    let cameras = ffmpeg
        .as_ref()
        .map(|f| {
            let mut c = std::process::Command::new(f);
            c.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]).stdin(std::process::Stdio::null());
            hidden(&mut c);
            c.output().map(|o| parse_dshow(&String::from_utf8_lossy(&o.stderr))).unwrap_or_default()
        })
        .unwrap_or_default();
    Devices {
        monitors: monitors(),
        windows: windows().into_iter().map(|(t, _)| t).collect(),
        cameras,
        mics: super::audio::input_devices(),
        nvenc: ffmpeg.map(|f| crate::burn::has_nvenc(&f)).unwrap_or(false),
    }
}

/// The handle of the visible window with exactly this title (for gfxcapture).
pub fn find_window(title: &str) -> Option<u64> {
    windows().into_iter().find(|(t, _)| t == title).map(|(_, h)| h)
}

/// Where a window is: its area on the screen it is mostly on (index as in `monitors()`).
pub fn window_area(hwnd: u64) -> Option<super::graph::Area> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    // SAFETY: read-only queries on a window handle.
    unsafe {
        if IsIconic(hwnd as _) != 0 {
            return None;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd as _, &mut r) == 0 {
            return None;
        }
        let mon = MonitorFromWindow(hwnd as _, MONITOR_DEFAULTTONEAREST);
        let (idx, rect) = monitor_rects().into_iter().enumerate().find(|(_, (m, _))| *m == mon as isize).map(|(i, (_, rc))| (i as u32, rc))?;
        super::graph::clip_area((r.left, r.top, r.right, r.bottom), rect, idx)
    }
}

/// (HMONITOR, desktop rectangle) of each screen, in EnumDisplayMonitors order.
fn monitor_rects() -> Vec<(isize, (i32, i32, i32, i32))> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, r: *mut RECT, data: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: data is the Vec below; r is the monitor rectangle Windows passes.
        let out = unsafe { &mut *(data as *mut Vec<(isize, (i32, i32, i32, i32))>) };
        let r = unsafe { *r };
        out.push((m as isize, (r.left, r.top, r.right, r.bottom)));
        1
    }
    let mut v = Vec::new();
    // SAFETY: the callback only writes into `v`.
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut v as *mut _ as LPARAM) };
    v
}

/// How many screens there are now.
pub fn monitor_count() -> usize {
    monitor_rects().len()
}

/// Whether a window handle found earlier still belongs to a window.
pub fn window_alive(hwnd: u64) -> bool {
    // SAFETY: IsWindow only checks the handle value.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd as _) != 0 }
}

fn hidden(c: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000);
}

fn monitors() -> Vec<(u32, String)> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: data is the &mut Vec passed below, alive for the whole EnumDisplayMonitors call.
        let out = unsafe { &mut *(data as *mut Vec<(u32, u32)>) };
        let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut mi) } != 0 {
            let r = mi.rcMonitor;
            out.push(((r.right - r.left) as u32, (r.bottom - r.top) as u32));
        }
        1
    }
    let mut sizes: Vec<(u32, u32)> = Vec::new();
    // SAFETY: the callback only writes into `sizes`.
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut sizes as *mut _ as LPARAM) };
    sizes.into_iter().enumerate().map(|(i, (w, h))| (i as u32, format!("จอ {} · {w}×{h}", i + 1))).collect()
}

/// Visible, titled top-level windows of other programs: (title, handle).
fn windows() -> Vec<(String, u64)> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
    };
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> windows_sys::core::BOOL {
        // SAFETY: data is the &mut Vec passed below; the calls only read the window.
        let out = unsafe { &mut *(data as *mut Vec<(String, u64)>) };
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            if IsWindowVisible(h) == 0 || pid == GetCurrentProcessId() || (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0 {
                return 1;
            }
            let n = GetWindowTextLengthW(h);
            if n <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; n as usize + 1];
            let got = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            let title = String::from_utf16_lossy(&buf[..got.max(0) as usize]);
            if !title.trim().is_empty() && title != "Program Manager" {
                out.push((title, h as u64));
            }
        }
        1
    }
    let mut found: Vec<(String, u64)> = Vec::new();
    // SAFETY: the callback only writes into `found`.
    unsafe { EnumWindows(Some(each), &mut found as *mut _ as LPARAM) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[in#0 @ 000001d508b82fc0] "Integrated Webcam" (video)
[in#0 @ 000001d508b82fc0]   Alternative name "@device_pnp_\\?\usb#vid_0c45&pid_6a10"
[in#0 @ 000001d508b82fc0] "OBS Virtual Camera" (none)
[in#0 @ 000001d508b82fc0]   Alternative name "@device_sw_{860BB310-5D01-11D0-BD3B-00A0C911CE86}\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}"
[in#0 @ 000001d508b82fc0] "Microphone (Maono AI Microphone)" (audio)
[in#0 @ 000001d508b82fc0]   Alternative name "@device_cm_{33D9A762-90C8-11D0-BD43-00A0C911CE86}\wave_{64DF7A4C}"
Error opening input file dummy."#;

    #[test]
    fn parse_dshow_video_only() {
        assert_eq!(parse_dshow(SAMPLE), vec!["Integrated Webcam".to_string(), "OBS Virtual Camera".to_string()]);
        assert!(parse_dshow("").is_empty());
    }

    /// Prints what this computer has.
    #[test]
    #[ignore]
    fn live_list_devices() {
        let bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin");
        let tools = Tools { ytdlp: bin.join("yt-dlp.exe"), ffmpeg_dir: Some(bin), deno: None, fpcalc: None };
        let d = list(&tools);
        println!("monitors {:?}\ncameras {:?}\nnvenc {}\nmics {}\nwindows {:?}", d.monitors, d.cameras, d.nvenc, d.mics.len(), &d.windows[..d.windows.len().min(6)]);
        if let Some(t) = d.windows.first() {
            assert!(find_window(t).is_some());
        }
    }
}
