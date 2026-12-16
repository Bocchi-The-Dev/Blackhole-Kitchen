const tauri = window.__TAURI__;
const invoke = tauri && tauri.core ? tauri.core.invoke : null;

const $ = (id) => document.getElementById(id);

const logBox = $("log");
const outInput = $("outDir");
const imageInput = $("image");
const projectGrid = $("projectGrid");
const repackSelect = $("repackProject");

const VIEW_META = {
  home: {
    title: "Home",
    subtitle: "Overview of your unpacked Android images.",
  },
  unpack: {
    title: "Unpack",
    subtitle: "Choose an image and turn it into an editable project.",
  },
  repack: {
    title: "Repack",
    subtitle: "Rebuild a project into an image with the options you want.",
  },
};

const FS_TYPES = [
  { id: "ext4", label: "EXT4" },
  { id: "erofs", label: "EROFS" },
  { id: "f2fs", label: "F2FS" },
];

const COMPRESSIONS = {
  lz4: { label: "LZ4", max: 0, def: 0 },
  lz4hc: { label: "LZ4 HC", max: 12, def: 9 },
  zstd: { label: "Zstd", max: 22, def: 15 },
  lzma: { label: "LZMA", max: 9, def: 6 },
  deflate: { label: "Deflate", max: 9, def: 6 },
};

const ICON_PARTITION =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="M7 9h10M7 13h6"/></svg>';
const ICON_BOOT =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v8m0 0-3-3m3 3 3-3"/><rect x="5" y="13" width="14" height="8" rx="2.5"/></svg>';
const ICON_DELETE =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2M6 7l1 13h10l1-13M10 11v5M14 11v5"/></svg>';

const state = {
  defaults: null,
  projects: [],
  view: "home",
  repackDir: "",
  fsType: "ext4",
  sparse: false,
  compress: "lz4",
  level: 0,
  busy: false,
};

function escapeHtml(text) {
  return String(text)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

let toastTimer = null;
function toast(message, isError) {
  const el = $("toast");
  el.textContent = message;
  el.classList.toggle("error", !!isError);
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), 3200);
}

function appendLog(text, cls) {
  if (!text) return;
  const span = document.createElement("span");
  if (cls) span.className = cls;
  span.textContent = text.endsWith("\n") ? text : text + "\n";
  logBox.appendChild(span);
  logBox.scrollTop = logBox.scrollHeight;
}

function setBusy(busy) {
  state.busy = busy;
  document.querySelectorAll("button").forEach((b) => (b.disabled = busy));
  updateRepackButton();
}

function workDir() {
  const value = outInput.value.trim();
  return value || (state.defaults ? state.defaults.default_out : "");
}

function joinPath(dir, name) {
  if (!dir) return name;
  const sep = dir.includes("\\") ? "\\" : "/";
  return dir.replace(/[\\/]+$/, "") + sep + name;
}

function currentProject() {
  return state.projects.find((p) => p.dir === state.repackDir) || null;
}

/* ---------- Navigation ---------- */

function setView(view) {
  state.view = view;
  document.querySelectorAll(".nav-item[data-view]").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.view === view);
  });
  document.querySelectorAll(".view").forEach((section) => {
    section.classList.toggle("active", section.id === `view-${view}`);
  });
  const meta = VIEW_META[view] || VIEW_META.home;
  $("pageTitle").textContent = meta.title;
  $("pageSubtitle").textContent = meta.subtitle;
  if (view === "repack") {
    fillProjectSelect();
    refreshRepackOptions();
  }
  if (view === "home") {
    updateWorkPath();
  }
}

function goRepack(dir) {
  state.repackDir = dir;
  setView("repack");
}

/* ---------- Projects ---------- */

function updateWorkPath() {
  $("workPath").textContent = workDir() ? `Work folder: ${workDir()}` : "";
}

function updateStats() {
  const projects = state.projects;
  $("statProjects").textContent = String(projects.length);
  $("statSparse").textContent = String(projects.filter((p) => p.info.sparse).length);
  $("statBoot").textContent = String(projects.filter((p) => p.info.kind === "boot").length);
}

