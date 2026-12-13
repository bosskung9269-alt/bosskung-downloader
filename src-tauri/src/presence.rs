// Discord Rich Presence: shows what BossKung Downloader is doing on the user's Discord profile.
// The page sends the wanted text; a background thread pushes it to Discord at most every 15 s
// (Discord's own limit) and reconnects quietly when Discord is closed or restarted.
use discord_rich_presence::{activity, DiscordIpc, DiscordIpcClient};
use serde::Deserialize;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The Discord application ("BossKung Downloader" in the Discord Developer Portal). Empty = off.
pub const APP_ID: &str = "1581218580278677516";

const MIN_GAP: Duration = Duration::from_secs(15);
const RETRY: Duration = Duration::from_secs(30);

#[derive(Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Status {
    /// false = clear the presence (turned off in settings)
    pub enabled: bool,
    /// first line, e.g. "กำลังโหลด: ชื่อคลิป"
    pub details: String,
    /// second line, e.g. "45% · YouTube"
    pub state: String,
    /// busy since (unix seconds) - Discord shows "elapsed"
    pub since: Option<i64>,
}

pub struct Presence {
    tx: Mutex<Sender<Status>>,
}

impl Presence {
    pub fn start() -> Self {
        let (tx, rx) = channel::<Status>();
        std::thread::spawn(move || {
            if APP_ID.is_empty() {
                for _ in rx {} // nothing to talk to; just drain
                return;
            }
            let mut client: Option<DiscordIpcClient> = None;
            let mut wanted = Status::default();
            let mut shown: Option<Status> = None;
            let mut last_send = Instant::now() - MIN_GAP;
            let mut last_try = Instant::now() - RETRY;
            loop {
                // wake up for new status, or to retry / send a held-back update
                match rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(s) => wanted = s,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                while let Ok(s) = rx.try_recv() {
                    wanted = s;
                }
                if shown.as_ref() == Some(&wanted) || last_send.elapsed() < MIN_GAP {
                    continue;
                }
                if client.is_none() {
                    if !wanted.enabled || last_try.elapsed() < RETRY {
                        continue;
                    }
                    last_try = Instant::now();
                    client = connect();
                    if client.is_none() {
                        continue;
                    }
                }
                let c = client.as_mut().unwrap();
                let ok = if wanted.enabled { send(c, &wanted) } else { c.clear_activity().is_ok() };
                last_send = Instant::now();
                if ok {
                    shown = Some(wanted.clone());
                } else {
                    let _ = c.close();
                    client = None; // Discord went away; try again later
                    shown = None;
                }
            }
            if let Some(mut c) = client {
                let _ = c.close();
            }
        });
        Presence { tx: Mutex::new(tx) }
    }

    pub fn set(&self, s: Status) {
        let _ = self.tx.lock().unwrap().send(s);
    }
}

fn connect() -> Option<DiscordIpcClient> {
    let mut c = DiscordIpcClient::new(APP_ID).ok()?;
    c.connect().ok()?;
    Some(c)
}

/// Discord rejects fields shorter than 2 or longer than 128 characters.
pub fn fit(s: &str) -> String {
    let mut out: String = s.chars().take(128).collect();
    if s.chars().count() > 128 {
        out = out.chars().take(127).collect::<String>() + "…";
    }
    while out.chars().count() < 2 {
        out.push(' ');
    }
    out
}

fn send(c: &mut DiscordIpcClient, s: &Status) -> bool {
    let details = fit(&s.details);
    let state = fit(&s.state);
    let mut a = activity::Activity::new()
        .details(&details)
        .assets(activity::Assets::new().large_image("logo").large_text("BossKung Downloader"));
    if !s.state.trim().is_empty() {
        a = a.state(&state);
    }
    if let Some(t) = s.since {
        a = a.timestamps(activity::Timestamps::new().start(t));
    }
    if c.set_activity(a).is_err() {
        return false;
    }
    // the crate never reads Discord's answer: read it, so a refusal is noticed and replies don't pile up
    match c.recv() {
        Ok((_, v)) if v.get("evt").and_then(|e| e.as_str()) == Some("ERROR") => {
            eprintln!("discord refused the status: {v}");
            true // connected, just this text refused; don't reconnect in a loop
        }
        Ok(_) => true,
        Err(_) => false,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// cargo test live_presence -- --ignored --nocapture  (Discord must be open; shows a status for 25 s)
    #[test]
    #[ignore]
    fn live_presence() {
        let mut c = connect().expect("Discord is not running, or the app id is wrong");
        let s = Status { enabled: true, details: "กำลังโหลด: ทดสอบ BossKung Downloader".into(), state: "45% · YouTube".into(), since: Some(1_797_062_000) };
        assert!(send(&mut c, &s), "set_activity failed");
        println!("status sent - check your Discord profile");
        std::thread::sleep(Duration::from_secs(25));
        let _ = c.clear_activity();
        let _ = c.close();
    }

    #[test]
    fn fits_discord_limits() {
        assert_eq!(fit("a"), "a ");
        assert_eq!(fit("กำลังโหลด"), "กำลังโหลด");
        let long = "ก".repeat(200);
        let f = fit(&long);
        assert_eq!(f.chars().count(), 128);
        assert!(f.ends_with('…'));
    }
}
