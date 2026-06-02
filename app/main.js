// Lumen - Electron main process (UI + tray).
// The daemon runs headless (engine) and is driven through config.json.
// The window minimizes to the tray; the daemon lives until "Quit" is chosen.
const { app, BrowserWindow, ipcMain, Tray, Menu, nativeImage, screen } = require("electron");
const path = require("path");
const fs = require("fs");
const { spawn, execSync } = require("child_process");

const CFG_DIR = path.join(process.env.APPDATA || app.getPath("appData"), "lumen");
const CFG_PATH = path.join(CFG_DIR, "config.json");
const ICON = path.join(__dirname, "icon.png");

// i18n: dictionaries shared with the renderer. EN is the default and the fallback source.
const LOCALES = {
  en: require("./renderer/locales/en.json"),
  cs: require("./renderer/locales/cs.json"),
  ru: require("./renderer/locales/ru.json"),
};
function tLang() {
  const lang = readConfig().lang;
  return LOCALES[lang] ? lang : "en";
}
// Translate a key for the tray menu (current lang -> en -> key).
function t(key) {
  const lang = tLang();
  return LOCALES[lang][key] ?? LOCALES.en[key] ?? key;
}

// In a packaged build daemon.exe lives in resources (extraResources); in dev it is in target/release.
function daemonPath() {
  return app.isPackaged
    ? path.join(process.resourcesPath, "daemon.exe")
    : path.join(__dirname, "..", "daemon", "target", "release", "daemon.exe");
}

const startHidden = process.argv.includes("--hidden");
let win = null;
let tray = null;
let isQuitting = false;

function defaultConfig() {
  return {
    mode: "fusion",
    palette: 0,
    brightness: 255,
    zones: 10,
    speed: 1,
    monitor: 0,
    solid: [255, 180, 110],
    edge: { right: 17, top: 29, left: 17, depth: 15, rev_right: false, rev_top: false, rev_left: false },
    music: { beat: 0.7, gamma: 0.5, wave: 1.0, sens: 1.0 },
    floor: 0.4,
    power_limit: 0.75,
    capture_fps: 30,
    lang: "en", // UI language (en|cs|ru); read by the renderer and tray, ignored by the daemon
  };
}

function readConfig() {
  try {
    return { ...defaultConfig(), ...JSON.parse(fs.readFileSync(CFG_PATH, "utf8")) };
  } catch {
    return defaultConfig();
  }
}

function writeConfig(cfg) {
  try {
    fs.mkdirSync(CFG_DIR, { recursive: true });
    const tmp = CFG_PATH + ".tmp";
    fs.writeFileSync(tmp, JSON.stringify(cfg, null, 2));
    fs.renameSync(tmp, CFG_PATH);
  } catch (e) {
    console.error("writeConfig:", e);
  }
}

function ensureConfig() {
  if (!fs.existsSync(CFG_PATH)) writeConfig(defaultConfig());
}

function daemonRunning() {
  try {
    const out = execSync('tasklist /FI "IMAGENAME eq daemon.exe" /NH', { encoding: "utf8" });
    return out.toLowerCase().includes("daemon.exe");
  } catch {
    return false;
  }
}

function ensureDaemon() {
  if (daemonRunning()) return;
  const exe = daemonPath();
  if (!fs.existsSync(exe)) {
    console.error("daemon.exe not found:", exe);
    return;
  }
  const child = spawn(exe, ["engine"], { detached: true, stdio: "ignore" });
  child.unref();
}

function killDaemon() {
  try {
    execSync("taskkill /IM daemon.exe /F", { stdio: "ignore" });
  } catch {}
}

function monitorCount() {
  try {
    return screen.getAllDisplays().length;
  } catch {
    return 1;
  }
}

// Changes the mode from the tray and tells the window to refresh its buttons.
function setModeFromTray(mode) {
  const c = readConfig();
  c.mode = mode;
  writeConfig(c);
  if (win && !win.isDestroyed()) win.webContents.send("config-changed");
}

function showWindow() {
  if (win && !win.isDestroyed()) {
    win.show();
    win.focus();
  } else {
    createWindow();
  }
}

function createWindow(hidden = false) {
  win = new BrowserWindow({
    width: 460,
    height: 760,
    minWidth: 380,
    minHeight: 560,
    resizable: true,
    show: !hidden,
    title: "Lumen",
    backgroundColor: "#0a0b0d",
    autoHideMenuBar: true,
    icon: ICON,
    webPreferences: {
      preload: path.join(__dirname, "preload.js"),
      contextIsolation: true,
      nodeIntegration: false,
    },
  });
  win.setMenuBarVisibility(false);
  win.loadFile(path.join(__dirname, "renderer", "index.html"));

  // close/minimize = hide to tray, not quit (quit only from the tray menu)
  win.on("close", (e) => {
    if (!isQuitting) {
      e.preventDefault();
      win.hide();
    }
  });
  win.on("minimize", (e) => {
    e.preventDefault();
    win.hide();
  });
}

function buildTrayMenu() {
  return Menu.buildFromTemplate([
    { label: t("tray.open"), click: showWindow },
    { type: "separator" },
    { label: t("tray.fusion"), click: () => setModeFromTray("fusion") },
    { label: t("tray.ambient"), click: () => setModeFromTray("ambient") },
    { label: t("tray.music"), click: () => setModeFromTray("music") },
    { label: t("tray.off"), click: () => setModeFromTray("off") },
    { type: "separator" },
    {
      label: t("tray.quit"),
      click: () => {
        isQuitting = true;
        killDaemon();
        app.quit();
      },
    },
  ]);
}

function createTray() {
  let img = nativeImage.createFromPath(ICON);
  if (img.isEmpty()) img = nativeImage.createEmpty();
  tray = new Tray(img);
  tray.setToolTip("Lumen");
  tray.setContextMenu(buildTrayMenu());
  tray.on("double-click", showWindow);
}

ipcMain.handle("get-config", () => readConfig());
ipcMain.handle("get-monitors", () => monitorCount());
ipcMain.handle("set-config", (_e, cfg) => {
  writeConfig(cfg);
  return true;
});
ipcMain.handle("get-locales", () => ({ lang: tLang(), dicts: LOCALES }));
ipcMain.handle("set-lang", (_e, lang) => {
  if (!LOCALES[lang]) return tLang();
  const c = readConfig();
  c.lang = lang;
  writeConfig(c);
  if (tray && !tray.isDestroyed()) tray.setContextMenu(buildTrayMenu()); // relabel tray
  return lang;
});
ipcMain.handle("get-autostart", () => app.getLoginItemSettings().openAtLogin);
ipcMain.handle("set-autostart", (_e, enable) => {
  app.setLoginItemSettings({
    openAtLogin: !!enable,
    path: process.execPath,
    args: app.isPackaged ? ["--hidden"] : [path.resolve(__dirname), "--hidden"],
  });
  return !!enable;
});

app.whenReady().then(() => {
  ensureConfig();
  ensureDaemon();
  createTray();
  createWindow(startHidden);
  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) createWindow();
  });
});

// We live in the tray - closing all windows does NOT quit the app.
app.on("window-all-closed", () => {});
app.on("before-quit", () => {
  isQuitting = true;
});
