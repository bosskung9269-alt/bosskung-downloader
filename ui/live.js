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

// ---- scenes and layers (same shape as the app's settings: layers bottom to top) ----
const KINDS = {
  screen: { name: 'จอ', icon: '🖥', box: [0, 0, 1, 1] },
  window: { name: 'หน้าต่าง', icon: '🪟', box: [0.25, 0.25, 0.5, 0.5] },
  camera: { name: 'กล้อง', icon: '📷', box: [0.72, 0.68, 0.25, 0.25] },
  image: { name: 'รูป', icon: '🖼', box: [0.02, 0.03, 0.2, 0.2] },
  text: { name: 'ข้อความ', icon: '🔤', box: [0.1, 0.8, 0.8, 0.12] },
  video: { name: 'วิดีโอ', icon: '🎞', box: [0.3, 0.3, 0.4, 0.4] },
  color: { name: 'กล่องสี', icon: '▭', box: [0, 0.88, 1, 0.12] },
  livesub: { name: 'ซับสด', icon: '💬', box: [0.08, 0.78, 0.84, 0.16] },
};

const fileName = (p) => String(p || '').split(/[\\/]/).pop();

function uniqueId(prefix, taken) {
  let n = taken.length + 1, id;
  do { id = `${prefix}-${n++}`; } while (taken.includes(id));
  return id;
}

function allLayerIds(scene) { return scene.layers.map((l) => l.id); }

// A new layer of `kind` on top of `scene`; `opts` = the kind's own fields (device, path, title, monitor…).
function addLayer(scene, kind, opts) {
  const k = KINDS[kind] || KINDS.color;
  const [x, y, w, h] = k.box;
  const base = { id: uniqueId('layer', allLayerIds(scene)), name: k.name, kind, visible: true, locked: false, x, y, w, h, crop: { l: 0, t: 0, r: 0, b: 0 }, opacity: 1 };
  const own = {
    screen: { monitor: 0 },
    window: { title: '' },
    camera: { device: '' },
    image: { path: '' },
    video: { path: '' },
    text: { text: 'ข้อความ', font: 'Kanit', size: 7, color: '#ffffff', outline: '#000000', border: 9 },
    color: { color: '#000000' },
    livesub: { font: 'Kanit', size: 6, color: '#ffffff', outline: '#000000', border: 9, boxColor: '#000000', boxOpacity: 0.5, lines: 2 },
  }[kind] || {};
  const l = Object.assign(base, own, opts || {});
  if ((kind === 'image' || kind === 'video') && l.path) l.name = fileName(l.path);
  if (kind === 'window' && l.title) l.name = l.title.length > 28 ? l.title.slice(0, 27) + '…' : l.title;
  if (kind === 'screen') l.name = `จอ ${l.monitor + 1}`;
  scene.layers.push(l);
  return l;
}

// dir +1 = one step toward the top of the picture, -1 = toward the bottom
function moveLayer(scene, id, dir) {
  const i = scene.layers.findIndex((l) => l.id === id), j = i + dir;
  if (i < 0 || j < 0 || j >= scene.layers.length) return;
  const [l] = scene.layers.splice(i, 1);
  scene.layers.splice(j, 0, l);
}

// drag in the list shown top first: put `id` at position `to` (0 = top of the list = top of the picture)
function reorder(scene, id, to) {
  const i = scene.layers.findIndex((l) => l.id === id);
  if (i < 0) return;
  const [l] = scene.layers.splice(i, 1);
  const at = Math.max(0, Math.min(scene.layers.length, scene.layers.length - to));
  scene.layers.splice(at, 0, l);
}

const r4 = (v) => Math.round(v * 10000) / 10000;

function layerToBox(l, box) {
  return { left: Math.round(l.x * box.width), top: Math.round(l.y * box.height), width: Math.round(l.w * box.width), height: Math.round(l.h * box.height) };
}

// a box dragged over the preview (pixels) -> shares of the picture, inside it, at least 2%
function boxToLayer(px, box) {
  const w = r4(clamp(px.width / box.width, 0.02, 1)), h = r4(clamp(px.height / box.height, 0.02, 1));
  return { x: r4(clamp(px.left / box.width, 0, 1 - w)), y: r4(clamp(px.top / box.height, 0, 1 - h)), w, h };
}

// what is on air: the active scene and its layers (other scenes do not change the picture)
// the live subtitles' line in the bar ("live-state" liveSub)
function subText(s) {
  if (!s) return '';
  if (s.note) return `ซับสด · ${s.note}`;
  if (!s.on) return 'ซับสด · ปิดอยู่';
  if (!s.ready) return 'ซับสด · กำลังโหลดตัวถอดเสียง…';
  const where = s.gpu ? 'การ์ดจอ' : 'CPU';
  return s.lag > 0 ? `ซับสด · ตามหลัง ~${(Math.round(s.lag * 10) / 10).toFixed(1)} วิ · ${where}` : `ซับสด · พร้อม · ${where}`;
}

const onAir = (c) => JSON.stringify({ a: c.activeScene, s: (c.scenes.find((s) => s.id === c.activeScene) || c.scenes[0] || {}).layers });
const onAirDiffers = (a, b) => onAir(a) !== onAir(b);

// a new scene (a copy of `from` when given) added to the config
function newScene(cfg, name, from) {
  const id = uniqueId('scene', cfg.scenes.map((s) => s.id));
  const layers = from ? JSON.parse(JSON.stringify(from.layers)) : [];
  const s = { id, name, layers };
  cfg.scenes.push(s);
  return s;
}

const api = { PLATFORMS, HEIGHTS, KINDS, camRect, mbps, clock, stateText, totalKbps, statsText, newDest, addLayer, moveLayer, reorder, layerToBox, boxToLayer, onAirDiffers, newScene, fileName, subText };
if (typeof module !== 'undefined' && module.exports) module.exports = api;
else root.Live = api;
})(typeof window !== 'undefined' ? window : globalThis);
