// Secure renderer <-> main bridge (contextIsolation).
const { contextBridge, ipcRenderer } = require("electron");

contextBridge.exposeInMainWorld("api", {
  getConfig: () => ipcRenderer.invoke("get-config"),
  getMonitors: () => ipcRenderer.invoke("get-monitors"),
  setConfig: (cfg) => ipcRenderer.invoke("set-config", cfg),
  onConfigChanged: (cb) => ipcRenderer.on("config-changed", cb),
  getAutostart: () => ipcRenderer.invoke("get-autostart"),
  setAutostart: (v) => ipcRenderer.invoke("set-autostart", v),
  getLocales: () => ipcRenderer.invoke("get-locales"),
  setLang: (lang) => ipcRenderer.invoke("set-lang", lang),
});
