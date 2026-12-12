'use strict';
// BossKung Downloader Setup UI.
const T = window.__TAURI__ || devStub();
const invoke = T.core.invoke;
const $ = (id) => document.getElementById(id);

let info = null;
let busy = false;
let appPath = null;
let lastAction = null;

function show(id) {
  document.querySelectorAll('.page').forEach((p) => p.classList.add('hidden'));
  $(id).classList.remove('hidden');
}
function setBusy(b) {
  busy = b;
  $('closeBtn').disabled = b;
}
function mb(bytes) { return Math.round(bytes / 1048576) + ' MB'; }
function closeWindow() {
  if (busy) return;
  if (T.window) T.window.getCurrentWindow().close(); else invoke('finish', { uninstalled: false });
}

// ---------- install ----------
async function doInstall(closeRunning) {
  lastAction = () => doInstall(closeRunning);
  $('runningWarn').classList.add('hidden');
  const opts = { dir: info.dir, desktop: $('optDesktop').checked, start_menu: $('optStart').checked };
  setProgress(0, '');
  $('workTitle').textContent = info.installed ? 'กำลังอัปเดต…' : 'กำลังติดตั้ง…';
  $('workLead').textContent = 'อดใจรอสักครู่ ใช้เวลาไม่ถึงนาที';
  $('prog').classList.remove('indet');
  $('steps').classList.remove('hidden');
  show('pWork');
  setBusy(true);
  try {
    appPath = await invoke('install', { opts, closeRunning: !!closeRunning });
    setProgress(100, '');
    await sleep(350);
    $('doneTitle').textContent = info.installed ? 'อัปเดตเสร็จแล้ว!' : 'ติดตั้งเสร็จแล้ว!';
    $('doneLead').textContent = 'BossKung Downloader พร้อมใช้งานแล้ว';
    $('launchWrap').classList.remove('hidden');
    $('finishBtn').textContent = 'เสร็จสิ้น';
    show('pDone');
  } catch (e) {
    if (String(e) === 'APP_RUNNING') {
      show('pInstall');
      $('runningWarn').classList.remove('hidden');
    } else {
      showError(e);
    }
  } finally {
    setBusy(false);
  }
}

function setProgress(p, file) {
  $('pct').textContent = Math.floor(p);
  $('progFill').style.width = p + '%';
  if (file !== undefined) $('curFile').textContent = file || '\u00a0';
  const items = [...$('steps').children];
  items.forEach((li, i) => {
    const at = +li.dataset.at;
    const next = items[i + 1] ? +items[i + 1].dataset.at : 100;
    li.className = p >= next ? 'ok' : p >= at ? 'now' : '';
  });
}

function showError(e) {
  $('errText').textContent = String(e);
  show('pError');
}

// ---------- uninstall ----------
async function doUninstall() {
  lastAction = doUninstall;
  $('workTitle').textContent = 'กำลังถอนการติดตั้ง…';
  $('workLead').textContent = 'กำลังลบไฟล์โปรแกรมและทางลัด';
  $('pct').textContent = '';
  $('curFile').textContent = '\u00a0';
  $('prog').classList.add('indet');
  $('steps').classList.add('hidden');
  document.querySelector('#pWork .big').classList.add('hidden');
  show('pWork');
  setBusy(true);
  try {
    await invoke('uninstall', { removeSettings: $('optSettings').checked });
    await sleep(500);
    $('doneTitle').textContent = 'ถอนการติดตั้งเรียบร้อย';
    $('doneLead').textContent = 'ขอบคุณที่ใช้ BossKung Downloader 🙏';
    $('launchWrap').classList.add('hidden');
    $('finishBtn').textContent = 'ปิด';
    show('pDone');
    info.uninstalled = true;
  } catch (e) {
    showError(e);
  } finally {
    setBusy(false);
  }
}

