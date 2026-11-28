//! Persistent state. `storage/blocked_resources.dat` keeps the exact JSON layout of
//! the original app (`savedDate`, `version`, `blockedResources`), so an existing
//! list is picked up when this exe is placed in the old clip2load folder.

use crate::engine::PatchMode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResourceStorageData {
    #[serde(default)]
    saved_date: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    blocked_resources: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub clips_folder: Option<PathBuf>,
    pub case_insensitive: bool,
    pub mode: PatchMode,
    pub replacement: String,
    pub dry_run: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            clips_folder: None,
            case_insensitive: false,
            mode: PatchMode::ZeroFill,
            replacement: "REMOVED".into(),
            dry_run: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppPaths {
    pub storage: PathBuf,
    pub backups: PathBuf,
}

impl AppPaths {
    /// Data lives next to the executable, like the original (portable).
    pub fn detect() -> Self {
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        Self { storage: base.join("storage"), backups: base.join("backups") }
    }
    pub fn resources_file(&self) -> PathBuf {
        self.storage.join("blocked_resources.dat")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.storage.join("settings.json")
    }
}

pub fn default_clips_folder() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local")).unwrap_or_default()
    });
    local.join("Rockstar Games").join("GTA V").join("videos").join("clips")
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

/// Parse either the original JSON `.dat` format or a plain text list (one per line).
pub fn parse_resource_list(text: &str) -> Vec<String> {
    let text = strip_bom(text);
    if let Ok(d) = serde_json::from_str::<ResourceStorageData>(text) {
        return d.blocked_resources;
    }
    if let Ok(v) = serde_json::from_str::<Vec<String>>(text) {
        return v;
    }
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//"))
        .map(String::from)
        .collect()
}

pub fn load_blocked(path: &Path) -> io::Result<Option<Vec<String>>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(parse_resource_list(&s))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn save_blocked(path: &Path, list: &[String]) -> io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let data = ResourceStorageData {
        saved_date: chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false),
        version: "1.0".into(),
        blocked_resources: list.to_vec(),
    };
    fs::write(path, serde_json::to_string_pretty(&data).map_err(io::Error::other)?)
}

pub fn load_settings(path: &Path) -> Settings {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(strip_bom(&s)).ok())
        .unwrap_or_default()
}

pub fn save_settings(path: &Path, s: &Settings) -> io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(path, serde_json::to_string_pretty(s).map_err(io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_original_format() {
        let s = "\u{feff}{\r\n  \"savedDate\": \"2026-11-28T02:42:29.1429547+01:00\",\r\n  \"version\": \"1.0\",\r\n  \"blockedResources\": [\r\n    \"26vespuccifd_int_rsm*\",\r\n    \"apollo_hood\"\r\n  ]\r\n}";
        assert_eq!(parse_resource_list(s), vec!["26vespuccifd_int_rsm*", "apollo_hood"]);
        assert_eq!(parse_resource_list("a\n\n# c\nb\n"), vec!["a", "b"]);
    }
}