function renderProjects() {
  updateStats();
  updateWorkPath();
  if (!state.projects.length) {
    projectGrid.innerHTML = `
      <div class="empty-state">
        <strong>No projects yet</strong>
        <span>Unpack an image to create your first project.</span>
        <button class="btn tonal small" type="button" id="emptyUnpackBtn">Unpack an image</button>
      </div>`;
    const btn = $("emptyUnpackBtn");
    if (btn) btn.addEventListener("click", () => setView("unpack"));
    return;
  }
  projectGrid.innerHTML = state.projects
    .map((p) => {
      const info = p.info;
      const boot = info.kind === "boot";
      return `
      <article class="project-card">
        <div class="project-top">
          <div class="project-badge ${boot ? "boot" : ""}">${boot ? ICON_BOOT : ICON_PARTITION}</div>
          <div class="project-title">
            <h3>${escapeHtml(info.name)}</h3>
            <div class="chips-row">
              <span class="tag">${escapeHtml(info.fs_type.toUpperCase())}</span>
              ${info.sparse ? '<span class="tag sparse-tag">SPARSE</span>' : ""}
            </div>
          </div>
        </div>
        <div class="project-paths">
          <span title="${escapeHtml(p.dir)}">Folder: ${escapeHtml(p.dir)}</span>
          <span title="${escapeHtml(info.source)}">Source: ${escapeHtml(info.source || "-")}</span>
        </div>
        <div class="project-actions">
          <button class="btn text small danger-text" type="button" data-delete="${escapeHtml(p.dir)}" title="Delete this project">${ICON_DELETE}Delete</button>
          <button class="btn tonal small" type="button" data-repack="${escapeHtml(p.dir)}">Repack</button>
        </div>
      </article>`;
    })
    .join("");

  projectGrid.querySelectorAll("[data-repack]").forEach((btn) => {
    btn.addEventListener("click", () => goRepack(btn.dataset.repack));
  });
  projectGrid.querySelectorAll("[data-delete]").forEach((btn) => {
    btn.addEventListener("click", () => deleteProject(btn.dataset.delete));
  });
}

/* ---------- Delete project ---------- */

let confirmResolve = null;

function openConfirm(title, text, okLabel) {
  return new Promise((resolve) => {
    confirmResolve = resolve;
    $("confirmTitle").textContent = title;
    $("confirmText").textContent = text;
    $("confirmOk").textContent = okLabel;
    $("confirmModal").classList.remove("hidden");
    $("confirmCancel").focus();
  });
}

function closeConfirm(result) {
  $("confirmModal").classList.add("hidden");
  if (confirmResolve) {
    const resolve = confirmResolve;
    confirmResolve = null;
    resolve(result);
  }
}

async function deleteProject(dir) {
  const project = state.projects.find((p) => p.dir === dir);
  if (!project || state.busy) return;
  const ok = await openConfirm(
    "Delete project?",
    `This deletes the project folder and all its files:\n${project.dir}`,
    "Delete project"
  );
  if (!ok) return;
  setBusy(true);
  try {
    await invoke("delete_project", { projectDir: project.dir });
    if (state.repackDir === project.dir) state.repackDir = "";
    appendLog(`Deleted project ${project.info.name} (${project.dir})`, "log-ok");
    await scanProjects();
    toast(`Deleted ${project.info.name}`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Delete failed. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function scanProjects() {
  if (!invoke) return;
  const dir = workDir();
  if (!dir) return;
  try {
    state.projects = await invoke("scan_projects", { outDir: dir });
    if (state.repackDir && !state.projects.some((p) => p.dir === state.repackDir)) {
      state.repackDir = "";
    }
    renderProjects();
    if (state.view === "repack") {
      fillProjectSelect();
      refreshRepackOptions();
    }
  } catch (err) {
    appendLog(`Error: ${err}`, "log-err");
  }
}

/* ---------- Repack ---------- */

function fillProjectSelect() {
  const options = state.projects
    .map((p) => `<option value="${escapeHtml(p.dir)}">${escapeHtml(p.info.name)} (${escapeHtml(p.info.fs_type)})</option>`)
    .join("");
  repackSelect.innerHTML =
    `<option value="">Choose a project…</option>` + options;

  if (!state.repackDir || !state.projects.some((p) => p.dir === state.repackDir)) {
    state.repackDir = state.projects.length ? state.projects[0].dir : "";
  }
  repackSelect.value = state.repackDir;
}

function loadProjectDefaults() {
  const project = currentProject();
  if (!project) {
    state.fsType = "ext4";
    state.sparse = false;
    return;
  }
  state.fsType = project.info.fs_type;
  state.sparse = !!project.info.sparse;
}

function renderDetails() {
  const project = currentProject();
  const details = $("repackDetails");
  if (!project) {
    details.innerHTML = "";
    return;
  }
  const info = project.info;
  details.innerHTML = `
    <span class="detail-pill">Type: ${escapeHtml(info.fs_type.toUpperCase())}</span>
    <span class="detail-pill">${info.sparse ? "Sparse source" : "Raw source"}</span>
    <span class="detail-pill">Mount: <code>${escapeHtml(info.mount_point || "-")}</code></span>
    <span class="detail-pill">Folder: <code>${escapeHtml(project.dir)}</code></span>`;
}

function renderFsChips() {
  const wrap = $("fsChips");
  const project = currentProject();
  wrap.innerHTML = FS_TYPES.map((fs) => {
    const selected = fs.id === state.fsType;
    const suffix = project && fs.id === project.info.fs_type ? " <small>(original)</small>" : "";
    return `<button type="button" class="chip ${selected ? "selected" : ""}" data-fs="${fs.id}">${fs.label}${suffix}</button>`;
  }).join("");
  wrap.querySelectorAll("[data-fs]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.fsType = btn.dataset.fs;
      renderFsChips();
      refreshRepackOptions();
    });
  });
}

