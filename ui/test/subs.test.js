'use strict';
const test = require('node:test');
const assert = require('node:assert');
const S = require('../subs.js');
// ---- from CutKit test/srt.test.js ----
{
const { groupWords, toSrt, visualLength, stamp } = S;
const { mapWords, dedupe } = S;

test('visualLength ignores Thai marks above and below letters', () => {
  assert.strictEqual(visualLength('ที่นี่'), 2); // only ท and น take width
  assert.strictEqual(visualLength('สวัสดี'), 4); // ส ว ส ด
  assert.strictEqual(visualLength('abc'), 3);
});

test('stamp formats SRT time', () => {
  assert.strictEqual(stamp(3723.456), '01:02:03,456');
});

test('groupWords joins Thai without spaces and splits long lines', () => {
  const words = [];
  const parts = ['วันนี้', 'เรา', 'จะ', 'มา', 'ลอง', 'ตัด', 'คลิป', 'กัน', 'แบบ', 'ง่าย', 'ๆ', 'นะ', 'ครับ'];
  parts.forEach((w, i) => words.push({ s: i * 0.3, e: i * 0.3 + 0.25, w }));
  const cues = groupWords(words, { maxChars: 12 });
  assert.ok(cues.length >= 2);
  assert.ok(cues[0].text.startsWith('วันนี้เราจะ'), cues[0].text);
  for (const c of cues) assert.ok(visualLength(c.text) <= 12, c.text);
  for (let i = 1; i < cues.length; i++) assert.ok(cues[i].start >= cues[i - 1].end, 'cues overlap');
});

test('groupWords splits on a long pause', () => {
  const cues = groupWords([{ s: 0, e: 0.5, w: 'สวัสดี' }, { s: 2, e: 2.5, w: 'ครับ' }]);
  assert.deepStrictEqual(cues.map((c) => c.text), ['สวัสดี', 'ครับ']);
});

test('English keeps spaces', () => {
  const cues = groupWords([{ s: 0, e: 0.3, w: ' Hello' }, { s: 0.3, e: 0.6, w: ' world' }]);
  assert.strictEqual(cues[0].text, 'Hello world');
});

const seq = (parts, step = 0.3, from = 0) => parts.map((w, i) => ({ s: from + i * step, e: from + i * step + step * 0.9, w }));

test('breaks at pauses before length', () => {
  const words = [
    { s: 0, e: 0.4, w: 'วันนี้' }, { s: 0.45, e: 0.6, w: 'เรา' }, { s: 0.6, e: 0.7, w: 'จะ' },
    { s: 1.2, e: 1.4, w: 'ไป' }, { s: 1.4, e: 1.8, w: 'ทะเล' },
  ];
  assert.deepStrictEqual(groupWords(words, { maxChars: 40 }).map((c) => c.text), ['วันนี้เราจะ', 'ไปทะเล']);
});

test('balances two lines', () => {
  const words = seq(Array(16).fill('กา'), 0.2);
  const cues = groupWords(words, { maxChars: 22 });
  assert.strictEqual(cues.length, 2);
  assert.ok(Math.abs(visualLength(cues[0].text) - visualLength(cues[1].text)) <= 4, cues.map((c) => c.text).join(' | '));
});

test('never splits latin or numbers', () => {
  // "กกก Pre" is exactly 7 characters, so a plain length rule would cut "Pre|miere"; same for "กก 20|26".
  const words = seq(['ก', 'ก', 'ก', ' Pre', 'miere', 'ก', 'ก', ' 20', '26', 'ก'], 0.25);
  const cues = groupWords(words, { maxChars: 7 });
  const joined = cues.map((c) => c.text);
  assert.ok(joined.some((t) => t.includes('Premiere')), joined.join(' | '));
  assert.ok(joined.some((t) => t.includes('2026')), joined.join(' | '));
});

test('long monologue is split by maxDur', () => {
  const words = seq(Array(30).fill('ก'), 0.3);
  for (const c of groupWords(words, { maxChars: 200, maxDur: 3.5 })) assert.ok(c.end - c.start <= 3.5 + 1e-9, `${c.start}-${c.end}`);
});

test('cue has words and id', () => {
  const cues = groupWords(seq(['สวัสดี', 'ครับ', 'ทุก', 'คน', 'วันนี้', 'อากาศ', 'ดี'], 0.4), { maxChars: 10 });
  const ids = new Set();
  for (const c of cues) {
    assert.ok(c.words.length >= 1);
    assert.strictEqual(c.start, c.words[0].s);
    assert.ok(c.end > c.start);
    assert.ok(c.id && !ids.has(c.id));
    ids.add(c.id);
  }
});

test('mapWords keeps the source time for playback', () => {
  const out = mapWords([{ path: 'a', inPt: 0, outPt: 3, start: 10, end: 13 }], 'a', [{ s: 1, e: 1.5, w: 'x' }]);
  assert.deepStrictEqual(out[0].src, { path: 'a', t: 1 });
});

test('the same source moment reused in two clips stays twice; two mics collapse', () => {
  const clips = [
    { path: 'a', inPt: 0, outPt: 3, start: 0, end: 3 },
    { path: 'a', inPt: 0, outPt: 3, start: 10, end: 13 },
  ];
  const twice = dedupe(mapWords(clips, 'a', [{ s: 1, e: 1.5, w: 'ซ้ำ' }]));
  assert.strictEqual(twice.length, 2);
  const mics = dedupe([{ s: 1, e: 1.5, w: 'คำ' }, { s: 1.01, e: 1.5, w: 'คำ' }]);
  assert.strictEqual(mics.length, 1);
});

test('toSrt numbering and format', () => {
  const s = toSrt([{ start: 0, end: 1.5, text: 'ก' }, { start: 2, end: 3, text: 'ข' }]);
  assert.strictEqual(s, '1\n00:00:00,000 --> 00:00:01,500\nก\n\n2\n00:00:02,000 --> 00:00:03,000\nข\n');
});

test('mapWords places words through cut clips and drops cut-out words', () => {
  // Source 0..10 cut into two clips: source 0..3 at timeline 0, source 6..10 at timeline 3.
  const clips = [
    { path: 'a', inPt: 0, outPt: 3, start: 0, end: 3 },
    { path: 'a', inPt: 6, outPt: 10, start: 3, end: 7 },
  ];
  const words = [{ s: 1, e: 1.5, w: 'หนึ่ง' }, { s: 4, e: 4.5, w: 'หาย' }, { s: 7, e: 7.5, w: 'สอง' }];
  const out = dedupe(mapWords(clips, 'a', words));
  assert.deepStrictEqual(out.map((w) => [w.w, w.s]), [['หนึ่ง', 1], ['สอง', 4]]);
});
}

