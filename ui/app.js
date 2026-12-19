'use strict';

const { invoke, convertFileSrc } = window.__TAURI__.core;

const KINDS = ['inbox', 'fav', 'trash'];
const LABEL = { inbox: 'Входящие', fav: 'Избранное', trash: 'Мусор' };
const SWIPE_THRESHOLD = 110;
const DRAG_START = 6;
const MAX_ROWS = 3000;
const VIDEO_RE = /\.(mp4|mov)$/i;
const RAW_RE = /\.(cr2|nef|arw|dng)$/i;
// "http://flick.localhost/" on Windows, "flick://localhost/" on macOS.
const BASE = convertFileSrc('', 'flick');

const S = {
  cfg: null,
  lists: { inbox: [], fav: [], trash: [] },
  tab: 'inbox',
  cur: null,          // rel of the shown file in the current tab
  filter: '',
  history: [],        // undo stack: { from, to, rel (new path in `to`) }
  busy: false,
  infoToken: 0,
  aspect: null,       // shown picture's width / height
  natural: null,      // full picture size in px (for 100% zoom)
  ffmpeg: null,
};

const $ = (id) => document.getElementById(id);
const ICON = {
  edit: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 20h4L19 9l-4-4L4 16z" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linejoin="round"/><path d="M13.5 6.5l4 4" stroke="currentColor" stroke-width="2.2"/></svg>',
  play: '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M7.1 5.5v13L18.1 12z" fill="currentColor" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/></svg>',
  pause: '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="6" y="5" width="4.2" height="14" rx="1.2" fill="currentColor"/><rect x="13.8" y="5" width="4.2" height="14" rx="1.2" fill="currentColor"/></svg>',
};

const el = {
  list: $('list'), search: $('search'), card: $('card'), empty: $('empty'), emptyText: $('empty-text'),
  stage: $('stage'), actions: $('actions'), wrap: $('photo-wrap'), photo: $('photo'), thumb: $('photo-thumb'),
  video: $('video'), msg: $('photo-msg'), zoomBadge: $('zoom-badge'), backdrop: $('backdrop'),
  title: $('title'), sub: $('sub'), fmt: $('fmt'), exposure: $('exposure'), where: $('where'),
  cardBtn: $('card-btn'), meta: document.querySelector('.card .meta'),
  zLevel: $('z-level'), barInfo: $('bar-info'), focus: $('btn-focus'),
  toast: $('toast'), toastText: $('toast-text'), toastUndo: $('toast-undo'),
  settings: $('settings'),
  stamps: {
    fav: document.querySelector('.stamp-fav'),
    trash: document.querySelector('.stamp-trash'),
    inbox: document.querySelector('.stamp-inbox'),
  },
  acts: { fav: $('act-fav'), trash: $('act-trash'), inbox: $('act-inbox') },
};

// ---------- helpers ----------

const cmpRel = (a, b) => a.toLowerCase().localeCompare(b.toLowerCase());
const isVideo = (rel) => VIDEO_RE.test(rel || '');

function url(op, kind, e) {
  return `${BASE}${op}/${kind}/${encodeURIComponent(e.rel)}?v=${e.size}-${e.mtime}`;
}

function parts(rel) {
  const p = rel.split('/');
  const file = p[p.length - 1];
  const dot = file.lastIndexOf('.');
  return {
    name: dot > 0 ? file.slice(0, dot) : file,
    file,
    ext: dot > 0 ? file.slice(dot + 1).toUpperCase() : '',
    folder: p.slice(0, -1).join(' / '),
  };
}

function fmtSize(n) {
  if (n >= 1 << 30) return `${(n / (1 << 30)).toFixed(1)} ГБ`;
  if (n >= 1 << 20) return `${(n / (1 << 20)).toFixed(1)} МБ`;
  return `${Math.max(1, Math.round(n / 1024))} КБ`;
}

function fmtDate(secs) {
  if (!secs) return '';
  const d = new Date(secs * 1000);
  return d.toLocaleDateString('ru-RU', { day: 'numeric', month: 'short', year: 'numeric' });
}

function view() {
  const list = S.lists[S.tab];
  if (!S.filter) return list;
  const q = S.filter;
  return list.filter((e) => e.rel.toLowerCase().includes(q));
}

function currentEntry() {
  return S.lists[S.tab].find((e) => e.rel === S.cur);
}

