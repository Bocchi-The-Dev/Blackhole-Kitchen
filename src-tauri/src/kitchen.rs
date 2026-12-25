use regex::{Regex, RegexSet};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SPARSE_MAGIC: [u8; 4] = [0x3a, 0xff, 0x26, 0xed];
const PERMS_DIR: &str = ".perms";
const INFO_FILE: &str = "image.json";
const PROJECT_FILE: &str = "project.json";
const S_IFMT: u32 = 0o170000;
const S_IFIFO: u32 = 0o010000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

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
    /// Enable F2FS compression.
    pub f2fs_compress: Option<bool>,
    /// F2FS compression algorithm: lz4 or lzo.
    pub f2fs_compress_alg: Option<String>,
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

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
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
            if let Some((d, t)) = inner.split_once('/') {
                if !t.contains('/') {
                    done = d.trim().parse().ok();
                    total = t.trim().parse().ok();
                }
            }
        }
    }
    let stage = if contains_ascii_ignore_case(label, "extract") {
        "unpack"
    } else if contains_ascii_ignore_case(label, "pack") {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineFilter {
    None,
    DebugfsStdout,
    DebugfsStderr,
}

fn keep_filtered_line(line: &[u8], filter: LineFilter) -> bool {
    match filter {
        LineFilter::None => true,
        LineFilter::DebugfsStdout => !line.starts_with(b"debugfs: "),
        LineFilter::DebugfsStderr => !(line.starts_with(b"debugfs ") && line.contains(&b'(')),
    }
}

fn maybe_send_progress_line(line: &[u8], lines: &Option<std::sync::mpsc::Sender<String>>) {
    let Some(tx) = lines else {
        return;
    };
    if !line.contains(&b'%') {
        return;
    }
    let text = String::from_utf8_lossy(line);
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        let _ = tx.send(trimmed.to_string());
    }
}

/// Read a child pipe to the end on a thread. Send candidate progress lines on
/// `lines` (when present) and return the full filtered text for the log.
fn spawn_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    lines: Option<std::sync::mpsc::Sender<String>>,
    filter: LineFilter,
) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return String::new();
        };
        let mut raw: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        let need_lines = lines.is_some() || filter != LineFilter::None;
        if !need_lines {
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            return String::from_utf8_lossy(&raw).into_owned();
        }
        let mut line: Vec<u8> = Vec::new();
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    if filter == LineFilter::None {
                        raw.extend_from_slice(chunk);
                    }
                    let mut rest = chunk;
                    while !rest.is_empty() {
                        if let Some(pos) = rest.iter().position(|&b| b == b'\r' || b == b'\n') {
                            line.extend_from_slice(&rest[..pos]);
                            if !line.is_empty() {
                                if filter != LineFilter::None && keep_filtered_line(&line, filter) {
                                    raw.extend_from_slice(&line);
                                    raw.push(b'\n');
                                }
                                maybe_send_progress_line(&line, &lines);
                                line.clear();
                            }
                            rest = &rest[pos + 1..];
                        } else {
                            line.extend_from_slice(rest);
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !line.is_empty() {
            if filter != LineFilter::None && keep_filtered_line(&line, filter) {
                raw.extend_from_slice(&line);
                raw.push(b'\n');
            }
            maybe_send_progress_line(&line, &lines);
        }
        String::from_utf8_lossy(&raw).into_owned()
    })
}

#[derive(Debug, Clone, Default)]
struct FsConfigEntry {
    uid: u32,
    gid: u32,
    mode: u32,
    capabilities: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct FsConfig {
    entries: HashMap<String, FsConfigEntry>,
}

fn normalize_rel_path_str(path: &str) -> &str {
    path.trim().trim_matches('/')
}

impl FsConfig {
    fn parse(text: &str) -> Result<Self, String> {
        let mut entries = HashMap::with_capacity(text.len() / 32);
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(path), Some(uid_s), Some(gid_s), Some(mode_s)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(format!("Bad fs_config line {}: {}", index + 1, raw));
            };
            let uid = uid_s
                .parse::<u32>()
                .map_err(|_| format!("Bad uid on fs_config line {}: {}", index + 1, raw))?;
            let gid = gid_s
                .parse::<u32>()
                .map_err(|_| format!("Bad gid on fs_config line {}: {}", index + 1, raw))?;
            let mode_text = mode_s.trim_start_matches("0o");
            let mode = u32::from_str_radix(mode_text, 8)
                .map_err(|_| format!("Bad mode on fs_config line {}: {}", index + 1, raw))?;
            let capabilities = parts.next().map(|first| {
                let mut cap = String::from(first);
                for rest in parts {
                    cap.push(' ');
                    cap.push_str(rest);
                }
                cap
            });
            entries.insert(
                normalize_rel_path_str(path).to_string(),
                FsConfigEntry {
                    uid,
                    gid,
                    mode: mode & 0o7777,
                    capabilities,
                },
            );
        }
        Ok(Self { entries })
    }

    fn lookup_with_buf<'a>(
        &'a self,
        rel: &str,
        mount: &str,
        name: &str,
        buf: &mut String,
    ) -> Option<&'a FsConfigEntry> {
        let rel_norm = normalize_rel_path_str(rel);
        if rel_norm.is_empty() {
            if !mount.is_empty() {
                if let Some(entry) = self.entries.get(mount) {
                    return Some(entry);
                }
            }
            if !name.is_empty() && name != mount {
                if let Some(entry) = self.entries.get(name) {
                    return Some(entry);
                }
            }
            return self.entries.get("");
        }
        if !mount.is_empty() {
            buf.clear();
            buf.push_str(mount);
            buf.push('/');
            buf.push_str(rel_norm);
            if let Some(entry) = self.entries.get(buf.as_str()) {
                return Some(entry);
            }
        }
        if !name.is_empty() && name != mount {
            buf.clear();
            buf.push_str(name);
            buf.push('/');
            buf.push_str(rel_norm);
            if let Some(entry) = self.entries.get(buf.as_str()) {
                return Some(entry);
            }
        }
        self.entries.get(rel_norm)
    }

    #[cfg(test)]
    fn lookup(&self, rel: &str, info: &ImageInfo) -> Option<&FsConfigEntry> {
        let mount = normalize_rel_path_str(&info.mount_point);
        let name = normalize_rel_path_str(&info.name);
        let mut buf = String::new();
        self.lookup_with_buf(rel, mount, name, &mut buf)
    }
}

fn regex_literal(pattern: &str) -> Option<Cow<'_, str>> {
    if !pattern
        .bytes()
        .any(|b| matches!(b, b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'|' | b'^' | b'$'))
    {
        return Some(Cow::Borrowed(pattern));
    }
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(escaped) if !"dDsSwWbBAzZ".contains(escaped) => out.push(escaped),
                _ => return None,
            }
        } else if ".*+?()[]{}|^$".contains(c) {
            return None;
        } else {
            out.push(c);
        }
    }
    Some(Cow::Owned(out))
}

fn regex_prefix_len(pattern: &str) -> usize {
    let mut count = 0usize;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(escaped) if !"dDsSwWbBAzZ".contains(escaped) => count += 1,
                _ => break,
            }
        } else if ".*+?()[]{}|^$".contains(c) {
            break;
        } else {
            count += 1;
        }
    }
    count
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
    Symlink,
    Other,
}

