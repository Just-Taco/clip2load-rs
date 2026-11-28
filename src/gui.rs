//! Desktop UI: a Tauri window whose web frontend (`ui/`, styled with Tailwind)
//! talks to the Rust engine through the commands below.

use crate::engine::{self, BackupFile, BatchEvent, FileResult, Matcher, PatchMode, PatchOptions, ResourceInfo};
use crate::storage::{self, AppPaths, Settings};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

type Res<T> = Result<T, String>;

struct Inner {
    paths: AppPaths,
    settings: Settings,
    clips_dir: PathBuf,
    extra_clips: Vec<PathBuf>,
    blocked: Vec<String>,
    /// scan results keyed by path, valid while (size, mtime) are unchanged
    scan_cache: HashMap<PathBuf, (u64, Option<SystemTime>, BTreeMap<String, ResourceInfo>)>,
    busy: bool,
}

struct Shared(Mutex<Inner>);

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inner {
    fn save_blocked(&self) -> Res<()> {
        storage::save_blocked(&self.paths.resources_file(), &self.blocked).map_err(|e| format!("Could not save list: {e}"))
    }
    fn save_settings(&self) {
        let _ = storage::save_settings(&self.paths.settings_file(), &self.settings);
    }
}

// ------------------------------------------------------------------ DTOs

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsDto {
    case_insensitive: bool,
    text_fill: bool,
    replacement: String,
}

