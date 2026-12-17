use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const SPARSE_MAGIC: [u8; 4] = [0x3a, 0xff, 0x26, 0xed];
const PERMS_DIR: &str = ".perms";
const INFO_FILE: &str = "image.json";
const PROJECT_FILE: &str = "project.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    /// Partition name, equal to the image file stem (e.g. "system").
    pub name: String,
    /// "fs" or "boot".
    pub kind: String,
    /// "ext4", "erofs", "f2fs" or "boot".
    pub fs_type: String,
    pub sparse: bool,
    pub mount_point: String,
    pub label: String,
    /// Path of the original image file. Needed to repack boot images.
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnpackResult {
    pub info: ImageInfo,
    /// Folder of the unpacked image inside the project folder.
    pub dir: String,
    /// Project folder that holds this image.
    pub project_dir: String,
    pub log: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    #[serde(default)]
    pub created: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectImage {
    /// Folder of the unpacked image inside the project folder.
    pub dir: String,
    pub info: ImageInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummary {
    /// Project folder.
    pub dir: String,
    pub name: String,
    pub created: u64,
    /// Total size of the project folder in bytes.
    pub size: u64,
    pub images: Vec<ProjectImage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepackOptions {
    /// "ext4", "erofs", "f2fs", or empty/None to keep the original type.
    pub fs_type: Option<String>,
    /// Some(true) = sparse output, Some(false) = raw output, None = keep original.
    pub sparse: Option<bool>,
    /// EROFS compression algorithm: lz4, lz4hc, zstd, lzma, deflate.
    pub erofs_compress: Option<String>,
    /// EROFS compression level. 0 or None = tool default.
    pub erofs_level: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    /// "unpack", "pack" or "sparse".
    pub stage: String,
    /// What the tool is doing, for example "system.img extracting".
    pub label: String,
    /// Percent from 0 to 100. None means the tool gives no percent.
    pub percent: Option<f64>,
    pub done: Option<u64>,
    pub total: Option<u64>,
}

pub type ProgressFn<'a> = &'a (dyn Fn(Progress) + Send + Sync);

fn emit_progress(
    progress: Option<ProgressFn<'_>>,
    stage: &str,
    label: impl Into<String>,
    percent: Option<f64>,
    done: Option<u64>,
    total: Option<u64>,
) {
    if let Some(cb) = progress {
        cb(Progress {
            stage: stage.to_string(),
            label: label.into(),
            percent,
            done,
            total,
        });
    }
}

/// Parse one imgkit progress line, for example
/// `system.img extracting... 12.5% [1000/8034]`.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let line = line.trim();
    let marker = "...";
    let pos = line.find(marker)?;
    let label = line[..pos].trim();
    if label.is_empty() {
        return None;
    }
    let rest = line[pos + marker.len()..].trim();
    let pct_end = rest.find('%')?;
    let percent: f64 = rest[..pct_end].trim().parse().ok()?;
    if !percent.is_finite() {
        return None;
    }
    let percent = percent.clamp(0.0, 100.0);
    let mut done = None;
    let mut total = None;
    if let Some(open) = rest.find('[') {
        if let Some(close) = rest[open + 1..].find(']') {
            let inner = &rest[open + 1..open + 1 + close];
            let parts: Vec<&str> = inner.split('/').collect();
            if parts.len() == 2 {
                done = parts[0].trim().parse().ok();
                total = parts[1].trim().parse().ok();
            }
        }
    }
    let lower = label.to_ascii_lowercase();
    let stage = if lower.contains("extract") {
        "unpack"
    } else if lower.contains("pack") {
        "pack"
    } else {
        "work"
    };
    Some(Progress {
        stage: stage.to_string(),
        label: label.to_string(),
        percent: Some(percent),
        done,
        total,
    })
}

/// Read a child pipe to the end on a thread. Send each line on `lines` and
/// return the full raw text for the log.
fn spawn_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    lines: std::sync::mpsc::Sender<String>,
) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut raw: Vec<u8> = Vec::new();
        let mut line: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        let Some(mut pipe) = pipe else {
            return String::new();
        };
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    for &b in &buf[..n] {
                        if b == b'\r' || b == b'\n' {
                            if !line.is_empty() {
                                let text = String::from_utf8_lossy(&line);
                                let trimmed = text.trim();
                                if !trimmed.is_empty() {
                                    let _ = lines.send(trimmed.to_string());
                                }
                                line.clear();
                            }
                        } else {
                            line.push(b);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !line.is_empty() {
            let text = String::from_utf8_lossy(&line);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let _ = lines.send(trimmed.to_string());
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    })
}

#[derive(Clone)]
pub struct Kitchen {
    bin_dir: PathBuf,
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

impl Kitchen {
    pub fn new(bin_dir: impl Into<PathBuf>) -> Self {
        Self {
            bin_dir: bin_dir.into(),
        }
    }

    pub fn bin_dir(&self) -> &Path {
        &self.bin_dir
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.bin_dir.join(exe_name(name))
    }

    /// Run a bundled tool and capture its output. Returns (success, log).
    fn run(&self, bin: &str, args: &[String], cwd: &Path) -> Result<(bool, String), String> {
        self.run_with_progress(bin, args, cwd, None)
    }

    /// Run a bundled tool, read its output to the end and report progress
    /// lines while it runs. Returns (success, log).
    fn run_with_progress(
        &self,
        bin: &str,
        args: &[String],
        cwd: &Path,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<(bool, String), String> {
        let program = self.bin(bin);
        if !program.is_file() {
            return Err(format!(
                "Missing tool: {} (looked in {})",
                program.display(),
                self.bin_dir.display()
            ));
        }
        let mut cmd = Command::new(&program);
        cmd.args(args).current_dir(cwd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Cannot run {}: {e}", program.display()))?;

        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let stdout_handle = spawn_reader(child.stdout.take(), tx.clone());
        let stderr_handle = spawn_reader(child.stderr.take(), tx);
        for line in rx {
            if let Some(update) = parse_progress_line(&line) {
                if let Some(cb) = progress {
                    cb(update);
                }
            }
        }
        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        let status = child
            .wait()
            .map_err(|e| format!("Cannot wait for {}: {e}", program.display()))?;

        let shown_args: Vec<String> = args
            .iter()
            .map(|a| {
                if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect();
        let mut log = format!("$ {} {}\n", exe_name(bin), shown_args.join(" "));
        if !stdout.trim().is_empty() {
            log.push_str(stdout.trim_end());
            log.push('\n');
        }
        if !stderr.trim().is_empty() {
            log.push_str(stderr.trim_end());
            log.push('\n');
        }
        Ok((status.success(), log))
    }

    /// Unpack an image into a new project folder `<out_root>/<name>`.
    pub fn unpack(&self, image: &Path, out_root: &Path) -> Result<UnpackResult, String> {
        self.unpack_with_progress(image, out_root, None)
    }

    /// Unpack an image and report progress while imgkit runs.
    pub fn unpack_with_progress(
        &self,
        image: &Path,
        out_root: &Path,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<UnpackResult, String> {
        let image = fs::canonicalize(image)
            .map_err(|e| format!("Cannot open image {}: {e}", image.display()))?;
        if !image.is_file() {
            return Err(format!("Not a file: {}", image.display()));
        }
        let name = image
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or("Image file has no valid name")?
            .to_string();

        fs::create_dir_all(out_root)
            .map_err(|e| format!("Cannot create {}: {e}", out_root.display()))?;
        let out_root = fs::canonicalize(out_root)
            .map_err(|e| format!("Cannot open {}: {e}", out_root.display()))?;
        let project_dir = out_root.join(&name);
        if project_dir.exists() {
            return Err(format!(
                "A project named \"{name}\" already exists. Rename it, delete it, or add the image to that project."
            ));
        }
        fs::create_dir(&project_dir)
            .map_err(|e| format!("Cannot create {}: {e}", project_dir.display()))?;

        let result = match self.unpack_into_dir(&image, &name, &project_dir, progress) {
            Ok(result) => result,
            Err(err) => {
                let _ = fs::remove_dir_all(&project_dir);
                return Err(err);
            }
        };
        let meta = ProjectMeta {
            name,
            created: now_unix(),
        };
        if let Err(err) = write_project_meta(&project_dir, &meta) {
            let _ = fs::remove_dir_all(&project_dir);
            return Err(err);
        }
        Ok(result)
    }

    /// Unpack an image into `<project_dir>/<name>`.
    fn unpack_into_dir(
        &self,
        image: &Path,
        name: &str,
        project_dir: &Path,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<UnpackResult, String> {
        let final_dir = project_dir.join(name);
        if final_dir.exists() {
            return Err(format!("Image \"{name}\" is already in this project."));
        }
        let head = read_head(image, 4096)?;
        let mut log = String::new();

        let info = if is_boot_image(&head) {
            fs::create_dir_all(final_dir.join(PERMS_DIR))
                .map_err(|e| format!("Cannot create {}: {e}", final_dir.display()))?;
            emit_progress(progress, "unpack", "magiskboot unpack", None, None, None);
            let args = vec![
                "unpack".to_string(),
                "-h".to_string(),
                image.to_string_lossy().into_owned(),
            ];
            let (ok, out) = self.run("magiskboot", &args, &final_dir)?;
            log.push_str(&out);
            if !ok {
                let _ = fs::remove_dir_all(&final_dir);
                return Err("magiskboot unpack failed. See log.".to_string());
            }
            ImageInfo {
                name: name.to_string(),
                kind: "boot".to_string(),
                fs_type: "boot".to_string(),
                sparse: false,
                mount_point: String::new(),
                label: String::new(),
                source: image.to_string_lossy().into_owned(),
            }
        } else {
            let tmp = project_dir.join(format!(".{name}.unpack"));
            if tmp.exists() {
                let _ = fs::remove_dir_all(&tmp);
            }
            fs::create_dir_all(&tmp).map_err(|e| format!("Cannot create tmp dir: {e}"))?;
            enable_case_sensitive(&tmp);

            let args = vec![
                "unpack".to_string(),
                "-i".to_string(),
                image.to_string_lossy().into_owned(),
                "-o".to_string(),
                tmp.to_string_lossy().into_owned(),
                "--clean".to_string(),
                "-l".to_string(),
                "2".to_string(),
            ];
            emit_progress(
                progress,
                "unpack",
                format!("{name}.img extracting"),
                None,
                None,
                None,
            );
            let (ok, out) = self.run_with_progress("imgkit", &args, project_dir, progress)?;
            log.push_str(&out);
            if !ok {
                let _ = fs::remove_dir_all(&tmp);
                if out.contains("conflict by case only") {
                    return Err("Unpack failed: the image has files that differ only by letter case (for example hp70092a and hp70092A). Windows needs per-folder case sensitivity for this. Enable the Windows Subsystem for Linux feature, restart the PC, then unpack again. See log.".to_string());
                }
                return Err("imgkit unpack failed. The image type may be unsupported. See log.".to_string());
            }

            let sparse = is_sparse(&head) || out.contains("sparse filesystem type");
            let fs_type = parse_fs_type(&out).unwrap_or_else(|| "ext4".to_string());

            // imgkit writes `<tmp>/<name>/` and `<tmp>/config/<name>_*`.
            let extracted = if tmp.join(name).is_dir() {
                tmp.join(&name)
            } else {
                find_extracted_dir(&tmp).ok_or("imgkit did not extract any files")?
            };
            fs::rename(&extracted, &final_dir)
                .map_err(|e| format!("Cannot move unpacked files: {e}"))?;

            let perms = final_dir.join(PERMS_DIR);
            fs::create_dir_all(&perms).map_err(|e| format!("Cannot create .perms: {e}"))?;
            let config = tmp.join("config");

            let fs_config = find_config(&config, name, "_fs_config");
            match fs_config {
                Some(path) => {
                    fs::rename(&path, perms.join("fs_config"))
                        .map_err(|e| format!("Cannot move fs_config: {e}"))?;
                }
                None => {
                    fs::write(perms.join("fs_config"), default_fs_config(&final_dir, name))
                        .map_err(|e| format!("Cannot write fs_config: {e}"))?;
                }
            }
            let contexts = find_config(&config, name, "_file_contexts");
            match contexts {
                Some(path) => {
                    fs::rename(&path, perms.join("selinux_file_contexts"))
                        .map_err(|e| format!("Cannot move file_contexts: {e}"))?;
                }
                None => {
                    fs::write(perms.join("selinux_file_contexts"), "")
                        .map_err(|e| format!("Cannot write file_contexts: {e}"))?;
                }
            }

            let _ = fs::remove_dir_all(&tmp);
            ImageInfo {
                name: name.to_string(),
                kind: "fs".to_string(),
                fs_type,
                sparse,
                mount_point: format!("/{name}"),
                label: name.to_string(),
                source: image.to_string_lossy().into_owned(),
            }
        };

        write_info(&final_dir, &info)?;
        Ok(UnpackResult {
            info,
            dir: final_dir.to_string_lossy().into_owned(),
            project_dir: project_dir.to_string_lossy().into_owned(),
            log,
        })
    }

    /// Repack a project folder back into an image file.
    pub fn repack(
        &self,
        project_dir: &Path,
        output: &Path,
        options: &RepackOptions,
    ) -> Result<String, String> {
        self.repack_with_progress(project_dir, output, options, None)
    }

    /// Repack a project folder and report progress stages while it runs.
    pub fn repack_with_progress(
        &self,
        project_dir: &Path,
        output: &Path,
        options: &RepackOptions,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<String, String> {
        let project_dir = fs::canonicalize(project_dir)
            .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
        let info = read_info(&project_dir)?;
        if let Some(parent) = output.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
            }
        }
        let output_abs = if output.is_absolute() {
            output.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| format!("Cannot read current dir: {e}"))?
                .join(output)
        };

        if info.kind == "boot" {
            let source = PathBuf::from(&info.source);
            if !source.is_file() {
                return Err(format!(
                    "The original boot image is missing: {}. Repack needs it as the base image.",
                    source.display()
                ));
            }
            emit_progress(progress, "pack", "magiskboot repack", None, None, None);
            let args = vec![
                "repack".to_string(),
                source.to_string_lossy().into_owned(),
                output_abs.to_string_lossy().into_owned(),
            ];
            let (ok, log) = self.run("magiskboot", &args, &project_dir)?;
            if !ok || !output_abs.is_file() {
                return Err(format!("magiskboot repack failed. See log.\n{log}"));
            }
            return Ok(log);
        }

        let perms = project_dir.join(PERMS_DIR);
        let fs_config = perms.join("fs_config");
        let contexts = perms.join("selinux_file_contexts");
        if !fs_config.is_file() {
            return Err(format!("Missing {}", fs_config.display()));
        }
        if !contexts.is_file() {
            return Err(format!("Missing {}", contexts.display()));
        }

        let fs_type = options
            .fs_type
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "keep")
            .unwrap_or_else(|| info.fs_type.clone());
        if !matches!(fs_type.as_str(), "ext4" | "erofs" | "f2fs") {
            return Err(format!("Unsupported filesystem type: {fs_type}"));
        }
        let sparse = options.sparse.unwrap_or(info.sparse);

        let pack_out = if sparse {
            output_abs.with_file_name(format!(
                ".{}.raw.tmp",
                output_abs
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image")
            ))
        } else {
            output_abs.clone()
        };
        if pack_out.exists() {
            let _ = fs::remove_file(&pack_out);
        }

        let size = dir_size(&project_dir);
        let mut args: Vec<String> = vec![
            "pack".to_string(),
            "--type".to_string(),
            fs_type.clone(),
            "-s".to_string(),
            project_dir.to_string_lossy().into_owned(),
            "-o".to_string(),
            pack_out.to_string_lossy().into_owned(),
            "-m".to_string(),
            info.mount_point.clone(),
            "--fs-config".to_string(),
            fs_config.to_string_lossy().into_owned(),
            "--file-contexts".to_string(),
            contexts.to_string_lossy().into_owned(),
            "--label".to_string(),
            info.label.clone(),
            "--timestamp".to_string(),
            now_unix().to_string(),
            "-l".to_string(),
            "2".to_string(),
        ];
        match fs_type.as_str() {
            "ext4" => {
                args.push("-z".to_string());
                args.push(ext4_size(size).to_string());
            }
            "f2fs" => {
                args.push("-z".to_string());
                args.push(f2fs_size(size).to_string());
            }
            "erofs" => {
                let compress = options
                    .erofs_compress
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "lz4".to_string());
                let max_level = match compress.as_str() {
                    "lz4" => 0,
                    "lz4hc" => 12,
                    "zstd" => 22,
                    "lzma" | "deflate" => 9,
                    other => return Err(format!("Unsupported EROFS compression: {other}")),
                };
                args.push("--compress".to_string());
                args.push(compress.clone());
                let level = options.erofs_level.unwrap_or(0);
                if level > 0 {
                    if max_level == 0 {
                        return Err(format!(
                            "Compression level is not supported for {compress}"
                        ));
                    }
                    if level > max_level {
                        return Err(format!(
                            "Compression level for {compress} must be 1..{max_level}"
                        ));
                    }
                    args.push("--compress-level".to_string());
                    args.push(level.to_string());
                }
            }
            other => return Err(format!("Unsupported filesystem type: {other}")),
        }

        emit_progress(
            progress,
            "pack",
            format!("{fs_type} image packing"),
            None,
            None,
            None,
        );
        let (ok, mut log) = self.run_with_progress("imgkit", &args, &project_dir, progress)?;
        if !ok || !pack_out.is_file() {
            let _ = fs::remove_file(&pack_out);
            return Err(format!("imgkit pack failed. See log.\n{log}"));
        }

        if sparse {
            emit_progress(
                progress,
                "sparse",
                "Converting to sparse image",
                None,
                None,
                None,
            );
            let args = vec![
                pack_out.to_string_lossy().into_owned(),
                output_abs.to_string_lossy().into_owned(),
            ];
            let (ok, out) = self.run("img2simg", &args, &project_dir)?;
            log.push_str(&out);
            let _ = fs::remove_file(&pack_out);
            if !ok || !output_abs.is_file() {
                let _ = fs::remove_file(&output_abs);
                return Err(format!("img2simg failed. See log.\n{log}"));
            }
        }
        Ok(log)
    }

    /// Create an empty project folder `<out_root>/<name>`.
    pub fn create_project(&self, out_root: &Path, name: &str) -> Result<ProjectSummary, String> {
        let name = valid_project_name(name)?;
        fs::create_dir_all(out_root)
            .map_err(|e| format!("Cannot create {}: {e}", out_root.display()))?;
        let out_root = fs::canonicalize(out_root)
            .map_err(|e| format!("Cannot open {}: {e}", out_root.display()))?;
        let dir = out_root.join(&name);
        if dir.exists() {
            return Err(format!("A project named \"{name}\" already exists."));
        }
        fs::create_dir(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
        let meta = ProjectMeta {
            name,
            created: now_unix(),
        };
        if let Err(err) = write_project_meta(&dir, &meta) {
            let _ = fs::remove_dir_all(&dir);
            return Err(err);
        }
        Ok(project_summary(&dir, meta))
    }

    /// Rename a project folder and its display name.
    pub fn rename_project(&self, project_dir: &Path, new_name: &str) -> Result<(), String> {
        let new_name = valid_project_name(new_name)?;
        let project_dir = fs::canonicalize(project_dir)
            .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
        let mut meta = ensure_project(&project_dir)?;
        let parent = project_dir.parent().ok_or("Cannot rename a root folder")?;
        let target = parent.join(&new_name);
        if target != project_dir {
            if target.exists() {
                return Err(format!("A folder named \"{new_name}\" already exists."));
            }
            fs::rename(&project_dir, &target)
                .map_err(|e| format!("Cannot rename project folder: {e}"))?;
        }
        meta.name = new_name;
        write_project_meta(&target, &meta)
    }

    /// Unpack an image into an existing project folder.
    pub fn add_image(&self, project_dir: &Path, image: &Path) -> Result<UnpackResult, String> {
        self.add_image_with_progress(project_dir, image, None)
    }

    /// Unpack an image into an existing project and report progress.
    pub fn add_image_with_progress(
        &self,
        project_dir: &Path,
        image: &Path,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<UnpackResult, String> {
        let project_dir = fs::canonicalize(project_dir)
            .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
        ensure_project(&project_dir)?;
        let image = fs::canonicalize(image)
            .map_err(|e| format!("Cannot open image {}: {e}", image.display()))?;
        if !image.is_file() {
            return Err(format!("Not a file: {}", image.display()));
        }
        let name = image
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or("Image file has no valid name")?
            .to_string();
        if project_dir.join(&name).exists() {
            return Err(format!("Image \"{name}\" is already in this project."));
        }
        self.unpack_into_dir(&image, &name, &project_dir, progress)
    }

    /// Remove one image folder from a project.
    pub fn remove_image(&self, project_dir: &Path, image_dir: &Path) -> Result<(), String> {
        let project_dir = fs::canonicalize(project_dir)
            .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
        ensure_project(&project_dir)?;
        let image_dir = fs::canonicalize(image_dir)
            .map_err(|e| format!("Cannot open image folder {}: {e}", image_dir.display()))?;
        if image_dir.parent() != Some(project_dir.as_path()) {
            return Err("Image folder is not inside this project.".to_string());
        }
        read_info(&image_dir)?;
        fs::remove_dir_all(&image_dir)
            .map_err(|e| format!("Cannot remove {}: {e}", image_dir.display()))
    }
}

pub fn read_info(project_dir: &Path) -> Result<ImageInfo, String> {
    let path = project_dir.join(PERMS_DIR).join(INFO_FILE);
    let text = fs::read_to_string(&path).map_err(|e| {
        format!(
            "Not a Blackhole Kitchen project folder (cannot read {}): {e}",
            path.display()
        )
    })?;
    serde_json::from_str(&text).map_err(|e| format!("Bad image info file: {e}"))
}

fn write_info(project_dir: &Path, info: &ImageInfo) -> Result<(), String> {
    let path = project_dir.join(PERMS_DIR).join(INFO_FILE);
    let text = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

fn valid_project_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Project name cannot be empty.".to_string());
    }
    if name.starts_with('.') || name.eq_ignore_ascii_case("rebuilt") {
        return Err(format!(
            "Project name cannot start with a dot or be \"rebuilt\": {name}"
        ));
    }
    if name.contains(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Err(format!("Project name has invalid characters: {name}"));
    }
    Ok(name.to_string())
}

fn meta_path(dir: &Path) -> PathBuf {
    dir.join(PROJECT_FILE)
}

fn read_project_meta(dir: &Path) -> Result<ProjectMeta, String> {
    let path = meta_path(dir);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("Bad project file {}: {e}", path.display()))
}

fn write_project_meta(dir: &Path, meta: &ProjectMeta) -> Result<(), String> {
    let path = meta_path(dir);
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

/// Return project metadata. Old single-image projects are moved into the new layout.
fn ensure_project(dir: &Path) -> Result<ProjectMeta, String> {
    let dir = fs::canonicalize(dir)
        .map_err(|e| format!("Cannot open project folder {}: {e}", dir.display()))?;
    if !dir.is_dir() {
        return Err(format!("Not a project folder: {}", dir.display()));
    }
    if meta_path(&dir).is_file() {
        return read_project_meta(&dir);
    }
    if !dir.join(PERMS_DIR).join(INFO_FILE).is_file() {
        return Err(format!("Not a project folder: {}", dir.display()));
    }

    // Old layout: the unpacked image sits directly in the project folder.
    let info = read_info(&dir)?;
    let entries: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("Cannot read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()) != Some(PROJECT_FILE))
        .collect();
    let sub = dir.join(&info.name);
    if sub.exists() {
        return Err(format!(
            "Cannot move old project into the new layout: {} already exists",
            sub.display()
        ));
    }
    fs::create_dir(&sub).map_err(|e| format!("Cannot move old project: {e}"))?;
    for path in entries {
        let Some(file_name) = path.file_name() else {
            continue;
        };
        if let Err(err) = fs::rename(&path, sub.join(file_name)) {
            return Err(format!("Cannot move old project files: {err}"));
        }
    }
    let fallback = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&info.name)
        .to_string();
    let meta = ProjectMeta {
        name: fallback,
        created: now_unix(),
    };
    write_project_meta(&dir, &meta)?;
    Ok(meta)
}

fn project_summary(dir: &Path, meta: ProjectMeta) -> ProjectSummary {
    let mut images = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if let Ok(info) = read_info(&path) {
                images.push(ProjectImage {
                    dir: path.to_string_lossy().into_owned(),
                    info,
                });
            }
        }
    }
    images.sort_by(|a, b| a.info.name.cmp(&b.info.name));
    ProjectSummary {
        dir: dir.to_string_lossy().into_owned(),
        name: meta.name,
        created: meta.created,
        size: folder_bytes(dir),
        images,
    }
}

fn folder_bytes(dir: &Path) -> u64 {
    fn walk(dir: &Path, total: &mut u64) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                walk(&entry.path(), total);
            } else if meta.is_file() {
                *total += meta.len();
            }
        }
    }
    let mut total = 0;
    walk(dir, &mut total);
    total
}