// ---- from CutKit test/cues.test.js ----
{
const C = S;
const { visualLength } = S;

const cue = (id, start, end, words) => ({ id, start, end, text: words.map((w) => w.w).join(''), words });
const base = () => [
  cue('a', 1.0, 3.0, [{ s: 1.0, e: 2.0, w: 'สวัส' }, { s: 2.0, e: 3.0, w: 'ดี' }]),
  cue('b', 3.5, 5.0, [{ s: 3.5, e: 4.0, w: 'ครับ' }, { s: 4.0, e: 4.5, w: 'ทุก' }, { s: 4.5, e: 5.0, w: 'คน' }]),
];

test('splitThai drops whitespace', () => {
  assert.deepStrictEqual(C.splitThai('  สวัสดีครับ \n').filter((x) => !x.trim()), []);
  assert.ok(C.splitThai('สวัสดีครับ').length >= 2);
});

test('setText re-times words', () => {
  const out = C.setText(base(), 'a', 'สวัสดีครับทุกคน');
  const c = out[0];
  assert.ok(c.words.length >= 3, JSON.stringify(c.words));
  assert.strictEqual(c.words[0].s, 1.0);
  assert.strictEqual(c.words[c.words.length - 1].e, 3.0);
  for (let i = 1; i < c.words.length; i++) assert.ok(c.words[i].s >= c.words[i - 1].s);
  // durations follow visual length
  const per = c.words.map((w) => (w.e - w.s) / visualLength(w.w));
  for (const p of per) assert.ok(Math.abs(p - per[0]) < 1e-6);
  assert.strictEqual(c.text, 'สวัสดีครับทุกคน');
});

test('setText with leading mark and spaces', () => {
  const out = C.setText(base(), 'a', '  ่ทดสอบ\n');
  assert.ok(out[0].words.length >= 1);
  assert.ok(out[0].words.every((w) => w.w.trim()));
});

test('setText to empty removes the cue', () => {
  assert.strictEqual(C.setText(base(), 'a', '   ').length, 1);
});

test('setText does not mutate input', () => {
  const b = base();
  C.setText(b, 'a', 'อื่น');
  assert.strictEqual(b[0].text, 'สวัสดี');
});

test('mergeNext', () => {
  const out = C.mergeNext(base(), 'a');
  assert.strictEqual(out.length, 1);
  assert.strictEqual(out[0].id, 'a');
  assert.strictEqual(out[0].start, 1.0);
  assert.strictEqual(out[0].end, 5.0);
  assert.strictEqual(out[0].words.length, 5);
  assert.strictEqual(out[0].text, 'สวัสดีครับทุกคน');
});

test('splitAt a word boundary', () => {
  const out = C.splitAt(base(), 'b', 'ครับทุก'.length); // between word 2 and 3
  assert.strictEqual(out.length, 3);
  assert.strictEqual(out[1].text, 'ครับทุก');
  assert.strictEqual(out[2].text, 'คน');
  assert.strictEqual(out[1].end, 4.5);
  assert.strictEqual(out[2].start, 4.5);
  assert.notStrictEqual(out[1].id, out[2].id);
});

test('splitAt inside a word snaps to the nearest boundary', () => {
  const out = C.splitAt(base(), 'b', 'ครับทุ'.length); // inside "ทุก" → snaps after it
  assert.strictEqual(out[1].text, 'ครับทุก');
});

test('shift all clamps at zero', () => {
  const out = C.shift(base(), null, -1.2);
  assert.strictEqual(out[0].start, 0);
  assert.strictEqual(out[0].words[0].s, 0);
  assert.ok(Math.abs(out[1].start - 2.3) < 1e-9);
});

test('shift one cue never overlaps its neighbours', () => {
  const out = C.shift(base(), 'b', -2);
  assert.ok(out[1].start >= out[0].end);
  const back = C.shift(base(), 'a', 5);
  assert.ok(back[0].end <= back[1].start);
});

test('remove', () => {
  assert.deepStrictEqual(C.remove(base(), 'a').map((c) => c.id), ['b']);
});

test('makeHook spaces words evenly and colours chosen words', () => {
  const h = C.makeHook('รอดูตอนจบ\nห้ามพลาด', 0, 2.5, { 'ห้าม': '#ff0000' });
  assert.strictEqual(h.start, 0);
  assert.strictEqual(h.end, 2.5);
  assert.ok(h.words.length >= 3);
  const lastStart = h.words[h.words.length - 1].s;
  assert.ok(lastStart <= 1.25 + 1e-9, 'all words are in by half-way');
  for (let i = 1; i < h.words.length; i++) assert.ok(h.words[i].s > h.words[i - 1].s);
  assert.ok(h.words.every((w) => w.e === 2.5), 'words stay to the end');
  const red = h.words.filter((w) => w.color === '#ff0000').map((w) => w.w.trim());
  assert.deepStrictEqual(red, ['ห้าม']);
  assert.strictEqual(C.makeHook('   ', 0, 2.5), null);
});
}

