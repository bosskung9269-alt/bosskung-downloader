const test = require('node:test');
const assert = require('node:assert');
const C = require('../cover.js');

const v = (id, name, o = {}) => ({ id, name, fav: false, uses: 0, created: 0, kind: 'v2-40k', ...o });

test('search matches any part of the name, Thai or English, ignoring case and spaces', () => {
  const all = [v('a', 'Boss Voice'), v('b', 'เสียงพี่บอส'), v('c', 'Kitty')];
  assert.deepStrictEqual(C.filterVoices(all, 'boss', 'used').map((x) => x.id), ['a']);
  assert.deepStrictEqual(C.filterVoices(all, '  พี่บอส ', 'used').map((x) => x.id), ['b']);
  assert.deepStrictEqual(C.filterVoices(all, '', 'used').length, 3);
});

test('sorting: favourites first, then by the chosen order', () => {
  const all = [v('a', 'ข', { uses: 1, created: 5 }), v('b', 'ก', { uses: 9, created: 1 }), v('c', 'ค', { fav: true, created: 2 })];
  assert.deepStrictEqual(C.filterVoices(all, '', 'used').map((x) => x.id), ['c', 'b', 'a']);
  assert.deepStrictEqual(C.filterVoices(all, '', 'new').map((x) => x.id), ['c', 'a', 'b']);
  assert.deepStrictEqual(C.filterVoices(all, '', 'name').map((x) => x.id), ['c', 'b', 'a']);
});

test('voice kind reads as version and sample rate', () => {
  assert.strictEqual(C.kindText('v2-40k'), 'RVC v2 · 40k');
  assert.strictEqual(C.kindText(''), 'RVC');
});

test('job status text for every stage', () => {
  assert.strictEqual(C.stageText({ state: 'queued' }), 'รอคิว…');
  assert.strictEqual(C.stageText({ state: 'pack', percent: 42.4 }), 'โหลดโมเดล AI (ครั้งแรก) 42%');
  assert.strictEqual(C.stageText({ state: 'fetching', percent: 10 }), 'กำลังโหลดเพลง 10%');
  assert.strictEqual(C.stageText({ state: 'separating', percent: 50, device: 'Gpu' }), 'แยกเสียงร้องออกจากดนตรี 50% · การ์ดจอ');
  assert.strictEqual(C.stageText({ state: 'voice', percent: 99.6 }), 'ร้องด้วยเสียงใหม่ 99%');
  assert.strictEqual(C.stageText({ state: 'mixing' }), 'รวมเสียงร้องกับดนตรี…');
  assert.strictEqual(C.stageText({ state: 'done' }), 'เสร็จแล้ว');
  assert.strictEqual(C.stageText({ state: 'error', message: 'พัง' }), 'ไม่สำเร็จ: พัง');
  assert.strictEqual(C.stageText({ state: 'cancelled' }), 'ยกเลิกแล้ว');
});

test('overall progress walks through the stages without going back', () => {
  const order = [
    { state: 'queued' }, { state: 'fetching', percent: 50 }, { state: 'decoding' }, { state: 'separating', percent: 0 },
    { state: 'separating', percent: 100 }, { state: 'content' }, { state: 'pitch' }, { state: 'voice', percent: 0 },
    { state: 'voice', percent: 100 }, { state: 'mixing' }, { state: 'done' },
  ];
  let last = -1;
  for (const p of order) {
    const x = C.overall(p);
    assert.ok(x >= last && x <= 100, `${p.state} ${x} after ${last}`);
    last = x;
  }
  assert.strictEqual(C.overall({ state: 'done' }), 100);
});

test('a source is a link or a path, and gets a title', () => {
  assert.deepStrictEqual(C.source(' https://youtu.be/x '), { value: 'https://youtu.be/x', link: true, title: '' });
  assert.deepStrictEqual(C.source('C:\\เพลง\\รักเธอ.mp3'), { value: 'C:\\เพลง\\รักเธอ.mp3', link: false, title: 'รักเธอ' });
  assert.strictEqual(C.source('   '), null);
});

