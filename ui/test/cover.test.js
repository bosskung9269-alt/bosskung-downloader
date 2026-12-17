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