// ---- from CutKit test/hookfind.test.js ----
{
const { findHooks, hookTitle, scoreText } = S;
const { visualLength } = S;

// One cue per line, words spread over its time, all from one source file unless given.
function cue(i, start, end, text, path = 'a.mp4', srcOffset = 0) {
  const parts = text.split('|');
  const step = (end - start) / parts.length;
  const words = parts.map((w, k) => ({ s: start + k * step, e: start + (k + 1) * step, w, src: { path, t: start + k * step + srcOffset } }));
  return { id: 'c' + i, start, end, text: parts.join(''), words };
}

const talk = [
  cue(0, 0.0, 2.0, 'สวัสดี|ครับ|ทุก|คน'),
  cue(1, 2.2, 4.0, 'วันนี้|มา|คุย|กัน'),
  cue(2, 4.2, 6.0, 'เรื่อง|ทั่วไป|นะ|ครับ'),
  cue(3, 10.0, 12.5, 'รู้|ไหม|ว่า|ความลับ'),
  cue(4, 12.6, 15.0, 'ที่|ไม่มี|ใคร|บอก|คุณ'),
  cue(5, 15.2, 17.0, 'คือ|เรื่อง|นี้'),
  cue(6, 20.0, 22.0, 'ฝาก|กด|ติดตาม|ด้วย|นะ|ครับ'),
];

test('scoreText rewards hooks and punishes greetings', () => {
  assert.ok(scoreText('รู้ไหมว่าความลับที่ไม่มีใครบอก') > scoreText('วันนี้มาคุยกัน'));
  assert.ok(scoreText('ฝากกดติดตามด้วยนะครับ') < scoreText('วันนี้มาคุยกัน'));
  assert.ok(scoreText('ได้เงิน 5 ล้าน') > scoreText('ได้เงินเยอะ'), 'numbers help');
});

test('picks the secret line, not the greeting or the outro', () => {
  const [best] = findHooks(talk);
  assert.ok(best.start >= 10 && best.start < 13, JSON.stringify(best));
  assert.match(best.text, /ความลับ/);
});

test('results respect length limits, do not overlap, and are capped', () => {
  const hs = findHooks(talk, { minDur: 3, maxDur: 8, count: 2 });
  assert.ok(hs.length <= 2);
  for (const h of hs) assert.ok(h.end - h.start >= 3 - 1e-9 && h.end - h.start <= 8 + 1e-9, JSON.stringify(h));
  if (hs.length === 2) assert.ok(hs[0].end <= hs[1].start || hs[1].end <= hs[0].start);
});

test('a hook gives its source file and time for cutting the teaser', () => {
  const shifted = talk.map((c, i) => cue(i, c.start, c.end, c.words.map((w) => w.w).join('|'), 'a.mp4', 100));
  const [best] = findHooks(shifted);
  assert.strictEqual(best.src.path, 'a.mp4');
  assert.ok(Math.abs(best.src.t - (best.start + 100)) < 1e-9);
  assert.ok(Math.abs(best.src.dur - (best.end - best.start)) < 1e-9);
});

test('a run that crosses into another source file is never offered', () => {
  const mixed = [cue(0, 0, 2.5, 'รู้|ไหม|ความลับ', 'a.mp4'), cue(1, 2.6, 5, 'ที่|ไม่มี|ใคร|บอก', 'b.mp4')];
  for (const h of findHooks(mixed, { minDur: 3 })) assert.ok(h.end <= 2.5 || h.start >= 2.6);
});

test('no cues, no hooks', () => assert.deepStrictEqual(findHooks([]), []));

test('hookTitle fits on two short lines', () => {
  const t = hookTitle('รู้ไหมว่าความลับที่ไม่มีใครบอกคุณเรื่องการตัดต่อคลิปสั้นให้ปังคืออะไร', 14);
  const lines = t.split('\n');
  assert.ok(lines.length <= 2, t);
  for (const l of lines) assert.ok(visualLength(l) <= 14 + 4, l);
  assert.ok(t.endsWith('…') || t.length > 0);
});

test('a hook carries its opening sentence for the on-screen title', () => {
  const [best] = findHooks(talk);
  assert.strictEqual(best.lead, best.text.startsWith('รู้ไหมว่าความลับ') ? 'รู้ไหมว่าความลับ' : best.lead);
  assert.ok(best.lead.length > 0 && best.text.startsWith(best.lead));
});
}