/// Delete a project folder. Only folders with a project file or an image are removed.
pub fn delete_project(project_dir: &Path) -> Result<(), String> {
    let project_dir = fs::canonicalize(project_dir)
        .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
    if !project_dir.is_dir() {
        return Err(format!("Not a project folder: {}", project_dir.display()));
    }
    if !meta_path(&project_dir).is_file()
        && !project_dir.join(PERMS_DIR).join(INFO_FILE).is_file()
    {
        return Err(format!("Not a project folder: {}", project_dir.display()));
    }
    if project_dir.parent().is_none() {
        return Err("Refusing to delete a filesystem root".to_string());
    }
    fs::remove_dir_all(&project_dir)
        .map_err(|e| format!("Cannot delete {}: {e}", project_dir.display()))
}

/// List project folders inside a work folder.
pub fn list_projects(out_root: &Path) -> Vec<ProjectSummary> {
    let mut result = Vec::new();
    let Ok(entries) = fs::read_dir(out_root) else {
        return result;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "rebuilt" {
            continue;
        }
        let is_project = meta_path(&dir).is_file() || dir.join(PERMS_DIR).join(INFO_FILE).is_file();
        if !is_project {
            continue;
        }
        let Ok(meta) = ensure_project(&dir) else {
            continue;
        };
        result.push(project_summary(&dir, meta));
    }
    result
}

