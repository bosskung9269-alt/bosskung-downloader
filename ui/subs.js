// ซับอัตโนมัติ: subtitle cues from timed words, SRT, editing, hook finding and mapping through cut clips.
// Ported from CutKit (node/srt.js, node/cues.js, node/hookfind.js, node/subtitles.js). Pure functions.
// Cue = { id, start, end, text, words: [{ s, e, w, src? }] }
(function (root) {
'use strict';

// ---- srt ----
// Groups timed words into subtitle cues and writes SRT.

// Thai vowel/tone marks sit above or below a letter and take no width of their own.
const THAI_MARKS = /[ัิ-ฺ็-๎]/g;
const visualLength = (s) => s.replace(THAI_MARKS, '').length;

// A word that starts with a space keeps one (English, or a pause Whisper marked in Thai); otherwise words join directly, as Thai does.
function joinWords(words) {
  let out = '';
  for (const w of words) out += (out && /^\s/.test(w.w) ? ' ' : '') + w.w.trim();
  return out;
}

const LATIN_END = /[A-Za-z0-9]$/, LATIN_START = /^[A-Za-z0-9]/;

// Whisper can cut a Latin word or a number into pieces ("Pre"+"miere", "20"+"26"); put them back together.
function glue(words) {
  const out = [];
  for (const w of words) {
    if (!w.w || !w.w.trim()) continue;
    const last = out[out.length - 1];
    if (last && !/^\s/.test(w.w) && LATIN_END.test(last.w) && LATIN_START.test(w.w)) {
      out[out.length - 1] = Object.assign({}, last, { e: w.e, w: last.w + w.w });
    } else out.push(Object.assign({}, w));
  }
  return out;
}

// Phrases end at a pause or at sentence punctuation.
function phrases(words, pauseBreak) {
  const out = [];
  let cur = [];
  for (const w of words) {
    const last = cur[cur.length - 1];
    if (last && (w.s - last.e >= pauseBreak || /[.!?。！？]$/.test(last.w.trim()))) { out.push(cur); cur = []; }
    cur.push(w);
  }
  if (cur.length) out.push(cur);
  return out;
}

// Splits one phrase into the fewest pieces that fit, choosing the cut points that make the pieces most even in length.
function splitEven(ws, maxChars, maxDur) {
  const n = ws.length;
  const len = (a, b) => visualLength(joinWords(ws.slice(a, b)));
  const fits = (a, b) => b - a === 1 || (len(a, b) <= maxChars && ws[b - 1].e - ws[a].s <= maxDur);
  if (fits(0, n)) return [ws];
  const total = len(0, n);
  for (let k = Math.max(2, Math.ceil(total / maxChars)); k <= n; k++) {
    const target = total / k;
    // best[p][i]: lowest cost to cut ws[0..i) into p pieces; from[p][i]: where the last piece starts.
    const best = Array.from({ length: k + 1 }, () => new Array(n + 1).fill(Infinity));
    const from = Array.from({ length: k + 1 }, () => new Array(n + 1).fill(-1));
    best[0][0] = 0;
    for (let p = 1; p <= k; p++)
      for (let i = p; i <= n; i++)
        for (let j = p - 1; j < i; j++) {
          if (best[p - 1][j] === Infinity || !fits(j, i)) continue;
          const c = best[p - 1][j] + (len(j, i) - target) ** 2;
          if (c < best[p][i]) { best[p][i] = c; from[p][i] = j; }
        }
    if (best[k][n] === Infinity) continue;
    const pieces = [];
    for (let p = k, i = n; p > 0; i = from[p][i], p--) pieces.unshift(ws.slice(from[p][i], i));
    return pieces;
  }
  return ws.map((w) => [w]);
}

// words: [{ s, e, w, src? }] sorted by s. Returns [{ id, start, end, text, words }].
function groupWords(words, opt = {}) {
  const maxChars = opt.maxChars || 22, maxDur = opt.maxDur || 3.5, minDur = opt.minDur || 0.6;
  const pauseBreak = opt.pauseBreak != null ? opt.pauseBreak : 0.25;
  const cues = [];
  for (const ph of phrases(glue(words), pauseBreak))
    for (const piece of splitEven(ph, maxChars, maxDur)) {
      const text = joinWords(piece);
      if (!text) continue;
      const start = piece[0].s;
      cues.push({ id: `c${cues.length}-${Math.round(start * 1000)}`, start, end: piece[piece.length - 1].e, text, words: piece });
    }
  // Keep each cue on screen long enough to read, without running into the next one.
  for (let i = 0; i < cues.length; i++) {
    const next = cues[i + 1];
    const want = cues[i].start + minDur;
    if (cues[i].end < want) cues[i].end = next ? Math.min(want, next.start) : want;
    if (next && cues[i].end > next.start) cues[i].end = next.start;
  }
  return cues;
}

function stamp(sec) {
  const ms = Math.max(0, Math.round(sec * 1000));
  const h = Math.floor(ms / 3600000), m = Math.floor(ms / 60000) % 60, s = Math.floor(ms / 1000) % 60;
  const p = (n, l = 2) => String(n).padStart(l, '0');
  return `${p(h)}:${p(m)}:${p(s)},${p(ms % 1000, 3)}`;
}

const toSrt = (cues) => cues.map((c, i) => `${i + 1}\n${stamp(c.start)} --> ${stamp(c.end)}\n${c.text}\n`).join('\n');

// ---- cues ----
// Editing subtitle cues. Every function is pure: it returns a new array and never changes its input.
// Cue = { id, start, end, text, words: [{ s, e, w, src? }] }

const seg = typeof Intl !== 'undefined' && Intl.Segmenter ? new Intl.Segmenter('th', { granularity: 'word' }) : null;

// Words of an edited line. A word that followed whitespace keeps one leading space, as Whisper's words do.
function splitThai(text) {
  const parts = seg ? [...seg.segment(text)].map((x) => x.segment) : text.split(/(\s+)/);
  const out = [];
  let space = false;
  for (const p of parts) {
    if (!p.trim()) { space = true; continue; }
    out.push((space && out.length ? ' ' : '') + p.trim());
    space = false;
  }
  return out;
}

const clone = (cues) => cues.map((c) => Object.assign({}, c, { words: c.words.map((w) => Object.assign({}, w)) }));
const indexOf = (cues, id) => {
  const i = cues.findIndex((c) => c.id === id);
  if (i < 0) throw new Error('ไม่พบบรรทัด ' + id);
  return i;
};
const finish = (c) => Object.assign(c, { start: c.words[0].s, end: c.words[c.words.length - 1].e, text: joinWords(c.words) });

// Spreads new words over the cue's time, each taking time in proportion to its visible length.
function setText(cues, id, text) {
  const out = clone(cues), i = indexOf(out, id), c = out[i];
  const tokens = splitThai(text);
  if (!tokens.length) { out.splice(i, 1); return out; }
  const weight = tokens.map((t) => Math.max(1, visualLength(t.trim())));
  const total = weight.reduce((a, b) => a + b, 0), span = c.end - c.start;
  const first = c.words[0];
  let t = c.start;
  c.words = tokens.map((w, k) => {
    const s = t, e = k === tokens.length - 1 ? c.end : t + (span * weight[k]) / total;
    t = e;
    const word = { s, e, w };
    if (first && first.src) word.src = { path: first.src.path, t: first.src.t + (s - first.s) };
    return word;
  });
  finish(c);
  return out;
}

function mergeNext(cues, id) {
  const out = clone(cues), i = indexOf(out, id);
  if (i === out.length - 1) return out;
  out[i].words = out[i].words.concat(out[i + 1].words);
  finish(out[i]);
  out.splice(i + 1, 1);
  return out;
}

function newId(cues, id) {
  let n = 2;
  while (cues.some((c) => c.id === `${id}.${n}`)) n++;
  return `${id}.${n}`;
}

// Splits at the word boundary nearest to charIndex in the cue's text.
function splitAt(cues, id, charIndex) {
  const out = clone(cues), i = indexOf(out, id), c = out[i];
  const ends = [];
  for (let k = 1; k < c.words.length; k++) ends.push({ k, pos: joinWords(c.words.slice(0, k)).length });
  if (!ends.length) return out;
  const best = ends.reduce((a, b) => (Math.abs(b.pos - charIndex) < Math.abs(a.pos - charIndex) ? b : a));
  const second = finish({ id: newId(out, id), words: c.words.slice(best.k) });
  c.words = c.words.slice(0, best.k);
  finish(c);
  out.splice(i + 1, 0, second);
  return out;
}

function moveCue(c, d) {
  for (const w of c.words) { w.s = Math.max(0, w.s + d); w.e = Math.max(0, w.e + d); }
  return finish(c);
}

// id null moves every cue; one cue moves only as far as its neighbours allow.
function shift(cues, id, delta) {
  const out = clone(cues);
  if (id == null) { out.forEach((c) => moveCue(c, delta)); return out; }
  const i = indexOf(out, id), c = out[i];
  let d = delta;
  if (d < 0) d = Math.max(d, (i > 0 ? out[i - 1].end : 0) - c.start);
  if (d > 0 && i < out.length - 1) d = Math.min(d, out[i + 1].start - c.end);
  moveCue(c, d);
  return out;
}

function remove(cues, id) {
  return clone(cues).filter((c) => c.id !== id);
}

// A text hook: one cue whose words pop in one after another over the first half, then stay.
// colors maps a word (as typed) to its colour; a new line in the text starts a new line on screen.
function makeHook(text, start, dur, colors = {}) {
  const words = [];
  String(text).split(/\n/).forEach((line, li) => {
    splitThai(line).forEach((w, k) => {
      const word = { w, s: 0, e: start + dur };
      if (li > 0 && k === 0) word.br = true;
      const c = colors[w.trim()];
      if (c) word.color = c;
      words.push(word);
    });
  });
  if (!words.length) return null;
  const step = (dur / 2) / words.length;
  words.forEach((w, i) => (w.s = start + i * step));
  return { id: 'hook', start, end: start + dur, text: joinWords(words), words };
}

// ---- hooks ----
// Finds the moments most likely to stop a scroll, from the transcript alone (nothing leaves the PC).

// Words that make people stay: curiosity, warnings, money, superlatives, strong feelings.
const HOOK = ['ความลับ', 'ไม่มีใคร', 'ไม่เคย', 'ที่สุด', 'ห้าม', 'อย่า', 'ไม่ควร', 'พลาด', 'ผิด', 'เคล็ดลับ', 'เทคนิค', 'วิธี',
  'เงิน', 'บาท', 'ล้าน', 'ฟรี', 'รวย', 'จน', 'ขาดทุน', 'กำไร', 'ช็อก', 'ตกใจ', 'ไม่เชื่อ', 'จริงๆ', 'สุดท้าย', 'ครั้งแรก',
  'เปลี่ยน', 'ชีวิต', 'โคตร', 'เด็ด', 'ปัง', 'พัง', 'ด่วน', 'เตือน', 'อันตราย', 'เสียใจ', 'ร้องไห้', 'เกลียด', 'รัก', 'บ้า',
  'ลับ', 'แฉ', 'ความจริง', 'ไม่บอก', 'ทุกคน', 'แค่', 'เท่านั้น', 'secret', 'never', 'best', 'worst', 'money', 'free'];
const QUESTION = /ไหม|มั้ย|ทำไม|อะไร|ยังไง|อย่างไร|เหรอ|หรือเปล่า|รึเปล่า|ใคร|ที่ไหน|เท่าไหร่|\?/g;
const DULL = ['สวัสดี', 'ฝากกด', 'กดติดตาม', 'ติดตาม', 'ซับสไครบ์', 'subscribe', 'กดไลค์', 'กดแชร์', 'ขอบคุณ', 'ช่อง', 'คลิปหน้า',
  'แล้วพบกันใหม่', 'บ๊ายบาย', 'ไปดูกัน', 'เริ่มกันเลย'];

function scoreText(text) {
  const t = text.toLowerCase();
  let s = 0;
  for (const k of HOOK) if (t.includes(k)) s += 2;
  s += Math.min(3, (t.match(QUESTION) || []).length) * 1.5;
  s += Math.min(2, (t.match(/\d+/g) || []).length) * 1.5;
  if (/!/.test(t)) s += 1;
  for (const k of DULL) if (t.includes(k)) s -= 3;
  return s;
}

// cues: timeline cues whose words carry src {path, t}. Returns the best `count` non-overlapping runs.
function findHooks(cues, { minDur = 3, maxDur = 8, count = 3, skipIntro = 3 } = {}) {
  if (!cues.length) return [];
  const rates = cues.map((c) => visualLength(c.text) / Math.max(0.3, c.end - c.start)).sort((a, b) => a - b);
  const medianRate = rates[rates.length >> 1] || 1;
  const cands = [];
  for (let i = 0; i < cues.length; i++) {
    for (let j = i; j < cues.length; j++) {
      const start = cues[i].start, end = cues[j].end, dur = end - start;
      if (dur > maxDur) break;
      if (dur < minDur) continue;
      const run = cues.slice(i, j + 1);
      const words = run.flatMap((c) => c.words);
      if (!words.length || !words.every((w) => w.src && w.src.path === words[0].src.path)) continue;
      const text = run.map((c) => c.text).join(' ');
      let score = scoreText(text);
      const rate = visualLength(text.replace(/\s/g, '')) / dur;
      score += Math.max(-1, Math.min(2, (rate / medianRate - 1) * 4)); // fast, energetic speech
      let pause = 0;
      for (let k = 1; k < run.length; k++) pause = Math.max(pause, run[k].start - run[k - 1].end);
      if (pause > 0.8) score -= 2;                                     // a hook must not stall
      if (i === 0 || cues[i].start - cues[i - 1].end >= 0.3) score += 0.5; // starts a sentence
      if (start < skipIntro) score -= 2;                               // the intro is rarely the hook
      score -= Math.abs(dur - 5) * 0.15;                               // about 5 s reads best
      cands.push({ start, end, text, lead: run[0].text.trim(), score, src: { path: words[0].src.path, t: words[0].src.t - (words[0].s - start), dur } });
    }
  }
  cands.sort((a, b) => b.score - a.score);
  const out = [];
  for (const c of cands) {
    if (out.some((o) => c.start < o.end && o.start < c.end)) continue;
    out.push(c);
    if (out.length >= count) break;
  }
  return out;
}

// Two short lines for the on-screen hook; longer text ends with "…".
function hookTitle(text, maxChars = 14) {
  const words = splitThai(text);
  const lines = [[], []];
  let li = 0, cut = false;
  for (const w of words) {
    const next = joinWords(lines[li].concat([{ w }]));
    if (lines[li].length && visualLength(next) > maxChars) {
      if (li === 1) { cut = true; break; }
      li = 1;
    }
    lines[li].push({ w });
  }
  const out = lines.filter((l) => l.length).map((l) => joinWords(l).trim());
  return out.join('\n') + (cut ? '…' : '');
}

// ---- clips ----
function mapWords(clips, p, words) {
  const out = [];
  for (const c of clips) {
    if (c.path !== p) continue;
    const speed = c.speed || 1;
    for (const w of words) {
      if (w.s < c.inPt || w.s >= c.outPt) continue;
      const s = c.start + (w.s - c.inPt) / speed;
      const e = Math.min(c.end, c.start + (Math.min(w.e, c.outPt) - c.inPt) / speed);
      out.push({ s, e: Math.max(e, s + 0.05), w: w.w, src: { path: p, t: w.s } });
    }
  }
  return out;
}

// Drops copies of the same word on top of each other (several mics of one take).
function dedupe(words) {
  words.sort((a, b) => a.s - b.s);
  const out = [];
  for (const w of words) {
    const last = out[out.length - 1];
    if (last && Math.abs(last.s - w.s) < 0.05 && last.w === w.w) continue;
    out.push(w);
  }
  return out;
}

// ---- styles -> ASS (what FFmpeg/libass burns into the video) ----
// style: { kind: 'plain' | 'karaoke' | 'pop', font, size (% of the video's short side: the same look on 16:9 and 9:16), color, hi (spoken word),
//          outline (colour), border (% of font size), pos: 'bottom' | 'middle' | 'top' }
// hook: { text, dur } shown big in the middle from 0 s, or null
const STYLE_DEFAULT = { kind: 'karaoke', font: 'Kanit', size: 7, color: '#ffffff', hi: '#ffd84d', outline: '#000000', border: 9, pos: 'bottom' };

// '#rrggbb' -> ASS '&HAABBGGRR' (alpha 00 = solid)
function assColor(hex, alpha = 0) {
  const h = String(hex || '#ffffff').replace('#', '').padEnd(6, '0');
  return ('&H' + alpha.toString(16).padStart(2, '0') + h.slice(4, 6) + h.slice(2, 4) + h.slice(0, 2)).toUpperCase();
}

function assTime(t) {
  const cs = Math.max(0, Math.round(t * 100));
  const h = Math.floor(cs / 360000), m = Math.floor(cs / 6000) % 60, s = Math.floor(cs / 100) % 60;
  const p = (n) => String(n).padStart(2, '0');
  return `${h}:${p(m)}:${p(s)}.${p(cs % 100)}`;
}

// Braces start ASS commands and a backslash starts an escape: keep them out of spoken text.
const assText = (s) => String(s).replace(/\\/g, '＼').replace(/\{/g, '(').replace(/\}/g, ')').replace(/\r?\n/g, '\\N');

// A word as it is written in the line: a leading space only where the line has one.
const wordText = (w, k) => (k && /^\s/.test(w.w) ? ' ' : '') + w.w.trim();

function toAss(cues, style, { w = 1920, h = 1080, hook = null } = {}) {
  const st = Object.assign({}, STYLE_DEFAULT, style || {});
  const fs = Math.round(Math.min(w, h) * st.size / 100);
  const ol = Math.max(1, Math.round(fs * st.border / 100 * 10) / 10);
  const align = st.pos === 'top' ? 8 : st.pos === 'middle' ? 5 : 2;
  const mv = Math.round(h * 0.08), ml = Math.round(w * 0.05);
  const karaoke = st.kind === 'karaoke';
  // karaoke: Primary = the colour a word fills to, Secondary = before it is spoken
  const prim = assColor(karaoke ? st.hi : st.color), sec = assColor(st.color);
  const line = (name, size, primary, secondary, outline, alignment, marginV) =>
    `Style: ${name},${st.font},${size},${primary},${secondary},${assColor(st.outline)},${assColor(st.outline, 0x80)},-1,0,0,0,100,100,0,0,1,${outline},${Math.round(outline * 0.35 * 10) / 10},${alignment},${ml},${ml},${marginV},1`;
  const out = [
    '[Script Info]', 'ScriptType: v4.00+', `PlayResX: ${w}`, `PlayResY: ${h}`, 'WrapStyle: 0', 'ScaledBorderAndShadow: yes', 'YCbCr Matrix: TV.709', '',
    '[V4+ Styles]',
    'Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding',
    line('Main', fs, prim, sec, ol, align, mv),
    // the hook sits in the middle, or in the upper part when the lines are in the middle (never on top of them)
    line('Hook', Math.round(fs * 1.8), assColor(st.hi), assColor(st.hi), Math.round(ol * 1.6 * 10) / 10, st.pos === 'middle' ? 8 : 5, st.pos === 'middle' ? Math.round(h * 0.16) : 0),
    '', '[Events]', 'Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text',
  ];
  const ev = (layer, a, b, name, text) => out.push(`Dialogue: ${layer},${assTime(a)},${assTime(b)},${name},,0,0,0,,${text}`);
  for (const c of cues) {
    const words = c.words && c.words.length ? c.words : [{ s: c.start, e: c.end, w: c.text }];
    if (st.kind === 'karaoke') {
      // {\kf} fills a word while it is spoken; {\k} holds through the pause after it
      let text = '{\\fad(60,60)}', at = c.start;
      words.forEach((wd, k) => {
        const s = Math.max(at, Math.min(wd.s, c.end)), e = Math.max(s, Math.min(wd.e, c.end));
        const lead = Math.round((s - at) * 100);
        if (lead > 0) text += `{\\k${lead}}`;
        text += `{\\kf${Math.max(1, Math.round((e - s) * 100))}}${assText(wordText(wd, k))}`;
        at = s + Math.max(1, Math.round((e - s) * 100)) / 100;
      });
      ev(0, c.start, c.end, 'Main', text);
    } else if (st.kind === 'pop') {
      // one event per word: the whole line, with the word being spoken coloured and popping
      // (before the first word is spoken the line shows with nothing lit)
      const lineWith = (lit) => words.map((x, j) => {
        const s = assText(wordText(x, j));
        return j === lit ? `{\\c${assColor(st.hi)}\\fscx75\\fscy75\\t(0,110,\\fscx118\\fscy118)\\t(110,220,\\fscx106\\fscy106)}${s}{\\r}` : s;
      }).join('');
      const first = Math.max(c.start, Math.min(words[0].s, c.end));
      if (first - c.start >= 0.05) ev(0, c.start, first, 'Main', lineWith(-1));
      words.forEach((wd, k) => {
        const a = k ? Math.max(c.start, wd.s) : first, b = k + 1 < words.length ? Math.min(c.end, words[k + 1].s) : c.end;
        if (b - a >= 0.01) ev(0, a, b, 'Main', lineWith(k));
      });
    } else {
      ev(0, c.start, c.end, 'Main', '{\\fad(80,80)}' + assText(c.text));
    }
  }
  if (hook && String(hook.text || '').trim()) {
    const dur = Math.max(0.5, +hook.dur || 3);
    ev(1, 0, dur, 'Hook', `{\\fad(0,250)\\fscx40\\fscy40\\t(0,170,\\fscx112\\fscy112)\\t(170,280,\\fscx100\\fscy100)}${assText(hook.text.trim())}`);
  }
  return out.join('\r\n') + '\r\n';
}

// Best lines for a Text hook from the subtitles themselves (CutKit's hook finder), as short titles.
function suggestHooks(cues, count = 3) {
  const withSrc = cues.map((c) => Object.assign({}, c, { words: c.words.map((w) => Object.assign({}, w, { src: { path: 'clip', t: w.s } })) }));
  return findHooks(withSrc, { count, skipIntro: 0 }).map((h) => hookTitle(h.text));
}

// ---- whisper pieces ----
// BossKung's transcriber gives timed pieces of text (often a letter or two of Thai, or " word").
// Rebuild real words with the browser's Thai word breaker; each word spans the times of its letters.
function regroup(pieces) {
  const chars = []; // [time start, time end] per UTF-16 unit of the joined text
  let text = '';
  for (const p of pieces) {
    for (let k = 0; k < p.w.length; k++) chars.push([p.s, p.e]);
    text += p.w;
  }
  const parts = seg ? [...seg.segment(text)].map((x) => x.segment) : text.split(/(\s+)/);
  const out = [];
  let i = 0, space = false;
  for (const part of parts) {
    const span = chars.slice(i, i + part.length);
    i += part.length;
    if (!part.trim()) { space = true; continue; }
    const s = span[0][0], e = Math.max(span[span.length - 1][1], s + 0.05);
    out.push({ s, e, w: (space && out.length ? ' ' : '') + part.trim() });
    space = false;
  }
  return out;
}

const fromPieces = (pieces, opt) => groupWords(regroup(pieces), opt);

const api = { STYLE_DEFAULT, assColor, assTime, toAss, suggestHooks, regroup, fromPieces, groupWords, toSrt, visualLength, stamp, joinWords, splitThai, setText, mergeNext, splitAt, shift, remove, makeHook,
  findHooks, hookTitle, scoreText, mapWords, dedupe };
if (typeof module !== 'undefined' && module.exports) module.exports = api;
else root.Subs = api;
})(typeof window !== 'undefined' ? window : globalThis);
