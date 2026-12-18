// Text layers for ไลฟ์: the text is drawn once into a transparent PNG by libass (the same renderer as
// the burned subtitles, so Thai vowels and tone marks sit right), then shown like a picture layer.
use std::path::Path;

/// '#rrggbb' -> ASS '&H00BBGGRR'
pub(crate) fn ass_color(hex: &str) -> String {
    let h = hex.trim_start_matches('#');
    let h = if h.len() >= 6 { &h[..6] } else { "ffffff" };
    format!("&H00{}{}{}", &h[4..6], &h[2..4], &h[0..2]).to_uppercase()
}

/// One centred line (or lines) of text on a w x h transparent picture. `font_px` is the letter size in
/// pixels, `border_pct` the outline as a share (%) of it.
#[allow(clippy::too_many_arguments)]
pub fn text_ass(text: &str, font: &str, font_px: u32, color: &str, outline: &str, border_pct: f32, w: u32, h: u32) -> String {
    let ol = (font_px as f32 * border_pct / 100.0).round() as u32;
    let (fill, edge) = (ass_color(color), ass_color(outline));
    // braces start ASS commands and a backslash starts an escape: keep them out of the user's text
    let body = text.replace('\\', "＼").replace('{', "(").replace('}', ")").replace("\r\n", "\n").replace('\n', "\\N");
    [
        "[Script Info]".to_string(),
        "ScriptType: v4.00+".into(),
        format!("PlayResX: {w}"),
        format!("PlayResY: {h}"),
        "WrapStyle: 2".into(),
        "ScaledBorderAndShadow: yes".into(),
        String::new(),
        "[V4+ Styles]".into(),
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding".into(),
        format!("Style: T,{font},{font_px},{fill},{fill},{edge},&H80000000,-1,0,0,0,100,100,0,0,1,{ol},0,5,0,0,0,1"),
        String::new(),
        "[Events]".into(),
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text".into(),
        format!("Dialogue: 0,0:00:00.00,9:00:00.00,T,,0,0,0,,{body}"),
    ]
    .join("\r\n")
        + "\r\n"
}

/// Draws `ass` onto a transparent w x h PNG at `out`; fonts (Kanit / Prompt) are staged next to it.
pub fn render(ffmpeg: &Path, fonts: &[(String, Vec<u8>)], ass: &str, w: u32, h: u32, out: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let dir = out.parent().ok_or("ไม่พบโฟลเดอร์")?;
    std::fs::create_dir_all(dir.join("fonts")).map_err(|e| e.to_string())?;
    for (name, bytes) in fonts {
        let to = dir.join(name);
        if std::fs::metadata(&to).map(|m| m.len() as usize != bytes.len()).unwrap_or(true) {
            std::fs::write(&to, bytes).map_err(|e| e.to_string())?;
        }
    }
    // a picture left from before must not pass for this one if ffmpeg fails
    let _ = std::fs::remove_file(out);
    let ass_file = out.with_extension("ass");
    std::fs::write(&ass_file, ass).map_err(|e| e.to_string())?;
    let name = ass_file.file_name().unwrap().to_string_lossy().into_owned();
    // ffmpeg runs inside `dir` so the filter needs no Windows path (its ":" and "\" would need escaping)
    let r = std::process::Command::new(ffmpeg)
        .current_dir(dir)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("color=c=black@0:s={w}x{h},format=rgba")])
        .args(["-vf", &format!("ass={name}:fontsdir=fonts:alpha=1"), "-frames:v", "1"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.is_file() {
        return Err(format!("วาดข้อความไม่ได้: {}", String::from_utf8_lossy(&r.stderr).lines().last().unwrap_or("").trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_ass_is_centred_and_escaped() {
        let a = text_ass("สวัสดี {ทุกคน}\nบรรทัด\\2", "Kanit", 80, "#ffd84d", "#000000", 10.0, 1200, 300);
        assert!(a.contains("PlayResX: 1200\r\nPlayResY: 300"), "{a}");
        assert!(a.contains("Style: T,Kanit,80,&H004DD8FF,&H004DD8FF,&H00000000,"), "{a}");
        assert!(a.contains(",1,8,0,5,0,0,0,1"), "outline 8 px (10% of 80), centred: {a}");
        assert!(a.trim_end().ends_with(",สวัสดี (ทุกคน)\\Nบรรทัด＼2"), "{a}");
        assert_eq!(ass_color("#123456"), "&H00563412");
    }

    /// Draws Thai text into a PNG with the app's fonts and checks it is see-through with letters on it.
    #[test]
    #[ignore]
    fn live_text_png() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let fonts: Vec<(String, Vec<u8>)> = crate::burn::FONTS.iter().map(|f| (f.to_string(), std::fs::read(root.join("../ui").join(f)).unwrap())).collect();
        let dir = std::env::temp_dir().join(format!("bk-text-{}", std::process::id()));
        let out = dir.join("t.png");
        let ass = text_ass("สวัสดีครับ ยินดีต้อนรับ", "Kanit", 72, "#ffd84d", "#000000", 10.0, 900, 160);
        render(&root.join("bin/ffmpeg.exe"), &fonts, &ass, 900, 160, &out).unwrap();
        let img = image::open(&out).unwrap().to_rgba8();
        let (clear, solid) = img.pixels().fold((0, 0), |(c, s), p| if p[3] == 0 { (c + 1, s) } else if p[3] == 255 { (c, s + 1) } else { (c, s) });
        println!("{out:?}: clear {clear}, solid {solid}");
        assert!(clear > 1000 && solid > 1000);
    }
}
