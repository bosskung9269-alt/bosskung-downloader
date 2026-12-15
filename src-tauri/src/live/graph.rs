// ffmpeg command lines for ไลฟ์: the encoder (capture, camera, compose, one encode per output profile,
// each destination's copy to a local UDP port, MJPEG preview to stdout) and one pusher per destination
// (UDP -> RTMP, stream copy). The graph follows the measurements in live/mod.rs.
use super::config::{Destination, Encoder, LiveConfig, Source};

/// A window's place on its screen (pixels, relative to that screen), for capturing it with ddagrab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub monitor: u32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// A window rectangle and its screen's rectangle (left, top, right, bottom on the desktop) -> the part
/// of the window on that screen, even-sized; None when nothing sensible is visible (minimised windows
/// sit at -32000).
pub fn clip_area(win: (i32, i32, i32, i32), screen: (i32, i32, i32, i32), monitor: u32) -> Option<Area> {
    let (l, t) = (win.0.max(screen.0), win.1.max(screen.1));
    let (r, b) = (win.2.min(screen.2), win.3.min(screen.3));
    let (w, h) = ((r - l) / 2 * 2, (b - t) / 2 * 2);
    if w < 64 || h < 64 {
        return None;
    }
    Some(Area { monitor, x: l - screen.0, y: t - screen.1, w: w as u32, h: h as u32 })
}

pub struct Plan {
    pub encoder: Vec<String>,
    /// (destination id, args)
    pub pushers: Vec<(String, Vec<String>)>,
}

