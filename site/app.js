const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

function formatBytes(n) {
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  if (n >= 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${n} B`;
}

function formatTime(ms, durationMs) {
  const clamped = Math.max(0, Math.round(ms));
  if (durationMs >= 60000) {
    const min = Math.floor(clamped / 60000);
    const sec = Math.floor((clamped % 60000) / 1000);
    const tenths = Math.floor((clamped % 1000) / 100);
    return `${String(min).padStart(2, '0')}:${String(sec).padStart(2, '0')}.${tenths}`;
  }
  return `${clamped} ms`;
}

class VecanimWasm {
  constructor(instance) {
    this.exports = instance.exports;
    this.memory = this.exports.memory;
    this.handles = new Map();
    this.outPtr = 0;
    this.outCap = 0;
  }

  static async load(url) {
    const resp = await fetch(url);
    if (!resp.ok) throw new Error(`Failed to fetch ${url} (${resp.status})`);
    const bytes = await resp.arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, {});
    return new VecanimWasm(instance);
  }

  hasAsset(id) {
    return this.handles.has(id);
  }

  loadAsset(id, u8) {
    const ptr = this.exports.wasm_alloc(u8.length);
    if (!ptr) throw new Error(`wasm_alloc failed for ${id}`);
    new Uint8Array(this.memory.buffer, ptr, u8.length).set(u8);
    const handle = this.exports.load_va01(ptr, u8.length);
    this.exports.wasm_dealloc(ptr, u8.length);
    if (handle < 0) throw new Error(`load_va01 failed (${handle}) for ${id}`);
    this.handles.set(id, handle);
    return handle;
  }

  getHeaderTag(id) {
    const handle = this.handles.get(id);
    if (handle === undefined || !this.exports.asset_version) return '';
    const ver = this.exports.asset_version(handle);
    const cb = this.exports.asset_codec_byte ? this.exports.asset_codec_byte(handle) : 0;
    if (ver < 0 || cb < 0) return '';
    const pathNames = ['raw-f32', 'qpath-intra', 'gop-1hop', 'gop-chain'];
    const pName = pathNames[cb & 0x03] || `codec-${cb & 0x03}`;
    const lz4 = ((cb >> 2) & 0x03) === 1 ? '+lz4' : '';
    return `v${ver} ${pName}${lz4}`;
  }

  ensureOut(byteLen) {
    if (byteLen <= this.outCap && this.outPtr) return this.outPtr;
    if (this.outPtr) this.exports.wasm_dealloc(this.outPtr, this.outCap);
    this.outPtr = this.exports.wasm_alloc(byteLen);
    this.outCap = byteLen;
    return this.outPtr;
  }

  renderToCanvas(id, canvas, timeMs, tintRgb, forceStream) {
    const handle = this.handles.get(id);
    if (handle === undefined || !canvas) return null;
    const w = canvas.width;
    const h = canvas.height;
    if (w <= 0 || h <= 0) return null;
    const byteLen = w * h * 4;
    const outPtr = this.ensureOut(byteLen);
    if (!outPtr) return null;

    const t0 = performance.now();
    const rc = this.exports.render_rgba(
      handle,
      w,
      h,
      Math.max(0, Math.round(timeMs)),
      tintRgb ? tintRgb[0] : 0,
      tintRgb ? tintRgb[1] : 0,
      tintRgb ? tintRgb[2] : 0,
      tintRgb ? 1 : 0,
      forceStream ? 1 : 0,
      outPtr
    );
    const elapsedMs = performance.now() - t0;
    if (rc !== 0) return null;

    const rgba = new Uint8ClampedArray(this.memory.buffer, outPtr, byteLen);
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;
    const img = new ImageData(new Uint8ClampedArray(rgba), w, h);
    ctx.putImageData(img, 0, 0);
    return elapsedMs;
  }

  setRigState(id, st) {
    const handle = this.handles.get(id);
    if (handle === undefined) return;
    if (this.exports.set_rig_state) {
      this.exports.set_rig_state(
        handle,
        st.gazeX,
        st.gazeY,
        st.mouth,
        st.manualBlink,
        st.autoBlink ? 1 : 0,
        st.autoBreath ? 1 : 0,
        st.manualBreath,
        st.physics ? 1 : 0
      );
    } else if (this.exports.set_rig_controls) {
      this.exports.set_rig_controls(handle, st.gazeX, st.gazeY, st.mouth);
    }
  }

  triggerRigImpulse(id, ix, iy) {
    const handle = this.handles.get(id);
    if (handle === undefined || !this.exports.trigger_rig_impulse) return;
    this.exports.trigger_rig_impulse(handle, ix, iy);
  }

  resetRig(id) {
    const handle = this.handles.get(id);
    if (handle === undefined || !this.exports.reset_rig) return;
    this.exports.reset_rig(handle);
  }

  renderRigToCanvas(id, canvas, dtSecs, tintRgb) {
    const handle = this.handles.get(id);
    if (handle === undefined || !canvas || !this.exports.render_rig_rgba) return null;
    const w = canvas.width;
    const h = canvas.height;
    if (w <= 0 || h <= 0) return null;
    const byteLen = w * h * 4;
    const outPtr = this.ensureOut(byteLen);
    if (!outPtr) return null;

    const t0 = performance.now();
    const rc = this.exports.render_rig_rgba(
      handle,
      w,
      h,
      dtSecs,
      tintRgb ? tintRgb[0] : 0,
      tintRgb ? tintRgb[1] : 0,
      tintRgb ? tintRgb[2] : 0,
      tintRgb ? 1 : 0,
      outPtr
    );
    const elapsedMs = performance.now() - t0;
    if (rc !== 0) return null;

    const rgba = new Uint8ClampedArray(this.memory.buffer, outPtr, byteLen);
    const ctx = canvas.getContext('2d');
    if (!ctx) return null;
    const img = new ImageData(new Uint8ClampedArray(rgba), w, h);
    ctx.putImageData(img, 0, 0);
    return elapsedMs;
  }

  emitSvg(id, timeMs, tintRgb) {
    const handle = this.handles.get(id);
    if (handle === undefined) return '';
    const ptr = this.exports.emit_svg_frame(
      handle,
      Math.max(0, Math.round(timeMs)),
      tintRgb ? tintRgb[0] : 0,
      tintRgb ? tintRgb[1] : 0,
      tintRgb ? tintRgb[2] : 0,
      tintRgb ? 1 : 0
    );
    const len = this.exports.last_svg_len();
    if (!ptr || !len) return '';
    const slice = new Uint8Array(this.memory.buffer, ptr, len);
    return new TextDecoder().decode(slice);
  }
}

// Copy command buttons
document.querySelectorAll('[data-copy]').forEach((btn) => {
  btn.addEventListener('click', async () => {
    const text = btn.getAttribute('data-copy');
    try {
      await navigator.clipboard.writeText(text);
      const prev = btn.textContent;
      btn.textContent = 'Copied';
      setTimeout(() => { btn.textContent = prev; }, 1400);
    } catch {
      btn.textContent = 'Select';
    }
  });
});

// Accessible tablists (targets switcher)
document.querySelectorAll('[data-switch]').forEach((sw) => {
  const tabs = [...sw.querySelectorAll('[role="tab"]')];
  const panels = [...sw.querySelectorAll('[role="tabpanel"]')];
  const activate = (tab) => {
    tabs.forEach((t) => {
      const sel = t === tab;
      t.setAttribute('aria-selected', sel ? 'true' : 'false');
      t.tabIndex = sel ? 0 : -1;
    });
    panels.forEach((p) => {
      p.hidden = p.id !== tab.getAttribute('aria-controls');
    });
  };
  tabs.forEach((tab, idx) => {
    tab.addEventListener('click', () => activate(tab));
    tab.addEventListener('keydown', (e) => {
      if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
        e.preventDefault();
        const next = tabs[(idx + (e.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length];
        activate(next);
        next.focus();
      }
    });
  });
});

// Scroll-triggered reveal choreography (respects prefers-reduced-motion)
const revealEls = [...document.querySelectorAll('.reveal')];
if (reducedMotion || !('IntersectionObserver' in window)) {
  revealEls.forEach((el) => el.classList.add('is-visible'));
} else {
  const revealObs = new IntersectionObserver(
    (entries) => {
      entries.forEach((e) => {
        if (e.isIntersecting) {
          e.target.classList.add('is-visible');
          revealObs.unobserve(e.target);
        }
      });
    },
    { threshold: 0.08, rootMargin: '0px 0px -24px 0px' }
  );
  revealEls.forEach((el) => revealObs.observe(el));
}

// Primary navigation scrollspy
const navLinks = [...document.querySelectorAll('.nav-links a[href^="#"]')]
  .map((a) => ({ a, section: document.getElementById(a.getAttribute('href').slice(1)) }))
  .filter(({ section }) => section);
let spyFrame = 0;
const updateScrollSpy = () => {
  spyFrame = 0;
  const probe = window.innerHeight * 0.45;
  let current = null;
  navLinks.forEach((entry) => {
    if (entry.section.getBoundingClientRect().top <= probe) current = entry;
  });
  navLinks.forEach((entry) => {
    if (entry === current) entry.a.setAttribute('aria-current', 'location');
    else entry.a.removeAttribute('aria-current');
  });
};
window.addEventListener('scroll', () => {
  if (!spyFrame) spyFrame = requestAnimationFrame(updateScrollSpy);
}, { passive: true });
updateScrollSpy();

// Stacked mobile tables label each cell with its column header
document.querySelectorAll('.crates-table').forEach((table) => {
  const headers = [...table.querySelectorAll('thead th')].map((th) => th.textContent.trim());
  table.querySelectorAll('tbody tr').forEach((row) => {
    [...row.children].forEach((cell, i) => {
      if (i > 0 && headers[i]) cell.dataset.label = headers[i];
    });
  });
});

// Interactive Character Studio action preset choreography
const RIG_PRESETS = {
  idle: {
    label: 'Idle',
    eval: () => null,
  },
  greet: {
    label: 'Greet',
    eval: (t) => ({
      gazeX: 0.25 * Math.sin(t * 2.1),
      gazeY: -0.18 + 0.1 * Math.sin(t * 4.2),
      mouth: 0.65 + 0.18 * Math.sin(t * 3.4),
      manualBlink: Math.sin(t * 1.4) > 0.82 ? 1.0 : 0.0,
      autoBlink: true,
    }),
  },
  happy_blink: {
    label: 'Happy Blink',
    eval: (t) => ({
      gazeX: 0.35 * Math.sin(t * 1.8),
      gazeY: -0.12 + 0.12 * Math.cos(t * 3.6),
      mouth: 0.85,
      manualBlink: 1.0,
      autoBlink: false,
    }),
  },
  look_around: {
    label: 'Look Around',
    eval: (t) => ({
      gazeX: 0.85 * Math.sin(t * 1.45),
      gazeY: 0.42 * Math.sin(t * 2.9 + 0.6),
      mouth: 0.08 + 0.12 * Math.max(0, Math.sin(t * 1.45)),
      manualBlink: 0.0,
      autoBlink: true,
    }),
  },
  talk: {
    label: 'Talk',
    eval: (t) => {
      const syl = 0.5 + 0.5 * Math.sin(t * 11.5) * Math.cos(t * 4.7);
      return {
        gazeX: 0.22 * Math.sin(t * 1.6),
        gazeY: 0.14 * Math.sin(t * 3.1),
        mouth: Math.max(0.05, Math.min(1.0, syl * 0.95)),
        manualBlink: 0.0,
        autoBlink: true,
      };
    },
  },
  nod: {
    label: 'Nod',
    eval: (t) => ({
      gazeX: 0.12 * Math.sin(t * 1.2),
      gazeY: 0.65 * Math.sin(t * 5.2),
      mouth: 0.35 + 0.15 * Math.max(0, -Math.sin(t * 5.2)),
      manualBlink: 0.0,
      autoBlink: true,
    }),
  },
};

async function boot() {
  const navBrandCanvas = document.getElementById('nav-brand-canvas');
  const footerBrandCanvas = document.getElementById('footer-brand-canvas');
  const heroCanvas = document.getElementById('hero-canvas');
  const heroStatus = document.getElementById('hero-status');
  const heroScrubber = document.getElementById('hero-scrubber');
  const heroTime = document.getElementById('hero-time');
  const heroPlay = document.getElementById('hero-play');
  const metaTitle = document.getElementById('meta-title');
  const metaSource = document.getElementById('meta-source');
  const metaVa01 = document.getElementById('meta-va01');
  const metaRender = document.getElementById('meta-render');
  const metaMode = document.getElementById('meta-mode');
  const heroInstrument = heroCanvas?.closest('[data-loop]');
  const heroTabs = [...document.querySelectorAll('#hero-scene-tabs [data-scene]')];

  // Dedicated Character Studio elements
  const rigCanvas = document.getElementById('rig-canvas');
  const rigStatus = document.getElementById('rig-status');
  const rigMetaRender = document.getElementById('rig-meta-render');
  const rigMetaSize = document.getElementById('rig-meta-size');
  const rigMetaSpec = document.getElementById('rig-meta-spec');
  const rigActivePresetEl = document.getElementById('rig-active-preset');
  const rigModelTabs = [...document.querySelectorAll('#rig-model-tabs [data-rig-model]')];
  const rigPresetBtns = [...document.querySelectorAll('#rig-presets [data-rig-preset]')];
  const rigGxEl = document.getElementById('rig-gx');
  const rigGyEl = document.getElementById('rig-gy');
  const rigMouthEl = document.getElementById('rig-mouth');
  const rigBlinkEl = document.getElementById('rig-blink');
  const rigBreathEl = document.getElementById('rig-breath');
  const rigValGx = document.getElementById('rig-val-gx');
  const rigValGy = document.getElementById('rig-val-gy');
  const rigValMouth = document.getElementById('rig-val-mouth');
  const rigValBlink = document.getElementById('rig-val-blink');
  const rigValBreath = document.getElementById('rig-val-breath');
  const rigOptPointer = document.getElementById('rig-opt-pointer');
  const rigOptBlink = document.getElementById('rig-opt-blink');
  const rigOptBreath = document.getElementById('rig-opt-breath');
  const rigOptPhysics = document.getElementById('rig-opt-physics');
  const rigBounceBtn = document.getElementById('rig-bounce-btn');
  const rigResetBtn = document.getElementById('rig-reset-btn');
  const rigSection = document.getElementById('characters');

  const [wasm, manifest] = await Promise.all([
    VecanimWasm.load('./assets/vecanim.wasm'),
    fetch('./assets/va/manifest.json').then((r) => {
      if (!r.ok) throw new Error(`manifest.json failed (${r.status})`);
      return r.json();
    }),
  ]);

  const byId = new Map();
  manifest.forEach((item) => byId.set(item.id, item));

  // Hero timeline state (separated from characters)
  let activeSceneId = 'smil_orbital';
  let customTint = null;
  let playing = !reducedMotion;
  const initialHero = byId.get(activeSceneId);
  let playheadMs = playing ? 0 : Math.min(360, initialHero?.durationMs ?? 360);
  let heroVisible = true;
  let rigVisible = true;
  let footerVisible = false;
  let lastTs = performance.now();

  if (heroPlay && reducedMotion) {
    heroPlay.textContent = 'Play';
  }

  // Dedicated Character Studio state
  let activeRigId = 'puppet_vector';
  let activePreset = 'idle';
  let presetElapsed = 0;
  const rigState = {
    gazeX: 0,
    gazeY: 0,
    mouth: 0,
    manualBlink: 0,
    autoBlink: true,
    autoBreath: true,
    manualBreath: 0,
    physics: true,
    pointerFollow: true,
  };

  function resolveTint(info) {
    if (!info || !info.recolorable) return null;
    if (customTint) return customTint;
    return info.accent || [255, 107, 43];
  }

  function syncCanvasDpr(canvas, maxDim = 840) {
    if (!canvas) return;
    const dpr = Math.max(2, Math.min(window.devicePixelRatio || 1, 3));
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const w = Math.min(maxDim, Math.max(48, Math.round(rect.width * dpr)));
    const h = Math.min(maxDim, Math.max(48, Math.round(rect.height * dpr)));
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
  }

  function syncRigUiControls() {
    if (rigGxEl) rigGxEl.value = String(Math.round(rigState.gazeX * 100));
    if (rigGyEl) rigGyEl.value = String(Math.round(rigState.gazeY * 100));
    if (rigMouthEl) rigMouthEl.value = String(Math.round(rigState.mouth * 100));
    if (rigBlinkEl) rigBlinkEl.value = String(Math.round(rigState.manualBlink * 100));
    if (rigBreathEl) {
      rigBreathEl.disabled = rigState.autoBreath;
      rigBreathEl.value = String(Math.round(rigState.manualBreath * 100));
    }
    if (rigValGx) rigValGx.textContent = `${Math.round(rigState.gazeX * 100)}%`;
    if (rigValGy) rigValGy.textContent = `${Math.round(rigState.gazeY * 100)}%`;
    if (rigValMouth) rigValMouth.textContent = `${Math.round(rigState.mouth * 100)}%`;
    if (rigValBlink) rigValBlink.textContent = `${Math.round(rigState.manualBlink * 100)}%`;
    if (rigValBreath) {
      rigValBreath.textContent = rigState.autoBreath ? 'Auto' : `${Math.round(rigState.manualBreath * 100)}%`;
    }
    if (rigOptPointer) rigOptPointer.checked = rigState.pointerFollow;
    if (rigOptBlink) rigOptBlink.checked = rigState.autoBlink;
    if (rigOptBreath) rigOptBreath.checked = rigState.autoBreath;
    if (rigOptPhysics) rigOptPhysics.checked = rigState.physics;
  }

  function setActivePreset(name) {
    if (!RIG_PRESETS[name]) return;
    activePreset = name;
    presetElapsed = 0;
    rigPresetBtns.forEach((b) => {
      b.classList.toggle('is-active', b.getAttribute('data-rig-preset') === name);
    });
    if (rigActivePresetEl) rigActivePresetEl.textContent = RIG_PRESETS[name].label;
    if (name === 'idle') {
      rigState.gazeX = 0;
      rigState.gazeY = 0;
      rigState.mouth = 0;
      rigState.manualBlink = 0;
      rigState.autoBlink = true;
      syncRigUiControls();
    } else if (name === 'nod' || name === 'greet') {
      wasm.triggerRigImpulse(activeRigId, 0.35, -0.45);
    }
  }

  function updateRigMeta() {
    const info = byId.get(activeRigId);
    if (!info) return;
    if (rigMetaSize) {
      rigMetaSize.textContent = `${formatBytes(info.va01Bytes)} (${wasm.getHeaderTag(activeRigId) || 'VA01'})`;
    }
    if (rigMetaSpec) {
      rigMetaSpec.textContent = info.sourceFormat;
    }
  }

  function drawRigFrame(dtSecs = 1 / 60) {
    const info = byId.get(activeRigId);
    if (!info || !rigCanvas || !wasm.hasAsset(activeRigId)) return;
    try {
      wasm.setRigState(activeRigId, rigState);
      const ms = wasm.renderRigToCanvas(activeRigId, rigCanvas, dtSecs, resolveTint(info));
      if (ms !== null && rigMetaRender) {
        rigMetaRender.textContent = `${ms.toFixed(2)} ms`;
      }
      if (rigStatus) rigStatus.hidden = true;
    } catch (err) {
      console.error('Rig render failed:', err);
    }
  }

  function selectRigModel(id) {
    if (!byId.has(id)) return;
    activeRigId = id;
    rigModelTabs.forEach((t) => {
      t.setAttribute('aria-selected', t.getAttribute('data-rig-model') === id ? 'true' : 'false');
    });
    updateRigMeta();
    if (wasm.hasAsset(id)) {
      if (rigStatus) rigStatus.hidden = true;
      drawRigFrame(1 / 60);
    } else {
      const item = byId.get(id);
      if (item) {
        if (rigStatus) {
          rigStatus.textContent = `Loading ${item.title} (${formatBytes(item.va01Bytes)})…`;
          rigStatus.hidden = false;
        }
        loadOne(item, 0).catch((err) => {
          console.error(err);
          if (rigStatus && activeRigId === id) {
            rigStatus.textContent = `Failed to load ${item.title}`;
            rigStatus.hidden = false;
          }
        });
      }
    }
  }

  rigModelTabs.forEach((btn) => {
    btn.addEventListener('click', () => selectRigModel(btn.getAttribute('data-rig-model')));
  });

  rigPresetBtns.forEach((btn) => {
    btn.addEventListener('click', () => {
      setActivePreset(btn.getAttribute('data-rig-preset'));
      drawRigFrame(1 / 60);
    });
  });

  function onManualSliderChange() {
    if (activePreset !== 'idle') {
      activePreset = 'idle';
      rigPresetBtns.forEach((b) => {
        b.classList.toggle('is-active', b.getAttribute('data-rig-preset') === 'idle');
      });
      if (rigActivePresetEl) rigActivePresetEl.textContent = 'Manual';
    }
    syncRigUiControls();
    drawRigFrame(0);
  }

  rigGxEl?.addEventListener('input', () => {
    rigState.gazeX = Number(rigGxEl.value) / 100;
    rigState.pointerFollow = false;
    onManualSliderChange();
  });
  rigGyEl?.addEventListener('input', () => {
    rigState.gazeY = Number(rigGyEl.value) / 100;
    rigState.pointerFollow = false;
    onManualSliderChange();
  });
  rigMouthEl?.addEventListener('input', () => {
    rigState.mouth = Number(rigMouthEl.value) / 100;
    onManualSliderChange();
  });
  rigBlinkEl?.addEventListener('input', () => {
    rigState.manualBlink = Number(rigBlinkEl.value) / 100;
    if (rigState.manualBlink > 0) rigState.autoBlink = false;
    onManualSliderChange();
  });
  rigBreathEl?.addEventListener('input', () => {
    rigState.manualBreath = Number(rigBreathEl.value) / 100;
    onManualSliderChange();
  });

  rigOptPointer?.addEventListener('change', () => {
    rigState.pointerFollow = rigOptPointer.checked;
  });
  rigOptBlink?.addEventListener('change', () => {
    rigState.autoBlink = rigOptBlink.checked;
    if (rigState.autoBlink) rigState.manualBlink = 0;
    syncRigUiControls();
    drawRigFrame(0);
  });
  rigOptBreath?.addEventListener('change', () => {
    rigState.autoBreath = rigOptBreath.checked;
    syncRigUiControls();
    drawRigFrame(0);
  });
  rigOptPhysics?.addEventListener('change', () => {
    rigState.physics = rigOptPhysics.checked;
    drawRigFrame(0);
  });

  rigBounceBtn?.addEventListener('click', () => {
    rigState.physics = true;
    syncRigUiControls();
    wasm.triggerRigImpulse(activeRigId, 1.15, -0.7);
  });

  rigResetBtn?.addEventListener('click', () => {
    wasm.resetRig(activeRigId);
    rigState.gazeX = 0;
    rigState.gazeY = 0;
    rigState.mouth = 0;
    rigState.manualBlink = 0;
    rigState.autoBlink = true;
    rigState.autoBreath = true;
    rigState.manualBreath = 0;
    rigState.physics = true;
    rigState.pointerFollow = true;
    setActivePreset('idle');
    syncRigUiControls();
    drawRigFrame(0);
  });

  if (rigCanvas) {
    rigCanvas.addEventListener('pointermove', (e) => {
      if (!rigState.pointerFollow) return;
      const rect = rigCanvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      if (activePreset !== 'idle') setActivePreset('idle');
      rigState.gazeX = Math.max(-1, Math.min(1, ((e.clientX - rect.left) / rect.width) * 2 - 1));
      rigState.gazeY = Math.max(-1, Math.min(1, ((e.clientY - rect.top) / rect.height) * 2 - 1));
      syncRigUiControls();
      if (reducedMotion) drawRigFrame(0);
    });
    rigCanvas.addEventListener('pointerleave', () => {
      if (!rigState.pointerFollow || activePreset !== 'idle') return;
      rigState.gazeX = 0;
      rigState.gazeY = 0;
      syncRigUiControls();
      if (reducedMotion) drawRigFrame(0);
    });
    rigCanvas.addEventListener('click', () => {
      rigState.mouth = rigState.mouth > 0.3 ? 0.0 : 0.85;
      wasm.triggerRigImpulse(activeRigId, 0.4, -0.5);
      syncRigUiControls();
      drawRigFrame(1 / 60);
    });
  }

  // Hero timeline controls
  function updateHeroMeta() {
    const info = byId.get(activeSceneId);
    if (!info) return;
    if (metaTitle) metaTitle.textContent = info.title;
    if (metaSource) metaSource.textContent = info.sourceFormat;
    if (metaVa01) metaVa01.textContent = `${formatBytes(info.va01Bytes)} / ${formatBytes(info.sourceBytes)}`;
    if (metaMode) {
      const hdr = wasm.getHeaderTag(activeSceneId);
      const base = info.tab5Fps
        ? `${info.zeroAlloc ? 'zero-alloc' : 'alloc'} · ${info.tab5Fps}`
        : (info.zeroAlloc ? 'zero-alloc stream' : 'alloc compositing');
      metaMode.textContent = hdr ? `${base} · ${hdr}` : base;
    }
    if (heroScrubber) {
      heroScrubber.max = String(info.durationMs);
      heroScrubber.step = '16';
      heroScrubber.value = String(Math.round(playheadMs % info.durationMs));
    }
  }

  function drawHeroFrame(tMs) {
    const info = byId.get(activeSceneId);
    if (!info || !heroCanvas || !wasm.hasAsset(activeSceneId)) return;
    try {
      const ms = wasm.renderToCanvas(
        activeSceneId,
        heroCanvas,
        tMs,
        resolveTint(info),
        info.zeroAlloc
      );
      if (heroTime) heroTime.textContent = formatTime(tMs, info.durationMs);
      if (heroScrubber) heroScrubber.value = String(Math.round(tMs));
      if (ms !== null && metaRender) {
        metaRender.textContent = `${ms.toFixed(2)} ms`;
      }
      if (heroStatus) heroStatus.hidden = true;
    } catch (err) {
      console.error('Hero render failed:', err);
    }
  }

  function selectHeroScene(id, scrollIntoView = false) {
    const item = byId.get(id);
    if (!item) return;
    activeSceneId = id;
    playheadMs = playing ? 0 : Math.min(360, item.durationMs);
    heroTabs.forEach((b) => {
      b.setAttribute('aria-selected', b.getAttribute('data-scene') === id ? 'true' : 'false');
    });
    document.querySelectorAll('#kubai-gallery [data-pick-scene]').forEach((cell) => {
      cell.classList.toggle('is-selected', cell.getAttribute('data-pick-scene') === id);
    });
    updateHeroMeta();
    if (wasm.hasAsset(id)) {
      if (heroStatus) heroStatus.hidden = true;
      drawHeroFrame(playheadMs);
    } else {
      if (heroStatus) {
        heroStatus.textContent = `Loading ${item.title} (${formatBytes(item.va01Bytes)})…`;
        heroStatus.hidden = false;
      }
      loadOne(item, 0).catch((err) => {
        console.error(err);
        if (heroStatus && activeSceneId === id) {
          heroStatus.textContent = `Failed to load ${item.title}`;
          heroStatus.hidden = false;
        }
      });
    }
    if (scrollIntoView && heroInstrument) {
      heroInstrument.scrollIntoView({ behavior: reducedMotion ? 'auto' : 'smooth', block: 'center' });
    }
  }

  heroTabs.forEach((btn) => {
    btn.addEventListener('click', () => selectHeroScene(btn.getAttribute('data-scene')));
  });

  // Swatch bar: Default | Custom tints
  const swatchButtons = [...document.querySelectorAll('[data-tint]')];
  swatchButtons.forEach((sw) => {
    sw.addEventListener('click', () => {
      const val = sw.getAttribute('data-tint');
      customTint = val === 'default' ? null : val.split(',').map(Number);
      swatchButtons.forEach((b) => b.setAttribute('aria-pressed', b === sw ? 'true' : 'false'));
      drawHeroFrame(playheadMs);
      renderMiniGallery(playheadMs);
      updatePinInfo();
    });
  });

  if (heroScrubber) {
    heroScrubber.addEventListener('input', () => {
      playing = false;
      if (heroPlay) heroPlay.textContent = 'Play';
      playheadMs = Number(heroScrubber.value);
      drawHeroFrame(playheadMs);
    });
  }

  function toggleHeroPlay() {
    playing = !playing;
    if (heroPlay) heroPlay.textContent = playing ? 'Pause' : 'Play';
    lastTs = performance.now();
  }

  heroPlay?.addEventListener('click', toggleHeroPlay);
  heroCanvas?.addEventListener('click', toggleHeroPlay);

  if (heroInstrument) {
    new IntersectionObserver(([e]) => { heroVisible = e.isIntersecting; }).observe(heroInstrument);
  }
  if (rigSection) {
    new IntersectionObserver(([e]) => { rigVisible = e.isIntersecting; }).observe(rigSection);
  }
  if (footerBrandCanvas) {
    new IntersectionObserver(([e]) => { footerVisible = e.isIntersecting; }).observe(footerBrandCanvas);
  }

  // Kubai live gallery + filter + click-to-inspect
  const galleryEl = document.getElementById('kubai-gallery');
  const miniCanvases = [...document.querySelectorAll('[data-va01-canvas]')];
  const miniCanvasById = new Map();
  miniCanvases.forEach((c) => miniCanvasById.set(c.getAttribute('data-va01-canvas'), c));

  let miniVisible = true;
  if (galleryEl) {
    new IntersectionObserver(([e]) => { miniVisible = e.isIntersecting; }).observe(galleryEl);
  }

  const filterButtons = [...document.querySelectorAll('#kubai-filters [data-kubai-filter]')];
  filterButtons.forEach((btn) => {
    btn.addEventListener('click', () => {
      const style = btn.getAttribute('data-kubai-filter');
      filterButtons.forEach((b) => b.setAttribute('aria-selected', b === btn ? 'true' : 'false'));
      document.querySelectorAll('#kubai-gallery [data-kubai-style]').forEach((card) => {
        const shouldHide = style !== 'all' && card.getAttribute('data-kubai-style') !== style;
        card.hidden = shouldHide;
        if (!shouldHide) {
          const cv = card.querySelector('canvas');
          if (cv) syncCanvasDpr(cv, 224);
        }
      });
      renderMiniGallery(performance.now());
    });
  });

  document.querySelectorAll('#kubai-gallery [data-pick-scene]').forEach((card) => {
    card.addEventListener('click', () => {
      selectHeroScene(card.getAttribute('data-pick-scene'), true);
    });
  });

  function renderMiniOne(id, nowMs, idx = 0) {
    const canvas = miniCanvasById.get(id);
    const info = byId.get(id);
    if (!canvas || !info || !wasm.hasAsset(id)) return;
    if (canvas.closest('.kubai-cell')?.hidden) return;
    const t = (nowMs + idx * 140) % info.durationMs;
    try {
      wasm.renderToCanvas(id, canvas, t, resolveTint(info), info.zeroAlloc);
    } catch (err) {
      console.error(`Mini render failed for ${id}:`, err);
    }
  }

  function renderMiniGallery(nowMs) {
    miniCanvases.forEach((canvas, idx) => {
      renderMiniOne(canvas.getAttribute('data-va01-canvas'), nowMs, idx);
    });
  }

  // Pinned Pipeline Inspector
  const pinCanvas = document.getElementById('pin-canvas');
  const pinSvgCode = document.getElementById('pin-svg-code');
  const pinSize = document.getElementById('pin-size');
  const pinDuration = document.getElementById('pin-duration');
  const pinPath = document.getElementById('pin-path');
  let pinSceneId = 'smil_orbital';
  let pinVisible = false;
  if (pinCanvas) {
    new IntersectionObserver(([e]) => { pinVisible = e.isIntersecting; }).observe(pinCanvas);
  }

  function updatePinInfo() {
    const info = byId.get(pinSceneId);
    if (!info) return;
    const hdr = wasm.getHeaderTag(pinSceneId);
    if (pinSize) pinSize.textContent = `${formatBytes(info.va01Bytes)} from ${formatBytes(info.sourceBytes)}`;
    if (pinDuration) pinDuration.textContent = hdr ? `${info.durationMs} ms · ${hdr}` : `${info.durationMs} ms loop`;
    if (pinPath) pinPath.textContent = info.zeroAlloc ? 'render_stream (0 B heap)' : 'render_asset (alloc)';
    if (pinSvgCode && wasm.hasAsset(pinSceneId)) {
      const svg = wasm.emitSvg(pinSceneId, 0, resolveTint(info));
      pinSvgCode.textContent = svg.length > 260 ? `${svg.slice(0, 260)}…` : svg;
    }
  }

  function drawPinFrame(tMs) {
    const info = byId.get(pinSceneId);
    if (!pinCanvas || !info || !wasm.hasAsset(pinSceneId)) return;
    try {
      wasm.renderToCanvas(pinSceneId, pinCanvas, tMs, resolveTint(info), info.zeroAlloc);
    } catch (err) {
      console.error('Pin render failed:', err);
    }
  }

  document.querySelectorAll('[data-pin-scene]').forEach((panel) => {
    const pick = () => {
      const id = panel.getAttribute('data-pin-scene');
      if (!byId.has(id)) return;
      pinSceneId = id;
      document.querySelectorAll('[data-pin-scene]').forEach((p) => {
        p.classList.toggle('is-active', p === panel);
      });
      updatePinInfo();
      drawPinFrame(240);
    };
    const btn = panel.querySelector('[data-pin-pick]');
    if (btn) btn.addEventListener('click', pick);
    new IntersectionObserver(
      (entries) => {
        entries.forEach((e) => {
          if (e.isIntersecting) pick();
        });
      },
      { rootMargin: '-35% 0px -45% 0px' }
    ).observe(panel);
  });

  function syncAllCanvases() {
    syncCanvasDpr(navBrandCanvas, 96);
    syncCanvasDpr(footerBrandCanvas, 144);
    syncCanvasDpr(heroCanvas, 840);
    syncCanvasDpr(rigCanvas, 840);
    syncCanvasDpr(pinCanvas, 720);
    miniCanvases.forEach((c) => syncCanvasDpr(c, 224));
  }
  syncAllCanvases();
  window.addEventListener('resize', () => {
    syncAllCanvases();
    drawHeroFrame(playheadMs);
    drawRigFrame(0);
    renderMiniGallery(playheadMs);
    drawPinFrame(playheadMs);
  });

  // Progressive fault-isolated asset loader
  const inflightLoads = new Map();

  function loadOne(item, idx) {
    if (wasm.hasAsset(item.id)) return Promise.resolve();
    const existing = inflightLoads.get(item.id);
    if (existing) return existing;
    const promise = (async () => {
      const resp = await fetch(`./${item.file}`);
      if (!resp.ok) throw new Error(`Fetch ${item.file} failed (${resp.status})`);
      const bytes = new Uint8Array(await resp.arrayBuffer());
      if (!wasm.hasAsset(item.id)) {
        wasm.loadAsset(item.id, bytes);
      }
      if (item.id === activeSceneId) {
        updateHeroMeta();
        drawHeroFrame(playheadMs);
      }
      if (item.id === activeRigId) {
        updateRigMeta();
        drawRigFrame(1 / 60);
      }
      if (item.id === 'vecanim_brand') {
        const bInfo = byId.get('vecanim_brand');
        if (navBrandCanvas && bInfo) {
          wasm.renderToCanvas('vecanim_brand', navBrandCanvas, 0, resolveTint(bInfo), true);
        }
        if (footerBrandCanvas && bInfo) {
          wasm.renderToCanvas('vecanim_brand', footerBrandCanvas, 0, resolveTint(bInfo), true);
        }
      }
      if (miniCanvasById.has(item.id)) {
        renderMiniOne(item.id, 360, idx);
      }
      if (item.id === pinSceneId) {
        updatePinInfo();
        drawPinFrame(360);
      }
    })().finally(() => {
      inflightLoads.delete(item.id);
    });
    inflightLoads.set(item.id, promise);
    return promise;
  }

  // 1) Load brand mark, hero scene, and default Route A character immediately for instant interactivity.
  const priorityIds = [...new Set(['vecanim_brand', activeSceneId, activeRigId])];
  await Promise.allSettled(
    priorityIds
      .map((id) => byId.get(id))
      .filter(Boolean)
      .map((it, i) => loadOne(it, i))
  );

  // 2) Load remaining non-lazy assets concurrently in background.
  const prioritySet = new Set(priorityIds);
  const rest = manifest.filter((it) => !prioritySet.has(it.id) && !it.lazy);
  Promise.allSettled(rest.map((item, i) => loadOne(item, i + priorityIds.length))).then((results) => {
    results.forEach((r) => {
      if (r.status === 'rejected') console.error(r.reason);
    });
  });

  syncRigUiControls();

  function tick(ts) {
    const dtMs = Math.min(64, Math.max(0, ts - lastTs));
    const dtSecs = dtMs / 1000;
    lastTs = ts;

    // Live animated `vecanim` brand mark in navbar & footer
    if (!reducedMotion && wasm.hasAsset('vecanim_brand')) {
      const bInfo = byId.get('vecanim_brand');
      if (bInfo) {
        const bt = ts % bInfo.durationMs;
        const tint = resolveTint(bInfo);
        if (navBrandCanvas) wasm.renderToCanvas('vecanim_brand', navBrandCanvas, bt, tint, true);
        if (footerVisible && footerBrandCanvas) {
          wasm.renderToCanvas('vecanim_brand', footerBrandCanvas, bt, tint, true);
        }
      }
    }

    // Hero timeline animation
    if (playing) {
      const info = byId.get(activeSceneId);
      if (info && heroVisible && wasm.hasAsset(activeSceneId)) {
        playheadMs = (playheadMs + dtMs) % info.durationMs;
        drawHeroFrame(playheadMs);
      }
      if (miniVisible && miniCanvases.length > 0) {
        renderMiniGallery(ts);
      }
      if (pinVisible && pinCanvas && wasm.hasAsset(pinSceneId)) {
        const pInfo = byId.get(pinSceneId);
        if (pInfo) drawPinFrame(ts % pInfo.durationMs);
      }
    }

    // Dedicated Character Studio runs continuously (unless reduced motion)
    if (!reducedMotion && rigVisible && wasm.hasAsset(activeRigId)) {
      const presetDef = RIG_PRESETS[activePreset];
      if (presetDef && activePreset !== 'idle') {
        presetElapsed += dtSecs;
        const pose = presetDef.eval(presetElapsed);
        if (pose) {
          rigState.gazeX = pose.gazeX;
          rigState.gazeY = pose.gazeY;
          rigState.mouth = pose.mouth;
          rigState.manualBlink = pose.manualBlink;
          rigState.autoBlink = pose.autoBlink;
          syncRigUiControls();
        }
      }
      drawRigFrame(dtSecs);
    }

    requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);
}

boot().catch((err) => {
  const el = document.getElementById('meta-render');
  if (el) el.textContent = 'WASM error';
  const status = document.getElementById('hero-status');
  if (status) {
    status.textContent = String(err.message || err);
    status.hidden = false;
  }
  console.error(err);
});