let toastTimer = null;
function toast(text, { undo = false, error = false, ms = 3500 } = {}) {
  el.toastText.textContent = text;
  el.toastUndo.classList.toggle('hidden', !undo);
  el.toast.classList.toggle('error', error);
  el.toast.classList.remove('hidden');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.toast.classList.add('hidden'), ms);
}

const errText = (e) => (typeof e === 'string' ? e : (e && e.message) || String(e));

// ---------- list ----------

function renderCounts() {
  for (const k of KINDS) $(`count-${k}`).textContent = S.lists[k].length;
}

function renderTabs() {
  document.querySelectorAll('.tab').forEach((t) => t.classList.toggle('active', t.dataset.tab === S.tab));
  document.documentElement.style.setProperty('--accent', `var(--${S.tab})`);
  for (const k of KINDS) el.acts[k].classList.toggle('hidden', k === S.tab);
}

function renderList() {
  const items = view();
  const frag = document.createDocumentFragment();
  const n = Math.min(items.length, MAX_ROWS);
  for (let i = 0; i < n; i++) {
    const e = items[i];
    const p = parts(e.rel);
    const row = document.createElement('div');
    row.className = 'row' + (e.rel === S.cur ? ' current' : '');
    row.dataset.rel = e.rel;
    row.innerHTML = '<div class="r-thumb"><img loading="lazy" decoding="async" alt="" draggable="false" /></div><div class="r-title"></div><div class="r-ext"></div><div class="r-sub"></div>';
    const img = row.firstChild.firstChild;
    if (isVideo(e.rel)) row.firstChild.classList.add('video');
    img.onload = () => img.classList.add('ok');
    img.src = url('thumb', S.tab, e);
    row.children[1].textContent = p.name;
    row.children[2].textContent = p.ext;
    row.children[3].textContent = [p.folder, fmtDate(e.mtime)].filter(Boolean).join(' · ');
    frag.appendChild(row);
  }
  if (items.length > MAX_ROWS) {
    const more = document.createElement('div');
    more.className = 'list-more';
    more.textContent = `…и ещё ${items.length - MAX_ROWS}. Уточни поиск.`;
    frag.appendChild(more);
  }
  el.list.replaceChildren(frag);
  scrollToCurrent();
}

function markCurrentRow() {
  el.list.querySelectorAll('.row.current').forEach((r) => r.classList.remove('current'));
  const row = el.list.querySelector(`.row[data-rel="${CSS.escape(S.cur || '')}"]`);
  if (row) row.classList.add('current');
  scrollToCurrent();
}

function scrollToCurrent() {
  const row = el.list.querySelector('.row.current');
  if (row) row.scrollIntoView({ block: 'nearest' });
}

// ---------- card ----------

/// Size the picture box to fit the stage, keeping the picture's aspect.
function layoutCard() {
  if (el.card.classList.contains('hidden')) return;
  const cs = getComputedStyle(el.stage);
  const padX = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight);
  const padY = parseFloat(cs.paddingTop) + parseFloat(cs.paddingBottom);
  const gap = parseFloat(cs.rowGap) || 22;
  // Room for the card's own padding and border (and, outside focus, some air).
  const focus = document.body.classList.contains('focus');
  const availW = el.stage.clientWidth - padX - (focus ? 20 : 30);
  const availH = el.stage.clientHeight - padY - el.actions.offsetHeight - gap - el.meta.offsetHeight - (focus ? 18 : 26);
  const a = S.aspect || 1.5;
  let pw = Math.min(availW, availH * a);
  // Don't blow small pictures up past their own size.
  if (S.natural) pw = Math.min(pw, S.natural.w / (window.devicePixelRatio || 1) * 1.0 || pw);
  pw = Math.max(120, Math.floor(pw));
  const ph = Math.max(80, Math.floor(pw / a));
  el.card.style.setProperty('--pw', `${pw}px`);
  el.card.style.setProperty('--ph', `${ph}px`);
  clampPan();
  applyZoom();
}

function showBackdrop(src) {
  if (src) {
    el.backdrop.style.backgroundImage = `url("${src}")`;
    el.backdrop.classList.add('on');
  } else {
    el.backdrop.classList.remove('on');
  }
}

function setCardButton() {
  const video = isVideo(S.cur);
  const want = video ? (el.video.paused ? 'play' : 'pause') : 'edit';
  if (el.cardBtn.dataset.icon !== want) {
    el.cardBtn.dataset.icon = want;
    el.cardBtn.innerHTML = ICON[want];
  }
  el.cardBtn.title = video ? 'Играть / пауза (Пробел)' : 'Редактировать (E)';
}