/// `window`: where the window is when the source is a window (found by title beforehand);
/// `ports`: the local UDP port of each enabled destination.
pub fn plan(c: &LiveConfig, camera_ok: bool, window: Option<Area>, ports: &[(String, u16)], preview_only: bool) -> Plan {
    let gpu = c.canvas.encoder == Encoder::Nvenc;
    let (ch, fps) = (c.canvas.height, c.canvas.fps);
    let cw = even(ch as f32 * 16.0 / 9.0);
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-stats", "-stats_period", "1", "-y"].map(String::from).to_vec();

    // inputs: 0 = sound from Rust (live only), then the camera
    let mut next = 0;
    let audio = if preview_only {
        None
    } else {
        a.extend(["-thread_queue_size", "1024", "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"].map(String::from));
        next += 1;
        Some(next - 1)
    };
    let camera = match (&c.camera.device, camera_ok) {
        (Some(dev), true) => {
            a.extend(["-f", "dshow", "-rtbufsize", "512M", "-i"].map(String::from));
            a.push(format!("video={dev}"));
            Some(next)
        }
        _ => None,
    };

    // the picture: capture at its own size, then the canvas on the card (or on the CPU without NVENC)
    let capture = match (&c.source, window) {
        // a window = its area of the screen: screen capture always sends frames, while Windows' window
        // capture sends none while a window does not change (measured), which would freeze the live
        (Source::Window { .. }, Some(a)) => {
            format!("ddagrab=output_idx={}:framerate={fps}:offset_x={}:offset_y={}:video_size={}x{}", a.monitor, a.x, a.y, a.w, a.h)
        }
        (Source::Screen { monitor }, _) => format!("ddagrab=output_idx={monitor}:framerate={fps}"),
        (Source::Window { .. }, None) => format!("ddagrab=output_idx=0:framerate={fps}"),
    };
    let mut g: Vec<String> = Vec::new();
    // fps= keeps a steady rate
    if gpu {
        // keep the picture's shape: a 21:9 or 16:10 screen gets black bars instead of being squashed
        g.push(format!(
            "{capture},hwdownload,format=bgra,fps={fps},format=nv12,hwupload_cuda,scale_cuda={cw}:{ch}:force_original_aspect_ratio=decrease:force_divisible_by=2,pad_cuda={cw}:{ch}:(ow-iw)/2:(oh-ih)/2[base]"
        ));
    } else {
        g.push(format!(
            "{capture},hwdownload,format=bgra,fps={fps},scale={cw}:{ch}:force_original_aspect_ratio=decrease,pad={cw}:{ch}:(ow-iw)/2:(oh-ih)/2,format=yuv420p[base]"
        ));
    }
    let canvas = match camera {
        Some(i) => {
            let (camw, x, y) = (even(c.camera.w * cw as f32), (c.camera.x * cw as f32).round() as u32, (c.camera.y * ch as f32).round() as u32);
            if gpu {
                g.push(format!("[{i}:v]scale={camw}:-2,format=nv12,hwupload_cuda[cam]"));
                g.push(format!("[base][cam]overlay_cuda=x={x}:y={y}:eof_action=pass[canvas]"));
            } else {
                g.push(format!("[{i}:v]scale={camw}:-2,format=yuv420p[cam]"));
                g.push(format!("[base][cam]overlay=x={x}:y={y}:eof_action=pass[canvas]"));
            }
            "canvas"
        }
        None => "base",
    };

    // one encode per (shape, size, fps, bitrate); destinations sharing it get copies through tee
    let mut profiles: Vec<(&Destination, Vec<u16>)> = Vec::new();
    if !preview_only {
        for d in c.destinations.iter().filter(|d| d.enabled) {
            let Some(port) = ports.iter().find(|(id, _)| *id == d.id).map(|(_, p)| *p) else { continue };
            match profiles.iter_mut().find(|(p, _)| (p.vertical, p.height, p.fps, p.kbps) == (d.vertical, d.height, d.fps, d.kbps)) {
                Some((_, ps)) => ps.push(port),
                None => profiles.push((d, vec![port])),
            }
        }
    }
    let n = profiles.len();
    let outs: String = (0..n).map(|i| format!("[p{i}]")).collect();
    g.push(format!("[{canvas}]split={}{outs}[pv]", n + 1));
    for (i, (d, _)) in profiles.iter().enumerate() {
        let mut ops: Vec<String> = Vec::new();
        if d.fps < fps {
            ops.push(format!("fps={}", d.fps));
        }
        let scale = if gpu { "scale_cuda" } else { "scale" };
        if d.vertical {
            ops.push("crop=ih*9/16:ih".into());
            ops.push(format!("{scale}={}:{}", even(d.height as f32 * 9.0 / 16.0), d.height));
        } else if d.height != ch {
            ops.push(format!("{scale}={}:{}", even(d.height as f32 * 16.0 / 9.0), d.height));
        }
        if ops.is_empty() {
            ops.push("null".into());
        }
        g.push(format!("[p{i}]{}[o{i}]", ops.join(",")));
    }
    g.push(if gpu {
        "[pv]scale_cuda=640:360,hwdownload,format=nv12,fps=10,format=yuvj420p[prev]".into()
    } else {
        "[pv]scale=640:360,fps=10,format=yuvj420p[prev]".into()
    });
    if let (Some(ai), true) = (audio, n > 0) {
        let outs: String = (0..n).map(|i| format!("[a{i}]")).collect();
        g.push(format!("[{ai}:a]aresample=async=1000,asplit={n}{outs}"));
    }
    a.push("-filter_complex".into());
    a.push(g.join(";"));

    let preset = if n > 1 { "p3" } else { "p5" };
    for (i, (d, ps)) in profiles.iter().enumerate() {
        let k = d.kbps;
        a.extend(["-map".to_string(), format!("[o{i}]")]);
        if audio.is_some() {
            a.extend(["-map".to_string(), format!("[a{i}]")]);
        }
        if gpu {
            a.extend(["-c:v", "h264_nvenc", "-preset", preset, "-tune", "ll", "-rc", "cbr", "-profile:v", "high", "-bf", "2"].map(String::from));
        } else {
            a.extend(["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"].map(String::from));
        }
        a.extend([
            "-b:v".into(), format!("{k}k"), "-maxrate".into(), format!("{k}k"), "-bufsize".into(), format!("{}k", 2 * k),
            "-g".into(), (2 * d.fps).to_string(),
        ]);
        a.extend(["-c:a", "aac", "-b:a", "160k", "-ar", "48000", "-f", "tee"].map(String::from));
        a.push(ps.iter().map(|p| format!("[f=mpegts:onfail=ignore]udp://127.0.0.1:{p}?pkt_size=1316")).collect::<Vec<_>>().join("|"));
    }
    a.extend(["-map", "[prev]", "-codec:v", "mjpeg", "-q:v", "7", "-f", "mjpeg", "pipe:1"].map(String::from));

    let pushers = c
        .destinations
        .iter()
        .filter(|d| d.enabled && !preview_only)
        .filter_map(|d| ports.iter().find(|(id, _)| *id == d.id).map(|(_, p)| (d.id.clone(), pusher(*p, &d.url, &d.key))))
        .collect();
    Plan { encoder: a, pushers }
}