test('key names: major with flats except F#, minor with the usual spelling', () => {
  assert.deepStrictEqual([0, 1, 3, 6, 7, 8, 10].map((t) => C.keyName({ tonic: t, minor: false })), ['C', 'Db', 'Eb', 'F#', 'G', 'Ab', 'Bb']);
  assert.deepStrictEqual([1, 3, 8, 9, 10].map((t) => C.keyName({ tonic: t, minor: true })), ['C#m', 'Ebm', 'G#m', 'Am', 'Bbm']);
});

test('the key control names the song key and the new one', () => {
  const G = { tonic: 7, minor: false };
  assert.strictEqual(C.keyText(G, 0), 'G (คีย์เดิม)');
  assert.strictEqual(C.keyText(G, 2), 'G → A (+2)');
  assert.strictEqual(C.keyText(G, -3), 'G → E (−3)');
  assert.strictEqual(C.keyText(G, 5), 'G → C (+5)');
  assert.strictEqual(C.keyText(G, 12), 'G → G สูงขึ้น 1 ออกเตฟ (+12)');
  assert.strictEqual(C.keyText(G, -14), 'G → F ต่ำลง 1 ออกเตฟ (−14)');
  assert.strictEqual(C.keyText({ tonic: 9, minor: true }, 3), 'Am → Cm (+3)');
  // unknown key: just how far
  assert.strictEqual(C.keyText(null, 0), 'คีย์เดิม');
  assert.strictEqual(C.keyText(null, 2), 'ขึ้น 2 คีย์');
  assert.strictEqual(C.keyText(null, -12), 'ลง 12 คีย์ (1 ออกเตฟ)');
});

test('the singer range: in keys, whole octaves named', () => {
  assert.strictEqual(C.rangeText(12), 'สูงขึ้น 1 ออกเตฟ');
  assert.strictEqual(C.rangeText(-12), 'ต่ำลง 1 ออกเตฟ');
  assert.strictEqual(C.rangeText(10), 'สูงขึ้น 10 คีย์');
  assert.strictEqual(C.rangeText(-3), 'ต่ำลง 3 คีย์');
  assert.strictEqual(C.rangeText(0), 'ช่วงเสียงเดิม');
});

test('the music follows the vocals to stay in key (same as the app)', () => {
  assert.deepStrictEqual(C.shifts(0, 12), { music: 0, vocals: 12 });
  assert.deepStrictEqual(C.shifts(0, 10), { music: -2, vocals: 10 });
  assert.deepStrictEqual(C.shifts(0, -9), { music: 3, vocals: -9 });
  assert.deepStrictEqual(C.shifts(0, 5), { music: 5, vocals: 5 });
  assert.deepStrictEqual(C.shifts(0, 6), { music: -6, vocals: 6 });
  assert.deepStrictEqual(C.shifts(0, -6), { music: 6, vocals: -6 });
  assert.deepStrictEqual(C.shifts(1, 10), { music: -1, vocals: 11 });
  assert.strictEqual(C.rangeNote(0, 10), 'ดนตรีลง 2 คีย์ตาม ให้คีย์ตรงกับเสียงร้อง');
  assert.strictEqual(C.rangeNote(0, 12), 'ดนตรีคีย์เดิม เสียงร้องห่าง 1 ออกเตฟพอดี');
  assert.strictEqual(C.rangeNote(0, 0), '');
});

test('a voice remembered with one number gets key and range apart', () => {
  assert.deepStrictEqual(C.splitShift(12, 0), { key: 0, range: 12 });
  assert.deepStrictEqual(C.splitShift(-10, 0), { key: 2, range: -12 });
  assert.deepStrictEqual(C.splitShift(3, 0), { key: 3, range: 0 });
  assert.deepStrictEqual(C.splitShift(-2, 10), { key: -2, range: 10 });
  assert.deepStrictEqual(C.splitShift(30, 50), { key: 6, range: 12 });
  assert.deepStrictEqual(C.splitShift(undefined, undefined), { key: 0, range: 0 });
});