fn entry_kind(entry: &ProjectEntry) -> EntryKind {
    if entry.is_dir {
        EntryKind::Dir
    } else if entry.is_symlink {
        EntryKind::Symlink
    } else if entry.file_type_mode == S_IFREG {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextFilter {
    Any,
    File,
    Dir,
    Symlink,
    Other,
}

fn context_filter_matches(filter: ContextFilter, kind: Option<EntryKind>) -> bool {
    let Some(kind) = kind else {
        return true;
    };
    match filter {
        ContextFilter::Any => true,
        ContextFilter::File => kind == EntryKind::File,
        ContextFilter::Dir => kind == EntryKind::Dir,
        ContextFilter::Symlink => kind == EntryKind::Symlink,
        ContextFilter::Other => kind == EntryKind::Other,
    }
}

fn parse_context_filter(parts: &[&str]) -> ContextFilter {
    if parts.len() != 3 {
        return ContextFilter::Any;
    }
    match parts[1] {
        "--" | "-f" => ContextFilter::File,
        "-d" => ContextFilter::Dir,
        "-l" => ContextFilter::Symlink,
        "-p" | "-s" | "-b" | "-c" => ContextFilter::Other,
        _ => ContextFilter::Any,
    }
}

#[derive(Debug, Clone)]
struct ContextMatch {
    context: String,
    filter: ContextFilter,
}

#[derive(Debug, Clone)]
struct ContextRule {
    context: String,
    filter: ContextFilter,
    score: usize,
}

#[derive(Debug, Clone, Default)]
struct FileContexts {
    exact: HashMap<String, Vec<ContextMatch>>,
    rules: Vec<ContextRule>,
    rule_set: Option<RegexSet>,
    fallback: Vec<Regex>,
    clean_text: String,
}

impl FileContexts {
    fn parse(text: &str) -> Self {
        let mut exact: HashMap<String, Vec<ContextMatch>> = HashMap::new();
        let mut rules: Vec<ContextRule> = Vec::new();
        let mut wrapped_patterns: Vec<String> = Vec::new();
        let mut clean_text = String::with_capacity(text.len());
        let mut parts: Vec<&str> = Vec::with_capacity(4);
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            parts.clear();
            parts.extend(line.split_whitespace());
            if parts.len() < 2 {
                continue;
            }
            let pattern = parts[0];
            let context = parts[parts.len() - 1];
            if context == "<<none>>" || !context.contains(':') {
                continue;
            }
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    clean_text.push(' ');
                }
                clean_text.push_str(part);
            }
            clean_text.push('\n');
            let filter = parse_context_filter(&parts);
            if let Some(literal) = regex_literal(pattern) {
                exact.entry(literal.into_owned()).or_default().push(ContextMatch {
                    context: context.to_string(),
                    filter,
                });
            } else {
                wrapped_patterns.push(format!("^(?:{pattern})$"));
                rules.push(ContextRule {
                    context: context.to_string(),
                    filter,
                    score: regex_prefix_len(pattern),
                });
            }
        }
        let mut rule_set = None;
        let mut fallback = Vec::new();
        if !wrapped_patterns.is_empty() {
            match RegexSet::new(&wrapped_patterns) {
                Ok(set) => rule_set = Some(set),
                Err(_) => {
                    let mut valid_patterns = Vec::with_capacity(wrapped_patterns.len());
                    let mut valid_rules = Vec::with_capacity(rules.len());
                    let mut valid_regexes = Vec::with_capacity(rules.len());
                    for (pat, rule) in wrapped_patterns.into_iter().zip(rules.into_iter()) {
                        if let Ok(re) = Regex::new(&pat) {
                            valid_patterns.push(pat);
                            valid_rules.push(rule);
                            valid_regexes.push(re);
                        }
                    }
                    rules = valid_rules;
                    if !valid_patterns.is_empty() {
                        if let Ok(set) = RegexSet::new(&valid_patterns) {
                            rule_set = Some(set);
                        } else {
                            fallback = valid_regexes;
                        }
                    }
                }
            }
        }
        Self {
            exact,
            rules,
            rule_set,
            fallback,
            clean_text,
        }
    }

    #[cfg(test)]
    fn lookup(&self, target: &str) -> Option<&str> {
        self.lookup_kind(target, None)
    }

    fn lookup_kind(&self, target: &str, kind: Option<EntryKind>) -> Option<&str> {
        if let Some(matches) = self.exact.get(target) {
            for item in matches.iter().rev() {
                if context_filter_matches(item.filter, kind) {
                    return Some(item.context.as_str());
                }
            }
        }
        let mut best: Option<(usize, &str)> = None;
        if let Some(set) = &self.rule_set {
            for idx in set.matches(target) {
                let rule = &self.rules[idx];
                if context_filter_matches(rule.filter, kind)
                    && best.map_or(true, |(score, _)| rule.score >= score)
                {
                    best = Some((rule.score, rule.context.as_str()));
                }
            }
        } else if !self.fallback.is_empty() {
            for (rule, re) in self.rules.iter().zip(&self.fallback) {
                if context_filter_matches(rule.filter, kind)
                    && re.is_match(target)
                    && best.map_or(true, |(score, _)| rule.score >= score)
                {
                    best = Some((rule.score, rule.context.as_str()));
                }
            }
        }
        best.map(|(_, context)| context)
    }
}

fn normalize_mount_point(mount_point: &str) -> String {
    let mount_raw = mount_point.trim().trim_end_matches('/');
    if mount_raw.is_empty() || mount_raw == "/" {
        String::new()
    } else if mount_raw.starts_with('/') {
        mount_raw.to_string()
    } else {
        format!("/{mount_raw}")
    }
}

fn write_target_path(buf: &mut String, rel: &str, mount_norm: &str) {
    buf.clear();
    let rel = rel.trim_matches('/');
    if mount_norm.is_empty() {
        buf.push('/');
        if !rel.is_empty() {
            buf.push_str(rel);
        }
    } else {
        buf.push_str(mount_norm);
        if !rel.is_empty() {
            buf.push('/');
            buf.push_str(rel);
        }
    }
}

fn target_path(rel: &str, mount_point: &str) -> String {
    let mount_norm = normalize_mount_point(mount_point);
    let mut out = String::with_capacity(mount_norm.len() + 1 + rel.len());
    write_target_path(&mut out, rel, &mount_norm);
    out
}

#[derive(Debug, Clone)]
struct ProjectEntry {
    rel: String,
    src: PathBuf,
    is_dir: bool,
    is_symlink: bool,
    file_type_mode: u32,
    perm_mode: u32,
    size: u64,
    nlink: u64,
    dev: u64,
    ino: u64,
    link_target: Option<String>,
}

struct CleanupDirs {
    dirs: Vec<PathBuf>,
    active: bool,
}

impl Drop for CleanupDirs {
    fn drop(&mut self) {
        if self.active {
            for dir in &self.dirs {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
}

#[cfg(unix)]
fn entry_from_meta(rel: &str, path: &Path, meta: &fs::Metadata) -> Result<ProjectEntry, String> {
    use std::os::unix::fs::MetadataExt;
    let file_type_mode = meta.mode() & S_IFMT;
    let is_dir = file_type_mode == S_IFDIR;
    let is_symlink = file_type_mode == S_IFLNK;
    let link_target = if is_symlink {
        Some(
            fs::read_link(path)
                .map_err(|e| format!("Cannot read symlink {}: {e}", path.display()))?
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };
    Ok(ProjectEntry {
        rel: rel.to_string(),
        src: path.to_path_buf(),
        is_dir,
        is_symlink,
        file_type_mode,
        perm_mode: meta.mode() & 0o7777,
        size: if file_type_mode == S_IFREG {
            meta.len()
        } else {
            0
        },
        nlink: meta.nlink(),
        dev: meta.dev(),
        ino: meta.ino(),
        link_target,
    })
}

#[cfg(not(unix))]
fn entry_from_meta(rel: &str, path: &Path, meta: &fs::Metadata) -> Result<ProjectEntry, String> {
    let ft = meta.file_type();
    let (file_type_mode, is_dir, is_symlink) = if ft.is_dir() {
        (S_IFDIR, true, false)
    } else if ft.is_symlink() {
        (S_IFLNK, false, true)
    } else if ft.is_file() {
        (S_IFREG, false, false)
    } else {
        return Err(format!("Unsupported file type: {}", path.display()));
    };
    let perm_mode = if is_dir {
        0o755
    } else if is_symlink {
        0o777
    } else if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    };
    let link_target = if is_symlink {
        Some(
            fs::read_link(path)
                .map_err(|e| format!("Cannot read symlink {}: {e}", path.display()))?
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };
    Ok(ProjectEntry {
        rel: rel.to_string(),
        src: path.to_path_buf(),
        is_dir,
        is_symlink,
        file_type_mode,
        perm_mode,
        size: if file_type_mode == S_IFREG {
            meta.len()
        } else {
            0
        },
        nlink: 1,
        dev: 0,
        ino: 0,
        link_target,
    })
}

fn collect_entries(project_dir: &Path) -> Result<Vec<ProjectEntry>, String> {
    let meta = fs::symlink_metadata(project_dir)
        .map_err(|e| format!("Cannot read {}: {e}", project_dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("Not a folder: {}", project_dir.display()));
    }
    let mut out = Vec::with_capacity(1024);
    out.push(entry_from_meta("", project_dir, &meta)?);
    collect_entries_walk(project_dir, "", &mut out)?;
    Ok(out)
}

fn collect_entries_walk(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<ProjectEntry>,
) -> Result<(), String> {
    let read_dir = fs::read_dir(dir).map_err(|e| format!("Cannot read {}: {e}", dir.display()))?;
    let mut children: Vec<(OsString, fs::DirEntry)> = Vec::new();
    for item in read_dir {
        let entry = item.map_err(|e| format!("Cannot read {}: {e}", dir.display()))?;
        children.push((entry.file_name(), entry));
    }
    children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (name, child) in children {
        let Some(name_str) = name.to_str() else {
            return Err(format!(
                "Unsupported non-UTF-8 file name in {}",
                dir.display()
            ));
        };
        if prefix.is_empty() && (name_str == PERMS_DIR || name_str.starts_with(".repack-")) {
            continue;
        }
        let rel = if prefix.is_empty() {
            name_str.to_string()
        } else {
            let mut s = String::with_capacity(prefix.len() + 1 + name_str.len());
            s.push_str(prefix);
            s.push('/');
            s.push_str(name_str);
            s
        };
        let path = child.path();
        // DirEntry::metadata does not traverse symlinks on Unix or Windows.
        let meta = child
            .metadata()
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let entry = entry_from_meta(&rel, &path, &meta)?;
        let is_dir = entry.is_dir;
        out.push(entry);
        if is_dir {
            collect_entries_walk(&path, &rel, out)?;
        }
    }
    Ok(())
}

fn create_staging_tree(entries: &[ProjectEntry], stage: &Path) -> Result<(), String> {
    if let Err(err) = fs::create_dir(stage) {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            fs::remove_dir_all(stage)
                .map_err(|e| format!("Cannot remove {}: {e}", stage.display()))?;
            fs::create_dir(stage)
                .map_err(|e| format!("Cannot create {}: {e}", stage.display()))?;
        } else {
            fs::create_dir_all(stage)
                .map_err(|e| format!("Cannot create {}: {e}", stage.display()))?;
        }
    }
    let mut dst = PathBuf::with_capacity(stage.as_os_str().len() + 128);
    // `entries` is depth-first, so every parent directory is created before its children.
    for entry in entries.iter().skip(1) {
        dst.clear();
        dst.push(stage);
        dst.push(&entry.rel);
        if entry.is_dir {
            if let Err(err) = fs::create_dir(&dst) {
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    fs::create_dir_all(&dst)
                        .map_err(|e| format!("Cannot create {}: {e}", dst.display()))?;
                }
            }
        } else if entry.is_symlink {
            let target = entry
                .link_target
                .as_deref()
                .ok_or_else(|| format!("Missing symlink target for {}", entry.src.display()))?;
            #[cfg(unix)]
            {
                if let Err(err) = std::os::unix::fs::symlink(target, &dst) {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        if let Some(parent) = dst.parent() {
                            fs::create_dir_all(parent)
                                .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
                        }
                        std::os::unix::fs::symlink(target, &dst)
                            .map_err(|e| format!("Cannot create symlink {}: {e}", dst.display()))?;
                    } else {
                        return Err(format!("Cannot create symlink {}: {err}", dst.display()));
                    }
                }
            }
            #[cfg(windows)]
            {
                let create_link = || {
                    if entry.src.is_dir() {
                        std::os::windows::fs::symlink_dir(target, &dst)
                    } else {
                        std::os::windows::fs::symlink_file(target, &dst)
                    }
                };
                if let Err(err) = create_link() {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        if let Some(parent) = dst.parent() {
                            fs::create_dir_all(parent)
                                .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
                        }
                        create_link()
                            .map_err(|e| format!("Cannot create symlink {}: {e}", dst.display()))?;
                    } else {
                        return Err(format!("Cannot create symlink {}: {err}", dst.display()));
                    }
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = target;
                return Err("Symlinks are not supported on this platform".to_string());
            }
        } else if entry.file_type_mode == S_IFREG {
            match fs::hard_link(&entry.src, &dst) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
                    }
                    if fs::hard_link(&entry.src, &dst).is_err() {
                        fs::copy(&entry.src, &dst)
                            .map_err(|e| format!("Cannot copy {}: {e}", entry.src.display()))?;
                    }
                }
                Err(_) => {
                    fs::copy(&entry.src, &dst)
                        .map_err(|e| format!("Cannot copy {}: {e}", entry.src.display()))?;
                }
            }
        } else if entry.file_type_mode == S_IFIFO {
            #[cfg(unix)]
            {
                let status = Command::new("mkfifo")
                    .arg(&dst)
                    .status()
                    .map_err(|e| format!("Cannot run mkfifo: {e}"))?;
                if !status.success() {
                    return Err(format!("Cannot create FIFO {}", dst.display()));
                }
            }
            #[cfg(not(unix))]
            {
                return Err(format!("Unsupported special file: {}", entry.src.display()));
            }
        } else {
            return Err(format!("Unsupported special file: {}", entry.src.display()));
        }
    }
    Ok(())
}

