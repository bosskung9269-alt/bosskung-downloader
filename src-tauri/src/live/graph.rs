// ffmpeg command lines for ไลฟ์: the encoder (capture, camera, compose, one encode per output profile,
// each destination's copy to a local UDP port, MJPEG preview to stdout) and one pusher per destination
// (UDP -> RTMP, stream copy). The graph follows the measurements in live/mod.rs.
use super::config::{Destination, Encoder, Layer, LiveConfig};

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
    /// (ffmpeg input number, camera name), to know which camera an error is about
    pub cameras: Vec<(usize, String)>,
}

/// Where a layer's picture comes from, found by the session (window areas, text pictures, files).
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// a screen; `region` = (x, y, w, h) in its pixels for a window
    Monitor { idx: u32, region: Option<(u32, u32, u32, u32)> },
    Camera(String),
    /// a picture: image layers and text drawn to PNG
    File(String),
    Video(String),
    Color(String),
    /// ซับสด: RGBA pictures of exactly the layer's box size, 10 a second, from this local port
    SubFeed(u16),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub layer: Layer,
    pub input: Input,
}

/// `layers`: the scene's usable layers bottom to top; `ports`: the local UDP port of each enabled destination.
pub fn plan(c: &LiveConfig, layers: &[Resolved], ports: &[(String, u16)], preview_only: bool) -> Plan {
    plan_from(c, layers, ports, preview_only, 0.0)
}