// ---- BossKung: whisper pieces -> words -> lines ----
test('regroup joins letter pieces into Thai words with their times', () => {
  const w = S.regroup([{ s: 0.1, e: 0.4, w: 'สวั' }, { s: 0.4, e: 0.8, w: 'สดี' }, { s: 0.8, e: 1.3, w: ' ครับ' }, { s: 1.3, e: 1.5, w: ' ปล' }, { s: 1.5, e: 1.9, w: 'า' }]);
  assert.deepStrictEqual(w.map((x) => x.w), ['สวัสดี', ' ครับ', ' ปลา']);
  assert.deepStrictEqual([w[0].s, w[0].e], [0.1, 0.8]);
  assert.deepStrictEqual([w[2].s, w[2].e], [1.3, 1.9]);
});

test('fromPieces makes lines that break at a pause', () => {
  const cues = S.fromPieces([{ s: 0, e: 0.3, w: 'สวัสดี' }, { s: 0.3, e: 0.6, w: 'ครับ' }, { s: 3, e: 3.4, w: 'ขั้นแรก' }]);
  assert.deepStrictEqual(cues.map((c) => c.text), ['สวัสดีครับ', 'ขั้นแรก']);
  assert.strictEqual(cues[1].start, 3);
});

test('regroup of nothing is nothing', () => {
  assert.deepStrictEqual(S.regroup([]), []);
  assert.deepStrictEqual(S.regroup([{ s: 0, e: 1, w: '  ' }]), []);
});

