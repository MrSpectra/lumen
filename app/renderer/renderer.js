// Lumen renderer: controls <-> config.json (via main). The daemon watches the file and applies it.

const LED_COUNT = 63;

const PALETTES = [
  { key: "palette.neon", h0: 180, h1: 340 },
  { key: "palette.fire", h0: 0, h1: 55 },
  { key: "palette.ocean", h0: 175, h1: 265 },
  { key: "palette.aurora", h0: 110, h1: 290 },
  { key: "palette.rainbow", h0: 0, h1: 300 },
];

let cfg = null;
let saveTimer = null;

// ---- i18n: EN is the default and the fallback source ----
let DICTS = { en: {} }; // filled from main via IPC
let lang = "en";

const $ = (id) => document.getElementById(id);

// t(key) with {placeholders}; fallback current -> en -> key.
function t(key, params) {
  let s = (DICTS[lang] && DICTS[lang][key]) ?? (DICTS.en && DICTS.en[key]) ?? key;
  if (params) {
    for (const [k, v] of Object.entries(params)) s = s.replace(`{${k}}`, v);
  }
  return s;
}

// Walk all [data-i18n] nodes and set their text.
function applyI18n() {
  document.documentElement.lang = lang;
  document.querySelectorAll("[data-i18n]").forEach((el) => {
    el.textContent = t(el.dataset.i18n);
  });
  // dynamic strings (carry numbers / current values)
  $("status").textContent = t("status.sides", { n: LED_COUNT });
  $("saveState").textContent = t("save.saved");
  $("langSelect").value = lang;
  if (cfg) {
    renderPalettes(); // palette names are translated
    relabelMonitors(); // "Monitor #N" labels
  }
}

function relabelMonitors() {
  const sel = $("monitor");
  Array.from(sel.options).forEach((o) => {
    o.textContent = t("monitor.item", { n: +o.value + 1 });
  });
}

function paletteGradient(p) {
  const stops = [];
  for (let i = 0; i <= 4; i++) {
    const k = i / 4;
    const h = p.h0 + (p.h1 - p.h0) * k;
    stops.push(`hsl(${h}, 85%, 55%) ${k * 100}%`);
  }
  return `linear-gradient(90deg, ${stops.join(", ")})`;
}

function scheduleSave() {
  $("saveState").textContent = "…";
  clearTimeout(saveTimer);
  saveTimer = setTimeout(async () => {
    await window.api.setConfig(cfg);
    $("saveState").textContent = t("save.saved");
  }, 120);
}

function setBrandMark() {
  const m = $("brandMark");
  if (cfg.mode === "solid") {
    m.style.background = `rgb(${cfg.solid[0]}, ${cfg.solid[1]}, ${cfg.solid[2]})`;
  } else if (cfg.mode === "music") {
    const p = PALETTES[cfg.palette] || PALETTES[0];
    m.style.background = `hsl(${(p.h0 + p.h1) / 2}, 85%, 55%)`;
  } else if (cfg.mode === "off") {
    m.style.background = "var(--text-mute)";
  } else {
    m.style.background = "var(--text)";
  }
}

function updateRelevance() {
  const music = cfg.mode === "music";
  $("paletteBlock").classList.toggle("dim", !music);
  $("musicBlock").classList.toggle("dim", !music);
  $("solidBlock").classList.toggle("dim", cfg.mode !== "solid");
}

function renderModes() {
  document.querySelectorAll(".mode").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.mode === cfg.mode);
  });
}

function renderPalettes() {
  const wrap = $("palettes");
  wrap.innerHTML = "";
  PALETTES.forEach((p, i) => {
    const name = t(p.key);
    const el = document.createElement("button");
    el.className = "swatch" + (i === cfg.palette ? " active" : "");
    el.style.background = paletteGradient(p);
    el.setAttribute("aria-label", t("palette.aria", { name }));
    el.innerHTML = `<span>${name}</span>`;
    el.onclick = () => {
      cfg.palette = i;
      renderPalettes();
      setBrandMark();
      scheduleSave();
    };
    wrap.appendChild(el);
  });
}