/// Like `plan`, for an encoder started again `since` seconds into the live: its destination outputs
/// carry on from there, so the platforms never see the stream's clock jump back.
pub fn plan_from(c: &LiveConfig, layers: &[Resolved], ports: &[(String, u16)], preview_only: bool, since: f64) -> Plan {
    let gpu = c.canvas.encoder == Encoder::Nvenc;
    let (ch, fps) = (c.canvas.height, c.canvas.fps);
    let cw = even(ch as f32 * 16.0 / 9.0);
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-stats", "-stats_period", "1", "-y"].map(String::from).to_vec();
    let mut g: Vec<String> = Vec::new();

    // inputs: 0 = sound from Rust (live only), then one per camera / picture / video layer
    let mut next = 0usize;
    let audio = if preview_only {
        None
    } else {
        a.extend(["-thread_queue_size", "1024", "-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0"].map(String::from));
        next += 1;
        Some(next - 1)
    };

    // the base: a constant-rate black canvas (a tiny frame scaled on the card costs almost nothing)
    g.push(if gpu {
        format!("color=c=black:s=64x36:r={fps},format=yuv420p,hwupload_cuda,scale_cuda={cw}:{ch}[base]")
    } else {
        format!("color=c=black:s={cw}x{ch}:r={fps},format=yuv420p[base]")
    });

    let shown: Vec<&Resolved> = layers.iter().filter(|r| r.layer.visible).collect();
    let mut cameras: Vec<(usize, String)> = Vec::new();
    // one capture per screen (the same screen cannot be captured twice in one ffmpeg), split per layer
    let mut monitors: Vec<u32> = Vec::new();
    for r in &shown {
        if let Input::Monitor { idx, .. } = r.input {
            if !monitors.contains(&idx) {
                monitors.push(idx);
            }
        }
    }
    let mut branch: Vec<(u32, usize)> = monitors.iter().map(|m| (*m, 0)).collect();
    for m in &monitors {
        let k = shown.iter().filter(|r| matches!(r.input, Input::Monitor { idx, .. } if idx == *m)).count();
        let outs: String = (0..k).map(|i| format!("[m{m}_{i}]")).collect();
        g.push(format!("ddagrab=output_idx={m}:framerate={fps},hwdownload,format=bgra,fps={fps},split={k}{outs}"));
    }

    let mut last = "base".to_string();
    for (i, r) in shown.iter().enumerate() {
        let l = &r.layer;
        let (bx, by) = ((l.x * cw as f32).round() as i32, (l.y * ch as f32).round() as i32);
        let (bw, bh) = (even(l.w * cw as f32), even(l.h * ch as f32));
        // the source as CPU frames: [label] plus filters before the crop
        let mut chain: Vec<String> = Vec::new();
        let src = match &r.input {
            Input::Monitor { idx, region } => {
                let slot = branch.iter_mut().find(|(m, _)| m == idx).unwrap();
                let lbl = format!("[m{idx}_{}]", slot.1);
                slot.1 += 1;
                if let Some((x, y, w, h)) = region {
                    chain.push(format!("crop={w}:{h}:{x}:{y}"));
                }
                lbl
            }
            Input::Camera(dev) => {
                a.extend(["-f", "dshow", "-rtbufsize", "512M", "-i"].map(String::from));
                a.push(format!("video={dev}"));
                cameras.push((next, dev.clone()));
                next += 1;
                format!("[{}:v]", next - 1)
            }
            // the gif reader has no -loop option (ffmpeg would exit): a gif plays and repeats like a video
            Input::File(path) if path.to_lowercase().ends_with(".gif") => {
                a.extend(["-stream_loop", "-1", "-re", "-i"].map(String::from));
                a.push(path.clone());
                next += 1;
                format!("[{}:v]", next - 1)
            }
            Input::File(path) => {
                a.extend(["-loop", "1", "-framerate", "1", "-i"].map(String::from));
                a.push(path.clone());
                next += 1;
                format!("[{}:v]", next - 1)
            }
            Input::Video(path) => {
                a.extend(["-stream_loop", "-1", "-re", "-i"].map(String::from));
                a.push(path.clone());
                next += 1;
                format!("[{}:v]", next - 1)
            }
            Input::Color(hex) => {
                let hex = hex.trim_start_matches('#');
                g.push(format!("color=c=0x{hex}:s={bw}x{bh}:r=1[col{i}]"));
                format!("[col{i}]")
            }
            Input::SubFeed(port) => {
                // stamped as they arrive: the pictures come at the speed Rust sends them
                a.extend(["-thread_queue_size", "64", "-use_wallclock_as_timestamps", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-s"].map(String::from));
                a.push(format!("{bw}x{bh}"));
                a.extend(["-framerate", "10", "-i"].map(String::from));
                a.push(format!("tcp://127.0.0.1:{port}"));
                next += 1;
                format!("[{}:v]", next - 1)
            }
        };
        let cr = l.crop;
        if cr.l > 0.0 || cr.t > 0.0 || cr.r > 0.0 || cr.b > 0.0 {
            let (kw, kh) = (num(1.0 - cr.l - cr.r), num(1.0 - cr.t - cr.b));
            chain.push(format!("crop=iw*{kw}:ih*{kh}:iw*{}:ih*{}", num(cr.l), num(cr.t)));
        }
        let see_through = matches!(r.input, Input::File(_) | Input::SubFeed(_)) || l.opacity < 1.0;
        if l.opacity < 1.0 {
            chain.push("format=rgba".into());
            chain.push(format!("colorchannelmixer=aa={}", num(l.opacity)));
        }
        // fit inside the layer's box keeping the picture's shape, centred in the box; even sizes only
        // (an odd size scrambles the colours once overlaid on the card)
        let fit = |s: &str| format!("{s}={bw}:{bh}:force_original_aspect_ratio=decrease:force_divisible_by=2");
        if matches!(r.input, Input::SubFeed(_)) && l.opacity >= 1.0 {
            // already drawn at the box size: no scaling
            chain.push("format=yuva420p".into());
            if gpu {
                chain.push("hwupload_cuda".into());
            }
        } else if gpu && !see_through {
            chain.push("format=yuv420p".into());
            chain.push("hwupload_cuda".into());
            chain.push(fit("scale_cuda"));
        } else {
            // scale_cuda takes no transparency (measured): see-through pictures are sized on the CPU
            chain.push(fit("scale"));
            chain.push(if see_through { "format=yuva420p".into() } else { "format=yuv420p".into() });
            if gpu {
                chain.push("hwupload_cuda".into());
            }
        }
        g.push(format!("{src}{}[L{i}]", chain.join(",")));
        let ov = if gpu { "overlay_cuda" } else { "overlay" };
        let out = format!("c{i}");
        // a source that ends (a camera unplugged) leaves the picture instead of freezing it
        g.push(format!("[{last}][L{i}]{ov}=x={bx}+({bw}-w)/2:y={by}+({bh}-h)/2:eof_action=pass[{out}]"));
        last = out;
    }
    let canvas = last;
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
        "[pv]scale_cuda=640:360,hwdownload,format=yuv420p,fps=10,format=yuvj420p[prev]".into()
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
        a.extend(["-c:a", "aac", "-b:a", "160k", "-ar", "48000"].map(String::from));
        if since > 0.0 {
            a.extend(["-output_ts_offset".to_string(), format!("{since:.3}")]);
        }
        a.extend(["-f", "tee"].map(String::from));
        a.push(ps.iter().map(|p| format!("[f=mpegts:onfail=ignore]udp://127.0.0.1:{p}?pkt_size=1316")).collect::<Vec<_>>().join("|"));
    }
    a.extend(["-map", "[prev]", "-codec:v", "mjpeg", "-q:v", "7", "-f", "mjpeg", "pipe:1"].map(String::from));

    let pushers = c
        .destinations
        .iter()
        .filter(|d| d.enabled && !preview_only)
        .filter_map(|d| ports.iter().find(|(id, _)| *id == d.id).map(|(_, p)| (d.id.clone(), pusher(*p, &d.url, &d.key))))
        .collect();
    Plan { encoder: a, pushers, cameras }
}

/// A share as a short number for a filter ("0.25", "0.8", "0").
fn num(v: f32) -> String {
    let s = format!("{:.4}", v.clamp(0.0, 1.0));
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.into() }
}

