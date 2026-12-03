const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const CONFIG_IDS = [
  "profileName",
  "serviceStartupMode",
  "aggressive",
  "includePrintSpooler",
  "includeWindowsTime",
  "includeFontCache",
  "includeWindowsUpdate",
  "includeWecsvc",
  "includeDiagSvc",
  "enableTelemetryTweak",
  "purgeStandby",
  "autostart",
];

let configDirty = false;
let saveTimer = null;
let lastFreedMb = 0;
let cachedLogs = [];

function esc(value) {
  return String(value ?? "").replace(/[&<>"']/g, (char) => ({
    "&": "&amp;",
    "<": "&lt;",
    ">": "&gt;",
    '"': "&quot;",
    "'": "&#39;",
  }[char]));
}

function fmtMb(value) {
  const num = Number(value);
  if (!Number.isFinite(num)) return "-- MB";
  return `${Math.round(num).toLocaleString()} MB`;
}

function readFormConfig() {
  const cfg = {};
  for (const id of CONFIG_IDS) {
    const el = document.getElementById(id);
    if (!el) continue;
    cfg[id] = el.type === "checkbox" ? el.checked : el.value;
  }
  if (!cfg.aggressive && cfg.serviceStartupMode === "Disabled") {
    cfg.serviceStartupMode = "Manual";
  }
  return cfg;
}

function applyFormConfig(config) {
  if (!config) return;
  for (const id of CONFIG_IDS) {
    const el = document.getElementById(id);
    if (!el || config[id] === undefined) continue;
    if (el.type === "checkbox") el.checked = config[id] === true;
    else el.value = config[id];
  }
  syncStartupModeAvailability();
}

function syncStartupModeAvailability() {
  const aggressiveEl = document.getElementById("aggressive");
  const modeEl = document.getElementById("serviceStartupMode");
  if (!aggressiveEl || !modeEl) return;
  const disabledOpt = modeEl.querySelector('option[value="Disabled"]');
  if (disabledOpt) {
    disabledOpt.disabled = !aggressiveEl.checked;
  }
  if (!aggressiveEl.checked && modeEl.value === "Disabled") {
    modeEl.value = "Manual";
  }
}

function setBusy(busy) {
  document.querySelectorAll("button.action").forEach((btn) => {
    btn.disabled = busy;
  });
}

function setHelperRegisteredBadge(registered) {
  const badge = document.getElementById("helper-badge");
  const regBtn = document.getElementById("btn-register-helper");
  if (!badge || !regBtn) return;

  if (registered) {
    badge.textContent = "特権タスク登録済 (UAC不要)";
    badge.classList.remove("warn");
    badge.classList.add("ok");
    regBtn.classList.add("hidden");
  } else {
    badge.textContent = "特権タスク未登録 (初回UAC要)";
    badge.classList.remove("ok");
    badge.classList.add("warn");
    regBtn.classList.remove("hidden");
  }
}

function renderWarnings(targetId, warnings) {
  const el = document.getElementById(targetId);
  if (!el) return;
  const items = Array.isArray(warnings) ? warnings.filter(Boolean) : [];
  if (items.length === 0) {
    el.classList.add("hidden");
    el.innerHTML = "";
    return;
  }
  el.classList.remove("hidden");
  el.innerHTML = items.map((w) => `<div>• ${esc(w)}</div>`).join("");
}