function renderStripPreview() {
  // preview segment proportions by per-side LED count
  const { right, top, left } = cfg.edge;
  document.querySelector('.strip-seg[data-side="right"]').style.opacity =
    0.35 + 0.5 * (right / 40);
  document.querySelector('.strip-seg[data-side="top"]').style.opacity = 0.35 + 0.5 * (top / 50);
  document.querySelector('.strip-seg[data-side="left"]').style.opacity = 0.35 + 0.5 * (left / 40);
}

function clampEdge() {
  // left = 63 - right - top, never below 1
  let r = cfg.edge.right;
  let t = cfg.edge.top;
  if (r + t > 62) t = 62 - r;
  cfg.edge.top = Math.max(1, t);
  cfg.edge.left = Math.max(1, 63 - r - cfg.edge.top);
}

function syncEdgeUI() {
  $("e_right").value = cfg.edge.right;
  $("e_top").value = cfg.edge.top;
  $("e_left").value = cfg.edge.left;
  $("e_depth").value = cfg.edge.depth;
  $("e_right_v").textContent = cfg.edge.right;
  $("e_top_v").textContent = cfg.edge.top;
  $("e_left_v").textContent = cfg.edge.left;
  $("e_depth_v").textContent = cfg.edge.depth + "%";
  $("rev_right").checked = !!cfg.edge.rev_right;
  $("rev_top").checked = !!cfg.edge.rev_top;
  $("rev_left").checked = !!cfg.edge.rev_left;
  renderStripPreview();
}

function syncPerfUI() {
  const fps = cfg.capture_fps ?? 30;
  const pl = cfg.power_limit ?? 0.75;
  $("capture_fps").value = fps;
  $("capture_fps_v").textContent = fps + " fps";
  $("power_limit").value = Math.round(pl * 100);
  $("power_limit_v").textContent = Math.round(pl * 100) + "%";
}

function syncMusicUI() {
  $("m_beat").value = Math.round(cfg.music.beat * 100);
  $("m_sens").value = Math.round(cfg.music.sens * 100);
  $("m_wave").value = Math.round(cfg.music.wave * 100);
  $("m_gamma").value = Math.round(cfg.music.gamma * 100);
  $("m_beat_v").textContent = cfg.music.beat.toFixed(2);
  $("m_sens_v").textContent = cfg.music.sens.toFixed(2);
  $("m_wave_v").textContent = cfg.music.wave.toFixed(2);
  $("m_gamma_v").textContent = cfg.music.gamma.toFixed(2);
}

