use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Declarative TOML add-on profile describing a vehicle / ECU family.
///
/// Users and app builders can drop new `.toml` files into `./addons/` or
/// `~/.config/openport2/addons/` to support new vehicles without recompiling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativeAddonProfile {
    pub id: String,
    pub name: String,
    pub make: String,
    pub description: String,
    pub protocol: String,
    pub baud: u32,
    #[serde(default)]
    pub tx_id: Option<u32>,
    #[serde(default)]
    pub rx_id: Option<u32>,
    #[serde(default)]
    pub extended_29bit: bool,
    #[serde(default)]
    pub min_flash_vbatt_mv: Option<u32>,
    #[serde(default)]
    pub dids: BTreeMap<String, String>,
    #[serde(default)]
    pub rom_regions: Vec<RomRegion>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RomRegion {
    pub name: String,
    pub start_address: u32,
    pub length: usize,
}

/// Discovered external executable add-on (`openport2-<name>` on PATH or plugins dir).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPlugin {
    pub id: String,
    pub executable: PathBuf,
}

/// Load all declarative `.toml` add-on profiles from the supplied search directories.
pub fn load_declarative_profiles(dirs: &[PathBuf]) -> Vec<(PathBuf, DeclarativeAddonProfile)> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(profile) = toml::from_str::<DeclarativeAddonProfile>(&text) {
                    out.push((path, profile));
                }
            }
        }
    }
    out
}

/// Default search directories for declarative TOML profiles.
pub fn default_addon_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("addons")];
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        dirs.push(Path::new(&home).join(".config").join("openport2").join("addons"));
    }
    dirs
}

/// Discover Git-style external plugin binaries (`openport2-<name>` or `openport2-<name>.exe`).
pub fn discover_external_plugins() -> Vec<ExternalPlugin> {
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        search_dirs.push(
            Path::new(&home)
                .join(".config")
                .join("openport2")
                .join("plugins"),
        );
    }
    if let Ok(path_var) = std::env::var("PATH") {
        search_dirs.extend(std::env::split_paths(&path_var));
    }

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dir in search_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let stem = fname.strip_suffix(".exe").unwrap_or(fname);
            if let Some(addon_name) = stem.strip_prefix("openport2-") {
                if !addon_name.is_empty() && seen.insert(addon_name.to_string()) {
                    out.push(ExternalPlugin {
                        id: addon_name.to_string(),
                        executable: path,
                    });
                }
            }
        }
    }
    out
}