impl From<&Settings> for SettingsDto {
    fn from(s: &Settings) -> Self {
        Self {
            case_insensitive: s.case_insensitive,
            text_fill: s.mode == PatchMode::Replace,
            replacement: s.replacement.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsIn {
    case_insensitive: bool,
    text_fill: bool,
    replacement: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InitDto {
    version: &'static str,
    clips_dir: String,
    is_default_dir: bool,
    settings: SettingsDto,
    blocked: Vec<String>,
    backups_dir: String,
    log: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipDto {
    path: String,
    name: String,
    size: u64,
    modified: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipListDto {
    dir: String,
    dir_exists: bool,
    is_default_dir: bool,
    clips: Vec<ClipDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResourceDto {
    name: String,
    kind: &'static str,
    files: usize,
    map_files: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanDto {
    path: String,
    resources: Vec<ResourceDto>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Coverage {
    /// some rule in the list matches this name
    covered: bool,
    /// the exact name is in the list (so it can be toggled off)
    exact: bool,
    /// the first rule that matches, when not exact
    rule: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListChange {
    blocked: Vec<String>,
    added: usize,
    errors: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct FileDto {
    path: String,
    name: String,
    patches: usize,
    per_rule: Vec<(String, usize)>,
    error: Option<String>,
    millis: u64,
}

impl From<&FileResult> for FileDto {
    fn from(r: &FileResult) -> Self {
        Self {
            path: r.path.display().to_string(),
            name: r.name.clone(),
            patches: r.patch_count(),
            per_rule: r.per_pattern.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            error: r.error.clone(),
            millis: r.millis as u64,
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    done: usize,
    total: usize,
    file: FileDto,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchDto {
    total: usize,
    dry_run: bool,
    processed: usize,
    patched: usize,
    total_patches: usize,
    errors: usize,
    millis: u64,
    backup_dir: Option<String>,
    files: Vec<FileDto>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct BackupFileDto {
    backup_path: String,
    file_name: String,
    original_path: Option<String>,
    size: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BackupSessionDto {
    name: String,
    dir: String,
    total_bytes: u64,
    files: Vec<BackupFileDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RestoreDto {
    file: String,
    target: Option<String>,
    error: Option<String>,
}

// -------------------------------------------------------------- commands

#[tauri::command]
fn init(state: State<'_, Shared>) -> InitDto {
    let s = state.lock();
    let mut log = vec![format!("clip2load {} started. No telemetry is sent.", crate::VERSION)];
    if !s.blocked.is_empty() {
        log.push(format!("Loaded {} saved rule(s) from storage", s.blocked.len()));
    }
    InitDto {
        version: crate::VERSION,
        clips_dir: s.clips_dir.display().to_string(),
        is_default_dir: s.clips_dir == storage::default_clips_folder(),
        settings: (&s.settings).into(),
        blocked: s.blocked.clone(),
        backups_dir: s.paths.backups.display().to_string(),
        log,
    }
}

fn list_clips_inner(s: &Inner) -> ClipListDto {
    let mut paths = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&s.clips_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_file() && is_clip(&p) {
                paths.push(p);
            }
        }
    }
    for p in &s.extra_clips {
        if p.is_file() && !paths.contains(p) {
            paths.push(p.clone());
        }
    }
    let mut clips: Vec<ClipDto> = paths
        .into_iter()
        .map(|p| {
            let meta = std::fs::metadata(&p).ok();
            ClipDto {
                name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                path: p.display().to_string(),
            }
        })
        .collect();
    clips.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
    ClipListDto {
        dir: s.clips_dir.display().to_string(),
        dir_exists: s.clips_dir.is_dir(),
        is_default_dir: s.clips_dir == storage::default_clips_folder(),
        clips,
    }
}

fn is_clip(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("clip"))
}

#[tauri::command]
fn list_clips(state: State<'_, Shared>) -> ClipListDto {
    list_clips_inner(&state.lock())
}

fn set_dir(s: &mut Inner, dir: PathBuf) {
    s.settings.clips_folder = if dir == storage::default_clips_folder() { None } else { Some(dir.clone()) };
    s.clips_dir = dir;
    s.save_settings();
}

#[tauri::command]
async fn choose_folder(window: WebviewWindow, state: State<'_, Shared>) -> Res<Option<ClipListDto>> {
    let start = state.lock().clips_dir.clone();
    let picked = rfd::FileDialog::new()
        .set_title("Choose the folder that contains your .clip files")
        .set_directory(&start)
        .set_parent(&window)
        .pick_folder();
    let Some(dir) = picked else { return Ok(None) };
    let mut s = state.lock();
    set_dir(&mut s, dir);
    Ok(Some(list_clips_inner(&s)))
}

#[tauri::command]
fn use_default_folder(state: State<'_, Shared>) -> ClipListDto {
    let mut s = state.lock();
    set_dir(&mut s, storage::default_clips_folder());
    list_clips_inner(&s)
}

/// Files or folders dropped onto the window.
#[tauri::command]
fn add_dropped(paths: Vec<String>, state: State<'_, Shared>) -> ClipListDto {
    let mut s = state.lock();
    for p in paths.into_iter().map(PathBuf::from) {
        if p.is_dir() {
            set_dir(&mut s, p);
        } else if is_clip(&p) && !s.extra_clips.contains(&p) {
            s.extra_clips.push(p);
        }
    }
    list_clips_inner(&s)
}

fn to_resources(map: &BTreeMap<String, ResourceInfo>) -> Vec<ResourceDto> {
    map.iter()
        .map(|(name, i)| ResourceDto { name: name.clone(), kind: i.kind().label(), files: i.files, map_files: i.map_files })
        .collect()
}

#[tauri::command]
async fn scan_clips(paths: Vec<String>, state: State<'_, Shared>) -> Res<Vec<ScanDto>> {
    use rayon::prelude::*;
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let mut out = Vec::with_capacity(paths.len());
    let mut todo = Vec::new();
    {
        let s = state.lock();
        for p in paths {
            let meta = std::fs::metadata(&p).ok();
            let key = (meta.as_ref().map(|m| m.len()).unwrap_or(0), meta.and_then(|m| m.modified().ok()));
            match s.scan_cache.get(&p) {
                Some((size, mt, map)) if (*size, *mt) == key => {
                    out.push(ScanDto { path: p.display().to_string(), resources: to_resources(map), error: None })
                }
                _ => todo.push((p, key)),
            }
        }
    }
    let scanned: Vec<_> = tauri::async_runtime::spawn_blocking(move || {
        todo.into_par_iter().with_max_len(1).map(|(p, key)| (engine::scan_file(&p), p, key)).collect::<Vec<_>>()
    })
    .await
    .map_err(|e| e.to_string())?;
    let mut s = state.lock();
    for (r, p, key) in scanned {
        match r {
            Ok(map) => {
                out.push(ScanDto { path: p.display().to_string(), resources: to_resources(&map), error: None });
                s.scan_cache.insert(p, (key.0, key.1, map));
            }
            Err(e) => out.push(ScanDto { path: p.display().to_string(), resources: vec![], error: Some(e.to_string()) }),
        }
    }
    Ok(out)
}

/// For each resource name: is it removed by the current list?
#[tauri::command]
fn coverage(names: Vec<String>, state: State<'_, Shared>) -> Vec<Coverage> {
    let s = state.lock();
    let ci = s.settings.case_insensitive;
    let single: Vec<Option<Matcher>> = s.blocked.iter().map(|b| Matcher::new(std::slice::from_ref(b), ci).ok()).collect();
    names
        .iter()
        .map(|n| {
            let exact = s.blocked.iter().any(|b| if ci { b.eq_ignore_ascii_case(n) } else { b == n });
            let rule = s
                .blocked
                .iter()
                .zip(&single)
                .find(|(_, m)| m.as_ref().is_some_and(|m| !m.find(n.as_bytes()).is_empty()))
                .map(|(b, _)| b.clone());
            Coverage { covered: exact || rule.is_some(), exact, rule: if exact { None } else { rule } }
        })
        .collect()
}

fn add_names(s: &mut Inner, names: impl IntoIterator<Item = String>) -> ListChange {
    let mut added = 0;
    let mut errors = Vec::new();
    for name in names {
        let name = name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        if let Err(e) = engine::validate_pattern(&name) {
            errors.push(format!("\"{name}\": {e}"));
            continue;
        }
        if s.blocked.iter().any(|b| b.eq_ignore_ascii_case(&name)) {
            continue;
        }
        s.blocked.push(name);
        added += 1;
    }
    if added > 0 {
        if let Err(e) = s.save_blocked() {
            errors.push(e);
        }
    }
    ListChange { blocked: s.blocked.clone(), added, errors }
}

#[tauri::command]
fn add_rules(names: Vec<String>, state: State<'_, Shared>) -> ListChange {
    let split = names
        .into_iter()
        .flat_map(|n| n.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).map(String::from).collect::<Vec<_>>());
    add_names(&mut state.lock(), split)
}

#[tauri::command]
fn remove_rules(names: Vec<String>, state: State<'_, Shared>) -> Res<Vec<String>> {
    let mut s = state.lock();
    s.blocked.retain(|b| !names.iter().any(|n| n == b));
    s.save_blocked()?;
    Ok(s.blocked.clone())
}

#[tauri::command]
fn clear_rules(state: State<'_, Shared>) -> Res<Vec<String>> {
    let mut s = state.lock();
    s.blocked.clear();
    s.save_blocked()?;
    Ok(vec![])
}

#[tauri::command]
async fn import_rules(window: WebviewWindow, state: State<'_, Shared>) -> Res<Option<ListChange>> {
    let Some(file) = rfd::FileDialog::new()
        .set_title("Import a list of resources to remove")
        .add_filter("Resource list", &["dat", "json", "txt"])
        .add_filter("All files", &["*"])
        .set_parent(&window)
        .pick_file()
    else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    Ok(Some(add_names(&mut state.lock(), storage::parse_resource_list(&text))))
}

#[tauri::command]
async fn export_rules(window: WebviewWindow, state: State<'_, Shared>) -> Res<Option<String>> {
    let Some(file) = rfd::FileDialog::new()
        .set_title("Export the removal list")
        .set_file_name("blocked_resources.dat")
        .add_filter("clip2load list", &["dat"])
        .add_filter("Text list", &["txt"])
        .set_parent(&window)
        .save_file()
    else {
        return Ok(None);
    };
    let list = state.lock().blocked.clone();
    if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) {
        std::fs::write(&file, list.join("\r\n")).map_err(|e| e.to_string())?;
    } else {
        storage::save_blocked(&file, &list).map_err(|e| e.to_string())?;
    }
    Ok(Some(file.display().to_string()))
}

#[tauri::command]
fn save_settings(settings: SettingsIn, state: State<'_, Shared>) {
    let mut s = state.lock();
    s.settings.case_insensitive = settings.case_insensitive;
    s.settings.mode = if settings.text_fill { PatchMode::Replace } else { PatchMode::ZeroFill };
    let r = settings.replacement.trim();
    s.settings.replacement = if r.is_empty() { "REMOVED".into() } else { r.to_string() };
    s.save_settings();
}

#[tauri::command]
async fn patch(paths: Vec<String>, dry_run: bool, app: AppHandle, state: State<'_, Shared>) -> Res<PatchDto> {
    let (patterns, opts, backups) = {
        let mut s = state.lock();
        if s.busy {
            return Err("Another job is still running".into());
        }
        s.busy = true;
        let opts = PatchOptions {
            mode: s.settings.mode,
            replacement: s.settings.replacement.clone(),
            case_insensitive: s.settings.case_insensitive,
            dry_run,
        };
        (s.blocked.clone(), opts, s.paths.backups.clone())
    };
    let files: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let emitter = app.clone();
    let r = tauri::async_runtime::spawn_blocking(move || {
        let on_event = |ev: BatchEvent| match ev {
            BatchEvent::Started { total } => {
                let _ = emitter.emit("patch-started", total);
            }
            BatchEvent::FileDone { done, total, result } => {
                let _ = emitter.emit("patch-progress", Progress { done, total, file: result.into() });
            }
        };
        engine::run_batch(&files, &patterns, &opts, &backups, &on_event)
    })
    .await;
    state.lock().busy = false;
    let (sum, results) = r.map_err(|e| e.to_string())??;
    Ok(PatchDto {
        total: sum.total,
        dry_run: sum.dry_run,
        processed: sum.processed,
        patched: sum.patched,
        total_patches: sum.total_patches,
        errors: sum.errors,
        millis: sum.millis as u64,
        backup_dir: sum.backup_dir.map(|p| p.display().to_string()),
        files: results.iter().map(FileDto::from).collect(),
    })
}

#[tauri::command]
fn list_backups(state: State<'_, Shared>) -> Vec<BackupSessionDto> {
    let root = state.lock().paths.backups.clone();
    engine::list_backups(&root)
        .into_iter()
        .map(|b| BackupSessionDto {
            name: b.name,
            dir: b.dir.display().to_string(),
            total_bytes: b.total_bytes,
            files: b
                .files
                .into_iter()
                .map(|f| BackupFileDto {
                    backup_path: f.backup_path.display().to_string(),
                    file_name: f.file_name,
                    original_path: f.original_path.map(|p| p.display().to_string()),
                    size: f.size,
                })
                .collect(),
        })
        .collect()
}

#[tauri::command]
async fn restore(files: Vec<BackupFileDto>, state: State<'_, Shared>) -> Res<Vec<RestoreDto>> {
    let fallback = state.lock().clips_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        files
            .into_iter()
            .map(|f| {
                let bf = BackupFile {
                    backup_path: f.backup_path.into(),
                    file_name: f.file_name.clone(),
                    original_path: f.original_path.map(PathBuf::from),
                    size: f.size,
                };
                match engine::restore_backup(&bf, &fallback) {
                    Ok(t) => RestoreDto { file: f.file_name, target: Some(t.display().to_string()), error: None },
                    Err(e) => RestoreDto { file: f.file_name, target: None, error: Some(e.to_string()) },
                }
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Open a folder (or a file's folder, with the file selected) in Explorer.
#[tauri::command]
fn reveal(path: String) {
    let p = PathBuf::from(&path);
    let mut cmd = std::process::Command::new("explorer");
    if p.is_file() {
        cmd.arg(format!("/select,{}", p.display()));
    } else {
        let _ = std::fs::create_dir_all(&p);
        cmd.arg(&p);
    }
    let _ = cmd.spawn();
}

/// Open one of the fixed credit links in the default browser.
#[tauri::command]
fn open_link(target: String) {
    let url = match target.as_str() {
        "frostcloud" => "https://thefrostcloud.com",
        "original" => "https://github.com/Frostcloud-Development/clip2load-repository",
        _ => return,
    };
    let _ = std::process::Command::new("explorer").arg(url).spawn();
}

pub fn run() -> tauri::Result<()> {
    let paths = AppPaths::detect();
    let settings = storage::load_settings(&paths.settings_file());
    let clips_dir = settings.clips_folder.clone().unwrap_or_else(storage::default_clips_folder);
    let blocked = storage::load_blocked(&paths.resources_file()).ok().flatten().unwrap_or_default();
    let inner = Inner {
        paths,
        settings,
        clips_dir,
        extra_clips: vec![],
        blocked,
        scan_cache: HashMap::new(),
        busy: false,
    };
    tauri::Builder::default()
        .manage(Shared(Mutex::new(inner)))
        .setup(|app| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_title(&format!("clip2load {}", crate::VERSION));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            init,
            list_clips,
            choose_folder,
            use_default_folder,
            add_dropped,
            scan_clips,
            coverage,
            add_rules,
            remove_rules,
            clear_rules,
            import_rules,
            export_rules,
            save_settings,
            patch,
            list_backups,
            restore,
            reveal,
            open_link
        ])
        .run(tauri::generate_context!())
}