fn debugfs_path(path: &str) -> Result<String, String> {
    if path.chars().any(|c| c.is_control()) {
        return Err(format!(
            "Path contains control characters and cannot be used with debugfs: {path:?}"
        ));
    }
    let mut out = String::from("\"");
    for c in path.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    Ok(out)
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

fn temp_sibling(project_dir: &Path, tag: &str) -> PathBuf {
    project_dir.join(format!(".repack-{tag}-{}", unique_suffix()))
}

fn temp_output_sibling(output: &Path, tag: &str) -> PathBuf {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("image");
    parent.join(format!(".{name}.{tag}-{}.tmp", unique_suffix()))
}

fn replace_output(src: &Path, dst: &Path) -> Result<(), String> {
    if cfg!(windows) && dst.exists() {
        let _ = fs::remove_file(dst);
    }
    if let Err(err) = fs::rename(src, dst) {
        let _ = fs::remove_file(src);
        return Err(format!(
            "Cannot move {} to {}: {err}",
            src.display(),
            dst.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
fn filter_debugfs_stdout(text: &str) -> String {
    text.lines()
        .filter(|line| !line.starts_with("debugfs: "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
fn filter_debugfs_stderr(text: &str) -> String {
    text.lines()
        .filter(|line| !(line.starts_with("debugfs ") && line.contains('(')))
        .collect::<Vec<_>>()
        .join("\n")
}

fn sload_loaded_fs_config(log: &str) -> bool {
    log.lines().skip(1).any(|line| {
        line.trim()
            .to_ascii_lowercase()
            .contains("fs_config entries")
    })
}

fn tool_reported_error(log: &str) -> bool {
    log.lines().skip(1).any(|line| {
        let text = line.trim();
        let lower = text.to_ascii_lowercase();
        text.starts_with("Error:")
            || text.starts_with("Failed to")
            || text.starts_with("Can't ")
            || text.starts_with("Magic Mismatch")
            || lower.contains(": error:")
            || lower.contains(" error:")
            || lower.contains("failed to load fs_config")
            || lower.contains("failed to set selinux")
            || lower.contains("failed to ")
            || lower.contains("selected compression algorithm is not supported")
            || lower.contains("unknown compression algorithm")
            || lower.contains("not support selinux opts")
    })
}

fn parse_version_pair(text: &str) -> Option<(u32, u32)> {
    for token in text.split_whitespace() {
        let token = token.trim_start_matches(|c: char| !c.is_ascii_digit());
        let Some((major, rest)) = token.split_once('.') else {
            continue;
        };
        let minor = rest
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or("");
        if let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) {
            return Some((major, minor));
        }
    }
    None
}

fn command_output(program: &Path, args: &[&str]) -> String {
    match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(_) => String::new(),
    }
}

type NoInput = fn(&mut dyn Write) -> Result<(), String>;
const NO_INPUT: Option<NoInput> = None;

#[derive(Debug, Clone, Copy)]
struct Ext4InodeInfo {
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
}

fn parse_ls_p_line(line: &str) -> Option<(&str, Ext4InodeInfo)> {
    let inner = line.strip_prefix('/')?.strip_suffix('/')?;
    let mut parts = inner.splitn(5, '/');
    let ino: u64 = parts.next()?.parse().ok()?;
    let mode: u32 = u32::from_str_radix(parts.next()?, 8).ok()?;
    let uid: u32 = parts.next()?.parse().ok()?;
    let gid: u32 = parts.next()?.parse().ok()?;
    let rest = parts.next()?;
    let (name, _size) = rest.rsplit_once('/')?;
    Some((
        name,
        Ext4InodeInfo {
            ino,
            mode,
            uid,
            gid,
        },
    ))
}

fn collect_ext4_inodes(
    debugfs: &Path,
    image: &Path,
    entries: &[ProjectEntry],
    ls_script_path: &Path,
    cwd: &Path,
    fake_time: &[(String, String)],
) -> HashMap<String, Ext4InodeInfo> {
    let mut inodes = HashMap::with_capacity(entries.len());
    let mut child_dirs: HashSet<&str> = HashSet::new();
    for entry in entries.iter().skip(1) {
        if entry.is_dir {
            child_dirs.insert(entry.rel.as_str());
        }
    }
    let mut queue: Vec<(u64, &str)> = vec![(2, "")];
    let mut dir_by_ino: HashMap<u64, &str> = HashMap::new();
    while !queue.is_empty() {
        let Ok(file) = fs::File::create(ls_script_path) else {
            break;
        };
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        dir_by_ino.clear();
        let mut ok = true;
        for &(ino, dir_rel) in &queue {
            dir_by_ino.insert(ino, dir_rel);
            if writeln!(writer, "ls -p <{ino}>").is_err() {
                ok = false;
                break;
            }
        }
        if !ok || writer.flush().is_err() {
            break;
        }
        drop(writer);
        let mut cmd = Command::new(debugfs);
        cmd.arg("-f")
            .arg(ls_script_path)
            .arg(image)
            .current_dir(cwd)
            .stdin(Stdio::null());
        for (k, v) in fake_time {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(out) = cmd.output() else {
            break;
        };
        if !out.status.success() {
            break;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut next_queue: Vec<(u64, &str)> = Vec::new();
        let mut cur_dir: Option<&str> = None;
        for raw_line in stdout.lines() {
            let line = raw_line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("debugfs: ls -p <") {
                if let Some(ino_str) = rest.strip_suffix('>') {
                    cur_dir = ino_str
                        .parse::<u64>()
                        .ok()
                        .and_then(|n| dir_by_ino.get(&n).copied());
                }
                continue;
            }
            let Some(dir_rel) = cur_dir else {
                continue;
            };
            let Some((name, info)) = parse_ls_p_line(line) else {
                continue;
            };
            if name == "." {
                if dir_rel.is_empty() {
                    inodes.insert(String::new(), info);
                }
                continue;
            }
            if name == ".." || (dir_rel.is_empty() && name == "lost+found") {
                continue;
            }
            let child_rel = if dir_rel.is_empty() {
                name.to_string()
            } else {
                let mut s = String::with_capacity(dir_rel.len() + 1 + name.len());
                s.push_str(dir_rel);
                s.push('/');
                s.push_str(name);
                s
            };
            if (info.mode & S_IFMT) == S_IFDIR {
                if let Some(&borrowed_rel) = child_dirs.get(child_rel.as_str()) {
                    next_queue.push((info.ino, borrowed_rel));
                }
            }
            inodes.insert(child_rel, info);
        }
        queue = next_queue;
    }
    inodes
}

fn decimal_digits(mut n: usize) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

fn push_usize_decimal(out: &mut Vec<u8>, mut value: usize) {
    if value == 0 {
        out.push(b'0');
        return;
    }
    let mut tmp = [0u8; 20];
    let mut i = tmp.len();
    while value > 0 {
        i -= 1;
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.extend_from_slice(&tmp[i..]);
}

fn pax_record(out: &mut Vec<u8>, key: &str, value: &str) {
    let rest_len = 1 + key.len() + 1 + value.len() + 1;
    let mut len = rest_len + 1;
    loop {
        let total = decimal_digits(len) + rest_len;
        if total == len {
            break;
        }
        len = total;
    }
    out.reserve(len);
    push_usize_decimal(out, len);
    out.push(b' ');
    out.extend_from_slice(key.as_bytes());
    out.push(b'=');
    out.extend_from_slice(value.as_bytes());
    out.push(b'\n');
}

fn write_octal_padded(dst: &mut [u8], mut value: u64) {
    for slot in dst.iter_mut().rev() {
        *slot = b'0' + (value & 7) as u8;
        value >>= 3;
    }
}

fn utf8_prefix_within(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn tar_number(field: &mut [u8], value: u64) -> Result<(), String> {
    let width = field.len();
    if width == 0 {
        return Ok(());
    }
    let max_octal = if width > 22 {
        u64::MAX
    } else {
        (1u64 << (3 * (width - 1))) - 1
    };
    if value <= max_octal {
        write_octal_padded(&mut field[..width - 1], value);
        field[width - 1] = 0;
        Ok(())
    } else if width >= 8 {
        if width == 8 && value > 0x7fff_ffff_ffff_ffff {
            return Err(format!("Value {value} is too large for tar header"));
        }
        field.fill(0);
        field[width - 8..].copy_from_slice(&value.to_be_bytes());
        field[0] |= 0x80;
        Ok(())
    } else {
        Err(format!("Value {value} is too large for tar header"))
    }
}

fn write_tar_header<W: Write + ?Sized>(
    writer: &mut W,
    name: &str,
    typeflag: u8,
    mode: u32,
    uid: u64,
    gid: u64,
    size: u64,
    mtime: u64,
    linkname: &str,
) -> Result<(), String> {
    let mut header = [0u8; 512];
    let name_bytes = name.as_bytes();
    let name_len = name_bytes.len().min(100);
    header[..name_len].copy_from_slice(&name_bytes[..name_len]);
    tar_number(&mut header[100..108], mode as u64)?;
    tar_number(&mut header[108..116], uid)?;
    tar_number(&mut header[116..124], gid)?;
    tar_number(&mut header[124..136], size)?;
    tar_number(&mut header[136..148], mtime)?;
    header[148..156].fill(b' ');
    header[156] = typeflag;
    let link_bytes = linkname.as_bytes();
    let link_len = link_bytes.len().min(100);
    header[157..157 + link_len].copy_from_slice(&link_bytes[..link_len]);
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let checksum: u32 = header.iter().map(|&b| b as u32).sum();
    write_octal_padded(&mut header[148..154], checksum as u64);
    header[154] = 0;
    header[155] = b' ';
    writer
        .write_all(&header)
        .map_err(|e| format!("Cannot write tar header: {e}"))
}

fn tar_pad<W: Write + ?Sized>(writer: &mut W, size: u64) -> Result<(), String> {
    const ZEROS: [u8; 512] = [0u8; 512];
    let rem = (size % 512) as usize;
    if rem != 0 {
        writer
            .write_all(&ZEROS[..512 - rem])
            .map_err(|e| format!("Cannot write tar padding: {e}"))?;
    }
    Ok(())
}

fn write_erofs_tar<W: Write + ?Sized>(
    writer: &mut W,
    entries: &[ProjectEntry],
    perms: &FsConfig,
    contexts: &FileContexts,
    info: &ImageInfo,
    timestamp: u64,
) -> Result<(), String> {
    let mount_key = normalize_rel_path_str(&info.mount_point);
    let name_key = normalize_rel_path_str(&info.name);
    let mount_norm = normalize_mount_point(&info.mount_point);
    let mut hardlinks: HashMap<(u64, u64), &str> = HashMap::new();
    let mut pax: Vec<u8> = Vec::with_capacity(256);
    let mut lookup_buf = String::with_capacity(256);
    let mut target_buf = String::with_capacity(256);
    let mut io_buf = vec![0u8; 256 * 1024];

    for entry in entries {
        let name = if entry.rel.is_empty() {
            "."
        } else {
            entry.rel.as_str()
        };
        let cfg = perms.lookup_with_buf(&entry.rel, mount_key, name_key, &mut lookup_buf);
        let uid = cfg.map(|item| item.uid).unwrap_or(0) as u64;
        let gid = cfg.map(|item| item.gid).unwrap_or(0) as u64;
        let perm = cfg.map(|item| item.mode).unwrap_or(entry.perm_mode) & 0o7777;
        let mut typeflag = match entry.file_type_mode {
            S_IFDIR => b'5',
            S_IFREG => b'0',
            S_IFLNK => b'2',
            S_IFIFO => b'6',
            _ => return Err(format!("Unsupported special file: {}", entry.src.display())),
        };
        let mut size = if typeflag == b'0' { entry.size } else { 0 };
        let mut linkname: Option<&str> = entry.link_target.as_deref();
        let mut is_hardlink = false;
        if typeflag == b'0' && entry.nlink > 1 && entry.ino != 0 {
            let key = (entry.dev, entry.ino);
            if let Some(&first) = hardlinks.get(&key) {
                typeflag = b'1';
                linkname = Some(first);
                size = 0;
                is_hardlink = true;
            } else {
                hardlinks.insert(key, name);
            }
        }
        if typeflag == b'6' {
            linkname = None;
        }
        if typeflag == b'2' && linkname.is_none() {
            return Err(format!(
                "Missing symlink target for {}",
                entry.src.display()
            ));
        }

        pax.clear();
        let ustar_name = if name.len() > 100 {
            pax_record(&mut pax, "path", name);
            utf8_prefix_within(name, 100)
        } else {
            name
        };
        let ustar_link = if let Some(link) = linkname {
            if link.len() > 100 {
                pax_record(&mut pax, "linkpath", link);
                utf8_prefix_within(link, 100)
            } else {
                link
            }
        } else {
            ""
        };
        if !is_hardlink {
            write_target_path(&mut target_buf, &entry.rel, &mount_norm);
            if let Some(context) = contexts.lookup_kind(&target_buf, Some(entry_kind(entry))) {
                if !context.is_empty() {
                    pax_record(&mut pax, "SCHILY.xattr.security.selinux", context);
                }
            }
        }
        if !pax.is_empty() {
            write_tar_header(
                writer,
                "PaxHeaders/entry",
                b'x',
                0o644,
                0,
                0,
                pax.len() as u64,
                timestamp,
                "",
            )?;
            writer
                .write_all(&pax)
                .map_err(|e| format!("Cannot write tar PAX header: {e}"))?;
            tar_pad(writer, pax.len() as u64)?;
        }
        write_tar_header(
            writer,
            ustar_name,
            typeflag,
            perm,
            uid,
            gid,
            size,
            timestamp,
            ustar_link,
        )?;
        if typeflag == b'0' && size > 0 {
            let mut file = fs::File::open(&entry.src)
                .map_err(|e| format!("Cannot open {}: {e}", entry.src.display()))?;
            let mut remaining = size;
            while remaining > 0 {
                let want = remaining.min(io_buf.len() as u64) as usize;
                let n = file
                    .read(&mut io_buf[..want])
                    .map_err(|e| format!("Cannot read {}: {e}", entry.src.display()))?;
                if n == 0 {
                    return Err(format!(
                        "File {} changed size during repack",
                        entry.src.display()
                    ));
                }
                writer
                    .write_all(&io_buf[..n])
                    .map_err(|e| format!("Cannot write tar data: {e}"))?;
                remaining -= n as u64;
            }
            tar_pad(writer, size)?;
        }
    }
    const END_ZEROS: [u8; 1024] = [0u8; 1024];
    writer
        .write_all(&END_ZEROS)
        .map_err(|e| format!("Cannot finish tar stream: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("Cannot flush tar stream: {e}"))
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
        self.run_program_full(&program, &exe_name(bin), args, cwd, progress, &[], NO_INPUT)
    }

    /// Find a system tool in the bundled tools folder or on PATH.
    fn find_tool(&self, names: &[&str]) -> Option<PathBuf> {
        for name in names {
            let bundled = self.bin(name);
            if bundled.is_file() {
                return Some(bundled);
            }
        }
        let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        for name in names {
            let file_name = exe_name(name);
            for dir in &path_dirs {
                let candidate = dir.join(&file_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Run an external program, capture its output, optionally feed stdin and
    /// extra environment variables. Uses scoped threads so callers never need
    /// to clone large inputs. Returns (success, log).
    fn run_program_full<F>(
        &self,
        program: &Path,
        display: &str,
        args: &[String],
        cwd: &Path,
        progress: Option<ProgressFn<'_>>,
        envs: &[(String, String)],
        input: Option<F>,
    ) -> Result<(bool, String), String>
    where
        F: FnOnce(&mut dyn Write) -> Result<(), String> + Send,
    {
        if !program.is_file() {
            return Err(format!("Missing tool: {}", program.display()));
        }
        let mut cmd = Command::new(program);
        cmd.args(args).current_dir(cwd);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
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

        let stdin_pipe = if input.is_some() {
            Some(
                child
                    .stdin
                    .take()
                    .ok_or_else(|| format!("Cannot open stdin for {display}"))?,
            )
        } else {
            None
        };
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let quiet_debugfs = display == "debugfs";
        let stdout_filter = if quiet_debugfs {
            LineFilter::DebugfsStdout
        } else {
            LineFilter::None
        };
        let stderr_filter = if quiet_debugfs {
            LineFilter::DebugfsStderr
        } else {
            LineFilter::None
        };

        let (stdout, stderr, writer_result) = std::thread::scope(|scope| {
            let writer_handle = match (input, stdin_pipe) {
                (Some(write_input), Some(mut stdin)) => {
                    Some(scope.spawn(move || -> Result<(), String> {
                        let result = write_input(&mut stdin);
                        let _ = stdin.flush();
                        result
                    }))
                }
                _ => None,
            };

            let (stdout_handle, stderr_handle) = if let Some(cb) = progress {
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                let out_h = spawn_reader(stdout_pipe, Some(tx.clone()), stdout_filter);
                let err_h = spawn_reader(stderr_pipe, Some(tx), stderr_filter);
                let mut last_emit: Option<Instant> = None;
                let mut last_stage = String::new();
                for line in rx {
                    if let Some(update) = parse_progress_line(&line) {
                        let now = Instant::now();
                        let stage_changed = update.stage != last_stage;
                        let edge = update.percent == Some(0.0) || update.percent == Some(100.0);
                        let due = last_emit
                            .map_or(true, |prev| now.duration_since(prev) >= Duration::from_millis(40));
                        if stage_changed || edge || due {
                            last_stage.clone_from(&update.stage);
                            last_emit = Some(now);
                            cb(update);
                        }
                    }
                }
                (out_h, err_h)
            } else {
                (
                    spawn_reader(stdout_pipe, None, stdout_filter),
                    spawn_reader(stderr_pipe, None, stderr_filter),
                )
            };

            let stdout = stdout_handle.join().unwrap_or_default();
            let stderr = stderr_handle.join().unwrap_or_default();
            let writer_result = writer_handle.map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(format!("Input writer failed for {display}")))
            });
            (stdout, stderr, writer_result)
        });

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
        let mut log = format!("$ {} {}\n", display, shown_args.join(" "));
        if !stdout.trim().is_empty() {
            log.push_str(stdout.trim_end());
            log.push('\n');
        }
        if !stderr.trim().is_empty() {
            log.push_str(stderr.trim_end());
            log.push('\n');
        }
        if let Some(Err(err)) = writer_result {
            if status.success() {
                return Err(format!("Cannot write input for {display}: {err}"));
            }
            log.push_str(&format!("[input] {err}\n"));
        }
        Ok((status.success(), log))
    }

    fn repack_ext4(
        &self,
        project_dir: &Path,
        entries: &[ProjectEntry],
        perms: &FsConfig,
        contexts: &FileContexts,
        info: &ImageInfo,
        pack_out: &Path,
        timestamp: u64,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<String, String> {
        let image_size = ext4_size(entries_allocated_size(entries));
        let inode_count = (entries.len() as u64).saturating_add(1024).max(4096);
        let stage = temp_sibling(project_dir, "stage");
        let ls_script_path = temp_sibling(project_dir, "debugfs-ls");
        let script_path = temp_sibling(project_dir, "debugfs");
        let result = (|| -> Result<String, String> {
            create_staging_tree(entries, &stage)?;
            let mkfs = self
                .find_tool(&["mkfs.ext4"])
                .ok_or("Missing tool: mkfs.ext4. Install e2fsprogs.")?;
            let debugfs = self
                .find_tool(&["debugfs"])
                .ok_or("Missing tool: debugfs. Install e2fsprogs.")?;
            let help = command_output(&mkfs, &["-V"]);
            let version = parse_version_pair(&help).unwrap_or((0, 0));
            let mut features = String::from("^has_journal,^resize_inode,^metadata_csum");
            if version >= (1, 47) {
                features.push_str(",^orphan_file");
            }
            let blocks = (image_size / 4096).max(1);
            emit_progress(progress, "pack", "ext4 image packing", None, None, None);
            let fake_time = vec![("E2FSPROGS_FAKE_TIME".to_string(), timestamp.to_string())];
            let args = vec![
                "-q".to_string(),
                "-F".to_string(),
                "-b".to_string(),
                "4096".to_string(),
                "-I".to_string(),
                "256".to_string(),
                "-N".to_string(),
                inode_count.to_string(),
                "-O".to_string(),
                features,
                "-d".to_string(),
                stage.to_string_lossy().into_owned(),
                pack_out.to_string_lossy().into_owned(),
                blocks.to_string(),
            ];
            let (ok, log1) = self.run_program_full(
                &mkfs,
                "mkfs.ext4",
                &args,
                project_dir,
                progress,
                &fake_time,
                NO_INPUT,
            )?;
            if !ok {
                return Err(format!("mkfs.ext4 failed. See log.\n{log1}"));
            }

            // Resolve ext4 inode numbers in batches so debugfs updates inodes
            // directly (<ino>) instead of re-walking full paths 5x per file.
            let inodes =
                collect_ext4_inodes(&debugfs, pack_out, entries, &ls_script_path, project_dir, &fake_time);
            let mount_key = normalize_rel_path_str(&info.mount_point);
            let name_key = normalize_rel_path_str(&info.name);
            let mount_norm = normalize_mount_point(&info.mount_point);
            let mut lookup_buf = String::with_capacity(256);
            let mut target_buf = String::with_capacity(256);
            let mut dbg_path_buf = String::with_capacity(256);

            let script_file = fs::File::create(&script_path)
                .map_err(|e| format!("Cannot create {}: {e}", script_path.display()))?;
            let mut writer = BufWriter::with_capacity(256 * 1024, script_file);
            for entry in entries {
                let cfg = perms.lookup_with_buf(&entry.rel, mount_key, name_key, &mut lookup_buf);
                let uid = cfg.map(|item| item.uid).unwrap_or(0);
                let gid = cfg.map(|item| item.gid).unwrap_or(0);
                let perm = cfg.map(|item| item.mode).unwrap_or(entry.perm_mode) & 0o7777;
                let full_mode = entry.file_type_mode | perm;
                write_target_path(&mut target_buf, &entry.rel, &mount_norm);
                let context = contexts
                    .lookup_kind(&target_buf, Some(entry_kind(entry)))
                    .filter(|c| !c.is_empty());
                if let Some(ctx) = context {
                    if ctx.chars().any(|c| c.is_control()) {
                        return Err(format!(
                            "SELinux context contains control characters: {ctx:?}"
                        ));
                    }
                }

                if let Some(ino_info) = inodes.get(entry.rel.as_str()) {
                    let ino = ino_info.ino;
                    if ino_info.uid != uid {
                        writeln!(writer, "sif <{ino}> uid {uid}")
                            .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    }
                    if ino_info.gid != gid {
                        writeln!(writer, "sif <{ino}> gid {gid}")
                            .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    }
                    if ino_info.mode != full_mode {
                        writeln!(writer, "sif <{ino}> mode 0{full_mode:o}")
                            .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    }
                    writeln!(writer, "sif <{ino}> mtime {timestamp}")
                        .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    if let Some(ctx) = context {
                        writeln!(writer, "ea_set <{ino}> security.selinux {ctx}")
                            .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    }
                } else {
                    dbg_path_buf.clear();
                    dbg_path_buf.push('/');
                    if !entry.rel.is_empty() {
                        dbg_path_buf.push_str(&entry.rel);
                    }
                    let quoted = debugfs_path(&dbg_path_buf)?;
                    writeln!(writer, "sif {quoted} uid {uid}")
                        .and_then(|_| writeln!(writer, "sif {quoted} gid {gid}"))
                        .and_then(|_| writeln!(writer, "sif {quoted} mode 0{full_mode:o}"))
                        .and_then(|_| writeln!(writer, "sif {quoted} mtime {timestamp}"))
                        .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    if let Some(ctx) = context {
                        writeln!(writer, "ea_set {quoted} security.selinux {ctx}")
                            .map_err(|e| format!("Cannot write {}: {e}", script_path.display()))?;
                    }
                }
            }
            writer
                .flush()
                .map_err(|e| format!("Cannot flush {}: {e}", script_path.display()))?;
            drop(writer);
            let args = vec![
                "-w".to_string(),
                "-f".to_string(),
                script_path.to_string_lossy().into_owned(),
                pack_out.to_string_lossy().into_owned(),
            ];
            let (ok, log2) = self.run_program_full(
                &debugfs,
                "debugfs",
                &args,
                project_dir,
                progress,
                &fake_time,
                NO_INPUT,
            )?;
            let body = log2.lines().skip(1).collect::<Vec<_>>().join("\n");
            if !ok || !body.trim().is_empty() || !pack_out.is_file() {
                return Err(format!("debugfs failed. See log.\n{log1}{log2}"));
            }
            Ok(format!("{log1}{log2}"))
        })();
        let _ = fs::remove_dir_all(&stage);
        let _ = fs::remove_file(&ls_script_path);
        let _ = fs::remove_file(&script_path);
        result
    }

    fn repack_f2fs(
        &self,
        project_dir: &Path,
        entries: &[ProjectEntry],
        perms: &FsConfig,
        contexts: &FileContexts,
        info: &ImageInfo,
        pack_out: &Path,
        timestamp: u64,
        compress: bool,
        compress_alg: &str,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<String, String> {
        let image_size = f2fs_size(entries_allocated_size(entries));
        let stage: PathBuf = temp_sibling(project_dir, "stage");
        let fs_config_path = temp_sibling(project_dir, "fsconfig");
        let contexts_path = temp_sibling(project_dir, "contexts");
        let result = (|| -> Result<String, String> {
            create_staging_tree(entries, &stage)?;
            let mkfs = self
                .find_tool(&["mkfs.f2fs"])
                .ok_or("Missing tool: mkfs.f2fs. Install f2fs-tools.")?;
            let sload = self.find_tool(&["sload_f2fs", "sload.f2fs"]).ok_or(
                "Missing tool: sload_f2fs or sload.f2fs. Install android-tools or f2fs-tools.",
            )?;

            let mount_key = normalize_rel_path_str(&info.mount_point);
            let name_key = normalize_rel_path_str(&info.name);
            let mount_norm = normalize_mount_point(&info.mount_point);
            let mut lookup_buf = String::with_capacity(256);
            let mut target_buf = String::with_capacity(256);
            let fs_config_file = fs::File::create(&fs_config_path)
                .map_err(|e| format!("Cannot create {}: {e}", fs_config_path.display()))?;
            let mut writer = BufWriter::with_capacity(256 * 1024, fs_config_file);
            let mut root_uid = 0u32;
            let mut root_gid = 0u32;
            for entry in entries {
                let cfg = perms.lookup_with_buf(&entry.rel, mount_key, name_key, &mut lookup_buf);
                let uid = cfg.map(|item| item.uid).unwrap_or(0);
                let gid = cfg.map(|item| item.gid).unwrap_or(0);
                let perm = cfg.map(|item| item.mode).unwrap_or(entry.perm_mode) & 0o7777;
                if entry.rel.is_empty() {
                    root_uid = uid;
                    root_gid = gid;
                }
                write_target_path(&mut target_buf, &entry.rel, &mount_norm);
                let path_field = if entry.rel.is_empty() {
                    "/"
                } else {
                    target_buf.trim_start_matches('/')
                };
                if let Some(cap) = cfg
                    .and_then(|item| item.capabilities.as_deref())
                    .filter(|c| !c.is_empty())
                {
                    writeln!(writer, "{path_field} {uid} {gid} {perm:04o} {cap}")
                } else {
                    writeln!(writer, "{path_field} {uid} {gid} {perm:04o}")
                }
                .map_err(|e| format!("Cannot write {}: {e}", fs_config_path.display()))?;
            }
            writer
                .flush()
                .map_err(|e| format!("Cannot flush {}: {e}", fs_config_path.display()))?;
            drop(writer);
            let has_contexts = !contexts.clean_text.trim().is_empty();
            if has_contexts {
                fs::write(&contexts_path, &contexts.clean_text)
                    .map_err(|e| format!("Cannot write {}: {e}", contexts_path.display()))?;
            }

            let file = fs::File::create(pack_out)
                .map_err(|e| format!("Cannot create {}: {e}", pack_out.display()))?;
            file.set_len(image_size)
                .map_err(|e| format!("Cannot size {}: {e}", pack_out.display()))?;
            drop(file);

            let features = if compress {
                "extra_attr,compression"
            } else {
                "extra_attr"
            };
            let args = vec![
                "-f".to_string(),
                "-l".to_string(),
                info.label.clone(),
                "-O".to_string(),
                features.to_string(),
                "-T".to_string(),
                timestamp.to_string(),
                "-R".to_string(),
                format!("{root_uid}:{root_gid}"),
                pack_out.to_string_lossy().into_owned(),
            ];
            emit_progress(progress, "pack", "f2fs image packing", None, None, None);
            let (ok, log1) = self.run_program_full(
                &mkfs,
                "mkfs.f2fs",
                &args,
                project_dir,
                progress,
                &[],
                NO_INPUT,
            )?;
            if !ok {
                return Err(format!("mkfs.f2fs failed. See log.\n{log1}"));
            }

            let mount_point = target_path("", &info.mount_point);
            let mut sload_args = vec![
                "-f".to_string(),
                stage.to_string_lossy().into_owned(),
                "-t".to_string(),
                mount_point,
                "-T".to_string(),
                timestamp.to_string(),
                "-C".to_string(),
                fs_config_path.to_string_lossy().into_owned(),
            ];
            if has_contexts {
                sload_args.push("-s".to_string());
                sload_args.push(contexts_path.to_string_lossy().into_owned());
            }
            if compress {
                sload_args.push("-c".to_string());
                sload_args.push("-a".to_string());
                sload_args.push(compress_alg.to_string());
            }
            sload_args.push(pack_out.to_string_lossy().into_owned());
            let (ok, log2) = self.run_program_full(
                &sload,
                "sload.f2fs",
                &sload_args,
                project_dir,
                progress,
                &[],
                NO_INPUT,
            )?;
            let fs_config_applied = entries.len() <= 1 || sload_loaded_fs_config(&log2);
            if !ok || tool_reported_error(&log2) || !fs_config_applied || !pack_out.is_file() {
                return Err(format!(
                    "sload.f2fs failed or did not load fs_config. Use a sload_f2fs build with Android fs_config support (for example Arch android-tools). See log.\n{log1}{log2}"
                ));
            }
            Ok(format!("{log1}{log2}"))
        })();
        let _ = fs::remove_dir_all(&stage);
        let _ = fs::remove_file(&fs_config_path);
        let _ = fs::remove_file(&contexts_path);
        result
    }

    fn repack_erofs(
        &self,
        project_dir: &Path,
        entries: &[ProjectEntry],
        perms: &FsConfig,
        contexts: &FileContexts,
        info: &ImageInfo,
        pack_out: &Path,
        timestamp: u64,
        compress: &str,
        level: u64,
        progress: Option<ProgressFn<'_>>,
    ) -> Result<String, String> {
        let mkfs = self
            .find_tool(&["mkfs.erofs"])
            .ok_or("Missing tool: mkfs.erofs. Install erofs-utils.")?;
        let help = command_output(&mkfs, &["--help"]);
        if !help.contains("--tar") {
            return Err(
                "mkfs.erofs is too old (it needs --tar support, erofs-utils 1.7.1 or newer)."
                    .to_string(),
            );
        }
        let _ = fs::remove_file(pack_out);
        let z = if level > 0 {
            format!("{compress},{level}")
        } else {
            compress.to_string()
        };
        let mount_point = target_path("", &info.mount_point);
        let mut args = vec![
            "--tar=f".to_string(),
            "--quiet".to_string(),
            "-z".to_string(),
            z,
            "-L".to_string(),
            info.label.clone(),
            "-T".to_string(),
            timestamp.to_string(),
            "--mount-point".to_string(),
            mount_point,
        ];
        if help.contains("--workers") {
            if let Ok(cpus) = std::thread::available_parallelism() {
                if cpus.get() > 8 {
                    args.push(format!("--workers={}", cpus.get()));
                }
            }
        }
        args.push(pack_out.to_string_lossy().into_owned());
        let writer = |stdin: &mut dyn Write| {
            let mut buf_writer = BufWriter::with_capacity(256 * 1024, stdin);
            write_erofs_tar(&mut buf_writer, entries, perms, contexts, info, timestamp)
        };
        emit_progress(progress, "pack", "erofs image packing", None, None, None);
        let (ok, log) = self.run_program_full(
            &mkfs,
            "mkfs.erofs",
            &args,
            project_dir,
            progress,
            &[],
            Some(writer),
        )?;
        if !ok || !pack_out.is_file() {
            return Err(format!("mkfs.erofs failed. See log.\n{log}"));
        }
        Ok(log)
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
            .ok_or("Image file has no valid name")?;
        let name = valid_image_name(name)?;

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
        let mut cleanup = CleanupDirs {
            dirs: vec![final_dir.clone()],
            active: true,
        };
        let head = read_head(image, 8)?;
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
            cleanup.dirs.push(tmp.clone());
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
                "1".to_string(),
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
                return Err(
                    "imgkit unpack failed. The image type may be unsupported. See log.".to_string(),
                );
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
        cleanup.active = false;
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

        let perms_dir = project_dir.join(PERMS_DIR);
        let fs_config_path = perms_dir.join("fs_config");
        let contexts_path = perms_dir.join("selinux_file_contexts");
        if !fs_config_path.is_file() {
            return Err(format!("Missing {}", fs_config_path.display()));
        }
        if !contexts_path.is_file() {
            return Err(format!("Missing {}", contexts_path.display()));
        }
        let fs_config_text = fs::read_to_string(&fs_config_path)
            .map_err(|e| format!("Cannot read {}: {e}", fs_config_path.display()))?;
        let contexts_text = fs::read_to_string(&contexts_path)
            .map_err(|e| format!("Cannot read {}: {e}", contexts_path.display()))?;
        let perms = FsConfig::parse(&fs_config_text)?;
        let contexts = FileContexts::parse(&contexts_text);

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
        let timestamp = now_unix();

        let erofs_options = if fs_type == "erofs" {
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
            let level = options.erofs_level.unwrap_or(0) as u64;
            if level > 0 {
                if max_level == 0 {
                    return Err(format!("Compression level is not supported for {compress}"));
                }
                if level > max_level {
                    return Err(format!(
                        "Compression level for {compress} must be 1..{max_level}"
                    ));
                }
            }
            Some((compress, level))
        } else {
            None
        };

        let f2fs_options = if fs_type == "f2fs" {
            let compress = options.f2fs_compress.unwrap_or(false);
            let alg = options
                .f2fs_compress_alg
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "lz4".to_string());
            if compress && !matches!(alg.as_str(), "lz4" | "lzo") {
                return Err(format!("Unsupported F2FS compression: {alg}"));
            }
            Some((compress, alg))
        } else {
            None
        };

        let entries = collect_entries(&project_dir)?;
        let pack_out = temp_output_sibling(&output_abs, "raw");
        let _ = fs::remove_file(&pack_out);

        let pack_result = match fs_type.as_str() {
            "ext4" => self.repack_ext4(
                &project_dir,
                &entries,
                &perms,
                &contexts,
                &info,
                &pack_out,
                timestamp,
                progress,
            ),
            "f2fs" => {
                let (compress, alg) = f2fs_options.unwrap_or((false, "lz4".to_string()));
                self.repack_f2fs(
                    &project_dir,
                    &entries,
                    &perms,
                    &contexts,
                    &info,
                    &pack_out,
                    timestamp,
                    compress,
                    &alg,
                    progress,
                )
            }
            "erofs" => {
                let (compress, level) = erofs_options.unwrap_or(("lz4".to_string(), 0));
                self.repack_erofs(
                    &project_dir,
                    &entries,
                    &perms,
                    &contexts,
                    &info,
                    &pack_out,
                    timestamp,
                    &compress,
                    level,
                    progress,
                )
            }
            other => Err(format!("Unsupported filesystem type: {other}")),
        };
        let mut log = match pack_result {
            Ok(log) => log,
            Err(err) => {
                let _ = fs::remove_file(&pack_out);
                return Err(err);
            }
        };

        if sparse {
            emit_progress(
                progress,
                "sparse",
                "Converting to sparse image",
                None,
                None,
                None,
            );
            let sparse_out = temp_output_sibling(&output_abs, "sparse");
            let _ = fs::remove_file(&sparse_out);
            let args = vec![
                pack_out.to_string_lossy().into_owned(),
                sparse_out.to_string_lossy().into_owned(),
            ];
            let run_result = self.run("img2simg", &args, &project_dir);
            let _ = fs::remove_file(&pack_out);
            let (ok, out) = match run_result {
                Ok(result) => result,
                Err(err) => {
                    let _ = fs::remove_file(&sparse_out);
                    return Err(err);
                }
            };
            log.push_str(&out);
            if !ok || !sparse_out.is_file() {
                let _ = fs::remove_file(&sparse_out);
                return Err(format!("img2simg failed. See log.\n{log}"));
            }
            replace_output(&sparse_out, &output_abs)?;
        } else {
            replace_output(&pack_out, &output_abs)?;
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
        Ok(project_summary(&dir, meta, false))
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
        if let Err(err) = write_project_meta(&target, &meta) {
            if target != project_dir {
                let _ = fs::rename(&target, &project_dir);
            }
            return Err(err);
        }
        Ok(())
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
            .ok_or("Image file has no valid name")?;
        let name = valid_image_name(name)?;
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

fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = temp_output_sibling(path, "write");
    if let Err(err) = fs::write(&tmp, text) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Cannot write {}: {err}", path.display()));
    }
    replace_output(&tmp, path)
}

fn write_info(project_dir: &Path, info: &ImageInfo) -> Result<(), String> {
    let path = project_dir.join(PERMS_DIR).join(INFO_FILE);
    let text = serde_json::to_string_pretty(info).map_err(|e| e.to_string())?;
    write_text_atomic(&path, &text)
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
    if name.contains(|c| {
        matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
    }) {
        return Err(format!("Project name has invalid characters: {name}"));
    }
    Ok(name.to_string())
}

fn valid_image_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name == "." || name == ".." || name.starts_with('.') {
        return Err(format!("Invalid image name: \"{name}\""));
    }
    if name.eq_ignore_ascii_case("rebuilt") {
        return Err(format!("Image name cannot be \"rebuilt\": {name}"));
    }
    if name.contains(|c| {
        matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
    }) {
        return Err(format!("Image name has invalid characters: {name}"));
    }
    Ok(name.to_string())
}

fn meta_path(dir: &Path) -> PathBuf {
    dir.join(PROJECT_FILE)
}

fn read_project_meta(dir: &Path) -> Result<ProjectMeta, String> {
    let path = meta_path(dir);
    let text =
        fs::read_to_string(&path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("Bad project file {}: {e}", path.display()))
}

fn write_project_meta(dir: &Path, meta: &ProjectMeta) -> Result<(), String> {
    let path = meta_path(dir);
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    write_text_atomic(&path, &text)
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
    let image_name = valid_image_name(&info.name)?;
    let entries: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("Cannot read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()) != Some(PROJECT_FILE))
        .collect();
    let sub = dir.join(&image_name);
    if sub.exists() {
        return Err(format!(
            "Cannot move old project into the new layout: {} already exists",
            sub.display()
        ));
    }
    fs::create_dir(&sub).map_err(|e| format!("Cannot move old project: {e}"))?;
    let mut moved: Vec<PathBuf> = Vec::new();
    for path in entries {
        let Some(file_name) = path.file_name() else {
            continue;
        };
        if let Err(err) = fs::rename(&path, sub.join(file_name)) {
            for name in moved.iter().rev() {
                let _ = fs::rename(sub.join(name), dir.join(name));
            }
            let _ = fs::remove_dir(&sub);
            return Err(format!("Cannot move old project files: {err}"));
        }
        moved.push(file_name.to_os_string().into());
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
    if let Err(err) = write_project_meta(&dir, &meta) {
        for name in moved.iter().rev() {
            let _ = fs::rename(sub.join(name), dir.join(name));
        }
        let _ = fs::remove_dir(&sub);
        return Err(err);
    }
    Ok(meta)
}

fn project_summary(dir: &Path, meta: ProjectMeta, parallel_size: bool) -> ProjectSummary {
    let mut images = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                continue;
            }
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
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
        size: folder_bytes_inner(dir, parallel_size),
        images,
    }
}

fn folder_bytes_seq(dir: &Path, total: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            folder_bytes_seq(&entry.path(), total);
        } else if file_type.is_file() || file_type.is_symlink() {
            // DirEntry::metadata does not traverse symlinks and avoids allocating entry.path().
            if let Ok(meta) = entry.metadata() {
                *total += meta.len();
            }
        }
    }
}

fn folder_bytes_inner(dir: &Path, parallel: bool) -> u64 {
    if !parallel {
        let mut total = 0;
        folder_bytes_seq(dir, &mut total);
        return total;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            subdirs.push(entry.path());
        } else if file_type.is_file() || file_type.is_symlink() {
            if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    if subdirs.len() <= 1 {
        for sub in subdirs {
            folder_bytes_seq(&sub, &mut total);
        }
        return total;
    }
    let partial: u64 = std::thread::scope(|scope| {
        let handles: Vec<_> = subdirs
            .iter()
            .map(|sub| {
                scope.spawn(move || {
                    let mut sum = 0u64;
                    folder_bytes_seq(sub, &mut sum);
                    sum
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(0))
            .sum()
    });
    total + partial
}

/// Delete a project folder. Only folders with a project file or an image are removed.
pub fn delete_project(project_dir: &Path) -> Result<(), String> {
    let project_dir = fs::canonicalize(project_dir)
        .map_err(|e| format!("Cannot open project folder {}: {e}", project_dir.display()))?;
    if !project_dir.is_dir() {
        return Err(format!("Not a project folder: {}", project_dir.display()));
    }
    if !meta_path(&project_dir).is_file() && !project_dir.join(PERMS_DIR).join(INFO_FILE).is_file()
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
    let Ok(entries) = fs::read_dir(out_root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    dirs.sort_unstable();
    let mut candidates: Vec<(PathBuf, ProjectMeta)> = Vec::new();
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
        candidates.push((dir, meta));
    }
    if candidates.len() <= 1 {
        return candidates
            .into_iter()
            .map(|(dir, meta)| project_summary(&dir, meta, true))
            .collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .into_iter()
            .map(|(dir, meta)| scope.spawn(move || project_summary(&dir, meta, false)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    })
}

pub fn is_sparse(head: &[u8]) -> bool {
    head.len() >= 4 && head[..4] == SPARSE_MAGIC
}

fn is_boot_image(head: &[u8]) -> bool {
    head.starts_with(b"ANDROID!") || head.starts_with(b"VNDRBOOT")
}

fn read_head(path: &Path, len: usize) -> Result<Vec<u8>, String> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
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
    let mut out = String::with_capacity(4096);
    let _ = writeln!(out, "/{name}/ 0 0 0755");
    collect_default_perms(dir, name, &mut out);
    out
}

fn collect_default_perms(dir: &Path, rel: &str, out: &mut String) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(OsString, fs::DirEntry)> = entries
        .flatten()
        .map(|e| (e.file_name(), e))
        .collect();
    items.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (name_os, entry) in items {
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mode = if meta.is_dir() {
            "0755"
        } else if meta.file_type().is_symlink() {
            "0777"
        } else if meta.permissions().readonly() {
            "0444"
        } else {
            "0644"
        };
        let _ = writeln!(out, "{rel}/{name} 0 0 {mode}");
        if meta.is_dir() {
            let mut next_rel = String::with_capacity(rel.len() + 1 + name.len());
            next_rel.push_str(rel);
            next_rel.push('/');
            next_rel.push_str(name);
            collect_default_perms(&entry.path(), &next_rel, out);
        }
    }
}

/// Estimated allocated bytes for an unpacked tree. Accounts for one
/// filesystem block per regular file and per inode, so images with many
/// small files still have room for all entries.
fn entries_allocated_size(entries: &[ProjectEntry]) -> u64 {
    let mut total = 0u64;
    for entry in entries.iter().skip(1) {
        total = total.saturating_add(512);
        if entry.is_dir {
            total = total.saturating_add(4096);
        } else if !entry.is_symlink && entry.file_type_mode == S_IFREG {
            total = total.saturating_add(align_up(entry.size.max(1), 4096));
        } else if entry.is_symlink {
            let len = entry
                .link_target
                .as_ref()
                .map_or(0, |target| target.len() as u64);
            if len > 60 {
                total = total.saturating_add(align_up(len, 4096));
            }
        }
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

fn ext4_size(allocated: u64) -> u64 {
    let with_slack = allocated + allocated / 16 + 4 * 1024 * 1024;
    align_up(with_slack, 4096).max(16 * 1024 * 1024)
}

fn f2fs_size(allocated: u64) -> u64 {
    let size = ((64 + 16) * 1024 * 1024 + allocated) as f64 * 1.15;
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
        let dir = std::env::temp_dir().join(format!("blackhole-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn debugfs_request(image: &Path, request: &str) -> String {
        let image_text = image.to_string_lossy();
        let out = Command::new("debugfs")
            .args(["-R", request, image_text.as_ref()])
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn verify_repacked_image(
        kitchen: &Kitchen,
        image: &Path,
        verify_root: &Path,
        expected_fs: &str,
    ) {
        let unpacked = kitchen.unpack(image, verify_root).unwrap();
        assert_eq!(unpacked.info.fs_type, expected_fs);
        let dir = PathBuf::from(&unpacked.dir);
        assert_eq!(fs::read(dir.join("bin/tool")).unwrap(), b"binary data");
        let perms_text = fs::read_to_string(dir.join(".perms/fs_config")).unwrap();
        let perms = FsConfig::parse(&perms_text).unwrap();
        let tool = perms
            .lookup("bin/tool", &unpacked.info)
            .unwrap_or_else(|| panic!("missing bin/tool in fs_config: {perms_text}"));
        assert_eq!((tool.uid, tool.gid, tool.mode), (0, 2000, 0o755));
        let contexts_text = fs::read_to_string(dir.join(".perms/selinux_file_contexts")).unwrap();
        let contexts = FileContexts::parse(&contexts_text);
        let target = format!(
            "{}/bin/tool",
            unpacked.info.mount_point.trim_end_matches('/')
        );
        assert_eq!(
            contexts.lookup(&target),
            Some("u:object_r:system_file:s0"),
            "unexpected contexts: {contexts_text}"
        );
    }

    #[test]
    fn debugfs_filters_keep_errors() {
        assert_eq!(filter_debugfs_stdout("debugfs: sif /bin/tool\n"), "");
        let stderr = "debugfs 1.47.4 (6-Mar-2025)\ndebugfs: Unbalanced quotes in command line\n";
        assert_eq!(
            filter_debugfs_stderr(stderr),
            "debugfs: Unbalanced quotes in command line"
        );
        assert!(tool_reported_error(
            "$ sload.f2fs ...\nError: The selected compression algorithm is not supported\n"
        ));
        assert!(tool_reported_error(
            "$ sload.f2fs ...\nfailed to find system/bin/x in canned fs_config\n"
        ));
        assert!(!tool_reported_error(
            "$ sload.f2fs ...\nInfo: format successful\n"
        ));
    }

    #[test]
    fn validates_image_names_and_debugfs_paths() {
        assert_eq!(valid_image_name("system").unwrap(), "system");
        assert!(valid_image_name("").is_err());
        assert!(valid_image_name(".hidden").is_err());
        assert!(valid_image_name("..").is_err());
        assert!(valid_image_name("rebuilt").is_err());
        assert!(valid_image_name("a/b").is_err());
        assert_eq!(debugfs_path("/bin/tool").unwrap(), "\"/bin/tool\"");
        assert!(debugfs_path("/bin/bad\nname").is_err());
        assert!(sload_loaded_fs_config(
            "$ sload\nloaded 3 fs_config entries\n"
        ));
        assert!(!sload_loaded_fs_config("$ sload\nInfo: done\n"));
    }

    #[test]
    fn file_contexts_respects_type_filters() {
        let contexts = FileContexts::parse(
            "/system/bin -d u:object_r:system_dir:s0\n/system/bin -- u:object_r:system_file:s0\n/system/link -l u:object_r:system_link:s0\n",
        );
        assert_eq!(
            contexts.lookup_kind("/system/bin", Some(EntryKind::Dir)),
            Some("u:object_r:system_dir:s0")
        );
        assert_eq!(
            contexts.lookup_kind("/system/bin", Some(EntryKind::File)),
            Some("u:object_r:system_file:s0")
        );
        assert_eq!(
            contexts.lookup_kind("/system/link", Some(EntryKind::Symlink)),
            Some("u:object_r:system_link:s0")
        );
        assert_eq!(
            contexts.lookup_kind("/system/link", Some(EntryKind::File)),
            None
        );
        assert!(contexts
            .clean_text
            .contains("/system/bin -d u:object_r:system_dir:s0"));
        assert!(contexts
            .clean_text
            .contains("/system/bin -- u:object_r:system_file:s0"));
    }

    #[test]
    fn tar_number_encodes_large_ids() {
        let mut field = [0u8; 8];
        tar_number(&mut field, 1000).unwrap();
        assert_eq!(&field, b"0001750\0");

        let mut field = [0u8; 8];
        tar_number(&mut field, 3_000_000).unwrap();
        assert_eq!(field[0] & 0x80, 0x80);
        let mut decoded = field;
        decoded[0] &= 0x7f;
        assert_eq!(u64::from_be_bytes(decoded), 3_000_000);

        let mut field = [0u8; 12];
        tar_number(&mut field, 10 * 1024 * 1024 * 1024).unwrap();
        assert_eq!(field[0] & 0x80, 0x80);
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&field[4..12]);
        assert_eq!(u64::from_be_bytes(bytes), 10 * 1024 * 1024 * 1024);
    }

    #[test]
    fn parses_fs_config_and_contexts() {
        let perms = FsConfig::parse(
            "/ 0 0 0755\n/system/bin 0 2000 0751\n/system/bin/tool 1000 2000 0750 capabilities=0x10\n# comment\n",
        )
        .unwrap();
        let info = ImageInfo {
            name: "system".to_string(),
            kind: "fs".to_string(),
            fs_type: "ext4".to_string(),
            sparse: false,
            mount_point: "/system".to_string(),
            label: "system".to_string(),
            source: String::new(),
        };
        let root = perms.lookup("", &info).unwrap();
        assert_eq!((root.uid, root.gid, root.mode), (0, 0, 0o755));
        let tool = perms.lookup("bin/tool", &info).unwrap();
        assert_eq!((tool.uid, tool.gid, tool.mode), (1000, 2000, 0o750));
        assert_eq!(tool.capabilities.as_deref(), Some("capabilities=0x10"));

        let contexts = FileContexts::parse(
            "/ u:object_r:rootfs:s0\n/system(/.*)? u:object_r:system_file:s0\n/system/bin/tool u:object_r:system_exec:s0\n/system/bin/tool -- u:object_r:override:s0\n",
        );
        assert_eq!(
            contexts.lookup("/system/bin/tool"),
            Some("u:object_r:override:s0")
        );
        assert_eq!(
            contexts.lookup("/system/bin/other"),
            Some("u:object_r:system_file:s0")
        );
        assert_eq!(contexts.lookup("/"), Some("u:object_r:rootfs:s0"));
        assert_eq!(contexts.lookup("/vendor/x"), None);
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
            .repack(
                Path::new(&unpacked.dir),
                &out_img,
                &RepackOptions::default(),
            )
            .unwrap();
        assert!(out_img.is_file());
        let stat = debugfs_request(&out_img, "stat \"/bin/tool\"");
        let owner_line = stat
            .lines()
            .find(|line| line.trim_start().starts_with("User:"))
            .unwrap_or_else(|| panic!("missing owner in debugfs stat: {stat}"));
        assert!(
            owner_line
                .split_whitespace()
                .collect::<Vec<_>>()
                .starts_with(&["User:", "0", "Group:", "2000"]),
            "unexpected ext4 owner line: {owner_line}"
        );
        assert!(stat.contains("Mode:  0755"), "unexpected ext4 mode: {stat}");
        let ea = debugfs_request(&out_img, "ea_list \"/bin/tool\"");
        assert!(
            ea.contains("u:object_r:system_file:s0"),
            "missing ext4 SELinux label: {ea}"
        );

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
                    ..RepackOptions::default()
                },
            )
            .unwrap();
        // EROFS magic is 0xE2E1F5E0 (little endian) at offset 1024.
        let erofs_head = read_head(&out_erofs, 1028).unwrap();
        assert_eq!(&erofs_head[1024..1028], &[0xe2, 0xe1, 0xf5, 0xe0]);
        verify_repacked_image(&kitchen, &out_erofs, &tmp.join("verify_erofs"), "erofs");

        // Convert to F2FS with LZ4 compression.
        let out_f2fs = tmp.join("out").join("system_f2fs.img");
        kitchen
            .repack(
                Path::new(&unpacked.dir),
                &out_f2fs,
                &RepackOptions {
                    fs_type: Some("f2fs".to_string()),
                    sparse: Some(false),
                    f2fs_compress: Some(true),
                    f2fs_compress_alg: Some("lz4".to_string()),
                    ..RepackOptions::default()
                },
            )
            .unwrap();
        // F2FS magic is 0xF2F52010 (little endian) at offset 1024.
        let f2fs_head = read_head(&out_f2fs, 3208).unwrap();
        assert_eq!(&f2fs_head[1024..1028], &[0x10, 0x20, 0xf5, 0xf2]);
        let feature = u32::from_le_bytes([
            f2fs_head[3204],
            f2fs_head[3205],
            f2fs_head[3206],
            f2fs_head[3207],
        ]);
        assert_eq!(
            feature & 0x2008,
            0x2008,
            "F2FS compression feature is not enabled: 0x{feature:x}"
        );
        assert!(out_f2fs.metadata().unwrap().len() > 16 * 1024 * 1024);
        verify_repacked_image(&kitchen, &out_f2fs, &tmp.join("verify_f2fs"), "f2fs");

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
                    ..RepackOptions::default()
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
