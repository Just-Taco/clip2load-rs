//! Core clip patching engine.
//!
//! Behaviour reconstructed from the original clip2load (.NET) `ProcessingClips` class:
//!  * every blocked resource name is searched for in the raw `.clip` bytes
//!    (ASCII/UTF-8 bytes, optionally ASCII case-insensitive);
//!  * names containing `*` or `?` are treated as wildcards;
//!  * every match is overwritten in place, either with zero bytes (the mode the
//!    original UI always used) or with a repeating replacement text
//!    (the original's second, unused `PatchMode`);
//!  * the untouched file is copied into `backups/<yyyy-MM-dd_HH-mm-ss>/` first.
//!
//! Improvements over the original: one multi-pattern Aho-Corasick pass instead of
//! one scan per pattern (and per casing), wildcard search directly over the bytes,
//! parallel processing, atomic writes, backups only for files that change,
//! a restore manifest, and automatic detection of embedded FiveM resource names.

use aho_corasick::{AhoCorasick, MatchKind};
use rayon::prelude::*;
use regex::bytes::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const BACKUP_MANIFEST: &str = "manifest.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PatchMode {
    /// Overwrite matches with 0x00 bytes (original default).
    #[default]
    ZeroFill,
    /// Overwrite matches with a repeating replacement text, e.g. `REMOVEDREMO`.
    Replace,
}

#[derive(Clone, Debug)]
pub struct PatchOptions {
    pub mode: PatchMode,
    pub replacement: String,
    pub case_insensitive: bool,
    pub dry_run: bool,
}

impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            mode: PatchMode::ZeroFill,
            replacement: "REMOVED".into(),
            case_insensitive: false,
            dry_run: false,
        }
    }
}

pub fn is_wildcard(pattern: &str) -> bool {
    pattern.contains('*') || pattern.contains('?')
}

/// Validate a resource name / pattern before it is added to the block list.
pub fn validate_pattern(pattern: &str) -> Result<(), String> {
    let p = pattern.trim();
    if p.is_empty() {
        return Err("Please enter a resource name.".into());
    }
    if let Some(c) = p.chars().find(|c| !(c.is_ascii_graphic())) {
        return Err(format!("'{c}' is not allowed – use plain ASCII without spaces."));
    }
    if is_wildcard(p) {
        let literal = p.chars().filter(|c| *c != '*' && *c != '?').count();
        if literal < 3 {
            return Err("Wildcard patterns need at least 3 normal characters (e.g. mt3d_*).".into());
        }
    }
    Ok(())
}

/// Printable ASCII except space and the path/query separators `# / = ?`, so a
/// wildcard stays inside one resource name (`res/file?hash=…`, `…/files/res/…`).
const NAME_CLASS: &str = r"[\x21\x22\x24-\x2E\x30-\x3C\x3E\x40-\x7E]";

/// `*` → any run of name characters, `?` → exactly one.
///
/// The original anchored `^pattern$` against whole printable runs, which in real
/// clips always start with `https://` or `uri.qci://` – so wildcards never matched.
/// Here a wildcard blanks just the matching resource name, exactly like an exact name.
fn wildcard_regex(pattern: &str, case_insensitive: bool) -> Result<Regex, String> {
    let mut re = String::new();
    for ch in pattern.chars() {
        match ch {
            '*' => {
                re.push_str(NAME_CLASS);
                re.push('*');
            }
            '?' => re.push_str(NAME_CLASS),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    RegexBuilder::new(&re)
        .unicode(false)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| format!("Invalid pattern '{pattern}': {e}"))
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub pattern: usize,
    pub start: usize,
    pub len: usize,
}

/// Compiled set of blocked resource patterns.
pub struct Matcher {
    patterns: Vec<String>,
    literal: Option<AhoCorasick>,
    literal_ids: Vec<usize>,
    wildcards: Vec<(usize, Regex)>,
}

impl Matcher {
    pub fn new(patterns: &[String], case_insensitive: bool) -> Result<Self, String> {
        let mut lits = Vec::new();
        let mut literal_ids = Vec::new();
        let mut wildcards = Vec::new();
        let mut uniq: Vec<String> = Vec::new();
        for p in patterns {
            let p = p.trim();
            if p.is_empty() || uniq.iter().any(|u| u == p) {
                continue;
            }
            uniq.push(p.to_string());
        }
        for (id, p) in uniq.iter().enumerate() {
            if is_wildcard(p) {
                wildcards.push((id, wildcard_regex(p, case_insensitive)?));
            } else {
                lits.push(p.as_bytes().to_vec());
                literal_ids.push(id);
            }
        }
        let literal = if lits.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::builder()
                    .ascii_case_insensitive(case_insensitive)
                    .match_kind(MatchKind::Standard)
                    .build(&lits)
                    .map_err(|e| e.to_string())?,
            )
        };
        Ok(Self { patterns: uniq, literal, literal_ids, wildcards })
    }

    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// All (possibly overlapping) matches of every pattern, sorted by offset.
    pub fn find(&self, data: &[u8]) -> Vec<Hit> {
        let mut hits = Vec::new();
        if let Some(ac) = &self.literal {
            for m in ac.find_overlapping_iter(data) {
                hits.push(Hit {
                    pattern: self.literal_ids[m.pattern().as_usize()],
                    start: m.start(),
                    len: m.len(),
                });
            }
        }
        for (id, re) in &self.wildcards {
            for m in re.find_iter(data) {
                if !m.is_empty() {
                    hits.push(Hit { pattern: *id, start: m.start(), len: m.len() });
                }
            }
        }
        hits.sort_by_key(|h| (h.start, h.pattern));
        hits
    }
}