pub fn is_sparse(head: &[u8]) -> bool {
    head.len() >= 4 && head[..4] == SPARSE_MAGIC
}

fn is_boot_image(head: &[u8]) -> bool {
    head.starts_with(b"ANDROID!") || head.starts_with(b"VNDRBOOT")
}

fn read_head(path: &Path, len: usize) -> Result<Vec<u8>, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut buf = vec![0u8; len];
    let mut read = 0;
    while read < len {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
        }
    }
    buf.truncate(read);
    Ok(buf)
}

fn parse_fs_type(log: &str) -> Option<String> {
    let marker = "filesystem type: ";
    let start = log.find(marker)? + marker.len();
    let rest = &log[start..];
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if token.is_empty() {
        None
    } else {
        Some(token.to_ascii_lowercase())
    }
}

fn find_extracted_dir(tmp: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(tmp).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != "config") {
            return Some(path);
        }
    }
    None
}

fn find_config(config: &Path, name: &str, suffix: &str) -> Option<PathBuf> {
    let direct = config.join(format!("{name}{suffix}"));
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(config).ok()?;
    let mut fallback = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix))
        {
            fallback = Some(path);
        }
    }
    fallback
}

/// Minimal fs_config used when imgkit does not write one.
fn default_fs_config(dir: &Path, name: &str) -> String {
    let mut lines = vec![format!("/{name}/ 0 0 0755")];
    collect_default_perms(dir, name, &mut lines);
    lines.join("\n") + "\n"
}

