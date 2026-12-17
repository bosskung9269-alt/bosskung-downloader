# BossKung Downloader

โปรแกรม Windows สำหรับโหลดวิดีโอจาก YouTube, TikTok, Facebook (Reel), Instagram, X และอีกกว่าพันเว็บ
วางลิงก์ → เลือกความละเอียด/เฟรมเรตที่คลิปมีจริง (สูงสุด 60fps) หรือเสียง MP3 → ดาวน์โหลด

เขียนด้วย Rust + Tauri 2 (หน้าจอ HTML/CSS/JS ใน WebView2) ใช้ [yt-dlp](https://github.com/yt-dlp/yt-dlp) เป็นตัวโหลด, ffmpeg รวมภาพกับเสียง และ Deno ให้ yt-dlp แก้ลิงก์ของ YouTube

## ดาวน์โหลด
โหลด **BossKung-Downloader-Setup.exe** จากหน้า [Releases](https://github.com/bosskung9269-alt/bosskung-downloader/releases/latest) แล้วเปิดติดตั้ง
(Windows 10/11 64-bit, ไม่ต้องใช้สิทธิ์ admin) — โปรแกรมตรวจหาเวอร์ชันใหม่และอัปเดตตัวเองได้จากปุ่ม Check Update

> Windows อาจขึ้น "Windows protected your PC" เพราะไฟล์ยังไม่ได้เซ็นชื่อดิจิทัล — กด More info → Run anyway

## โครงสร้าง
| ที่ | ทำอะไร |
|---|---|
| `src-tauri/src/formats.rs` | JSON ของ yt-dlp → รายการคุณภาพ (จัดกลุ่มความละเอียด+fps, ตัด >60fps, เลือก H.264 ก่อน) |
| `src-tauri/src/progress.rs` | อ่านบรรทัด progress ของ yt-dlp, แปลข้อความผิดพลาดเป็นไทย |
| `src-tauri/src/downloader.rs` | หา yt-dlp/ffmpeg, ดึงข้อมูลคลิป, คิวโหลดทีละงาน, ยกเลิก |
| `src-tauri/src/settings.rs` | จำโฟลเดอร์ปลายทาง/ชนิดไฟล์ (`%APPDATA%\BossKung Downloader\settings.json`) |
| `src-tauri/src/subtitle.rs` | ซับอัตโนมัติ: แปลงเสียงเป็น 16 kHz, ตัดเป็นท่อนไม่เกิน 10 วิตรงที่เงียบ, ถอดเสียงด้วย whisper.cpp (Vulkan) + โมเดล Thonburian, บันทึก .srt |
| `src-tauri/src/burn.rs` | ฝังซับลงวิดีโอด้วย FFmpeg (libass) + ภาพตัวอย่างเฟรมจริง, NVENC ถ้ามี ไม่งั้น x264; ซับพื้นใส .mov (QuickTime Animation + alpha) ไว้วางทับคลิปใน Premiere / CapCut |
| `ui/subs.js` | ซับ: รวมชิ้นข้อความเป็นคำไทย, จัดบรรทัด, แก้ไข, SRT, สไตล์ → ASS (คาราโอเกะ / คำเด้ง / Text hook) (พอร์ตจาก CutKit, เทสต์ `node --test ui/test/`) |
| `ui/fonts/` | ฟอนต์ Kanit / Prompt (OFL) สำหรับซับที่ฝังลงวิดีโอ |
| `src-tauri/src/live/` | ไลฟ์: ค่าตั้ง + stream key เข้ารหัส DPAPI (`config.rs`), คำสั่ง ffmpeg ตัวหลัก/ตัวส่งต่อ (`graph.rs`), เสียงไมค์ + ในเครื่อง WASAPI (`audio.rs`), รายการอุปกรณ์ (`devices.rs`), เซสชันพรีวิว/ไลฟ์ ต่อใหม่แยกช่อง (`session.rs`), ทดสอบเน็ต (`net.rs`) |
| `src-tauri/src/live/livesub.rs` | ซับสด: whisper-server ค้างโมเดล ตัดเสียงไมค์ตามจังหวะหยุด ถอดทีละชิ้น จัดบรรทัดไทย วาดด้วย libass ส่งภาพให้ตัวเข้ารหัสทาง localhost และเขียน .srt ตอนจบไลฟ์ |
| `ui/live.js` | ไลฟ์: ตัวช่วยของหน้าแท็บ (แพลตฟอร์ม กล่องกล้อง ข้อความสถานะ) เทสต์ `node --test ui/test/live.test.js` |
| `src-tauri/src/cover/` | AI Cover: อ่านโมเดลเสียง RVC (.pth) โดยไม่ใช้ Python (`pth.rs`, ไม่รันโค้ดในไฟล์), เลือกแบบโมเดลที่ฝังในโปรแกรมแล้วเขียน `voice.bin` (`voice.rs`), ContentVec + RMVPE + เสียง บน ONNX Runtime (`engine.rs`, `dsp.rs`), คลังเสียงใน `%APPDATA%\BossKung Downloader\voices` (`library.rs`), คิวงาน แยกเสียงร้อง → ร้องใหม่ → รวมกับดนตรี (`job.rs`) |
| `tools/rvc/export_pack.py` | สร้างไฟล์โมเดล AI Cover จาก RVC ทางการ (ContentVec, RMVPE, แบบโมเดลเสียง 6 แบบใน `src-tauri/assets/rvc/`) ตรวจกับ PyTorch ทุกไฟล์ |
| `src-tauri/src/link.rs` | อ่านลิงก์ `bosskung://download?url=…&mode=video\|audio` จาก Extension YT Custom UI: ลิงก์ YouTube เริ่มโหลดทันที ลิงก์เว็บอื่นแค่ใส่ในช่อง |
| `src-tauri/src/main.rs` | คำสั่งที่หน้าจอเรียกใช้ |
| `ui/` | หน้าจอ (เปิด `ui/index.html` ผ่านเว็บเซิร์ฟเวอร์ได้เลย จะใช้ข้อมูลตัวอย่างแทน) |
| `src-tauri/bin/` | yt-dlp.exe, ffmpeg.exe, ffprobe.exe, deno.exe (ตัวรัน JS ที่ YouTube ต้องใช้) ที่แถมไปกับตัวติดตั้ง (build.ps1 เตรียมให้) |
| `installer/` | ตัวติดตั้ง/ถอนการติดตั้งแบบ Custom (Tauri) — ติดตั้งรายผู้ใช้, ทางลัด, Apps & features; `--silent` ติดตั้งแบบไม่มีหน้าต่าง, `uninstall.exe --uninstall [--silent]` |
| `packer/` | บีบไฟล์โปรแกรม (tar + zstd) ต่อท้ายตัวติดตั้งเป็น Setup.exe ไฟล์เดียว |

เวอร์ชันของโปรแกรมอยู่ 3 ที่ ต้องแก้ให้ตรงกัน: `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, `installer/Cargo.toml`

## ปล่อยเวอร์ชันใหม่ (ปุ่ม Check Update)
1. `REPO` ใน `src-tauri/src/updater.rs` ชี้ไปที่ repo นี้ (ต้องเป็น public)
2. เพิ่มเลขเวอร์ชันทั้ง 3 ที่ แล้วรัน `build.ps1`
3. `gh release create v1.1.0 dist\BossKung-Downloader-Setup.exe --title "v1.1.0" --notes-file notes.md` (tag ต้องตรงกับเวอร์ชัน)
   ใน notes ใส่หัวข้อ `**มีอะไรใหม่**` ตามด้วยรายการ `- ...` — Modal อัปเดตในโปรแกรมจะแสดงรายการนี้
4. โปรแกรมเก่าจะเจอเวอร์ชันใหม่ตอนเปิด (หรือเมื่อกด Check Update) แล้วดาวน์โหลด ติดตั้งแบบเงียบ และเปิดตัวเองใหม่

## Build
ต้องมี: Visual Studio Build Tools (C++), Rust (`rustup`, stable-msvc), `cargo install tauri-cli`, ffmpeg บน PATH

```powershell
.\build.ps1        # ได้ dist\BossKung-Downloader-Setup.exe
.\build.ps1 -Dev   # เปิดโปรแกรมแบบพัฒนา
cd src-tauri; cargo test
```

## ข้อจำกัด
- คลิปส่วนตัว / จำกัดอายุ / ต้องล็อกอิน ยังโหลดไม่ได้
- ความละเอียดและ fps สูงสุดเท่าที่แพลตฟอร์มเก็บไว้ (TikTok ส่วนใหญ่ 1080p30)
- ใช้กับคลิปที่มีสิทธิ์โหลดเท่านั้น

## โปรแกรมของผู้อื่นที่แถมไป
yt-dlp (Unlicense), FFmpeg (GPLv3, build ของ gyan.dev) และ Deno (MIT) — รายละเอียด ลิงก์ซอร์สโค้ด และสัญญาอนุญาตอยู่ใน [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) (ติดตั้งไปพร้อมโปรแกรมด้วย)