function renderCompressChips() {
  const wrap = $("compressChips");
  wrap.innerHTML = Object.entries(COMPRESSIONS)
    .map(
      ([id, info]) =>
        `<button type="button" class="chip ${id === state.compress ? "selected" : ""}" data-compress="${id}">${info.label}</button>`
    )
    .join("");
  wrap.querySelectorAll("[data-compress]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const id = btn.dataset.compress;
      if (state.compress !== id) {
        state.compress = id;
        state.level = COMPRESSIONS[id].def;
      }
      renderCompressChips();
      refreshRepackOptions();
    });
  });
}

function refreshRepackOptions() {
  const project = currentProject();
  const boot = project && project.info.kind === "boot";

  renderDetails();

  $("bootNote").classList.toggle("hidden", !boot);
  $("fsSection").classList.toggle("hidden", !!boot);
  $("optionsHint").textContent = project
    ? boot
      ? "Boot image project."
      : "Choose filesystem, sparse mode and EROFS compression."
    : "Pick a project first.";

  const output = project
    ? joinPath(joinPath(workDir(), "rebuilt"), `${project.info.name}.img`)
    : "-";
  $("repackOutput").textContent = output;

  if (!boot) {
    renderFsChips();
    renderCompressChips();

    const erofs = state.fsType === "erofs";
    $("erofsOptions").classList.toggle("hidden", !erofs);
    $("sparseToggle").checked = state.sparse;

    const info = COMPRESSIONS[state.compress] || COMPRESSIONS.lz4;
    if (info.max > 0) {
      $("levelRow").classList.remove("hidden");
      if (state.level < 1 || state.level > info.max) state.level = info.def;
      const range = $("levelRange");
      range.min = "1";
      range.max = String(info.max);
      range.value = String(state.level);
      $("levelValue").textContent = String(state.level);
    } else {
      $("levelRow").classList.add("hidden");
      state.level = 0;
    }
  }
  updateRepackButton();
}

function updateRepackButton() {
  const btn = $("btnRepack");
  if (btn) btn.disabled = state.busy || !currentProject();
  const del = $("btnDeleteProject");
  if (del) del.disabled = state.busy || !currentProject();
}