function stopVideo() {
  if (!el.video.getAttribute('src')) return;
  el.video.pause();
  el.video.removeAttribute('src');
  el.video.load();
}

function showMsg(html) {
  el.msg.innerHTML = html;
  el.msg.classList.toggle('hidden', !html);
}

const prefetched = [];
function prefetchAround() {
  const items = view();
  const i = items.findIndex((e) => e.rel === S.cur);
  prefetched.length = 0;
  for (const j of [i + 1, i - 1, i + 2]) {
    const e = items[j];
    if (!e || isVideo(e.rel)) continue;
    const img = new Image();
    img.src = url('view', S.tab, e);
    prefetched.push(img);
  }
}

async function showCard({ animate = true } = {}) {
  // The card stays on its file while it exists in this tab, even if the
  // search filter hides it from the list.
  if (!S.cur || !S.lists[S.tab].some((e) => e.rel === S.cur)) {
    const items = view();
    S.cur = items.length ? items[0].rel : null;
  }
  markCurrentRow();
  resetZoom();
  stopVideo();
  showMsg('');

  if (!S.cur) {
    el.card.classList.add('hidden');
    el.empty.classList.remove('hidden');
    el.emptyText.textContent = !S.cfg.inbox
      ? 'Выбери папки в настройках ⚙'
      : S.filter ? 'Ничего не найдено' : S.tab === 'inbox' ? 'Всё рассортировано 🎉' : `В папке «${LABEL[S.tab]}» пусто`;
    el.barInfo.textContent = '';
    showBackdrop(null);
    return;
  }

  el.empty.classList.add('hidden');
  el.card.classList.remove('hidden');
  if (animate) {
    el.card.classList.remove('enter');
    void el.card.offsetWidth;
    el.card.classList.add('enter');
  }

  const kind = S.tab;
  const e = currentEntry();
  const rel = e.rel;
  const p = parts(rel);
  const video = isVideo(rel);
  el.title.textContent = p.name;
  el.sub.textContent = fmtDate(e.mtime);
  el.fmt.textContent = p.ext;
  el.fmt.className = 'badge';
  el.exposure.classList.add('hidden');
  el.where.textContent = p.folder || LABEL[kind];
  const items = view();
  const idx = items.findIndex((x) => x.rel === rel);
  el.barInfo.textContent = [idx >= 0 ? `${idx + 1} из ${items.length}` : '', fmtSize(e.size)].filter(Boolean).join(' · ');
  setCardButton();

  S.natural = null;
  el.wrap.classList.remove('full');
  const thumbUrl = url('thumb', kind, e);
  el.thumb.onload = () => {
    if (S.cur !== rel || S.natural) return;
    S.aspect = el.thumb.naturalWidth / el.thumb.naturalHeight;
    layoutCard();
  };
  el.thumb.onerror = () => el.thumb.removeAttribute('src');
  el.thumb.src = thumbUrl;
  showBackdrop(thumbUrl);

  el.photo.classList.remove('ok');
  if (video) {
    el.photo.removeAttribute('src');
    el.video.classList.remove('hidden');
    el.video.dataset.rel = rel;
    el.video.dataset.fallback = '';
    el.video.src = url('file', kind, e);
  } else {
    el.video.classList.add('hidden');
    el.photo.onload = () => {
      if (S.cur !== rel) return;
      S.natural = { w: el.photo.naturalWidth, h: el.photo.naturalHeight };
      S.aspect = S.natural.w / S.natural.h;
      el.photo.classList.add('ok');
      el.wrap.classList.add('full');
      layoutCard();
    };
    el.photo.onerror = () => {
      if (S.cur !== rel) return;
      showMsg(RAW_RE.test(rel) ? 'В этом RAW нет встроенного превью' : 'Не удалось открыть файл');
    };
    el.photo.src = url('view', kind, e);
  }
  layoutCard();
  prefetchAround();

  const token = ++S.infoToken;
  try {
    const info = await invoke('photo_info', { kind, rel });
    if (token !== S.infoToken) return;
    const dims = info.width ? ` · ${info.width}×${info.height}` : '';
    if (info.kind === 'raw') {
      el.fmt.textContent = `RAW · ${info.format}${dims}`;
      el.fmt.title = 'Показано встроенное в RAW превью; правки сохраняются в JPEG';
    } else {
      el.fmt.textContent = `${info.format}${dims}`;
      el.fmt.title = '';
    }
    el.fmt.textContent += ` · ${fmtSize(info.size)}`;
    el.sub.textContent = [info.taken || fmtDate(e.mtime), info.camera, info.lens].filter(Boolean).join(' · ');
    el.exposure.textContent = info.exposure || '';
    el.exposure.classList.toggle('hidden', !info.exposure);
    if (!S.aspect && info.width) { S.aspect = info.width / info.height; }
    layoutCard();
  } catch (_) { /* info is optional */ }
}