pub fn apply_patch(data: &mut [u8], hit: &Hit, mode: PatchMode, replacement: &[u8]) {
    let region = &mut data[hit.start..hit.start + hit.len];
    match mode {
        PatchMode::ZeroFill => region.fill(0),
        PatchMode::Replace if replacement.is_empty() => region.fill(0),
        PatchMode::Replace => {
            for (i, b) in region.iter_mut().enumerate() {
                *b = replacement[i % replacement.len()];
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PatchDetail {
    pub pattern: String,
    pub matched: String,
    pub start: usize,
    pub len: usize,
}

#[derive(Clone, Debug, Default)]
pub struct FileResult {
    pub path: PathBuf,
    pub name: String,
    pub backup: Option<PathBuf>,
    pub patches: Vec<PatchDetail>,
    /// pattern → number of matches
    pub per_pattern: BTreeMap<String, usize>,
    pub error: Option<String>,
    pub bytes: u64,
    pub millis: u128,
    pub dry_run: bool,
}

impl FileResult {
    pub fn patch_count(&self) -> usize {
        self.patches.len()
    }
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct BatchSummary {
    pub total: usize,
    pub processed: usize,
    pub patched: usize,
    pub total_patches: usize,
    pub errors: usize,
    pub backup_dir: Option<PathBuf>,
    pub millis: u128,
    pub dry_run: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Manifest {
    pub created: String,
    pub files: Vec<ManifestEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ManifestEntry {
    pub backup_file: String,
    pub original_path: PathBuf,
}

pub fn new_backup_session_dir(root: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let mut dir = root.join(&stamp);
    let mut n = 2;
    while dir.exists() {
        dir = root.join(format!("{stamp}_{n}"));
        n += 1;
    }
    dir
}

/// Copy `src` into `dir` without ever overwriting an existing backup.
fn backup_file(src: &Path, dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.clone(), String::new()),
    };
    for n in 1.. {
        let candidate = if n == 1 { dir.join(&name) } else { dir.join(format!("{stem} ({n}){ext}")) };
        match fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(mut out) => {
                let mut input = fs::File::open(src)?;
                io::copy(&mut input, &mut out)?;
                out.sync_all()?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Write to a temp file next to the target, then atomically replace it.
fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".c2l-tmp");
    let tmp = PathBuf::from(tmp);
    {
        use io::Write;
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

pub fn process_file(path: &Path, matcher: &Matcher, opts: &PatchOptions, backup_dir: &Path) -> FileResult {
    let started = Instant::now();
    let mut res = FileResult {
        path: path.to_path_buf(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        dry_run: opts.dry_run,
        ..Default::default()
    };
    let mut run = || -> io::Result<()> {
        if !path.is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "File not found"));
        }
        let mut data = fs::read(path)?;
        res.bytes = data.len() as u64;
        let hits = matcher.find(&data);
        for h in &hits {
            let pattern = matcher.patterns()[h.pattern].clone();
            *res.per_pattern.entry(pattern.clone()).or_default() += 1;
            res.patches.push(PatchDetail {
                pattern,
                matched: String::from_utf8_lossy(&data[h.start..h.start + h.len]).into_owned(),
                start: h.start,
                len: h.len,
            });
        }
        if hits.is_empty() || opts.dry_run {
            return Ok(());
        }
        res.backup = Some(backup_file(path, backup_dir)?);
        let repl = opts.replacement.as_bytes();
        for h in &hits {
            apply_patch(&mut data, h, opts.mode, repl);
        }
        write_atomic(path, &data)
    };
    if let Err(e) = run() {
        res.error = Some(e.to_string());
    }
    res.millis = started.elapsed().as_millis();
    res
}

pub enum BatchEvent<'a> {
    Started { total: usize },
    FileDone { done: usize, total: usize, result: &'a FileResult },
}

/// Patch many clips in parallel. `on_event` is called from worker threads.
pub fn run_batch(
    files: &[PathBuf],
    patterns: &[String],
    opts: &PatchOptions,
    backups_root: &Path,
    on_event: &(dyn Fn(BatchEvent) + Sync),
) -> Result<(BatchSummary, Vec<FileResult>), String> {
    let started = Instant::now();
    let matcher = Matcher::new(patterns, opts.case_insensitive)?;
    if matcher.is_empty() {
        return Err("No blocked resources specified".into());
    }
    if files.is_empty() {
        return Err("No clip files selected for processing".into());
    }
    let backup_dir = new_backup_session_dir(backups_root);
    on_event(BatchEvent::Started { total: files.len() });

    let done = std::sync::atomic::AtomicUsize::new(0);
    // Clips are 40-60 MB each; cap parallelism to keep memory use sane.
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 4);
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().map_err(|e| e.to_string())?;
    let results: Vec<FileResult> = pool.install(|| {
        files
            .par_iter()
            .map(|f| {
                let r = process_file(f, &matcher, opts, &backup_dir);
                let d = done.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                on_event(BatchEvent::FileDone { done: d, total: files.len(), result: &r });
                r
            })
            .collect()
    });

    let mut summary = BatchSummary { total: files.len(), dry_run: opts.dry_run, ..Default::default() };
    let mut manifest = Manifest { created: chrono::Local::now().to_rfc3339(), files: vec![] };
    for r in &results {
        if r.ok() {
            summary.processed += 1;
        } else {
            summary.errors += 1;
        }
        summary.total_patches += r.patch_count();
        if let Some(b) = &r.backup {
            summary.patched += 1;
            manifest.files.push(ManifestEntry {
                backup_file: b.file_name().unwrap().to_string_lossy().into_owned(),
                original_path: r.path.clone(),
            });
        } else if r.dry_run && r.patch_count() > 0 {
            summary.patched += 1;
        }
    }
    if !manifest.files.is_empty() {
        let json = serde_json::to_string_pretty(&manifest).unwrap_or_default();
        let _ = fs::write(backup_dir.join(BACKUP_MANIFEST), json);
        summary.backup_dir = Some(backup_dir);
    }
    summary.millis = started.elapsed().as_millis();
    Ok((summary, results))
}

// ---------------------------------------------------------------------------
// FiveM resource detection
// ---------------------------------------------------------------------------

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']' | b'@' | b'+')
}

/// If the string `data[p..end]` is a MessagePack str whose header sits right before `p`.
fn msgpack_str_starts_at(data: &[u8], p: usize, end: usize) -> bool {
    let len = end - p;
    if p >= 1 && data[p - 1] == (0xA0 | len as u8) && len < 32 {
        return true;
    }
    if p >= 2 && len < 256 && data[p - 2] == 0xD9 && data[p - 1] as usize == len {
        return true;
    }
    if p >= 3 && len < 65536 && data[p - 3] == 0xDA && u16::from_be_bytes([data[p - 2], data[p - 1]]) as usize == len {
        return true;
    }
    false
}

/// What a clip references from one FiveM resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceInfo {
    /// distinct files referenced
    pub files: usize,
    /// map data: .ymap / .ytyp / .ybn / .ynv / .ynd
    pub map_files: usize,
    /// streamed assets other than the resource's own resource.rpf
    pub asset_files: usize,
}

impl ResourceInfo {
    pub fn kind(&self) -> ResourceKind {
        if self.map_files > 0 {
            ResourceKind::Map
        } else if self.asset_files > 0 {
            ResourceKind::Assets
        } else {
            ResourceKind::Script
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceKind {
    Map,
    Assets,
    Script,
}

impl ResourceKind {
    pub fn label(self) -> &'static str {
        match self {
            ResourceKind::Map => "map",
            ResourceKind::Assets => "assets",
            ResourceKind::Script => "script",
        }
    }
}

const MAP_EXTS: [&[u8]; 5] = [b".ymap", b".ytyp", b".ybn", b".ynv", b".ynd"];

/// Find FiveM resources referenced by a clip.
///
/// FiveM stores its resource-cache metadata (MessagePack) inside the clip: per
/// resource a `name/v3#…` key and a map of files to CDN URLs such as
/// `https://cdn/…/files/<resource>/<file>?hash=<sha1>`.
pub fn detect_resources(data: &[u8]) -> BTreeMap<String, ResourceInfo> {
    let mut out: BTreeMap<String, ResourceInfo> = BTreeMap::new();
    let mut seen: std::collections::HashSet<(Vec<u8>, Vec<u8>)> = std::collections::HashSet::new();
    let finder = memchr::memmem::Finder::new(b"?hash=");
    for pos in finder.find_iter(data) {
        let hex_start = pos + 6;
        let end = hex_start + 40;
        if end > data.len() || !data[hex_start..end].iter().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        // Walk back over the printable run that holds the string.
        let mut run = pos;
        while run > 0 && (0x21..=0x7E).contains(&data[run - 1]) && pos - run < 2048 {
            run -= 1;
        }
        // A MessagePack length byte can itself be printable; find the real start.
        let start = (run..(run + 3).min(pos)).find(|&p| msgpack_str_starts_at(data, p, end)).unwrap_or(run);
        let mut s = &data[start..pos];
        if start == run && !s.starts_with(b"http") {
            // header not recognised: still allow a URL behind up to 3 stray bytes
            if let Some(i) = memchr::memmem::find(&s[..s.len().min(7)], b"http") {
                s = &s[i..];
            }
        }
        let path: &[u8] = if s.starts_with(b"http") {
            match memchr::memmem::find(s, b"/files/") {
                Some(i) => &s[i + 7..],
                None => continue,
            }
        } else {
            s
        };
        let Some(slash) = path.iter().position(|&b| b == b'/') else { continue };
        let name = &path[..slash];
        if name.is_empty() || name.len() > 128 || !name.iter().all(|&b| is_name_byte(b)) {
            continue;
        }
        let file = &path[slash + 1..];
        if !seen.insert((name.to_vec(), file.to_vec())) {
            continue;
        }
        let info = out.entry(String::from_utf8_lossy(name).into_owned()).or_default();
        info.files += 1;
        let lower = file.to_ascii_lowercase();
        if MAP_EXTS.iter().any(|e| lower.ends_with(e)) {
            info.map_files += 1;
        }
        if lower != b"resource.rpf" {
            info.asset_files += 1;
        }
    }
    out
}

pub fn scan_file(path: &Path) -> io::Result<BTreeMap<String, ResourceInfo>> {
    Ok(detect_resources(&fs::read(path)?))
}

// ---------------------------------------------------------------------------
// Backups
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct BackupFile {
    pub backup_path: PathBuf,
    pub file_name: String,
    pub original_path: Option<PathBuf>,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct BackupSession {
    pub name: String,
    pub dir: PathBuf,
    pub files: Vec<BackupFile>,
    pub total_bytes: u64,
}

pub fn list_backups(root: &Path) -> Vec<BackupSession> {
    let mut sessions = Vec::new();
    let Ok(rd) = fs::read_dir(root) else { return sessions };
    for e in rd.flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest: Option<Manifest> =
            fs::read_to_string(dir.join(BACKUP_MANIFEST)).ok().and_then(|s| serde_json::from_str(&s).ok());
        let mut files = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for f in rd.flatten() {
                let p = f.path();
                if !p.is_file() || p.file_name().is_some_and(|n| n == BACKUP_MANIFEST) {
                    continue;
                }
                let file_name = p.file_name().unwrap().to_string_lossy().into_owned();
                let original_path = manifest
                    .as_ref()
                    .and_then(|m| m.files.iter().find(|x| x.backup_file == file_name))
                    .map(|x| x.original_path.clone());
                files.push(BackupFile {
                    size: f.metadata().map(|m| m.len()).unwrap_or(0),
                    backup_path: p,
                    file_name,
                    original_path,
                });
            }
        }
        files.sort_by(|a, b| a.file_name.cmp(&b.file_name));
        sessions.push(BackupSession {
            name: e.file_name().to_string_lossy().into_owned(),
            total_bytes: files.iter().map(|f| f.size).sum(),
            dir,
            files,
        });
    }
    sessions.sort_by(|a, b| b.name.cmp(&a.name));
    sessions
}

/// Copy a backup back over the clip it came from (or into `fallback_dir`
/// for backups made by the original app, which kept no manifest).
pub fn restore_backup(file: &BackupFile, fallback_dir: &Path) -> io::Result<PathBuf> {
    let target = file.original_path.clone().unwrap_or_else(|| fallback_dir.join(&file.file_name));
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = fs::read(&file.backup_path)?;
    write_atomic(&target, &data)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_and_wildcard() {
        let data = b"\xa0xxapollo_hood/a.ydr?hash=1\x00\xd9\x10mt3d_vinewood_99\x00".to_vec();
        let m = Matcher::new(&["apollo_hood".into(), "mt3d_*".into()], false).unwrap();
        let hits = m.find(&data);
        assert_eq!(hits.len(), 2);
        assert_eq!(&data[hits[0].start..hits[0].start + hits[0].len], b"apollo_hood");
        assert_eq!(&data[hits[1].start..hits[1].start + hits[1].len], b"mt3d_vinewood_99");
        let mut d = data.clone();
        for h in &hits {
            apply_patch(&mut d, h, PatchMode::ZeroFill, b"");
        }
        assert!(!d.windows(11).any(|w| w == b"apollo_hood"));
    }

    #[test]
    fn wildcard_stays_inside_resource_name() {
        let data = b"uri.qci://26vespuccifd_int_rsm/v3#abc ... https://cdn/17/files/26vespuccifd_int_rsm/a.ymap?hash=00";
        let m = Matcher::new(&["26vespuccifd_int_rsm*".into(), "*_int_rsm".into()], false).unwrap();
        let hits = m.find(data);
        assert!(!hits.is_empty());
        for h in hits {
            assert_eq!(&data[h.start..h.start + h.len], b"26vespuccifd_int_rsm");
        }
    }

    #[test]
    fn case_insensitive() {
        let m = Matcher::new(&["Apollo_Hood".into()], true).unwrap();
        assert_eq!(m.find(b"..APOLLO_HOOD..apollo_hood").len(), 2);
        let m = Matcher::new(&["Apollo_Hood".into()], false).unwrap();
        assert_eq!(m.find(b"..APOLLO_HOOD..apollo_hood").len(), 0);
    }

    #[test]
    fn replace_mode_cycles() {
        let mut d = b"__abcdefghij__".to_vec();
        apply_patch(&mut d, &Hit { pattern: 0, start: 2, len: 10 }, PatchMode::Replace, b"REMOVED");
        assert_eq!(&d, b"__REMOVEDREM__");
    }

    #[test]
    fn detects_msgpack_resources() {
        let entry = b"myres/prop_a.ydr?hash=63772f662da8dd3c4d2ab5f0fe16ad37c02dfbc8";
        let mut data = vec![0x00, 0xD9, entry.len() as u8];
        data.extend_from_slice(entry);
        let url = b"https://cdn.example/17/files/other_res/x.ymap?hash=63772f662da8dd3c4d2ab5f0fe16ad37c02dfbc8";
        data.extend_from_slice(&[0xD9, url.len() as u8]);
        data.extend_from_slice(url);
        // unknown header in front of a URL
        data.extend_from_slice(b"\x01\x02\x60https://cdn.example/17/files/third_res/y.ytd?hash=63772f662da8dd3c4d2ab5f0fe16ad37c02dfbc8");
        let found = detect_resources(&data);
        assert_eq!(found.get("myres").map(|i| i.files), Some(1));
        assert_eq!(found["other_res"].kind(), ResourceKind::Map);
        assert_eq!(found["myres"].kind(), ResourceKind::Assets);
        assert!(found.contains_key("third_res"));
    }

    #[test]
    fn printable_length_byte_is_stripped() {
        // length 0x41 == 'A' is printable and would otherwise prefix the name
        let mut entry = b"res_x/".to_vec();
        while entry.len() < 0x41 - 46 {
            entry.push(b'f');
        }
        entry.extend_from_slice(b"?hash=63772f662da8dd3c4d2ab5f0fe16ad37c02dfbc8");
        assert_eq!(entry.len(), 0x41);
        let mut data = vec![0x00, 0xD9, 0x41];
        data.extend_from_slice(&entry);
        let found = detect_resources(&data);
        assert_eq!(found.keys().collect::<Vec<_>>(), vec!["res_x"]);
    }

    #[test]
    fn validation() {
        assert!(validate_pattern("").is_err());
        assert!(validate_pattern("*").is_err());
        assert!(validate_pattern("has space").is_err());
        assert!(validate_pattern("mt3d_*").is_ok());
    }
}