fn even(v: f32) -> u32 {
    (((v / 2.0).round() as u32) * 2).max(2)
}

pub fn pusher(port: u16, url: &str, key: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-nostats", "-progress", "pipe:1", "-fflags", "nobuffer"].map(String::from).to_vec();
    a.push("-i".into());
    // overrun_nonfatal: a slow upload drops packets here instead of stalling; timeout ends a pusher
    // whose encoder went away
    a.push(format!("udp://127.0.0.1:{port}?fifo_size=1000000&overrun_nonfatal=1&timeout=5000000"));
    a.extend(["-c", "copy", "-f", "flv"].map(String::from));
    a.push(format!("{}/{}", url.trim_end_matches('/'), key));
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::config::{default_kbps, Platform};

    fn dest(id: &str, height: u32, fps: u32, vertical: bool) -> Destination {
        Destination {
            id: id.into(),
            platform: Platform::Youtube,
            name: id.into(),
            url: "rtmp://a.rtmp.youtube.com/live2".into(),
            key: "KEY".into(),
            enabled: true,
            vertical,
            height,
            fps,
            kbps: default_kbps(height, fps, vertical),
        }
    }

    fn config(dests: Vec<Destination>) -> LiveConfig {
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        c.camera.device = Some("Cam One".into());
        c.destinations = dests;
        c
    }

    fn ports(c: &LiveConfig) -> Vec<(String, u16)> {
        c.destinations.iter().enumerate().map(|(i, d)| (d.id.clone(), 40000 + i as u16)).collect()
    }

    fn joined(p: &Plan) -> String {
        p.encoder.join(" ")
    }

    #[test]
    fn one_encode_per_profile() {
        let c = config(vec![dest("a", 1080, 60, false), dest("b", 1080, 60, false), dest("c", 2160, 60, false)]);
        let p = plan(&c, true, None, &ports(&c), false);
        assert_eq!(p.encoder.iter().filter(|a| *a == "-c:v").count(), 2, "{}", joined(&p));
        let tee = p.encoder.iter().find(|a| a.contains("udp://127.0.0.1:40000")).expect("tee for a");
        assert!(tee.contains("udp://127.0.0.1:40001"), "a and b share one encode: {tee}");
        assert_eq!(p.pushers.len(), 3);
    }

    #[test]
    fn nvenc_preset_drops_when_several_encodes() {
        let one = config(vec![dest("a", 2160, 60, false)]);
        assert!(joined(&plan(&one, true, None, &ports(&one), false)).contains("-preset p5"));
        let two = config(vec![dest("a", 2160, 60, false), dest("b", 1080, 60, false)]);
        let j = joined(&plan(&two, true, None, &ports(&two), false));
        assert!(j.contains("-preset p3") && !j.contains("-preset p5"), "{j}");
    }

    #[test]
    fn vertical_crops_centre() {
        let c = config(vec![dest("v", 1920, 60, true)]);
        let j = joined(&plan(&c, true, None, &ports(&c), false));
        assert!(j.contains("crop=ih*9/16:ih") && j.contains("scale_cuda=1080:1920"), "{j}");
    }

    #[test]
    fn screens_of_other_shapes_are_letterboxed_not_stretched() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let j = joined(&plan(&c, false, None, &ports(&c), false));
        assert!(j.contains("scale_cuda=3840:2160:force_original_aspect_ratio=decrease") && j.contains("pad_cuda=3840:2160"), "{j}");
    }

    #[test]
    fn webcam_optional_graph() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let with = joined(&plan(&c, true, None, &ports(&c), false));
        assert!(with.contains("video=Cam One") && with.contains("overlay_cuda"), "{with}");
        assert!(with.contains("eof_action=pass"), "a lost camera disappears instead of freezing: {with}");
        let without = plan(&c, false, None, &ports(&c), false);
        let j = joined(&without);
        assert!(!j.contains("dshow") && !j.contains("overlay"), "{j}");
        assert!(without.encoder.contains(&"pipe:1".to_string()), "preview still there");
    }

    #[test]
    fn preview_only_has_no_udp_and_no_sound() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let p = plan(&c, true, None, &ports(&c), true);
        let j = joined(&p);
        assert!(!j.contains("udp://") && !j.contains("pipe:0") && j.contains("-f mjpeg"), "{j}");
        assert!(p.pushers.is_empty());
    }

    #[test]
    fn window_source_captures_its_area_of_the_screen() {
        let mut c = config(vec![dest("a", 1080, 60, false)]);
        c.source = Source::Window { title: "Game: (Beta) [1]".into() };
        let area = Area { monitor: 1, x: 100, y: 50, w: 800, h: 600 };
        let j = joined(&plan(&c, false, Some(area), &ports(&c), false));
        assert!(j.contains("ddagrab=output_idx=1:framerate=60:offset_x=100:offset_y=50:video_size=800x600"), "{j}");
        assert!(!j.contains("gfxcapture") && !j.contains("Beta"), "{j}");
    }

    #[test]
    fn window_areas_are_clipped_to_their_screen() {
        // screen 2 sits right of a 1920 wide screen
        assert_eq!(clip_area((2000, 100, 2801, 701), (1920, 0, 3840, 1080), 1), Some(Area { monitor: 1, x: 80, y: 100, w: 800, h: 600 }));
        assert_eq!(clip_area((-10, -10, 1000, 500), (0, 0, 1920, 1080), 0), Some(Area { monitor: 0, x: 0, y: 0, w: 1000, h: 500 }), "off the edge");
        assert_eq!(clip_area((-32000, -32000, -31840, -31972), (0, 0, 1920, 1080), 0), None, "minimised");
        assert_eq!(clip_area((10, 10, 40, 40), (0, 0, 1920, 1080), 0), None, "too small");
    }

    #[test]
    fn no_nvenc_uses_x264_on_the_cpu() {
        let mut c = config(vec![dest("a", 1080, 30, false)]);
        c.canvas = crate::live::config::Canvas { height: 1080, fps: 30, encoder: Encoder::X264 };
        let j = joined(&plan(&c, true, None, &ports(&c), false));
        assert!(j.contains("libx264") && !j.contains("cuda") && !j.contains("nvenc"), "{j}");
    }

    #[test]
    fn disabled_destinations_are_left_out() {
        let mut off = dest("off", 1440, 60, false);
        off.enabled = false;
        let c = config(vec![dest("a", 1080, 60, false), off]);
        let p = plan(&c, true, None, &ports(&c), false);
        assert_eq!(p.pushers.len(), 1);
        assert_eq!(p.encoder.iter().filter(|a| *a == "-c:v").count(), 1);
    }

    #[test]
    fn pusher_reads_with_overrun_nonfatal() {
        let a = pusher(40000, "rtmp://a.rtmp.youtube.com/live2/", "KEY");
        let j = a.join(" ");
        assert!(j.contains("overrun_nonfatal=1") && j.contains("-c copy"), "{j}");
        assert!(a.contains(&"rtmp://a.rtmp.youtube.com/live2/KEY".to_string()), "{j}");
    }
}