// ---------- video ----------

el.video.addEventListener('loadedmetadata', () => {
  if (el.video.videoWidth === 0) return videoUnsupported();
  S.aspect = el.video.videoWidth / el.video.videoHeight;
  S.natural = { w: el.video.videoWidth, h: el.video.videoHeight };
  const d = el.video.duration;
  if (isFinite(d)) {
    const m = Math.floor(d / 60), s = Math.floor(d % 60);
    el.fmt.textContent = `${parts(S.cur).ext} · ${el.video.videoWidth}×${el.video.videoHeight} · ${m}:${String(s).padStart(2, '0')}`;
  }
  layoutCard();
});
el.video.addEventListener('error', () => {
  if (el.video.getAttribute('src')) videoUnsupported();
});
['play', 'pause', 'ended'].forEach((ev) => el.video.addEventListener(ev, setCardButton));

/// The system can't decode this clip (typically HEVC on Windows): play an H.264 copy made by ffmpeg.
async function videoUnsupported() {
  const rel = el.video.dataset.rel;
  if (!rel || rel !== S.cur || el.video.dataset.fallback) {
    if (el.video.dataset.fallback === 'copy') showMsg('Не удалось воспроизвести даже совместимую копию');
    return;
  }
  el.video.dataset.fallback = 'wait';
  const [path] = await invoke('ffmpeg_status');
  if (rel !== S.cur) return;
  if (!path) {
    const [, hint] = await invoke('ffmpeg_status');
    showMsg(`Система не умеет декодировать этот ролик.<br><small>${hint}</small>`);
    return;
  }
  showMsg('Кодек не поддерживается системой.<br>Готовлю совместимую копию…');
  const kind = S.tab;
  const e = currentEntry();
  try {
    await invoke('prepare_video', { kind, rel });
    if (S.cur !== rel) return;
    showMsg('');
    el.video.dataset.fallback = 'copy';
    el.video.src = url('vcopy', kind, e);
  } catch (err) {
    if (S.cur === rel) showMsg(errText(err));
  }
}

function toggleVideo() {
  if (!isVideo(S.cur) || !el.video.getAttribute('src')) return;
  if (el.video.paused) el.video.play().catch(() => {}); else el.video.pause();
}

function seekVideo(d) {
  if (isVideo(S.cur) && isFinite(el.video.duration)) el.video.currentTime = Math.max(0, Math.min(el.video.duration, el.video.currentTime + d));
}

el.cardBtn.addEventListener('click', () => (isVideo(S.cur) ? toggleVideo() : startEdit()));

// ---------- zoom ----------

const Z = { s: 1, x: 0, y: 0 };

/// Zoom at which one picture pixel is one screen pixel.
function scale100() {
  if (!S.natural) return 2;
  const pw = el.wrap.clientWidth || 1;
  return Math.max(1, S.natural.w / (pw * (window.devicePixelRatio || 1)));
}

function zoomable() {
  return !!S.cur && !isVideo(S.cur) && !el.card.classList.contains('hidden');
}

function clampPan() {
  const w = el.wrap.clientWidth, h = el.wrap.clientHeight;
  Z.x = Math.min(0, Math.max(w - w * Z.s, Z.x));
  Z.y = Math.min(0, Math.max(h - h * Z.s, Z.y));
}

function applyZoom() {
  const on = Z.s > 1.0001;
  el.photo.style.transform = on ? `translate(${Z.x}px, ${Z.y}px) scale(${Z.s})` : '';
  el.wrap.classList.toggle('zoomed', on);
  const pct = Math.round((Z.s / scale100()) * 100);
  el.zLevel.textContent = on ? `${pct}%` : 'Вписать';
  el.zoomBadge.textContent = `${pct}%`;
  el.zoomBadge.classList.toggle('hidden', !on);
}

function resetZoom() {
  Z.s = 1; Z.x = 0; Z.y = 0;
  applyZoom();
}