test('a cover job says the music key and the singer range', () => {
  const G = { tonic: 7, minor: false };
  assert.strictEqual(C.coverText(G, 2, 0), 'G → A (+2)');
  assert.strictEqual(C.coverText(G, 0, 12), 'G (คีย์เดิม) · ร้องสูงขึ้น 1 ออกเตฟ');
  assert.strictEqual(C.coverText(G, 0, 10), 'G → F (−2) · ร้องสูงขึ้น 10 คีย์');
  assert.strictEqual(C.coverText(null, -1, -12), 'ลง 1 คีย์ · ร้องต่ำลง 1 ออกเตฟ');
  assert.strictEqual(C.coverText(null, 0, 0), '');
});

test('vocal effect presets: none first, every card named and described', () => {
  assert.strictEqual(C.FX[0].id, 'none');
  assert.deepStrictEqual(C.FX.map((f) => f.id), ['none', 'pop', 'ballad', 'luktung', 'hiphop', 'rock', 'acoustic', 'hall']);
  assert.ok(C.FX.every((f) => f.name && f.desc && f.icon));
  assert.strictEqual(C.fxName('luktung'), 'ลูกทุ่ง');
  assert.strictEqual(C.fxName('none'), '');
  assert.strictEqual(C.fxName('nope'), '');
});

test('the reverb amount reads in words', () => {
  assert.strictEqual(C.amountText(0), 'แห้ง ไม่มีเสียงก้อง');
  assert.strictEqual(C.amountText(50), 'ก้องน้อย (50%)');
  assert.strictEqual(C.amountText(100), 'ปกติ (100%)');
  assert.strictEqual(C.amountText(160), 'ก้องมาก (160%)');
  assert.strictEqual(C.amountText(200), 'ก้องสุด (200%)');
});

test('the effect preview needs a chosen voice with a sample', () => {
  assert.strictEqual(C.previewHint(null), 'เลือกเสียงจากคลังด้านบนก่อน แล้วจะฟังตัวอย่างเอฟเฟกต์ได้');
  assert.strictEqual(C.previewHint({ sample_path: null }), 'เสียงนี้ยังไม่มีตัวอย่าง ทำ AI Cover สักเพลงก่อน แล้วจะฟังตัวอย่างเอฟเฟกต์ได้');
  assert.strictEqual(C.previewHint({ sample_path: 'C:\\v\\sample-1.mp3' }), '');
});

test('the AI Cover page keeps its functions to itself (the download page has its own select())', () => {
  const vm = require('node:vm');
  const fs = require('node:fs');
  const path = require('node:path');
  // a fake element that accepts anything, so the page code runs as far as it can
  const el = new Proxy(function () {}, {
    get: (t, k) => (k === Symbol.toPrimitive ? () => 0 : k === Symbol.iterator ? function* () {} : k === 'then' ? undefined : el),
    apply: () => el,
    set: () => true,
  });
  const ctx = { console, setTimeout, clearTimeout, localStorage: { getItem: () => null, setItem() {} } };
  ctx.window = ctx;
  ctx.document = { getElementById: () => el, querySelectorAll: () => [], querySelector: () => el, addEventListener() {}, createElement: () => el };
  Object.assign(ctx, { $: () => el, invoke: () => new Promise(() => {}), listen: () => {}, askModal: async () => false, showModal() {}, fileSrc: (x) => x, fileName: (x) => x, Audio: function () { return el; } });
  vm.createContext(ctx);
  try { vm.runInContext(fs.readFileSync(path.join(__dirname, '..', 'cover.js'), 'utf8'), ctx); } catch (e) { /* the fake page stops it early */ }
  for (const name of ['select', 'play', 'renderJobs', 'setSource', 'openEditor']) {
    assert.strictEqual(typeof ctx[name], 'undefined', `cover.js leaks a global "${name}"`);
  }
});
