// ไลฟ์: small pure helpers for the tab (no DOM). Loaded by index.html (window.Live) and by node tests.
(function (root) {
'use strict';

// Platforms the tab offers; caps are what each one takes (the Rust side warns with the same numbers).
const PLATFORMS = {
  youtube: { name: 'YouTube', icon: '▶', maxHeight: 2160, vertical: false, hint: 'YouTube Studio → ไลฟ์ → คีย์สตรีม' },
  facebook: { name: 'Facebook', icon: 'f', maxHeight: 1080, vertical: false, hint: 'Facebook → Live Producer → ใช้คีย์สตรีม' },
  tiktok: { name: 'TikTok', icon: '♪', maxHeight: 1920, vertical: true, hint: 'TikTok LIVE → Server URL และ Stream key (บัญชีที่ได้สิทธิ์เท่านั้น)' },
  custom: { name: 'RTMP', icon: '⇪', maxHeight: 2160, vertical: false, hint: 'ใส่ server URL (rtmp:// หรือ rtmps://) และ stream key' },
};

const HEIGHTS = [720, 1080, 1440, 2160];

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
const round3 = (v) => Math.round(v * 1000) / 1000;

// The camera box dragged over the preview (pixels) -> shares of the picture. The camera is taken as
// 16:9 like the picture, so its height share equals its width share.
function camRect(px, box) {
  const w = round3(clamp(px.width / box.width, 0.1, 0.6));
  const x = round3(clamp(px.left / box.width, 0, 1 - w));
  const y = round3(clamp(px.top / box.height, 0, 1 - w));
  return { x, y, w };
}

const mbps = (kbps) => (Math.round(kbps / 100) / 10).toFixed(1);

function clock(secs) {
  const h = Math.floor(secs / 3600), m = Math.floor(secs / 60) % 60, s = secs % 60;
  const p = (n) => String(n).padStart(2, '0');
  return h ? `${h}:${p(m)}:${p(s)}` : `${m}:${p(s)}`;
}

// A destination's state from the session ("live-state") as one Thai line.
function stateText(st) {
  switch (st && st.kind) {
    case 'connecting': return 'กำลังเชื่อมต่อ…';
    case 'live': return `${st.slow ? 'อัปโหลดไม่ทัน' : 'กำลังไลฟ์'} · ${mbps(st.kbps)} Mbps · ${clock(st.secs)}`;
    case 'retrying': return `${st.reason} · ต่อใหม่ใน ${st.in_secs} วิ`;
    case 'failed': return st.reason;
    default: return 'ปิดอยู่';
  }
}

const totalKbps = (dests) => dests.filter((d) => d.enabled).reduce((s, d) => s + d.kbps, 0);

// the bar under the destinations while previewing / live
function statsText(s, total) {
  const parts = [];
  if (s.encoderFps) parts.push(`${Math.round(s.encoderFps)} fps`);
  if (s.dropped) parts.push(`เฟรมหลุด ${s.dropped}`);
  if (s.gpu != null) parts.push(`การ์ดจอ ${s.gpu}%`);
  if (s.nvenc != null) parts.push(`ตัวเข้ารหัส ${s.nvenc}%`);
  parts.push(`รวม ${mbps(total)} Mbps`);
  return parts.join(' · ');
}

// A new destination for `platform`; `defaults` = { url, kbps } from the app (live_defaults).
function newDest(platform, canvas, defaults, existing) {
  const p = PLATFORMS[platform] || PLATFORMS.custom;
  const height = p.vertical ? 1920 : Math.min(canvas.height, p.maxHeight);
  const same = existing.filter((d) => d.platform === platform).length;
  let n = existing.length + 1, id;
  do { id = `${platform}-${n++}`; } while (existing.some((d) => d.id === id));
  return {
    id, platform, name: same ? `${p.name} ${same + 1}` : p.name,
    url: defaults.url, key: '', enabled: true, vertical: p.vertical,
    height, fps: canvas.fps, kbps: defaults.kbps,
  };
}

const api = { PLATFORMS, HEIGHTS, camRect, mbps, clock, stateText, totalKbps, statsText, newDest };
if (typeof module !== 'undefined' && module.exports) module.exports = api;
else root.Live = api;
})(typeof window !== 'undefined' ? window : globalThis);
