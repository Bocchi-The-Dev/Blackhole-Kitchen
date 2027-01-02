const tauri = window.__TAURI__;
const invoke = tauri && tauri.core ? tauri.core.invoke : null;

const $ = (id) => document.getElementById(id);

const logBox = $("log");
const outInput = $("outDir");
const imageInput = $("image");
const projectGrid = $("projectGrid");
const projectsList = $("projectsList");
const repackSelect = $("repackProject");

const VIEW_META = {
  home: {
    title: "Home",
    subtitle: "Overview of your unpacked Android images.",
  },
  projects: {
    title: "Projects",
    subtitle: "Create projects and manage their images.",
  },
  unpack: {
    title: "Unpack",
    subtitle: "Choose an image and turn it into an editable project.",
  },
  repack: {
    title: "Repack",
    subtitle: "Rebuild an image with the filesystem and compression you want.",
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

const F2FS_ALGORITHMS = {
  lz4: { label: "LZ4" },
  lzo: { label: "LZO" },
};

const ICON_PARTITION =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="M7 9h10M7 13h6"/></svg>';
const ICON_BOOT =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v8m0 0-3-3m3 3 3-3"/><rect x="5" y="13" width="14" height="8" rx="2.5"/></svg>';
const ICON_FOLDER =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>';
const ICON_DELETE =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V5a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2M6 7l1 13h10l1-13M10 11v5M14 11v5"/></svg>';
const ICON_PLUS =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14M5 12h14"/></svg>';
const ICON_RENAME =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20h4l10.5-10.5a2.1 2.1 0 0 0-3-3L5 17v3z"/><path d="M13.5 6.5l3 3"/></svg>';

const state = {
  defaults: null,
  projects: [],
  view: "home",
  repackImage: "",
  fsType: "ext4",
  sparse: false,
  compress: "lz4",
  level: 0,
  f2fsCompress: false,
  f2fsCompressAlg: "lz4",
  busy: false,
  search: "",
  progress: null,
  homeDirty: true,
  projectsDirty: true,
  lastFsOriginal: null,
};

const STAGE_LABELS = {
  unpack: "Extracting image",
  pack: "Repacking image",
  sparse: "Converting to sparse image",
};

const HTML_ESC_RE = /[&<>"']/;
function escapeHtml(text) {
  const s = String(text);
  if (!HTML_ESC_RE.test(s)) return s;
  return s
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function formatBytes(bytes) {
  const n = Number(bytes) || 0;
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = n / 1024;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value >= 10 ? value.toFixed(0) : value.toFixed(1)} ${units[i]}`;
}

function formatDate(unix) {
  if (!unix) return "";
  const d = new Date(unix * 1000);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

function imageCountLabel(count) {
  return count === 1 ? "1 image" : `${count} images`;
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

const MAX_LOG_NODES = 200;
const MAX_LOG_CHARS = 250000;
let logChars = 0;
let logScrollRaf = 0;

function appendLog(text, cls) {
  if (!text) return;
  const line = text.endsWith("\n") ? text : text + "\n";
  const span = document.createElement("span");
  if (cls) span.className = cls;
  span.textContent = line;
  logBox.appendChild(span);
  logChars += line.length;
  while (
    logBox.childNodes.length > MAX_LOG_NODES ||
    (logChars > MAX_LOG_CHARS && logBox.childNodes.length > 1)
  ) {
    const first = logBox.firstChild;
    logChars -= first.textContent ? first.textContent.length : 0;
    logBox.removeChild(first);
  }
  if (!logScrollRaf) {
    logScrollRaf = requestAnimationFrame(() => {
      logScrollRaf = 0;
      logBox.scrollTop = logBox.scrollHeight;
    });
  }
}

function setBusy(busy) {
  state.busy = busy;
  document.querySelectorAll("button, input, select").forEach((el) => {
    if (busy) {
      if (!el.disabled) {
        el.dataset.busyDisabled = "1";
        el.disabled = true;
      }
    } else if (el.dataset.busyDisabled === "1") {
      delete el.dataset.busyDisabled;
      el.disabled = false;
    }
  });
  updateRepackButton();
}

/* ---------- Progress ---------- */

const progressPanels = Array.from(document.querySelectorAll("[data-progress]")).map((panel) => ({
  panel,
  stage: panel.querySelector("[data-progress-stage]"),
  pct: panel.querySelector("[data-progress-pct]"),
  bar: panel.querySelector("[data-progress-bar]"),
  track: panel.querySelector(".progress-track"),
  meta: panel.querySelector("[data-progress-meta]"),
}));
let progressRaf = 0;
let lastProgressStage = "";
let lastProgressPct = "";
let lastProgressMeta = "";
let lastProgressAria = "";

function renderProgress() {
  progressRaf = 0;
  const p = state.progress;
  if (!p) {
    for (const ref of progressPanels) {
      ref.panel.classList.add("hidden");
    }
    lastProgressStage = "";
    lastProgressPct = "";
    lastProgressMeta = "";
    lastProgressAria = "";
    return;
  }
  const percent =
    typeof p.percent === "number" && Number.isFinite(p.percent)
      ? Math.max(0, Math.min(100, p.percent))
      : null;
  const indeterminate = percent === null;
  const stageText = STAGE_LABELS[p.stage] || "Working…";
  const pctText = indeterminate ? "" : `${percent.toFixed(1)}%`;
  const parts = [];
  if (p.label) parts.push(p.label);
  if (typeof p.done === "number" && typeof p.total === "number" && p.total > 0) {
    parts.push(`${p.done} / ${p.total} files`);
  }
  const metaText = parts.join(" · ");
  const ariaVal = indeterminate ? "" : String(Math.round(percent));
  const scale = indeterminate ? "" : `scaleX(${percent / 100})`;

  const stageChanged = stageText !== lastProgressStage;
  const pctChanged = pctText !== lastProgressPct;
  const metaChanged = metaText !== lastProgressMeta;
  const ariaChanged = ariaVal !== lastProgressAria;

  for (const ref of progressPanels) {
    ref.panel.classList.remove("hidden");
    ref.panel.classList.toggle("indeterminate", indeterminate);
    if (stageChanged) {
      ref.stage.textContent = stageText;
      ref.track.setAttribute("aria-label", stageText);
    }
    if (pctChanged) ref.pct.textContent = pctText;
    ref.bar.style.transform = scale;
    if (ariaChanged) {
      if (indeterminate) ref.track.removeAttribute("aria-valuenow");
      else ref.track.setAttribute("aria-valuenow", ariaVal);
    }
    if (metaChanged) ref.meta.textContent = metaText;
  }
  lastProgressStage = stageText;
  lastProgressPct = pctText;
  lastProgressMeta = metaText;
  lastProgressAria = ariaVal;
}

function scheduleProgressRender() {
  if (!progressRaf) {
    progressRaf = requestAnimationFrame(renderProgress);
  }
}

function startProgress(stage, label) {
  state.progress = { stage, label, percent: null, done: null, total: null };
  renderProgress();
}

function onProgress(update) {
  if (!state.progress || !update || typeof update !== "object") return;
  state.progress = { ...state.progress, ...update };
  scheduleProgressRender();
}

function clearProgress() {
  if (progressRaf) {
    cancelAnimationFrame(progressRaf);
    progressRaf = 0;
  }
  state.progress = null;
  renderProgress();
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

function findProject(dir) {
  return state.projects.find((p) => p.dir === dir) || null;
}

function currentImage() {
  for (const project of state.projects) {
    for (const image of project.images) {
      if (image.dir === state.repackImage) return { project, image };
    }
  }
  return null;
}

/* ---------- Navigation ---------- */

function setView(view) {
  state.view = view;
  document.querySelectorAll(".nav-item[data-view]").forEach((btn) => {
    const active = btn.dataset.view === view;
    btn.classList.toggle("active", active);
    if (active) btn.setAttribute("aria-current", "page");
    else btn.removeAttribute("aria-current");
  });
  document.querySelectorAll(".view").forEach((section) => {
    section.classList.toggle("active", section.id === `view-${view}`);
  });
  const meta = VIEW_META[view] || VIEW_META.home;
  $("pageTitle").textContent = meta.title;
  $("pageSubtitle").textContent = meta.subtitle;
  if (view === "home" && state.homeDirty) {
    renderHome();
  }
  if (view === "projects" && state.projectsDirty) {
    renderProjects();
  }
  if (view === "repack") {
    const previous = state.repackImage;
    fillProjectSelect();
    if (state.repackImage !== previous) loadProjectDefaults();
    refreshRepackOptions();
  }
}

function goRepack(imageDir) {
  if (state.busy) return;
  if (state.repackImage !== imageDir) {
    state.repackImage = imageDir;
    loadProjectDefaults();
  }
  setView("repack");
}

/* ---------- Home ---------- */

function updateWorkPath() {
  $("workPath").textContent = workDir() ? `Work folder: ${workDir()}` : "";
  $("projectsPath").textContent = workDir() ? `Work folder: ${workDir()}` : "";
}

function updateStats() {
  const projects = state.projects;
  const images = projects.flatMap((p) => p.images);
  $("statProjects").textContent = String(projects.length);
  $("statImages").textContent = String(images.length);
  $("statSparse").textContent = String(images.filter((img) => img.info.sparse).length);
}

function renderHome() {
  state.homeDirty = false;
  updateStats();
  updateWorkPath();
  if (!state.projects.length) {
    projectGrid.innerHTML = `
      <div class="empty-state">
        <strong>No projects yet</strong>
        <span>Unpack an image or create a project to get started.</span>
        <div class="head-actions">
          <button class="btn tonal small" type="button" id="emptyUnpackBtn">Unpack an image</button>
          <button class="btn filled small" type="button" id="emptyCreateBtn">New project</button>
        </div>
      </div>`;
    return;
  }

  projectGrid.innerHTML = state.projects
    .map((p) => {
      const imageTags = p.images.length
        ? p.images
            .slice(0, 5)
            .map(
              (img) =>
                `<span class="tag">${escapeHtml(img.info.name)} · ${escapeHtml(img.info.fs_type.toUpperCase())}</span>`
            )
            .join("") + (p.images.length > 5 ? `<span class="tag">+${p.images.length - 5}</span>` : "")
        : '<span class="muted">No images yet.</span>';
      const firstImage = p.images[0];
      return `
      <article class="project-card">
        <div class="project-top">
          <div class="project-badge">${ICON_FOLDER}</div>
          <div class="project-title">
            <h3>${escapeHtml(p.name)}</h3>
            <div class="chips-row">
              <span class="tag">${imageCountLabel(p.images.length)}</span>
              <span class="tag">${escapeHtml(formatBytes(p.size))}</span>
            </div>
          </div>
        </div>
        <div class="chips-row">${imageTags}</div>
        <div class="project-paths">
          <span title="${escapeHtml(p.dir)}">Folder: ${escapeHtml(p.dir)}</span>
        </div>
        <div class="project-actions">
          <button class="btn text small danger-text" type="button" data-delete="${escapeHtml(p.dir)}">${ICON_DELETE}Delete</button>
          <button class="btn tonal small" type="button" data-manage="${escapeHtml(p.dir)}">Open</button>
          <button class="btn tonal small" type="button" data-repack-first="${escapeHtml(firstImage ? firstImage.dir : "")}" ${firstImage ? "" : "disabled"}>Repack</button>
        </div>
      </article>`;
    })
    .join("");
}

/* ---------- Projects page ---------- */

function projectMatches(project, query) {
  if (!query) return true;
  return project._searchText.includes(query);
}

function renderProjects() {
  state.projectsDirty = false;
  updateWorkPath();
  const query = state.search.trim().toLowerCase();
  const projects = query ? state.projects.filter((p) => projectMatches(p, query)) : state.projects;

  if (!projects.length) {
    projectsList.innerHTML = `
      <div class="empty-state">
        <strong>${state.projects.length ? "No matching projects" : "No projects yet"}</strong>
        <span>${state.projects.length ? "Try another search." : "Create a project, then add images to it with the file picker."}</span>
        ${state.projects.length ? "" : '<button class="btn filled small" type="button" id="emptyNewProject">New project</button>'}
      </div>`;
    return;
  }

  projectsList.innerHTML = projects
    .map((p) => {
      const images = p.images.length
        ? p.images
            .map((img) => {
              const info = img.info;
              const boot = info.kind === "boot";
              return `
              <div class="image-row">
                <div class="image-main">
                  <div class="project-badge small ${boot ? "boot" : ""}">${boot ? ICON_BOOT : ICON_PARTITION}</div>
                  <div class="image-text">
                    <strong>${escapeHtml(info.name)}</strong>
                    <div class="chips-row">
                      <span class="tag">${escapeHtml(info.fs_type.toUpperCase())}</span>
                      ${info.sparse ? '<span class="tag sparse-tag">SPARSE</span>' : ""}
                      ${boot ? "" : `<span class="tag">${escapeHtml(info.mount_point || "/")}</span>`}
                    </div>
                    <span class="image-src" title="${escapeHtml(info.source || "")}">Source: ${escapeHtml(info.source || "-")}</span>
                  </div>
                </div>
                <div class="image-actions">
                  <button class="btn tonal small" type="button" data-repack-image="${escapeHtml(img.dir)}">Repack</button>
                  <button class="btn text small danger-text" type="button" data-remove-image="${escapeHtml(img.dir)}" data-project="${escapeHtml(p.dir)}">${ICON_DELETE}Remove</button>
                </div>
              </div>`;
            })
            .join("")
        : '<div class="image-empty">No images yet. Use "Add image" to unpack an image into this project.</div>';

      return `
      <article class="project-card project-manage-card">
        <div class="project-manage-head">
          <div class="project-top">
            <div class="project-badge">${ICON_FOLDER}</div>
            <div class="project-title">
              <h3>${escapeHtml(p.name)}</h3>
              <div class="chips-row">
                <span class="tag">${imageCountLabel(p.images.length)}</span>
                <span class="tag">${escapeHtml(formatBytes(p.size))}</span>
                ${p.created ? `<span class="tag">${escapeHtml(formatDate(p.created))}</span>` : ""}
              </div>
            </div>
          </div>
          <div class="project-actions">
            <button class="btn text small" type="button" data-open-folder="${escapeHtml(p.dir)}" title="Open this project folder in the file manager">Open folder</button>
            <button class="btn text small" type="button" data-rename="${escapeHtml(p.dir)}">${ICON_RENAME}Rename</button>
            <button class="btn text small danger-text" type="button" data-delete-project="${escapeHtml(p.dir)}">${ICON_DELETE}Delete project</button>
          </div>
        </div>
        <div class="project-paths">
          <span title="${escapeHtml(p.dir)}">Folder: ${escapeHtml(p.dir)}</span>
        </div>
        <div class="image-list">${images}</div>
        <div class="project-actions left">
          <button class="btn tonal small" type="button" data-add-image="${escapeHtml(p.dir)}">${ICON_PLUS}Add image</button>
          <span class="small-note">Pick system, vendor, product, boot or other images for this project.</span>
        </div>
      </article>`;
    })
    .join("");
}

/* ---------- Project actions ---------- */

let scanToken = 0;
async function scanProjects() {
  if (!invoke) return;
  const dir = workDir();
  if (!dir) return;
  const token = ++scanToken;
  try {
    const projects = await invoke("scan_projects", { outDir: dir });
    if (token !== scanToken) return;
    for (const p of projects) {
      p._searchText = [
        p.name,
        p.dir,
        ...p.images.flatMap((img) => [img.info.name, img.info.fs_type, img.info.source]),
      ]
        .join(" ")
        .toLowerCase();
    }
    state.projects = projects;
    state.homeDirty = true;
    state.projectsDirty = true;
    const exists = state.projects.some((p) => p.images.some((img) => img.dir === state.repackImage));
    if (!exists) state.repackImage = "";
    if (state.view === "home") renderHome();
    if (state.view === "projects") renderProjects();
    if (state.view === "repack") {
      const previous = state.repackImage;
      fillProjectSelect();
      if (state.repackImage !== previous) loadProjectDefaults();
      refreshRepackOptions();
    }
    loadProjectSizes(token);
  } catch (err) {
    appendLog(`Error: ${err}`, "log-err");
  }
}

async function loadProjectSizes(token) {
  for (const p of state.projects) {
    if (token !== scanToken) return;
    try {
      const size = await invoke("get_project_size", { projectDir: p.dir });
      if (token !== scanToken) return;
      const target = state.projects.find((x) => x.dir === p.dir);
      if (target) target.size = size || 0;
    } catch (_err) {
      /* size is cosmetic */
    }
  }
  if (token !== scanToken) return;
  if (state.view === "home") renderHome();
  if (state.view === "projects") renderProjects();
}

async function createProject() {
  if (state.busy) return;
  const input = await openPrompt(
    "New project",
    "Give the project a name. You can add images to it after it is created.",
    "My ROM",
    "",
    "Create project"
  );
  if (input === null) return;
  const name = input.trim();
  if (!name) {
    toast("Project name cannot be empty.", true);
    return;
  }
  setBusy(true);
  try {
    const project = await invoke("create_project", { outDir: workDir(), name });
    appendLog(`Created project "${project.name}" at ${project.dir}`, "log-ok");
    await scanProjects();
    setView("projects");
    toast(`Created project ${project.name}`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Could not create the project. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function addImage(projectDir) {
  if (!invoke || state.busy) return;
  let image;
  try {
    image = await invoke("pick_image", { title: "Choose an image to add to the project" });
  } catch (err) {
    appendLog(String(err), "log-err");
    return;
  }
  if (!image) return;
  const project = findProject(projectDir);
  setBusy(true);
  startProgress("unpack", "Preparing to unpack image…");
  appendLog(`Adding ${image} to project "${project ? project.name : projectDir}" ...`);
  try {
    const result = await invoke("add_image", { projectDir, image });
    appendLog(result.log);
    appendLog(`Added ${result.info.name} (${result.info.fs_type}) to the project`, "log-ok");
    await scanProjects();
    toast(`Added ${result.info.name}.img`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Could not add the image. See the activity log.", true);
  } finally {
    setBusy(false);
    clearProgress();
  }
}

async function removeImage(projectDir, imageDir) {
  if (state.busy) return;
  const project = findProject(projectDir);
  const image = project ? project.images.find((img) => img.dir === imageDir) : null;
  const ok = await openConfirm(
    "Remove image?",
    `This removes "${image ? image.info.name : imageDir}" from the project and deletes its files:\n${imageDir}`,
    "Remove image",
    true
  );
  if (!ok) return;
  setBusy(true);
  try {
    await invoke("remove_image", { projectDir, imageDir });
    appendLog(`Removed image ${image ? image.info.name : imageDir} from project`, "log-ok");
    await scanProjects();
    toast("Removed image from project");
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Could not remove the image. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function renameProject(projectDir) {
  if (state.busy) return;
  const project = findProject(projectDir);
  if (!project) return;
  const input = await openPrompt(
    "Rename project",
    "Enter a new name for the project folder and title.",
    "Project name",
    project.name,
    "Rename"
  );
  if (input === null) return;
  const name = input.trim();
  if (!name) {
    toast("Project name cannot be empty.", true);
    return;
  }
  if (name === project.name) return;
  setBusy(true);
  try {
    await invoke("rename_project", { projectDir, newName: name });
    appendLog(`Renamed project "${project.name}" to "${name}"`, "log-ok");
    await scanProjects();
    toast("Renamed project");
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Could not rename the project. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function deleteProject(projectDir) {
  if (state.busy) return;
  const project = findProject(projectDir);
  if (!project) return;
  const ok = await openConfirm(
    "Delete project?",
    `This deletes the project "${project.name}" (${imageCountLabel(project.images.length)}) and all its files:\n${project.dir}`,
    "Delete project",
    true
  );
  if (!ok) return;
  setBusy(true);
  try {
    await invoke("delete_project", { projectDir: project.dir });
    if (
      state.repackImage &&
      (state.repackImage === project.dir ||
        state.repackImage.startsWith(project.dir + "/") ||
        state.repackImage.startsWith(project.dir + "\\"))
    ) {
      state.repackImage = "";
    }
    appendLog(`Deleted project "${project.name}" (${project.dir})`, "log-ok");
    await scanProjects();
    toast(`Deleted project ${project.name}`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Could not delete the project. See the activity log.", true);
  } finally {
    setBusy(false);
  }
}

async function openFolder(path) {
  if (state.busy) return;
  try {
    await invoke("open_folder", { path });
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

/* ---------- Dialog ---------- */

let modalResolve = null;
let modalMode = "confirm";
let modalReturnFocus = null;

function openModal({ title, text, okLabel, danger, input }) {
  if (modalResolve) return Promise.resolve(input ? null : false);
  return new Promise((resolve) => {
    modalResolve = resolve;
    modalMode = input ? "prompt" : "confirm";
    modalReturnFocus =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    $("confirmTitle").textContent = title;
    const textEl = $("confirmText");
    textEl.textContent = text || "";
    textEl.classList.toggle("hidden", !text);
    const okBtn = $("confirmOk");
    okBtn.textContent = okLabel || "OK";
    okBtn.classList.toggle("danger", !!danger);
    okBtn.classList.toggle("filled", !danger);
    const inp = $("confirmInput");
    inp.classList.toggle("hidden", !input);
    inp.setAttribute("aria-label", title || "Value");
    if (input) {
      inp.placeholder = input.placeholder || "";
      inp.value = input.value || "";
    } else {
      inp.value = "";
    }
    $("confirmModal").classList.remove("hidden");
    if (input) {
      setTimeout(() => {
        inp.focus();
        inp.select();
      }, 0);
    } else {
      $("confirmCancel").focus();
    }
  });
}

function openConfirm(title, text, okLabel, danger) {
  return openModal({ title, text, okLabel, danger });
}

function openPrompt(title, text, placeholder, value, okLabel) {
  return openModal({ title, text, okLabel, input: { placeholder, value } });
}

function closeModal(accepted) {
  const mode = modalMode;
  const value = $("confirmInput").value;
  const resolve = modalResolve;
  modalResolve = null;
  $("confirmModal").classList.add("hidden");
  const returnFocus = modalReturnFocus;
  modalReturnFocus = null;
  if (returnFocus && document.contains(returnFocus) && !returnFocus.disabled) {
    returnFocus.focus();
  }
  if (!resolve) return;
  if (mode === "prompt") resolve(accepted ? value : null);
  else resolve(!!accepted);
}

/* ---------- Repack ---------- */

function fillProjectSelect() {
  const groups = state.projects
    .filter((p) => p.images.length)
    .map((p) => {
      const options = p.images
        .map(
          (img) =>
            `<option value="${escapeHtml(img.dir)}">${escapeHtml(img.info.name)} (${escapeHtml(img.info.fs_type.toUpperCase())})</option>`
        )
        .join("");
      return `<optgroup label="${escapeHtml(p.name)}">${options}</optgroup>`;
    })
    .join("");
  repackSelect.innerHTML = `<option value="">Choose an image…</option>` + groups;

  const exists = state.projects.some((p) => p.images.some((img) => img.dir === state.repackImage));
  if (!exists) {
    const first = state.projects.flatMap((p) => p.images)[0];
    state.repackImage = first ? first.dir : "";
  }
  repackSelect.value = state.repackImage;
}

function loadProjectDefaults() {
  const cur = currentImage();
  if (!cur) {
    state.fsType = "ext4";
    state.sparse = false;
    return;
  }
  state.fsType = cur.image.info.kind === "boot" ? "ext4" : cur.image.info.fs_type;
  state.sparse = !!cur.image.info.sparse;
}

function renderDetails() {
  const cur = currentImage();
  const details = $("repackDetails");
  if (!cur) {
    details.innerHTML = "";
    return;
  }
  const info = cur.image.info;
  details.innerHTML = `
    <span class="detail-pill">Project: ${escapeHtml(cur.project.name)}</span>
    <span class="detail-pill">Image: ${escapeHtml(info.name)}</span>
    <span class="detail-pill">Type: ${escapeHtml(info.fs_type.toUpperCase())}</span>
    <span class="detail-pill">${info.sparse ? "Sparse source" : "Raw source"}</span>
    <span class="detail-pill">Mount: <code>${escapeHtml(info.mount_point || "-")}</code></span>
    <span class="detail-pill">Folder: <code>${escapeHtml(cur.image.dir)}</code></span>`;
}

function updateChipSelection(container, attr, activeValue) {
  for (const btn of container.children) {
    const selected = btn.dataset[attr] === activeValue;
    btn.classList.toggle("selected", selected);
    btn.setAttribute("aria-pressed", String(selected));
  }
}

function renderFsChips() {
  const wrap = $("fsChips");
  const cur = currentImage();
  const original = cur && cur.image.info.kind !== "boot" ? cur.image.info.fs_type : "";
  if (wrap.children.length !== FS_TYPES.length || state.lastFsOriginal !== original) {
    state.lastFsOriginal = original;
    wrap.innerHTML = FS_TYPES.map((fs) => {
      const selected = fs.id === state.fsType;
      const suffix = fs.id === original ? " <small>(original)</small>" : "";
      return `<button type="button" class="chip ${selected ? "selected" : ""}" data-fs="${fs.id}" aria-pressed="${selected}">${fs.label}${suffix}</button>`;
    }).join("");
  } else {
    updateChipSelection(wrap, "fs", state.fsType);
  }
}

function renderCompressChips() {
  const wrap = $("compressChips");
  if (!wrap.children.length) {
    wrap.innerHTML = Object.entries(COMPRESSIONS)
      .map(
        ([id, info]) =>
          `<button type="button" class="chip ${id === state.compress ? "selected" : ""}" data-compress="${id}" aria-pressed="${id === state.compress}">${info.label}</button>`
      )
      .join("");
  } else {
    updateChipSelection(wrap, "compress", state.compress);
  }
}

function renderF2fsAlgChips() {
  const wrap = $("f2fsAlgChips");
  if (!wrap.children.length) {
    wrap.innerHTML = Object.entries(F2FS_ALGORITHMS)
      .map(
        ([id, info]) =>
          `<button type="button" class="chip ${id === state.f2fsCompressAlg ? "selected" : ""}" data-f2fs-alg="${id}" aria-pressed="${id === state.f2fsCompressAlg}">${info.label}</button>`
      )
      .join("");
  } else {
    updateChipSelection(wrap, "f2fsAlg", state.f2fsCompressAlg);
  }
}

function refreshRepackOptions() {
  const cur = currentImage();
  const boot = !!(cur && cur.image.info.kind === "boot");

  renderDetails();

  $("bootNote").classList.toggle("hidden", !boot);
  $("fsSection").classList.toggle("hidden", !!boot);
  $("optionsHint").textContent = cur
    ? boot
      ? "Boot image project."
      : "Choose filesystem, sparse mode and compression."
    : "Pick an image first.";

  const output = cur
    ? joinPath(joinPath(workDir(), "rebuilt"), `${cur.image.info.name}.img`)
    : "-";
  $("repackOutput").textContent = output;

  if (!boot) {
    renderFsChips();
    renderCompressChips();

    const erofs = state.fsType === "erofs";
    const f2fs = state.fsType === "f2fs";
    $("erofsOptions").classList.toggle("hidden", !erofs);
    $("f2fsOptions").classList.toggle("hidden", !f2fs);
    if (f2fs) {
      $("f2fsCompressToggle").checked = state.f2fsCompress;
      $("f2fsAlgRow").classList.toggle("hidden", !state.f2fsCompress);
      renderF2fsAlgChips();
    }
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
  if (btn) btn.disabled = state.busy || !currentImage();
}

async function repack() {
  if (state.busy) return;
  const cur = currentImage();
  if (!cur) {
    toast("Choose an image first.", true);
    return;
  }
  const output = $("repackOutput").textContent;
  const boot = cur.image.info.kind === "boot";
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
        f2fsCompress: state.fsType === "f2fs" ? state.f2fsCompress : undefined,
        f2fsCompressAlg:
          state.fsType === "f2fs" && state.f2fsCompress
            ? state.f2fsCompressAlg
            : undefined,
      };
  setBusy(true);
  startProgress("pack", "Preparing to repack image…");
  appendLog(`Repacking ${cur.project.name} / ${cur.image.info.name} -> ${output} ...`);
  try {
    const log = await invoke("repack_image", {
      projectDir: cur.image.dir,
      output,
      options,
    });
    appendLog(log);
    const summary = boot
      ? "boot"
      : `${state.fsType.toUpperCase()}${state.sparse ? " sparse" : ""}${
          state.fsType === "erofs"
            ? ` / ${state.compress}${state.compress !== "lz4" ? ` level ${state.level}` : ""}`
            : state.fsType === "f2fs" && state.f2fsCompress
              ? ` / ${state.f2fsCompressAlg} compression`
              : ""
        }`;
    appendLog(`Repacked to ${output} (${summary})`, "log-ok");
    toast(`Repacked ${cur.image.info.name}.img`);
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Repack failed. See the activity log.", true);
  } finally {
    setBusy(false);
    clearProgress();
  }
}

/* ---------- Unpack ---------- */

async function unpack() {
  if (state.busy) return;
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
  startProgress("unpack", "Preparing to unpack image…");
  appendLog(`Unpacking ${image} ...`);
  try {
    const result = await invoke("unpack_image", { image, outDir });
    appendLog(result.log);
    appendLog(
      `Unpacked to ${result.dir} (.perms has fs_config and selinux_file_contexts)`,
      "log-ok"
    );
    imageInput.value = "";
    state.repackImage = result.dir;
    await scanProjects();
    loadProjectDefaults();
    toast(`Unpacked ${result.info.name}`);
    setView("repack");
  } catch (err) {
    appendLog(String(err), "log-err");
    toast("Unpack failed. See the activity log.", true);
  } finally {
    setBusy(false);
    clearProgress();
  }
}

async function pickImage() {
  if (!invoke || state.busy) return;
  try {
    const path = await invoke("pick_image", { title: "Choose an image to unpack" });
    if (path) imageInput.value = path;
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

async function pickFolder() {
  if (!invoke || state.busy) return;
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
  let saved = null;
  try {
    saved = localStorage.getItem("bhk-theme");
  } catch (_err) {
    saved = null;
  }
  const theme = saved === "light" ? "light" : "dark";
  document.documentElement.dataset.theme = theme;
  $("themeLabel").textContent = theme === "dark" ? "Light theme" : "Dark theme";
  const label = theme === "dark" ? "Switch to light theme" : "Switch to dark theme";
  const toggle = $("themeToggle");
  toggle.title = label;
  toggle.setAttribute("aria-label", label);
}

function toggleTheme() {
  const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  try {
    localStorage.setItem("bhk-theme", next);
  } catch (_err) {
    // Theme still switches for this session.
  }
  applyTheme();
}

/* ---------- Events and init ---------- */

document.querySelectorAll(".nav-item[data-view]").forEach((btn) => {
  btn.addEventListener("click", () => setView(btn.dataset.view));
});

$("btnGoUnpack").addEventListener("click", () => setView("unpack"));
$("btnGoProjects").addEventListener("click", () => setView("projects"));
$("btnRefreshHome").addEventListener("click", scanProjects);
$("btnRefreshProjects").addEventListener("click", scanProjects);
$("btnNewProject").addEventListener("click", createProject);
$("btnUnpack").addEventListener("click", unpack);
$("btnPickImage").addEventListener("click", pickImage);
$("btnPickFolder").addEventListener("click", pickFolder);
$("btnRepack").addEventListener("click", repack);
$("btnClearLog").addEventListener("click", () => {
  logBox.textContent = "";
  logChars = 0;
});
$("themeToggle").addEventListener("click", toggleTheme);

projectGrid.addEventListener("click", (e) => {
  const btn = e.target.closest("button");
  if (!btn || btn.disabled) return;
  if (btn.id === "emptyUnpackBtn") setView("unpack");
  else if (btn.id === "emptyCreateBtn") createProject();
  else if (btn.dataset.delete) deleteProject(btn.dataset.delete);
  else if (btn.dataset.manage) setView("projects");
  else if (btn.dataset.repackFirst) goRepack(btn.dataset.repackFirst);
});

projectsList.addEventListener("click", (e) => {
  const btn = e.target.closest("button");
  if (!btn || btn.disabled) return;
  if (btn.id === "emptyNewProject") createProject();
  else if (btn.dataset.repackImage) goRepack(btn.dataset.repackImage);
  else if (btn.dataset.removeImage) removeImage(btn.dataset.project, btn.dataset.removeImage);
  else if (btn.dataset.addImage) addImage(btn.dataset.addImage);
  else if (btn.dataset.openFolder) openFolder(btn.dataset.openFolder);
  else if (btn.dataset.rename) renameProject(btn.dataset.rename);
  else if (btn.dataset.deleteProject) deleteProject(btn.dataset.deleteProject);
});

$("fsChips").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-fs]");
  if (!btn || btn.disabled) return;
  if (state.fsType !== btn.dataset.fs) {
    state.fsType = btn.dataset.fs;
    refreshRepackOptions();
  }
});

$("compressChips").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-compress]");
  if (!btn || btn.disabled) return;
  const id = btn.dataset.compress;
  if (state.compress !== id) {
    state.compress = id;
    state.level = COMPRESSIONS[id].def;
    refreshRepackOptions();
  }
});

$("f2fsAlgChips").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-f2fs-alg]");
  if (!btn || btn.disabled) return;
  if (state.f2fsCompressAlg !== btn.dataset.f2fsAlg) {
    state.f2fsCompressAlg = btn.dataset.f2fsAlg;
    refreshRepackOptions();
  }
});

$("confirmCancel").addEventListener("click", () => closeModal(false));
$("confirmOk").addEventListener("click", () => closeModal(true));
$("confirmModal").addEventListener("click", (e) => {
  if (e.target === $("confirmModal")) closeModal(false);
});
$("confirmInput").addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    closeModal(true);
  }
});
$("confirmModal").addEventListener("keydown", (e) => {
  if (e.key !== "Tab") return;
  const focusable = Array.from(
    $("confirmModal").querySelectorAll("button, input")
  ).filter((el) => !el.disabled && !el.classList.contains("hidden"));
  if (!focusable.length) return;
  const first = focusable[0];
  const last = focusable[focusable.length - 1];
  if (e.shiftKey && document.activeElement === first) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && document.activeElement === last) {
    e.preventDefault();
    first.focus();
  }
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !$("confirmModal").classList.contains("hidden")) {
    closeModal(false);
  }
});

$("projectSearch").addEventListener("input", (e) => {
  state.search = e.target.value;
  renderProjects();
});

imageInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") unpack();
});

outInput.addEventListener("change", scanProjects);

repackSelect.addEventListener("change", () => {
  state.repackImage = repackSelect.value;
  loadProjectDefaults();
  refreshRepackOptions();
});

$("sparseToggle").addEventListener("change", (e) => {
  state.sparse = e.target.checked;
});

$("f2fsCompressToggle").addEventListener("change", (e) => {
  state.f2fsCompress = e.target.checked;
  refreshRepackOptions();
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
    if (tauri && tauri.event && typeof tauri.event.listen === "function") {
      const listener = tauri.event.listen("kitchen-progress", (event) =>
        onProgress(event.payload)
      );
      if (listener && typeof listener.catch === "function") {
        listener.catch((err) => appendLog(`Progress listener failed: ${err}`, "log-err"));
      }
    }
    state.defaults = await invoke("get_defaults");
    if (!outInput.value) outInput.value = state.defaults.default_out;
    imageInput.placeholder = joinPath(state.defaults.default_image_dir, "system.img");
    $("binInfo").textContent = `Tools: ${state.defaults.bin_dir}`;
    appendLog(`Tool folder: ${state.defaults.bin_dir}`);
    await scanProjects();
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

init();