function zoomTo(s, cx, cy) {
  if (!zoomable()) return;
  const max = Math.max(8, scale100() * 4);
  s = Math.max(1, Math.min(max, s));
  if (cx === undefined) { cx = el.wrap.clientWidth / 2; cy = el.wrap.clientHeight / 2; }
  Z.x = cx - ((cx - Z.x) * s) / Z.s;
  Z.y = cy - ((cy - Z.y) * s) / Z.s;
  Z.s = s;
  clampPan();
  applyZoom();
}

function toggle100(cx, cy) {
  if (Z.s > 1.0001) resetZoom();
  else zoomTo(Math.max(scale100(), 2), cx, cy);
}

el.wrap.addEventListener('wheel', (e) => {
  if (!zoomable()) return;
  e.preventDefault();
  const r = el.wrap.getBoundingClientRect();
  zoomTo(Z.s * Math.exp(-e.deltaY * (e.ctrlKey ? 0.01 : 0.0018)), e.clientX - r.left, e.clientY - r.top);
}, { passive: false });

el.wrap.addEventListener('dblclick', (e) => {
  if (!zoomable()) return;
  const r = el.wrap.getBoundingClientRect();
  toggle100(e.clientX - r.left, e.clientY - r.top);
});

$('z-in').addEventListener('click', () => zoomTo(Z.s * 1.5));
$('z-out').addEventListener('click', () => zoomTo(Z.s / 1.5));
el.zLevel.addEventListener('click', () => toggle100());

// ---------- navigation ----------

function select(rel) {
  if (rel === S.cur) return;
  S.cur = rel;
  showCard();
}

function shake() {
  el.card.classList.remove('shake');
  void el.card.offsetWidth;
  el.card.classList.add('shake');
}

function step(dir) {
  const items = view();
  if (!items.length) return;
  const i = items.findIndex((e) => e.rel === S.cur);
  const j = Math.min(items.length - 1, Math.max(0, i + dir));
  if (j === i) return shake();
  select(items[j].rel);
}

// ---------- sorting ----------

function insertSorted(list, entry) {
  let lo = 0, hi = list.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (cmpRel(list[mid].rel, entry.rel) < 0) lo = mid + 1; else hi = mid;
  }
  list.splice(lo, 0, entry);
}

function flyOut(dest) {
  const w = el.card.offsetWidth;
  const tr = {
    fav: `translate(${w * 1.4}px, 40px) rotate(16deg)`,
    trash: `translate(${-w * 1.4}px, 40px) rotate(-16deg)`,
    inbox: `translate(0, ${-el.card.offsetHeight * 1.3}px)`,
  }[dest];
  el.stamps[dest].style.opacity = 1;
  el.card.classList.add('anim');
  el.card.style.transform = tr;
  el.card.style.opacity = '0';
  return new Promise((r) => setTimeout(r, 230));
}

function resetCard() {
  el.card.classList.remove('anim', 'dragging');
  el.card.style.transform = '';
  el.card.style.opacity = '';
  for (const s of Object.values(el.stamps)) s.style.opacity = 0;
}

async function sortTo(dest) {
  if (!S.cur || S.busy) return;
  if (dest === S.tab) {
    resetCard();
    return shake();
  }
  S.busy = true;
  const from = S.tab;
  const rel = S.cur;
  const name = parts(rel).file;

  // Pick the card that comes next before the list changes.
  const items = view();
  const i = items.findIndex((e) => e.rel === rel);
  const next = items[i + 1] || items[i - 1] || null;
  stopVideo();

  try {
    const [newRel] = await Promise.all([invoke('move_entry', { from, rel, to: dest }), flyOut(dest)]);
    const idx = S.lists[from].findIndex((e) => e.rel === rel);
    const [entry] = S.lists[from].splice(idx, 1);
    insertSorted(S.lists[dest], { ...entry, rel: newRel });
    S.history.push({ from, to: dest, rel: newRel });
    S.cur = next ? next.rel : null;
    resetCard();
    renderCounts();
    renderList();
    showCard();
    toast(`${dest === 'fav' ? '♥' : dest === 'trash' ? '🗑' : '↩'} ${name} → ${LABEL[dest]}`, { undo: true });
  } catch (e) {
    resetCard();
    showCard({ animate: false });
    toast(errText(e), { error: true, ms: 5000 });
  } finally {
    S.busy = false;
  }
}