fn collect_default_perms(dir: &Path, rel: &str, lines: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    items.sort();
    for path in items {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let rel_path = format!("{rel}/{name}");
        let mode = if meta.is_dir() {
            "0755"
        } else if meta.file_type().is_symlink() {
            "0777"
        } else if meta.permissions().readonly() {
            "0444"
        } else {
            "0644"
        };
        lines.push(format!("{rel_path} 0 0 {mode}"));
        if meta.is_dir() {
            collect_default_perms(&path, &rel_path, lines);
        }
    }
}

/// Rough size of the files in a project folder, skipping `.perms`.
fn dir_size(dir: &Path) -> u64 {
    fn walk(dir: &Path, total: &mut u64) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name_len = entry.file_name().len() as u64;
            let path = entry.path();
            if path == dir.join(PERMS_DIR) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            *total += name_len;
            if meta.is_dir() {
                walk(&path, total);
            } else if meta.is_file() {
                *total += meta.len();
            }
        }
    }
    let mut total = 0;
    walk(dir, &mut total);
    total += (total / 16384) * 256;
    if total > 100 * 1024 * 1024 {
        total += 16 * 1024 * 1024;
    }
    total
}

fn align_up(value: u64, align: u64) -> u64 {
    if value % align == 0 {
        value
    } else {
        value + (align - value % align)
    }
}

