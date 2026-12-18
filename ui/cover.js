// 🎤 AI Cover: a library of RVC voices (cards) and covers made with them.
// The top part is plain logic (tested in test/cover.test.js); the page code below it uses
// app.js's helpers ($, invoke, listen, showPage, askModal, showModal, fileSrc).
(function (root) {
const norm = (s) => String(s || '').toLowerCase().replace(/\s+/g, '');

/** Voices matching `q`, favourites first, then `order`: "used" | "new" | "name". */
function filterVoices(list, q, order) {
  const n = norm(q);
  const by = {
    used: (a, b) => b.uses - a.uses || b.created - a.created,
    new: (a, b) => b.created - a.created,
    name: (a, b) => a.name.localeCompare(b.name, 'th'),
  }[order] || ((a, b) => 0);
  return list.filter((v) => !n || norm(v.name).includes(n)).sort((a, b) => (b.fav - a.fav) || by(a, b));
}

const MAJOR = ['C', 'Db', 'D', 'Eb', 'E', 'F', 'F#', 'G', 'Ab', 'A', 'Bb', 'B'];
const MINOR = ['Cm', 'C#m', 'Dm', 'Ebm', 'Em', 'Fm', 'F#m', 'Gm', 'G#m', 'Am', 'Bbm', 'Bm'];

/** "G", "Am" … for { tonic: 0..11 (C..B), minor } */
function keyName(k) {
  return (k.minor ? MINOR : MAJOR)[((k.tonic % 12) + 12) % 12];
}

/** The key control's label: "G → A (+2)" when the song's key is known, else "ขึ้น 2 คีย์". */
function keyText(songKey, k) {
  k = Math.round(Number(k) || 0);
  const oct = Math.floor(Math.abs(k) / 12);
  if (!songKey) {
    if (!k) return 'คีย์เดิม';
    return `${k > 0 ? 'ขึ้น' : 'ลง'} ${Math.abs(k)} คีย์` + (oct ? ` (${oct} ออกเตฟ)` : '');
  }
  const from = keyName(songKey);
  if (!k) return `${from} (คีย์เดิม)`;
  const to = keyName({ tonic: songKey.tonic + k, minor: songKey.minor });
  const octText = oct ? ` ${k > 0 ? 'สูงขึ้น' : 'ต่ำลง'} ${oct} ออกเตฟ` : '';
  return `${from} → ${to}${octText} (${k > 0 ? '+' : '−'}${Math.abs(k)})`;
}

const clampInt = (v, lo, hi) => Math.max(lo, Math.min(hi, Math.round(Number(v) || 0)));
const roundAway = (x) => Math.sign(x) * Math.round(Math.abs(x)); // like Rust's f32::round

/** The singer's range: semitones from the original singer (−12..12), whole octaves named. */
function rangeText(r) {
  r = clampInt(r, -12, 12);
  if (!r) return 'ช่วงเสียงเดิม';
  const dir = r > 0 ? 'สูงขึ้น' : 'ต่ำลง';
  return Math.abs(r) === 12 ? `${dir} 1 ออกเตฟ` : `${dir} ${Math.abs(r)} คีย์`;
}

/** Where the music and the vocals go (semitones). The vocals go key + range; the music follows
 *  by what is left over from the nearest whole octave, so the two stay in one key. Same as the
 *  app's CoverRequest::music_shift / vocal_shift. */
function shifts(key, range) {
  const k = clampInt(key, -6, 6);
  const r = clampInt(range, -12, 12);
  return { music: k + (r - 12 * roundAway(r / 12)), vocals: k + r };
}

/** Under the range control: what the music does to keep up ('' when nothing). */
function rangeNote(key, range) {
  if (!clampInt(range, -12, 12)) return '';
  const auto = shifts(0, range).music;
  if (!auto) return 'ดนตรีคีย์เดิม เสียงร้องห่าง 1 ออกเตฟพอดี';
  return `ดนตรี${auto > 0 ? 'ขึ้น' : 'ลง'} ${Math.abs(auto)} คีย์ตาม ให้คีย์ตรงกับเสียงร้อง`;
}

/** Song key (−6..6) and range (−12..12) remembered for a voice; one saved with a single number
 *  (e.g. 12) has its whole octaves turned into the range. */
function splitShift(key, range) {
  let k = Math.round(Number(key) || 0);
  let r = clampInt(range, -12, 12);
  if (!r && Math.abs(k) > 6) {
    const o = clampInt(k / 12, -1, 1);
    r = 12 * o;
    k -= r;
  }
  return { key: clampInt(k, -6, 6), range: r };
}

/** A cover job's line: "G → F (−2) · ร้องสูงขึ้น 10 คีย์" ('' when nothing changed and the key is unknown). */
function coverText(songKey, key, range) {
  const m = shifts(key, range).music;
  const parts = [];
  if (songKey || m) parts.push(keyText(songKey, m));
  if (clampInt(range, -12, 12)) parts.push('ร้อง' + rangeText(range));
  return parts.join(' · ');
}

/** Vocal effect presets (the chains themselves are in src-tauri/src/cover/fx.rs). */
const FX = [
  { id: 'none', icon: '○', name: 'ไม่ใส่', desc: 'เสียงร้องจาก AI ตรง ๆ' },
  { id: 'pop', icon: '🎙', name: 'สตูดิโอป๊อป', desc: 'ใส ชัด มีมิติ แบบเพลงสตูดิโอ' },
  { id: 'ballad', icon: '🌙', name: 'บัลลาด', desc: 'นุ่ม อุ่น ก้องยาว' },
  { id: 'luktung', icon: '🪕', name: 'ลูกทุ่ง', desc: 'เสียงเด่น มีเอคโค่แบบลูกทุ่ง' },
  { id: 'hiphop', icon: '🎧', name: 'ฮิปฮอป/แร็ป', desc: 'แน่น ชิดหู ชัดทุกคำ' },
  { id: 'rock', icon: '🎸', name: 'ร็อก', desc: 'หนา ดุ สู้เสียงกีตาร์' },
  { id: 'acoustic', icon: '🪵', name: 'อะคูสติก', desc: 'เป็นธรรมชาติ ห้องเล็ก' },
  { id: 'hall', icon: '🏛', name: 'คอนเสิร์ตฮอลล์', desc: 'ก้องกว้างแบบเวทีใหญ่' },
];
function fxName(id) {
  const f = FX.find((x) => x.id === id);
  return f && f.id !== 'none' ? f.name : '';
}
/** The reverb/echo amount, in percent of the preset (0..200). */
function amountText(pct) {
  const a = clampInt(pct, 0, 200);
  if (!a) return 'แห้ง ไม่มีเสียงก้อง';
  const w = a <= 60 ? 'ก้องน้อย' : a <= 140 ? 'ปกติ' : a < 200 ? 'ก้องมาก' : 'ก้องสุด';
  return `${w} (${a}%)`;
}

/** Why the effect preview can't play yet ('' = it can). */
function previewHint(v) {
  if (!v) return 'เลือกเสียงจากคลังด้านบนก่อน แล้วจะฟังตัวอย่างเอฟเฟกต์ได้';
  if (!v.sample_path) return 'เสียงนี้ยังไม่มีตัวอย่าง ทำ AI Cover สักเพลงก่อน แล้วจะฟังตัวอย่างเอฟเฟกต์ได้';
  return '';
}

function kindText(kind) {
  const m = /^(v\d)-(\d+k)$/.exec(kind || '');
  return m ? `RVC ${m[1]} · ${m[2]}` : 'RVC';
}

const pct = (p) => (p.percent != null ? ` ${Math.floor(p.percent)}%` : '');
function stageText(p) {
  const dev = p.device === 'Gpu' ? ' · การ์ดจอ' : p.device === 'Cpu' ? ' · CPU' : '';
  switch (p.state) {
    case 'queued': return 'รอคิว…';
    case 'pack': return 'โหลดโมเดล AI (ครั้งแรก)' + pct(p);
    case 'fetching': return 'กำลังโหลดเพลง' + pct(p);
    case 'decoding': return 'อ่านไฟล์เพลง…';
    case 'separating': return 'แยกเสียงร้องออกจากดนตรี' + pct(p) + dev;
    case 'content': return 'ฟังเนื้อร้อง…';
    case 'pitch': return 'จับทำนอง…';
    case 'voice': return 'ร้องด้วยเสียงใหม่' + pct(p);
    case 'mixing': return 'รวมเสียงร้องกับดนตรี…';
    case 'done': return 'เสร็จแล้ว';
    case 'error': return 'ไม่สำเร็จ: ' + (p.message || '');
    case 'cancelled': return 'ยกเลิกแล้ว';
    default: return '';
  }
}

// share of the whole job each stage covers: [start, width]
const SPAN = { queued: [0, 0], pack: [0, 5], fetching: [5, 10], decoding: [15, 3], separating: [18, 42], content: [60, 5], pitch: [65, 5], voice: [70, 25], mixing: [95, 5], done: [100, 0] };
function overall(p) {
  const s = SPAN[p.state];
  if (!s) return 0;
  return Math.min(100, s[0] + s[1] * Math.min(100, Math.max(0, p.percent || 0)) / 100);
}

function source(text) {
  const t = String(text || '').trim();
  if (!t) return null;
  const link = /^https?:\/\//i.test(t);
  const title = link ? '' : (t.split(/[\\/]/).pop() || '').replace(/\.[^.]+$/, '');
  return { value: t, link, title };
}

const api = { filterVoices, keyName, keyText, rangeText, shifts, rangeNote, splitShift, coverText, FX, fxName, amountText, previewHint, kindText, stageText, overall, source };
if (typeof module !== 'undefined' && module.exports) module.exports = api;
else root.Cover = api;
})(typeof window !== 'undefined' ? window : globalThis);

