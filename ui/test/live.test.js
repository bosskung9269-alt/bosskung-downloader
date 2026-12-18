const test = require('node:test');
const assert = require('node:assert');
const L = require('../live.js');

test('camRect keeps the camera inside the picture and between 10% and 60% wide', () => {
  assert.deepStrictEqual(L.camRect({ left: -50, top: 900, width: 5000 }, { width: 640, height: 360 }), { x: 0, y: 0.4, w: 0.6 });
  assert.deepStrictEqual(L.camRect({ left: 320, top: 180, width: 10 }, { width: 640, height: 360 }), { x: 0.5, y: 0.5, w: 0.1 });
  const r = L.camRect({ left: 64, top: 36, width: 160 }, { width: 640, height: 360 });
  assert.deepStrictEqual(r, { x: 0.1, y: 0.1, w: 0.25 });
});

test('stateText says each state in Thai', () => {
  assert.strictEqual(L.stateText({ kind: 'off' }), 'ปิดอยู่');
  assert.strictEqual(L.stateText({ kind: 'connecting' }), 'กำลังเชื่อมต่อ…');
  assert.strictEqual(L.stateText({ kind: 'live', kbps: 8950, secs: 724 }), 'กำลังไลฟ์ · 9.0 Mbps · 12:04');
  assert.strictEqual(L.stateText({ kind: 'live', kbps: 6000, secs: 3725 }), 'กำลังไลฟ์ · 6.0 Mbps · 1:02:05');
  assert.strictEqual(L.stateText({ kind: 'retrying', in_secs: 4, reason: 'เน็ตหลุด' }), 'เน็ตหลุด · ต่อใหม่ใน 4 วิ');
  assert.strictEqual(L.stateText({ kind: 'live', kbps: 2400, secs: 65, slow: true }), 'อัปโหลดไม่ทัน · 2.4 Mbps · 1:05');
  assert.strictEqual(L.stateText({ kind: 'failed', reason: 'stream key ไม่ถูก' }), 'stream key ไม่ถูก');
});

test('totalKbps counts enabled destinations only', () => {
  assert.strictEqual(L.totalKbps([{ enabled: true, kbps: 9000 }, { enabled: false, kbps: 35000 }, { enabled: true, kbps: 6000 }]), 15000);
  assert.strictEqual(L.totalKbps([]), 0);
});

test('newDest fits the platform: TikTok vertical, Facebook at most 1080p, YouTube up to the canvas', () => {
  const canvas = { height: 2160, fps: 60 };
  const t = L.newDest('tiktok', canvas, { url: '', kbps: 6000 }, []);
  assert.deepStrictEqual([t.vertical, t.height, t.fps, t.kbps, t.name, t.enabled], [true, 1920, 60, 6000, 'TikTok', true]);
  assert.strictEqual(L.newDest('facebook', canvas, { url: 'rtmps://f/', kbps: 9000 }, []).height, 1080);
  const y = L.newDest('youtube', canvas, { url: 'rtmp://y', kbps: 35000 }, []);
  assert.deepStrictEqual([y.vertical, y.height, y.url, y.key], [false, 2160, 'rtmp://y', '']);
  const ids = new Set([y.id]);
  assert.ok(!ids.has(L.newDest('youtube', canvas, { url: '', kbps: 1 }, [y]).id), 'ids are unique');
  assert.strictEqual(L.newDest('youtube', canvas, { url: '', kbps: 1 }, [y]).name, 'YouTube 2', 'second of a platform is numbered');
});

test('mbps shows one decimal', () => {
  assert.strictEqual(L.mbps(35000), '35.0');
  assert.strictEqual(L.mbps(6500), '6.5');
});

test('statsText shows fps, drops and the card load', () => {
  assert.strictEqual(L.statsText({ encoderFps: 59.6, dropped: 0, gpu: 28, nvenc: 57 }, 15000), '60 fps · การ์ดจอ 28% · ตัวเข้ารหัส 57% · รวม 15.0 Mbps');
  assert.strictEqual(L.statsText({ encoderFps: 52, dropped: 7, gpu: null, nvenc: null }, 9000), '52 fps · เฟรมหลุด 7 · รวม 9.0 Mbps');
});

// ---- scenes and layers ----
const sceneOf = (...layers) => ({ id: 's1', name: 'ฉากหลัก', layers });

test('addLayer puts the new layer on top with defaults for its kind', () => {
  const s = sceneOf({ id: 'layer-1', name: 'จอ 1', kind: 'screen', monitor: 0, visible: true, locked: false, x: 0, y: 0, w: 1, h: 1, crop: { l: 0, t: 0, r: 0, b: 0 }, opacity: 1 });
  const cam = L.addLayer(s, 'camera', { device: 'Cam' });
  assert.strictEqual(s.layers[s.layers.length - 1], cam, 'on top');
  assert.deepStrictEqual([cam.kind, cam.device, cam.name, cam.visible, cam.opacity], ['camera', 'Cam', 'กล้อง', true, 1]);
  assert.ok(cam.x + cam.w <= 1 && cam.y + cam.h <= 1, 'inside the picture');
  const t = L.addLayer(s, 'text', {});
  assert.deepStrictEqual([t.kind, t.text, t.font, t.color], ['text', 'ข้อความ', 'Kanit', '#ffffff']);
  const ids = s.layers.map((l) => l.id);
  assert.strictEqual(new Set(ids).size, ids.length, 'ids are unique');
  assert.strictEqual(L.addLayer(s, 'image', { path: 'C:\\pics\\logo.png' }).name, 'logo.png');
  assert.strictEqual(L.addLayer(s, 'color', {}).color, '#000000');
});

