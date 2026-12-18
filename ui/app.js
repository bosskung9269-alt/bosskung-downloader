'use strict';
// BossKung Downloader UI. Talks to the Rust side through Tauri commands and the "job" event.

const T = window.__TAURI__ || devStub();
const invoke = T.core.invoke;
const listen = T.event.listen;

const $ = (id) => document.getElementById(id);
const state = {
  info: null,      // VideoInfo from fetch_info
  choice: null,    // { selector, label, audioOnly }
  settings: { save_dir: '', container: 'mp4', audio_format: 'mp3', concurrency: 2, name_template: 'title_quality', notify: true },
  list: null,      // PlaylistInfo when a playlist is shown
  seen: null,      // history entry when this clip was downloaded before
  playlistUrl: '', // playlist of a watch?v=…&list=… link
  jobs: new Map(), // id -> { el, title, file }
};

// ---------- formatting ----------
function fmtBytes(b) {
  if (!b && b !== 0) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
  return (i >= 2 ? b.toFixed(1) : Math.round(b)) + ' ' + u[i];
}
function fmtTime(s) {
  if (s == null || !isFinite(s)) return '';
  s = Math.round(s);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), sec = s % 60;
  const pad = (n) => String(n).padStart(2, '0');
  return h ? `${h}:${pad(m)}:${pad(sec)}` : `${m}:${pad(sec)}`;
}
function resTag(p) {
  if (p >= 4320) return '8K';
  if (p >= 2160) return '4K';
  if (p >= 1440) return '2K';
  if (p >= 1080) return 'FHD';
  if (p >= 720) return 'HD';
  return '';
}

// ---------- fetch ----------
async function fetchInfo(e) {
  if (e) e.preventDefault();
  const url = $('url').value.trim();
  if (!url) { $('url').focus(); return; }
  $('fetchError').classList.add('hidden');
  $('infoCard').classList.add('hidden');
  $('listCard').classList.add('hidden');
  $('loading').classList.remove('hidden');
  $('fetchBtn').disabled = true;
  try {
    const r = await invoke('fetch_info', { url });
    if (r.kind === 'playlist') {
      renderList(r.list);
    } else {
      state.info = r.info;
      state.seen = r.seen || null;
      state.playlistUrl = r.playlist_url || '';
      renderInfo(r.info);
    }
  } catch (err) {
    $('fetchError').textContent = String(err);
    $('fetchError').classList.remove('hidden');
  } finally {
    $('loading').classList.add('hidden');
    $('fetchBtn').disabled = false;
  }
}

function renderInfo(info) {
  $('thumb').src = info.thumbnail || '';
  $('thumb').style.visibility = info.thumbnail ? 'visible' : 'hidden';
  $('platform').textContent = info.platform;
  $('title').textContent = info.title;
  $('details').textContent = [info.uploader, info.duration ? 'ความยาว ' + fmtTime(info.duration) : '']
    .filter(Boolean).join(' · ');

  const box = $('qualities');
  box.innerHTML = '';
  const add = (choice, html, special) => {
    const b = document.createElement('button');
    b.className = 'q' + (special ? ' special' : '');
    b.innerHTML = html;
    b._choice = choice;
    b.onclick = () => select(b);
    box.appendChild(b);
    return b;
  };

  const first = add(
    { selector: 'bv*[fps<=?60][dynamic_range=?SDR]+ba[ext=m4a]/bv*[fps<=?60]+ba[ext=m4a]/bv*[fps<=?60]+ba/b[fps<=?60]/b', label: '', audioOnly: false },
    '<span class="res">ดีที่สุด</span><span class="note">อัตโนมัติ</span>', true);
  for (const q of info.qualities) {
    const tag = resTag(q.p);
    const note = [q.codec, q.size ? '~' + fmtBytes(q.size) : ''].filter(Boolean).join(' · ');
    add({ selector: q.selector, label: q.label, audioOnly: false },
      `<span class="res">${q.p}p${q.fps ? `<span class="fps">${q.fps}fps</span>` : ''}${tag ? `<span class="tag">${tag}</span>` : ''}</span>` +
      `<span class="note">${note || '&nbsp;'}</span>`);
  }
  add({ selector: '', label: '', audioOnly: true },
    '<span class="res">เสียงอย่างเดียว</span><span class="note">MP3 · M4A · WAV</span>', true);

  // default: the highest real quality
  select(info.qualities.length ? box.children[1] : first);

  // file name, cut range, "downloaded before", "whole playlist"
  $('fileName').value = info.title;
  $('nameReset').classList.add('hidden');
  $('cutOn').checked = false;
  $('cutBox').classList.add('hidden');
  $('cutStart').value = '0:00';
  $('cutEnd').value = info.duration ? fmtTime(info.duration) : '';
  $('cutOn').disabled = !info.duration;
  tlSetup(info);
  checkCut();
  const seen = state.seen;
  $('seenNote').classList.toggle('hidden', !seen);
  if (seen) $('seenText').textContent = `⚠ เคยโหลดคลิปนี้แล้วเมื่อ ${fmtDate(seen.date)}${seen.what ? ' · ' + seen.what : ''}`;
  $('listNote').classList.toggle('hidden', !state.playlistUrl);
  songReset();
  $('infoCard').classList.remove('hidden');
}

// ---------- "เพลงนี้คือเพลงอะไร?" ----------
// 1) the song the site names (YouTube "Music in this video") - instant;
// 2) otherwise an audio fingerprint of the chosen range (cut range, or the first 2 minutes).
let songSeq = 0;
let songFound = null;
function songReset() {
  songSeq++;
  songFound = null;
  $('songBox').classList.add('hidden');
  $('songBtn').disabled = false;
  $('songMsg').textContent = '';
  $('songMsg').classList.remove('err');
}
function showSong(s) {
  songFound = s;
  $('songCover').src = s.cover || '';
  $('songCover').style.display = s.cover ? '' : 'none';
  $('songCover').onerror = () => ($('songCover').style.display = 'none');
  $('songTitle').textContent = s.title;
  $('songArtist').textContent = s.artist;
  $('songMore').textContent = [s.album, s.year,
    s.source === 'metadata' ? 'ข้อมูลจากเว็บต้นทาง' : `จับคู่จากเสียง ${s.score != null ? s.score + '%' : ''}`.trim()]
    .filter(Boolean).join(' · ');
  $('songBox').classList.remove('hidden');
  $('songMsg').textContent = '';
}
async function findSong() {
  const info = state.info;
  if (!info) return;
  if (info.music) return showSong(info.music);
  let section = null;
  try { section = cutRange(); } catch (e) { section = null; }
  const seq = ++songSeq;
  $('songBtn').disabled = true;
  $('songMsg').classList.remove('err');
  $('songMsg').textContent = section
    ? `กำลังฟังช่วง ${fmtTime(section[0])}–${fmtTime(section[1])}…`
    : 'กำลังฟังเพลง 2 นาทีแรก… (ใช้ "ตัดเฉพาะช่วง" เพื่อเลือกท่อนฮุกได้)';
  try {
    const s = await invoke('identify_song', { url: info.url, section });
    if (seq !== songSeq) return;
    if (s) showSong(s);
    else $('songMsg').textContent = 'ไม่พบเพลงนี้ในฐานข้อมูลฟรี — เพลงคัฟเวอร์ เพลงแสดงสด หรือเพลงที่ไม่ค่อยดังมักหาไม่เจอ ลองเลือกช่วงท่อนฮุกแล้วค้นอีกครั้ง';
  } catch (e) {
    if (seq !== songSeq) return;
    $('songMsg').textContent = String(e);
    $('songMsg').classList.add('err');
  } finally {
    if (seq === songSeq) $('songBtn').disabled = false;
  }
}
const songText = () => songFound ? `${songFound.artist ? songFound.artist + ' - ' : ''}${songFound.title}` : '';
$('songBtn').onclick = findSong;
$('songYt').onclick = () => invoke('open_song_search', { site: 'youtube', query: songText() });
$('songSp').onclick = () => invoke('open_song_search', { site: 'spotify', query: songText() });
$('songCopy').onclick = async () => {
  try { await navigator.clipboard.writeText(songText()); $('songCopy').textContent = 'คัดลอกแล้ว ✓'; }
  catch { $('songCopy').textContent = 'คัดลอกไม่ได้'; }
  setTimeout(() => ($('songCopy').textContent = 'คัดลอกชื่อ'), 1500);
};

function fmtDate(secs) {
  return new Date(secs * 1000).toLocaleString('th-TH', { day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' });
}

// "1:20", "01:02:05", "75" -> seconds; null when not a time
function parseTime(s) {
  s = String(s || '').trim();
  if (!/^(\d+(\.\d+)?|\d+:[0-5]?\d(\.\d+)?|\d+:[0-5]?\d:[0-5]?\d(\.\d+)?)$/.test(s)) return null;
  return s.split(':').reduce((t, p) => t * 60 + parseFloat(p), 0);
}

// [start, end] in seconds, or null when cutting is off. Throws a message when the times are wrong.
function cutRange() {
  if (!$('cutOn').checked) return null;
  const a = parseTime($('cutStart').value), b = parseTime($('cutEnd').value);
  const dur = state.info && state.info.duration;
  if (a == null || b == null) throw 'ใส่เวลาแบบ 1:20 หรือ 01:02:05';
  if (b <= a) throw 'เวลาจบต้องมากกว่าเวลาเริ่ม';
  if (dur && a >= dur) throw 'เวลาเริ่มเกินความยาวคลิป (' + fmtTime(dur) + ')';
  return [a, dur ? Math.min(b, dur) : b];
}
function checkCut() {
  const out = $('cutInfo');
  try {
    const r = cutRange();
    out.textContent = r ? 'ได้ ' + fmtCut(r[1] - r[0]) : '';
    out.classList.remove('err');
    if (r) { tl.start = r[0]; tl.end = r[1]; tlDraw(); }
    return true;
  } catch (e) {
    out.textContent = e;
    out.classList.add('err');
    return false;
  }
}

// 80.4 -> "1:20.4", 80 -> "1:20" (cut times keep tenths of a second)
function fmtCut(t) {
  let w = Math.floor(t + 1e-6), d = Math.round((t - w) * 10);
  if (d === 10) { w += 1; d = 0; }
  return fmtTime(w) + (d ? '.' + d : '');
}

// ---------- cut-range timeline with preview ----------
// The preview plays a small stream straight from the site (no download); the storyboard
// (YouTube's thumbnail sheets) fills the strip. Both are optional: the handles always work.
const pv = $('pv');
const tl = { start: 0, end: 0, dur: 0, loaded: false, stopAt: null, raf: 0 };
const MIN_CUT = 0.5;
const SNIPPET = 1.5;

function tlSetup(info) {
  pv.pause();
  pv.removeAttribute('src');
  pv.load();
  tl.dur = info.duration || 0;
  tl.start = 0;
  tl.end = tl.dur;
  tl.loaded = false;
  tl.stopAt = null;
  $('pvPoster').src = info.thumbnail || '';
  $('pvPoster').classList.toggle('hidden', !info.thumbnail);
  pvMessage('');
  buildStrip(info);
  tlMode();
  tlDraw();
}

// load the stream only once the cut panel is opened
function tlLoad() {
  if (tl.loaded || !state.info) return;
  tl.loaded = true;
  const p = state.info.preview;
  if (!p) { pvMessage('เว็บนี้ไม่มีภาพตัวอย่างให้ — ยังเลือกช่วงจาก Timeline ได้ตามปกติ'); return; }
  pvMessage('กำลังโหลดภาพตัวอย่าง…');
  pv.src = p.url;
}
function pvMessage(t) {
  $('pvMsg').textContent = t;
  $('pvMsg').classList.toggle('hidden', !t);
}
pv.addEventListener('loadeddata', () => {
  pvMessage('');
  if (state.info && state.info.preview && state.info.preview.video) $('pvPoster').classList.add('hidden');
  pv.currentTime = tl.start;
});
pv.addEventListener('error', () => {
  if (!pv.getAttribute('src')) return;
  pvMessage('เปิดภาพตัวอย่างจากเว็บนี้ไม่ได้ — ยังเลือกช่วงจาก Timeline ได้ตามปกติ');
});
pv.addEventListener('play', () => { $('pvPlay').textContent = '❚❚ หยุด'; tlTick(); });
pv.addEventListener('pause', () => { $('pvPlay').textContent = '▶ เล่นช่วงที่เลือก'; tl.stopAt = null; tlDraw(); });
pv.addEventListener('seeked', tlDraw);

// audio downloads (or a sound-only preview) need no picture: the panel shrinks to the timeline
function tlMode() {
  const p = state.info && state.info.preview;
  const audio = (state.choice && state.choice.audioOnly) || (p && !p.video);
  $('pvWrap').classList.toggle('audio', !!audio);
}

function buildStrip(info) {
  const strip = $('tlStrip');
  strip.replaceChildren();
  const sb = info.storyboard;
  strip.classList.toggle('plain', !sb);
  if (!sb || !tl.dur) return;
  const N = 14;
  const per = sb.rows * sb.columns;
  for (let i = 0; i < N; i++) {
    const t = ((i + 0.5) / N) * tl.dur;
    const frame = Math.floor(t * sb.fps);
    const img = Math.min(Math.floor(frame / per), sb.images.length - 1);
    const k = img === Math.floor(frame / per) ? frame % per : per - 1;
    const col = k % sb.columns, row = Math.floor(k / sb.columns);
    const tile = document.createElement('div');
    tile.style.backgroundImage = `url("${sb.images[img]}")`;
    tile.style.backgroundSize = `${sb.columns * 100}% ${sb.rows * 100}%`;
    tile.style.backgroundPosition = `${sb.columns > 1 ? (col / (sb.columns - 1)) * 100 : 0}% ${sb.rows > 1 ? (row / (sb.rows - 1)) * 100 : 0}%`;
    strip.appendChild(tile);
  }
}

function tlDraw() {
  const d = tl.dur || 1;
  const p = (t) => Math.max(0, Math.min(100, (t / d) * 100)) + '%';
  $('tlStart').style.left = p(tl.start);
  $('tlEnd').style.left = p(tl.end);
  $('tlSel').style.left = p(tl.start);
  $('tlSel').style.width = `calc(${p(tl.end)} - ${p(tl.start)})`;
  $('tlShadeL').style.width = p(tl.start);
  $('tlShadeR').style.left = p(tl.end);
  const cur = pv.getAttribute('src') ? pv.currentTime : tl.start;
  $('tlHead').style.left = p(cur);
  $('pvTime').textContent = `${fmtCut(cur)} / ${fmtTime(tl.dur)}`;
}

// while playing: move the playhead and stop at the end of the range
function tlTick() {
  cancelAnimationFrame(tl.raf);
  const step = () => {
    const stop = tl.stopAt === 'range' ? tl.end : tl.stopAt; // 'range' follows the end handle
    if (stop != null && pv.currentTime >= stop) pv.pause();
    tlDraw();
    if (!pv.paused) tl.raf = requestAnimationFrame(step);
  };
  tl.raf = requestAnimationFrame(step);
}

function playRange(from, to) {
  if (!pv.getAttribute('src') || pv.error) return;
  pv.currentTime = Math.max(0, from);
  tl.stopAt = to;
  pv.play().catch(() => {});
}

// moves one handle; keeps the two at least MIN_CUT apart, writes the time into its box
function setHandle(which, t) {
  t = Math.round(t * 10) / 10;
  if (which === 'start') tl.start = Math.max(0, Math.min(t, tl.end - MIN_CUT));
  else tl.end = Math.min(tl.dur, Math.max(t, tl.start + MIN_CUT));
  $('cutStart').value = fmtCut(tl.start);
  $('cutEnd').value = fmtCut(tl.end);
  checkCut();
  if (pv.getAttribute('src') && !pv.error) {
    pv.pause();
    pv.currentTime = which === 'start' ? tl.start : tl.end;
  }
  tlDraw();
}
// after a handle stops moving: let the user hear the cut point
function snippet(which) {
  if (which === 'start') playRange(tl.start, tl.start + SNIPPET);
  else playRange(tl.end - SNIPPET, tl.end);
}

function timeAt(clientX) {
  const r = $('tl').getBoundingClientRect();
  return Math.max(0, Math.min(1, (clientX - r.left) / r.width)) * tl.dur;
}
for (const [id, which] of [['tlStart', 'start'], ['tlEnd', 'end']]) {
  const h = $(id);
  h.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    e.stopPropagation();
    h.focus();
    h.setPointerCapture(e.pointerId);
    h.classList.add('drag');
    const move = (ev) => setHandle(which, timeAt(ev.clientX));
    const up = () => {
      h.classList.remove('drag');
      h.removeEventListener('pointermove', move);
      h.removeEventListener('pointerup', up);
      snippet(which);
    };
    h.addEventListener('pointermove', move);
    h.addEventListener('pointerup', up);
  });
  let keyTimer = 0;
  h.addEventListener('keydown', (e) => {
    const step = e.shiftKey ? 0.1 : 1;
    const cur = which === 'start' ? tl.start : tl.end;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowDown') setHandle(which, cur - step);
    else if (e.key === 'ArrowRight' || e.key === 'ArrowUp') setHandle(which, cur + step);
    else return;
    e.preventDefault();
    clearTimeout(keyTimer);
    keyTimer = setTimeout(() => snippet(which), 350);
  });
}
// clicking the strip moves only the preview, not the range
$('tl').addEventListener('pointerdown', (e) => {
  if (!pv.getAttribute('src') || pv.error) return;
  pv.pause();
  pv.currentTime = timeAt(e.clientX);
  tlDraw();
});
$('pvPlay').onclick = () => {
  if (!pv.paused) { pv.pause(); return; }
  if (!pv.getAttribute('src')) { tlLoad(); return; }
  playRange(tl.start, 'range');
};
$('pvMute').onclick = () => {
  pv.muted = !pv.muted;
  $('pvMute').textContent = pv.muted ? '🔇' : '🔊';
};

// ---------- playlist ----------
const LIST_LIMIT_NOTE = 500;
function renderList(list) {
  state.list = list;
  $('listPlatform').textContent = list.platform || 'Playlist';
  $('listTitle').textContent = list.title;
  const total = list.entries.reduce((s, e) => s + (e.duration || 0), 0);
  $('listDetails').textContent = [list.uploader, `${list.entries.length} คลิป`, total ? 'รวม ' + fmtTime(total) : '',
    list.entries.length >= LIST_LIMIT_NOTE ? `แสดง ${LIST_LIMIT_NOTE} คลิปแรก` : ''].filter(Boolean).join(' · ');
  $('listItems').replaceChildren(...list.entries.map((e, i) => {
    const row = document.createElement('label');
    row.className = 'list-item';
    row.innerHTML = '<input type="checkbox" checked><span class="li-n"></span><img alt="" loading="lazy"><span class="li-t"></span><span class="li-d muted"></span>';
    row.querySelector('.li-n').textContent = i + 1;
    const img = row.querySelector('img');
    if (e.thumbnail) img.src = e.thumbnail; else img.style.visibility = 'hidden';
    row.querySelector('.li-t').textContent = e.title;
    row.querySelector('.li-d').textContent = fmtTime(e.duration);
    row.querySelector('input').onchange = listCount;
    row._entry = e;
    return row;
  }));
  $('listAll').checked = true;
  fillListFormats();
  listCount();
  $('infoCard').classList.add('hidden');
  $('listCard').classList.remove('hidden');
}
function listChecked() {
  return [...$('listItems').children].filter((r) => r.querySelector('input').checked).map((r) => r._entry);
}
function listCount() {
  const n = listChecked().length;
  const all = $('listItems').children.length;
  $('listCount').textContent = `เลือก ${n} จาก ${all} คลิป`;
  $('listAll').checked = n === all;
  $('listAll').indeterminate = n > 0 && n < all;
  $('listDownload').textContent = n ? `ดาวน์โหลด ${n} คลิป` : 'เลือกคลิปก่อน';
  $('listDownload').disabled = !n;
}
function fillListFormats() {
  const audio = $('listQuality').value === 'audio';
  const list = audio ? AUDIO_FORMATS : VIDEO_FORMATS;
  const want = audio ? state.settings.audio_format : state.settings.container;
  $('listFormat').innerHTML = list.map(([v, t]) => `<option value="${v}">${t}</option>`).join('');
  $('listFormat').value = list.some(([v]) => v === want) ? want : list[0][0];
}
// same as "ดีที่สุด" in the clip card, capped at a height for the 1080/720 presets
function presetSelector(p) {
  const h = p === '1080' ? '[height<=1080]' : p === '720' ? '[height<=720]' : '';
  return `bv*${h}[fps<=?60][dynamic_range=?SDR]+ba[ext=m4a]/bv*${h}[fps<=?60]+ba[ext=m4a]/bv*${h}[fps<=?60]+ba/b${h}[fps<=?60]/b${h}/b`;
}
async function downloadList() {
  const entries = listChecked();
  if (!entries.length) return;
  const preset = $('listQuality').value;
  const audio = preset === 'audio';
  const fmt = $('listFormat').value.toUpperCase();
  const what = audio ? 'เสียง · ' + fmt : $('listQuality').selectedOptions[0].textContent + ' · ' + fmt;
  $('listDownload').disabled = true;
  try {
    for (const e of entries) {
      const meta = { key: e.key || '', title: e.title, platform: state.list.platform, thumbnail: e.thumbnail || null, what };
      const req = {
        // no label: the file name gets the height the clip really came in at
        url: e.url, selector: audio ? '' : presetSelector(preset), label: '',
        audio_only: audio, container: $('listFormat').value, dir: state.settings.save_dir,
        name: '', section: null, template: state.settings.name_template, meta,
      };
      const id = await invoke('start_download', { req });
      addJob(id, meta, what, audio ? fmt : '');
    }
    $('listCard').classList.add('hidden');
    $('url').value = '';
    $('url').focus();
  } catch (err) {
    showModal('เกิดข้อผิดพลาด', 'ทำรายการนี้ไม่สำเร็จ', String(err), true);
  } finally {
    $('listDownload').disabled = false;
  }
}
async function openPlaylist() {
  const url = state.playlistUrl;
  if (!url) return;
  $('infoCard').classList.add('hidden');
  $('loading').classList.remove('hidden');
  try { renderList(await invoke('fetch_playlist', { url })); }
  catch (err) { $('fetchError').textContent = String(err); $('fetchError').classList.remove('hidden'); }
  finally { $('loading').classList.add('hidden'); }
}

function select(btn) {
  document.querySelectorAll('.q.sel').forEach((x) => x.classList.remove('sel'));
  btn.classList.add('sel');
  state.choice = btn._choice;
  fillFormats(state.choice.audioOnly);
  tlMode();
}

// The "ไฟล์" dropdown lists video containers, or audio formats when "เสียงอย่างเดียว" is picked.
const VIDEO_FORMATS = [['mp4', 'MP4'], ['mkv', 'MKV']];
const AUDIO_FORMATS = [['mp3', 'MP3'], ['m4a', 'M4A'], ['wav', 'WAV']];
function fillFormats(audio) {
  const sel = $('container');
  const list = audio ? AUDIO_FORMATS : VIDEO_FORMATS;
  const want = audio ? state.settings.audio_format : state.settings.container;
  sel.innerHTML = list.map(([v, t]) => `<option value="${v}">${t}</option>`).join('');
  sel.value = list.some(([v]) => v === want) ? want : list[0][0];
  sel.dataset.audio = audio ? '1' : '';
}
function currentFormat() {
  return $('container').value;
}

// ---------- settings ----------
async function loadSettings() {
  try { state.settings = await invoke('get_settings'); } catch (e) {}
  state.settings.container = state.settings.container || 'mp4';
  state.settings.audio_format = state.settings.audio_format || 'mp3';
  state.settings.concurrency = state.settings.concurrency || 2;
  state.settings.name_template = state.settings.name_template || 'title_quality';
  if (state.settings.notify == null) state.settings.notify = true;
  if (state.settings.discord == null) state.settings.discord = true;
  pushPresence();
  $('listDir').textContent = state.settings.save_dir;
  $('saveDir').textContent = state.settings.save_dir;
  $('saveDir').title = state.settings.save_dir;
  fillFormats(!!(state.choice && state.choice.audioOnly));
}
function saveSettings() {
  invoke('save_settings', { value: state.settings }).catch(() => {});
}
async function pickDir() {
  const dir = await invoke('pick_folder', { start: state.settings.save_dir });
  if (!dir) return;
  state.settings.save_dir = dir;
  $('saveDir').textContent = dir;
  $('saveDir').title = dir;
  $('listDir').textContent = dir;
  saveSettings();
}

// ---------- queue ----------
async function startDownload() {
  if (!state.info || !state.choice) return;
  if (!checkCut()) { $('cutStart').focus(); return; }
  const c = state.choice;
  const section = cutRange();
  const fmt = currentFormat().toUpperCase();
  const what = (c.audioOnly ? 'เสียง · ' + fmt : (c.label || 'ดีที่สุด') + ' · ' + fmt) +
    (section ? ` · ตัด ${fmtTime(section[0])}–${fmtTime(section[1])}` : '');
  const info = state.info;
  const name = $('fileName').value.trim();
  const req = {
    url: info.url || $('url').value.trim(),
    selector: c.selector,
    label: c.label,
    audio_only: c.audioOnly,
    container: currentFormat(),
    dir: state.settings.save_dir,
    // the clip's own title is left to yt-dlp; only a name the user changed is sent
    name: name && name !== info.title ? name : '',
    section,
    template: state.settings.name_template,
    meta: { key: info.key || '', title: name || info.title, platform: info.platform, thumbnail: info.thumbnail || null, what },
  };
  const btn = $('downloadBtn');
  btn.disabled = true;
  try {
    const id = await invoke('start_download', { req });
    addJob(id, { ...info, title: name || info.title }, what, c.audioOnly ? fmt : '');
    pv.pause();
    $('url').value = '';
    $('infoCard').classList.add('hidden');
    $('url').focus();
  } catch (err) {
    showModal('เกิดข้อผิดพลาด', 'ทำรายการนี้ไม่สำเร็จ', String(err), true);
  } finally {
    btn.disabled = false;
  }
}

// audioFmt: "MP3" / "M4A" / "WAV" for audio-only jobs, "" for video
function addJob(id, info, what, audioFmt) {
  if (state.jobs.has(id)) { // the queued event arrived first
    const j = state.jobs.get(id);
    fillJobHead(j, info, what, audioFmt);
    return;
  }
  const el = $('jobTpl').content.firstElementChild.cloneNode(true);
  const j = { el, file: null, audioOnly: !!audioFmt, audioFmt, cut: / · ตัด /.test(what) };
  fillJobHead(j, info, what, audioFmt);
  el.querySelector('.act-cancel').onclick = () => invoke('cancel_download', { id });
  el.querySelector('.act-open').onclick = () => invoke('open_in_explorer', { path: j.file || state.settings.save_dir });
  el.querySelector('.act-remove').onclick = () => { el.remove(); state.jobs.delete(id); refreshEmpty(); };
  el.querySelector('.act-sub').onclick = () => { if (j.file) { showPage('sub'); subOpen(j.file, j.title); } };
  state.jobs.set(id, j);
  $('queue').prepend(el);
  setJobState(j, { state: 'queued' });
  refreshEmpty();
}

function fillJobHead(j, info, what, audioFmt) {
  if (!info) return;
  j.audioOnly = !!audioFmt;
  j.audioFmt = audioFmt;
  j.cut = / · ตัด /.test(what);
  j.title = info.title;
  j.platform = info.platform;
  j.el.querySelector('.job-title').textContent = info.title;
  j.el.querySelector('.job-sub').textContent = `${info.platform} · ${what}`;
  const img = j.el.querySelector('.job-thumb');
  if (info.thumbnail) img.src = info.thumbnail; else img.style.visibility = 'hidden';
}

function refreshEmpty() {
  const empty = $('queue').querySelector('.empty');
  if (empty) empty.classList.toggle('hidden', state.jobs.size > 0);
}

