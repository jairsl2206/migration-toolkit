use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::migrator::MigrationConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedConfig {
    pub src: Option<String>,
    pub dst: Option<String>,
    pub log_path: Option<String>,
    pub filelist_path: Option<String>,
    pub skipfile_path: Option<String>,
    pub dry_run: Option<bool>,
    pub verify_sha256: Option<bool>,
    pub max_retries: Option<u32>,
    pub min_free_gb: Option<u64>,
    pub retry_delay_secs: Option<u64>,
    pub copy_timeout_secs: Option<u64>,
    pub materialize_timeout_secs: Option<u64>,
    pub parallel_jobs: Option<usize>,
}

impl Default for SavedConfig {
    fn default() -> Self {
        Self {
            src: None,
            dst: None,
            log_path: None,
            filelist_path: None,
            skipfile_path: None,
            dry_run: None,
            verify_sha256: None,
            max_retries: None,
            min_free_gb: None,
            retry_delay_secs: None,
            copy_timeout_secs: None,
            materialize_timeout_secs: None,
            parallel_jobs: None,
        }
    }
}

pub fn save_from_migration(config: &MigrationConfig) {
    let saved = SavedConfig {
        src: Some(config.src.to_string_lossy().to_string()),
        dst: Some(config.dst.to_string_lossy().to_string()),
        log_path: Some(config.log_path.to_string_lossy().to_string()),
        filelist_path: Some(config.filelist_path.to_string_lossy().to_string()),
        skipfile_path: config.skipfile_path.as_ref().map(|p| p.to_string_lossy().to_string()),
        dry_run: Some(config.dry_run),
        verify_sha256: Some(config.verify_sha256),
        max_retries: Some(config.max_retries),
        min_free_gb: Some(config.min_free_gb),
        retry_delay_secs: Some(config.retry_delay_secs),
        copy_timeout_secs: Some(config.copy_timeout_secs),
        materialize_timeout_secs: Some(config.materialize_timeout_secs),
        parallel_jobs: Some(config.parallel_jobs),
    };
    save(&saved);
}

#[allow(dead_code)]
pub fn load_saved() -> Option<SavedConfig> {
    let path = config_path()?;
    if !path.exists() {
        return None;
    }
    let content = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&content).ok()
}

fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("mig"))
}

fn config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("config.json"))
}

fn save(config: &SavedConfig) {
    let Some(dir) = config_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let Some(path) = config_path() else { return };
    if let Ok(json) = serde_json::to_string_pretty(config) {
        let _ = std::fs::write(&path, json);
    }
}
