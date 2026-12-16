// "ไลฟ์": capture the screen or a window + webcam + mic + desktop sound and stream to several
// RTMP(S) destinations at once, up to 4K60.
//
// One encoder ffmpeg captures, composes and encodes once per output profile; each destination gets its
// copy as MPEG-TS on a local UDP port, and a pusher ffmpeg per destination relays it (-c copy) to RTMP,
// so a dropped destination reconnects alone. Rust captures the sound (WASAPI) and feeds the encoder's
// stdin; the encoder also writes a small MJPEG preview to stdout.
//
// GPU graph, measured 2026-12-15 on an RTX 3050 (screen 1920x1080@60, synthetic 1280x720 camera,
// encoding to -f null, nothing sent out):
//   - ddagrab -> hwmap=derive_device=cuda fails (no D3D11 -> CUDA derive): not usable.
//   - CPU overlay at 4K: CPU bound, 52 fps.
//   - Chosen: capture (ddagrab / gfxcapture) -> hwdownload,format=bgra,format=nv12,hwupload_cuda;
//     camera scale,format=nv12,hwupload_cuda; overlay_cuda; split; scale_cuda per profile; h264_nvenc.
//     4K60 + 1080p60 + 1080x1920@60: preset p5 = NVENC 99 %, 51 fps (too slow); p3 = 57 %, 58 fps;
//     p1 = 40 %, 58 fps. 4K60 alone at p5 = 74 %, 59 fps. So: p5 for one encode, p3 for two or more.
//   - gfxcapture (window) only sends frames when the window changes: follow it with fps=<canvas fps>.
//   - No NVIDIA: ddagrab,hwdownload -> CPU overlay -> libx264 veryfast, 1080p30 runs at 30 fps.

pub mod config;
pub mod graph;
pub mod audio;
pub mod devices;
pub mod session;
pub mod net;
pub mod text;
pub mod livesub;