function setJobState(j, ev) {
  const el = j.el;
  el.className = 'job ' + ev.state;
  const status = el.querySelector('.job-status');
  const fill = el.querySelector('.fill');
  const running = ev.state === 'queued' || ev.state === 'downloading' || ev.state === 'processing';
  el.querySelector('.act-cancel').classList.toggle('hidden', !running);
  el.querySelector('.act-open').classList.toggle('hidden', ev.state !== 'done');
  el.querySelector('.act-sub').classList.toggle('hidden', ev.state !== 'done' || !AUDIO_EXT.test(ev.file || j.file || ''));
  el.querySelector('.act-remove').classList.toggle('hidden', running);

  switch (ev.state) {
    case 'queued':
      status.textContent = 'รอคิว…';
      fill.style.width = '0%';
      break;
    case 'downloading': {
      const what = j.audioOnly ? 'กำลังโหลดเสียง' : ev.part >= 2 ? 'กำลังโหลดเสียง' : 'กำลังโหลดภาพ';
      const pct = ev.percent != null ? ev.percent.toFixed(1) + '%' : '';
      const size = ev.total ? `${fmtBytes(ev.downloaded)} / ${fmtBytes(ev.total)}` : fmtBytes(ev.downloaded);
      const speed = ev.speed ? fmtBytes(ev.speed) + '/s' : '';
      const eta = ev.eta != null ? 'เหลือ ' + fmtTime(ev.eta) : '';
      status.textContent = [what, pct, size, speed, eta].filter(Boolean).join(' · ');
      fill.style.width = (ev.percent || 0) + '%';
      break;
    }
    case 'processing':
      status.textContent = j.cut ? 'กำลังตัดช่วง…' : j.audioOnly ? `กำลังแปลงเป็น ${j.audioFmt || 'ไฟล์เสียง'}…` : 'กำลังรวมภาพกับเสียง…';
      fill.style.width = '100%';
      break;
    case 'done':
      j.file = ev.file;
      status.textContent = 'เสร็จแล้ว · ' + (ev.file || '');
      fill.style.width = '100%';
      break;
    case 'error':
      status.textContent = ev.message || 'โหลดไม่สำเร็จ';
      break;
    case 'cancelled':
      status.textContent = 'ยกเลิกแล้ว';
      break;
  }
}

function onJobEvent(ev) {
  let j = state.jobs.get(ev.id);
  if (!j) { addJob(ev.id, null, ''); j = state.jobs.get(ev.id); }
  j.state = ev.state;
  if (ev.state === 'downloading' && ev.percent != null) j.percent = ev.percent;
  setJobState(j, ev);
  pushPresence();
}

// ---------- Discord Rich Presence ----------
// The Rust side rate-limits (Discord allows an update every 15 s) and stays quiet without Discord.
let busySince = null;
function pushPresence() {
  const s = state.settings;
  const all = [...state.jobs.values(), ...(state.stemJobs ? state.stemJobs.values() : []), ...(state.bgJobs ? state.bgJobs.values() : []), ...(state.upJobs ? state.upJobs.values() : []), ...(state.ipJob ? [state.ipJob] : []), ...(state.subJob ? [state.subJob] : [])];
  const running = all.filter((j) => (j.bg || j.up || j.ip || j.sub ? ['pack', 'audio', 'working'].includes(j.state) : j.stems ? !['queued', 'done', 'error', 'cancelled'].includes(j.state) : ['downloading', 'processing'].includes(j.state)));
  const waiting = all.filter((j) => j.state === 'queued').length;
  let details = 'ว่างอยู่', line = '';
  if (running.length) {
    busySince = busySince || Math.floor(Date.now() / 1000);
    const first = running[0];
    const stems = running.every((j) => j.stems);
    if (running.length === 1 && !s.discord_hide_title && first.title) {
      details = (first.sub ? 'กำลังทำซับ: ' : first.ip ? 'กำลังลบสิ่งของในรูป: ' : first.up ? 'กำลังขยายรูป: ' : first.bg ? 'กำลังตัดพื้นหลัง: ' : first.stems ? 'กำลังแยกเสียง: ' : 'กำลังโหลด: ') + first.title;
    } else {
      details = running.every((j) => j.up) ? `กำลังขยายรูป ${running.length} รูป` : running.every((j) => j.bg) ? `กำลังตัดพื้นหลัง ${running.length} รูป` : stems ? `กำลังแยกเสียง ${running.length} เพลง` : `กำลังโหลด ${running.length} ไฟล์`;
    }
    const pct = first.state === 'processing' && !first.stems ? 'กำลังจัดการไฟล์' : first.percent != null ? Math.floor(first.percent) + '%' : '';
    line = [pct, running.length === 1 && !s.discord_hide_title ? first.platform : '', waiting ? `รออีก ${waiting}` : ''].filter(Boolean).join(' · ');
  } else {
    busySince = null;
  }
  invoke('set_presence', {
    status: { enabled: s.discord !== false, details, state: line, since: busySince },
  }).catch(() => {});
}

// ---------- yt-dlp status / update ----------
// Returns the yt-dlp version, or null when it is missing.
async function checkTools() {
  try {
    const s = await invoke('tool_status');
    if (!s.ytdlp_version) $('toolStatus').textContent = '⚠ ไม่พบ yt-dlp';
    else if (!s.ffmpeg) $('toolStatus').textContent = `yt-dlp ${s.ytdlp_version} · ⚠ ไม่พบ ffmpeg (โหลด 1080p+ ไม่ได้)`;
    else $('toolStatus').textContent = `yt-dlp ${s.ytdlp_version}`;
    setMissing(s.missing || 0);
    return s.ytdlp_version || null;
  } catch (e) {
    $('toolStatus').textContent = '⚠ ' + e;
    return null;
  }
}

// silent = the check at startup: only speaks up (with the modal) when a new version was installed.
async function updateYtdlp(silent, before) {
  const btn = $('updateBtn');
  btn.disabled = true;
  if (!silent) $('toolStatus').textContent = 'กำลังตรวจหาอัปเดต…';
  try {
    if (!before) before = await checkTools();
    await invoke('update_ytdlp');
    const after = await checkTools();
    if (after && before && after !== before) {
      showModal('อัปเดตตัวโหลดแล้ว',
        `yt-dlp ได้รับการอัปเดตเป็นเวอร์ชันใหม่ รองรับการเปลี่ยนแปลงล่าสุดของ YouTube, TikTok, Facebook และเว็บอื่น ๆ`,
        `${before} → ${after}`);
    } else if (!silent) {
      showModal('เป็นเวอร์ชันล่าสุดแล้ว', 'ตัวโหลดของคุณเป็นเวอร์ชันล่าสุด ไม่ต้องอัปเดต', after || '');
    }
  } catch (e) {
    await checkTools();
    if (!silent) showModal('อัปเดตไม่สำเร็จ', 'ตรวจสอบการเชื่อมต่ออินเทอร์เน็ตแล้วลองใหม่อีกครั้ง', String(e), true);
  } finally {
    btn.disabled = false;
  }
}

// ---------- BossKung Downloader update (GitHub Releases) ----------
let appUpdating = false;
const mb = (n) => (n / 1048576).toFixed(1);
const activeJobs = () => [...state.jobs.values()].filter((j) => !/\b(done|error|cancelled)\b/.test(j.el.className)).length;

// silent = startup check: says nothing unless a new version is found.
async function checkAppUpdate(silent) {
  if (appUpdating || $('appUpdateBtn').disabled) return;
  const btn = $('appUpdateBtn');
  btn.disabled = true;
  try {
    const up = await invoke('check_app_update');
    if (up) {
      btn.disabled = false;
      if (await askAppUpdate(up)) return await applyAppUpdate(up);
      return;
    }
    if (!silent) showModal('เป็นเวอร์ชันล่าสุดแล้ว', 'BossKung Downloader ของคุณเป็นเวอร์ชันล่าสุด', 'v' + (await invoke('app_version')));
  } catch (e) {
    if (!silent) showModal('ตรวจหาอัปเดตไม่สำเร็จ', 'ตรวจสอบการเชื่อมต่ออินเทอร์เน็ตแล้วลองใหม่อีกครั้ง', String(e), true);
  } finally {
    if (!appUpdating) btn.disabled = false;
  }
}

// ---------- question modal (replaces confirm()) ----------
// askModal({ title, text, detail, icon, ok, cancel, danger, facts: [[label, value]], changes: [] }) -> true / false
let askResolve = null;
function askModal(o) {
  if (appUpdating) return Promise.resolve(false);
  if (askResolve) answerAsk(false); // a newer question replaces an unanswered one
  showModal(o.title, o.text || '', o.detail || '');
  $('modalIcon').textContent = o.icon || '?';
  $('modalIcon').classList.add('up');
  $('modalIcon').classList.toggle('info', !o.danger);
  $('modal').classList.toggle('err', !!o.danger);
  const facts = o.facts || [];
  $('modalFacts').replaceChildren(...facts.map(([k, v]) => {
    const s = document.createElement('span');
    s.append(k + ' ', Object.assign(document.createElement('b'), { textContent: v }));
    return s;
  }));
  $('modalFacts').classList.toggle('hidden', !facts.length);
  const changes = o.changes || [];
  $('modalChangeList').replaceChildren(...changes.map((c) => Object.assign(document.createElement('li'), { textContent: c })));
  $('modalChanges').classList.toggle('hidden', !changes.length);
  $('modalYes').textContent = o.ok || 'ตกลง';
  $('modalNo').textContent = o.cancel || 'ยกเลิก';
  $('modalYes').classList.toggle('warn', !!o.danger);
  $('modalOk').classList.add('hidden');
  $('modalAsk').classList.remove('hidden');
  $('modalYes').focus();
  return new Promise((resolve) => { askResolve = resolve; });
}
function answerAsk(yes) {
  if (!askResolve) return;
  const r = askResolve;
  askResolve = null;
  $('modalAsk').classList.add('hidden');
  if (!yes) {
    askKeepOpen = false;
    $('modal').classList.add('hidden');
    if (modalQueue.length) showModal(...modalQueue.shift());
  }
  r(yes);
}
$('modalYes').onclick = () => { const keep = askKeepOpen; answerAsk(true); if (!keep) $('modal').classList.add('hidden'); askKeepOpen = false; };
$('modalNo').onclick = () => answerAsk(false);
let askKeepOpen = false; // the update question stays on screen and turns into the progress view

// "ตรวจพบเวอร์ชันใหม่": version, size, date and what is new; true on Update, false on Cancel.
async function askAppUpdate(up) {
  const current = await invoke('app_version');
  const facts = [];
  if (up.size) facts.push(['ขนาด', `${mb(up.size)} MB`]);
  if (up.published) {
    const d = new Date(up.published + 'T00:00:00');
    facts.push(['ออกเมื่อ', isNaN(d) ? up.published : d.toLocaleDateString('th-TH', { day: 'numeric', month: 'short', year: 'numeric' })]);
  }
  const active = activeJobs();
  if (active) facts.push(['คิวที่โหลดอยู่', `${active} รายการ (จะรอให้เสร็จก่อน)`]);
  askKeepOpen = true;
  return askModal({
    title: 'ตรวจพบเวอร์ชันใหม่', icon: '↻', ok: 'Update', cancel: 'Cancel', facts, changes: up.changes || [],
    text: 'BossKung Downloader มีเวอร์ชันใหม่ให้อัปเดต กด Update เพื่อดาวน์โหลดและติดตั้ง โปรแกรมจะปิดและเปิดขึ้นมาใหม่เองเมื่อเสร็จ',
    detail: `v${current} → v${up.version}`,
  });
}

async function applyAppUpdate(up) {
  const current = await invoke('app_version');
  showModal('กำลังอัปเดต', 'โปรแกรมจะปิดและเปิดขึ้นมาใหม่เองเมื่อเสร็จ', `v${current} → v${up.version}`);
  appUpdating = true; // from here on no other modal may replace this one
  const changes = up.changes || [];
  $('modalChangeList').replaceChildren(...changes.map((c) => Object.assign(document.createElement('li'), { textContent: c })));
  $('modalChanges').classList.toggle('hidden', !changes.length);
  $('modalIcon').textContent = '↻';
  $('modalIcon').classList.add('up');
  $('modalOk').classList.add('hidden');
  $('modalProgress').classList.remove('hidden');
  const step = (t, pct) => { $('modalStep').textContent = t; if (pct != null) $('modalBar').style.width = pct + '%'; };
  step('กำลังดาวน์โหลดอัปเดต…', 0);
  const off = await listen('app-update', (e) => {
    const { done, total } = e.payload;
    step(total ? `กำลังดาวน์โหลดอัปเดต… ${mb(done)} / ${mb(total)} MB` : `กำลังดาวน์โหลดอัปเดต… ${mb(done)} MB`,
      total ? Math.min(100, (done / total) * 100) : null);
  });
  try {
    const path = await invoke('download_app_update', { update: up });
    step('ดาวน์โหลดเสร็จแล้ว', 100);
    // never cut off a download in progress: wait for the queue to finish first
    while (activeJobs() > 0) {
      step(`รอให้ดาวน์โหลดที่ค้างอยู่ ${activeJobs()} รายการเสร็จก่อน แล้วจะอัปเดตทันที…`);
      await new Promise((r) => setTimeout(r, 1000));
    }
    step('กำลังติดตั้งเวอร์ชันใหม่…');
    await invoke('install_app_update', { path });
  } catch (e) {
    appUpdating = false;
    $('appUpdateBtn').disabled = false;
    showModal('อัปเดตไม่สำเร็จ', 'ลองกด Check Update ใหม่อีกครั้งภายหลัง', String(e), true);
  } finally {
    if (typeof off === 'function') off();
  }
}

// ---------- modal ----------
const modalQueue = [];
function showModal(title, text, detail, isError) {
  if (appUpdating) return;
  if (askResolve) { modalQueue.push([title, text, detail, isError]); return; } // shown after the update question
  $('modalTitle').textContent = title;
  $('modalText').textContent = text;
  $('modalDetail').textContent = detail || '';
  $('modalDetail').classList.toggle('hidden', !detail);
  $('modalIcon').textContent = isError ? '!' : '✓';
  $('modalIcon').classList.remove('up', 'info');
  $('modalOk').classList.remove('hidden');
  $('modalAsk').classList.add('hidden');
  $('modalFacts').classList.add('hidden');
  $('modalProgress').classList.add('hidden');
  $('modalChanges').classList.add('hidden');
  $('modal').classList.toggle('err', !!isError);
  $('modal').classList.remove('hidden');
  $('modalOk').focus();
}
// the update modal cannot be dismissed while it is working
function hideModal() {
  if (askResolve) return answerAsk(false);
  if (!appUpdating) $('modal').classList.add('hidden');
}
$('modalOk').onclick = hideModal;
$('modal').addEventListener('click', (e) => { if (e.target === $('modal')) hideModal(); });
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !$('modal').classList.contains('hidden')) hideModal();
});