function rgbToHex([r, g, b]) {
  return "#" + [r, g, b].map((x) => x.toString(16).padStart(2, "0")).join("");
}
function hexToRgb(hex) {
  const n = parseInt(hex.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function bindControls() {
  // modes
  document.querySelectorAll(".mode").forEach((btn) => {
    btn.onclick = () => {
      cfg.mode = btn.dataset.mode;
      renderModes();
      updateRelevance();
      setBrandMark();
      scheduleSave();
    };
  });
  $("offBtn").onclick = () => {
    cfg.mode = "off";
    renderModes();
    updateRelevance();
    setBrandMark();
    scheduleSave();
  };

  // brightness
  $("brightness").oninput = (e) => {
    cfg.brightness = +e.target.value;
    $("brightness_v").textContent = Math.round((cfg.brightness / 255) * 100) + "%";
    scheduleSave();
  };

  // brightness floor: the lamp never dims below this at rest / on a dark screen
  $("floor").oninput = (e) => {
    cfg.floor = +e.target.value / 100;
    $("floor_v").textContent = e.target.value + "%";
    scheduleSave();
  };

  // music
  const mBind = (id, key, div) => {
    $(id).oninput = (e) => {
      cfg.music[key] = +e.target.value / div;
      $(id + "_v").textContent = cfg.music[key].toFixed(2);
      scheduleSave();
    };
  };
  mBind("m_beat", "beat", 100);
  mBind("m_sens", "sens", 100);
  mBind("m_wave", "wave", 100);
  mBind("m_gamma", "gamma", 100);

  // edge
  $("e_right").oninput = (e) => {
    cfg.edge.right = +e.target.value;
    clampEdge();
    syncEdgeUI();
    scheduleSave();
  };
  $("e_top").oninput = (e) => {
    cfg.edge.top = +e.target.value;
    clampEdge();
    syncEdgeUI();
    scheduleSave();
  };
  $("e_depth").oninput = (e) => {
    cfg.edge.depth = +e.target.value;
    $("e_depth_v").textContent = cfg.edge.depth + "%";
    scheduleSave();
  };

  // side direction reverse
  const revBind = (id, key) => {
    $(id).onchange = (e) => {
      cfg.edge[key] = e.target.checked;
      scheduleSave();
    };
  };
  revBind("rev_right", "rev_right");
  revBind("rev_top", "rev_top");
  revBind("rev_left", "rev_left");

  // performance & protection
  $("capture_fps").oninput = (e) => {
    cfg.capture_fps = +e.target.value;
    $("capture_fps_v").textContent = cfg.capture_fps + " fps";
    scheduleSave();
  };
  $("power_limit").oninput = (e) => {
    cfg.power_limit = +e.target.value / 100;
    $("power_limit_v").textContent = e.target.value + "%";
    scheduleSave();
  };

  // static color
  $("solidColor").oninput = (e) => {
    cfg.solid = hexToRgb(e.target.value);
    $("solidHex").textContent = e.target.value.toUpperCase();
    cfg.mode = "solid";
    renderModes();
    updateRelevance();
    setBrandMark();
    scheduleSave();
  };

  // monitor
  $("monitor").onchange = (e) => {
    cfg.monitor = +e.target.value;
    scheduleSave();
  };

  // language switcher: persist to localStorage + config (tray reads it), then re-render
  $("langSelect").onchange = async (e) => {
    lang = DICTS[e.target.value] ? e.target.value : "en";
    localStorage.setItem("lang", lang);
    try {
      await window.api.setLang(lang);
    } catch {}
    applyI18n();
  };
}

async function initLocales() {
  try {
    const { dicts } = await window.api.getLocales();
    if (dicts) DICTS = dicts;
  } catch {}
  // localStorage is the source of truth for the renderer; default 'en'
  const saved = localStorage.getItem("lang");
  lang = saved && DICTS[saved] ? saved : "en";
}

async function init() {
  await initLocales();
  cfg = await window.api.getConfig();

  // monitors
  const n = await window.api.getMonitors();
  const sel = $("monitor");
  sel.innerHTML = "";
  for (let i = 0; i < n; i++) {
    const o = document.createElement("option");
    o.value = i;
    o.textContent = t("monitor.item", { n: i + 1 });
    sel.appendChild(o);
  }
  sel.value = Math.min(cfg.monitor, n - 1);
  $("monitorBlock").style.display = n > 1 ? "" : "none";

  // initial values
  $("brightness").value = cfg.brightness;
  $("brightness_v").textContent = Math.round((cfg.brightness / 255) * 100) + "%";
  $("floor").value = Math.round((cfg.floor ?? 0.4) * 100);
  $("floor_v").textContent = Math.round((cfg.floor ?? 0.4) * 100) + "%";
  $("solidColor").value = rgbToHex(cfg.solid);
  $("solidHex").textContent = rgbToHex(cfg.solid).toUpperCase();

  // autostart
  try {
    $("autostart").checked = await window.api.getAutostart();
    $("autostart").onchange = (e) => window.api.setAutostart(e.target.checked);
  } catch {}

  renderModes();
  renderPalettes();
  syncMusicUI();
  syncEdgeUI();
  syncPerfUI();
  updateRelevance();
  setBrandMark();
  bindControls();
  applyI18n(); // localize all static + dynamic strings

  // mode changed from the tray -> pull the UI up to date
  window.api.onConfigChanged(async () => {
    cfg = await window.api.getConfig();
    $("brightness").value = cfg.brightness;
    $("brightness_v").textContent = Math.round((cfg.brightness / 255) * 100) + "%";
    $("floor").value = Math.round((cfg.floor ?? 0.4) * 100);
    $("floor_v").textContent = Math.round((cfg.floor ?? 0.4) * 100) + "%";
    renderModes();
    renderPalettes();
    syncMusicUI();
    syncEdgeUI();
    syncPerfUI();
    updateRelevance();
    setBrandMark();
  });
}

init();
