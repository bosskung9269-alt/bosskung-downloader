'use strict';
// BossKung Downloader UI. Talks to the Rust side through Tauri commands and the "job" event.

const T = window.__TAURI__ || devStub();
const invoke = T.core.invoke;
const listen = T.event.listen;

const $ = (id) => document.getElementById(id);
const state = {
  info: null,      // VideoInfo from fetch_info
  choice: null,    // { selector, label, audioOnly }
  settings: { save_dir: '', container: 'mp4', audio_format: 'mp3' },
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
  $('loading').classList.remove('hidden');
  $('fetchBtn').disabled = true;
  try {
    const info = await invoke('fetch_info', { url });
    state.info = info;
    renderInfo(info);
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
  $('infoCard').classList.remove('hidden');
}

function select(btn) {
  document.querySelectorAll('.q.sel').forEach((x) => x.classList.remove('sel'));
  btn.classList.add('sel');
  state.choice = btn._choice;
  fillFormats(state.choice.audioOnly);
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
  saveSettings();
}

// ---------- queue ----------
async function startDownload() {
  if (!state.info || !state.choice) return;
  const c = state.choice;
  const req = {
    url: state.info.url || $('url').value.trim(),
    selector: c.selector,
    label: c.label,
    audio_only: c.audioOnly,
    container: currentFormat(),
    dir: state.settings.save_dir,
  };
  const btn = $('downloadBtn');
  btn.disabled = true;
  try {
    const id = await invoke('start_download', { req });
    const fmt = req.container.toUpperCase();
    addJob(id, state.info, c.audioOnly ? 'เสียง · ' + fmt : (c.label || 'ดีที่สุด') + ' · ' + fmt, c.audioOnly ? fmt : '');
    $('url').value = '';
    $('infoCard').classList.add('hidden');
    $('url').focus();
  } catch (err) {
    alert(String(err));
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
  const j = { el, file: null, audioOnly: !!audioFmt, audioFmt };
  fillJobHead(j, info, what, audioFmt);
  el.querySelector('.act-cancel').onclick = () => invoke('cancel_download', { id });
  el.querySelector('.act-open').onclick = () => invoke('open_in_explorer', { path: j.file || state.settings.save_dir });
  el.querySelector('.act-remove').onclick = () => { el.remove(); state.jobs.delete(id); refreshEmpty(); };
  state.jobs.set(id, j);
  $('queue').prepend(el);
  setJobState(j, { state: 'queued' });
  refreshEmpty();
}

function fillJobHead(j, info, what, audioFmt) {
  if (!info) return;
  j.audioOnly = !!audioFmt;
  j.audioFmt = audioFmt;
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
      status.textContent = j.audioOnly ? `กำลังแปลงเป็น ${j.audioFmt || 'ไฟล์เสียง'}…` : 'กำลังรวมภาพกับเสียง…';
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
  setJobState(j, ev);
}

// ---------- yt-dlp status / update ----------
// Returns the yt-dlp version, or null when it is missing.
async function checkTools() {
  try {
    const s = await invoke('tool_status');
    if (!s.ytdlp_version) $('toolStatus').textContent = '⚠ ไม่พบ yt-dlp';
    else if (!s.ffmpeg) $('toolStatus').textContent = `yt-dlp ${s.ytdlp_version} · ⚠ ไม่พบ ffmpeg (โหลด 1080p+ ไม่ได้)`;
    else $('toolStatus').textContent = `yt-dlp ${s.ytdlp_version}`;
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
    if (up) return await applyAppUpdate(up);
    if (!silent) showModal('เป็นเวอร์ชันล่าสุดแล้ว', 'BossKung Downloader ของคุณเป็นเวอร์ชันล่าสุด', 'v' + (await invoke('app_version')));
  } catch (e) {
    if (!silent) showModal('ตรวจหาอัปเดตไม่สำเร็จ', 'ตรวจสอบการเชื่อมต่ออินเทอร์เน็ตแล้วลองใหม่อีกครั้ง', String(e), true);
  } finally {
    if (!appUpdating) btn.disabled = false;
  }
}

async function applyAppUpdate(up) {
  const current = await invoke('app_version');
  showModal('ตรวจพบเวอร์ชันใหม่', 'จะทำการอัปเดตทันที โปรแกรมจะปิดและเปิดขึ้นมาใหม่เองเมื่อเสร็จ', `v${current} → v${up.version}`);
  appUpdating = true; // from here on no other modal may replace this one
  const changes = up.changes || [];
  const shownAt = Date.now();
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
    // leave the "มีอะไรใหม่" list on screen long enough to read before the app closes
    const readFor = changes.length ? 2500 + changes.length * 1200 : 0;
    const left = shownAt + readFor - Date.now();
    if (left > 0) await new Promise((r) => setTimeout(r, left));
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
function showModal(title, text, detail, isError) {
  if (appUpdating) return;
  $('modalTitle').textContent = title;
  $('modalText').textContent = text;
  $('modalDetail').textContent = detail || '';
  $('modalDetail').classList.toggle('hidden', !detail);
  $('modalIcon').textContent = isError ? '!' : '✓';
  $('modalIcon').classList.remove('up');
  $('modalOk').classList.remove('hidden');
  $('modalProgress').classList.add('hidden');
  $('modalChanges').classList.add('hidden');
  $('modal').classList.toggle('err', !!isError);
  $('modal').classList.remove('hidden');
  $('modalOk').focus();
}
// the update modal cannot be dismissed while it is working
function hideModal() { if (!appUpdating) $('modal').classList.add('hidden'); }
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
// a dot on the menu button when a tool is missing, since the status now lives inside the menu
new MutationObserver(() => $('menuDot').classList.toggle('hidden', !$('toolStatus').textContent.includes('⚠')))
  .observe($('toolStatus'), { childList: true, characterData: true, subtree: true });

listen('job', (e) => onJobEvent(e.payload));
loadSettings();
invoke('app_version').then((v) => { if (v) $('appVersion').textContent = 'v' + v; }).catch(() => {});
checkTools().then((v) => { if (v) updateYtdlp(true, v); });
setTimeout(() => checkAppUpdate(true), 3000);
$('url').focus();

// ---------- browser preview without Tauri ----------
function devStub() {
  const handlers = [];
  const upHandlers = [];
  let next = 1;
  const stopped = new Set();
  let stubVersion = '2026.12.06';
  const sample = {
    title: 'ตัวอย่างคลิป — ทดสอบหน้าจอ BossKung Downloader', platform: 'YouTube', uploader: 'BossKung',
    duration: 754, thumbnail: '', url: 'https://www.youtube.com/watch?v=demo',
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
  return {
    core: {
      invoke: async (cmd, args) => {
        await new Promise((r) => setTimeout(r, 300));
        if (cmd === 'fetch_info') {
          if (!/^https?:/.test(args.url)) throw 'กรุณาวางลิงก์ที่ขึ้นต้นด้วย http:// หรือ https://';
          return sample;
        }
        if (cmd === 'get_settings') return { save_dir: 'C:\\Users\\you\\Downloads\\BossKung Downloader', container: 'mp4', audio_format: 'mp3' };
        // preview: the startup check "finds" a newer version once, so the modal can be seen
        if (cmd === 'tool_status') return { ytdlp_version: stubVersion, ffmpeg: true };
        if (cmd === 'update_ytdlp') { stubVersion = '2026.12.20'; return 'Updated yt-dlp to stable@2026.12.20'; }
        if (cmd === 'start_download') {
          const id = next++;
          setTimeout(() => fire({ id, state: 'queued' }), 0);
          let pct = 0;
          const t = setInterval(() => {
            if (stopped.has(id)) return clearInterval(t);
            pct += 7;
            if (pct < 100) fire({ id, state: 'downloading', percent: pct, downloaded: pct * 3e6, total: 3e8, speed: 8.4e6, eta: (100 - pct) / 2, part: pct > 70 ? 2 : 1 });
            else { clearInterval(t); fire({ id, state: 'processing', part: 2 }); setTimeout(() => fire({ id, state: 'done', file: 'C:\\Users\\you\\Downloads\\BossKung Downloader\\demo [1080p60].mp4' }), 900); }
          }, 250);
          return id;
        }
        if (cmd === 'cancel_download') { stopped.add(args.id); fire({ id: args.id, state: 'cancelled' }); return; }
        if (cmd === 'app_version') return '1.0.0';
        // preview: ?appupdate=1 pretends a new release exists
        if (cmd === 'check_app_update') return /appupdate=1/.test(location.search) ? { version: '1.2.0', notes: '', url: '', size: 6.6e7, changes: ['แสดงรายการ "มีอะไรใหม่" ตอนอัปเดต', 'ย้ายปุ่มบนแถบหัวเข้าเมนู Hamburger (☰)', 'แก้ชื่อไฟล์ภาษาไทยหายตอนโหลด MP3'] } : null;
        if (cmd === 'download_app_update') {
          for (let d = 0; d <= 6.6e7; d += 6.6e6) { upHandlers.forEach((h) => h({ payload: { done: d, total: 6.6e7 } })); await new Promise((r) => setTimeout(r, 250)); }
          return 'C:\\temp\\setup.exe';
        }
        if (cmd === 'install_app_update') return new Promise(() => {});
        return null;
      },
    },
    event: { listen: async (n, h) => { (n === 'app-update' ? upHandlers : handlers).push(h); return () => {}; } },
  };
}