// ---------- wire up ----------
$('urlForm').addEventListener('submit', fetchInfo);
$('pasteBtn').onclick = async () => {
  try {
    const t = await navigator.clipboard.readText();
    if (t) { $('url').value = t.trim(); fetchInfo(); return; }
  } catch (e) {}
  $('url').focus();
};
$('url').addEventListener('paste', () => setTimeout(() => {
  if (/^https?:\/\//.test($('url').value.trim())) fetchInfo();
}, 0));
$('pickDir').onclick = pickDir;
$('openDir').onclick = () => invoke('open_in_explorer', { path: state.settings.save_dir, create: true });
$('container').onchange = () => {
  if ($('container').dataset.audio) state.settings.audio_format = currentFormat();
  else state.settings.container = currentFormat();
  saveSettings();
};
$('downloadBtn').onclick = startDownload;
$('clearDone').onclick = () => {
  for (const [id, j] of state.jobs) {
    if (/\b(done|error|cancelled)\b/.test(j.el.className)) { j.el.remove(); state.jobs.delete(id); }
  }
  refreshEmpty();
};

$('appUpdateBtn').onclick = () => { closeMenu(); checkAppUpdate(false); };
$('updateBtn').onclick = () => { closeMenu(); updateYtdlp(false); };

// ---------- hamburger menu ----------
function openMenu() { $('menu').classList.remove('hidden'); $('menuBtn').setAttribute('aria-expanded', 'true'); }
function closeMenu() { $('menu').classList.add('hidden'); $('menuBtn').setAttribute('aria-expanded', 'false'); }
$('menuBtn').onclick = (e) => { e.stopPropagation(); $('menu').classList.contains('hidden') ? openMenu() : closeMenu(); };
document.addEventListener('click', (e) => { if (!$('menu').contains(e.target)) closeMenu(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeMenu(); });
// a dot on the menu button when a component is missing, since the status lives inside the menu
function setMissing(n) {
  $('menuDot').classList.toggle('hidden', !n);
  $('depsSummary').textContent = n ? `⚠ ขาด ${n} รายการ — กดเพื่อดาวน์โหลด` : 'ครบแล้ว · yt-dlp, FFmpeg, Deno';
}

// ---------- ส่วนประกอบที่จำเป็น ----------
let depsBusy = false;
let depsItems = [];
const depRow = (id) => $('depsList').querySelector(`[data-id="${id}"]`);

function renderDeps() {
  $('depsList').replaceChildren(...depsItems.map((c) => {
    const li = document.createElement('li');
    li.dataset.id = c.id;
    li.className = c.ok ? 'ok' : 'bad';
    li.innerHTML = '<span class="st"></span><span class="nm"><b></b><small></small></span><span class="ver"></span>';
    li.querySelector('.st').textContent = c.ok ? '✓' : '✕';
    li.querySelector('b').textContent = c.name;
    li.querySelector('small').textContent = c.desc;
    li.querySelector('.ver').textContent = c.ok ? (c.version || 'พร้อมใช้') : (c.fixable ? 'ไม่พบ / ใช้ไม่ได้' : 'ไม่พบ');
    return li;
  }));
  const missing = depsItems.filter((c) => !c.ok && c.fixable);
  const mb = Math.round(missing.reduce((s, c) => s + c.size, 0) / 1048576);
  $('depsFix').classList.toggle('hidden', !missing.length);
  $('depsFix').textContent = `ดาวน์โหลดส่วนที่ขาด (${missing.length} รายการ · ~${mb} MB)`;
  const note = $('depsNote');
  note.classList.remove('err');
  note.textContent = missing.length ? '' : '✓ ครบแล้ว พร้อมใช้งาน';
  setMissing(depsItems.filter((c) => !c.ok).length);
}

async function openDeps() {
  $('deps').classList.remove('hidden');
  if (depsBusy) return;
  $('depsList').innerHTML = '<li><span></span><span class="muted">กำลังตรวจ…</span></li>';
  $('depsFix').classList.add('hidden');
  $('depsNote').textContent = '';
  try { depsItems = await invoke('deps_status'); renderDeps(); }
  catch (e) { $('depsNote').textContent = String(e); $('depsNote').classList.add('err'); }
}
function closeDeps() { if (!depsBusy) $('deps').classList.add('hidden'); }

async function fixDeps() {
  if (activeJobs() > 0) {
    $('depsNote').textContent = 'รอให้ดาวน์โหลดที่ค้างอยู่เสร็จก่อน แล้วค่อยกดอีกครั้ง';
    $('depsNote').classList.add('err');
    return;
  }
  const ids = depsItems.filter((c) => !c.ok && c.fixable).map((c) => c.id);
  depsBusy = true;
  $('depsFix').disabled = true;
  $('depsClose').disabled = true;
  for (const id of ids) {
    const li = depRow(id);
    li.className = 'work';
    li.querySelector('.st').textContent = '↻';
    li.querySelector('.ver').textContent = 'รอคิว';
    li.insertAdjacentHTML('beforeend', '<div class="bar"><i></i></div>');
  }
  const off = await listen('deps', (e) => {
    const p = e.payload;
    const li = depRow(p.id);
    if (!li) return;
    const ver = li.querySelector('.ver');
    if (p.stage === 'download') {
      ver.textContent = p.total ? `${mb(p.done)} / ${mb(p.total)} MB` : `${mb(p.done)} MB`;
      if (p.total) li.querySelector('.bar i').style.width = (p.done / p.total) * 100 + '%';
    } else {
      ver.textContent = p.stage === 'verify' ? 'ตรวจ checksum…' : 'กำลังติดตั้ง…';
      li.querySelector('.bar i').style.width = '100%';
    }
  });
  let error = null;
  try { await invoke('install_deps', { ids }); } catch (e) { error = String(e); }
  if (typeof off === 'function') off();
  depsBusy = false;
  $('depsFix').disabled = false;
  $('depsClose').disabled = false;
  try { depsItems = await invoke('deps_status'); } catch (e) {}
  renderDeps();
  if (error) { $('depsNote').textContent = '✕ ' + error; $('depsNote').classList.add('err'); }
  else $('depsNote').textContent = '✓ ดาวน์โหลดและติดตั้งเรียบร้อย พร้อมใช้งาน';
  checkTools();
}

$('depsBtn').onclick = () => { closeMenu(); openDeps(); };
$('depsClose').onclick = closeDeps;
$('depsFix').onclick = fixDeps;
$('deps').addEventListener('click', (e) => { if (e.target === $('deps')) closeDeps(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeDeps(); });

// ---------- clip card extras / playlist wiring ----------
$('fileName').addEventListener('input', () => {
  $('nameReset').classList.toggle('hidden', !state.info || $('fileName').value === state.info.title);
});
$('nameReset').onclick = () => { if (state.info) $('fileName').value = state.info.title; $('nameReset').classList.add('hidden'); };
$('cutOn').onchange = () => {
  const on = $('cutOn').checked;
  $('cutBox').classList.toggle('hidden', !on);
  checkCut();
  if (on) { tlLoad(); tlDraw(); } else pv.pause();
};
$('cutStart').addEventListener('input', checkCut);
$('cutEnd').addEventListener('input', checkCut);
$('seenOpen').onclick = () => state.seen && invoke('open_in_explorer', { path: state.seen.file });
$('listOpen').onclick = openPlaylist;
$('listAll').onchange = () => {
  for (const r of $('listItems').children) r.querySelector('input').checked = $('listAll').checked;
  listCount();
};
$('listQuality').onchange = fillListFormats;
$('listDownload').onclick = downloadList;

// ---------- ประวัติการโหลด ----------
let historyItems = [];
function renderHistory() {
  const q = $('historySearch').value.trim().toLowerCase();
  const items = historyItems.filter((h) => !q || `${h.title} ${h.platform} ${h.file} ${h.url}`.toLowerCase().includes(q));
  $('historyClear').disabled = !historyItems.length;
  if (!items.length) {
    $('historyList').innerHTML = `<p class="muted history-empty">${historyItems.length ? 'ไม่พบรายการที่ค้นหา' : 'ยังไม่มีประวัติการโหลด'}</p>`;
    return;
  }
  $('historyList').replaceChildren(...items.map((h) => {
    const row = document.createElement('div');
    row.className = 'h-item' + (h.exists ? '' : ' gone');
    row.innerHTML = '<img alt=""><div class="h-main"><b></b><small></small></div><div class="h-acts">' +
      '<button class="ghost small h-open">เปิดไฟล์</button><button class="ghost small h-dir">โฟลเดอร์</button>' +
      '<button class="ghost small h-copy" title="คัดลอกลิงก์">🔗</button><button class="ghost small h-del" title="ลบออกจากประวัติ">✕</button></div>';
    const img = row.querySelector('img');
    if (h.thumbnail) img.src = h.thumbnail; else img.style.visibility = 'hidden';
    row.querySelector('b').textContent = h.title;
    row.querySelector('small').textContent = [h.platform, h.what, fmtDate(h.date), h.exists ? '' : '⚠ ไม่พบไฟล์ (ถูกย้ายหรือลบ)'].filter(Boolean).join(' · ');
    row.title = h.file;
    row.querySelector('.h-open').disabled = !h.exists;
    row.querySelector('.h-open').onclick = () => invoke('open_in_explorer', { path: h.file });
    row.querySelector('.h-dir').onclick = () => invoke('open_in_explorer', { path: h.file.replace(/[\\/][^\\/]*$/, '') });
    row.querySelector('.h-copy').onclick = async (ev) => {
      try { await navigator.clipboard.writeText(h.url); ev.target.textContent = '✓'; setTimeout(() => (ev.target.textContent = '🔗'), 1200); } catch (e) {}
    };
    row.querySelector('.h-del').onclick = async () => {
      await invoke('history_remove', { file: h.file });
      historyItems = historyItems.filter((x) => x.file !== h.file);
      renderHistory();
    };
    return row;
  }));
}
async function openHistory() {
  $('history').classList.remove('hidden');
  $('historySearch').value = '';
  $('historyList').innerHTML = '<p class="muted history-empty">กำลังโหลด…</p>';
  try { historyItems = await invoke('history_list'); } catch (e) { historyItems = []; }
  renderHistory();
  $('historySearch').focus();
}
$('historyBtn').onclick = () => { closeMenu(); openHistory(); };
$('historyClose').onclick = () => $('history').classList.add('hidden');
$('history').addEventListener('click', (e) => { if (e.target === $('history')) $('history').classList.add('hidden'); });
$('historySearch').addEventListener('input', renderHistory);
$('historyClear').onclick = async () => {
  const yes = await askModal({ title: 'ล้างประวัติการโหลดทั้งหมด?', text: 'รายการประวัติทั้งหมดจะหายไป ส่วนไฟล์ที่โหลดไว้ในเครื่องจะไม่ถูกลบ', icon: '!', ok: 'ล้างทั้งหมด', danger: true });
  if (!yes) return;
  await invoke('history_clear');
  historyItems = [];
  renderHistory();
};

// ---------- ตั้งค่า ----------
const NAME_EXAMPLES = {
  title_quality: 'เช่น เพลงใหม่ [1080p60].mp4',
  title: 'เช่น เพลงใหม่.mp4',
  uploader_title: 'เช่น BossKung - เพลงใหม่.mp4',
  date_title: 'เช่น 2026-12-12 - เพลงใหม่.mp4',
};
function openSettings() {
  const s = state.settings;
  $('setParallel').value = String(s.concurrency || 2);
  $('setName').value = s.name_template || 'title_quality';
  $('setNotify').checked = s.notify !== false;
  $('setDiscord').checked = s.discord !== false;
  $('setDiscordHide').checked = !!s.discord_hide_title;
  $('setDiscordHide').disabled = !$('setDiscord').checked;
  $('setNameExample').textContent = NAME_EXAMPLES[$('setName').value];
  $('settingsDlg').classList.remove('hidden');
}
function applySettings() {
  state.settings.concurrency = parseInt($('setParallel').value, 10);
  state.settings.name_template = $('setName').value;
  state.settings.notify = $('setNotify').checked;
  state.settings.discord = $('setDiscord').checked;
  state.settings.discord_hide_title = $('setDiscordHide').checked;
  $('setDiscordHide').disabled = !$('setDiscord').checked;
  $('setNameExample').textContent = NAME_EXAMPLES[$('setName').value];
  saveSettings();
  pushPresence();
}
['setParallel', 'setName', 'setNotify', 'setDiscord', 'setDiscordHide'].forEach((id) => ($(id).onchange = applySettings));
$('settingsBtn').onclick = () => { closeMenu(); openSettings(); };
$('settingsClose').onclick = () => $('settingsDlg').classList.add('hidden');
$('settingsDlg').addEventListener('click', (e) => { if (e.target === $('settingsDlg')) $('settingsDlg').classList.add('hidden'); });
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  $('history').classList.add('hidden');
  $('settingsDlg').classList.add('hidden');
});

// ---------- แท็บ ----------
function showPage(page) {
  document.querySelectorAll('.tab').forEach((t) => t.classList.toggle('active', t.dataset.page === page));
  $('pageDownload').classList.toggle('hidden', page !== 'download');
  $('pageStems').classList.toggle('hidden', page !== 'stems');
  $('pageBg').classList.toggle('hidden', page !== 'bg');
  $('pageUp').classList.toggle('hidden', page !== 'up');
  $('pageIp').classList.toggle('hidden', page !== 'ip');
  $('pageSub').classList.toggle('hidden', page !== 'sub');
  $('pageLive').classList.toggle('hidden', page !== 'live');
  $('pageCover').classList.toggle('hidden', page !== 'cover');
  if (page === 'cover' && typeof coverRefresh === 'function') coverRefresh();
  if (page === 'live' && typeof liveRefresh === 'function') liveRefresh();
  // the preview only runs while the tab is open (a live keeps going)
  if (page !== 'live' && typeof live !== 'undefined' && live.preview && !live.running) livePreviewToggle(false);
  if (page === 'sub' && typeof subRefresh === 'function') subRefresh();
  if (page !== 'sub' && typeof sub !== 'undefined') $('subVideo').pause();
  if (page === 'ip' && typeof ipRefresh === 'function') ipRefresh();
  if (page === 'up' && typeof upRefresh === 'function') upRefresh();
  if (page === 'bg' && typeof bgRefresh === 'function') bgRefresh();
  if (page === 'stems') stemRefresh();
  else pv.pause && pv.pause();
}
document.querySelectorAll('.tab').forEach((t) => (t.onclick = () => showPage(t.dataset.page)));
$('sideHistory').onclick = () => $('historyBtn').click();
$('sideSettings').onclick = () => $('settingsBtn').click();

// ---------- แยกเสียง ----------
state.stemJobs = new Map();
const stem = {
  src: null, // { value: path or link, title, link: bool }
  mode: localStorage.getItem('stemMode') || 'two',
};
const STEM_SIZES = { two: 'เสียงร้อง + ดนตรี', four: '4 ส่วน', six: '6 ส่วน' };
const fileName = (p) => p.split(/[\\/]/).pop().replace(/\.[^.]+$/, '');

function stemSetSource(src) {
  stem.src = src;
  $('stemSource').classList.toggle('hidden', !src);
  $('stemDrop').classList.toggle('hidden', !!src);
  if (src) $('stemSrcName').textContent = src.title || src.value;
  stemRefresh();
}
async function stemRefresh() {
  document.querySelectorAll('#stemModes .mode').forEach((b) => b.classList.toggle('sel', b.dataset.mode === stem.mode));
  $('stemStart').disabled = !stem.src;
  try {
    const miss = await invoke('stems_missing', { mode: stem.mode });
    $('stemNote').textContent = miss > 0
      ? `ครั้งแรกต้องโหลดโมเดลแยกเสียง ~${Math.round(miss / 1048576)} MB (ครั้งเดียว ใช้ได้ตลอด)`
      : 'ใช้การ์ดจอช่วยแยกเสียงอัตโนมัติ (ถ้ามี) ไม่มีก็ใช้ CPU ได้ แต่ช้ากว่า';
  } catch { $('stemNote').textContent = ''; }
}
document.querySelectorAll('#stemModes .mode').forEach((b) => (b.onclick = () => {
  stem.mode = b.dataset.mode;
  localStorage.setItem('stemMode', stem.mode);
  stemRefresh();
}));
$('stemPick').onclick = async () => {
  const p = await invoke('pick_audio_file');
  if (p) stemSetSource({ value: p, title: fileName(p), link: false });
};
$('stemUrl').addEventListener('keydown', (e) => {
  const u = $('stemUrl').value.trim();
  if (e.key === 'Enter' && /^https?:\/\//.test(u)) { stemSetSource({ value: u, title: u, link: true }); $('stemUrl').value = ''; }
});
$('stemUrl').addEventListener('paste', () => setTimeout(() => {
  const u = $('stemUrl').value.trim();
  if (/^https?:\/\//.test(u)) { stemSetSource({ value: u, title: u, link: true }); $('stemUrl').value = ''; }
}, 0));
$('stemSrcClear').onclick = () => stemSetSource(null);
$('toStems').onclick = () => {
  if (!state.info) return;
  stemSetSource({ value: state.info.url, title: state.info.title, link: true });
  showPage('stems');
};

// files dropped on the window (Tauri gives real paths): go to แยกเสียง
const AUDIO_EXT = /\.(mp3|wav|m4a|flac|ogg|opus|aac|wma|mp4|mkv|webm|mov)$/i;
const dropZones = () => [$('stemDrop'), $('bgDrop'), $('upDrop'), $('ipDrop'), $('subDrop'), $('cvDrop')];
listen('tauri://drag-enter', () => dropZones().forEach((z) => z.classList.add('over')));
listen('tauri://drag-leave', () => dropZones().forEach((z) => z.classList.remove('over')));
listen('tauri://drag-drop', (e) => {
  dropZones().forEach((z) => z.classList.remove('over'));
  const paths = (e.payload && e.payload.paths) || [];
  const pics = paths.filter((x) => /\.(png|jpe?g|jfif|webp|bmp)$/i.test(x));
  if (pics.length && !$('pageIp').classList.contains('hidden')) { ipOpenPic(pics[0]); return; }
  if (pics.length && !$('pageUp').classList.contains('hidden')) { upAdd(pics); return; }
  if (pics.length) { showPage('bg'); bgAdd(pics); return; }
  const p = paths.find((x) => AUDIO_EXT.test(x));
  if (!p) return;
  if (!$('pageSub').classList.contains('hidden')) { subOpen(p); return; }
  if (!$('pageCover').classList.contains('hidden') && window.coverSetSource) { coverSetSource(Cover.source(p)); return; }
  showPage('stems');
  stemSetSource({ value: p, title: fileName(p), link: false });
});

$('stemStart').onclick = async () => {
  if (!stem.src) return;
  const miss = await invoke('stems_missing', { mode: stem.mode }).catch(() => 0);
  if (miss > 0) {
    const yes = await askModal({
      title: 'ต้องโหลดโมเดลแยกเสียงก่อน', icon: '⬇', ok: 'โหลดและเริ่มแยกเสียง',
      text: 'ใช้แยกเสียงแบบนี้ครั้งแรก ต้องโหลดโมเดลก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
      detail: `ประมาณ ${Math.round(miss / 1048576)} MB`,
      facts: [['แยกเป็น', STEM_SIZES[stem.mode]], ['ใช้การ์ดจอช่วย', 'อัตโนมัติ']],
    });
    if (!yes) return;
  }
  const req = {
    source: stem.src.value, mode: stem.mode, format: '', dir: '', // parts wait in the work folder until "ดาวน์โหลด"
    title: stem.src.link ? '' : stem.src.title,
  };
  const id = await invoke('stems_start', { req });
  addStemJob(id, stem.src, stem.mode);
  stemSetSource(null);
};

function addStemJob(id, src, mode) {
  let j = state.stemJobs.get(id);
  if (!j) {
    const el = $('stemTpl').content.firstElementChild.cloneNode(true);
    j = { el, stems: true, state: 'queued', audios: [] };
    el.querySelector('.act-cancel').onclick = () => invoke('stems_cancel', { id }).then(() => setStemState(j, { state: 'cancelled' }));
    el.querySelector('.act-open').onclick = () => invoke('open_in_explorer', { path: j.saved || state.settings.save_dir });
    el.querySelector('.act-remove').onclick = () => removeStemJob(id, j);
    state.stemJobs.set(id, j);
    $('stemQueue').prepend(el);
    setStemState(j, { state: 'queued' });
  }
  if (src) {
    j.title = src.title;
    j.el.querySelector('.job-title').textContent = src.title;
    j.el.querySelector('.job-sub').textContent = `${STEM_SIZES[mode]}${src.link ? ' · จากลิงก์' : ' · ไฟล์ในเครื่อง'}`;
  }
  stemEmpty();
  return j;
}
function stemEmpty() {
  const e = $('stemQueue').querySelector('.empty');
  if (e) e.classList.toggle('hidden', state.stemJobs.size > 0);
}

function setStemState(j, ev) {
  if (j.state === 'cancelled' && ev.state !== 'cancelled') return;
  j.state = ev.state;
  if (ev.percent != null) j.percent = ev.percent;
  const el = j.el;
  el.className = 'job stem-job ' + (ev.state === 'separating' || ev.state === 'pack' || ev.state === 'fetching' ? 'downloading' : ev.state === 'decoding' || ev.state === 'writing' ? 'processing' : ev.state);
  const running = !['done', 'error', 'cancelled'].includes(ev.state);
  el.querySelector('.act-cancel').classList.toggle('hidden', !running);
  el.querySelector('.act-open').classList.toggle('hidden', !j.saved);
  el.querySelector('.act-remove').classList.toggle('hidden', running);
  const pct = ev.percent != null ? Math.floor(ev.percent) + '%' : '';
  const status = el.querySelector('.job-status');
  const fill = el.querySelector('.fill');
  fill.style.width = (ev.percent != null ? ev.percent : ev.state === 'done' ? 100 : 0) + '%';
  switch (ev.state) {
    case 'queued': status.textContent = 'รอคิว… (แยกเสียงทีละเพลง)'; break;
    case 'pack': status.textContent = `กำลังโหลดโมเดลแยกเสียง (ครั้งแรก) ${pct}`; break;
    case 'fetching': status.textContent = `กำลังโหลดเพลงจากลิงก์ ${pct}`; break;
    case 'decoding': status.textContent = 'กำลังอ่านไฟล์เพลง…'; fill.style.width = '100%'; break;
    case 'separating': {
      const dev = ev.device === 'Gpu' ? 'ใช้การ์ดจอ' : ev.device === 'Cpu' ? 'ใช้ CPU' : '';
      const eta = ev.eta != null && ev.percent < 100 ? 'เหลือ ' + fmtTime(ev.eta) : '';
      status.textContent = ['กำลังแยกเสียง', pct, dev, eta].filter(Boolean).join(' · ');
      break;
    }
    case 'writing': status.textContent = 'กำลังแปลงเป็น MP3…'; fill.style.width = '100%'; break;
    case 'done':
      j.folder = ev.folder; // the work folder: nothing is in the user's folders yet
      status.textContent = j.saved ? 'บันทึกแล้ว · ' + j.saved : 'แยกเสร็จแล้ว · ฟังและปรับเสียงได้ด้านล่าง แล้วกด ดาวน์โหลด';
      // a link job shows the URL until now: use the song name
      if (ev.title) { j.title = ev.title; el.querySelector('.job-title').textContent = ev.title; }
      buildMixer(j, ev.files || []);
      break;
    case 'error': status.textContent = ev.message || 'แยกเสียงไม่สำเร็จ'; break;
    case 'cancelled': status.textContent = 'ยกเลิกแล้ว'; break;
  }
}
listen('stem-job', (e) => {
  const ev = e.payload;
  const j = state.stemJobs.get(ev.id) || addStemJob(ev.id, null);
  setStemState(j, ev);
  pushPresence();
});
$('stemClearDone').onclick = () => {
  for (const [id, j] of state.stemJobs) {
    if (['done', 'error', 'cancelled'].includes(j.state)) removeStemJob(id, j, true);
  }
  stemEmpty();
};

// ---------- timeline: every part as a waveform lane, played together; volume / mute / solo each ----------
const fileSrc = (p) => (window.__demoSrc && window.__demoSrc[p]) || (window.__TAURI__ && window.__TAURI__.core.convertFileSrc ? window.__TAURI__.core.convertFileSrc(p) : p);
const STEM_COLORS = { vocals: '#ff6b6b', no_vocals: '#7c9cff', drums: '#ffb84d', bass: '#7c9cff', guitar: '#5fd38d', piano: '#c58cff', other: '#4fd1d9' };
const fmtClock = (s) => fmtTime(s || 0) || '0:00';

function buildMixer(j, files) {
  const box = j.el.querySelector('.mixer');
  const heads = box.querySelector('.mx-heads');
  const lanes = box.querySelector('.mx-lanes');
  stopMix(j);
  heads.innerHTML = '';
  lanes.querySelectorAll('.mx-wave').forEach((c) => c.remove());
  j.audios = [];
  j.solo = null;
  if (!files.length) return;
  for (const f of files) {
    const color = STEM_COLORS[f.name] || '#ff7a45';
    const a = new Audio();
    a.preload = 'auto';
    a.src = fileSrc(f.path);
    const head = document.createElement('div');
    head.className = 'mx-track';
    head.style.setProperty('--c', color);
    head.innerHTML = '<div class="mx-row"><span class="name"></span><button class="m" title="ปิดเสียงส่วนนี้ (Mute)">M</button><button class="s" title="ฟังส่วนนี้อย่างเดียว (Solo)">S</button></div>' +
      '<div class="mx-row"><input type="range" min="0" max="100" value="100" aria-label="ระดับเสียง"><span class="pct">100%</span></div>';
    head.querySelector('.name').textContent = f.label;
    const wave = document.createElement('canvas');
    wave.className = 'mx-wave loading';
    wave.style.setProperty('--c', color);
    lanes.insertBefore(wave, lanes.querySelector('.mx-dim'));
    const part = { a, f, head, wave, color, on: true, vol: 1, peaks: null };
    head.querySelector('.m').onclick = () => { part.on = !part.on; if (j.solo === part) j.solo = null; mixApply(j); };
    head.querySelector('.s').onclick = () => { j.solo = j.solo === part ? null : part; mixApply(j); };
    head.querySelector('input').oninput = (e) => { part.vol = e.target.value / 100; mixApply(j); };
    heads.appendChild(head);
    j.audios.push(part);
    invoke('stem_peaks', { path: f.path }).then((p) => { part.peaks = p; wave.classList.remove('loading'); drawWave(part); }).catch(() => wave.classList.remove('loading'));
  }
  const master = j.audios[0].a;
  const playBtn = box.querySelector('.mx-play');
  const dur = () => (isFinite(master.duration) ? master.duration : 0);
  const seekTo = (t) => { t = Math.max(0, Math.min(dur(), t)); j.audios.forEach((p) => (p.a.currentTime = t)); drawHead(j); };
  j.toggle = () => {
    if (master.paused) {
      stemJobsStopOthers(j);
      const t = master.currentTime >= dur() - 0.05 ? 0 : master.currentTime;
      j.audios.forEach((p) => { p.a.currentTime = t; p.a.play().catch(() => {}); });
    } else j.audios.forEach((p) => p.a.pause());
  };
  playBtn.onclick = j.toggle;
  // click or drag on the lanes to move the playhead
  lanes.onpointerdown = (e) => {
    const r = lanes.getBoundingClientRect();
    const go = (x) => seekTo(((x - r.left) / r.width) * dur());
    go(e.clientX);
    lanes.setPointerCapture(e.pointerId);
    lanes.onpointermove = (m) => go(m.clientX);
    lanes.onpointerup = () => { lanes.onpointermove = null; };
  };
  box.querySelector('.mx-reset').onclick = () => {
    j.solo = null;
    j.audios.forEach((p) => { p.on = true; p.vol = 1; p.head.querySelector('input').value = 100; });
    mixApply(j);
  };
  box.querySelector('.mx-download').onclick = () => openExport(j);
  master.addEventListener('loadedmetadata', () => { box.querySelector('.mx-dur').textContent = fmtClock(dur()); drawRuler(j); drawHead(j); });
  master.addEventListener('timeupdate', () => {
    // keep the others on the master's clock
    j.audios.slice(1).forEach((p) => { if (!master.paused && Math.abs(p.a.currentTime - master.currentTime) > 0.08) p.a.currentTime = master.currentTime; });
  });
  master.addEventListener('play', () => {
    playBtn.textContent = '❚❚';
    const tick = () => { drawHead(j); if (!master.paused) j.raf = requestAnimationFrame(tick); };
    tick();
  });
  master.addEventListener('pause', () => { playBtn.textContent = '▶'; drawHead(j); });
  master.addEventListener('ended', () => j.audios.forEach((p) => p.a.pause()));
  j.ro = new ResizeObserver(() => { j.audios.forEach(drawWave); drawRuler(j); });
  j.ro.observe(lanes);
  box.classList.remove('hidden');
  mixApply(j);
  drawHead(j);
}

const audibleGain = (j, p) => (j.solo ? (j.solo === p ? p.vol : 0) : p.on ? p.vol : 0);
function mixApply(j) {
  for (const p of j.audios) {
    const g = audibleGain(j, p);
    p.a.volume = g;
    p.head.classList.toggle('off', g === 0);
    p.head.querySelector('.m').classList.toggle('on-m', !p.on);
    p.head.querySelector('.s').classList.toggle('on-s', j.solo === p);
    p.head.querySelector('.pct').textContent = Math.round(p.vol * 100) + '%';
    drawWave(p, g);
  }
}

// mirrored bars, as tall as the part is loud, faded by its volume
function drawWave(p, gain) {
  const c = p.wave;
  const w = c.clientWidth, h = c.clientHeight;
  if (!w || !p.peaks) return;
  const dpr = window.devicePixelRatio || 1;
  c.width = Math.round(w * dpr);
  c.height = Math.round(h * dpr);
  const g = c.getContext('2d');
  g.scale(dpr, dpr);
  const level = gain == null ? (p.a.volume ?? 1) : gain;
  const bar = 2, gap = 1, n = Math.floor(w / (bar + gap));
  const max = Math.max(0.05, ...p.peaks);
  g.fillStyle = level === 0 ? '#555b66' : p.color;
  g.globalAlpha = level === 0 ? 0.5 : 0.35 + 0.65 * level;
  for (let i = 0; i < n; i++) {
    const a = Math.floor((i / n) * p.peaks.length), b = Math.max(a + 1, Math.floor(((i + 1) / n) * p.peaks.length));
    let v = 0;
    for (let k = a; k < b; k++) v = Math.max(v, p.peaks[k]);
    const bh = Math.max(1.5, (v / max) * (h - 8) * (level === 0 ? 1 : Math.max(0.25, level)));
    g.fillRect(i * (bar + gap), (h - bh) / 2, bar, bh);
  }
}
function drawRuler(j) {
  const ruler = j.el.querySelector('.mx-ruler');
  const d = j.audios[0] && j.audios[0].a.duration;
  ruler.innerHTML = '';
  if (!isFinite(d) || !d) return;
  const want = Math.max(2, Math.floor(ruler.clientWidth / 70));
  const step = [1, 2, 5, 10, 15, 30, 60, 120, 300].find((s) => d / s <= want) || 600;
  for (let t = 0; t <= d; t += step) {
    const s = document.createElement('span');
    s.style.left = (t / d) * 100 + '%';
    s.textContent = fmtClock(t);
    ruler.appendChild(s);
  }
}
function drawHead(j) {
  const m = j.audios[0] && j.audios[0].a;
  if (!m) return;
  const pct = isFinite(m.duration) && m.duration ? (m.currentTime / m.duration) * 100 : 0;
  j.el.querySelector('.mx-line').style.left = pct + '%';
  j.el.querySelector('.mx-dim').style.left = pct + '%';
  j.el.querySelector('.mx-cur').textContent = fmtClock(m.currentTime);
}
function stopMix(j) {
  (j.audios || []).forEach((p) => { p.a.pause(); p.a.removeAttribute('src'); p.a.load(); });
  if (j.ro) j.ro.disconnect();
  if (j.raf) cancelAnimationFrame(j.raf);
}
function stemJobsStopOthers(j) {
  for (const o of state.stemJobs.values()) if (o !== j) (o.audios || []).forEach((p) => p.a.pause());
}
function removeStemJob(id, j, keepEmpty) {
  stopMix(j);
  if (j.folder) invoke('stems_discard', { folder: j.folder }).catch(() => {}); // only the app's work copy; saved files stay
  j.el.remove();
  state.stemJobs.delete(id);
  if (!keepEmpty) stemEmpty();
}

// ---------- "ดาวน์โหลด" dialog: one mixed file, or a file per part ----------
const ex = { job: null, mode: localStorage.getItem('exMode') || 'mix', format: localStorage.getItem('exFormat') || 'mp3', pick: new Set() };
function openExport(j) {
  ex.job = j;
  ex.pick = new Set(j.audios.filter((p) => audibleGain(j, p) > 0).map((p) => p.f.path));
  if (!ex.pick.size) ex.pick = new Set(j.audios.map((p) => p.f.path));
  $('exSong').textContent = j.title || '';
  $('exDir').textContent = state.settings.save_dir;
  $('exDir').title = state.settings.save_dir;
  exRender();
  $('exportDlg').classList.remove('hidden');
  $('exGo').focus();
}
function exRender() {
  const j = ex.job;
  document.querySelectorAll('.ex-choice').forEach((b) => b.classList.toggle('sel', b.dataset.mode === ex.mode));
  document.querySelectorAll('#exFormat button').forEach((b) => b.classList.toggle('sel', b.dataset.f === ex.format));
  $('exFormatNote').textContent = ex.format === 'mp3' ? 'ไฟล์เล็ก ใช้ได้ทุกที่ (320 kbps)' : 'คุณภาพเต็ม ไฟล์ใหญ่ เหมาะกับงานตัดต่อ';
  const box = $('exDetail');
  box.replaceChildren();
  if (ex.mode === 'mix') {
    const line = document.createElement('div');
    line.className = 'ex-mixline';
    for (const p of j.audios) {
      const g = audibleGain(j, p);
      const c = document.createElement('span');
      c.className = 'chip' + (g === 0 ? ' mute' : '');
      c.style.setProperty('--c', p.color);
      c.append(document.createElement('i'), `${p.f.label} ${Math.round(g * 100)}%`);
      line.appendChild(c);
    }
    box.append(Object.assign(document.createElement('div'), { className: 'muted', textContent: 'ระดับเสียงที่จะรวม (ปรับได้บน timeline)', style: 'margin-bottom:6px' }), line);
    $('exGo').disabled = !j.audios.some((p) => audibleGain(j, p) > 0);
  } else {
    box.append(Object.assign(document.createElement('div'), { className: 'muted', textContent: 'เลือกส่วนที่ต้องการ', style: 'margin-bottom:4px' }));
    for (const p of j.audios) {
      const l = document.createElement('label');
      const cb = Object.assign(document.createElement('input'), { type: 'checkbox', checked: ex.pick.has(p.f.path) });
      cb.onchange = () => { cb.checked ? ex.pick.add(p.f.path) : ex.pick.delete(p.f.path); $('exGo').disabled = !ex.pick.size; };
      l.append(cb, p.f.label);
      box.appendChild(l);
    }
    $('exGo').disabled = !ex.pick.size;
  }
  $('exGo').textContent = ex.mode === 'mix' ? '⬇ ดาวน์โหลดไฟล์มิกซ์' : `⬇ ดาวน์โหลด ${ex.pick.size} ไฟล์`;
}
document.querySelectorAll('.ex-choice').forEach((b) => (b.onclick = () => { ex.mode = b.dataset.mode; localStorage.setItem('exMode', ex.mode); exRender(); }));
document.querySelectorAll('#exFormat button').forEach((b) => (b.onclick = () => { ex.format = b.dataset.f; localStorage.setItem('exFormat', ex.format); exRender(); }));
$('exPickDir').onclick = async () => { await pickDir(); $('exDir').textContent = state.settings.save_dir; $('exDir').title = state.settings.save_dir; };
const closeExport = () => $('exportDlg').classList.add('hidden');
$('exCancel').onclick = closeExport;
$('exportDlg').addEventListener('click', (e) => { if (e.target === $('exportDlg')) closeExport(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !$('exportDlg').classList.contains('hidden')) closeExport(); });
$('exGo').onclick = async () => {
  const j = ex.job;
  const parts = j.audios
    .filter((p) => ex.mode === 'mix' || ex.pick.has(p.f.path))
    .map((p) => ({ path: p.f.path, label: p.f.label, gain: audibleGain(j, p) }));
  const go = $('exGo');
  go.disabled = true;
  go.textContent = ex.mode === 'mix' ? 'กำลังรวมเสียง…' : 'กำลังบันทึก…';
  try {
    const path = await invoke('stems_export', { req: { parts, mode: ex.mode, format: ex.format, dir: state.settings.save_dir, title: j.title || 'เพลง' } });
    closeExport();
    j.saved = path;
    j.el.querySelector('.act-open').classList.remove('hidden');
    j.el.querySelector('.job-status').textContent = 'บันทึกแล้ว · ' + path;
    showModal('ดาวน์โหลดเสร็จแล้ว', ex.mode === 'mix' ? 'บันทึกไฟล์มิกซ์แล้ว' : `บันทึก ${parts.length} ไฟล์ไว้ในโฟลเดอร์แล้ว`, path);
  } catch (e) {
    showModal('ดาวน์โหลดไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(e), true);
  } finally {
    exRender();
  }
};

// ---------- ตัดพื้นหลัง: pictures one at a time on the graphics card; saved only with "ดาวน์โหลด" ----------
state.bgJobs = new Map();
const IMAGE_EXT = /\.(png|jpe?g|jfif|webp|bmp)$/i;
const bgDevice = (d) => (d === 'Gpu' ? 'ใช้การ์ดจอ' : d === 'Cpu' ? 'ใช้ CPU' : '');

async function bgRefresh() {
  $('bgDir').textContent = state.settings.save_dir || '';
  $('bgDir').title = state.settings.save_dir || '';
  try {
    const miss = await invoke('bg_missing');
    $('bgNote').textContent = miss > 0
      ? `ครั้งแรกต้องโหลดโมเดลตัดพื้นหลัง ~${Math.round(miss / 1048576)} MB (ครั้งเดียว ใช้ได้ตลอด) · ทำงานในเครื่องนี้ทั้งหมด ไม่อัปโหลดรูปไปไหน`
      : 'ใช้การ์ดจอช่วยอัตโนมัติ (ประมาณ 5 วินาทีต่อรูป ไม่มีการ์ดจอใช้ CPU ได้แต่ช้ากว่า) · ทำงานในเครื่องนี้ทั้งหมด ไม่อัปโหลดรูปไปไหน';
  } catch { $('bgNote').textContent = ''; }
}

// asks once (first use) to download the model, then queues every picture
async function bgAdd(paths) {
  paths = paths.filter((p) => IMAGE_EXT.test(p));
  if (!paths.length) return;
  const miss = await invoke('bg_missing').catch(() => 0);
  if (miss > 0) {
    const yes = await askModal({
      title: 'ต้องโหลดโมเดลตัดพื้นหลังก่อน', icon: '⬇', ok: 'โหลดและเริ่ม',
      text: 'ใช้ตัดพื้นหลังครั้งแรก ต้องโหลดโมเดล AI ก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
      detail: `ประมาณ ${Math.round(miss / 1048576)} MB`,
      facts: [['รูปที่เลือก', `${paths.length} รูป`], ['ใช้การ์ดจอช่วย', 'อัตโนมัติ']],
    });
    if (!yes) return;
  }
  for (const p of paths) {
    const id = await invoke('bg_start', { path: p });
    addBgJob(id, p);
  }
  bgRefresh();
}

function addBgJob(id, path) {
  let j = state.bgJobs.get(id);
  if (!j) {
    const el = $('bgTpl').content.firstElementChild.cloneNode(true);
    j = { id, el, bg: true, state: 'queued' };
    el.querySelector('.act-save').onclick = () => bgSave([j]);
    el.querySelector('.act-edit').onclick = () => openEditor(j);
    el.querySelector('.act-ip').onclick = () => { if (j.out) { showPage('ip'); ipOpenPic(j.out, (j.title || 'รูป') + ' (ตัดพื้นหลัง)'); } };
    el.querySelector('.act-up').onclick = () => { if (j.out) { showPage('up'); upAdd([j.out], (j.title || 'รูป') + ' (ตัดพื้นหลัง)'); } };
    el.querySelector('.act-open').onclick = () => invoke('open_in_explorer', { path: j.saved });
    el.querySelector('.act-remove').onclick = () => removeBgJob(j);
    const view = el.querySelector('.bg-view');
    const seek = (e) => {
      const r = view.getBoundingClientRect();
      view.style.setProperty('--x', Math.min(100, Math.max(0, ((e.clientX - r.left) / r.width) * 100)) + '%');
    };
    view.addEventListener('pointerdown', (e) => {
      if (j.state !== 'done') return;
      view.setPointerCapture(e.pointerId);
      seek(e);
      view.onpointermove = seek;
    });
    const stop = () => (view.onpointermove = null);
    view.addEventListener('pointerup', stop);
    view.addEventListener('pointercancel', stop);
    state.bgJobs.set(id, j);
    $('bgList').prepend(el);
    setBgState(j, { state: 'queued' });
  }
  if (path && !j.path) {
    j.path = path;
    j.title = fileName(path);
    j.el.querySelector('.bg-before').src = fileSrc(path);
    j.el.querySelector('.bg-name').textContent = j.title;
    j.el.querySelector('.bg-name').title = path;
  }
  bgEmpty();
  return j;
}

function bgEmpty() {
  const e = $('bgList').querySelector('.empty');
  if (e) e.classList.toggle('hidden', state.bgJobs.size > 0);
  const ready = [...state.bgJobs.values()].filter((j) => j.state === 'done');
  $('bgSaveAll').classList.toggle('hidden', ready.length < 2);
  $('bgSaveAll').textContent = `⬇ ดาวน์โหลดทั้งหมด (${ready.length})`;
}

function setBgState(j, ev) {
  if (j.state === 'cancelled') return;
  j.state = ev.state;
  const el = j.el;
  el.className = 'bg-card ' + ev.state + (j.saved ? ' saved' : '');
  const status = el.querySelector('.bg-status');
  const fill = el.querySelector('.fill');
  fill.style.width = (ev.pct != null ? ev.pct : 0) + '%';
  el.querySelector('.act-save').disabled = ev.state !== 'done';
  el.querySelector('.act-edit').disabled = ev.state !== 'done';
  el.querySelector('.act-up').disabled = ev.state !== 'done';
  el.querySelector('.act-ip').disabled = ev.state !== 'done';
  el.querySelector('.act-remove').title = ['queued', 'pack', 'working'].includes(ev.state) ? 'ยกเลิก' : 'ลบออกจากรายการ';
  const meta = el.querySelector('.bg-meta');
  switch (ev.state) {
    case 'queued': status.textContent = 'รอคิว…'; meta.textContent = 'รอคิว'; break;
    case 'pack': status.textContent = `กำลังโหลดโมเดลตัดพื้นหลัง (ครั้งแรก) ${Math.floor(ev.pct || 0)}%`; meta.textContent = 'กำลังโหลดโมเดล'; break;
    case 'working': status.textContent = 'กำลังตัดพื้นหลัง…'; meta.textContent = 'กำลังตัดพื้นหลัง'; break;
    case 'done':
      j.out = ev.out;
      j.size = ev.width ? `${ev.width}×${ev.height}` : '';
      el.querySelector('.bg-after').src = fileSrc(ev.out);
      el.querySelector('.bg-view').style.setProperty('--x', '50%');
      meta.textContent = [j.size, bgDevice(ev.device), 'ลากเส้นกลางรูปเพื่อเทียบ'].filter(Boolean).join(' · ');
      bgRefresh(); // the model is here now
      break;
    case 'error': status.textContent = ev.error || 'ตัดพื้นหลังไม่สำเร็จ'; meta.textContent = 'ไม่สำเร็จ'; break;
  }
  bgEmpty();
}

listen('bg-job', (e) => {
  const ev = e.payload;
  const j = state.bgJobs.get(ev.id) || addBgJob(ev.id, null);
  setBgState(j, ev);
  pushPresence();
});

function removeBgJob(j, keepEmpty) {
  if (['queued', 'pack', 'working'].includes(j.state)) invoke('bg_cancel', { id: j.id });
  j.state = 'cancelled';
  if (j.out) invoke('bg_discard', { file: j.out });
  if (j.path) invoke('bg_discard', { file: j.path }); // only a pasted picture lives in the work folder
  j.el.remove();
  state.bgJobs.delete(j.id);
  if (!keepEmpty) bgEmpty();
  pushPresence();
}

async function bgSave(jobs) {
  jobs = jobs.filter((j) => j.state === 'done');
  if (!jobs.length) return;
  const btns = jobs.map((j) => j.el.querySelector('.act-save'));
  btns.forEach((b) => { b.disabled = true; b.textContent = 'กำลังบันทึก…'; });
  try {
    const saved = await invoke('bg_export', { items: jobs.map((j) => ({ path: j.out, name: j.title || 'รูป' })), dir: state.settings.save_dir });
    jobs.forEach((j, i) => {
      j.saved = saved[i];
      j.el.classList.add('saved');
      j.el.querySelector('.act-open').classList.remove('hidden');
      j.el.querySelector('.bg-meta').textContent = '✓ บันทึกแล้ว · ' + saved[i].split(/[\\/]/).pop();
      j.el.querySelector('.bg-meta').title = saved[i];
    });
    if (jobs.length > 1) showModal('ดาวน์โหลดเสร็จแล้ว', `บันทึก ${jobs.length} รูปเป็น PNG พื้นใสแล้ว`, state.settings.save_dir);
  } catch (e) {
    showModal('ดาวน์โหลดไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(e), true);
  } finally {
    btns.forEach((b) => { b.disabled = false; b.textContent = '⬇ PNG'; });
  }
}

$('bgPick').onclick = async () => bgAdd((await invoke('pick_images')) || []);
$('bgPickDir').onclick = async () => { await pickDir(); bgRefresh(); };
$('bgSaveAll').onclick = () => bgSave([...state.bgJobs.values()]);
$('bgClear').onclick = () => {
  for (const j of [...state.bgJobs.values()]) removeBgJob(j, true);
  bgEmpty();
};
// Ctrl+V on the ตัดพื้นหลัง page: a copied picture (screenshot, image from a web page)
document.addEventListener('paste', async (e) => {
  const toUp = !$('pageUp').classList.contains('hidden'), toIp = !$('pageIp').classList.contains('hidden');
  if (($('pageBg').classList.contains('hidden') && !toUp && !toIp) || /INPUT|TEXTAREA/.test(document.activeElement.tagName)) return;
  const items = [...(e.clipboardData ? e.clipboardData.items : [])].filter((i) => i.type.startsWith('image/'));
  if (!items.length) return;
  e.preventDefault();
  const paths = [];
  for (const it of items) {
    try {
      const buf = new Uint8Array(await it.getAsFile().arrayBuffer());
      paths.push(await invoke('bg_paste', buf));
    } catch (err) {
      showModal('วางรูปไม่สำเร็จ', 'ลองบันทึกรูปเป็นไฟล์แล้วเลือกรูปแทน', String(err), true);
    }
  }
  if (toIp) { if (paths[0]) ipOpenPic(paths[0]); } else toUp ? upAdd(paths) : bgAdd(paths);
});

// ---------- ขยายรูป: Real-ESRGAN 2× / 4×, tile by tile on the graphics card ----------
state.upJobs = new Map();
const up = { scale: +(localStorage.getItem('upScale') || 4), kind: localStorage.getItem('upKind') || 'photo' };
const UP_KIND = { photo: 'รูปถ่าย', anime: 'การ์ตูน' };

async function upRefresh() {
  $('upDir').textContent = state.settings.save_dir || '';
  $('upDir').title = state.settings.save_dir || '';
  document.querySelectorAll('#upScale button').forEach((b) => b.classList.toggle('sel', +b.dataset.v === up.scale));
  document.querySelectorAll('#upKind button').forEach((b) => b.classList.toggle('sel', b.dataset.v === up.kind));
  try {
    const miss = await invoke('up_missing', { kind: up.kind });
    $('upNote').textContent = (miss > 0 ? `ครั้งแรกต้องโหลดโมเดลขยายรูป ~${Math.max(1, Math.round(miss / 1048576))} MB (ครั้งเดียว) · ` : '')
      + 'รูปถ่าย: คน วิว สินค้า · การ์ตูน: อนิเมะ ภาพวาด โลโก้ · รูปพื้นใสยังใสเหมือนเดิม · ใช้การ์ดจอช่วยอัตโนมัติ · ทำงานในเครื่องนี้ทั้งหมด';
  } catch { $('upNote').textContent = ''; }
}
document.querySelectorAll('#upScale button').forEach((b) => (b.onclick = () => { up.scale = +b.dataset.v; localStorage.setItem('upScale', up.scale); upRefresh(); }));
document.querySelectorAll('#upKind button').forEach((b) => (b.onclick = () => { up.kind = b.dataset.v; localStorage.setItem('upKind', up.kind); upRefresh(); }));

// title: the name to save under (a cut-out sent from ตัดพื้นหลัง keeps its picture's name)
async function upAdd(paths, title) {
  paths = paths.filter((p) => IMAGE_EXT.test(p));
  if (!paths.length) return;
  const miss = await invoke('up_missing', { kind: up.kind }).catch(() => 0);
  if (miss > 0) {
    const yes = await askModal({
      title: 'ต้องโหลดโมเดลขยายรูปก่อน', icon: '⬇', ok: 'โหลดและเริ่ม',
      text: 'ใช้ขยายรูปครั้งแรก ต้องโหลดโมเดล AI ก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
      detail: `ประมาณ ${Math.max(1, Math.round(miss / 1048576))} MB`,
      facts: [['รูปที่เลือก', `${paths.length} รูป`], ['ขยาย', `${up.scale}× · ${UP_KIND[up.kind]}`]],
    });
    if (!yes) return;
  }
  for (const p of paths) {
    const id = await invoke('up_start', { path: p, scale: up.scale, kind: up.kind });
    const j = addUpJob(id);
    j.path = p; j.scale = up.scale; j.kind = up.kind;
    j.title = title && paths.length === 1 ? title : fileName(p);
    j.el.querySelector('.bg-before').src = fileSrc(p);
    j.el.querySelector('.bg-name').textContent = j.title;
    j.el.querySelector('.bg-name').title = p;
    setUpState(j, j.last || { state: 'queued' });
  }
  upRefresh();
}

function addUpJob(id) {
  let j = state.upJobs.get(id);
  if (j) return j;
  const el = $('upTpl').content.firstElementChild.cloneNode(true);
  j = { id, el, up: true, state: 'queued' };
  el.querySelector('.act-save').onclick = () => upSave([j]);
  el.querySelector('.act-view').onclick = () => openUpView(j);
  el.querySelector('.act-ip').onclick = () => { if (j.out) { showPage('ip'); ipOpenPic(j.out, `${j.title || 'รูป'} (ขยาย ${j.scale || 4}x)`); } };
  el.querySelector('.act-open').onclick = () => invoke('open_in_explorer', { path: j.saved });
  el.querySelector('.act-remove').onclick = () => removeUpJob(j);
  const view = el.querySelector('.bg-view');
  const seek = (e) => {
    const r = view.getBoundingClientRect();
    view.style.setProperty('--x', Math.min(100, Math.max(0, ((e.clientX - r.left) / r.width) * 100)) + '%');
  };
  view.addEventListener('pointerdown', (e) => {
    if (j.state !== 'done') return;
    view.setPointerCapture(e.pointerId);
    seek(e);
    view.onpointermove = seek;
  });
  const stop = () => (view.onpointermove = null);
  view.addEventListener('pointerup', stop);
  view.addEventListener('pointercancel', stop);
  view.addEventListener('dblclick', () => j.state === 'done' && openUpView(j));
  state.upJobs.set(id, j);
  $('upList').prepend(el);
  upEmpty();
  return j;
}

function upEmpty() {
  const e = $('upList').querySelector('.empty');
  if (e) e.classList.toggle('hidden', state.upJobs.size > 0);
  const ready = [...state.upJobs.values()].filter((j) => j.state === 'done');
  $('upSaveAll').classList.toggle('hidden', ready.length < 2);
  $('upSaveAll').textContent = `⬇ ดาวน์โหลดทั้งหมด (${ready.length})`;
}

function setUpState(j, ev) {
  if (j.state === 'cancelled') return;
  j.state = ev.state;
  j.last = ev;
  const el = j.el;
  el.className = 'bg-card up-card ' + ev.state + (j.saved ? ' saved' : '');
  const status = el.querySelector('.bg-status'), meta = el.querySelector('.bg-meta');
  el.querySelector('.fill').style.width = (ev.pct != null ? ev.pct : 0) + '%';
  el.querySelector('.act-save').disabled = ev.state !== 'done';
  el.querySelector('.act-view').disabled = ev.state !== 'done';
  el.querySelector('.act-ip').disabled = ev.state !== 'done';
  el.querySelector('.act-remove').title = ['queued', 'pack', 'working'].includes(ev.state) ? 'ยกเลิก' : 'ลบออกจากรายการ';
  const tag = j.scale ? `${j.scale}× ${UP_KIND[j.kind] || ''}` : '';
  if (ev.size) j.size = ev.size;
  const dims = j.size ? `${j.size[0]}×${j.size[1]} → ${j.size[2]}×${j.size[3]}` : '';
  switch (ev.state) {
    case 'queued': status.textContent = 'รอคิว…'; meta.textContent = ['รอคิว', tag].filter(Boolean).join(' · '); break;
    case 'pack': status.textContent = `กำลังโหลดโมเดลขยายรูป (ครั้งแรก) ${Math.floor(ev.pct || 0)}%`; meta.textContent = 'กำลังโหลดโมเดล'; break;
    case 'working': status.textContent = `กำลังขยายรูป ${tag}… ${Math.floor(ev.pct || 0)}%`; meta.textContent = [dims, tag].filter(Boolean).join(' · '); break;
    case 'done':
      j.out = ev.out;
      el.querySelector('.bg-after').src = fileSrc(ev.out);
      el.querySelector('.bg-view').style.setProperty('--x', '50%');
      meta.textContent = [dims, bgDevice(ev.device), 'ลากเส้นเทียบ · 🔎 ดูขนาดจริง'].filter(Boolean).join(' · ');
      upRefresh();
      break;
    case 'error': status.textContent = ev.error || 'ขยายรูปไม่สำเร็จ'; meta.textContent = 'ไม่สำเร็จ'; break;
  }
  upEmpty();
}

listen('up-job', (e) => {
  const ev = e.payload;
  setUpState(addUpJob(ev.id), ev);
  pushPresence();
});

function removeUpJob(j, keepEmpty) {
  if (['queued', 'pack', 'working'].includes(j.state)) invoke('up_cancel', { id: j.id });
  j.state = 'cancelled';
  if (j.out) invoke('up_discard', { file: j.out });
  j.el.remove();
  state.upJobs.delete(j.id);
  if (!keepEmpty) upEmpty();
  pushPresence();
}

async function upSave(jobs) {
  jobs = jobs.filter((j) => j.state === 'done');
  if (!jobs.length) return;
  const btns = jobs.map((j) => j.el.querySelector('.act-save'));
  btns.forEach((b) => { b.disabled = true; b.textContent = 'กำลังบันทึก…'; });
  try {
    const saved = await invoke('up_export', { items: jobs.map((j) => ({ path: j.out, name: j.title || 'รูป', scale: j.scale || 4 })), dir: state.settings.save_dir });
    jobs.forEach((j, i) => {
      j.saved = saved[i];
      j.el.classList.add('saved');
      j.el.querySelector('.act-open').classList.remove('hidden');
      j.el.querySelector('.bg-meta').textContent = '✓ บันทึกแล้ว · ' + saved[i].split(/[\\/]/).pop();
      j.el.querySelector('.bg-meta').title = saved[i];
    });
    if (jobs.length > 1) showModal('ดาวน์โหลดเสร็จแล้ว', `บันทึก ${jobs.length} รูปแล้ว`, state.settings.save_dir);
  } catch (e) {
    showModal('ดาวน์โหลดไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(e), true);
  } finally {
    btns.forEach((b) => { b.disabled = false; b.textContent = '⬇ PNG'; });
  }
}

$('upPick').onclick = async () => upAdd((await invoke('pick_images')) || []);
$('upPickDir').onclick = async () => { await pickDir(); upRefresh(); };
$('upSaveAll').onclick = () => upSave([...state.upJobs.values()]);
$('upClear').onclick = () => { for (const j of [...state.upJobs.values()]) removeUpJob(j, true); upEmpty(); };

// full size: the AI result at 100%, or the original simply stretched to the same size
const upv = { job: null, side: 'after' };
function upViewShow(side) {
  const j = upv.job, img = $('upViewImg'), box = $('upViewBox');
  const cx = (box.scrollLeft + box.clientWidth / 2) / (img.width || 1), cy = (box.scrollTop + box.clientHeight / 2) / (img.height || 1);
  upv.side = side;
  img.src = fileSrc(side === 'after' ? j.out : j.path);
  img.style.width = j.size[2] + 'px';
  img.style.height = j.size[3] + 'px';
  document.querySelectorAll('#upViewSide button').forEach((b) => b.classList.toggle('sel', b.dataset.v === side));
  if (img.width) { box.scrollLeft = cx * j.size[2] - box.clientWidth / 2; box.scrollTop = cy * j.size[3] - box.clientHeight / 2; }
}
function openUpView(j) {
  if (j.state !== 'done' || !j.size) return;
  upv.job = j;
  $('upViewSize').textContent = `${j.size[2]}×${j.size[3]} px (${j.scale}×)`;
  $('upViewDlg').classList.remove('hidden');
  const img = $('upViewImg');
  img.width = 0;
  upViewShow('after');
  const box = $('upViewBox');
  requestAnimationFrame(() => { box.scrollLeft = (j.size[2] - box.clientWidth) / 2; box.scrollTop = (j.size[3] - box.clientHeight) / 3; });
}
const closeUpView = () => $('upViewDlg').classList.add('hidden');
document.querySelectorAll('#upViewSide button').forEach((b) => (b.onclick = () => upViewShow(b.dataset.v)));
$('upViewClose').onclick = closeUpView;
$('upViewDlg').addEventListener('click', (e) => { if (e.target === $('upViewDlg')) closeUpView(); });
document.addEventListener('keydown', (e) => {
  if ($('upViewDlg').classList.contains('hidden')) return;
  if (e.key === 'Escape') closeUpView();
  if (e.code === 'Space') { e.preventDefault(); e.stopImmediatePropagation(); upViewShow(upv.side === 'after' ? 'before' : 'after'); }
}, true);
{
  const box = $('upViewBox');
  let last = null;
  box.addEventListener('pointerdown', (e) => { box.setPointerCapture(e.pointerId); last = [e.clientX, e.clientY]; });
  box.addEventListener('pointermove', (e) => {
    if (!last) return;
    box.scrollLeft -= e.clientX - last[0]; box.scrollTop -= e.clientY - last[1];
    last = [e.clientX, e.clientY];
  });
  const end = () => (last = null);
  box.addEventListener('pointerup', end);
  box.addEventListener('pointercancel', end);
}

// ---------- ลบสิ่งของ: paint over what should go, LaMa fills it in ----------
const IP_MODEL_BYTES = 208056461;
const ip = {
  orig: null, cur: null, name: '', w: 0, h: 0,
  strokes: [], hist: [], redo: [], outs: [], passes: 0,
  tool: 'brush', size: +(localStorage.getItem('ipSize') || 40), fmt: localStorage.getItem('ipFmt') || 'png',
  zoom: 1, busy: false, saved: null, space: false, pan: null, drawing: null,
};
const ipCtx = $('ipMask').getContext('2d');

async function ipRefresh() {
  document.querySelectorAll('#ipTool button').forEach((b) => b.classList.toggle('sel', b.dataset.v === ip.tool));
  document.querySelectorAll('#ipFmt button').forEach((b) => b.classList.toggle('sel', b.dataset.v === ip.fmt));
  $('ipSize').value = ip.size;
  $('ipSizeV').textContent = ip.size + ' px';
  $('ipUndo').disabled = !ip.hist.length;
  $('ipRedo').disabled = !ip.redo.length;
  $('ipClearMask').disabled = !ip.strokes.length;
  $('ipGo').disabled = ip.busy || !ip.strokes.some((s) => s.mode === 'brush');
  try {
    const miss = await invoke('ip_missing');
    $('ipNote').textContent = (miss > 0 ? `ครั้งแรกต้องโหลดโมเดล AI ~${Math.round(miss / 1048576)} MB (ครั้งเดียว) · ` : '')
      + 'ลบคน ลายน้ำ ตัวหนังสือ วันที่บนรูป หรือสิ่งของที่เกะกะ · ส่วนที่ไม่ได้ระบายไม่ถูกแตะ คมเท่าเดิม · ทำงานในเครื่องนี้ทั้งหมด';
  } catch { $('ipNote').textContent = ''; }
}

// title: the name to save under (pictures sent from other pages keep their picture's name)
async function ipOpenPic(path, title) {
  if (!path || !IMAGE_EXT.test(path)) return;
  if (ip.busy) return;
  if (ip.cur && ip.passes && !ip.saved) {
    const yes = await askModal({ title: 'เปิดรูปใหม่?', icon: '🧽', ok: 'เปิดรูปใหม่', text: 'รูปที่ลบไว้ยังไม่ได้บันทึก ถ้าเปิดรูปใหม่ งานเดิมจะหายไป' });
    if (!yes) return;
  }
  ip.outs.forEach((f) => invoke('ip_discard', { file: f }));
  await invoke('ip_open', { path }).catch(() => {});
  Object.assign(ip, { orig: path, cur: path, name: title || fileName(path), strokes: [], hist: [], redo: [], outs: [], passes: 0, saved: null });
  const img = $('ipImg');
  await new Promise((res, rej) => { img.onload = res; img.onerror = () => rej(new Error('เปิดรูปไม่ได้')); img.src = fileSrc(path); }).catch((e) => {
    showModal('เปิดรูปไม่ได้', 'ลองเลือกรูปอื่น', String(e.message || e), true);
    throw e;
  });
  ip.w = img.naturalWidth; ip.h = img.naturalHeight;
  $('ipMask').width = ip.w; $('ipMask').height = ip.h;
  $('ipStart').classList.add('hidden');
  $('ipEditor').classList.remove('hidden');
  $('ipName').textContent = ip.name;
  $('ipName').title = path;
  $('ipOpen').classList.add('hidden');
  ipMeta();
  ipFit();
  ipRedraw();
  ipRefresh();
}

function ipMeta(extra) {
  $('ipMeta').textContent = [`${ip.w}×${ip.h}`, ip.passes ? `ลบแล้ว ${ip.passes} รอบ` : 'ระบายสีแดงทับสิ่งที่จะลบ แล้วกด ✨ ลบเลย', extra].filter(Boolean).join(' · ');
}

function ipSetZoom(z, cx, cy) {
  const view = $('ipView'), stage = $('ipStage');
  const fit = Math.min((view.clientWidth - 24) / ip.w, (view.clientHeight - 24) / ip.h);
  z = Math.min(8, Math.max(Math.min(fit, 0.05), z));
  const r = stage.getBoundingClientRect();
  const vr = view.getBoundingClientRect();
  cx = cx == null ? vr.left + vr.width / 2 : cx;
  cy = cy == null ? vr.top + vr.height / 2 : cy;
  const ix = (cx - r.left) / ip.zoom, iy = (cy - r.top) / ip.zoom;
  ip.zoom = z;
  stage.style.width = ip.w * z + 'px';
  stage.style.height = ip.h * z + 'px';
  const r2 = stage.getBoundingClientRect();
  view.scrollLeft += r2.left + ix * z - cx;
  view.scrollTop += r2.top + iy * z - cy;
}
function ipFit() {
  const view = $('ipView');
  ip.zoom = 1;
  ipSetZoom(Math.min((view.clientWidth - 24) / ip.w, (view.clientHeight - 24) / ip.h, 4));
}

function ipDrawStroke(s, from) {
  const c = ipCtx;
  c.save();
  c.globalCompositeOperation = s.mode === 'eraser' ? 'destination-out' : 'source-over';
  c.strokeStyle = c.fillStyle = '#ff3b30';
  c.lineWidth = s.r * 2;
  c.lineCap = c.lineJoin = 'round';
  const p = s.pts;
  if (p.length === 1) {
    c.beginPath(); c.arc(p[0][0], p[0][1], s.r, 0, Math.PI * 2); c.fill();
  } else {
    c.beginPath();
    const i0 = Math.max(0, (from || 0) - 1);
    c.moveTo(p[i0][0], p[i0][1]);
    for (let i = i0 + 1; i < p.length; i++) c.lineTo(p[i][0], p[i][1]);
    c.stroke();
  }
  c.restore();
}
function ipRedraw() {
  ipCtx.clearRect(0, 0, ip.w, ip.h);
  ip.strokes.forEach((s) => ipDrawStroke(s));
}

const ipSnap = () => ({ img: ip.cur, strokes: ip.strokes.slice(), passes: ip.passes });
function ipRestore(s) {
  ip.strokes = s.strokes.slice();
  ip.passes = s.passes;
  if (s.img !== ip.cur) { ip.cur = s.img; $('ipImg').src = fileSrc(s.img); ip.saved = null; $('ipOpen').classList.add('hidden'); }
  ipRedraw();
  ipMeta();
  ipRefresh();
}
function ipUndo() { if (ip.busy || !ip.hist.length) return; ip.redo.push(ipSnap()); ipRestore(ip.hist.pop()); }
function ipRedoStep() { if (ip.busy || !ip.redo.length) return; ip.hist.push(ipSnap()); ipRestore(ip.redo.pop()); }
function ipPush() { ip.hist.push(ipSnap()); if (ip.hist.length > 60) ip.hist.shift(); ip.redo = []; }

{
  const view = $('ipView'), stage = $('ipStage');
  const at = (e) => { const r = stage.getBoundingClientRect(); return [(e.clientX - r.left) / ip.zoom, (e.clientY - r.top) / ip.zoom]; };
  const cursor = (e) => {
    const c = $('ipCursor'), wr = view.parentElement.getBoundingClientRect();
    c.style.left = e.clientX - wr.left + 'px';
    c.style.top = e.clientY - wr.top + 'px';
    c.style.width = c.style.height = ip.size + 'px';
    c.style.borderColor = ip.tool === 'eraser' ? '#7cc4ff' : '#fff';
  };
  view.addEventListener('contextmenu', (e) => e.preventDefault());
  view.addEventListener('pointerdown', (e) => {
    if (ip.busy || !ip.cur) return;
    view.setPointerCapture(e.pointerId);
    if (ip.space || e.button === 1 || e.button === 2) {
      ip.pan = [e.clientX, e.clientY];
      view.classList.add('panning');
      return;
    }
    if (e.button !== 0) return;
    ipPush();
    const s = { mode: ip.tool, r: ip.size / ip.zoom / 2, pts: [at(e)] };
    ip.strokes.push(s);
    ip.drawing = s;
    ipDrawStroke(s);
  });
  view.addEventListener('pointermove', (e) => {
    cursor(e);
    if (ip.pan) {
      view.scrollLeft -= e.clientX - ip.pan[0];
      view.scrollTop -= e.clientY - ip.pan[1];
      ip.pan = [e.clientX, e.clientY];
      return;
    }
    if (!ip.drawing) return;
    const s = ip.drawing, p = at(e), q = s.pts[s.pts.length - 1];
    if (Math.hypot(p[0] - q[0], p[1] - q[1]) < s.r * 0.15) return;
    s.pts.push(p);
    ipDrawStroke(s, s.pts.length - 1);
  });
  const end = () => {
    if (ip.drawing) { ip.drawing = null; ipRefresh(); }
    if (ip.pan) { ip.pan = null; view.classList.remove('panning'); }
  };
  view.addEventListener('pointerup', end);
  view.addEventListener('pointercancel', end);
  view.addEventListener('pointerenter', () => !ip.busy && $('ipCursor').classList.remove('hidden'));
  view.addEventListener('pointerleave', () => $('ipCursor').classList.add('hidden'));
  view.addEventListener('wheel', (e) => {
    if (!ip.cur) return;
    e.preventDefault();
    ipSetZoom(ip.zoom * (e.deltaY < 0 ? 1.2 : 1 / 1.2), e.clientX, e.clientY);
  }, { passive: false });
  addEventListener('resize', () => { if (ip.cur && !$('pageIp').classList.contains('hidden')) ipSetZoom(ip.zoom); });
}

document.addEventListener('keydown', (e) => {
  if ($('pageIp').classList.contains('hidden') || !ip.cur || !$('modal').classList.contains('hidden')) return;
  if (/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName) && document.activeElement.type !== 'range') return;
  const k = e.key.toLowerCase();
  if ((e.ctrlKey || e.metaKey) && k === 'z' && !e.shiftKey) { e.preventDefault(); ipUndo(); }
  else if ((e.ctrlKey || e.metaKey) && (k === 'y' || (k === 'z' && e.shiftKey))) { e.preventDefault(); ipRedoStep(); }
  else if (e.ctrlKey || e.metaKey || e.altKey) return;
  else if (e.code === 'Space') { e.preventDefault(); if (!ip.space) { ip.space = true; $('ipView').classList.add('pan'); } }
  else if (k === 'b') ipTool('brush');
  else if (k === 'e') ipTool('eraser');
  else if (e.key === '[') ipSize(ip.size - Math.max(2, Math.round(ip.size * 0.15)));
  else if (e.key === ']') ipSize(ip.size + Math.max(2, Math.round(ip.size * 0.15)));
  else if (e.key === 'Enter') { e.preventDefault(); ipGo(); }
});
document.addEventListener('keyup', (e) => { if (e.code === 'Space') { ip.space = false; $('ipView').classList.remove('pan'); } });

function ipTool(t) { ip.tool = t; ipRefresh(); }
function ipSize(v) { ip.size = Math.min(300, Math.max(4, Math.round(v))); localStorage.setItem('ipSize', ip.size); ipRefresh(); }
document.querySelectorAll('#ipTool button').forEach((b) => (b.onclick = () => ipTool(b.dataset.v)));
document.querySelectorAll('#ipFmt button').forEach((b) => (b.onclick = () => { ip.fmt = b.dataset.v; localStorage.setItem('ipFmt', ip.fmt); ipRefresh(); }));
$('ipSize').oninput = (e) => ipSize(+e.target.value);
$('ipUndo').onclick = ipUndo;
$('ipRedo').onclick = ipRedoStep;
$('ipClearMask').onclick = () => { if (!ip.strokes.length || ip.busy) return; ipPush(); ip.strokes = []; ipRedraw(); ipRefresh(); };
$('ipFit').onclick = ipFit;
$('ipPick').onclick = async () => { const p = ((await invoke('pick_images')) || [])[0]; if (p) ipOpenPic(p); };
$('ipOther').onclick = $('ipPick').onclick;
{
  const show = (on) => {
    if (!ip.cur || ip.busy) return;
    $('ipView').classList.toggle('orig', on);
    $('ipImg').src = fileSrc(on ? ip.orig : ip.cur);
  };
  const b = $('ipOrig');
  b.addEventListener('pointerdown', () => show(true));
  ['pointerup', 'pointerleave', 'pointercancel'].forEach((ev) => b.addEventListener(ev, () => $('ipView').classList.contains('orig') && show(false)));
}

// the painted part as a black-and-white PNG (white = remove), picture-sized
async function ipMaskPng() {
  const c = new OffscreenCanvas(ip.w, ip.h), x = c.getContext('2d');
  x.drawImage($('ipMask'), 0, 0);
  x.globalCompositeOperation = 'source-in';
  x.fillStyle = '#fff';
  x.fillRect(0, 0, ip.w, ip.h);
  x.globalCompositeOperation = 'destination-over';
  x.fillStyle = '#000';
  x.fillRect(0, 0, ip.w, ip.h);
  return new Uint8Array(await (await c.convertToBlob({ type: 'image/png' })).arrayBuffer());
}

function ipBusy(on, text, pct) {
  ip.busy = on;
  $('ipBusy').classList.toggle('hidden', !on);
  if (text) $('ipBusyText').textContent = text;
  $('ipBusyFill').parentElement.classList.toggle('hidden', pct == null);
  $('ipBusyFill').style.width = (pct || 0) + '%';
  state.ipJob = on ? { ip: true, state: 'working', title: ip.name } : null;
  pushPresence();
  ipRefresh();
}
listen('ip-pack', (e) => { if (ip.busy) ipBusy(true, `กำลังโหลดโมเดล AI (ครั้งแรก) ${Math.floor(e.payload)}%`, e.payload); });

async function ipGo() {
  if (ip.busy || !ip.cur || !ip.strokes.some((s) => s.mode === 'brush')) return;
  const miss = await invoke('ip_missing').catch(() => 0);
  if (miss > 0) {
    const yes = await askModal({
      title: 'ต้องโหลดโมเดลลบสิ่งของก่อน', icon: '⬇', ok: 'โหลดและเริ่ม',
      text: 'ใช้ลบสิ่งของครั้งแรก ต้องโหลดโมเดล AI ก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
      detail: `ประมาณ ${Math.round(miss / 1048576)} MB`,
    });
    if (!yes) return;
  }
  ipBusy(true, 'กำลังลบและเติมให้เนียน…');
  const t0 = performance.now();
  try {
    const bytes = await ipMaskPng();
    const res = await invoke('ip_erase', bytes, { headers: { 'x-src': encodeURIComponent(ip.cur) } });
    await new Promise((ok) => { const i = $('ipImg'); i.onload = ok; i.onerror = ok; i.src = fileSrc(res.out); });
    ipPush();
    ip.cur = res.out;
    ip.outs.push(res.out);
    ip.strokes = [];
    ip.passes += 1;
    ip.saved = null;
    $('ipOpen').classList.add('hidden');
    ipRedraw();
    ipMeta([bgDevice(res.device), ((performance.now() - t0) / 1000).toFixed(1) + ' วิ'].filter(Boolean).join(' '));
  } catch (e) {
    showModal('ลบไม่สำเร็จ', 'ลองระบายใหม่อีกครั้ง', String(e), true);
  } finally {
    ipBusy(false);
  }
}
$('ipGo').onclick = ipGo;

$('ipSave').onclick = async () => {
  if (!ip.cur || ip.busy) return;
  const b = $('ipSave');
  b.disabled = true; b.textContent = 'กำลังบันทึก…';
  try {
    const saved = await invoke('ip_save', { path: ip.cur, dir: state.settings.save_dir, name: ip.name || 'รูป', ext: ip.fmt });
    ip.saved = saved;
    $('ipOpen').classList.remove('hidden');
    $('ipMeta').textContent = '✓ บันทึกแล้ว · ' + saved.split(/[\\/]/).pop();
    $('ipMeta').title = saved;
  } catch (e) {
    showModal('บันทึกไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(e), true);
  } finally {
    b.disabled = false; b.textContent = '⬇ บันทึกรูป';
  }
};
$('ipOpen').onclick = () => ip.saved && invoke('open_in_explorer', { path: ip.saved });

// ---------- แต่งพื้นหลัง: new background + crop, drawn on a canvas (what you see is what is saved) ----------
const ED_COLORS = ['#ffffff', '#f1f1f1', '#111111', '#3b6fd8', '#1e88e5', '#d32f2f', '#ffb3c7', '#b8e994', '#ffe08a'];
const ED_GRADS = [['#ff9a8b', '#ff6a88'], ['#ffecd2', '#fcb69f'], ['#a18cd1', '#fbc2eb'], ['#84fab0', '#8fd3f4'], ['#a6c1ee', '#fbc2eb'], ['#30cfd0', '#330867'], ['#2b5876', '#4e4376'], ['#f6d365', '#fda085']];
// id: ID photos at 300 dpi
const ED_SIZES = [
  { k: 'orig', label: 'เท่าเดิม', sub: 'ขนาดรูปต้นฉบับ' },
  { k: '1:1', label: 'สี่เหลี่ยม 1:1', sub: 'โปรไฟล์ · โพสต์', r: 1 },
  { k: '4:5', label: 'แนวตั้ง 4:5', sub: 'โพสต์ IG / FB', r: 4 / 5 },
  { k: '9:16', label: 'สตอรี่ 9:16', sub: 'TikTok · Reels', r: 9 / 16 },
  { k: '16:9', label: 'แนวนอน 16:9', sub: 'หน้าปกคลิป', r: 16 / 9 },
  { k: 'id1', label: 'ติดบัตร 1 นิ้ว', sub: '2.5×3 ซม. · 300 dpi', r: 2.5 / 3, px: [295, 354] },
  { k: 'id15', label: 'ติดบัตร 1.5 นิ้ว', sub: '3×4 ซม. · 300 dpi', r: 3 / 4, px: [354, 472] },
];
const ed = {
  job: null, src: null, cut: null, bgImg: null, W: 0, H: 0, box: null,
  kind: localStorage.getItem('edKind') || 'color', color: localStorage.getItem('edColor') || '#ffffff',
  grad: JSON.parse(localStorage.getItem('edGrad') || 'null') || ED_GRADS[0], blur: 40,
  size: 'orig', zoom: 100, base: 0, cx: 0, cy: 0, fmt: localStorage.getItem('edFmt') || 'png',
};

async function loadBitmap(path) {
  const buf = await invoke('bg_read', { path });
  return createImageBitmap(new Blob([buf]));
}

// the subject's box (alpha > 50%), in picture pixels
function subjectBox(img) {
  const k = Math.min(1, 512 / Math.max(img.width, img.height));
  const w = Math.max(1, Math.round(img.width * k)), h = Math.max(1, Math.round(img.height * k));
  const c = new OffscreenCanvas(w, h), g = c.getContext('2d');
  g.drawImage(img, 0, 0, w, h);
  const a = g.getImageData(0, 0, w, h).data;
  let x0 = w, y0 = h, x1 = -1, y1 = -1;
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
    if (a[(y * w + x) * 4 + 3] > 128) { if (x < x0) x0 = x; if (x > x1) x1 = x; if (y < y0) y0 = y; if (y > y1) y1 = y; }
  }
  if (x1 < 0) return { x: 0, y: 0, w: img.width, h: img.height };
  return { x: x0 / k, y: y0 / k, w: (x1 - x0 + 1) / k, h: (y1 - y0 + 1) / k };
}

const edSize = () => ED_SIZES.find((s) => s.k === ed.size) || ED_SIZES[0];
const edRatio = () => edSize().r || ed.W / ed.H;
const edFw = () => ed.base * 100 / ed.zoom;

// where the frame starts for this size: the whole picture, the subject, or head and shoulders
function edFrame() {
  const s = edSize(), b = ed.box;
  ed.zoom = 100;
  if (!s.r) { ed.base = ed.W; ed.cx = ed.W / 2; ed.cy = ed.H / 2; return; }
  if (s.px) {
    ed.base = b.w * 1.3;
    const fh = ed.base / s.r;
    ed.cx = b.x + b.w / 2;
    ed.cy = b.y - fh * 0.1 + fh / 2;
    edKeepCutEdges();
    return;
  }
  ed.base = Math.max(b.w * 1.15, b.h * 1.12 * s.r);
  ed.cx = b.x + b.w / 2; ed.cy = b.y + b.h / 2;
  edKeepCutEdges();
}

// a subject that runs off the picture (legs, arms) keeps running off the frame, not ending in mid-air
function edKeepCutEdges() {
  const b = ed.box, fw = ed.base, fh = fw / edRatio(), m = 0.01 * Math.max(ed.W, ed.H);
  const L = b.x <= m, R = b.x + b.w >= ed.W - m, B = b.y + b.h >= ed.H - m;
  if (B && ed.cy + fh / 2 > ed.H) ed.cy = ed.H - fh / 2;
  if (L && !R && ed.cx - fw / 2 < 0) ed.cx = fw / 2;
  if (R && !L && ed.cx + fw / 2 > ed.W) ed.cx = ed.W - fw / 2;
}

function edOutSize() {
  const s = edSize();
  if (s.px) return s.px;
  let w = edFw(), h = w / edRatio();
  const k = Math.min(1, 6000 / Math.max(w, h));
  return [Math.max(1, Math.round(w * k)), Math.max(1, Math.round(h * k))];
}

function edDraw(g, w, h, forSave) {
  const fw = edFw(), s = w / fw, ox = w / 2 - ed.cx * s, oy = h / 2 - ed.cy * s;
  g.save();
  g.clearRect(0, 0, w, h);
  if (forSave && ed.fmt === 'jpg' && ed.kind === 'none') { g.fillStyle = '#ffffff'; g.fillRect(0, 0, w, h); }
  if (ed.kind === 'color') { g.fillStyle = ed.color; g.fillRect(0, 0, w, h); }
  else if (ed.kind === 'grad') {
    const gr = g.createLinearGradient(0, 0, w * 0.35, h);
    gr.addColorStop(0, ed.grad[0]); gr.addColorStop(1, ed.grad[1]);
    g.fillStyle = gr; g.fillRect(0, 0, w, h);
  } else if (ed.kind === 'image' && ed.bgImg) {
    const k = Math.max(w / ed.bgImg.width, h / ed.bgImg.height);
    g.drawImage(ed.bgImg, (w - ed.bgImg.width * k) / 2, (h - ed.bgImg.height * k) / 2, ed.bgImg.width * k, ed.bgImg.height * k);
  } else if (ed.kind === 'blur') {
    const px = (ed.blur / 100) * 0.035 * Math.max(ed.W, ed.H); // in picture pixels
    // lined up with the subject where it can be, but always covering the whole frame (no empty edges)
    const pad = 3 * px * s, k = Math.max(s, (w + 2 * pad) / ed.W, (h + 2 * pad) / ed.H);
    const ww = ed.W * k, hh = ed.H * k;
    const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
    const bx = clamp(ox + (ed.W * s - ww) / 2, w + pad - ww, -pad), by = clamp(oy + (ed.H * s - hh) / 2, h + pad - hh, -pad);
    g.fillStyle = '#000'; g.fillRect(0, 0, w, h);
    g.filter = `blur(${px * s}px)`;
    g.drawImage(ed.src, bx, by, ww, hh);
    g.filter = 'none';
  }
  g.imageSmoothingQuality = 'high';
  g.drawImage(ed.cut, ox, oy, ed.W * s, ed.H * s);
  g.restore();
}

function edRender() {
  const stage = $('edStage'), cv = $('edCanvas');
  const r = edRatio();
  const maxW = stage.clientWidth - 24, maxH = stage.clientHeight - 40;
  let w = maxW, h = w / r;
  if (h > maxH) { h = maxH; w = h * r; }
  const dpr = window.devicePixelRatio || 1;
  cv.style.width = Math.round(w) + 'px'; cv.style.height = Math.round(h) + 'px';
  cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
  edDraw(cv.getContext('2d'), cv.width, cv.height, false);
  const [ow, oh] = edOutSize();
  $('edOut').textContent = `ได้รูป ${ow}×${oh} px · ${ed.fmt.toUpperCase()}${ed.fmt === 'jpg' && ed.kind === 'none' ? ' (JPG ไม่มีพื้นใส ใช้พื้นขาวแทน)' : ''}`;
  $('edZoomV').textContent = ed.zoom + '%';
  $('edZoom').value = ed.zoom;
}

function edUI() {
  document.querySelectorAll('#edKind button').forEach((b) => b.classList.toggle('sel', b.dataset.k === ed.kind));
  document.querySelectorAll('#edFmt button').forEach((b) => b.classList.toggle('sel', b.dataset.f === ed.fmt));
  const box = $('edOpts');
  box.replaceChildren();
  const sw = (bg, sel, on) => { const b = Object.assign(document.createElement('button'), { className: 'ed-sw' + (sel ? ' sel' : '') }); b.style.background = bg; b.onclick = on; box.appendChild(b); };
  if (ed.kind === 'color') {
    ED_COLORS.forEach((c) => sw(c, c === ed.color, () => edSet({ color: c })));
    const pick = Object.assign(document.createElement('input'), { type: 'color', value: ed.color, title: 'เลือกสีเอง' });
    pick.oninput = () => edSet({ color: pick.value }, true);
    box.appendChild(pick);
    box.appendChild(Object.assign(document.createElement('span'), { className: 'ed-note', textContent: 'รูปติดบัตรนิยมพื้นขาวหรือฟ้า' }));
  } else if (ed.kind === 'grad') {
    ED_GRADS.forEach((gc) => sw(`linear-gradient(160deg, ${gc[0]}, ${gc[1]})`, gc.join() === ed.grad.join(), () => edSet({ grad: gc })));
  } else if (ed.kind === 'image') {
    const b = Object.assign(document.createElement('button'), { className: 'ghost small', textContent: ed.bgImg ? 'เปลี่ยนรูปพื้นหลัง…' : 'เลือกรูปพื้นหลัง…' });
    b.onclick = edPickBg;
    box.appendChild(b);
    if (!ed.bgImg) box.appendChild(Object.assign(document.createElement('span'), { className: 'ed-note', textContent: 'รูปจะขยายให้เต็มกรอบอัตโนมัติ' }));
  } else if (ed.kind === 'blur') {
    const r = Object.assign(document.createElement('input'), { type: 'range', min: 5, max: 100, value: ed.blur });
    r.oninput = () => { ed.blur = +r.value; edRender(); };
    box.append(Object.assign(document.createElement('span'), { className: 'ed-note', textContent: 'ความเบลอของพื้นหลังเดิม' }), r);
  }
  const sizes = $('edSizes');
  sizes.replaceChildren();
  for (const s of ED_SIZES) {
    const b = document.createElement('button');
    b.className = 'ed-size' + (s.k === ed.size ? ' sel' : '');
    b.append(s.label, Object.assign(document.createElement('small'), { textContent: s.sub }));
    b.onclick = () => { ed.size = s.k; edFrame(); edUI(); };
    sizes.appendChild(b);
  }
  edRender();
}

function edSet(o, keepUI) {
  Object.assign(ed, o);
  if (o.color) localStorage.setItem('edColor', ed.color);
  if (o.grad) localStorage.setItem('edGrad', JSON.stringify(ed.grad));
  keepUI ? edRender() : edUI();
}

async function edPickBg() {
  const p = ((await invoke('pick_images')) || [])[0];
  if (!p) return;
  try { ed.bgImg = await loadBitmap(p); edUI(); }
  catch (e) { showModal('เปิดรูปไม่ได้', 'ลองรูปอื่น', String(e), true); }
}

async function openEditor(j) {
  if (j.state !== 'done') return;
  const btn = j.el.querySelector('.act-edit');
  btn.disabled = true;
  try {
    const [src, cut] = await Promise.all([loadBitmap(j.path), loadBitmap(j.out)]);
    Object.assign(ed, { job: j, src, cut, W: cut.width, H: cut.height, box: subjectBox(cut) });
  } catch (e) {
    showModal('เปิดตัวแต่งพื้นหลังไม่ได้', 'ลองใหม่อีกครั้ง', String(e), true);
    return;
  } finally { btn.disabled = false; }
  if (ed.kind === 'image' && !ed.bgImg) ed.kind = 'color';
  $('edName').textContent = j.title || '';
  $('edDlg').classList.remove('hidden');
  edFrame();
  edUI();
}
const closeEditor = () => { $('edDlg').classList.add('hidden'); };

document.querySelectorAll('#edKind button').forEach((b) => (b.onclick = () => {
  ed.kind = b.dataset.k;
  localStorage.setItem('edKind', ed.kind);
  edUI();
  if (ed.kind === 'image' && !ed.bgImg) edPickBg();
}));
document.querySelectorAll('#edFmt button').forEach((b) => (b.onclick = () => { ed.fmt = b.dataset.f; localStorage.setItem('edFmt', ed.fmt); edUI(); }));
$('edZoom').oninput = () => { ed.zoom = +$('edZoom').value; edRender(); };
$('edReset').onclick = () => { edFrame(); edRender(); };
$('edCancel').onclick = closeEditor;
$('edDlg').addEventListener('click', (e) => { if (e.target === $('edDlg')) closeEditor(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !$('edDlg').classList.contains('hidden')) closeEditor(); });
window.addEventListener('resize', () => { if (!$('edDlg').classList.contains('hidden')) edRender(); });
{
  const cv = $('edCanvas');
  let last = null;
  cv.addEventListener('pointerdown', (e) => { cv.setPointerCapture(e.pointerId); last = [e.clientX, e.clientY]; });
  cv.addEventListener('pointermove', (e) => {
    if (!last) return;
    const k = edFw() / cv.clientWidth; // picture pixels per screen pixel
    ed.cx -= (e.clientX - last[0]) * k;
    ed.cy -= (e.clientY - last[1]) * k;
    last = [e.clientX, e.clientY];
    edRender();
  });
  const up = () => (last = null);
  cv.addEventListener('pointerup', up);
  cv.addEventListener('pointercancel', up);
  cv.addEventListener('wheel', (e) => {
    e.preventDefault();
    ed.zoom = Math.round(Math.min(300, Math.max(30, ed.zoom * (e.deltaY < 0 ? 1.08 : 1 / 1.08))));
    edRender();
  }, { passive: false });
}

$('edSave').onclick = async () => {
  const j = ed.job, go = $('edSave');
  const [w, h] = edOutSize();
  go.disabled = true; go.textContent = 'กำลังบันทึก…';
  try {
    const c = new OffscreenCanvas(w, h);
    edDraw(c.getContext('2d'), w, h, true);
    const blob = await c.convertToBlob(ed.fmt === 'jpg' ? { type: 'image/jpeg', quality: 0.95 } : { type: 'image/png' });
    const bytes = new Uint8Array(await blob.arrayBuffer());
    const path = await invoke('bg_save_edited', bytes, {
      headers: { 'x-dir': encodeURIComponent(state.settings.save_dir), 'x-name': encodeURIComponent(j.title || 'รูป'), 'x-ext': ed.fmt },
    });
    closeEditor();
    j.saved = path;
    j.el.classList.add('saved');
    j.el.querySelector('.act-open').classList.remove('hidden');
    j.el.querySelector('.bg-meta').textContent = '✓ บันทึกแล้ว · ' + path.split(/[\\/]/).pop();
    j.el.querySelector('.bg-meta').title = path;
    showModal('บันทึกรูปแล้ว', `${w}×${h} px · ${ed.fmt.toUpperCase()}`, path);
  } catch (e) {
    showModal('บันทึกรูปไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(e), true);
  } finally {
    go.disabled = false; go.textContent = '⬇ บันทึกรูป';
  }
};

// Space = play / pause the timeline you used last (on the แยกเสียง page, not while typing)
document.addEventListener('keydown', (e) => {
  if (e.code !== 'Space' || $('pageStems').classList.contains('hidden') || /INPUT|SELECT|TEXTAREA|BUTTON/.test(document.activeElement.tagName)) return;
  if (!$('modal').classList.contains('hidden')) return;
  const jobs = [...state.stemJobs.values()].filter((x) => x.toggle);
  const playing = jobs.find((x) => !x.audios[0].a.paused);
  const j = playing || jobs[0];
  if (j) { e.preventDefault(); j.toggle(); }
});

listen('job', (e) => onJobEvent(e.payload));
const settingsReady = loadSettings();

// ---------- bosskung:// links from the YT Custom UI extension ----------
// YouTube links (auto) start at once: "ดีที่สุด" or audio in the saved format.
// Links from anywhere else only fill the box.
let linkBusy = Promise.resolve();
function openLink(l) {
  linkBusy = linkBusy.then(async () => {
    await settingsReady;
    showPage('download');
    $('url').value = l.url;
    await fetchInfo();
    if (!l.auto || !state.info || $('infoCard').classList.contains('hidden')) return;
    const box = $('qualities');
    select(l.audio ? box.lastElementChild : box.firstElementChild);
    await startDownload();
  }).catch(() => {});
}
listen('open-link', (e) => openLink(e.payload));
invoke('take_link').then((l) => { if (l) openLink(l); }).catch(() => {});
invoke('app_version').then((v) => { if (v) $('appVersion').textContent = 'v' + v; }).catch(() => {});
checkTools().then((v) => { if (v) updateYtdlp(true, v); });
setTimeout(() => checkAppUpdate(true), 3000);
$('url').focus();

// ---------- ซับอัตโนมัติ: Thai Whisper on the graphics card -> lines to fix -> .srt next to the clip ----------
const sub = {
  path: null, name: '', job: null, t0: 0, cues: [], hist: [], redo: [], saved: null, dirty: false,
  view: 'start', on: -1, raf: 0, burn: null, burned: null, shotTimer: 0, shotAt: null,
  style: Object.assign({}, Subs.STYLE_DEFAULT, JSON.parse(localStorage.getItem('subStyle') || '{}')),
  hook: Object.assign({ on: false, text: '', dur: 3 }, JSON.parse(localStorage.getItem('subHook') || '{}')),
};
const SUB_AUDIO_ONLY = /\.(mp3|wav|m4a|flac|ogg|opus|aac|wma)$/i;
const subStamp = (t) => { const m = Math.floor(t / 60); return `${String(m).padStart(2, '0')}:${(t - m * 60).toFixed(1).padStart(4, '0')}`; };
const subDir = (p) => p.replace(/[\\/][^\\/]*$/, '');

function subView(v) {
  sub.view = v;
  $('subStart').classList.toggle('hidden', v !== 'start');
  $('subWork').classList.toggle('hidden', v !== 'work');
  $('subEditor').classList.toggle('hidden', v !== 'edit');
  if (v !== 'edit') $('subVideo').pause();
}

async function subRefresh() {
  if (!$('subWords').value) $('subWords').value = localStorage.getItem('subWords') || '';
  $('subUndo').disabled = !sub.hist.length;
  $('subRedo').disabled = !sub.redo.length;
  try {
    const miss = await invoke('sub_missing');
    $('subNote').textContent = (miss > 0 ? `ครั้งแรกต้องโหลดโมเดลถอดเสียงไทย ~${(miss / 1073741824).toFixed(1)} GB (ครั้งเดียว) · ` : '')
      + 'ใช้การ์ดจอช่วยฟัง (ถ้ามี) คลิป 1 นาทีใช้ไม่ถึงครึ่งนาที · ทำงานในเครื่องนี้ทั้งหมด ไม่ส่งเสียงออกไปไหน';
  } catch { $('subNote').textContent = ''; }
}

async function subKeepWork(what) {
  if (!sub.dirty || !sub.cues.length) return true;
  return askModal({ title: what, icon: '💬', ok: 'ทำต่อ', text: 'ซับที่แก้ไว้ยังไม่ได้บันทึก ถ้าทำต่อ ที่แก้ไว้จะหายไป' });
}

// title: the name for the .srt (clips sent from the download list keep their title)
async function subOpen(path, title) {
  if (!path || !AUDIO_EXT.test(path) || sub.job || sub.burn) return;
  if (!(await subKeepWork('เปิดคลิปใหม่?'))) return;
  await invoke('sub_open', { path }).catch(() => {});
  $('subReady').classList.add('hidden');
  Object.assign(sub, { path, name: title || fileName(path), cues: [], hist: [], redo: [], saved: null, dirty: false, on: -1, burned: null });
  $('subBurnBox').classList.add('hidden');
  $('subBurn').classList.toggle('hidden', SUB_AUDIO_ONLY.test(path));
  const v = $('subVideo');
  v.src = fileSrc(path);
  v.closest('.sub-screen').classList.toggle('audio', SUB_AUDIO_ONLY.test(path));
  subGo();
}

async function subGo() {
  if (!sub.path || sub.job) return;
  const miss = await invoke('sub_missing').catch(() => 0);
  if (miss > 0) {
    const yes = await askModal({
      title: 'ต้องโหลดโมเดลถอดเสียงก่อน', icon: '⬇', ok: 'โหลดและเริ่ม',
      text: 'ใช้ซับอัตโนมัติครั้งแรก ต้องโหลดโมเดล AI ถอดเสียงภาษาไทยก่อน โหลดครั้งเดียว ครั้งต่อไปใช้ได้ทันที',
      detail: `ประมาณ ${(miss / 1073741824).toFixed(1)} GB`,
    });
    if (!yes) { subView(sub.cues.length ? 'edit' : 'start'); return; }
  }
  const words = $('subWords').value.trim();
  localStorage.setItem('subWords', words);
  $('subWorkName').textContent = sub.name;
  subWork('รอคิว…', 0);
  subView('work');
  sub.t0 = performance.now();
  sub.job = await invoke('sub_start', { path: sub.path, words });
  state.subJob = { sub: true, state: 'working', title: sub.name };
  pushPresence();
}

function subWork(text, pct) {
  $('subWorkText').textContent = text;
  $('subWorkFill').parentElement.classList.toggle('hidden', pct == null);
  $('subWorkFill').style.width = (pct || 0) + '%';
}

function subEnd() {
  sub.job = null;
  state.subJob = null;
  pushPresence();
}

listen('sub-job', (e) => {
  const ev = e.payload;
  if (ev.id !== sub.job) return;
  if (state.subJob) { state.subJob.state = ev.state; state.subJob.percent = ev.pct; }
  switch (ev.state) {
    case 'queued': subWork('รอคิว…', 0); break;
    case 'pack': subWork(`กำลังโหลดโมเดลถอดเสียง (ครั้งแรก) ${Math.floor(ev.pct || 0)}%`, ev.pct || 0); break;
    case 'audio': subWork('กำลังอ่านเสียงจากคลิป…', null); break;
    case 'working': subWork([`กำลังฟังและถอดเสียง ${Math.floor(ev.pct || 0)}%`, bgDevice(ev.device)].filter(Boolean).join(' · '), ev.pct || 0); break;
    case 'done': {
      subEnd();
      Object.assign(sub, { cues: Subs.fromPieces(ev.pieces || []), hist: [], redo: [], saved: null, dirty: false, on: -1 });
      const took = ((performance.now() - sub.t0) / 1000).toFixed(0);
      $('subName').textContent = sub.name;
      $('subMeta').textContent = [`คลิปยาว ${fmtTime(ev.duration)}`, `ถอดเสียงใน ${took} วิ`, bgDevice(ev.device)].filter(Boolean).join(' · ');
      $('subOpen').classList.add('hidden');
      subView('edit');
      subRender();
      subHookTips();
      break;
    }
    case 'error':
      subEnd();
      subView(sub.cues.length ? 'edit' : 'start');
      showModal('ถอดเสียงไม่สำเร็จ', 'ลองใหม่อีกครั้ง หรือเลือกไฟล์อื่น', String(ev.error || ''), true);
      break;
    case 'cancelled':
      subEnd();
      subView(sub.cues.length ? 'edit' : 'start');
      break;
  }
  pushPresence();
});

function subEdit(fn) {
  sub.hist.push(sub.cues);
  if (sub.hist.length > 200) sub.hist.shift();
  sub.redo = [];
  sub.cues = fn(sub.cues);
  sub.dirty = true;
  sub.saved = null;
  $('subOpen').classList.add('hidden');
  subRender();
}

function subUndo(back) {
  const from = back ? sub.hist : sub.redo, to = back ? sub.redo : sub.hist;
  if (!from.length) return;
  to.push(sub.cues);
  sub.cues = from.pop();
  sub.dirty = true;
  subRender();
}

function subRender(focusId, caret) {
  const list = $('subList');
  list.textContent = '';
  sub.on = -1;
  $('subCount').textContent = sub.cues.length ? `${sub.cues.length} บรรทัด` : '';
  $('subUndo').disabled = !sub.hist.length;
  $('subRedo').disabled = !sub.redo.length;
  $('subSave').disabled = !sub.cues.length;
  if (!sub.cues.length) {
    const p = document.createElement('p');
    p.className = 'empty muted';
    p.textContent = 'ไม่ได้ยินเสียงพูดในคลิปนี้';
    list.append(p);
    subLive();
    return;
  }
  sub.cues.forEach((c) => {
    const row = document.createElement('div');
    row.className = 'sub-row';
    row.dataset.id = c.id;
    const time = document.createElement('div');
    time.className = 'sub-time';
    time.title = 'เล่นตรงนี้';
    time.innerHTML = `${subStamp(c.start)}<br><span class="muted">${subStamp(c.end)}</span>`;
    time.onclick = () => subSeek(c.start, true);
    const ta = document.createElement('textarea');
    ta.className = 'sub-text';
    ta.rows = 1;
    ta.spellcheck = false;
    ta.value = c.text;
    ta.onfocus = () => subSeek(c.start, false);
    ta.oninput = () => subFit(ta);
    ta.onkeydown = (e) => {
      if (e.key !== 'Enter') return;
      e.preventDefault();
      if (e.shiftKey) {
        const at = ta.selectionStart, id = c.id;
        const changed = ta.value.trim() !== c.text;
        subEdit((cs) => Subs.splitAt(changed ? Subs.setText(cs, id, ta.value) : cs, id, at));
        const i = sub.cues.findIndex((x) => x.id === id);
        subFocus(sub.cues[i + 1] && sub.cues[i + 1].id, 0);
      } else {
        const next = row.nextElementSibling;
        subCommit(c, ta.value, next && next.dataset.id);
      }
    };
    ta.onblur = (e) => {
      const to = e.relatedTarget && e.relatedTarget.closest && e.relatedTarget.closest('.sub-row');
      if (ta.value.trim() !== c.text) subCommit(c, ta.value, to && e.relatedTarget.classList.contains('sub-text') ? to.dataset.id : null);
    };
    const acts = document.createElement('div');
    acts.className = 'sub-acts';
    const btn = (label, title, fn) => { const b = document.createElement('button'); b.textContent = label; b.title = title; b.onmousedown = (e) => e.preventDefault(); b.onclick = fn; acts.append(b); };
    btn('−0.1', 'ให้บรรทัดนี้ขึ้นเร็วขึ้น 0.1 วิ', () => subEdit((cs) => Subs.shift(cs, c.id, -0.1)));
    btn('+0.1', 'ให้บรรทัดนี้ขึ้นช้าลง 0.1 วิ', () => subEdit((cs) => Subs.shift(cs, c.id, 0.1)));
    btn('⤓', 'รวมกับบรรทัดถัดไป', () => subEdit((cs) => Subs.mergeNext(cs, c.id)));
    btn('✕', 'ลบบรรทัดนี้', () => subEdit((cs) => Subs.remove(cs, c.id)));
    row.append(time, ta, acts);
    list.append(row);
  });
  list.querySelectorAll('.sub-text').forEach(subFit);
  subTick(true);
  subShot();
  if (focusId) subFocus(focusId, caret);
}

function subCommit(c, text, focusId) {
  if (text.trim() === c.text) { if (focusId) subFocus(focusId); return; }
  subEdit((cs) => Subs.setText(cs, c.id, text));
  if (focusId) subFocus(focusId);
}

function subFocus(id, caret) {
  if (!id) return;
  const ta = $('subList').querySelector(`.sub-row[data-id="${CSS.escape(id)}"] .sub-text`);
  if (!ta) return;
  ta.focus();
  const at = caret == null ? ta.value.length : caret;
  ta.setSelectionRange(at, at);
}

function subFit(ta) { ta.style.height = 'auto'; ta.style.height = ta.scrollHeight + 'px'; }

function subSeek(t, play) {
  const v = $('subVideo');
  if (!v.src) return;
  v.currentTime = t + 0.01;
  if (play) v.play().catch(() => {});
  subTick(true);
}

// the line under the playhead: highlighted in the list, and shown on the video with the spoken word lit
function subTick(force) {
  const t = $('subVideo').currentTime || 0;
  const i = sub.cues.findIndex((c) => t >= c.start && t < c.end);
  if (i !== sub.on || force) {
    const rows = $('subList').querySelectorAll('.sub-row');
    if (rows[sub.on]) rows[sub.on].classList.remove('on');
    sub.on = i;
    if (rows[i]) {
      rows[i].classList.add('on');
      if (!$('subVideo').paused) rows[i].scrollIntoView({ block: 'nearest' });
    }
  }
  subLive(t);
}

// The CSS look of the subtitles over the video: same sizes as the ASS that gets burned
// (font size and outline as a share of the video height). When the video stops, the real
// frame drawn by FFmpeg replaces it (subShot).
function subLayout() {
  const v = $('subVideo'), box = $('subFrame');
  const cw = v.clientWidth, ch = v.clientHeight;
  const vw = v.videoWidth || cw, vh = v.videoHeight || ch;
  const k = Math.min(cw / vw, ch / vh) || 1;
  const w = vw * k, h = vh * k;
  Object.assign(box.style, { left: (cw - w) / 2 + 'px', top: (ch - h) / 2 + 'px', width: w + 'px', height: h + 'px' });
  const st = sub.style;
  const audio = !v.videoWidth;
  const fs = audio ? 22 : Math.min(w, h) * st.size / 100;
  const ol = st.border ? Math.max(1, fs * st.border / 100) : 0;
  const look = (el, size, stroke, color) => Object.assign(el.style, {
    fontFamily: `"${st.font}", "Leelawadee UI", sans-serif`, fontSize: size + 'px', color,
    webkitTextStroke: stroke ? `${stroke * 2}px ${st.outline}` : '0',
    textShadow: stroke ? `${stroke * 0.35}px ${stroke * 0.35}px 0 ${st.outline}80` : 'none',
  });
  const live = $('subLive');
  look(live, fs, ol, st.color);
  Object.assign(live.style, { top: '', bottom: '', transform: '' });
  const mv = audio ? 12 : h * 0.08;
  if (st.pos === 'top') live.style.top = mv + 'px';
  else if (st.pos === 'middle') { live.style.top = '50%'; live.style.transform = 'translateY(-50%)'; }
  else live.style.bottom = mv + 'px';
  const hook = $('subHook');
  look(hook, fs * 1.8, ol * 1.6, st.hi);
  Object.assign(hook.style, st.pos === 'middle' ? { top: h * 0.16 + 'px', transform: 'none' } : { top: '', transform: '' });
}

function subLive(t) {
  const box = $('subLive'), c = sub.cues[sub.on], st = sub.style;
  box.textContent = '';
  const hook = $('subHook');
  hook.textContent = sub.hook.on && t != null && t < sub.hook.dur ? sub.hook.text.trim() : '';
  if (!c) return;
  c.words.forEach((w, k) => {
    const s = document.createElement('span');
    s.textContent = (k && /^\s/.test(w.w) ? ' ' : '') + w.w.trim();
    const next = c.words[k + 1];
    if (st.kind === 'karaoke' && t >= w.s) s.style.color = st.hi;
    if (st.kind === 'pop' && t >= w.s && !(next && t >= next.s)) { s.style.color = st.hi; s.className = 'pop'; }
    box.append(s);
  });
}

function subAss() {
  const v = $('subVideo');
  return Subs.toAss(sub.cues, sub.style, {
    w: v.videoWidth || 1920, h: v.videoHeight || 1080,
    hook: sub.hook.on ? { text: sub.hook.text, dur: sub.hook.dur } : null,
  });
}

// When the video is stopped: ask FFmpeg for this exact frame with the subtitles burned in.
function subShot() {
  clearTimeout(sub.shotTimer);
  const v = $('subVideo');
  if (!v.paused || !v.videoWidth || !sub.cues.length || sub.view !== 'edit') return subShotHide();
  sub.shotTimer = setTimeout(async () => {
    const at = v.currentTime, ask = sub.shotAt = {};
    try {
      const png = await invoke('sub_preview', { path: sub.path, ass: subAss(), t: at });
      if (ask !== sub.shotAt || !v.paused || !png) return;
      const img = $('subShot');
      img.onload = () => {
        if (ask !== sub.shotAt || !v.paused) return;
        img.classList.remove('hidden');
        $('subShotTag').classList.remove('hidden');
        $('subLive').style.visibility = $('subHook').style.visibility = 'hidden';
      };
      img.src = fileSrc(png);
    } catch { /* the CSS look stays */ }
  }, 300);
}

function subShotHide() {
  sub.shotAt = null;
  $('subShot').classList.add('hidden');
  $('subShotTag').classList.add('hidden');
  $('subLive').style.visibility = $('subHook').style.visibility = '';
}

// a style or the lines changed: redraw the look, and the real frame if the video is stopped
function subRestyle() {
  subShotHide();
  subLayout();
  subTick(true);
}

function subStyleUi() {
  const st = sub.style;
  $('subKind').querySelectorAll('button').forEach((b) => b.classList.toggle('sel', b.dataset.v === st.kind));
  $('subPos').querySelectorAll('button').forEach((b) => b.classList.toggle('sel', b.dataset.v === st.pos));
  $('subFont').value = st.font;
  $('subSize').value = st.size;
  $('subColor').value = st.color;
  $('subHi').value = st.hi;
  $('subOutline').value = st.outline;
  $('subBorder').value = st.border;
  $('subHi').closest('label').classList.toggle('hidden', st.kind === 'plain' && !sub.hook.on);
  $('subHookOn').checked = sub.hook.on;
  $('subHookBox').classList.toggle('hidden', !sub.hook.on);
  $('subHookText').value = sub.hook.text;
  $('subHookDur').value = String(sub.hook.dur);
}

function subSetStyle(change) {
  Object.assign(sub.style, change);
  localStorage.setItem('subStyle', JSON.stringify(sub.style));
  subStyleUi();
  subRestyle();
}

function subSetHook(change) {
  Object.assign(sub.hook, change);
  localStorage.setItem('subHook', JSON.stringify({ on: sub.hook.on, dur: sub.hook.dur }));
  subStyleUi();
  subRestyle();
}

function subHookTips() {
  const box = $('subHookTips');
  box.textContent = '';
  const tips = sub.cues.length ? Subs.suggestHooks(sub.cues) : [];
  tips.forEach((h) => {
    const b = document.createElement('button');
    b.textContent = h.replace(/\n/g, ' ');
    b.title = 'ใช้ข้อความนี้';
    b.onclick = () => subSetHook({ text: h });
    box.append(b);
  });
  if (!tips.length) box.innerHTML = '<span class="muted">—</span>';
  if (!sub.hook.text && tips[0]) sub.hook.text = tips[0];
  subStyleUi();
}

(() => {
  const v = $('subVideo');
  const loop = () => { subTick(); if (!v.paused) sub.raf = requestAnimationFrame(loop); };
  v.addEventListener('play', () => { subShotHide(); cancelAnimationFrame(sub.raf); loop(); });
  v.addEventListener('seeked', () => { subTick(true); subShot(); });
  v.addEventListener('pause', () => { subTick(true); subShot(); });
  v.addEventListener('loadedmetadata', subLayout);
  new ResizeObserver(subLayout).observe(v);
})();

async function subSave() {
  if (!sub.cues.length) return;
  try {
    const file = await invoke('sub_save_srt', { text: Subs.toSrt(sub.cues), dir: subDir(sub.path), name: sub.name });
    sub.saved = file;
    sub.dirty = false;
    $('subOpen').classList.remove('hidden');
    $('subMeta').textContent = 'บันทึกแล้ว: ' + file.split(/[\\/]/).pop();
  } catch (e) {
    showModal('บันทึกไม่สำเร็จ', 'ลองอีกครั้ง', String(e), true);
  }
}

// 🎬 ฝังลงวิดีโอ: a new MP4 next to the clip, the original is left as it is
// alpha: the see-through .mov to lay over the clip in Premiere / CapCut instead
async function subBurn(alpha) {
  if (!sub.cues.length || sub.burn) return;
  sub.alpha = !!alpha;
  const v = $('subVideo');
  $('subBurnOpen').classList.add('hidden');
  $('subBurnCancel').classList.remove('hidden');
  $('subBurnBox').classList.remove('hidden');
  $('subBurn').disabled = $('subAlpha').disabled = true;
  subBurnShow('กำลังเริ่ม…', 0);
  sub.burn = await invoke('sub_burn', { path: sub.path, ass: subAss(), name: sub.name, duration: v.duration || 0, alpha: sub.alpha });
  state.subJob = { sub: true, state: 'working', title: sub.name + (sub.alpha ? ' (ซับพื้นใส)' : ' (ฝังซับ)') };
  pushPresence();
}

function subBurnShow(text, pct) {
  $('subBurnText').textContent = text;
  $('subBurnFill').style.width = (pct || 0) + '%';
}

listen('sub-burn', (e) => {
  const ev = e.payload;
  if (ev.id !== sub.burn) return;
  const end = () => { sub.burn = null; state.subJob = null; $('subBurn').disabled = $('subAlpha').disabled = false; $('subBurnCancel').classList.add('hidden'); pushPresence(); };
  if (ev.state === 'working') {
    subBurnShow(`${sub.alpha ? 'กำลังทำซับพื้นใส' : 'กำลังฝังซับ'} ${Math.floor(ev.pct || 0)}%${ev.encoder === 'NVENC' ? ' · การ์ดจอ' : ''}`, ev.pct);
    if (state.subJob) state.subJob.percent = ev.pct;
  } else if (ev.state === 'done') {
    end();
    sub.burned = ev.out;
    subBurnShow('เสร็จแล้ว: ' + ev.out.split(/[\\/]/).pop(), 100);
    $('subBurnText').title = sub.alpha ? 'ลากไฟล์นี้ไปวางบนแทร็กเหนือคลิป ให้เริ่มตรงกับคลิป' : '';
    $('subBurnOpen').classList.remove('hidden');
  } else if (ev.state === 'cancelled') {
    end();
    $('subBurnBox').classList.add('hidden');
  } else if (ev.state === 'error') {
    end();
    $('subBurnBox').classList.add('hidden');
    showModal('ฝังซับไม่สำเร็จ', 'ลองใหม่อีกครั้ง', String(ev.error || ''), true);
  }
});

$('subBurn').onclick = () => subBurn(false);
$('subAlpha').onclick = () => subBurn(true);
$('subBurnCancel').onclick = () => { if (sub.burn) invoke('sub_burn_cancel', { id: sub.burn }); };
$('subBurnOpen').onclick = () => { if (sub.burned) invoke('open_in_explorer', { path: sub.burned }); };
$('subKind').onclick = (e) => { const b = e.target.closest('button'); if (b) subSetStyle({ kind: b.dataset.v }); };
$('subPos').onclick = (e) => { const b = e.target.closest('button'); if (b) subSetStyle({ pos: b.dataset.v }); };
$('subFont').onchange = (e) => subSetStyle({ font: e.target.value });
$('subSize').oninput = (e) => subSetStyle({ size: +e.target.value });
$('subBorder').oninput = (e) => subSetStyle({ border: +e.target.value });
[['subColor', 'color'], ['subHi', 'hi'], ['subOutline', 'outline']].forEach(([id, k]) => { $(id).oninput = (e) => subSetStyle({ [k]: e.target.value }); });
$('subStyleReset').onclick = () => subSetStyle(Object.assign({}, Subs.STYLE_DEFAULT));
$('subHookOn').onchange = (e) => subSetHook({ on: e.target.checked });
$('subHookText').oninput = (e) => { sub.hook.text = e.target.value; subRestyle(); };
$('subHookDur').onchange = (e) => subSetHook({ dur: +e.target.value });
subStyleUi();

$('subPick').onclick = async () => { const p = await invoke('pick_audio_file'); if (p) subOpen(p); };
$('subCancel').onclick = () => { if (sub.job) invoke('sub_cancel', { id: sub.job }); };
$('subUndo').onclick = () => subUndo(true);
$('subRedo').onclick = () => subUndo(false);
$('subAllBack').onclick = () => subEdit((cs) => Subs.shift(cs, null, -0.1));
$('subAllFwd').onclick = () => subEdit((cs) => Subs.shift(cs, null, 0.1));
$('subSave').onclick = subSave;
$('subOpen').onclick = () => { if (sub.saved) invoke('open_in_explorer', { path: sub.saved }); };
$('subOther').onclick = async () => { if (await subKeepWork('เปิดคลิปอื่น?')) { sub.dirty = false; $('subReady').classList.add('hidden'); subView('start'); } };
$('subAgain').onclick = async () => {
  if (!(await subKeepWork('ถอดเสียงใหม่?'))) return;
  sub.dirty = false;
  $('subReadyName').textContent = sub.name;
  $('subReady').classList.remove('hidden');
  subView('start');
  $('subWords').focus();
};
$('subRun').onclick = () => { $('subReady').classList.add('hidden'); subGo(); };
document.addEventListener('keydown', (e) => {
  if ($('pageSub').classList.contains('hidden') || sub.view !== 'edit' || !$('modal').classList.contains('hidden')) return;
  if (e.target && e.target.tagName === 'TEXTAREA' || e.target.tagName === 'INPUT') return;
  if (e.ctrlKey && (e.key === 'z' || e.key === 'Z')) { e.preventDefault(); subUndo(!e.shiftKey); }
  else if (e.ctrlKey && (e.key === 'y' || e.key === 'Y')) { e.preventDefault(); subUndo(false); }
  else if (e.key === ' ') { e.preventDefault(); const v = $('subVideo'); if (v.paused) v.play().catch(() => {}); else v.pause(); }
});

// ---------- ไลฟ์: screen/window + camera + sound -> several RTMP destinations ----------
const live = {
  cfg: null, dev: null, running: false, preview: false, startedIds: new Set(), sel: null, onAir: null,
  gains: { mic: 1, desk: 1, micOn: true, deskOn: true }, saveTimer: 0, loaded: false,
};

async function liveRefresh() {
  if (!live.loaded) {
    live.loaded = true;
    const [cfg, warn] = await invoke('live_get_config');
    live.cfg = cfg;
    live.gains.mic = cfg.micVolume; live.gains.desk = cfg.desktopVolume;
    liveWarn(warn);
    await liveScan();
  }
  liveRender();
}

async function liveScan() {
  live.dev = await invoke('live_devices');
  const d = live.dev, c = live.cfg;
  const fill = (sel, items, value, first) => {
    sel.textContent = '';
    if (first) sel.append(new Option(first[1], first[0]));
    items.forEach(([v, label]) => sel.append(new Option(label, v)));
    sel.value = value != null ? String(value) : (first ? first[0] : '');
    if (sel.selectedIndex < 0 && sel.options.length) sel.selectedIndex = 0;
  };
  fill($('liveMic'), d.mics.map((x) => [x, x]), c.mic, ['', 'ไมค์หลักของ Windows']);
  if (!d.nvenc && c.canvas.encoder === 'nvenc') { c.canvas.encoder = 'x264'; if (c.canvas.height > 1080) c.canvas.height = 1080; }
}

function liveRender() {
  const c = live.cfg; if (!c) return;
  const seg = (id, v) => $(id).querySelectorAll('button').forEach((b) => b.classList.toggle('sel', b.dataset.v === String(v)));
  seg('liveHeight', c.canvas.height); seg('liveFps', c.canvas.fps); seg('liveEnc', c.canvas.encoder);
  const nv = live.dev ? live.dev.nvenc : true;
  $('liveEnc').querySelector('[data-v=nvenc]').disabled = !nv;
  $('liveHeight').querySelectorAll('button').forEach((b) => { b.disabled = c.canvas.encoder === 'x264' && +b.dataset.v > 1080; });
  $('liveEncNote').textContent = !nv ? 'ไม่พบการ์ดจอ NVIDIA — ใช้ CPU ได้สูงสุด 1080p'
    : c.canvas.height > 1080 ? 'ความละเอียดสูงกว่าจอจริงจะไม่คมขึ้น — 4K คมจริงเมื่อจอหรือเกมเป็น 4K' : '';
  $('liveMicVol').value = Math.round(live.gains.mic * 100); $('liveDeskVol').value = Math.round(live.gains.desk * 100);
  $('liveMicMute').classList.toggle('off', !live.gains.micOn); $('liveDeskMute').classList.toggle('off', !live.gains.deskOn);
  liveScenesRender();
  liveLayersRender();
  liveDests();
  liveLock();
}

// ---- scenes and layers ----
const liveScene = () => live.cfg.scenes.find((s) => s.id === live.cfg.activeScene) || live.cfg.scenes[0];
const liveLayer = () => (live.sel && liveScene().layers.find((l) => l.id === live.sel)) || null;

function liveScenesRender() {
  const box = $('liveScenes'), c = live.cfg;
  box.textContent = '';
  const onAirId = live.running && live.onAir ? live.onAir.activeScene : null;
  c.scenes.forEach((s) => {
    const b = document.createElement('button');
    b.className = 'ghost small' + (s.id === c.activeScene ? ' sel' : '') + (s.id === onAirId ? ' onair' : '');
    b.textContent = s.name;
    b.title = s.id === onAirId ? 'ฉากที่กำลังออกอากาศ' : live.running ? 'สลับไปฉากนี้ — ขึ้นไลฟ์ทันที ทุกช่องจะต่อใหม่ประมาณ 4 วินาที' : 'เปิดฉากนี้';
    b.onclick = () => liveSwitchScene(s.id);
    box.append(b);
  });
  $('liveSceneDel').disabled = c.scenes.length < 2;
  const differs = live.running && live.onAir && Live.onAirDiffers(live.onAir, c);
  $('liveApply').classList.toggle('hidden', !differs);
  $('liveEditNote').textContent = live.running
    ? (differs ? 'มีการแก้ที่ยังไม่ขึ้นไลฟ์ — กด ⤴ ใช้กับไลฟ์ (ทุกช่องจะต่อใหม่ประมาณ 4 วินาที)' : 'ภาพตัวอย่างคือภาพที่กำลังออกอากาศ · สลับฉากระหว่างไลฟ์ ทุกช่องจะต่อใหม่ประมาณ 4 วินาที')
    : 'ลากกรอบบนภาพเพื่อย้าย · ลากมุมขวาล่างเพื่อย่อ/ขยาย';
}

async function liveSwitchScene(id) {
  if (id === live.cfg.activeScene) return;
  live.cfg.activeScene = id;
  live.sel = null;
  // during a live a different scene goes on air at once; back to the scene already on air (nothing
  // changed) does not reconnect anyone
  if (live.running) { if (Live.onAirDiffers(live.onAir, live.cfg)) await liveApply(); }
  else liveChanged();
  liveRender();
}

async function liveApply() {
  clearTimeout(live.saveTimer);
  try {
    await invoke('live_apply', { config: live.cfg });
    live.onAir = JSON.parse(JSON.stringify({ activeScene: live.cfg.activeScene, scenes: live.cfg.scenes }));
    liveNote('ใช้กับไลฟ์แล้ว — ทุกช่องกำลังต่อใหม่ (ประมาณ 4 วินาที)');
  } catch (e) { liveNote(String(e), true); }
  liveScenesRender();
}

// keepProps: an edit made in the properties panel — rebuilding it would take the focus / the dragged
// slider away after one key or one step
function liveLayersRender(keepProps) {
  const list = $('liveLayerList'), s = liveScene();
  list.textContent = '';
  if (live.sel && !s.layers.some((l) => l.id === live.sel)) live.sel = null;
  [...s.layers].reverse().forEach((l, shown) => {
    const row = document.createElement('div');
    row.className = 'live-layer' + (l.id === live.sel ? ' sel' : '') + (l.visible ? '' : ' off');
    row.dataset.id = l.id;
    row.draggable = true;
    const k = Live.KINDS[l.kind] || {};
    const btn = (text, title, fn, dim) => {
      const b = document.createElement('button');
      b.textContent = text; b.title = title; if (dim) b.className = 'dim';
      b.onclick = (e) => { e.stopPropagation(); fn(); };
      return b;
    };
    const name = document.createElement('span');
    name.className = 'l-name';
    name.textContent = `${k.icon || ''} ${l.name}`;
    row.append(
      name,
      btn(l.visible ? '👁' : '🚫', l.visible ? 'ซ่อน' : 'แสดง', () => { l.visible = !l.visible; liveLayerChanged(); }),
      btn('🔒', l.locked ? 'ปลดล็อก' : 'ล็อก (กันลากโดยไม่ตั้งใจ)', () => { l.locked = !l.locked; liveLayerChanged(); }, !l.locked),
      btn('▲', 'ขึ้นหนึ่งชั้น', () => { Live.moveLayer(s, l.id, +1); liveLayerChanged(); }),
      btn('▼', 'ลงหนึ่งชั้น', () => { Live.moveLayer(s, l.id, -1); liveLayerChanged(); }),
      btn('✕', 'ลบเลเยอร์', () => { s.layers = s.layers.filter((x) => x !== l); liveLayerChanged(); }),
    );
    row.onclick = () => { live.sel = l.id; liveLayersRender(); };
    row.ondragstart = (e) => { e.dataTransfer.setData('text/plain', l.id); };
    row.ondragover = (e) => { e.preventDefault(); row.classList.add('drop'); };
    row.ondragleave = () => row.classList.remove('drop');
    row.ondrop = (e) => {
      e.preventDefault(); row.classList.remove('drop');
      const id = e.dataTransfer.getData('text/plain');
      if (id && id !== l.id) { Live.reorder(s, id, shown); liveLayerChanged(); }
    };
    list.append(row);
  });
  if (!keepProps) livePropsRender();
  liveSelBox();
  liveSubButton();
}

// a value typed / slid in the properties panel
function liveLayerEdited() {
  liveLayersRender(true);
  liveScenesRender();
  liveSave();
  if (live.preview && !live.running) { clearTimeout(live.prevTimer); live.prevTimer = setTimeout(() => livePreviewToggle(true), 600); }
}

// something in the scene changed: save; show it in the preview when not live
function liveLayerChanged() {
  liveLayersRender();
  liveScenesRender();
  liveSave();
  if (live.preview && !live.running) { clearTimeout(live.prevTimer); live.prevTimer = setTimeout(() => livePreviewToggle(true), 600); }
}

// ---- ซับสด ----
const liveHasSub = () => live.cfg.scenes.some((s) => s.layers.some((l) => l.kind === 'livesub'));

// the words to spell right: the same list as the ซับอัตโนมัติ tab
function liveSubWords() { live.cfg.liveSubWords = localStorage.getItem('subWords') || ''; }

function liveSubButton() {
  const b = $('liveSubToggle'), has = liveHasSub();
  b.classList.toggle('hidden', !has);
  b.classList.toggle('on', !!live.cfg.liveSubOn);
  b.textContent = live.cfg.liveSubOn ? '💬 ซับสด: เปิด' : '💬 ซับสด: ปิด';
}

function liveSubProps(p, l, field, input, select) {
  const pack = document.createElement('div');
  pack.className = 'p-pack hidden';
  p.append(pack);
  invoke('live_sub_missing').then((bytes) => {
    if (!bytes) return;
    pack.classList.remove('hidden');
    pack.textContent = '';
    const t = document.createElement('span');
    const size = bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.ceil(bytes / 1e6)} MB`;
    t.textContent = `ซับสดต้องใช้ตัวถอดเสียงไทย (โหลดครั้งเดียว ${size}) ทำงานในเครื่องทั้งหมด`;
    const b = document.createElement('button');
    b.className = 'primary small';
    b.textContent = '⬇ โหลดโมเดลซับสด';
    b.onclick = async () => {
      b.disabled = true;
      t.textContent = 'กำลังโหลด…';
      const off = await listen('live-sub-pack', (e) => { t.textContent = e.payload >= 100 ? 'เตรียมการ์ดจอครั้งแรก (ประมาณ 15–30 วินาที)…' : `กำลังโหลด ${Math.floor(e.payload)}%`; });
      try { await invoke('live_sub_prepare'); pack.textContent = '✓ พร้อมแล้ว — กด 👁 ดูภาพตัวอย่างใหม่เพื่อเริ่มซับสด'; }
      catch (e) { t.textContent = 'โหลดไม่สำเร็จ: ' + e; b.disabled = false; }
      off && off();
    };
    pack.append(t, b);
  });
  field('ฟอนต์', select([['Kanit', 'Kanit'], ['Prompt', 'Prompt']], l.font, (v) => (l.font = v)));
  field('ขนาด', input('range', l.size, (v) => (l.size = +v), { min: 2, max: 15, step: 0.5 }));
  const row = document.createElement('div'); row.className = 'p-row';
  const col = (label, key) => { const lb = document.createElement('label'); lb.append(label, input('color', l[key], (v) => (l[key] = v))); row.append(lb); };
  col('สี', 'color'); col('ขอบ', 'outline'); col('กล่อง', 'boxColor');
  p.append(row);
  field('ขอบหนา', input('range', l.border, (v) => (l.border = +v), { min: 0, max: 25 }));
  field('กล่องทึบ', input('range', Math.round(l.boxOpacity * 100), (v) => (l.boxOpacity = +v / 100), { min: 0, max: 100 }));
  field('บรรทัด', select([['1', '1 บรรทัด'], ['2', '2 บรรทัด']], l.lines, (v) => (l.lines = +v)));
  const n = document.createElement('p'); n.className = 'muted live-small';
  n.textContent = 'ฟังจากไมค์ที่เลือกในส่วนเสียง · ซับขึ้นช้ากว่าเสียงประมาณ 3–5 วินาที · ปิดไมค์แล้วซับก็หยุด · จบไลฟ์ได้ไฟล์ .srt ของทั้งไลฟ์ · ใช้ "คำเฉพาะ" จากแท็บซับอัตโนมัติ';
  p.append(n);
}

function liveSelBox() {
  const box = $('liveSel'), l = liveLayer();
  box.classList.toggle('hidden', !l || !l.visible);
  if (!l) return;
  box.classList.toggle('locked', !!l.locked);
  box.querySelector('span').textContent = l.name;
  Object.assign(box.style, { left: l.x * 100 + '%', top: l.y * 100 + '%', width: l.w * 100 + '%', height: l.h * 100 + '%' });
}

function livePropsRender() {
  const p = $('liveProps'), l = liveLayer();
  p.textContent = '';
  if (!l) return;
  const d = live.dev || { monitors: [], windows: [], cameras: [] };
  const field = (label, el) => { const lb = document.createElement('label'); lb.append(label, el); p.append(lb); return el; };
  const input = (type, value, on, attrs) => {
    const i = document.createElement(type === 'textarea' ? 'textarea' : 'input');
    if (type !== 'textarea') i.type = type;
    Object.assign(i, attrs || {});
    i.value = value;
    i.oninput = () => { on(i.value); liveLayerEdited(); };
    return i;
  };
  const select = (items, value, on) => {
    const s = document.createElement('select');
    items.forEach(([v, label]) => s.append(new Option(label, v)));
    s.value = String(value);
    s.onchange = () => { on(s.value); liveLayerEdited(); };
    return s;
  };
  field('ชื่อ', input('text', l.name, (v) => (l.name = v)));
  if (l.kind === 'screen') field('จอ', select(d.monitors.map(([i, n]) => [String(i), n]), l.monitor, (v) => (l.monitor = +v)));
  if (l.kind === 'window') {
    const items = d.windows.map((w) => [w, w.length > 50 ? w.slice(0, 48) + '…' : w]);
    if (l.title && !d.windows.includes(l.title)) items.unshift([l.title, l.title + ' (ไม่เปิดอยู่)']);
    if (!l.title) items.unshift(['', 'เลือกหน้าต่าง…']);
    field('หน้าต่าง', select(items, l.title, (v) => { l.title = v; if (v) l.name = v.length > 28 ? v.slice(0, 27) + '…' : v; }));
    const n = document.createElement('p'); n.className = 'muted live-small';
    n.textContent = 'จับตามตำแหน่งหน้าต่างบนจอ — ถ้ามีหน้าต่างอื่นทับจะเห็นด้วย ถ้าถูกย่อจะซ่อนเลเยอร์นี้ไว้ก่อน';
    p.append(n);
  }
  if (l.kind === 'camera') {
    const items = d.cameras.map((c) => [c, c]);
    if (!l.device) items.unshift(['', 'เลือกกล้อง…']);
    field('กล้อง', select(items, l.device, (v) => (l.device = v)));
  }
  if (l.kind === 'image' || l.kind === 'video') {
    const row = document.createElement('div'); row.className = 'p-row';
    const path = document.createElement('span'); path.className = 'muted live-small'; path.textContent = l.path ? Live.fileName(l.path) : 'ยังไม่ได้เลือกไฟล์';
    path.title = l.path;
    const pick = document.createElement('button'); pick.className = 'ghost small'; pick.textContent = '📂 เลือกไฟล์';
    pick.onclick = async () => {
      const f = await invoke('live_pick_file', { kind: l.kind });
      if (f) { l.path = f; l.name = Live.fileName(f); liveLayerChanged(); }
    };
    row.append(pick, path);
    p.append(row);
  }
  if (l.kind === 'text') {
    field('ข้อความ', input('textarea', l.text, (v) => (l.text = v), { rows: 2, spellcheck: false }));
    field('ฟอนต์', select([['Kanit', 'Kanit'], ['Prompt', 'Prompt'], ['Leelawadee UI', 'Leelawadee UI']], l.font, (v) => (l.font = v)));
    field('ขนาด', input('range', l.size, (v) => (l.size = +v), { min: 2, max: 25, step: 0.5 }));
    const row = document.createElement('div'); row.className = 'p-row';
    const col = (label, key) => { const lb = document.createElement('label'); lb.append(label, input('color', l[key], (v) => (l[key] = v))); row.append(lb); };
    col('สี', 'color'); col('ขอบ', 'outline');
    p.append(row);
    field('ขอบหนา', input('range', l.border, (v) => (l.border = +v), { min: 0, max: 25 }));
  }
  if (l.kind === 'color') field('สี', input('color', l.color, (v) => (l.color = v)));
  if (l.kind === 'livesub') liveSubProps(p, l, field, input, select);
  field('ความทึบ', input('range', Math.round(l.opacity * 100), (v) => (l.opacity = +v / 100), { min: 5, max: 100 }));
  if (l.kind !== 'color' && l.kind !== 'text' && l.kind !== 'livesub') {
    const crop = document.createElement('div'); crop.className = 'p-crop';
    [['ครอปซ้าย', 'l'], ['ครอปขวา', 'r'], ['ครอปบน', 't'], ['ครอปล่าง', 'b']].forEach(([label, k]) => {
      const s = document.createElement('span'); s.textContent = label;
      crop.append(s, input('range', Math.round(l.crop[k] * 100), (v) => (l.crop[k] = +v / 100), { min: 0, max: 45 }));
    });
    p.append(crop);
  }
  const row = document.createElement('div'); row.className = 'p-row';
  const act = (text, fn) => { const b = document.createElement('button'); b.className = 'ghost small'; b.textContent = text; b.onclick = () => { fn(); liveLayerChanged(); }; row.append(b); };
  act('⛶ เต็มจอ', () => Object.assign(l, { x: 0, y: 0, w: 1, h: 1 }));
  act('⊡ กลางจอ', () => Object.assign(l, { x: (1 - l.w) / 2, y: (1 - l.h) / 2 }));
  p.append(row);
}

function liveDests() {
  const list = $('liveDests'), c = live.cfg;
  list.textContent = '';
  c.destinations.forEach((d) => {
    const el = $('liveDestTpl').content.firstElementChild.cloneNode(true);
    el.dataset.id = d.id;
    el.classList.toggle('off', !d.enabled);
    const p = Live.PLATFORMS[d.platform] || Live.PLATFORMS.custom;
    el.querySelector('.d-icon').textContent = p.icon;
    el.querySelector('.d-hint').textContent = p.hint;
    const on = el.querySelector('.d-on'), name = el.querySelector('.d-name'), url = el.querySelector('.d-url'), key = el.querySelector('.d-key');
    on.checked = d.enabled; name.value = d.name; url.value = d.url; key.value = d.key;
    const hs = el.querySelector('.d-height');
    (d.vertical ? [[1280, '720×1280'], [1920, '1080×1920']] : Live.HEIGHTS.map((h) => [h, h === 2160 ? '4K (2160p)' : h + 'p'])).forEach(([v, l]) => hs.append(new Option(l, v)));
    hs.value = String(d.height);
    el.querySelector('.d-fps').value = String(d.fps);
    el.querySelector('.d-kbps').value = d.kbps / 1000;
    el.querySelectorAll('.d-shape button').forEach((b) => b.classList.toggle('sel', (b.dataset.v === 'v') === d.vertical));
    const change = (fn) => { fn(); liveSave(); };
    on.onchange = () => {
      if (live.running) {
        invoke('live_toggle', { id: d.id, on: on.checked });
        d.enabled = on.checked;
        el.classList.toggle('off', !d.enabled);
        const s = el.querySelector('.d-state');
        s.textContent = Live.stateText({ kind: on.checked ? 'connecting' : 'off' });
        s.className = 'd-state ' + (on.checked ? 'wait' : 'muted');
        return;
      }
      change(() => { d.enabled = on.checked; el.classList.toggle('off', !d.enabled); });
    };
    name.oninput = () => change(() => (d.name = name.value));
    url.oninput = () => change(() => (d.url = url.value.trim()));
    key.oninput = () => change(() => (d.key = key.value.trim()));
    el.querySelector('.d-reveal').onclick = () => { key.type = key.type === 'password' ? 'text' : 'password'; };
    el.querySelectorAll('.d-shape button').forEach((b) => (b.onclick = async () => {
      d.vertical = b.dataset.v === 'v';
      d.height = d.vertical ? 1920 : Math.min(c.canvas.height, p.maxHeight === 1920 ? 1080 : p.maxHeight);
      await liveKbps(d); liveSave(); liveDests();
    }));
    hs.onchange = async () => { d.height = +hs.value; await liveKbps(d); liveSave(); liveDests(); };
    el.querySelector('.d-fps').onchange = async (e) => { d.fps = +e.target.value; await liveKbps(d); liveSave(); liveDests(); };
    el.querySelector('.d-kbps').onchange = (e) => change(() => (d.kbps = Math.round(Math.max(0.5, +e.target.value || 0.5) * 1000)));
    el.querySelector('.d-del').onclick = () => change(() => { c.destinations = c.destinations.filter((x) => x !== d); liveDests(); });
    list.append(el);
  });
  liveStates(live.lastState);
  liveLock();
}

async function liveKbps(d) {
  const [, kbps] = await invoke('live_defaults', { platform: d.platform, height: d.height, fps: d.fps, vertical: d.vertical });
  d.kbps = kbps;
}

// while live: only the switches of channels that started, the sound and stop stay usable
function liveLock() {
  const busy = live.running;
  document.querySelectorAll('#pageLive .live-right select, #pageLive .live-right .up-seg button, #pageLive [data-add]')
    .forEach((x) => { if (busy) x.disabled = true; });
  if (!busy) liveRenderDisabled();
  $('liveDests').querySelectorAll('.live-dest').forEach((el) => {
    el.querySelectorAll('input:not(.d-on), select, .d-shape button, .d-del').forEach((x) => (x.disabled = busy));
    el.querySelector('.d-on').disabled = busy && !live.startedIds.has(el.dataset.id);
    el.querySelector('.d-on').title = busy && !live.startedIds.has(el.dataset.id) ? 'ช่องที่ไม่ได้เปิดตอนเริ่ม ต้องหยุดไลฟ์แล้วเริ่มใหม่' : 'เปิด/ปิดช่องนี้';
  });
  $('liveGo').textContent = busy ? '⏹ หยุดไลฟ์' : '🔴 เริ่มไลฟ์';
  $('liveGo').classList.toggle('stop', busy);
  $('livePreviewBtn').textContent = live.preview ? '⏸ หยุดดู' : '👁 ดูภาพตัวอย่าง';
  $('livePreviewBtn').disabled = busy;
  $('liveOnAir').classList.toggle('hidden', !busy);
  liveScenesRender();
}

function liveRenderDisabled() {
  document.querySelectorAll('#pageLive .live-right select, #pageLive [data-add], #liveFps button')
    .forEach((x) => (x.disabled = false));
  const c = live.cfg, nv = live.dev ? live.dev.nvenc : true;
  $('liveEnc').querySelector('[data-v=nvenc]').disabled = !nv;
  $('liveEnc').querySelector('[data-v=x264]').disabled = false;
  $('liveHeight').querySelectorAll('button').forEach((b) => { b.disabled = c.canvas.encoder === 'x264' && +b.dataset.v > 1080; });
}

function liveSave() {
  clearTimeout(live.saveTimer);
  live.saveTimer = setTimeout(async () => {
    try { liveWarn(await invoke('live_save_config', { config: live.cfg })); } catch (e) { liveWarn([String(e)]); }
  }, 400);
}

function liveWarn(list) {
  const box = $('liveWarn');
  box.textContent = '';
  (list || []).forEach((w) => { const s = document.createElement('span'); s.textContent = '⚠ ' + w; box.append(s); });
  box.classList.toggle('hidden', !(list || []).length);
  $('liveStats').textContent = live.cfg ? `รวม ${Live.mbps(Live.totalKbps(live.cfg.destinations))} Mbps` : '';
}

function liveNote(text, bad) {
  $('liveNote').textContent = text || '';
  $('liveNote').classList.toggle('hidden', !text);
  $('liveNote').classList.toggle('bad', !!bad);
}

function liveStates(s) {
  if (!s) return;
  (s.dests || []).forEach((d) => {
    const el = $('liveDests').querySelector(`.live-dest[data-id="${CSS.escape(d.id)}"] .d-state`);
    if (!el) return;
    el.textContent = Live.stateText(d.state);
    el.className = 'd-state ' + (d.state.slow ? 'wait' : { live: 'live', failed: 'bad', retrying: 'wait', connecting: 'wait' }[d.state.kind] || 'muted');
  });
  if (!s.running && !s.preview) $('liveDests').querySelectorAll('.d-state').forEach((el) => { el.textContent = ''; el.className = 'd-state muted'; });
}

listen('live-state', (e) => {
  const s = e.payload;
  live.lastState = s;
  $('liveSubText').textContent = (s.running || s.preview) ? Live.subText(s.liveSub) : '';
  const wasRunning = live.running;
  live.running = s.running; live.preview = s.preview;
  if (s.running || s.preview) {
    $('liveStats').textContent = Live.statsText(s, Live.totalKbps(live.cfg.destinations));
  } else {
    liveWarn(null);
    $('livePrev').classList.add('hidden'); $('liveIdle').classList.remove('hidden');
  }
  if (s.error) liveNote(s.error, true);
  else if (s.note) liveNote(s.note);
  if (wasRunning !== live.running || !live.running) liveLock();
  liveStates(s);
  state.liveOn = s.running;
  pushPresence();
});

listen('live-preview', (e) => {
  const img = $('livePrev');
  img.src = 'data:image/jpeg;base64,' + e.payload;
  img.classList.remove('hidden');
  $('liveIdle').classList.add('hidden');
});

listen('live-levels', (e) => {
  const w = (p) => Math.max(0, Math.min(100, (20 * Math.log10(Math.max(p, 1e-6)) + 60) / 60 * 100)) + '%';
  $('liveMicLvl').style.width = w(e.payload.mic);
  $('liveDeskLvl').style.width = w(e.payload.desk);
});

function liveGains() {
  live.cfg.micVolume = live.gains.mic; live.cfg.desktopVolume = live.gains.desk;
  invoke('live_gains', { gains: live.gains });
  liveSave();
}

async function livePreviewToggle(force) {
  const on = force != null ? force : !live.preview;
  liveNote('');
  if (on) { liveSubWords(); try { await invoke('live_preview', { config: live.cfg }); live.preview = true; } catch (e) { liveNote(String(e), true); } }
  else { await invoke('live_stop'); live.preview = false; }
  liveLock();
}

// layout changes restart the preview so it shows them
function liveChanged() {
  liveSave(); liveRender();
  if (live.preview && !live.running) setTimeout(() => livePreviewToggle(true), 450);
}

async function liveGo() {
  if (live.running) {
    if (!(await askModal({ title: 'หยุดไลฟ์ทุกช่อง?', icon: '⏹', ok: 'หยุดไลฟ์', text: 'ทุกช่องที่กำลังไลฟ์จะจบทันที' }))) return;
    await invoke('live_stop');
    live.running = false; liveLock(); liveNote('');
    return;
  }
  const on = live.cfg.destinations.filter((d) => d.enabled);
  if (!on.length) { liveNote('ยังไม่ได้เปิดช่องไหนเลย — เพิ่มปลายทางแล้วติ๊กเปิด', true); return; }
  const missing = on.filter((d) => !d.url || !d.key);
  if (missing.length) { liveNote(`${missing.map((d) => d.name).join(', ')}: ยังไม่ได้ใส่ server URL หรือ stream key`, true); return; }
  clearTimeout(live.saveTimer);
  liveNote('');
  try {
    liveSubWords();
    await invoke('live_start', { config: live.cfg });
    live.running = true;
    live.startedIds = new Set(on.map((d) => d.id));
    live.onAir = JSON.parse(JSON.stringify({ activeScene: live.cfg.activeScene, scenes: live.cfg.scenes }));
    liveLock();
  } catch (e) { liveNote(String(e), true); }
}

// the selected layer's box: drag to move, corner to resize; saved as shares of the picture
(() => {
  const box = $('liveSel');
  box.addEventListener('pointerdown', (e) => {
    const l = liveLayer();
    if (!l || l.locked) return;
    e.preventDefault();
    const scr = $('liveScreen').getBoundingClientRect(), b = box.getBoundingClientRect();
    const resize = e.target.classList.contains('live-cam-size');
    const sx = e.clientX, sy = e.clientY;
    const move = (ev) => {
      const dx = ev.clientX - sx, dy = ev.clientY - sy;
      const px = resize
        ? { left: b.left - scr.left, top: b.top - scr.top, width: b.width + dx, height: b.height + dy }
        : { left: b.left - scr.left + dx, top: b.top - scr.top + dy, width: b.width, height: b.height };
      Object.assign(l, Live.boxToLayer(px, { width: scr.width, height: scr.height }));
      liveSelBox();
    };
    const up = () => { window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up); liveLayerChanged(); };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  });
})();

document.querySelectorAll('#liveAddLayer [data-kind]').forEach((b) => (b.onclick = async () => {
  const kind = b.dataset.kind, opts = {};
  if (kind === 'image' || kind === 'video') {
    const f = await invoke('live_pick_file', { kind });
    if (!f) return;
    opts.path = f;
  }
  if (kind === 'camera' && live.dev && live.dev.cameras[0]) opts.device = live.dev.cameras[0];
  if (kind === 'window' && live.dev && live.dev.windows[0]) opts.title = live.dev.windows[0];
  // one live-subtitle layer per scene: the words go to one place
  const had = kind === 'livesub' && liveScene().layers.find((x) => x.kind === 'livesub');
  if (had) { live.sel = had.id; liveLayersRender(); return; }
  const l = Live.addLayer(liveScene(), kind, opts);
  live.sel = l.id;
  liveLayerChanged();
}));
$('liveSubToggle').onclick = () => {
  live.cfg.liveSubOn = !live.cfg.liveSubOn;
  liveSubButton();
  liveSave();
  if (live.running || live.preview) invoke('live_sub_toggle', { on: live.cfg.liveSubOn });
};
$('liveSceneAdd').onclick = () => {
  const s = Live.newScene(live.cfg, `ฉาก ${live.cfg.scenes.length + 1}`, liveScene());
  live.cfg.activeScene = s.id; // while live: edited here, goes on air with ⤴ ใช้กับไลฟ์
  live.sel = null;
  liveLayerChanged();
};
$('liveSceneRename').onclick = () => {
  const s = liveScene(), tab = $('liveScenes').querySelector('button.sel');
  if (!tab) return;
  const i = document.createElement('input');
  i.value = s.name;
  const done = () => { s.name = i.value.trim() || s.name; liveSave(); liveScenesRender(); };
  i.onkeydown = (e) => { if (e.key === 'Enter') i.blur(); if (e.key === 'Escape') { i.value = s.name; i.blur(); } };
  i.onblur = done;
  tab.replaceWith(i);
  i.focus(); i.select();
};
$('liveSceneDel').onclick = async () => {
  const c = live.cfg, s = liveScene();
  if (c.scenes.length < 2) return;
  if (live.running && live.onAir && live.onAir.activeScene === s.id) { liveNote('ฉากนี้กำลังออกอากาศ — สลับไปฉากอื่นก่อนลบ', true); return; }
  if (!(await askModal({ title: `ลบฉาก "${s.name}"?`, icon: '🗑', ok: 'ลบ', text: 'เลเยอร์ในฉากนี้จะหายไปด้วย' }))) return;
  c.scenes = c.scenes.filter((x) => x !== s);
  c.activeScene = c.scenes[0].id;
  live.sel = null;
  liveLayerChanged();
};
$('liveApply').onclick = liveApply;
$('liveMic').onchange = () => { live.cfg.mic = $('liveMic').value || null; liveSave(); if (live.preview) livePreviewToggle(true); };
$('liveRescan').onclick = async () => { await liveScan(); liveRender(); };
window.addEventListener('resize', () => { if (live.cfg) liveSelBox(); });
$('liveHeight').onclick = (e) => { const b = e.target.closest('button'); if (b && !b.disabled) { live.cfg.canvas.height = +b.dataset.v; liveChanged(); } };
$('liveFps').onclick = (e) => { const b = e.target.closest('button'); if (b) { live.cfg.canvas.fps = +b.dataset.v; liveChanged(); } };
$('liveEnc').onclick = (e) => {
  const b = e.target.closest('button'); if (!b || b.disabled) return;
  live.cfg.canvas.encoder = b.dataset.v;
  if (b.dataset.v === 'x264' && live.cfg.canvas.height > 1080) live.cfg.canvas.height = 1080;
  liveChanged();
};
$('liveMicVol').oninput = (e) => { live.gains.mic = +e.target.value / 100; liveGains(); };
$('liveDeskVol').oninput = (e) => { live.gains.desk = +e.target.value / 100; liveGains(); };
$('liveMicMute').onclick = () => { live.gains.micOn = !live.gains.micOn; liveGains(); liveRender(); };
$('liveDeskMute').onclick = () => { live.gains.deskOn = !live.gains.deskOn; liveGains(); liveRender(); };
document.querySelectorAll('#pageLive [data-add]').forEach((b) => (b.onclick = async () => {
  const platform = b.dataset.add, c = live.cfg;
  const p = Live.PLATFORMS[platform];
  const height = p.vertical ? 1920 : Math.min(c.canvas.height, p.maxHeight);
  const [url, kbps] = await invoke('live_defaults', { platform, height, fps: c.canvas.fps, vertical: p.vertical });
  c.destinations.push(Live.newDest(platform, c.canvas, { url, kbps }, c.destinations));
  liveSave(); liveDests();
  const last = $('liveDests').lastElementChild;
  if (last) (url ? last.querySelector('.d-key') : last.querySelector('.d-url')).focus();
}));
$('livePreviewBtn').onclick = () => livePreviewToggle();
$('liveGo').onclick = liveGo;
$('liveNet').onclick = async () => {
  $('liveNet').disabled = true;
  $('liveNetText').textContent = 'กำลังวัดความเร็วอัปโหลด…';
  try { const [, text] = await invoke('live_net_test', { totalKbps: Live.totalKbps(live.cfg.destinations) }); $('liveNetText').textContent = text; }
  catch (e) { $('liveNetText').textContent = String(e); }
  $('liveNet').disabled = false;
};

// ---------- browser preview without Tauri ----------
function devStub() {
  const handlers = [];
  const upHandlers = [];
  const depsHandlers = [];
  const stemHandlers = [];
  const coverHandlers = [];
  let coverVoices = [
    { id: 'v1-aa', name: 'เสียงของฉัน', image: '', sample: '', created: 3, uses: 4, fav: true, key: 0, kind: 'v2-40k', image_path: null, sample_path: 'demo.mp3' },
    { id: 'v2-bb', name: 'Demo Female', image: '', sample: '', created: 5, uses: 1, fav: false, key: 12, kind: 'v2-48k', image_path: null, sample_path: null },
    { id: 'v3-cc', name: 'ตัวละครเกม', image: '', sample: '', created: 1, uses: 0, fav: false, key: 0, kind: 'v1-40k', image_path: null, sample_path: null },
  ];
  let coverNext = 1, coverPack = false;
  // preview: 20 s tones in place of real stems, so the timeline can play
  const demoTones = [];
  const demoTone = (i) => {
    if (demoTones[i]) return demoTones[i];
    const rate = 8000, n = rate * 20, buf = new DataView(new ArrayBuffer(44 + n * 2));
    const str = (o, s) => [...s].forEach((c, k) => buf.setUint8(o + k, c.charCodeAt(0)));
    str(0, 'RIFF'); buf.setUint32(4, 36 + n * 2, true); str(8, 'WAVEfmt '); buf.setUint32(16, 16, true); buf.setUint16(20, 1, true);
    buf.setUint16(22, 1, true); buf.setUint32(24, rate, true); buf.setUint32(28, rate * 2, true); buf.setUint16(32, 2, true); buf.setUint16(34, 16, true);
    str(36, 'data'); buf.setUint32(40, n * 2, true);
    const f = [220, 110, 55, 330, 440, 660][i % 6];
    for (let k = 0; k < n; k++) buf.setInt16(44 + k * 2, Math.sin((2 * Math.PI * f * k) / rate) * 3000 * (0.5 + 0.5 * Math.sin(k / rate)), true);
    return (demoTones[i] = URL.createObjectURL(new Blob([buf], { type: 'audio/wav' })));
  };
  let stemNext = 1;
  const bgHandlers = [], scaleHandlers = [], ipHandlers = [], subHandlers = [], burnHandlers = [], liveHandlers = { 'live-state': [], 'live-preview': [], 'live-levels': [], 'live-sub-pack': [] };
  let liveCfg = null, liveTimer = 0, liveT0 = 0, liveOn = new Set();
  let subNext = 1, subPack = /sub=ready/.test(location.search);
  let bgNext = 1, bgPasted = 0, bgPack = /bg=ready/.test(location.search), bgChain = Promise.resolve();
  let ipNext = 0, ipPack = /ip=ready/.test(location.search);
  let upNext = 1, upPack = /up=ready/.test(location.search), upChain = Promise.resolve();
  window.__demoSrc = {};
  window.__demoCut = {};
  // preview: a picture with a background (and the same subject alone) drawn on a canvas
  const demoPic = (path, i) => {
    const draw = (withBg) => {
      const c = document.createElement('canvas');
      c.width = 640; c.height = 480;
      const g = c.getContext('2d');
      if (withBg) {
        const sky = g.createLinearGradient(0, 0, 0, 480);
        sky.addColorStop(0, i ? '#6fb1ff' : '#ffd29a'); sky.addColorStop(1, i ? '#d8ecff' : '#ff8f6b');
        g.fillStyle = sky; g.fillRect(0, 0, 640, 480);
        g.fillStyle = i ? '#7cc47f' : '#b0623f'; g.fillRect(0, 360, 640, 120);
      }
      g.fillStyle = i ? '#2d2f3a' : '#ff9a3c';
      if (i) { g.beginPath(); g.ellipse(320, 300, 180, 70, 0, 0, Math.PI * 2); g.fill(); g.fillStyle = '#fff'; g.fillRect(170, 300, 300, 16); }
      else { g.beginPath(); g.arc(320, 290, 120, 0, Math.PI * 2); g.fill(); g.beginPath(); g.moveTo(220, 210); g.lineTo(250, 110); g.lineTo(300, 180); g.moveTo(420, 210); g.lineTo(390, 110); g.lineTo(340, 180); g.fill(); g.fillStyle = '#222'; g.beginPath(); g.arc(280, 270, 12, 0, 7); g.arc(360, 270, 12, 0, 7); g.fill(); }
      return c.toDataURL('image/png');
    };
    window.__demoSrc[path] = draw(true);
    window.__demoCut[path] = draw(false);
    return path;
  };
  let stemPack = /stems=ready/.test(location.search);
  let stubFixed = false;
  let next = 1;
  const stopped = new Set();
  let stubVersion = '2026.12.06';
  const sample = {
    title: 'ตัวอย่างคลิป — ทดสอบหน้าจอ BossKung Downloader', platform: 'YouTube', uploader: 'BossKung',
    duration: 754, thumbnail: '', url: 'https://www.youtube.com/watch?v=demo', key: 'youtube:demo',
    qualities: [
      { label: '2160p60', selector: '315+ba', p: 2160, fps: 60, codec: 'VP9', size: 1.2e9 },
      { label: '1440p60', selector: '308+ba', p: 1440, fps: 60, codec: 'VP9', size: 6.1e8 },
      { label: '1080p60', selector: '299+ba', p: 1080, fps: 60, codec: 'H.264', size: 3.3e8 },
      { label: '1080p30', selector: '137+ba', p: 1080, fps: 30, codec: 'H.264', size: 2.1e8 },
      { label: '720p60', selector: '298+ba', p: 720, fps: 60, codec: 'H.264', size: 1.5e8 },
      { label: '360p30', selector: '18', p: 360, fps: 30, codec: 'H.264', size: 3.2e7 },
    ],
  };
  const fire = (p) => handlers.forEach((h) => h({ payload: p }));
  let stubSettings = { save_dir: 'C:\\Users\\you\\Downloads\\BossKung Downloader', container: 'mp4', audio_format: 'mp3', concurrency: 2, name_template: 'title_quality', notify: true };
  const day = 86400, now = Math.floor(Date.now() / 1000);
  let stubHistory = [
    { key: 'youtube:demo', url: 'https://www.youtube.com/watch?v=demo', title: 'ตัวอย่างคลิป — ทดสอบหน้าจอ BossKung Downloader', platform: 'YouTube', thumbnail: null, file: 'C:\\Users\\you\\Downloads\\BossKung Downloader\\demo [1080p60].mp4', what: '1080p60 · MP4', date: now - 3600, exists: true },
    { key: 'tiktok:1', url: 'https://www.tiktok.com/@a/video/1', title: 'คลิป TikTok เต้น', platform: 'TikTok', thumbnail: null, file: 'C:\\Users\\you\\Downloads\\BossKung Downloader\\tiktok [1080p30].mp4', what: '1080p30 · MP4', date: now - day, exists: true },
    { key: 'youtube:song', url: 'https://www.youtube.com/watch?v=song', title: 'เพลงโปรด (Official MV)', platform: 'YouTube', thumbnail: null, file: 'C:\\Users\\you\\Music\\เพลงโปรด.mp3', what: 'เสียง · MP3 · ตัด 0:30–1:45', date: now - 3 * day, exists: false },
  ];
  const samplePlaylist = {
    title: 'เพลงฮิตประจำสัปดาห์', uploader: 'BossKung', platform: 'YouTube', url: 'https://www.youtube.com/playlist?list=PLdemo',
    entries: Array.from({ length: 12 }, (_, i) => ({ url: 'https://www.youtube.com/watch?v=p' + i, title: `เพลงที่ ${i + 1} — ตัวอย่างชื่อคลิปใน Playlist`, duration: 150 + i * 17, thumbnail: null, key: 'youtube:p' + i })),
  };
  const waiting = [];
  let runningNow = 0;
  function pump() {
    while (runningNow < (stubSettings.concurrency || 2) && waiting.length) {
      const id = waiting.shift();
      if (stopped.has(id)) continue;
      runningNow++;
      let pct = 0;
      const t = setInterval(() => {
        if (stopped.has(id)) { clearInterval(t); runningNow--; pump(); return; }
        pct += 7;
        if (pct < 100) fire({ id, state: 'downloading', percent: pct, downloaded: pct * 3e6, total: 3e8, speed: 8.4e6, eta: (100 - pct) / 2, part: pct > 70 ? 2 : 1 });
        else {
          clearInterval(t);
          fire({ id, state: 'processing', part: 2 });
          setTimeout(() => { fire({ id, state: 'done', file: 'C:\\Users\\you\\Downloads\\BossKung Downloader\\demo [1080p60].mp4' }); runningNow--; pump(); }, 900);
        }
      }, 250);
    }
  }
  return {
    core: {
      invoke: async (cmd, args, opts = {}) => {
        await new Promise((r) => setTimeout(r, 300));
        if (cmd === 'fetch_info') {
          if (!/^https?:/.test(args.url)) throw 'กรุณาวางลิงก์ที่ขึ้นต้นด้วย http:// หรือ https://';
          if (/playlist\?list=/.test(args.url)) return { kind: 'playlist', list: samplePlaylist };
          return {
            kind: 'video', info: /mv/.test(args.url) ? { ...sample, url: args.url, music: { title: 'ทางของฝุ่น', artist: 'Atom ชนกันต์', album: null, year: '2019', cover: null, source: 'metadata', score: null } } : { ...sample, url: args.url },
            seen: /seen/.test(args.url) ? stubHistory[0] : null,
            playlist_url: /[?&]list=PL/.test(args.url) ? 'https://www.youtube.com/playlist?list=PLdemo' : null,
          };
        }
        if (cmd === 'fetch_playlist') return samplePlaylist;
        if (cmd === 'history_list') return stubHistory;
        if (cmd === 'history_remove') { stubHistory = stubHistory.filter((h) => h.file !== args.file); return; }
        if (cmd === 'history_clear') { stubHistory = []; return; }
        if (cmd === 'save_settings') { stubSettings = args.value; return; }
        // preview: a link containing "mv" names its song; others are fingerprinted (found unless "nomatch")
        if (cmd === 'identify_song') {
          await new Promise((r) => setTimeout(r, 1500));
          if (/nomatch/.test(args.url)) return null;
          return { title: 'Blinding Lights', artist: 'The Weeknd', album: 'After Hours', year: null, cover: null, source: 'fingerprint', score: 94 };
        }
        if (cmd === 'open_song_search') { window.__songSearch = args; return; }
        // preview: แยกเสียง - first use downloads the pack, then a fake split with a working mixer
        if (cmd === 'stem_peaks') { await new Promise((r) => setTimeout(r, 400)); const k = demoTones.indexOf(args.path); return Array.from({ length: 1200 }, (_, i) => Math.abs(Math.sin(i / (9 + k * 4))) * (0.3 + 0.7 * Math.abs(Math.sin(i / 160 + k)))); }
        if (cmd === 'stems_export') { await new Promise((r) => setTimeout(r, 900)); window.__export = args.req; return args.req.dir + '\\' + args.req.title + (args.req.mode === 'mix' ? ' (มิกซ์).' + args.req.format : ' (แยกเสียง)'); }
        if (cmd === 'stems_discard') { (window.__discarded = window.__discarded || []).push(args.folder); return; }
        if (cmd === 'voices_list') return coverVoices.map((v) => ({ ...v }));
        if (cmd === 'voice_update') { const v = coverVoices.find((x) => x.id === args.id); if (args.fav != null) v.fav = args.fav; if (args.name) v.name = args.name; return { ...v }; }
        if (cmd === 'voice_delete') { coverVoices = coverVoices.filter((x) => x.id !== args.id); return; }
        if (cmd === 'voice_import') {
          if (/bad/i.test(args.pth)) throw 'ไฟล์นี้ไม่ใช่โมเดลเสียง RVC (.pth)';
          const v = { id: 'v9-' + Date.now(), name: args.name || 'เสียงใหม่', created: Date.now(), uses: 0, fav: false, key: 0, kind: 'v2-40k', image_path: null, sample_path: null };
          coverVoices.push(v); return { ...v };
        }
        if (cmd === 'cover_pick') return args.kind === 'pth' ? 'C:\\Models\\MyVoice_e300.pth' : args.kind === 'image' ? 'C:\\Pics\\me.png' : 'C:\\Users\\you\\Music\\เพลงตัวอย่าง.mp3';
        if (cmd === 'cover_song_key') return /ไม่รู้คีย์/.test(args.path) ? null : { tonic: 7, minor: false, confidence: 0.2 };
        if (cmd === 'cover_fx_preview') { const v = coverVoices.find((x) => x.id === args.voice); if (!v || !v.sample_path) throw 'ยังไม่มีตัวอย่างของเสียงนี้'; return v.sample_path; }
        if (cmd === 'cover_missing') return coverPack ? 0 : 560 << 20;
        if (cmd === 'cover_cancel') { stopped.add('c' + args.id); return; }
        if (cmd === 'cover_start') {
          const id = coverNext++;
          coverPack = true;
          const fire = (p) => coverHandlers.forEach((h) => h({ payload: { id, ...p } }));
          const v = coverVoices.find((x) => x.id === args.req.voice);
          setTimeout(async () => {
            const steps = [['pack', 100], ['fetching', 100], ['decoding'], ['separating', 100], ['content'], ['pitch'], ['voice', 100], ['mixing']];
            for (const [st, n] of steps) {
              for (let i = 0; i <= (n || 0); i += 25) {
                if (stopped.has('c' + id)) { fire({ state: 'cancelled' }); return; }
                fire({ state: st, percent: n ? i : null, device: st === 'separating' ? 'Gpu' : null, title: 'เพลงตัวอย่าง', voice: v.name, key: st === 'pack' || st === 'fetching' ? null : { tonic: 9, minor: true } });
                await new Promise((r) => setTimeout(r, 120));
              }
            }
            v.uses++; v.key = args.req.key; v.range = args.req.range;
            fire({ state: 'done', percent: 100, title: 'เพลงตัวอย่าง', voice: v.name, cover: 'C:\\Downloads\\AI Cover\\เพลงตัวอย่าง (AI Cover - ' + v.name + ').mp3' });
          }, 50);
          return id;
        }
        if (cmd === 'stems_missing') return stemPack ? 0 : args.mode === 'six' ? 150 << 20 : 200 << 20;
        if (cmd === 'pick_audio_file') return 'C:\\Users\\you\\Music\\เพลงตัวอย่าง.mp3';
        if (cmd === 'stems_cancel') { stopped.add('s' + args.id); return; }
        if (cmd === 'stems_start') {
          const id = stemNext++;
          const fireS = (p) => stemHandlers.forEach((h) => h({ payload: { id, ...p } }));
          const files = { two: [['vocals', 'เสียงร้อง'], ['no_vocals', 'ดนตรี (ไม่มีเสียงร้อง)']], four: [['vocals', 'เสียงร้อง'], ['drums', 'กลอง'], ['bass', 'เบส'], ['other', 'อื่น ๆ']], six: [['vocals', 'เสียงร้อง'], ['drums', 'กลอง'], ['bass', 'เบส'], ['guitar', 'กีตาร์'], ['piano', 'เปียโน'], ['other', 'อื่น ๆ']] }[args.req.mode];
          setTimeout(async () => {
            fireS({ state: 'queued' });
            const steps = [];
            if (!stemPack) for (let p = 0; p <= 100; p += 20) steps.push({ state: 'pack', percent: p });
            if (/^http/.test(args.req.source)) for (let p = 0; p <= 100; p += 25) steps.push({ state: 'fetching', percent: p });
            steps.push({ state: 'decoding' });
            for (let p = 0; p <= 100; p += 12.5) steps.push({ state: 'separating', percent: p, device: 'Gpu', eta: Math.round((100 - p) / 6) });
            for (const s of steps) { if (stopped.has('s' + id)) return fireS({ state: 'cancelled' }); fireS(s); await new Promise((r) => setTimeout(r, 300)); }
            stemPack = true;
            const folder = 'C:\\Temp\\BossKung Downloader - แยกเสียง\\เพลงตัวอย่าง (แยกเสียง)';
            fireS({ state: 'done', title: 'เพลงตัวอย่าง', percent: 100, folder, files: files.map(([name, label], i) => ({ name, label, path: demoTone(i) })) });
          }, 0);
          return id;
        }
        // preview: ตัดพื้นหลัง - drawn pictures and a drawn "cut" result
        if (cmd === 'bg_missing') return bgPack ? 0 : 110 << 20;
        if (cmd === 'pick_images') return ['C:\\Users\\you\\Pictures\\แมวส้ม.jpg', 'C:\\Users\\you\\Pictures\\รองเท้า.png'].map((p, i) => demoPic(p, i));
        if (cmd === 'bg_paste') { const n = ++bgPasted, p = `C:\\Temp\\BossKung Downloader - ตัดพื้นหลัง\\รูปที่วาง ${n}.png`; window.__demoSrc[p] = URL.createObjectURL(new Blob([args])); return p; }
        if (cmd === 'bg_export') { window.__bgExport = args; return args.items.map((it) => args.dir + '\\' + it.name + ' (ตัดพื้นหลัง).png'); }
        if (cmd === 'ip_missing') return ipPack ? 0 : 208056461;
        if (cmd === 'ip_open' || cmd === 'ip_discard') return;
        if (cmd === 'ip_save') return `${args.dir}\\${args.name} (ลบสิ่งของ).${args.ext}`;
        if (cmd === 'ip_erase') {
          if (!ipPack) { for (let p = 0; p <= 100; p += 20) { ipHandlers.forEach((h) => h({ payload: p })); await new Promise((r) => setTimeout(r, 150)); } ipPack = true; }
          await new Promise((r) => setTimeout(r, 700));
          const src = new URL(decodeURIComponent(opts.headers['x-src']) in window.__demoSrc ? window.__demoSrc[decodeURIComponent(opts.headers['x-src'])] : decodeURIComponent(opts.headers['x-src']), location.href).href;
          const img = await createImageBitmap(await (await fetch(src)).blob());
          const m = await createImageBitmap(new Blob([args]));
          const c = new OffscreenCanvas(img.width, img.height), x = c.getContext('2d');
          x.drawImage(img, 0, 0);
          const blur = new OffscreenCanvas(img.width, img.height), bx = blur.getContext('2d');
          bx.filter = 'blur(18px)'; bx.drawImage(img, 0, 0);
          const mk = new OffscreenCanvas(img.width, img.height), mx = mk.getContext('2d');
          mx.drawImage(m, 0, 0, img.width, img.height);
          const md = mx.getImageData(0, 0, img.width, img.height), bd = bx.getImageData(0, 0, img.width, img.height), od = x.getImageData(0, 0, img.width, img.height);
          for (let i = 0; i < od.data.length; i += 4) if (md.data[i] > 127) for (let k = 0; k < 3; k++) od.data[i + k] = bd.data[i + k];
          x.putImageData(od, 0, 0);
          const out = `C:\\Temp\\ลบสิ่งของ\\${++ipNext}.png`;
          window.__demoSrc[out] = URL.createObjectURL(await c.convertToBlob({ type: 'image/png' }));
          window.__ipMask = { bytes: args.byteLength, w: m.width, h: m.height };
          return { out, device: 'Gpu', spots: 1 };
        }
        if (cmd === 'up_missing') return upPack ? 0 : (args.kind === 'anime' ? 1253073 : 2444914) + 36e6;
        if (cmd === 'up_cancel') { stopped.add('u' + args.id); return; }
        if (cmd === 'up_discard') return;
        if (cmd === 'up_export') return args.items.map((it) => `${args.dir}\\${it.name} (ขยาย ${it.scale}x).png`);
        if (cmd.startsWith('live_')) {
          const fireL = (n, p) => liveHandlers[n].forEach((h) => h({ payload: p }));
          const stopL = () => { clearInterval(liveTimer); liveTimer = 0; fireL('live-state', { running: false, preview: false, encoderFps: 0, dropped: 0, dests: [], note: null, error: null }); };
          const run = (c, preview) => {
            clearInterval(liveTimer);
            liveT0 = Date.now();
            liveOn = new Set(c.destinations.filter((d) => d.enabled).map((d) => d.id));
            const cv = document.createElement('canvas'); cv.width = 640; cv.height = 360; const x = cv.getContext('2d');
            let n = 0;
            liveTimer = setInterval(() => {
              n++;
              x.fillStyle = `hsl(${(n * 3) % 360},45%,22%)`; x.fillRect(0, 0, 640, 360);
              x.fillStyle = '#fff'; x.font = 'bold 28px sans-serif'; x.fillText(preview ? 'ภาพตัวอย่าง (เดโม)' : 'กำลังไลฟ์ (เดโม)', 30, 60);
              x.font = '18px monospace'; x.fillText(new Date().toLocaleTimeString(), 30, 100);
              fireL('live-preview', cv.toDataURL('image/jpeg', 0.6).split(',')[1]);
              fireL('live-levels', { mic: Math.abs(Math.sin(n / 3)) * 0.6, desk: Math.abs(Math.sin(n / 7)) * 0.4 });
              if (n % 10 === 0) {
                const secs = Math.floor((Date.now() - liveT0) / 1000);
                fireL('live-state', {
                  running: !preview, preview, encoderFps: 60, dropped: 0, note: null, error: null,
                  liveSub: c.scenes && c.scenes.some((s) => s.layers.some((l) => l.kind === 'livesub')) ? { on: window.__liveSubOn ?? c.liveSubOn !== false, ready: secs > 1, lag: secs > 3 ? 2.6 : 0, gpu: true, note: null } : null,
                  dests: preview ? [] : c.destinations.filter((d) => d.enabled).map((d) => ({ id: d.id, state: !liveOn.has(d.id) ? { kind: 'off' } : d.key.includes('bad') ? { kind: 'failed', reason: 'stream key ไม่ถูก หรือหมดอายุ — ขอ key ใหม่แล้วใส่อีกครั้ง' } : secs < 2 ? { kind: 'connecting' } : { kind: 'live', kbps: d.kbps - 50, secs } })),
                });
              }
            }, 100);
          };
          if (cmd === 'live_devices') return { monitors: [[0, 'จอ 1 · 1920×1080'], [1, 'จอ 2 · 3840×2160']], windows: ['Minecraft', 'Google Chrome', 'OBS'], cameras: ['Logitech C920'], mics: ['Microphone (Maono)', 'Headset'], nvenc: !/nvenc=0/.test(location.search) };
          if (cmd === 'live_get_config') {
            liveCfg = liveCfg || {
              scenes: [{ id: 'scene-1', name: 'ฉากหลัก', layers: [{ id: 'layer-1', name: 'จอ 1', kind: 'screen', monitor: 0, visible: true, locked: false, x: 0, y: 0, w: 1, h: 1, crop: { l: 0, t: 0, r: 0, b: 0 }, opacity: 1 }] }],
              activeScene: 'scene-1', canvas: { height: 1080, fps: 60, encoder: 'nvenc' }, mic: null, micVolume: 1, desktopVolume: 1, destinations: [], liveSubOn: true, liveSubWords: '',
            };
            return [JSON.parse(JSON.stringify(liveCfg)), []];
          }
          if (cmd === 'live_save_config') {
            liveCfg = JSON.parse(JSON.stringify(args.config));
            const w = [];
            liveCfg.destinations.filter((d) => d.enabled).forEach((d) => {
              if (d.platform === 'facebook' && d.height > 1080) w.push(`${d.name} · Facebook: รับสูงสุด 1080p และ 9 Mbps (ตั้งไว้ ${d.height}p)`);
              if (!d.url) w.push(`${d.name}: ยังไม่ได้ใส่ server URL`);
              if (!d.key) w.push(`${d.name}: ยังไม่ได้ใส่ stream key`);
            });
            window.__liveSaved = liveCfg;
            return w;
          }
          if (cmd === 'live_defaults') {
            const url = { youtube: 'rtmp://a.rtmp.youtube.com/live2', facebook: 'rtmps://live-api-s.facebook.com:443/rtmp/' }[args.platform] || '';
            const k = args.vertical ? 6000 : args.height >= 2160 ? (args.fps > 30 ? 35000 : 25000) : args.height >= 1440 ? (args.fps > 30 ? 18000 : 13000) : args.height >= 1080 ? (args.fps > 30 ? 9000 : 6000) : (args.fps > 30 ? 6000 : 4000);
            return [url, k];
          }
          if (cmd === 'live_preview') { run(args.config, true); return; }
          if (cmd === 'live_start') { window.__liveStarted = args.config; run(args.config, false); return; }
          if (cmd === 'live_stop') { stopL(); return; }
          if (cmd === 'live_apply') { window.__liveApplied = JSON.parse(JSON.stringify(args.config)); return; }
          if (cmd === 'live_sub_toggle') { window.__liveSubOn = args.on; return; }
          if (cmd === 'live_sub_missing') return /subpack=0/.test(location.search) ? 0 : (window.__liveSubPack ? 0 : 45009408);
          if (cmd === 'live_sub_prepare') { for (const p of [0, 40, 80, 100]) { fireL('live-sub-pack', p); await new Promise((r) => setTimeout(r, 200)); } window.__liveSubPack = true; return; }
          if (cmd === 'live_pick_file') return args.kind === 'video' ? 'C:\\demo\\loop.mp4' : 'C:\\demo\\logo.png';
          if (cmd === 'live_gains') { window.__liveGains = args.gains; return; }
          if (cmd === 'live_toggle') { if (args.on) liveOn.add(args.id); else liveOn.delete(args.id); return; }
          if (cmd === 'live_status') return { running: !!liveTimer, preview: false, encoderFps: 0, dropped: 0, dests: [], note: null, error: null };
          if (cmd === 'live_net_test') { await new Promise((r) => setTimeout(r, 800)); return [42000, `เน็ตอัปโหลด 42 Mbps — พอสำหรับทุกช่องที่เปิด (รวม ${Math.round(args.totalKbps / 1000)} Mbps)`]; }
        }
        if (cmd === 'sub_missing') return subPack ? 0 : 1125183131;
        if (cmd === 'sub_open') { window.__demoSrc[args.path] = demoTone(3); return; }
        if (cmd === 'sub_cancel') { stopped.add('s' + args.id); return; }
        if (cmd === 'sub_preview') return null;
        if (cmd === 'sub_burn_cancel') { stopped.add('b' + args.id); return; }
        if (cmd === 'sub_burn') {
          const id = subNext++;
          window.__demoAss = args.ass;
          const fireB = (p) => burnHandlers.forEach((h) => h({ payload: { id, ...p } }));
          setTimeout(async () => {
            for (let p = 0; p < 100; p += 25) {
              if (stopped.has('b' + id)) return fireB({ state: 'cancelled' });
              fireB({ state: 'working', pct: p, encoder: 'NVENC' });
              await new Promise((r) => setTimeout(r, 250));
            }
            fireB({ state: 'done', pct: 100, out: args.path.replace(/[^\\]*$/, '') + args.name + (args.alpha ? ' (ซับ พื้นใส).mov' : ' (ซับ).mp4'), encoder: args.alpha ? 'alpha' : 'NVENC' });
          }, 0);
          return id;
        }
        if (cmd === 'sub_save_srt') { await new Promise((r) => setTimeout(r, 200)); window.__demoSrt = args.text; return args.dir + '\\' + args.name + '.srt'; }
        if (cmd === 'sub_start') {
          const id = subNext++;
          const fireS = (p) => subHandlers.forEach((h) => h({ payload: { id, ...p } }));
          setTimeout(async () => {
            fireS({ state: 'queued' });
            if (!subPack) for (let p = 0; p <= 100; p += 20) { fireS({ state: 'pack', pct: p }); await new Promise((r) => setTimeout(r, 200)); }
            subPack = true;
            fireS({ state: 'audio' });
            await new Promise((r) => setTimeout(r, 300));
            for (let p = 0; p <= 100; p += 20) {
              if (stopped.has('s' + id)) return fireS({ state: 'cancelled' });
              fireS({ state: 'working', pct: p, device: 'Gpu', duration: 20 });
              await new Promise((r) => setTimeout(r, 200));
            }
            // Thai speech as the transcriber gives it: a letter or two per piece, a pause at each space
            const said = 'สวัสดีครับ วันนี้เราจะมาลองตัดคลิปกัน ขั้นแรกให้เปิดโปรแกรมพรีเมียร์ขึ้นมาก่อน จากนั้นกดปุ่มหาช่วงเงียบแล้วกดตัดเลย ง่ายมากครับ';
            const pieces = [];
            let at = 0.4;
            for (const phrase of said.split(' ')) {
              for (let k = 0; k < phrase.length; k += 2) { pieces.push({ s: at, e: at + 0.12, w: phrase.slice(k, k + 2) }); at += 0.12; }
              at += 0.7;
            }
            fireS({ state: 'done', pct: 100, device: 'Gpu', duration: 20, pieces });
          }, 0);
          return id;
        }
        if (cmd === 'up_start') {
          const id = upNext++;
          const fireU = (p) => scaleHandlers.forEach((h) => h({ payload: { id, ...p } }));
          upChain = upChain.then(async () => {
            fireU({ state: 'queued' });
            if (!upPack) for (let p = 0; p <= 100; p += 25) { fireU({ state: 'pack', pct: p }); await new Promise((r) => setTimeout(r, 200)); }
            upPack = true;
            const size = [640, 480, 640 * args.scale, 480 * args.scale];
            for (let p = 0; p <= 100; p += 10) {
              if (stopped.has('u' + id)) return fireU({ state: 'cancelled' });
              fireU({ state: 'working', pct: p, device: 'Gpu', size });
              await new Promise((r) => setTimeout(r, 180));
            }
            const out = args.path + '.up.png';
            window.__demoSrc[out] = window.__demoUp ? window.__demoUp(window.__demoSrc[args.path]) : window.__demoSrc[args.path];
            fireU({ state: 'done', pct: 100, device: 'Gpu', out, size });
          });
          return id;
        }
        if (cmd === 'bg_read') { const u = window.__demoSrc[args.path]; if (!u) throw 'ไม่พบรูป'; return (await fetch(u)).arrayBuffer(); }
        if (cmd === 'bg_save_edited') { window.__edSave = { bytes: args.byteLength }; return stubSettings.save_dir + '\\รูป (แต่งพื้นหลัง).png'; }
        if (cmd === 'bg_discard') { (window.__bgDiscarded = window.__bgDiscarded || []).push(args.file); return; }
        if (cmd === 'bg_cancel') { stopped.add('b' + args.id); return; }
        if (cmd === 'bg_start') {
          const id = bgNext++;
          const fireB = (p) => bgHandlers.forEach((h) => h({ payload: { id, ...p } }));
          bgChain = bgChain.then(async () => {
            fireB({ state: 'queued' });
            if (!bgPack) for (let p = 0; p <= 100; p += 25) { fireB({ state: 'pack', pct: p }); await new Promise((r) => setTimeout(r, 250)); }
            bgPack = true;
            if (stopped.has('b' + id)) return fireB({ state: 'cancelled' });
            fireB({ state: 'working' });
            await new Promise((r) => setTimeout(r, /scan/.test(location.search) ? 60000 : 4000));
            const out = args.path + '.cut.png';
            window.__demoSrc[out] = window.__demoCut[args.path] || window.__demoSrc[args.path];
            fireB({ state: 'done', device: 'Gpu', out, width: 1600, height: 1200 });
          });
          return id;
        }
        if (cmd === 'set_presence') { window.__presence = args.status; return; } // preview: inspect what Discord would show
        if (cmd === 'get_settings') return { ...stubSettings };
        // preview: the startup check "finds" a newer version once, so the modal can be seen
        if (cmd === 'tool_status') return { ytdlp_version: stubVersion, ffmpeg: true, missing: /deps=missing/.test(location.search) && !stubFixed ? 2 : 0 };
        if (cmd === 'update_ytdlp') { stubVersion = '2026.12.20'; return 'Updated yt-dlp to stable@2026.12.20'; }
        if (cmd === 'start_download') {
          // preview: runs at most `concurrency` jobs at once, like the real queue
          const id = next++;
          setTimeout(() => fire({ id, state: 'queued' }), 0);
          waiting.push(id);
          setTimeout(pump, 10);
          return id;
        }
        if (cmd === 'cancel_download') { stopped.add(args.id); fire({ id: args.id, state: 'cancelled' }); return; }
        if (cmd === 'app_version') return '1.0.0';
        // preview: ?deps=missing pretends Deno and FFmpeg are gone
        if (cmd === 'deps_status') {
          const gone = /deps=missing/.test(location.search) && !stubFixed;
          return [
            { id: 'ytdlp', name: 'yt-dlp', desc: 'ตัวโหลดวิดีโอจากเว็บต่าง ๆ', ok: true, version: stubVersion, fixable: true, size: 18 << 20 },
            { id: 'ffmpeg', name: 'FFmpeg', desc: 'รวมภาพกับเสียง แปลงเป็น MP3/WAV', ok: !gone, version: gone ? null : '9.1', fixable: true, size: 114 << 20 },
            { id: 'deno', name: 'Deno', desc: 'จำเป็นสำหรับโหลดจาก YouTube', ok: !gone, version: gone ? null : '2.9.9', fixable: true, size: 43 << 20 },
            { id: 'webview2', name: 'WebView2', desc: 'ใช้แสดงหน้าจอโปรแกรม (มากับ Windows)', ok: true, version: '158.0', fixable: false, size: 0 },
          ];
        }
        if (cmd === 'install_deps') {
          for (const id of args.ids) {
            const total = id === 'ffmpeg' ? 114 << 20 : 43 << 20;
            for (let d = 0; d <= total; d += total / 8) { depsHandlers.forEach((h) => h({ payload: { id, stage: 'download', done: d, total } })); await new Promise((r) => setTimeout(r, 200)); }
            depsHandlers.forEach((h) => h({ payload: { id, stage: 'verify', done: 0, total: 0 } }));
            await new Promise((r) => setTimeout(r, 400));
          }
          stubFixed = true;
          return null;
        }
        // preview: ?appupdate=1 pretends a new release exists
        if (cmd === 'check_app_update') return /appupdate=1/.test(location.search) ? { version: '1.2.0', notes: '', url: '', size: 6.6e7, published: '2026-12-12', changes: ['แสดงรายการ "มีอะไรใหม่" ตอนอัปเดต', 'ย้ายปุ่มบนแถบหัวเข้าเมนู Hamburger (☰)', 'แก้ชื่อไฟล์ภาษาไทยหายตอนโหลด MP3'] } : null;
        if (cmd === 'download_app_update') {
          for (let d = 0; d <= 6.6e7; d += 6.6e6) { upHandlers.forEach((h) => h({ payload: { done: d, total: 6.6e7 } })); await new Promise((r) => setTimeout(r, 250)); }
          return 'C:\\temp\\setup.exe';
        }
        if (cmd === 'install_app_update') return new Promise(() => {});
        return null;
      },
    },
    event: { listen: async (n, h) => { if (n.startsWith('tauri://')) return () => {}; (n === 'app-update' ? upHandlers : n === 'deps' ? depsHandlers : n === 'stem-job' ? stemHandlers : n === 'cover-job' ? coverHandlers : n === 'bg-job' ? bgHandlers : n === 'up-job' ? scaleHandlers : n === 'ip-pack' ? ipHandlers : n === 'sub-job' ? subHandlers : n === 'sub-burn' ? burnHandlers : liveHandlers[n] ? liveHandlers[n] : handlers).push(h); return () => {}; } },
  };
}