pub(crate) fn even(v: f32) -> u32 {
    (((v / 2.0).round() as u32) * 2).max(2)
}

pub fn pusher(port: u16, url: &str, key: &str) -> Vec<String> {
    // -y: a file destination (tests, recording) is written again after a reconnect
    // a short look at the stream before sending (default 5 s): a reconnect after "ใช้กับไลฟ์" is quick
    let mut a: Vec<String> = ["-hide_banner", "-v", "error", "-y", "-nostats", "-progress", "pipe:1", "-fflags", "nobuffer", "-analyzeduration", "1000000", "-probesize", "2000000"]
        .map(String::from)
        .to_vec();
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
    use crate::live::config::{default_kbps, Crop, Layer, LayerKind, Platform};

    fn dest(id: &str, height: u32, fps: u32, vertical: bool) -> Destination {
        Destination {
            id: id.into(), platform: Platform::Youtube, name: id.into(), url: "rtmp://a.rtmp.youtube.com/live2".into(), key: "KEY".into(),
            enabled: true, vertical, height, fps, kbps: default_kbps(height, fps, vertical),
        }
    }

    fn config(dests: Vec<Destination>) -> LiveConfig {
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        c.destinations = dests;
        c
    }

    fn ports(c: &LiveConfig) -> Vec<(String, u16)> {
        c.destinations.iter().enumerate().map(|(i, d)| (d.id.clone(), 40000 + i as u16)).collect()
    }

    fn joined(p: &Plan) -> String {
        p.encoder.join(" ")
    }

    fn layer(id: &str, kind: LayerKind, x: f32, y: f32, w: f32, h: f32) -> Layer {
        Layer::new(id, id, kind, x, y, w, h)
    }

    fn screen() -> Resolved {
        Resolved { layer: layer("s", LayerKind::Screen { monitor: 0 }, 0.0, 0.0, 1.0, 1.0), input: Input::Monitor { idx: 0, region: None } }
    }

    fn camera() -> Resolved {
        Resolved { layer: layer("c", LayerKind::Camera { device: "Cam One".into() }, 0.7, 0.6, 0.25, 0.25), input: Input::Camera("Cam One".into()) }
    }

    #[test]
    fn one_encode_per_profile() {
        let c = config(vec![dest("a", 1080, 60, false), dest("b", 1080, 60, false), dest("c", 2160, 60, false)]);
        let p = plan(&c, &[screen()], &ports(&c), false);
        assert_eq!(p.encoder.iter().filter(|a| *a == "-c:v").count(), 2, "{}", joined(&p));
        let tee = p.encoder.iter().find(|a| a.contains("udp://127.0.0.1:40000")).expect("tee for a");
        assert!(tee.contains("udp://127.0.0.1:40001"), "a and b share one encode: {tee}");
        assert_eq!(p.pushers.len(), 3);
    }

    #[test]
    fn nvenc_preset_drops_when_several_encodes() {
        let one = config(vec![dest("a", 2160, 60, false)]);
        assert!(joined(&plan(&one, &[screen()], &ports(&one), false)).contains("-preset p5"));
        let two = config(vec![dest("a", 2160, 60, false), dest("b", 1080, 60, false)]);
        let j = joined(&plan(&two, &[screen()], &ports(&two), false));
        assert!(j.contains("-preset p3") && !j.contains("-preset p5"), "{j}");
    }

    #[test]
    fn vertical_crops_centre() {
        let c = config(vec![dest("v", 1920, 60, true)]);
        let j = joined(&plan(&c, &[screen()], &ports(&c), false));
        assert!(j.contains("crop=ih*9/16:ih") && j.contains("scale_cuda=1080:1920"), "{j}");
    }

    #[test]
    fn camera_layer_disappears_instead_of_freezing() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let j = joined(&plan(&c, &[screen(), camera()], &ports(&c), false));
        assert!(j.contains("video=Cam One") && j.contains("overlay_cuda") && j.contains("eof_action=pass"), "{j}");
    }

    #[test]
    fn preview_only_has_no_udp_and_no_sound() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let p = plan(&c, &[screen()], &ports(&c), true);
        let j = joined(&p);
        assert!(!j.contains("udp://") && !j.contains("pipe:0") && j.contains("-f mjpeg"), "{j}");
        assert!(p.pushers.is_empty());
    }

    #[test]
    fn one_capture_per_monitor() {
        // the same screen twice in one ffmpeg fails: one capture, split for each layer
        let c = config(vec![dest("a", 1080, 60, false)]);
        let win = Resolved { layer: layer("w", LayerKind::Window { title: "Game".into() }, 0.5, 0.0, 0.5, 0.5), input: Input::Monitor { idx: 0, region: Some((100, 50, 800, 600)) } };
        let j = joined(&plan(&c, &[screen(), win], &ports(&c), false));
        assert_eq!(j.matches("ddagrab=output_idx=0").count(), 1, "{j}");
        assert!(j.contains("split=2") && j.contains("crop=800:600:100:50"), "{j}");
    }

    #[test]
    fn layers_stack_in_order() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let logo = Resolved { layer: layer("logo", LayerKind::Image { path: "C:/x/logo.png".into() }, 0.02, 0.02, 0.1, 0.1), input: Input::File("C:/x/logo.png".into()) };
        let j = joined(&plan(&c, &[screen(), camera(), logo], &ports(&c), false));
        let order: Vec<usize> = ["[L0]", "[L1]", "[L2]"].iter().map(|l| j.find(&format!("{l}overlay_cuda")).unwrap_or(usize::MAX)).collect();
        assert!(order[0] < order[1] && order[1] < order[2], "bottom to top: {j}");
        assert!(j.contains("-loop 1 -framerate 1 -i C:/x/logo.png"), "{j}");
        // the logo box: 0.02 * 3840 = 77 -> x 77, width 384
        // scale_cuda takes no transparency (measured): a see-through picture is sized on the CPU, then uploaded
        assert!(j.contains("scale=384:216:force_original_aspect_ratio=decrease:force_divisible_by=2,format=yuva420p,hwupload_cuda"), "{j}");
        assert!(j.contains("x=77+(384-w)/2"), "{j}");
    }

    #[test]
    fn hidden_layers_are_left_out() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let mut cam = camera();
        cam.layer.visible = false;
        let j = joined(&plan(&c, &[screen(), cam], &ports(&c), false));
        assert!(!j.contains("Cam One") && j.matches("overlay_cuda").count() == 1, "{j}");
    }

    #[test]
    fn empty_scene_streams_black() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let p = plan(&c, &[], &ports(&c), false);
        let j = joined(&p);
        assert!(j.contains("color=c=black:s=64x36:r=60,format=yuv420p,hwupload_cuda,scale_cuda=3840:2160"), "{j}");
        assert!(!j.contains("ddagrab") && p.encoder.iter().filter(|a| *a == "-c:v").count() == 1, "{j}");
    }

    #[test]
    fn opacity_and_crop_apply() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let mut s = screen();
        s.layer.opacity = 0.5;
        s.layer.crop = Crop { l: 0.1, t: 0.0, r: 0.1, b: 0.2 };
        let j = joined(&plan(&c, &[s], &ports(&c), false));
        assert!(j.contains("crop=iw*0.8:ih*0.8:iw*0.1:ih*0"), "{j}");
        assert!(j.contains("colorchannelmixer=aa=0.5") && j.contains("format=yuva420p"), "{j}");
    }

    #[test]
    fn a_gif_picture_loops_like_a_video() {
        // the gif reader has no -loop option: with it ffmpeg exits and the live stops (measured)
        let c = config(vec![dest("a", 1080, 60, false)]);
        let gif = Resolved { layer: layer("g", LayerKind::Image { path: "C:/x/logo.GIF".into() }, 0.0, 0.0, 0.2, 0.2), input: Input::File("C:/x/logo.GIF".into()) };
        let j = joined(&plan(&c, &[gif], &ports(&c), false));
        assert!(j.contains("-stream_loop -1 -re -i C:/x/logo.GIF") && !j.contains("-loop 1"), "{j}");
    }

    #[test]
    fn the_live_subtitle_layer_reads_the_local_feed_at_its_box_size() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let sub = Resolved {
            layer: layer("sub", LayerKind::Color { color: "#000000".into() }, 0.08, 0.78, 0.84, 0.16),
            input: Input::SubFeed(45123),
        };
        let j = joined(&plan(&c, &[screen(), sub], &ports(&c), false));
        // 0.84 x 3840 = 3226, 0.16 x 2160 = 346
        assert!(j.contains("-use_wallclock_as_timestamps 1 -f rawvideo -pix_fmt rgba -s 3226x346 -framerate 10 -i tcp://127.0.0.1:45123"), "{j}");
        assert!(j.contains("format=yuva420p,hwupload_cuda[L1]"), "see-through, uploaded as it is: {j}");
        assert!(j.contains("[c0][L1]overlay_cuda"), "on top of the screen: {j}");
    }

    #[test]
    fn colour_and_video_layers() {
        let c = config(vec![dest("a", 1080, 60, false)]);
        let box_ = Resolved { layer: layer("b", LayerKind::Color { color: "#ff8800".into() }, 0.0, 0.8, 1.0, 0.2), input: Input::Color("#ff8800".into()) };
        let vid = Resolved { layer: layer("v", LayerKind::Video { path: "C:/x/loop.mp4".into() }, 0.0, 0.0, 0.3, 0.3), input: Input::Video("C:/x/loop.mp4".into()) };
        let j = joined(&plan(&c, &[box_, vid], &ports(&c), false));
        assert!(j.contains("color=c=0xff8800:s=3840x432:r=1"), "{j}");
        assert!(j.contains("-stream_loop -1 -re -i C:/x/loop.mp4"), "{j}");
    }

    #[test]
    fn no_nvenc_uses_x264_and_overlay_on_the_cpu() {
        let mut c = config(vec![dest("a", 1080, 30, false)]);
        c.canvas = crate::live::config::Canvas { height: 1080, fps: 30, encoder: Encoder::X264 };
        let j = joined(&plan(&c, &[screen(), camera()], &ports(&c), false));
        assert!(j.contains("libx264") && j.contains("overlay=") && !j.contains("cuda") && !j.contains("nvenc"), "{j}");
    }

    #[test]
    fn a_restarted_encoder_continues_the_clock() {
        let c = config(vec![dest("a", 1080, 60, false), dest("b", 2160, 60, false)]);
        let first = joined(&plan_from(&c, &[screen()], &ports(&c), false, 0.0));
        assert!(!first.contains("-output_ts_offset"), "{first}");
        let again = plan_from(&c, &[screen()], &ports(&c), false, 12.5);
        let j = joined(&again);
        assert_eq!(j.matches("-output_ts_offset 12.500").count(), 2, "every destination output: {j}");
        assert!(!j.contains("-output_ts_offset 12.500 -f mjpeg") && !j.ends_with("12.500 pipe:1"), "the preview does not need it");
    }

    #[test]
    fn disabled_destinations_are_left_out() {
        let mut off = dest("off", 1440, 60, false);
        off.enabled = false;
        let c = config(vec![dest("a", 1080, 60, false), off]);
        let p = plan(&c, &[screen()], &ports(&c), false);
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

    #[test]
    fn window_areas_are_clipped_to_their_screen() {
        assert_eq!(clip_area((2000, 100, 2801, 701), (1920, 0, 3840, 1080), 1), Some(Area { monitor: 1, x: 80, y: 100, w: 800, h: 600 }));
        assert_eq!(clip_area((-10, -10, 1000, 500), (0, 0, 1920, 1080), 0), Some(Area { monitor: 0, x: 0, y: 0, w: 1000, h: 500 }));
        assert_eq!(clip_area((-32000, -32000, -31840, -31972), (0, 0, 1920, 1080), 0), None);
        assert_eq!(clip_area((10, 10, 40, 40), (0, 0, 1920, 1080), 0), None);
    }
}