// ---------- wire up ----------
async function init() {
  info = await invoke('get_info');
  $('ver').textContent = 'v' + info.version;
  if (info.mode === 'uninstall') {
    $('tbTitle').textContent = 'ถอนการติดตั้ง';
    $('unDir').textContent = info.dir;
    show('pUninstall');
    return;
  }
  $('dir').textContent = info.dir;
  $('dir').title = info.dir;
  if (info.installed) {
    const from = info.installed.version ? 'v' + info.installed.version : 'เวอร์ชันเดิม';
    $('upgradeChip').textContent = `พบในเครื่องแล้ว · ${from} → v${info.version}`;
    $('upgradeChip').classList.remove('hidden');
    $('installTitle').textContent = 'อัปเดต BossKung Downloader';
    $('installBtn').textContent = 'อัปเดต';
    $('tbTitle').textContent = 'อัปเดต';
  }
  $('sizeNote').textContent = (info.size ? 'ใช้พื้นที่ประมาณ ' + mb(info.size) + ' · ' : '') + 'ไม่ต้องใช้สิทธิ์ผู้ดูแลระบบ';
  if (!info.has_payload) {
    $('installBtn').disabled = true;
    $('sizeNote').textContent = '⚠ ตัวติดตั้งนี้ไม่มีไฟล์โปรแกรม (build สำหรับทดสอบ)';
  }
}

$('minBtn').onclick = () => T.window && T.window.getCurrentWindow().minimize();
$('closeBtn').onclick = closeWindow;
$('pickBtn').onclick = async () => {
  const d = await invoke('pick_folder', { start: info.dir });
  if (d) { info.dir = d; $('dir').textContent = d; $('dir').title = d; }
};
$('installBtn').onclick = () => doInstall(false);
$('closeAppBtn').onclick = () => doInstall(true);
$('finishBtn').onclick = async () => {
  if (!info.uninstalled && $('optLaunch').checked && appPath) {
    try { await invoke('launch', { path: appPath }); } catch (e) {}
  }
  invoke('finish', { uninstalled: !!info.uninstalled });
};
$('errClose').onclick = () => invoke('finish', { uninstalled: false });
$('errRetry').onclick = () => (lastAction ? lastAction() : init());
$('unCancel').onclick = closeWindow;
$('unBtn').onclick = doUninstall;
document.addEventListener('contextmenu', (e) => e.preventDefault());

T.event.listen('progress', (e) => setProgress(e.payload.percent, e.payload.file));
init();

function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }

// ---------- browser preview without Tauri (?mode=uninstall, ?installed=1, ?fail=1) ----------
function devStub() {
  const q = new URLSearchParams(location.search);
  const handlers = [];
  return {
    core: {
      invoke: async (cmd, args) => {
        if (cmd === 'get_info') return {
          mode: q.get('mode') || 'install', version: '1.0.0',
          dir: 'C:\\Users\\you\\AppData\\Local\\BossKung Downloader',
          installed: q.get('installed') ? { version: '1.0.0', dir: 'C:\\Users\\you\\AppData\\Local\\BossKung Downloader' } : null,
          size: 224e6, has_payload: true,
        };
        if (cmd === 'install') {
          for (let p = 0; p <= 100; p += 2) {
            const file = p < 30 ? 'bosskung-downloader.exe' : p < 60 ? 'bin\\ffmpeg.exe' : p < 92 ? 'bin\\ffprobe.exe' : '';
            handlers.forEach((h) => h({ payload: { percent: p, file } }));
            await sleep(60);
          }
          if (q.get('fail')) throw 'ไม่มีสิทธิ์เขียนไฟล์ (bin\\ffmpeg.exe) — ลองเลือกโฟลเดอร์อื่น';
          return 'C:\\x\\bosskung-downloader.exe';
        }
        if (cmd === 'uninstall') { await sleep(1500); return; }
        if (cmd === 'pick_folder') return 'D:\\Apps\\BossKung Downloader';
        return null;
      },
    },
    event: { listen: async (_n, h) => { handlers.push(h); } },
  };
}