async function undo() {
  if (S.busy || !S.history.length) return;
  const h = S.history.pop();
  S.busy = true;
  stopVideo();
  try {
    const back = await invoke('move_entry', { from: h.to, rel: h.rel, to: h.from });
    const idx = S.lists[h.to].findIndex((e) => e.rel === h.rel);
    const [entry] = idx >= 0 ? S.lists[h.to].splice(idx, 1) : [{ size: 0, mtime: 0 }];
    insertSorted(S.lists[h.from], { ...entry, rel: back });
    S.tab = h.from;
    S.filter = '';
    el.search.value = '';
    S.cur = back;
    renderTabs();
    renderCounts();
    renderList();
    showCard();
    toast(`Отменено: возвращено в «${LABEL[h.from]}»`);
  } catch (e) {
    toast(`Не удалось отменить: ${errText(e)}`, { error: true });
  } finally {
    S.busy = false;
  }
}

// ---------- swipe (or pan when zoomed) with mouse / touch ----------

(function setupDrag() {
  let start = null;
  el.card.addEventListener('pointerdown', (e) => {
    if (S.busy || e.button !== 0 || e.target.closest('button')) return;
    // Leave the video's own controls alone.
    if (e.target === el.video && e.offsetY > el.video.clientHeight - 60) return;
    const pan = Z.s > 1.0001 && el.wrap.contains(e.target);
    start = { x: e.clientX, y: e.clientY, id: e.pointerId, pan, zx: Z.x, zy: Z.y, live: false };
  });
  el.card.addEventListener('pointermove', (e) => {
    if (!start || e.pointerId !== start.id) return;
    const dx = e.clientX - start.x;
    const dy = e.clientY - start.y;
    if (!start.live) {
      // A plain click (play a video, double-click zoom) isn't a drag.
      if (Math.hypot(dx, dy) < DRAG_START) return;
      start.live = true;
      try { el.card.setPointerCapture(e.pointerId); } catch (_) { /* synthetic events */ }
      if (!start.pan) {
        el.card.classList.add('dragging');
        el.card.classList.remove('anim', 'enter', 'shake');
      }
    }
    if (start.pan) {
      Z.x = start.zx + dx;
      Z.y = start.zy + dy;
      clampPan();
      applyZoom();
      return;
    }
    el.card.style.transform = `translate(${dx}px, ${dy}px) rotate(${dx / 22}deg)`;
    const up = S.tab !== 'inbox' && -dy > Math.abs(dx) ? Math.min(1, -dy / SWIPE_THRESHOLD) : 0;
    el.stamps.fav.style.opacity = S.tab !== 'fav' && !up ? Math.max(0, Math.min(1, dx / SWIPE_THRESHOLD)) : 0;
    el.stamps.trash.style.opacity = S.tab !== 'trash' && !up ? Math.max(0, Math.min(1, -dx / SWIPE_THRESHOLD)) : 0;
    el.stamps.inbox.style.opacity = up;
  });
  const end = (e) => {
    if (!start || e.pointerId !== start.id) return;
    const { live, pan } = start;
    const dx = e.clientX - start.x;
    const dy = e.clientY - start.y;
    start = null;
    if (!live || pan) return;
    el.card.classList.remove('dragging');
    if (e.type === 'pointerup') {
      if (S.tab !== 'inbox' && -dy > SWIPE_THRESHOLD && -dy > Math.abs(dx)) return sortTo('inbox');
      if (dx > SWIPE_THRESHOLD && S.tab !== 'fav') return sortTo('fav');
      if (dx < -SWIPE_THRESHOLD && S.tab !== 'trash') return sortTo('trash');
    }
    // Not far enough: spring back.
    for (const s of Object.values(el.stamps)) s.style.opacity = 0;
    el.card.classList.add('anim');
    el.card.style.transform = '';
    setTimeout(() => el.card.classList.remove('anim'), 300);
  };
  el.card.addEventListener('pointerup', end);
  el.card.addEventListener('pointercancel', end);
})();

// ---------- editor ----------

function startEdit() {
  if (!S.cur || isVideo(S.cur) || S.busy || FlickEditor.isOpen()) return;
  resetCard();
  document.body.classList.add('editing');
  el.stage.classList.add('editing');
  el.card.classList.add('hidden');
  el.actions.classList.add('hidden');
  el.empty.classList.add('hidden');
  FlickEditor.open({ kind: S.tab, rel: S.cur }, { invoke, toast, onClose: endEdit });
}