#[cfg(test)]
mod live_check {
    use super::*;
    use crate::live::config::{default_kbps, Destination, Layer, LayerKind, Platform};

    /// Runs the real encoder for 6 s: 4K60 canvas with screen + a window-sized crop of it + a PNG with
    /// transparency + a colour bar, sending 2160p60 + 1080p60 + vertical to local UDP ports nobody
    /// reads; prints ffmpeg's last lines. Nothing leaves the PC.
    #[test]
    #[ignore]
    fn live_graph_runs() {
        use std::io::Write;
        let ff = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/ffmpeg.exe");
        let png = std::env::temp_dir().join("bk-live-logo.png");
        std::process::Command::new(&ff).args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red@0.5:s=400x200,format=rgba", "-frames:v", "1"]).arg(&png).status().unwrap();
        let mut c = LiveConfig::default();
        c.canvas.height = 2160;
        for (i, (h, v)) in [(2160, false), (1080, false), (1920, true)].into_iter().enumerate() {
            c.destinations.push(Destination {
                id: format!("d{i}"), platform: Platform::Custom, name: format!("d{i}"), url: "rtmp://127.0.0.1/x".into(), key: "k".into(),
                enabled: true, vertical: v, height: h, fps: 60, kbps: default_kbps(h, 60, v),
            });
        }
        let png_s = png.to_string_lossy().into_owned();
        let layers = vec![
            Resolved { layer: Layer::new("s", "s", LayerKind::Screen { monitor: 0 }, 0.0, 0.0, 1.0, 1.0), input: Input::Monitor { idx: 0, region: None } },
            Resolved { layer: Layer::new("w", "w", LayerKind::Window { title: "x".into() }, 0.55, 0.05, 0.4, 0.4), input: Input::Monitor { idx: 0, region: Some((100, 100, 800, 600)) } },
            Resolved { layer: Layer::new("l", "l", LayerKind::Image { path: png_s.clone() }, 0.02, 0.02, 0.15, 0.1), input: Input::File(png_s) },
            Resolved { layer: Layer::new("b", "b", LayerKind::Color { color: "#ff8800".into() }, 0.0, 0.9, 1.0, 0.1), input: Input::Color("#ff8800".into()) },
        ];
        let ports: Vec<(String, u16)> = (0..3).map(|i| (format!("d{i}"), 41000 + i as u16)).collect();
        let p = plan(&c, &layers, &ports, false);
        let mut args = p.encoder.clone();
        let last = args.len() - 1;
        args[last] = "-".into();
        let mut child = std::process::Command::new(ff).args(&args).stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let silence = vec![0u8; 48000 * 2 * 4 / 50];
        let t = std::time::Instant::now();
        let secs: u64 = std::env::var("BK_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(6);
        while t.elapsed().as_secs() < secs {
            if stdin.write_all(&silence).is_err() { break }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(stdin);
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).replace('\r', "\n");
        let lines: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        let first_errors: Vec<&&str> = lines.iter().filter(|l| !l.contains("Terminating") && !l.contains("Nothing was written") && !l.starts_with("frame=")).take(6).collect();
        println!("errors: {first_errors:#?}\nlast: {}", lines.last().unwrap_or(&""));
        assert!(lines.iter().rev().find(|l| l.starts_with("frame=")).is_some_and(|l| !l.starts_with("frame=    0")), "frames were made");
    }
}