// ---------- the page ----------
// The page code runs in its own function: a function declared in a plain block would become a
// global in non-strict scripts and replace app.js's own (select() did, breaking the download page).
if (typeof document !== 'undefined' && document.getElementById('pageCover')) (function coverPage() {
  const C = window.Cover;
  const NO_SONG = 'เลือกไฟล์เพลงก่อน แล้วจะบอกชื่อคีย์ให้ (เช่น G → A)';
  const cv = { voices: [], sel: null, src: null, jobs: new Map(), playing: null, editing: null, songKey: null, keyNote: NO_SONG };
  const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

  async function coverRefresh() {
    try { cv.voices = await invoke('voices_list'); } catch (e) { cv.voices = []; }
    if (cv.sel && !cv.voices.some((v) => v.id === cv.sel)) cv.sel = null;
    renderVoices();
    renderSelected();
  }
  window.coverRefresh = coverRefresh;

  function avatar(v) {
    if (v.image_path) return `<img class="cv-pic" src="${esc(fileSrc(v.image_path))}" alt="">`;
    // first letter that can stand alone (Thai leading vowels เ แ โ ใ ไ and marks are skipped)
    const letter = Array.from(v.name.trim()).find((c) => !/[\u0E40-\u0E44\u0E31\u0E34-\u0E3A\u0E47-\u0E4E\s]/.test(c)) || '?';
    const hue = Array.from(v.id + v.name).reduce((a, c) => (a * 31 + c.charCodeAt(0)) % 360, 7);
    return `<div class="cv-pic cv-letter" style="background:hsl(${hue} 45% 32%)">${esc(letter)}</div>`;
  }

  function renderVoices() {
    const list = C.filterVoices(cv.voices, $('cvSearch').value, $('cvSort').value);
    const grid = $('cvGrid');
    if (!cv.voices.length) {
      grid.innerHTML = '<div class="cv-empty muted">ยังไม่มีเสียงในคลัง — กด <b>+ เพิ่มเสียง</b> แล้วเลือกไฟล์โมเดลเสียง RVC (.pth)</div>';
      return;
    }
    if (!list.length) { grid.innerHTML = '<div class="cv-empty muted">ไม่พบเสียงที่ค้นหา</div>'; return; }
    grid.innerHTML = list.map((v) => `
      <div class="cv-card${v.id === cv.sel ? ' sel' : ''}" data-id="${esc(v.id)}" tabindex="0" role="button" title="เลือกเสียงนี้">
        ${avatar(v)}
        <div class="cv-info">
          <div class="cv-name">${esc(v.name)}</div>
          <div class="cv-meta muted">${esc(C.kindText(v.kind))} · ใช้ ${v.uses} ครั้ง</div>
        </div>
        <div class="cv-acts">
          <button class="cv-fav${v.fav ? ' on' : ''}" data-act="fav" title="${v.fav ? 'เอาออกจากรายการโปรด' : 'รายการโปรด'}">${v.fav ? '♥' : '♡'}</button>
          <button class="cv-play" data-act="play" ${v.sample_path ? '' : 'disabled'} title="${v.sample_path ? 'ฟังตัวอย่าง' : 'ยังไม่มีตัวอย่าง (ได้หลังทำคัฟเวอร์ครั้งแรก)'}">${cv.playing === v.id ? '⏸' : '▶'}</button>
          <button class="cv-edit" data-act="edit" title="แก้ชื่อ / รูป / ลบ">⋯</button>
        </div>
      </div>`).join('');
  }

  function renderSelected() {
    const v = cv.voices.find((x) => x.id === cv.sel);
    $('cvChosen').innerHTML = v
      ? `${avatar(v)}<div><div class="cv-name">${esc(v.name)}</div><div class="cv-meta muted">${esc(C.kindText(v.kind))}</div></div>`
      : '<span class="muted">เลือกเสียงจากคลังด้านบนก่อน</span>';
    $('cvStart').disabled = !(v && cv.src);
    renderPreview();
  }

  // the song key (music + vocals) and the singer's range (vocals; the music follows to stay in key)
  function showKey() {
    const k = Number($('cvKey').value) || 0;
    const r = Number($('cvRange').value) || 0;
    $('cvKeyText').textContent = C.keyText(cv.songKey, C.shifts(k, r).music);
    $('cvKeyNote').textContent = cv.keyNote;
    $('cvRangeText').textContent = C.rangeText(r);
    $('cvRangeNote').textContent = C.rangeNote(k, r);
  }
  function setKey(k) {
    $('cvKey').value = Math.max(-6, Math.min(6, Math.round(Number(k) || 0)));
    showKey();
  }
  function setRange(r) {
    $('cvRange').value = Math.max(-12, Math.min(12, Math.round(Number(r) || 0)));
    showKey();
  }

  // vocal effects: a preset card + how much reverb/echo; remembered for next time
  const saved = (() => { try { return JSON.parse(localStorage.getItem('cvFx')) || {}; } catch (e) { return {}; } })();
  cv.fx = C.FX.some((f) => f.id === saved.fx) ? saved.fx : 'pop';
  function renderFx() {
    $('cvFx').innerHTML = C.FX.map((f) => `<button class="cv-fx-card${f.id === cv.fx ? ' sel' : ''}" data-fx="${f.id}" aria-pressed="${f.id === cv.fx}">
      <span class="cv-fx-ic">${f.icon}</span><b>${esc(f.name)}</b><small class="muted">${esc(f.desc)}</small></button>`).join('');
    $('cvAmount').disabled = cv.fx === 'none';
    $('cvAmountText').textContent = cv.fx === 'none' ? '—' : C.amountText($('cvAmount').value);
    localStorage.setItem('cvFx', JSON.stringify({ fx: cv.fx, amount: Number($('cvAmount').value) }));
  }
  $('cvFx').addEventListener('click', (e) => {
    const b = e.target.closest('[data-fx]');
    if (b) { cv.fx = b.dataset.fx; renderFx(); previewAgain(0); }
  });
  $('cvAmount').value = saved.amount != null ? saved.amount : 100;
  $('cvAmount').oninput = () => { renderFx(); previewAgain(250); };

  // hear the preset on the chosen voice's sample; changing the preset while it plays carries on
  // from the same moment with the new sound
  const fxPlayer = new Audio();
  let fxSeq = 0;
  let fxTimer = null;
  const fxState = { on: false, busy: false };
  function renderPreview() {
    const v = cv.voices.find((x) => x.id === cv.sel);
    const hint = C.previewHint(v);
    const b = $('cvFxPlay');
    b.disabled = !!hint;
    b.textContent = fxState.busy ? '… กำลังทำตัวอย่าง' : fxState.on ? '■ หยุดฟัง' : '▶ ฟังตัวอย่าง';
    b.classList.toggle('playing', fxState.on);
    $('cvFxHint').textContent = hint || (fxState.on ? `ฟังเสียง "${v.name}" ใส่เอฟเฟกต์ ${C.fxName(cv.fx) || 'ไม่ใส่ (เสียงสด)'} · เปลี่ยน Preset ได้ระหว่างฟัง` : '');
  }
  function stopPreview() {
    fxSeq++;
    clearTimeout(fxTimer);
    fxPlayer.pause();
    fxState.on = false;
    fxState.busy = false;
    renderPreview();
  }
  async function preview() {
    const v = cv.voices.find((x) => x.id === cv.sel);
    if (C.previewHint(v)) return;
    const seq = ++fxSeq;
    const at = fxState.on ? fxPlayer.currentTime : 0;
    fxState.busy = true;
    renderPreview();
    let path;
    try {
      path = await invoke('cover_fx_preview', { voice: v.id, fx: cv.fx, amount: (Number($('cvAmount').value) || 0) / 100 });
    } catch (e) {
      if (seq !== fxSeq) return;
      fxState.busy = false; fxState.on = false;
      renderPreview();
      $('cvFxHint').textContent = String(e);
      return;
    }
    if (seq !== fxSeq) return; // a newer preview was asked for meanwhile
    if (cv.playing) { player.pause(); cv.playing = null; renderVoices(); }
    fxPlayer.src = fileSrc(path);
    fxPlayer.currentTime = at;
    fxPlayer.play().catch(() => {});
    fxState.busy = false;
    fxState.on = true;
    renderPreview();
  }
  function previewAgain(ms) {
    if (!fxState.on && !fxState.busy) return;
    clearTimeout(fxTimer);
    fxTimer = setTimeout(preview, ms);
  }
  fxPlayer.onended = () => { fxState.on = false; renderPreview(); };
  $('cvFxPlay').onclick = () => (fxState.on || fxState.busy ? stopPreview() : preview());

  function select(id) {
    if (id !== cv.sel && (fxState.on || fxState.busy)) stopPreview();
    cv.sel = id;
    const v = cv.voices.find((x) => x.id === id);
    if (v) { const s = C.splitShift(v.key, v.range); setKey(s.key); setRange(s.range); }
    renderVoices();
    renderSelected();
  }

  const player = new Audio();
  player.onended = () => { cv.playing = null; renderVoices(); };
  function play(v) {
    if (cv.playing === v.id) { player.pause(); cv.playing = null; renderVoices(); return; }
    if (fxState.on || fxState.busy) stopPreview();
    player.src = fileSrc(v.sample_path);
    player.play().catch(() => {});
    cv.playing = v.id;
    renderVoices();
  }

  $('cvGrid').addEventListener('click', async (e) => {
    const card = e.target.closest('.cv-card');
    if (!card) return;
    const v = cv.voices.find((x) => x.id === card.dataset.id);
    if (!v) return;
    const act = e.target.closest('[data-act]') && e.target.closest('[data-act]').dataset.act;
    if (act === 'fav') {
      try { Object.assign(v, await invoke('voice_update', { id: v.id, fav: !v.fav })); } catch (err) { showModal('เกิดข้อผิดพลาด', String(err), '', true); }
      renderVoices();
    } else if (act === 'play') play(v);
    else if (act === 'edit') openEditor(v);
    else select(v.id);
  });
  $('cvGrid').addEventListener('keydown', (e) => {
    const card = e.target.closest('.cv-card');
    if (card && (e.key === 'Enter' || e.key === ' ') && e.target === card) { e.preventDefault(); select(card.dataset.id); }
  });
  $('cvSearch').oninput = renderVoices;
  $('cvSort').onchange = renderVoices;

  // ---------- add / edit a voice ----------
  const ed = { pth: null, image: null };
  function openEditor(v) {
    cv.editing = v || null;
    ed.pth = null;
    ed.image = null;
    $('cvEdTitle').textContent = v ? 'แก้ไขเสียง' : 'เพิ่มเสียงเข้าคลัง';
    $('cvEdPthRow').classList.toggle('hidden', !!v);
    $('cvEdPthName').textContent = 'ยังไม่ได้เลือก';
    $('cvEdName').value = v ? v.name : '';
    $('cvEdImgName').textContent = v && v.image_path ? 'ใช้รูปเดิม' : 'ไม่มีรูป';
    $('cvEdDelete').classList.toggle('hidden', !v);
    $('cvEdErr').classList.add('hidden');
    $('cvEdSave').textContent = v ? 'บันทึก' : 'เพิ่มเข้าคลัง';
    $('cvEdSave').disabled = !v;
    $('cvEditor').classList.remove('hidden');
    (v ? $('cvEdName') : $('cvEdPth')).focus();
  }
  const closeEditor = () => $('cvEditor').classList.add('hidden');
  $('cvAdd').onclick = () => openEditor(null);
  $('cvEdCancel').onclick = closeEditor;
  $('cvEditor').addEventListener('keydown', (e) => { if (e.key === 'Escape') closeEditor(); });
  $('cvEdPth').onclick = async () => {
    const p = await invoke('cover_pick', { kind: 'pth' });
    if (!p) return;
    ed.pth = p;
    $('cvEdPthName').textContent = fileName(p);
    if (!$('cvEdName').value.trim()) $('cvEdName').value = fileName(p).replace(/\.pth$/i, '');
    $('cvEdSave').disabled = false;
  };
  $('cvEdImg').onclick = async () => {
    const p = await invoke('cover_pick', { kind: 'image' });
    if (!p) return;
    ed.image = p;
    $('cvEdImgName').textContent = fileName(p);
  };
  $('cvEdSave').onclick = async () => {
    const btn = $('cvEdSave');
    btn.disabled = true;
    const old = btn.textContent;
    btn.textContent = cv.editing ? 'กำลังบันทึก…' : 'กำลังนำเข้า…';
    $('cvEdErr').classList.add('hidden');
    try {
      let card;
      if (cv.editing) card = await invoke('voice_update', { id: cv.editing.id, name: $('cvEdName').value, image: ed.image });
      else card = await invoke('voice_import', { pth: ed.pth, name: $('cvEdName').value, image: ed.image });
      closeEditor();
      await coverRefresh();
      select(card.id);
    } catch (err) {
      $('cvEdErr').textContent = String(err);
      $('cvEdErr').classList.remove('hidden');
    } finally {
      btn.textContent = old;
      btn.disabled = false;
    }
  };
  $('cvEdDelete').onclick = async () => {
    const v = cv.editing;
    if (!v) return;
    closeEditor();
    const yes = await askModal({ title: `ลบเสียง "${v.name}" ออกจากคลัง?`, icon: '🗑', ok: 'ลบเสียงนี้', danger: true,
      text: 'ลบโมเดลเสียง รูป และตัวอย่างของเสียงนี้ออกจากโปรแกรม ย้อนกลับไม่ได้', detail: 'เพลงคัฟเวอร์ที่ทำไว้แล้วยังอยู่ในโฟลเดอร์ AI Cover · ไฟล์ .pth ต้นฉบับของคุณไม่ถูกลบ' });
    if (!yes) return;
    try { await invoke('voice_delete', { id: v.id }); } catch (err) { showModal('ลบไม่ได้', String(err), '', true); }
    if (cv.playing === v.id) { player.pause(); cv.playing = null; }
    await coverRefresh();
  };

  // ---------- the song ----------
  let keySeq = 0;
  async function findKey(s) {
    const seq = ++keySeq;
    cv.songKey = null;
    cv.keyNote = !s ? NO_SONG : s.link ? 'รู้คีย์ของเพลงหลังโหลดเพลงจากลิงก์' : 'กำลังหาคีย์ของเพลง…';
    setKey($('cvKey').value);
    if (!s || s.link) return;
    let k = null;
    try { k = await invoke('cover_song_key', { path: s.value }); } catch (e) { k = null; }
    if (seq !== keySeq) return; // another song was picked meanwhile
    cv.songKey = k;
    cv.keyNote = k ? 'หาคีย์ให้อัตโนมัติ อาจคลาดได้กับบางเพลง' : 'บอกคีย์ของเพลงนี้ไม่ได้';
    setKey($('cvKey').value);
  }

  function setSource(s) {
    cv.src = s;
    findKey(s);
    $('cvSrc').classList.toggle('hidden', !s);
    $('cvDrop').classList.toggle('hidden', !!s);
    if (s) $('cvSrcName').textContent = s.link ? s.value : s.title || fileName(s.value);
    renderSelected();
  }
  window.coverSetSource = setSource;
  $('cvPick').onclick = async () => { const p = await invoke('cover_pick', { kind: 'song' }); if (p) setSource(C.source(p)); };
  $('cvUrl').addEventListener('keydown', (e) => { if (e.key === 'Enter') { const s = C.source($('cvUrl').value); if (s && s.link) { setSource(s); $('cvUrl').value = ''; } } });
  $('cvUrl').addEventListener('paste', () => setTimeout(() => { const s = C.source($('cvUrl').value); if (s && s.link) { setSource(s); $('cvUrl').value = ''; } }, 0));
  $('cvSrcClear').onclick = () => setSource(null);
  $('cvKey').oninput = () => setKey($('cvKey').value);
  document.querySelectorAll('#pageCover [data-key]').forEach((b) => (b.onclick = () => setKey(b.dataset.key)));
  $('cvRange').oninput = () => setRange($('cvRange').value);
  document.querySelectorAll('#pageCover [data-range]').forEach((b) => (b.onclick = () => setRange(b.dataset.range)));

  $('cvStart').onclick = async () => {
    const v = cv.voices.find((x) => x.id === cv.sel);
    if (!v || !cv.src) return;
    const miss = await invoke('cover_missing').catch(() => 0);
    if (miss > 0) {
      const yes = await askModal({
        title: 'ต้องโหลดโมเดล AI Cover ก่อน', icon: '⬇', ok: 'โหลดและเริ่มทำคัฟเวอร์',
        text: 'ใช้ AI Cover ครั้งแรก ต้องโหลดโมเดลก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
        detail: `ประมาณ ${Math.round(miss / 1048576)} MB`,
        facts: [['ใช้การ์ดจอช่วย', 'อัตโนมัติ'], ['ทำงานในเครื่องนี้', 'ไม่อัปโหลดเพลงหรือเสียงไปไหน']],
      });
      if (!yes) return;
    }
    const key = Number($('cvKey').value) || 0;
    const range = Number($('cvRange').value) || 0;
    const fx = cv.fx;
    const amount = (Number($('cvAmount').value) || 0) / 100;
    const req = { source: cv.src.value, voice: v.id, key, range, fx, amount, title: cv.src.title || '' };
    const id = await invoke('cover_start', { req });
    cv.jobs.set(id, { id, title: cv.src.title || cv.src.value, voice: v.name, key, range, fx, p: { state: 'queued' } });
    renderJobs();
    setSource(null);
  };

  // ---------- jobs ----------
  function renderJobs() {
    const box = $('cvQueue');
    if (!cv.jobs.size) { box.innerHTML = '<p class="empty muted">ยังไม่มีรายการ — เลือกเสียงและเพลงด้านบนเพื่อเริ่ม</p>'; return; }
    box.innerHTML = [...cv.jobs.values()].reverse().map((j) => {
      const p = j.p;
      const done = p.state === 'done';
      const busy = !['done', 'error', 'cancelled'].includes(p.state);
      return `<div class="job cv-job${done ? ' done' : ''}${p.state === 'error' ? ' err' : ''}" data-id="${j.id}">
        <div class="job-body">
          <div class="job-title">${esc(p.title || j.title)}</div>
          <div class="job-sub muted">🎤 ${esc(p.voice || j.voice)}${(t => t ? ' · ' + esc(t) : '')(C.coverText(p.key || null, j.key, j.range))}${C.fxName(j.fx) ? ' · ✨ ' + esc(C.fxName(j.fx)) : ''}</div>
          ${busy ? `<div class="bar"><div class="fill" style="width:${C.overall(p).toFixed(1)}%"></div></div>` : ''}
          <div class="job-status">${esc(C.stageText(p))}</div>
          ${done && p.cover ? `<audio controls preload="none" src="${esc(fileSrc(p.cover))}"></audio>` : ''}
        </div>
        <div class="cv-job-acts">
          ${busy ? '<button class="ghost small" data-act="cancel">ยกเลิก</button>' : ''}
          ${done ? '<button class="ghost small" data-act="open">📂 เปิดโฟลเดอร์</button>' : ''}
        </div>
      </div>`;
    }).join('');
  }
  $('cvQueue').addEventListener('click', (e) => {
    const b = e.target.closest('[data-act]');
    const row = e.target.closest('.cv-job');
    if (!b || !row) return;
    const j = cv.jobs.get(Number(row.dataset.id));
    if (!j) return;
    if (b.dataset.act === 'cancel') invoke('cover_cancel', { id: j.id });
    if (b.dataset.act === 'open' && j.p.cover) invoke('open_in_explorer', { path: j.p.cover });
  });
  $('cvClearDone').onclick = () => {
    for (const [id, j] of cv.jobs) if (['done', 'error', 'cancelled'].includes(j.p.state)) cv.jobs.delete(id);
    renderJobs();
  };
  listen('cover-job', (e) => {
    const p = e.payload;
    const j = cv.jobs.get(p.id) || { id: p.id, title: '', voice: '', p: {} };
    // keep the title / voice once known; a later stage message may not repeat them
    j.p = { ...p, title: p.title || j.p.title, voice: p.voice || j.p.voice, key: p.key || j.p.key };
    cv.jobs.set(p.id, j);
    renderJobs();
    if (p.state === 'done') coverRefresh();
  });

  setKey(0);
  setRange(0);
  renderFx();
  renderPreview();
  renderJobs();
})();
