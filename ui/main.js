const tauri = window.__TAURI__;
const invoke = tauri && tauri.core ? tauri.core.invoke : null;

const $ = (id) => document.getElementById(id);
const imageInput = $("image");
const outInput = $("outDir");
const logBox = $("log");
const projectsBody = $("projects");
const workPath = $("workPath");

function appendLog(text, cls) {
  if (!text) return;
  const span = document.createElement("span");
  if (cls) span.className = cls;
  span.textContent = text.endsWith("\n") ? text : text + "\n";
  logBox.appendChild(span);
  logBox.scrollTop = logBox.scrollHeight;
}

function setBusy(busy) {
  document.querySelectorAll("button").forEach((b) => (b.disabled = busy));
}

function escapeHtml(text) {
  return String(text)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

async function scanProjects() {
  const outDir = outInput.value.trim();
  workPath.textContent = outDir ? outDir : "";
  if (!invoke) {
    projectsBody.innerHTML =
      '<tr><td colspan="5" class="muted">Tauri API not found. Run the app with "npm run dev".</td></tr>';
    return;
  }
  if (!outDir) return;
  try {
    const projects = await invoke("scan_projects", { outDir });
    if (!projects.length) {
      projectsBody.innerHTML =
        '<tr><td colspan="5" class="muted">No unpacked images yet.</td></tr>';
      return;
    }
    projectsBody.innerHTML = projects
      .map(
        (p) => `
      <tr>
        <td><strong>${escapeHtml(p.info.name)}</strong></td>
        <td>${escapeHtml(p.info.fs_type)}</td>
        <td>${p.info.sparse ? "yes" : "no"}</td>
        <td class="path">${escapeHtml(p.dir)}</td>
        <td><button data-dir="${escapeHtml(p.dir)}" data-name="${escapeHtml(p.info.name)}" class="repack-btn">Repack</button></td>
      </tr>`
      )
      .join("");
    document.querySelectorAll(".repack-btn").forEach((btn) => {
      btn.addEventListener("click", () => repack(btn.dataset.dir, btn.dataset.name));
    });
  } catch (err) {
    appendLog(`Error: ${err}`, "log-err");
  }
}

async function unpack() {
  const image = imageInput.value.trim();
  const outDir = outInput.value.trim();
  if (!image) {
    appendLog("Choose an image file first.", "log-err");
    return;
  }
  if (!outDir) {
    appendLog("Set a work folder first.", "log-err");
    return;
  }
  setBusy(true);
  appendLog(`Unpacking ${image} ...`);
  try {
    const result = await invoke("unpack_image", { image, outDir });
    appendLog(result.log);
    appendLog(`Unpacked to ${result.dir} (.perms has fs_config and selinux_file_contexts)`, "log-ok");
    imageInput.value = "";
    await scanProjects();
  } catch (err) {
    appendLog(String(err), "log-err");
  } finally {
    setBusy(false);
  }
}

async function repack(projectDir, name) {
  const outDir = outInput.value.trim();
  if (!outDir) return;
  const sep = outDir.includes("\\") ? "\\" : "/";
  const output = `${outDir}${sep}rebuilt${sep}${name}.img`;
  setBusy(true);
  appendLog(`Repacking ${name} -> ${output} ...`);
  try {
    const log = await invoke("repack_image", { projectDir, output });
    appendLog(log);
    appendLog(`Repacked to ${output}`, "log-ok");
  } catch (err) {
    appendLog(String(err), "log-err");
  } finally {
    setBusy(false);
    await scanProjects();
  }
}

async function init() {
  if (!invoke) {
    appendLog("Tauri API not found. Run the app with `npm run dev`.", "log-err");
    return;
  }
  try {
    const defaults = await invoke("get_defaults");
    if (!outInput.value) outInput.value = defaults.default_out;
    imageInput.placeholder = `${defaults.default_image_dir}/system.img`;
    appendLog(`Tool folder: ${defaults.bin_dir}`);
    await scanProjects();
  } catch (err) {
    appendLog(String(err), "log-err");
  }
}

$("btnUnpack").addEventListener("click", unpack);
$("btnScan").addEventListener("click", scanProjects);
outInput.addEventListener("change", scanProjects);
imageInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") unpack();
});
init();