async function endEdit(savedRel) {
  document.body.classList.remove('editing');
  el.stage.classList.remove('editing');
  el.actions.classList.remove('hidden');
  if (savedRel) {
    S.cur = savedRel;
    await rescan();
    toast(`Сохранено: ${parts(savedRel).file}. Оригинал не изменён`, { ms: 5000 });
  } else {
    showCard({ animate: false });
  }
}

// ---------- focus mode ----------

function toggleFocus() {
  document.body.classList.toggle('focus');
  el.focus.classList.toggle('on', document.body.classList.contains('focus'));
  requestAnimationFrame(layoutCard);
}
el.focus.addEventListener('click', toggleFocus);

// ---------- settings ----------

async function renderFfmpeg() {
  const [path, hint] = await invoke('ffmpeg_status');
  S.ffmpeg = path;
  const box = $('ffmpeg-hint');
  box.classList.toggle('missing', !path);
  box.textContent = path ? 'ffmpeg найден: превью видео в списке и проигрывание HEVC работают.' : hint;
}

function fillSettings() {
  $('cfg-inbox').value = S.cfg.inbox;
  $('cfg-fav').value = S.cfg.fav;
  $('cfg-trash').value = S.cfg.trash;
  applyTheme(S.cfg.theme);
  renderFfmpeg();
}

function openSettings() {
  fillSettings();
  el.settings.classList.remove('hidden');
}

function closeSettings() {
  el.settings.classList.add('hidden');
  applyTheme(S.cfg.theme); // drop an unsaved theme preview
}

function sibling(path, name) {
  const sep = path.includes('\\') ? '\\' : '/';
  const trimmed = path.replace(/[\\/]+$/, '');
  const parent = trimmed.slice(0, trimmed.lastIndexOf(sep));
  return parent ? parent + sep + name : '';
}

document.querySelectorAll('[data-pick]').forEach((btn) => {
  btn.addEventListener('click', async (e) => {
    e.preventDefault();
    const which = btn.dataset.pick;
    const p = await invoke('pick_folder');
    if (!p) return;
    $(`cfg-${which}`).value = p;
    if (which === 'inbox') {
      if (!$('cfg-fav').value) $('cfg-fav').value = sibling(p, 'Избранное');
      if (!$('cfg-trash').value) $('cfg-trash').value = sibling(p, 'Мусор');
    }
  });
});

$('cfg-cancel').addEventListener('click', closeSettings);
$('cfg-save').addEventListener('click', async () => {
  const cfg = {
    ...S.cfg,
    inbox: $('cfg-inbox').value,
    fav: $('cfg-fav').value,
    trash: $('cfg-trash').value,
    theme: S.themePreview || S.cfg.theme,
  };
  const paths = [cfg.inbox, cfg.fav, cfg.trash].filter(Boolean);
  if (new Set(paths).size !== paths.length) {
    toast('Три папки должны быть разными', { error: true });
    return;
  }
  try {
    await invoke('save_config', { cfg });
    S.cfg = cfg;
    S.history = [];
    closeSettings();
    await rescan();
  } catch (e) {
    toast(errText(e), { error: true });
  }
});

// ---------- wiring ----------

async function rescan() {
  try {
    S.lists = await invoke('scan_all');
  } catch (e) {
    toast(errText(e), { error: true });
  }
  renderCounts();
  renderTabs();
  renderList();
  showCard({ animate: false });
}

const lastCur = {}; // tab -> card shown when we left it

function switchTab(tab) {
  if (tab === S.tab || FlickEditor.isOpen()) return;
  lastCur[S.tab] = S.cur;
  S.tab = tab;
  S.cur = lastCur[tab] || null;
  renderTabs();
  renderList();
  showCard();
}

document.querySelectorAll('.tab').forEach((t) => t.addEventListener('click', () => switchTab(t.dataset.tab)));
el.list.addEventListener('click', (e) => {
  const row = e.target.closest('.row');
  if (row) select(row.dataset.rel);
});
el.search.addEventListener('input', () => {
  S.filter = el.search.value.trim().toLowerCase();
  renderList();
  if (!S.cur) showCard({ animate: false });
});

el.acts.fav.addEventListener('click', () => sortTo('fav'));
el.acts.trash.addEventListener('click', () => sortTo('trash'));
el.acts.inbox.addEventListener('click', () => sortTo('inbox'));
$('act-skip').addEventListener('click', () => step(1));
$('btn-settings').addEventListener('click', openSettings);
$('btn-rescan').addEventListener('click', rescan);
el.toastUndo.addEventListener('click', undo);
new ResizeObserver(() => layoutCard()).observe(el.stage);