// ---- BossKung: ASS for burning into the video ----
const cue = { id: 'a', start: 1, end: 2.5, text: 'สวัสดี ครับ', words: [{ s: 1.2, e: 1.6, w: 'สวัสดี' }, { s: 1.9, e: 2.3, w: ' ครับ' }] };
const events = (ass) => ass.split('\r\n').filter((l) => l.startsWith('Dialogue:'));

test('assColor and assTime', () => {
  assert.strictEqual(S.assColor('#ffd84d'), '&H004DD8FF');
  assert.strictEqual(S.assColor('#000000', 0x80), '&H80000000');
  assert.strictEqual(S.assTime(3725.456), '1:02:05.46');
});

test('karaoke fills each word while it is spoken and holds through pauses', () => {
  const [d] = events(S.toAss([cue], { kind: 'karaoke' }));
  assert.ok(d.startsWith('Dialogue: 0,0:00:01.00,0:00:02.50,Main,'));
  assert.ok(d.endsWith('{\\k20}{\\kf40}สวัสดี{\\k30}{\\kf40} ครับ'), d);
  const total = [...d.matchAll(/\\kf?(\d+)/g)].reduce((s, m) => s + +m[1], 0);
  assert.ok(total <= 150, 'karaoke never runs past the line');
});

test('pop shows the line unlit until the first word, then one event per word with only that word lit', () => {
  const ev = events(S.toAss([cue], { kind: 'pop' }));
  assert.strictEqual(ev.length, 3);
  assert.ok(ev[0].includes('0:00:01.00,0:00:01.20') && ev[0].endsWith(',สวัสดี ครับ'), ev[0]);
  assert.ok(ev[1].includes('0:00:01.20,0:00:01.90') && /\\c&H[0-9A-F]+.*\}สวัสดี\{\\r\} ครับ$/.test(ev[1]), ev[1]);
  assert.ok(ev[2].includes('0:00:01.90,0:00:02.50') && ev[2].endsWith('สวัสดี{\\c&H004DD8FF\\fscx75\\fscy75\\t(0,110,\\fscx118\\fscy118)\\t(110,220,\\fscx106\\fscy106)} ครับ{\\r}'), ev[2]);
});

test('plain text, escaping, size from the video height, position and the hook', () => {
  const ass = S.toAss([{ id: 'b', start: 0, end: 1, text: 'a{b}\\c', words: [] }], { kind: 'plain', size: 10, pos: 'top', font: 'Prompt' }, { w: 1080, h: 1920, hook: { text: 'ห้ามพลาด\nคลิปนี้', dur: 2 } });
  assert.ok(ass.includes('PlayResX: 1080\r\nPlayResY: 1920'));
  assert.ok(/Style: Main,Prompt,108,.*,8,54,54,154,1/.test(ass), ass); // 10% of the short side
  assert.ok(/Style: Hook,Prompt,194,.*,5,54,54,0,1/.test(ass), ass);
  assert.ok(/Style: Hook,.*,8,54,54,307,1/.test(S.toAss([], { pos: 'middle' }, { w: 1080, h: 1920 })), 'hook moves up when the lines are in the middle');
  const ev = events(ass);
  assert.ok(ev[0].endsWith('{\\fad(80,80)}a(b)＼c'));
  assert.ok(ev[1].startsWith('Dialogue: 1,0:00:00.00,0:00:02.00,Hook,') && ev[1].endsWith('ห้ามพลาด\\Nคลิปนี้'), ev[1]);
});

test('suggestHooks gives short titles from the lines', () => {
  const cues = S.fromPieces([{ s: 0, e: 0.4, w: 'สวัสดีครับ' }, { s: 4, e: 6, w: 'ความลับที่ไม่มีใครบอกคุณ' }, { s: 6, e: 8, w: 'เรื่องเงิน' }]);
  const h = S.suggestHooks(cues);
  assert.ok(h.length >= 1 && h[0].includes('ความลับ'), JSON.stringify(h));
});