#[cfg(test)]
mod live_check {
    use super::*;
    use crate::live::config::{default_kbps, Destination, Platform};

    /// Runs the real encoder for 6 s (4K60 canvas, 1080p60 + 2160p60 + vertical, no camera, silence in)
    /// sending to local UDP ports nobody reads; prints ffmpeg's last lines. Nothing leaves the PC.
    #[test]
    #[ignore]
    fn live_graph_runs() {
        use std::io::Write;
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        for (i, (h, v)) in [(2160, false), (1080, false), (1920, true)].into_iter().enumerate() {
            c.destinations.push(Destination {
                id: format!("d{i}"), platform: Platform::Custom, name: format!("d{i}"), url: "rtmp://127.0.0.1/x".into(), key: "k".into(),
                enabled: true, vertical: v, height: h, fps: 60, kbps: default_kbps(h, 60, v),
            });
        }
        let ports: Vec<(String, u16)> = (0..3).map(|i| (format!("d{i}"), 41000 + i as u16)).collect();
        let p = plan(&c, false, None, &ports, false);
        let ff = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/ffmpeg.exe");
        let mut args = p.encoder.clone();
        let last = args.len() - 1;
        args[last] = "-".into(); // preview to stdout, discarded
        let mut child = std::process::Command::new(ff).args(&args).stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let silence = vec![0u8; 48000 * 2 * 4 / 50];
        let t = std::time::Instant::now();
        while t.elapsed().as_secs() < 6 {
            if stdin.write_all(&silence).is_err() { break }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(stdin);
        // the screen never ends, so ffmpeg does not stop at the end of the sound: stop it like the app does
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).replace('\r', "\n");
        let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        println!("exit {:?}\n{}", out.status.code(), tail[tail.len().saturating_sub(6)..].join("\n"));
    }
}