document.addEventListener('keydown', (e) => {
  if (!el.settings.classList.contains('hidden')) {
    if (e.key === 'Escape') closeSettings();
    return;
  }
  if (FlickEditor.isOpen()) {
    FlickEditor.key(e);
    return;
  }
  if (e.target === el.search) {
    if (e.key === 'Escape' || e.key === 'Enter') el.search.blur();
    return;
  }
  if (e.ctrlKey || e.metaKey) {
    if (e.code === 'KeyZ') { e.preventDefault(); undo(); }
    return;
  }
  switch (e.code) {
    case 'ArrowRight': e.preventDefault(); e.shiftKey ? seekVideo(5) : sortTo('fav'); break;
    case 'ArrowLeft': e.preventDefault(); e.shiftKey ? seekVideo(-5) : sortTo('trash'); break;
    case 'KeyD': sortTo('fav'); break;
    case 'KeyA': sortTo('trash'); break;
    case 'Backspace': case 'KeyU': e.preventDefault(); sortTo('inbox'); break;
    case 'ArrowDown': case 'KeyS': e.preventDefault(); step(1); break;
    case 'ArrowUp': case 'KeyW': e.preventDefault(); step(-1); break;
    case 'Space': case 'Enter': case 'NumpadEnter': e.preventDefault(); toggleVideo(); break;
    case 'KeyZ': undo(); break;
    case 'KeyE': e.preventDefault(); startEdit(); break;
    case 'KeyF': toggleFocus(); break;
    case 'Equal': case 'NumpadAdd': zoomTo(Z.s * 1.5); break;
    case 'Minus': case 'NumpadSubtract': zoomTo(Z.s / 1.5); break;
    case 'Digit0': case 'Numpad0': toggle100(); break;
    case 'KeyT': toggleTheme(); break;
    case 'KeyR': rescan(); break;
    case 'Digit1': switchTab('inbox'); break;
    case 'Digit2': switchTab('fav'); break;
    case 'Digit3': switchTab('trash'); break;
    case 'Slash': e.preventDefault(); el.search.focus(); break;
    case 'Escape': if (document.body.classList.contains('focus')) toggleFocus(); else if (Z.s > 1) resetZoom(); break;
  }
});
document.addEventListener('keyup', (e) => FlickEditor.keyUp(e));

// ---------- theme ----------

const darkMQ = matchMedia('(prefers-color-scheme: dark)');

/// pref: "system" | "dark" | "light". Also sets the native title bar.
function applyTheme(pref) {
  pref = pref === 'dark' || pref === 'light' ? pref : 'system';
  const t = pref === 'system' ? (darkMQ.matches ? 'dark' : 'light') : pref;
  document.documentElement.dataset.theme = t;
  $('btn-theme').textContent = t === 'light' ? '☾' : '☀';
  document.querySelectorAll('#theme-seg button').forEach((b) => b.classList.toggle('on', b.dataset.theme === pref));
  try { localStorage.setItem('theme', t); } catch (_) { /* ignore */ }
  window.__TAURI__.window.getCurrentWindow().setTheme(pref === 'system' ? null : pref).catch(() => {});
  S.themePreview = pref;
}

// Paint with the last theme right away, before the config arrives.
try { document.documentElement.dataset.theme = localStorage.getItem('theme') || 'dark'; } catch (_) { /* ignore */ }
darkMQ.addEventListener('change', () => applyTheme(S.themePreview || S.cfg.theme));

async function saveTheme(pref) {
  applyTheme(pref);
  const cfg = { ...S.cfg, theme: pref };
  try {
    await invoke('save_config', { cfg });
    S.cfg = cfg;
  } catch (e) {
    toast(errText(e), { error: true });
  }
}

// Quick toggle: flips what's on screen and pins it.
function toggleTheme() {
  saveTheme(document.documentElement.dataset.theme === 'light' ? 'dark' : 'light');
}
$('btn-theme').addEventListener('click', toggleTheme);
// In settings: preview now, persist on "Save", revert on "Cancel".
document.querySelectorAll('#theme-seg button').forEach((b) =>
  b.addEventListener('click', () => applyTheme(b.dataset.theme))
);

(async function init() {
  S.cfg = await invoke('get_config');
  applyTheme(S.cfg.theme);
  await rescan();
  if (!S.cfg.inbox) openSettings();
})();