function renderMemory(memory) {
  const snapshot = memory?.after || memory?.before || memory || null;
  if (!snapshot) return;

  const usedPercent = Math.max(0, Math.min(100, Number(snapshot.usedPercent || 0)));
  if (memory?.before) {
    lastFreedMb = Number(memory.freedMb || 0);
  }

  document.getElementById("memory-ring")?.style.setProperty("--memory-percent", usedPercent);
  document.getElementById("memory-percent").textContent = `${usedPercent.toFixed(1)}%`;
  document.getElementById("memory-used").textContent = fmtMb(snapshot.usedMb);
  document.getElementById("memory-free").textContent = fmtMb(snapshot.freeMb);
  document.getElementById("memory-freed").textContent = fmtMb(lastFreedMb);
  document.getElementById("memory-status").textContent =
    `Total ${fmtMb(snapshot.totalMb)} / Used ${usedPercent.toFixed(1)}%`;

  const detailEl = document.getElementById("cleanup-detail");
  if (detailEl && (memory?.workingSet || memory?.standbyList)) {
    const parts = [];
    if (memory.workingSet) {
      parts.push(
        `Working Set Trim: 成功 ${memory.workingSet.trimmedProcesses} / 拒否 ${memory.workingSet.failedProcesses}`
      );
    }
    if (memory.standbyList) {
      if (!memory.standbyList.attempted) {
        parts.push("Standby Purge: オフ");
      } else if (memory.standbyList.ok) {
        parts.push(`Standby Purge: 成功 (${memory.standbyList.ntStatusHex || "0x00000000"})`);
      } else {
        parts.push(`Standby Purge: 失敗 (${memory.standbyList.ntStatusHex || "Privilege/Error"})`);
      }
    }
    detailEl.textContent = parts.join(" | ");
  }
}

function renderControllerResult(result) {
  if (!result) return;

  const rows = Array.isArray(result.services) ? result.services : [];
  document.getElementById("summary").textContent =
    result.summary || (rows.length ? `${rows.length} 件評価` : "結果がありません。");

  document.getElementById("serviceRows").innerHTML = rows.map((svc) => {
    const statusClass = svc.status === "Running" ? "running" : "warn";
    const deps = Array.isArray(svc.dependentServices) ? svc.dependentServices.join(", ") : "";
    const note = svc.warning || (deps ? `依存: ${deps}` : "");
    return `<tr>
      <td>${esc(svc.serviceName)}</td>
      <td><span class="pill ${statusClass}">${esc(svc.status)}</span></td>
      <td>${esc(svc.startType || "-")}</td>
      <td>${esc(svc.plannedAction || "")}</td>
      <td>${esc(note)}</td>
    </tr>`;
  }).join("");

  if (result.memory) {
    renderMemory(result.memory);
  }

  const allWarnings = [...(result.warnings || [])];
  if (!result.ok && result.error) {
    allWarnings.unshift(result.error);
  }
  renderWarnings("home-warnings", allWarnings);
  renderWarnings("settings-warnings", allWarnings);

  const statusMsg = result.ok
    ? (result.message || result.summary || "完了")
    : `エラー: ${result.error || "操作に失敗しました"}`;
  document.getElementById("home-status").textContent = statusMsg;
  document.getElementById("settings-status").textContent = statusMsg;
}

async function saveConfigNow() {
  clearTimeout(saveTimer);
  const saved = await invoke("save_config", { config: readFormConfig() });
  configDirty = false;
  applyFormConfig(saved);
  setHelperRegisteredBadge(true);
  document.getElementById("settings-status").textContent = "設定を保存しました。";
  return saved;
}

function queueConfigSave() {
  configDirty = true;
  syncStartupModeAvailability();
  clearTimeout(saveTimer);
  saveTimer = setTimeout(async () => {
    try {
      await saveConfigNow();
    } catch (err) {
      document.getElementById("settings-status").textContent = `設定保存エラー: ${err}`;
    }
  }, 450);
}

async function runAction(commandName, label, { saveFirst = false } = {}) {
  const homeStatus = document.getElementById("home-status");
  const settingsStatus = document.getElementById("settings-status");
  setBusy(true);
  homeStatus.textContent = `${label} 実行中...`;
  settingsStatus.textContent = `${label} 実行中...`;

  try {
    if (saveFirst || configDirty) {
      await saveConfigNow();
    }
    const result = await invoke(commandName);
    renderControllerResult(result);
    if (commandName === "apply" || commandName === "restore") {
      setHelperRegisteredBadge(true);
    }
  } catch (err) {
    const msg = `エラー: ${err}`;
    homeStatus.textContent = msg;
    settingsStatus.textContent = msg;
    renderWarnings("home-warnings", [String(err)]);
    renderWarnings("settings-warnings", [String(err)]);
  } finally {
    setBusy(false);
    await refreshLogs();
  }
}

