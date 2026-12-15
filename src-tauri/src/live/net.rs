// "ทดสอบเน็ต": how fast this computer can upload, and whether the enabled destinations fit in it.
// Sends 8 MB of zeros to Cloudflare's public speed test (no user data).

/// Thai advice: the destinations' total bitrate against 75 % of the measured upload.
pub fn suggest(upload_kbps: u32, total_kbps: u32) -> String {
    let mbps = |k: u32| format!("{:.0}", k as f32 / 1000.0);
    let budget = upload_kbps * 3 / 4;
    if total_kbps <= budget {
        format!("เน็ตอัปโหลด {} Mbps — พอสำหรับทุกช่องที่เปิด (รวม {} Mbps)", mbps(upload_kbps), mbps(total_kbps))
    } else {
        format!(
            "เน็ตอัปโหลด {} Mbps — ไม่พอ: ช่องที่เปิดรวม {} Mbps ควรใช้รวมไม่เกิน {} Mbps (ลดบิตเรต/ความละเอียด หรือปิดบางช่อง)",
            mbps(upload_kbps), mbps(total_kbps), mbps(budget)
        )
    }
}

/// Upload speed in kbps: 8 MB to Cloudflare's speed test, timed.
pub fn upload_kbps() -> Result<u32, String> {
    let body = vec![0u8; 8 * 1024 * 1024];
    let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(60)).build();
    let t = std::time::Instant::now();
    agent
        .post("https://speed.cloudflare.com/__up")
        .set("Content-Type", "application/octet-stream")
        .send_bytes(&body)
        .map_err(|e| format!("ทดสอบเน็ตไม่สำเร็จ: {e}"))?;
    let secs = t.elapsed().as_secs_f64().max(0.05);
    Ok((body.len() as f64 * 8.0 / 1000.0 / secs) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggest_warns_when_over_75_percent() {
        let ok = suggest(40000, 15000);
        assert!(ok.contains("พอ") && ok.contains("40"), "{ok}");
        let tight = suggest(20000, 16000);
        assert!(tight.contains("ไม่พอ") && tight.contains("15"), "says the most to use (75 % of 20 Mbps): {tight}");
    }
}