fn ext4_size(dir_size: u64) -> u64 {
    let with_slack = dir_size + dir_size / 16 + 4 * 1024 * 1024;
    align_up(with_slack, 4096).max(16 * 1024 * 1024)
}

fn f2fs_size(dir_size: u64) -> u64 {
    let size = ((64 + 16) * 1024 * 1024 + dir_size) as f64 * 1.15;
    align_up(size as u64, 4096)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Let a folder on Windows hold files that differ only by letter case.
/// Does nothing on other systems.
#[cfg(windows)]
fn enable_case_sensitive(dir: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(dir)
        .arg("enable")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status();
}

#[cfg(not(windows))]
fn enable_case_sensitive(_dir: &Path) {}

/// Find the folder that holds the bundled tool binaries.
pub fn resolve_bin_dir(resource_dir: Option<&Path>) -> PathBuf {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let tool = exe_name("imgkit");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var("BLACKHOLE_BIN_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Some(res) = resource_dir {
        candidates.push(res.join("binaries").join(&platform));
        candidates.push(res.join("binaries"));
        // Tauri bundle keeps the relative "../binaries" prefix as "_up_".
        candidates.push(res.join("_up_").join("binaries").join(&platform));
        candidates.push(res.join("_up_").join("binaries"));
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(|p| p.to_path_buf());
        while let Some(d) = dir {
            candidates.push(d.join("binaries").join(&platform));
            candidates.push(d.join("binaries"));
            dir = d.parent().map(|p| p.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir = Some(cwd);
        while let Some(d) = dir {
            candidates.push(d.join("binaries").join(&platform));
            candidates.push(d.join("binaries"));
            dir = d.parent().map(|p| p.to_path_buf());
        }
    }
    for candidate in &candidates {
        if candidate.join(&tool).is_file() {
            return candidate.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("binaries").join(platform))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_kitchen() -> Kitchen {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        Kitchen::new(resolve_bin_dir(Some(&root)))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "blackhole-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ext4_roundtrip_with_perms() {
        let kitchen = test_kitchen();
        let tmp = temp_dir("ext4");
        let src = tmp.join("system");
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::write(src.join("bin").join("tool"), b"binary data").unwrap();
        fs::write(src.join("build.prop"), b"ro.test=1\n").unwrap();
        fs::write(
            tmp.join("fs_config"),
            "/ 0 0 0755\n/system 0 0 0755\n/system/bin 0 2000 0755\n/system/bin/tool 0 2000 0755\n/system/build.prop 0 0 0644\n",
        )
        .unwrap();
        fs::write(
            tmp.join("file_contexts"),
            "/ u:object_r:system_file:s0\n/system(/.*)? u:object_r:system_file:s0\n",
        )
        .unwrap();

        let img = tmp.join("system.img");
        let args = vec![
            "pack".to_string(),
            "--type".to_string(),
            "ext4".to_string(),
            "-s".to_string(),
            src.to_string_lossy().into_owned(),
            "-o".to_string(),
            img.to_string_lossy().into_owned(),
            "-z".to_string(),
            (32 * 1024 * 1024u64).to_string(),
            "-m".to_string(),
            "/system".to_string(),
            "--fs-config".to_string(),
            tmp.join("fs_config").to_string_lossy().into_owned(),
            "--file-contexts".to_string(),
            tmp.join("file_contexts").to_string_lossy().into_owned(),
        ];
        let (ok, log) = kitchen.run("imgkit", &args, &tmp).unwrap();
        assert!(ok, "pack failed: {log}");

        let out_root = tmp.join("work");
        let unpacked = kitchen.unpack(&img, &out_root).unwrap();
        assert_eq!(unpacked.info.fs_type, "ext4");
        let perms = PathBuf::from(&unpacked.dir).join(".perms");
        assert!(perms.join("fs_config").is_file());
        assert!(perms.join("selinux_file_contexts").is_file());
        assert!(PathBuf::from(&unpacked.dir).join("bin/tool").is_file());

        let out_img = tmp.join("out").join("system.img");
        kitchen
            .repack(Path::new(&unpacked.dir), &out_img, &RepackOptions::default())
            .unwrap();
        assert!(out_img.is_file());

        // Convert the same project to EROFS with zstd compression.
        let out_erofs = tmp.join("out").join("system_erofs.img");
        kitchen
            .repack(
                Path::new(&unpacked.dir),
                &out_erofs,
                &RepackOptions {
                    fs_type: Some("erofs".to_string()),
                    sparse: Some(false),
                    erofs_compress: Some("zstd".to_string()),
                    erofs_level: Some(5),
                },
            )
            .unwrap();
        // EROFS magic is 0xE2E1F5E0 (little endian) at offset 1024.
        let erofs_head = read_head(&out_erofs, 1028).unwrap();
        assert_eq!(&erofs_head[1024..1028], &[0xe2, 0xe1, 0xf5, 0xe0]);

        // Convert to sparse EROFS as well.
        let out_sparse = tmp.join("out").join("system_sparse.img");
        kitchen
            .repack(
                Path::new(&unpacked.dir),
                &out_sparse,
                &RepackOptions {
                    fs_type: Some("erofs".to_string()),
                    sparse: Some(true),
                    erofs_compress: Some("lz4hc".to_string()),
                    erofs_level: Some(9),
                },
            )
            .unwrap();
        assert!(is_sparse(&read_head(&out_sparse, 4).unwrap()));
        let projects = list_projects(&out_root);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "system");
        assert_eq!(projects[0].images.len(), 1);
        assert_eq!(projects[0].images[0].info.name, "system");

        // Create a project, add the image, rename it, remove the image, delete the project.
        let rom = kitchen.create_project(&out_root, "My ROM").unwrap();
        assert_eq!(rom.name, "My ROM");
        assert!(rom.images.is_empty());
        assert!(kitchen.create_project(&out_root, "My ROM").is_err());
        assert!(kitchen.create_project(&out_root, "../bad").is_err());
        let added = kitchen.add_image(Path::new(&rom.dir), &img).unwrap();
        assert_eq!(added.project_dir, rom.dir);
        assert!(kitchen.add_image(Path::new(&rom.dir), &img).is_err());
        kitchen
            .rename_project(Path::new(&rom.dir), "Renamed ROM")
            .unwrap();
        let renamed_dir = out_root.join("Renamed ROM");
        assert!(renamed_dir.is_dir());
        assert!(!Path::new(&rom.dir).exists());
        let listed = list_projects(&out_root);
        let renamed = listed.iter().find(|p| p.name == "Renamed ROM").unwrap();
        assert_eq!(renamed.images.len(), 1);
        kitchen
            .remove_image(&renamed_dir, &renamed_dir.join("system"))
            .unwrap();
        let listed = list_projects(&out_root);
        let renamed = listed.iter().find(|p| p.name == "Renamed ROM").unwrap();
        assert!(renamed.images.is_empty());
        delete_project(&renamed_dir).unwrap();
        assert!(!renamed_dir.exists());

        // Delete the first project from inside the tool.
        let first_project = out_root.join("system");
        delete_project(&first_project).unwrap();
        assert!(!first_project.exists());
        assert!(list_projects(&out_root).is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sparse_flag_is_detected() {
        assert!(is_sparse(&SPARSE_MAGIC));
        assert!(!is_sparse(b"ANDROID!"));
    }

    #[test]
    fn parses_imgkit_progress_lines() {
        let line = "\rsystem.img extracting... 12.5% [1000/8034]";
        let p = parse_progress_line(line).unwrap();
        assert_eq!(p.stage, "unpack");
        assert_eq!(p.label, "system.img extracting");
        assert_eq!(p.percent, Some(12.5));
        assert_eq!(p.done, Some(1000));
        assert_eq!(p.total, Some(8034));

        let p = parse_progress_line("system.img packing... 50% [5/10]").unwrap();
        assert_eq!(p.stage, "pack");
        assert_eq!(p.percent, Some(50.0));

        assert!(parse_progress_line("[INFO] detected filesystem type: ext4").is_none());
        assert!(parse_progress_line("... 10%").is_none());
    }
}