async function repack() {
  const project = currentProject();
  if (!project) {
    toast("Choose a project first.", true);
    return;
  }
  const output = $("repackOutput").textContent;
  const boot = project.info.kind === "boot";
  const options = boot
    ? {}
    : {
        fsType: state.fsType,
        sparse: state.sparse,
        erofsCompress: state.fsType === "erofs" ? state.compress : undefined,
        erofsLevel:
          state.fsType === "erofs" && state.compress !== "lz4"
            ? Number(state.level)
            : undefined,
      };
  setBusy(true);
  appendLog(`Repacking ${project.info.name} -> ${output} ...`);
  try {
    const log = await invoke("repack_image", {
      projectDir: project.dir,
      output,
      options,
    });
    appendLog(log);
    const summary = boot
      ? "boot"
      : `${state.fsType.toUpperCase()}${state.sparse ? " sparse" : ""}${
          state.fsType === "erofs" ? ` / ${state.compress}${state.compress !== "lz4" ? ` level ${state.level}` : ""}` : ""
        }`;
    appendLog(`Repacked to ${output} (${summary})`, "log-ok");
    toast(`Repacked ${project.info.name}.img`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Repack failed. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

/* ---------- Unpack ---------- */

async function unpack() {
  const image = imageInput.value.trim();
  const outDir = outInput.value.trim();
  if (!image) {
    toast("Choose an image file first.", true);
    return;
  }
  if (!outDir) {
    toast("Set a work folder first.", true);
    return;
  }
  setBusy(true);
  appendLog(`Unpacking ${image} ...`);
  try {
    const result = await invoke("unpack_image", { image, outDir });
    appendLog(result.log);
    appendLog(`Unpacked to ${result.dir} (.perms has fs_config and selinux_file_contexts)`, "log-ok");
    imageInput.value = "";
    state.repackDir = result.dir;
    await scanProjects();
    toast(`Unpacked ${result.info.name}`);
    setView("repack");
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Unpack failed. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function pickImage() {
  if (!invoke) return;
  try {
    const path = await invoke("pick_image");
    if (path) imageInput.value = path;
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

async function pickFolder() {
  if (!invoke) return;
  try {
    const path = await invoke("pick_folder", { title: "Choose the work folder" });
    if (path) {
      outInput.value = path;
      await scanProjects();
    }
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

/* ---------- Theme ---------- */

function applyTheme() {
  const saved = localStorage.getItem("bhk-theme");
  const theme = saved === "light" ? "light" : "dark";
  document.documentElement.dataset.theme = theme;
  $("themeLabel").textContent = theme === "dark" ? "Light theme" : "Dark theme";
}

function toggleTheme() {
  const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  localStorage.setItem("bhk-theme", next);
  applyTheme();
}

/* ---------- Events and init ---------- */

document.querySelectorAll(".nav-item[data-view]").forEach((btn) => {
  btn.addEventListener("click", () => setView(btn.dataset.view));
});

$("btnGoUnpack").addEventListener("click", () => setView("unpack"));
$("btnGoRepack").addEventListener("click", () => setView("repack"));
$("btnRefreshHome").addEventListener("click", scanProjects);
$("btnUnpack").addEventListener("click", unpack);
$("btnPickImage").addEventListener("click", pickImage);
$("btnPickFolder").addEventListener("click", pickFolder);
$("btnRepack").addEventListener("click", repack);
$("btnClearLog").addEventListener("click", () => (logBox.textContent = ""));
$("themeToggle").addEventListener("click", toggleTheme);

$("confirmCancel").addEventListener("click", () => closeConfirm(false));
$("confirmOk").addEventListener("click", () => closeConfirm(true));
$("confirmModal").addEventListener("click", (e) => {
  if (e.target === $("confirmModal")) closeConfirm(false);
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !$("confirmModal").classList.contains("hidden")) {
    closeConfirm(false);
  }
});
$("btnDeleteProject").addEventListener("click", () => {
  const project = currentProject();
  if (project) deleteProject(project.dir);
});

imageInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") unpack();
});

outInput.addEventListener("change", scanProjects);

repackSelect.addEventListener("change", () => {
  state.repackDir = repackSelect.value;
  loadProjectDefaults();
  refreshRepackOptions();
});

$("sparseToggle").addEventListener("change", (e) => {
  state.sparse = e.target.checked;
});

$("levelRange").addEventListener("input", (e) => {
  state.level = Number(e.target.value);
  $("levelValue").textContent = String(state.level);
});

async function init() {
  applyTheme();
  if (!invoke) {
    appendLog('Tauri API not found. Run the app with "npm run dev".', "log-err");
    projectGrid.innerHTML =
      '<div class="empty-state"><strong>Tauri API not found</strong><span>Run the app with npm run dev.</span></div>';
    return;
  }
  try {
    state.defaults = await invoke("get_defaults");
    if (!outInput.value) outInput.value = state.defaults.default_out;
    imageInput.placeholder = `${state.defaults.default_image_dir}/system.img`;
    $("binInfo").textContent = `Tools: ${state.defaults.bin_dir}`;
    appendLog(`Tool folder: ${state.defaults.bin_dir}`);
    await scanProjects();
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

init();