test('moveLayer goes up (toward the top) and down, and stops at the ends', () => {
  const s = sceneOf({ id: 'a' }, { id: 'b' }, { id: 'c' });
  L.moveLayer(s, 'a', +1);
  assert.deepStrictEqual(s.layers.map((l) => l.id), ['b', 'a', 'c']);
  L.moveLayer(s, 'c', +1);
  assert.deepStrictEqual(s.layers.map((l) => l.id), ['b', 'a', 'c'], 'already on top');
  L.moveLayer(s, 'b', -1);
  assert.deepStrictEqual(s.layers.map((l) => l.id), ['b', 'a', 'c'], 'already at the bottom');
});

test('reorder drops a layer at a place in the list shown top first', () => {
  // shown top first: c, b, a; drag "a" (shown last) to the top
  const s = sceneOf({ id: 'a' }, { id: 'b' }, { id: 'c' });
  L.reorder(s, 'a', 0);
  assert.deepStrictEqual(s.layers.map((l) => l.id), ['b', 'c', 'a']);
  L.reorder(s, 'a', 2);
  assert.deepStrictEqual(s.layers.map((l) => l.id), ['a', 'b', 'c']);
});

test('layer boxes and preview pixels convert both ways and stay inside', () => {
  const box = { width: 640, height: 360 };
  assert.deepStrictEqual(L.layerToBox({ x: 0.5, y: 0.25, w: 0.25, h: 0.5 }, box), { left: 320, top: 90, width: 160, height: 180 });
  assert.deepStrictEqual(L.boxToLayer({ left: -20, top: 300, width: 160, height: 180 }, box), { x: 0, y: 0.5, w: 0.25, h: 0.5 });
  assert.deepStrictEqual(L.boxToLayer({ left: 0, top: 0, width: 2, height: 2 }, box), { x: 0, y: 0, w: 0.02, h: 0.02 }, 'not smaller than 2%');
});

test('onAirDiffers tells when edits are not on air yet', () => {
  const a = { activeScene: 's1', scenes: [sceneOf({ id: 'a', x: 0 })] };
  const b = JSON.parse(JSON.stringify(a));
  assert.strictEqual(L.onAirDiffers(a, b), false);
  b.scenes[0].layers[0].x = 0.1;
  assert.strictEqual(L.onAirDiffers(a, b), true);
  const c = JSON.parse(JSON.stringify(a)); c.activeScene = 's2';
  assert.strictEqual(L.onAirDiffers(a, c), true);
  // only the scene on air counts: another scene added or edited does not change the picture
  const d = JSON.parse(JSON.stringify(a)); d.scenes.push(sceneOf({ id: 'z' })); d.scenes[1].id = 's9';
  assert.strictEqual(L.onAirDiffers(a, d), false);
});

test('newScene copies the scene it starts from, with new ids', () => {
  const cfg = { scenes: [sceneOf({ id: 'layer-1', kind: 'screen' })], activeScene: 's1' };
  const s = L.newScene(cfg, 'เล่นเกม', cfg.scenes[0]);
  assert.strictEqual(cfg.scenes.length, 2);
  assert.notStrictEqual(s.id, 's1');
  assert.strictEqual(s.layers.length, 1);
  assert.notStrictEqual(s.layers[0], cfg.scenes[0].layers[0], 'a copy, not the same layer');
  assert.strictEqual(L.newScene(cfg, 'ว่าง').layers.length, 0);
});

// ---- ซับสด ----
test('a live-subtitle layer starts as a bar near the bottom with a half see-through box', () => {
  const s = { id: 's', name: 's', layers: [] };
  const l = L.addLayer(s, 'livesub', {});
  assert.deepStrictEqual([l.kind, l.name, l.font, l.lines, l.boxOpacity, l.boxColor, l.color], ['livesub', 'ซับสด', 'Kanit', 2, 0.5, '#000000', '#ffffff']);
  assert.deepStrictEqual([l.x, l.y, l.w, l.h], [0.08, 0.78, 0.84, 0.16]);
});

test('subText says how the live subtitles are doing', () => {
  assert.strictEqual(L.subText({ on: true, ready: true, lag: 2.46, gpu: true, note: null }), 'ซับสด · ตามหลัง ~2.5 วิ · การ์ดจอ');
  assert.strictEqual(L.subText({ on: true, ready: true, lag: 0, gpu: false, note: null }), 'ซับสด · พร้อม · CPU');
  assert.strictEqual(L.subText({ on: true, ready: false, lag: 0, gpu: false, note: null }), 'ซับสด · กำลังโหลดตัวถอดเสียง…');
  assert.strictEqual(L.subText({ on: false, ready: true, lag: 1, gpu: true, note: null }), 'ซับสด · ปิดอยู่');
  assert.strictEqual(L.subText({ on: true, ready: true, lag: 3, gpu: true, note: 'ถอดเสียงไม่ทัน ข้ามบางช่วง' }), 'ซับสด · ถอดเสียงไม่ทัน ข้ามบางช่วง');
  assert.strictEqual(L.subText(null), '');
});
