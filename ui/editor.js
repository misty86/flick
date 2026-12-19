'use strict';

/* The photo editor. Geometry model (same as src-tauri/src/edit.rs):
   B = picture as displayed (EXIF orientation applied), W×H.
   m = 2x2 quarter-turn/flip matrix, B -> O (W'×H').
   angle = straightening in degrees (clockwise) about O's centre.
   crop = {x, y, w, h} normalized to O's box; must stay inside the rotated picture.
   Light/colour formulas mirror edit.rs::luts / adjust. */

window.FlickEditor = (() => {
  const $ = (id) => document.getElementById(id);
  const ID = [1, 0, 0, 1];
  const MIN_CROP_PX = 24; // on screen
  const el = {
    root: $('editor'), view: $('ed-view'), canvas: $('ed-canvas'), crop: $('ed-crop'),
    size: $('ed-size'), loading: $('ed-loading'), angle: $('ed-angle'), angleVal: $('ed-angle-val'),
    aspects: $('ed-aspects'), save: $('ed-save'), compare: $('ed-compare'),
  };
  const ctx = el.canvas.getContext('2d');

  let E = null; // editing session
  let host = null; // { invoke, toast, onClose }

  const mul = (a, b) => [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3]];
  const swaps = (m) => m[0] === 0;
  const rad = (d) => (d * Math.PI) / 180;

  // ---------- light & colour (keep in sync with edit.rs) ----------

  const srgbToLin = (v) => (v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4));
  const linToSrgb = (v) => (v <= 0.0031308 ? v * 12.92 : 1.055 * Math.pow(v, 1 / 2.4) - 0.055);
  const clamp01 = (v) => (v < 0 ? 0 : v > 1 ? 1 : v);

  function luts(a) {
    const ev = Math.pow(2, a.exposure / 50);
    const w = a.warmth / 100;
    const gains = [1 + 0.2 * w, 1, 1 - 0.2 * w];
    const k = a.contrast / 100;
    return gains.map((g) => {
      const lut = new Float32Array(256);
      for (let i = 0; i < 256; i++) {
        const s = linToSrgb(clamp01(srgbToLin(i / 255) * ev * g));
        const smooth = s * s * (3 - 2 * s);
        lut[i] = clamp01(s + 1.5 * k * (smooth - s));
      }
      return lut;
    });
  }

  const neutral = (a) => Object.values(a).every((v) => Math.abs(v) < 0.01);

  function applyAdjust() {
    const { src, adj } = E;
    if (neutral(E.adj)) {
      E.shown = E.srcCanvas;
      return;
    }
    const [lr, lg, lb] = luts(adj);
    const sat = adj.saturation / 100;
    const out = E.adjData;
    const s = src.data, d = out.data;
    for (let i = 0; i < s.length; i += 4) {
      let r = lr[s[i]], g = lg[s[i + 1]], b = lb[s[i + 2]];
      if (sat !== 0) {
        const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        r = clamp01(l + (r - l) * (1 + sat));
        g = clamp01(l + (g - l) * (1 + sat));
        b = clamp01(l + (b - l) * (1 + sat));
      }
      d[i] = Math.round(r * 255);
      d[i + 1] = Math.round(g * 255);
      d[i + 2] = Math.round(b * 255);
      d[i + 3] = s[i + 3];
    }
    E.adjCtx.putImageData(out, 0, 0);
    E.shown = E.adjCanvas;
  }

  /// Gentle automatic light/colour from the picture's statistics.
  function autoAdjust() {
    const s = E.src.data;
    const step = Math.max(4, Math.floor(s.length / 4 / 200000) * 4);
    const hist = new Uint32Array(256);
    let n = 0, rs = 0, bs = 0, mid = 0;
    for (let i = 0; i < s.length; i += step) {
      const r = s[i] / 255, g = s[i + 1] / 255, b = s[i + 2] / 255;
      const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      hist[Math.round(l * 255)]++;
      n++;
      if (l > 0.15 && l < 0.85) { rs += srgbToLin(r); bs += srgbToLin(b); mid++; }
    }
    const pct = (p) => {
      let acc = 0;
      for (let i = 0; i < 256; i++) { acc += hist[i]; if (acc >= p * n) return i / 255; }
      return 1;
    };
    const median = Math.max(0.02, pct(0.5));
    const stops = Math.log2(srgbToLin(0.47) / srgbToLin(median)) * 0.7;
    const exposure = Math.max(-75, Math.min(75, Math.round(stops * 50)));
    const spread = pct(0.98) - pct(0.02);
    const contrast = spread < 0.85 ? Math.min(40, Math.round((0.9 - spread) * 100)) : 0;
    let warmth = 0;
    if (mid > 100 && rs + bs > 0) warmth = Math.round(((bs - rs) / (0.2 * (rs + bs))) * 50);
    warmth = Math.max(-40, Math.min(40, warmth));
    setAdj({ exposure, contrast, saturation: 8, warmth });
  }

  // ---------- geometry ----------

  /// O's size in preview pixels.
  function oSize() {
    const { W, H } = E;
    return swaps(E.m) ? [H, W] : [W, H];
  }

  /// Does a crop (normalized) lie inside O's box and inside the rotated picture?
  function fits(c) {
    const eps = 1e-6;
    if (c.x < -eps || c.y < -eps || c.x + c.w > 1 + eps || c.y + c.h > 1 + eps) return false;
    const [ow, oh] = oSize();
    const t = rad(E.angle), cs = Math.cos(t), sn = Math.sin(t);
    for (const [u, v] of [[c.x, c.y], [c.x + c.w, c.y], [c.x, c.y + c.h], [c.x + c.w, c.y + c.h]]) {
      const px = (u - 0.5) * ow, py = (v - 0.5) * oh;
      // into the picture's own frame (undo the straightening)
      const qx = px * cs + py * sn, qy = -px * sn + py * cs;
      if (Math.abs(qx) > ow / 2 + 0.01 || Math.abs(qy) > oh / 2 + 0.01) return false;
    }
    return true;
  }

  /// Target width/height ratio of the crop in O pixels, or null for free.
  function aspectRatio() {
    const [ow, oh] = E.full ? fullO() : oSize();
    if (E.aspect === 'free') return null;
    let r = E.aspect === 'orig' ? ow / oh : +E.aspect;
    if (E.aspect !== 'orig' && ow < oh) r = 1 / r; // presets follow the picture's orientation
    return E.aspectFlip ? 1 / r : r;
  }

  /// Largest crop of ratio `r` (O pixels) centred in O that fits the straightened picture.
  function maxCentred(r) {
    const [ow, oh] = oSize();
    const t = Math.abs(rad(E.angle)), cs = Math.cos(t), sn = Math.sin(t);
    // half-size (r*k, k)
    const k = Math.min(ow / 2 / (r * cs + sn), oh / 2 / (r * sn + cs), ow / 2 / r, oh / 2);
    const w = (2 * r * k) / ow, h = (2 * k) / oh;
    return { x: 0.5 - w / 2, y: 0.5 - h / 2, w, h };
  }

  function autoCrop() {
    const [ow, oh] = oSize();
    E.crop = maxCentred(aspectRatio() || ow / oh);
  }

  /// Keep the user's crop valid after straightening: shrink it about its centre.
  function refit() {
    if (!E.cropTouched) return autoCrop();
    if (fits(E.crop)) return;
    const c = E.crop, cx = c.x + c.w / 2, cy = c.y + c.h / 2;
    const at = (f) => ({ x: cx - (c.w * f) / 2, y: cy - (c.h * f) / 2, w: c.w * f, h: c.h * f });
    if (!fits(at(0.02))) return autoCrop();
    let lo = 0.02, hi = 1;
    for (let i = 0; i < 24; i++) { const mid = (lo + hi) / 2; if (fits(at(mid))) lo = mid; else hi = mid; }
    E.crop = at(lo);
  }

  function turn(op) {
    const R = { cw: [0, -1, 1, 0], ccw: [0, 1, -1, 0], fliph: [-1, 0, 0, 1], flipv: [1, 0, 0, -1] }[op];
    const c = E.crop;
    E.m = mul(R, E.m);
    if (op === 'cw') E.crop = { x: 1 - c.y - c.h, y: c.x, w: c.h, h: c.w };
    if (op === 'ccw') E.crop = { x: c.y, y: 1 - c.x - c.w, w: c.h, h: c.w };
    if (op === 'fliph') { E.crop = { x: 1 - c.x - c.w, y: c.y, w: c.w, h: c.h }; setAngle(-E.angle, false); }
    if (op === 'flipv') { E.crop = { x: c.x, y: 1 - c.y - c.h, w: c.w, h: c.h }; setAngle(-E.angle, false); }
    if (!E.cropTouched) autoCrop();
    layout();
  }

  function setAngle(a, redraw = true) {
    E.angle = Math.max(-45, Math.min(45, Math.round(a * 10) / 10));
    if (Math.abs(E.angle) < 0.05) E.angle = 0;
    el.angle.value = E.angle;
    el.angleVal.textContent = `${E.angle > 0 ? '+' : ''}${E.angle.toFixed(1).replace('.0', '')}°`;
    paintSlider(el.angle);
    if (redraw && E.src) { refit(); draw(); }
  }

  function setAspect(a) {
    E.aspect = a;
    el.aspects.querySelectorAll('[data-aspect]').forEach((b) => b.classList.toggle('on', b.dataset.aspect === String(a)));
    if (a !== 'free' && E.src) { E.cropTouched = false; autoCrop(); }
    draw();
  }

  // ---------- layout & drawing ----------

  /// Screen mapping of O's box inside the view: scale s (CSS px per O px) and offset.
  function layout() {
    if (!E || !E.src) return;
    const vw = el.view.clientWidth, vh = el.view.clientHeight;
    const [ow, oh] = oSize();
    const pad = 36;
    const s = Math.min((vw - 2 * pad) / ow, (vh - 2 * pad) / oh);
    E.s = s;
    E.left = (vw - ow * s) / 2;
    E.top = (vh - oh * s) / 2;
    // The canvas covers the whole view, so a straightened picture shows in full (dimmed outside the crop).
    const dpr = window.devicePixelRatio || 1;
    Object.assign(el.canvas.style, { left: '0px', top: '0px', width: `${vw}px`, height: `${vh}px` });
    el.canvas.width = Math.round(vw * dpr);
    el.canvas.height = Math.round(vh * dpr);
    draw();
  }

  let rafPending = false;
  function draw() {
    if (!E || !E.src || rafPending) return;
    rafPending = true;
    requestAnimationFrame(() => {
      rafPending = false;
      if (!E || !E.src) return;
      if (E.adjDirty) { applyAdjust(); E.adjDirty = false; }
      paint();
    });
  }

  function paint() {
    const { W, H } = E;
    const cw = el.canvas.width, ch = el.canvas.height;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, cw, ch);
    ctx.imageSmoothingQuality = 'high';
    const dpr = cw / el.view.clientWidth;
    if (E.compare) {
      // "Before": the untouched picture, fitted into the view.
      const k = Math.min((cw - 72 * dpr) / W, (ch - 72 * dpr) / H);
      ctx.drawImage(E.srcCanvas, (cw - W * k) / 2, (ch - H * k) / 2, W * k, H * k);
      el.crop.classList.add('hide');
      return;
    }
    el.crop.classList.remove('hide');
    const [ow, oh] = oSize();
    const m = E.m;
    ctx.translate((E.left + (ow * E.s) / 2) * dpr, (E.top + (oh * E.s) / 2) * dpr);
    ctx.scale(E.s * dpr, E.s * dpr);
    ctx.rotate(rad(E.angle));
    ctx.transform(m[0], m[2], m[1], m[3], 0, 0);
    ctx.drawImage(E.shown, -W / 2, -H / 2);

    const c = E.crop;
    Object.assign(el.crop.style, {
      left: `${E.left + c.x * ow * E.s}px`,
      top: `${E.top + c.y * oh * E.s}px`,
      width: `${c.w * ow * E.s}px`,
      height: `${c.h * oh * E.s}px`,
    });
    const [w, h] = outSize();
    el.size.textContent = `${w} × ${h}`;
  }

  // ---------- crop dragging ----------

  function setupCropDrag() {
    let drag = null;
    el.crop.addEventListener('pointerdown', (e) => {
      if (!E || e.button !== 0) return;
      e.preventDefault();
      try { el.crop.setPointerCapture(e.pointerId); } catch (_) { /* synthetic events */ }
      drag = { h: e.target.dataset.h || 'move', x: e.clientX, y: e.clientY, c: { ...E.crop } };
      el.crop.classList.add('active');
    });
    el.crop.addEventListener('pointermove', (e) => {
      if (!drag) return;
      const [ow, oh] = oSize();
      const dx = (e.clientX - drag.x) / (E.s * ow), dy = (e.clientY - drag.y) / (E.s * oh);
      E.crop = drag.h === 'move' ? moved(drag.c, dx, dy) : resized(drag.c, drag.h, dx, dy);
      E.cropTouched = true;
      draw();
    });
    const end = () => {
      drag = null;
      el.crop.classList.remove('active');
    };
    el.crop.addEventListener('pointerup', end);
    el.crop.addEventListener('pointercancel', end);
  }

  /// Largest fraction f in [0, 1] with make(f) fitting (make(0) fits).
  function furthest(make) {
    if (fits(make(1))) return make(1);
    let lo = 0, hi = 1;
    for (let i = 0; i < 20; i++) { const mid = (lo + hi) / 2; if (fits(make(mid))) lo = mid; else hi = mid; }
    return make(lo);
  }

  function moved(c, dx, dy) {
    // Slide along an edge: x and y separately.
    const a = furthest((f) => ({ ...c, x: c.x + dx * f }));
    return furthest((f) => ({ ...a, y: a.y + dy * f }));
  }

  function resized(c, h, dx, dy) {
    const [ow, oh] = oSize();
    const r = aspectRatio();
    const minW = MIN_CROP_PX / (E.s * ow), minH = MIN_CROP_PX / (E.s * oh);
    const make = (f) => {
      let x0 = c.x, y0 = c.y, x1 = c.x + c.w, y1 = c.y + c.h;
      if (h.includes('w')) x0 = Math.min(x1 - minW, c.x + dx * f);
      if (h.includes('e')) x1 = Math.max(x0 + minW, c.x + c.w + dx * f);
      if (h.includes('n')) y0 = Math.min(y1 - minH, c.y + dy * f);
      if (h.includes('s')) y1 = Math.max(y0 + minH, c.y + c.h + dy * f);
      if (r) {
        // ratio in normalized units: (w*ow)/(h*oh) = r
        const rn = (r * oh) / ow;
        let w = x1 - x0, hh = y1 - y0;
        if (h === 'n' || h === 's') {
          w = hh * rn;
          const cx = c.x + c.w / 2;
          x0 = cx - w / 2; x1 = cx + w / 2;
        } else if (h === 'e' || h === 'w') {
          hh = w / rn;
          const cy = c.y + c.h / 2;
          y0 = cy - hh / 2; y1 = cy + hh / 2;
        } else {
          // corner: the larger relative change wins, the opposite corner stays
          if (w / rn > hh) hh = w / rn; else w = hh * rn;
          if (h.includes('w')) x0 = x1 - w; else x1 = x0 + w;
          if (h.includes('n')) y0 = y1 - hh; else y1 = y0 + hh;
        }
      }
      return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
    };
    return furthest(make);
  }

  // ---------- sliders ----------

  /// Fill a centred slider from 0 to its value.
  function paintSlider(input) {
    if (input.classList.contains('warm')) return;
    const min = +input.min, max = +input.max, v = +input.value;
    const zero = ((0 - min) / (max - min)) * 100, at = ((v - min) / (max - min)) * 100;
    const start = Math.min(zero, at), len = Math.abs(at - zero);
    input.style.setProperty('--from', len >= 100 ? '0%' : `${(start / (100 - len)) * 100}%`);
    input.style.setProperty('--len', `${len}%`);
  }

  function setAdj(values) {
    Object.assign(E.adj, values);
    for (const [k, v] of Object.entries(E.adj)) {
      const input = el.root.querySelector(`[data-adj="${k}"]`);
      input.value = v;
      paintSlider(input);
      el.root.querySelector(`[data-val="${k}"]`).textContent = v > 0 ? `+${v}` : `${v}`;
    }
    E.adjDirty = true;
    draw();
  }

  // ---------- session ----------

  function dirty() {
    return !!E && (E.m.join() !== ID.join() || E.angle !== 0 || E.cropTouched || !neutral(E.adj) ||
      Math.abs(E.crop.w - 1) > 1e-4 || Math.abs(E.crop.h - 1) > 1e-4);
  }

  /// Full-resolution O size.
  function fullO() {
    return swaps(E.m) ? [E.full[1], E.full[0]] : [E.full[0], E.full[1]];
  }

  /// Output size in pixels; with a locked ratio the height follows the width exactly (edit.rs does the same).
  function outSize() {
    const [fw, fh] = fullO();
    const w = Math.max(1, Math.round(E.crop.w * fw));
    const r = aspectRatio();
    const h = r ? Math.round(w / r) : Math.round(E.crop.h * fh);
    return [w, Math.max(1, Math.min(fh, h))];
  }

  function editPayload() {
    const c = E.crop;
    const full = !E.cropTouched && E.angle === 0 && E.aspect === 'free';
    return {
      m: E.m,
      angle: E.angle,
      crop: full ? [0, 0, 1, 1] : [c.x, c.y, c.w, c.h],
      ratio: full ? null : aspectRatio(),
      ...E.adj,
    };
  }

  async function open({ kind, rel }, h) {
    host = h;
    E = {
      kind, rel, src: null, m: [...ID], angle: 0, crop: { x: 0, y: 0, w: 1, h: 1 }, cropTouched: false,
      aspect: 'free', aspectFlip: false, adj: { exposure: 0, contrast: 0, saturation: 0, warmth: 0 },
      compare: false, adjDirty: false, escAt: 0,
    };
    el.root.classList.remove('hidden');
    el.loading.classList.remove('hidden');
    el.crop.classList.add('hide');
    el.size.textContent = '';
    el.save.disabled = false;
    el.save.textContent = 'Сохранить копию';
    setAspect('free');
    setAngle(0, false);
    setAdj({ exposure: 0, contrast: 0, saturation: 0, warmth: 0 });
    ctx.clearRect(0, 0, el.canvas.width, el.canvas.height);

    const dpr = window.devicePixelRatio || 1;
    const maxSide = Math.min(2560, Math.round(Math.max(el.view.clientWidth, el.view.clientHeight) * dpr * 1.25));
    const session = E;
    try {
      let buf = await host.invoke('edit_source', { kind, rel, maxSide });
      if (E !== session) return;
      if (!(buf instanceof ArrayBuffer)) buf = new Uint8Array(buf).buffer; // JSON fallback of the IPC
      const dv = new DataView(buf);
      const W = dv.getUint32(0, true), H = dv.getUint32(4, true);
      const src = new ImageData(new Uint8ClampedArray(buf, 16, W * H * 4), W, H);
      E.full = [dv.getUint32(8, true), dv.getUint32(12, true)];
      E.W = W; E.H = H;
      E.srcCanvas = Object.assign(document.createElement('canvas'), { width: W, height: H });
      E.srcCanvas.getContext('2d').putImageData(src, 0, 0);
      E.adjCanvas = Object.assign(document.createElement('canvas'), { width: W, height: H });
      E.adjCtx = E.adjCanvas.getContext('2d');
      E.adjData = E.adjCtx.createImageData(W, H);
      E.shown = E.srcCanvas;
      E.src = src;
      autoCrop(); // honours an aspect or angle picked while loading
    } catch (e) {
      if (E === session) close(null);
      host.toast(`Не удалось открыть в редакторе: ${typeof e === 'string' ? e : e.message || e}`, { error: true, ms: 6000 });
      return;
    }
    el.loading.classList.add('hidden');
    layout();
  }

  function close(savedRel) {
    E = null;
    el.root.classList.add('hidden');
    const cb = host && host.onClose;
    if (cb) cb(savedRel);
  }

  function cancel() {
    if (!E) return;
    if (dirty() && Date.now() - E.escAt > 2500) {
      E.escAt = Date.now();
      host.toast('Есть несохранённые правки. Ещё раз Esc или «Отмена», чтобы выйти без сохранения', { ms: 2500 });
      return;
    }
    close(null);
  }

  async function save() {
    if (!E || !E.src || el.save.disabled) return;
    if (!dirty()) return host.toast('Нет изменений');
    el.save.disabled = true;
    el.save.textContent = 'Сохраняю…';
    const session = E;
    try {
      const rel = await host.invoke('save_edit', { kind: E.kind, rel: E.rel, edit: editPayload() });
      if (E === session) close(rel);
    } catch (e) {
      if (E === session) {
        el.save.disabled = false;
        el.save.textContent = 'Сохранить копию';
      }
      host.toast(typeof e === 'string' ? e : String(e), { error: true, ms: 6000 });
    }
  }

  function reset() {
    if (!E) return;
    E.m = [...ID];
    E.cropTouched = false;
    E.aspectFlip = false;
    setAngle(0, false);
    setAspect('free');
    E.crop = { x: 0, y: 0, w: 1, h: 1 };
    setAdj({ exposure: 0, contrast: 0, saturation: 0, warmth: 0 });
    layout();
  }

  function setCompare(on) {
    if (!E) return;
    E.compare = on;
    el.compare.classList.toggle('on', on);
    draw();
  }

  // ---------- wiring ----------

  el.root.querySelectorAll('[data-op]').forEach((b) => b.addEventListener('click', () => E && E.src && turn(b.dataset.op)));
  el.aspects.querySelectorAll('[data-aspect]').forEach((b) =>
    b.addEventListener('click', () => {
      if (!E) return;
      setAspect(b.dataset.aspect);
    })
  );
  $('ed-aspect-flip').addEventListener('click', () => {
    if (!E || E.aspect === 'free') return;
    E.aspectFlip = !E.aspectFlip;
    setAspect(E.aspect);
  });
  el.angle.addEventListener('input', () => E && setAngle(+el.angle.value));
  el.angle.addEventListener('dblclick', () => E && setAngle(0));
  el.root.querySelectorAll('[data-adj]').forEach((input) => {
    input.addEventListener('input', () => E && setAdj({ [input.dataset.adj]: +input.value }));
    input.addEventListener('dblclick', () => E && setAdj({ [input.dataset.adj]: 0 }));
  });
  $('ed-auto').addEventListener('click', () => E && E.src && autoAdjust());
  $('ed-reset').addEventListener('click', reset);
  $('ed-cancel').addEventListener('click', () => { if (E) { E.escAt = Date.now() - 10000; close(null); } });
  el.save.addEventListener('click', save);
  el.compare.addEventListener('pointerdown', () => setCompare(true));
  el.compare.addEventListener('pointerup', () => setCompare(false));
  el.compare.addEventListener('pointerleave', () => E && E.compare && setCompare(false));
  new ResizeObserver(() => E && layout()).observe(el.view);
  setupCropDrag();

  /// Keys while the editor is open. Returns true when handled.
  function key(e) {
    if (!E) return false;
    if ((e.ctrlKey || e.metaKey) && e.code === 'KeyS') { e.preventDefault(); save(); return true; }
    if (e.ctrlKey || e.metaKey || e.altKey) return true;
    switch (e.code) {
      case 'Escape': cancel(); break;
      case 'BracketLeft': E.src && turn('ccw'); break;
      case 'BracketRight': E.src && turn('cw'); break;
      case 'KeyH': E.src && turn('fliph'); break;
      case 'KeyV': E.src && turn('flipv'); break;
      case 'KeyA': E.src && autoAdjust(); break;
      case 'Backslash': if (!e.repeat) setCompare(true); break;
      case 'Enter': case 'NumpadEnter': save(); break;
      default: return true; // swallow sorting keys while editing
    }
    e.preventDefault();
    return true;
  }

  function keyUp(e) {
    if (E && e.code === 'Backslash') setCompare(false);
  }

  return { open, key, keyUp, isOpen: () => !!E };
})();