function renderLogs() {
  const filter = document.getElementById("log-filter")?.value || "all";
  const out = document.getElementById("controller-log-output");
  if (!out) return;

  const filtered = filter === "issues"
    ? cachedLogs.filter((entry) => entry.level === "warn" || entry.level === "error")
    : cachedLogs;

  out.textContent = filtered.map((entry) => {
    const meta = entry.meta && Object.keys(entry.meta).length ? ` ${JSON.stringify(entry.meta)}` : "";
    return `${entry.timestamp} [${String(entry.level).toUpperCase()}] ${entry.message}${meta}`;
  }).join("\n");
  out.scrollTop = out.scrollHeight;
  document.getElementById("controller-log-status").textContent =
    `${filtered.length} 件表示 (全 ${cachedLogs.length} 件) / 更新: ${new Date().toLocaleTimeString()}`;
}

async function refreshLogs() {
  try {
    cachedLogs = await invoke("get_logs");
    renderLogs();
  } catch (err) {
    document.getElementById("controller-log-status").textContent = `ログ取得エラー: ${err}`;
  }
}

async function pollMemory() {
  try {
    const snapshot = await invoke("get_memory_snapshot");
    renderMemory(snapshot);
  } catch (err) {
    document.getElementById("memory-status").textContent = `メモリ更新エラー: ${err}`;
  }
}

function showPage(page) {
  document.querySelectorAll(".tab, .page").forEach((el) => el.classList.remove("active"));
  document.querySelector(`.tab[data-page="${page}"]`)?.classList.add("active");
  document.getElementById(`page-${page}`)?.classList.add("active");
  if (page === "logs") {
    refreshLogs();
  }
}

document.querySelectorAll(".tab").forEach((tab) => {
  tab.addEventListener("click", () => showPage(tab.dataset.page));
});

for (const id of CONFIG_IDS) {
  const el = document.getElementById(id);
  el?.addEventListener("change", queueConfigSave);
  if (el?.type === "text") {
    el.addEventListener("input", queueConfigSave);
  }
}

document.getElementById("log-filter").addEventListener("change", renderLogs);
document.getElementById("btn-log-refresh").onclick = () => refreshLogs();
document.getElementById("btn-log-clear").onclick = () => {
  document.getElementById("controller-log-output").textContent = "";
};

document.getElementById("btn-register-helper").onclick = async () => {
  setBusy(true);
  try {
    const registered = await invoke("register_helper_task");
    setHelperRegisteredBadge(registered);
    document.getElementById("home-status").textContent = registered
      ? "特権タスクを登録しました。以降は UAC なしで実行できます。"
      : "タスク登録を確認できませんでした。";
  } catch (err) {
    document.getElementById("home-status").textContent = `登録エラー: ${err}`;
  } finally {
    setBusy(false);
  }
};

document.getElementById("btn-apply").onclick = () => runAction("apply", "Apply", { saveFirst: configDirty });
document.getElementById("btn-setting-apply").onclick = () => runAction("apply", "Apply", { saveFirst: configDirty });
document.getElementById("btn-home-dryrun").onclick = () => runAction("run_dry_run", "Dry-run");
document.getElementById("btn-dry").onclick = () => runAction("run_dry_run", "Dry-run");
document.getElementById("btn-status").onclick = () => runAction("run_status", "Status");
document.getElementById("btn-home-restore").onclick = () => runAction("restore", "Restore");
document.getElementById("btn-restore").onclick = () => runAction("restore", "Restore");

listen("controller-result", (event) => {
  renderControllerResult(event.payload);
  refreshLogs();
});

async function bootstrap() {
  try {
    const data = await invoke("get_bootstrap");
    applyFormConfig(data.config);
    setHelperRegisteredBadge(data.helperRegistered);
    renderMemory(data.memory);
    if (data.lastResult) {
      renderControllerResult(data.lastResult);
    }
    cachedLogs = Array.isArray(data.logs) ? data.logs : [];
    renderLogs();
    await runAction("run_status", "Status");
  } catch (err) {
    document.getElementById("home-status").textContent = `初期化エラー: ${err}`;
  }
}

bootstrap();
setInterval(pollMemory, 1000);
setInterval(refreshLogs, 4000);
