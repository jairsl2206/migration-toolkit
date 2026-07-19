use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use chrono::Local;
use log::{error, info, warn};
use sha2::{Digest, Sha256};

use crate::error::{self, Result};
use crate::filelist;
use crate::sysutil;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ProgressEvent {
    Log(String),
    FileOk {
        path: String,
        size: u64,
    },
    FileFail {
        path: String,
    },
    Progress {
        total: usize,
        ok: usize,
        failed: usize,
        skipped: usize,
    },
    Done {
        total: usize,
        ok: usize,
        failed: usize,
        skipped: usize,
    },
    Cancelled {
        total: usize,
        ok: usize,
        failed: usize,
        skipped: usize,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyResult {
    Ok,
    Skipped,
    Failed,
}

#[derive(Clone)]
pub struct MigrationConfig {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub log_path: PathBuf,
    pub filelist_path: PathBuf,
    pub skipfile_path: Option<PathBuf>,
    pub dry_run: bool,
    pub max_retries: u32,
    pub min_free_gb: u64,
    pub verify_sha256: bool,
    pub retry_delay_secs: u64,
    pub force_filelist: bool,
    pub copy_timeout_secs: u64,
    pub materialize_timeout_secs: u64,
    pub parallel_jobs: usize,
}

struct MigrationState {
    total: usize,
    progress: usize,
    ok: usize,
    failed: usize,
    skipped: usize,
    completed_set: HashSet<String>,
    log_writer: Option<fs::File>,
}

impl MigrationState {
    fn new(log_path: &Path) -> Result<Self> {
        let log_dir = log_path.parent().unwrap_or_else(|| Path::new("."));
        sysutil::create_dir_all(log_dir)?;

        let completed_set = load_completed_set(log_path)?;

        let log_writer = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|e| error::io_err(log_path, e))?;

        Ok(Self {
            total: 0,
            progress: 0,
            ok: 0,
            failed: 0,
            skipped: 0,
            completed_set,
            log_writer: Some(log_writer),
        })
    }

    fn log_ok(&mut self, rel: &str, size: u64) -> Result<()> {
        let line = format!("OK {} ({}B)\n", rel, size);
        if let Some(ref mut w) = self.log_writer {
            w.write_all(line.as_bytes())
                .map_err(|e| error::Error::Generic(format!("log write failed: {e}")))?;
            w.flush()
                .map_err(|e| error::Error::Generic(format!("log flush failed: {e}")))?;
        }
        self.completed_set.insert(rel.to_string());
        Ok(())
    }

    fn is_done(&self, rel: &str) -> bool {
        self.completed_set.contains(rel)
    }
}

pub fn load_completed_set(log_path: &Path) -> Result<HashSet<String>> {
    let mut set = HashSet::new();
    let f = match fs::File::open(log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(set),
        Err(e) => return Err(error::io_err(log_path, e)),
    };
    let reader = BufReader::new(f);
    for line in reader.lines() {
        let line = line.map_err(|e| error::io_err(log_path, e))?;
        if let Some(rest) = line.strip_prefix("OK ") {
            if let Some(path_part) = rest.rsplit_once(" (") {
                set.insert(path_part.0.to_string());
            }
        }
    }
    Ok(set)
}

fn format_ts() -> String {
    Local::now().format("%H:%M:%S").to_string()
}



pub fn run_migration_with_events(
    config: &MigrationConfig,
    event_tx: Option<mpsc::Sender<ProgressEvent>>,
) -> Result<()> {
    run_migration_with_cancel(config, event_tx, None)
}

pub fn run_migration_with_cancel(
    config: &MigrationConfig,
    event_tx: Option<mpsc::Sender<ProgressEvent>>,
    cancel_flag: Option<Arc<AtomicBool>>,
) -> Result<()> {
    let is_cancelled = || {
        cancel_flag
            .as_ref()
            .map(|f| f.load(Ordering::Relaxed))
            .unwrap_or(false)
    };

    let emit = |ev: ProgressEvent| {
        if let Some(ref tx) = event_tx {
            let _ = tx.send(ev);
        }
    };

    let skip_patterns = match &config.skipfile_path {
        Some(p) if p.exists() => {
            let pats = filelist::load_skip_patterns(p)?;
            let msg = format!("Loaded {} skip patterns from {}", pats.len(), p.display());
            info!("{}", msg);
            emit(ProgressEvent::Log(msg));
            pats
        }
        _ => HashSet::new(),
    };

    let (files, total) = if config.filelist_path.exists() && !config.force_filelist {
        let files = filelist::load(&config.filelist_path)?;
        let total = files.len();
        let msg = format!("Using existing file list: {} files", total);
        info!("{}", msg);
        emit(ProgressEvent::Log(msg));
        (files, total)
    } else {
        let total = filelist::generate_streaming(&config.src, &config.filelist_path, &skip_patterns)?;
        let msg = format!(
            "Generated file list: {} files → {}",
            total,
            config.filelist_path.display()
        );
        info!("{}", msg);
        emit(ProgressEvent::Log(msg));
        let files = filelist::load(&config.filelist_path)?;
        (files, total)
    };

    let mut state = MigrationState::new(&config.log_path)?;

    macro_rules! slog {
        ($($arg:tt)*) => {
            let msg = format!($($arg)*);
            info!("{}", msg);
            if let Some(ref mut w) = state.log_writer {
                let _ = w.write_all(format!("[{}] {}\n", format_ts(), msg).as_bytes());
                let _ = w.flush();
            }
            emit(ProgressEvent::Log(msg));
        };
    }

    state.total = total;

    slog!("=============================================");
    slog!("Migration started");
    slog!("Source: {}", config.src.display());
    slog!("Dest:   {}", config.dst.display());
    slog!("Dry run: {}", config.dry_run);
    slog!("Verify SHA256: {}", config.verify_sha256);
    slog!("Max retries: {}", config.max_retries);
    slog!("Min free: {} GB", config.min_free_gb);
    slog!("=============================================");

    sysutil::create_dir_all(&config.dst)?;

    let start_time = std::time::Instant::now();

    if config.parallel_jobs > 1 {
        let files_arc = Arc::new(files);
        let config_arc = Arc::new(config.clone());
        let state_mutex = Arc::new(std::sync::Mutex::new(state));
        let event_tx = event_tx.clone();
        let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let index = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let total = total;

        let num_workers = config.parallel_jobs.min(total);
        let mut handles = Vec::new();

        for _ in 0..num_workers {
            let files = Arc::clone(&files_arc);
            let config = Arc::clone(&config_arc);
            let state_lock = Arc::clone(&state_mutex);
            let tx = event_tx.clone();
            let cancel = Arc::clone(&cancel);
            let idx = Arc::clone(&index);

            handles.push(std::thread::spawn(move || {
                loop {
                    if cancel.load(Ordering::Relaxed) { break; }
                    let i = idx.fetch_add(1, Ordering::Relaxed);
                    if i >= total { break; }

                    let src_path = &files[i];
                    let rel = match src_path.strip_prefix(&config.src) {
                        Ok(r) => r.to_string_lossy().to_string(),
                        Err(_) => {
                            let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("WARN: Skipping file outside source: {}", src_path.display()))));
                            if let Ok(mut s) = state_lock.lock() { s.skipped += 1; }
                            continue;
                        }
                    };

                    {
                        let mut s = state_lock.lock().unwrap();
                        if s.is_done(&rel) {
                            s.skipped += 1;
                            s.progress = i + 1;
                            continue;
                        }
                        s.progress = i + 1;
                    }

                    let dst = config.dst.join(&rel);
                    if let Some(parent) = dst.parent() {
                        if !parent.exists() {
                            if let Err(e) = sysutil::create_dir_all(parent) {
                                let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Dir create failed {}: {e}", parent.display()))));
                                if let Ok(mut s) = state_lock.lock() { s.failed += 1; }
                                continue;
                            }
                        }
                    }

                    if config.dry_run {
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("DRYRUN: {rel}"))));
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::FileOk { path: rel.to_string(), size: 0 }));
                        if let Ok(mut s) = state_lock.lock() { s.ok += 1; }
                        continue;
                    }

                    let src_size = match sysutil::file_size(src_path) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Size read failed {rel}: {e}"))));
                            if let Ok(mut s) = state_lock.lock() { s.failed += 1; }
                            continue;
                        }
                    };

                    if sysutil::is_cloud_only(src_path) {
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Materializing: {rel}"))));
                        if let Err(e) = sysutil::materialize_file(src_path, config.materialize_timeout_secs) {
                            let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Materialize failed {rel}: {e}"))));
                            if let Ok(mut s) = state_lock.lock() { s.failed += 1; }
                            continue;
                        }
                    }

                    let mut copied = false;
                    for attempt in 1..=config.max_retries {
                        if cancel.load(Ordering::Relaxed) { break; }
                        match sysutil::copy_file_with_timeout(src_path, &dst, config.copy_timeout_secs, Some(Arc::clone(&cancel))) {
                            Ok(_) => {
                                let dst_size = match sysutil::file_size(&dst) {
                                    Ok(s) => s, Err(_) => 0,
                                };
                                if src_size != dst_size {
                                    let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Size mismatch: {rel} (src={src_size} dst={dst_size})"))));
                                    let _ = sysutil::remove_file(&dst);
                                    if attempt < config.max_retries {
                                        std::thread::sleep(Duration::from_secs(config.retry_delay_secs));
                                        continue;
                                    }
                                } else {
                                    if config.verify_sha256 {
                                        if let Err(e) = verify_sha256(src_path, &dst, &rel) {
                                            let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("SHA256 mismatch {rel}: {e}"))));
                                            let _ = sysutil::remove_file(&dst);
                                            if attempt < config.max_retries {
                                                std::thread::sleep(Duration::from_secs(config.retry_delay_secs));
                                                continue;
                                            }
                                        } else { copied = true; break; }
                                    } else { copied = true; break; }
                                }
                            }
                            Err(e) => {
                                let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("Copy failed {rel}: {e}"))));
                                let _ = sysutil::remove_file(&dst);
                                if attempt < config.max_retries {
                                    if sysutil::is_cloud_only(src_path) {
                                        let _ = sysutil::materialize_file(src_path, config.materialize_timeout_secs);
                                    }
                                    std::thread::sleep(Duration::from_secs(config.retry_delay_secs));
                                }
                            }
                        }
                    }

                    if copied {
                        let dst_size = sysutil::file_size(&dst).unwrap_or(0);
                        {
                            let mut s = state_lock.lock().unwrap();
                            let _ = s.log_ok(&rel, dst_size);
                            s.ok += 1;
                        }
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("OK {rel} ({dst_size}B)"))));
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::FileOk { path: rel.to_string(), size: dst_size }));
                    } else {
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::Log(format!("FAILED after {} attempts: {rel}", config.max_retries))));
                        let _ = tx.as_ref().map(|t| t.send(ProgressEvent::FileFail { path: rel.to_string() }));
                        if let Ok(mut s) = state_lock.lock() { s.failed += 1; }
                    }
                }
            }));
        }

        for h in handles {
            let _ = h.join();
        }

        let final_state = state_mutex.lock().unwrap();
        emit(ProgressEvent::Done {
            total,
            ok: final_state.ok,
            failed: final_state.failed,
            skipped: final_state.skipped,
        });
        let final_ok = final_state.ok;
        let final_fail = final_state.failed;
        let final_skip = final_state.skipped;
        drop(final_state);

        info!("=============================================");
        info!("Migration complete!");
        info!("Total: {} | Copied: {} | Failed: {} | Skipped: {}", total, final_ok, final_fail, final_skip);
        info!("Duration: {:.1}s", start_time.elapsed().as_secs_f64());
        info!("=============================================");

        return Ok(());
    }

    for (i, src_path) in files.iter().enumerate() {
        if is_cancelled() {
            slog!("Cancelled by user at {}/{} files", i, total);
            emit(ProgressEvent::Cancelled {
                total: state.total,
                ok: state.ok,
                failed: state.failed,
                skipped: state.skipped,
            });
            return Ok(());
        }

        state.progress = i + 1;

        let rel = match src_path.strip_prefix(&config.src) {
            Ok(r) => r.to_string_lossy().to_string(),
            Err(_) => {
                let msg = format!("Skipping file outside source tree: {}", src_path.display());
                warn!("{}", msg);
                emit(ProgressEvent::Log(format!("WARN: {}", msg)));
                state.skipped += 1;
                continue;
            }
        };

        if i % 10 == 0 && i > 0 {
            loop {
                match sysutil::disk_free_gb(&config.dst) {
                    Ok(free) => {
                        if free < config.min_free_gb {
                            let msg = format!(
                                "Low disk space: {free}GB free (threshold: {}GB). Waiting 60s...",
                                config.min_free_gb
                            );
                            warn!("{}", msg);
                            emit(ProgressEvent::Log(format!("WARN: {}", msg)));
                            std::thread::sleep(Duration::from_secs(60));
                        } else {
                            break;
                        }
                    }
                    Err(e) => {
                        warn!("Could not check disk space: {e}. Continuing...");
                        break;
                    }
                }
            }
        }

        if i % 50 == 0 {
            let elapsed = start_time.elapsed().as_secs_f64();
            let eta = if state.ok > 0 {
                let rate = state.ok as f64 / elapsed;
                let remaining = (state.total - state.ok - state.skipped) as f64 / rate;
                format!(" | ETA: {:.0}s", remaining)
            } else {
                String::new()
            };
            let msg = format!(
                "Progress: {}/{} (OK={} FAIL={} SKIP={}){}",
                state.progress, state.total, state.ok, state.failed, state.skipped, eta
            );
            info!("{}", msg);
            emit(ProgressEvent::Progress {
                total: state.total,
                ok: state.ok,
                failed: state.failed,
                skipped: state.skipped,
            });
        }

        let result = copy_one(config, src_path, &rel, &mut state, &emit, cancel_flag.clone());
        match result {
            CopyResult::Ok => state.ok += 1,
            CopyResult::Skipped => state.skipped += 1,
            CopyResult::Failed => state.failed += 1,
        }
    }

    slog!("=============================================");
    slog!("Migration complete!");
    slog!(
        "Total: {} | Copied: {} | Failed: {} | Skipped: {}",
        state.total, state.ok, state.failed, state.skipped
    );
    slog!(
        "Duration: {:.1}s",
        start_time.elapsed().as_secs_f64()
    );
    slog!("=============================================");

    emit(ProgressEvent::Done {
        total: state.total,
        ok: state.ok,
        failed: state.failed,
        skipped: state.skipped,
    });

    Ok(())
}

fn copy_one(
    config: &MigrationConfig,
    src: &Path,
    rel: &str,
    state: &mut MigrationState,
    emit: &impl Fn(ProgressEvent),
    cancel_flag: Option<Arc<AtomicBool>>,
) -> CopyResult {
    if state.is_done(rel) {
        return CopyResult::Skipped;
    }

    let dst = config.dst.join(rel);
    if let Some(parent) = dst.parent() {
        if !parent.exists() {
            if let Err(e) = sysutil::create_dir_all(parent) {
                error!("Failed to create dir {}: {e}", parent.display());
                return CopyResult::Failed;
            }
        }
    }

    if config.dry_run {
        let msg = format!("DRYRUN: {rel}");
        info!("{}", msg);
        emit(ProgressEvent::Log(msg));
        emit(ProgressEvent::FileOk {
            path: rel.to_string(),
            size: 0,
        });
        return CopyResult::Ok;
    }

    let src_size = match sysutil::file_size(src) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("Size read failed for {rel}: {e}");
            error!("{}", msg);
            emit(ProgressEvent::Log(msg));
            return CopyResult::Failed;
        }
    };

    if sysutil::is_cloud_only(src) {
        let msg = format!("Materializing cloud-only file: {rel}");
        info!("{}", msg);
        emit(ProgressEvent::Log(msg));
        if let Err(e) = sysutil::materialize_file(src, config.materialize_timeout_secs) {
            let msg = format!("Materialize failed for {rel}: {e}");
            error!("{}", msg);
            emit(ProgressEvent::Log(msg));
            return CopyResult::Failed;
        }
    }

    for attempt in 1..=config.max_retries {
        match sysutil::copy_file_with_timeout(
            src,
            &dst,
            config.copy_timeout_secs,
            cancel_flag.clone(),
        ) {
            Ok(_) => {
                let dst_size = match sysutil::file_size(&dst) {
                    Ok(s) => s,
                    Err(e) => {
                        let msg = format!("Dst size read failed for {rel}: {e}");
                        error!("{}", msg);
                        emit(ProgressEvent::Log(msg));
                        let _ = sysutil::remove_file(&dst);
                        if attempt < config.max_retries {
                            let delay = Duration::from_secs(config.retry_delay_secs);
                            warn!("Retry {attempt}/{} in {}s: {rel}", config.max_retries, delay.as_secs());
                            std::thread::sleep(delay);
                            continue;
                        }
                        return CopyResult::Failed;
                    }
                };

                if src_size != dst_size {
                    let msg = format!("Size mismatch: {rel} (src={src_size} dst={dst_size})");
                    error!("{}", msg);
                    emit(ProgressEvent::Log(msg));
                    let _ = sysutil::remove_file(&dst);
                    if attempt < config.max_retries {
                        let delay = Duration::from_secs(config.retry_delay_secs);
                        warn!("Retry {attempt}/{} in {}s: {rel}", config.max_retries, delay.as_secs());
                        std::thread::sleep(delay);
                        continue;
                    }
                    return CopyResult::Failed;
                }

                if config.verify_sha256 {
                    if let Err(e) = verify_sha256(src, &dst, rel) {
                        let msg = format!("SHA256 mismatch: {rel}: {e}");
                        error!("{}", msg);
                        emit(ProgressEvent::Log(msg));
                        let _ = sysutil::remove_file(&dst);
                        if attempt < config.max_retries {
                            let delay = Duration::from_secs(config.retry_delay_secs);
                            warn!("Retry {attempt}/{} in {}s: {rel}", config.max_retries, delay.as_secs());
                            std::thread::sleep(delay);
                            continue;
                        }
                        return CopyResult::Failed;
                    }
                }

                if let Err(e) = state.log_ok(rel, dst_size) {
                    error!("Failed to log OK for {rel}: {e}");
                }
                let msg = format!("OK {rel} ({dst_size}B)");
                info!("{}", msg);
                emit(ProgressEvent::Log(msg));
                emit(ProgressEvent::FileOk {
                    path: rel.to_string(),
                    size: dst_size,
                });
                return CopyResult::Ok;
            }
            Err(e) => {
                let msg = format!("Copy failed {rel}: {e}");
                error!("{}", msg);
                emit(ProgressEvent::Log(msg));
                let _ = sysutil::remove_file(&dst);
                if attempt < config.max_retries {
                    if sysutil::is_cloud_only(src) {
                        let retry_msg = format!("Re-materializing before retry: {rel}");
                        info!("{}", retry_msg);
                        emit(ProgressEvent::Log(retry_msg));
                        if let Err(e2) = sysutil::materialize_file(src, config.materialize_timeout_secs) {
                            let fail_msg = format!("Re-materialize failed for {rel}: {e2}");
                            error!("{}", fail_msg);
                            emit(ProgressEvent::Log(fail_msg));
                            return CopyResult::Failed;
                        }
                    }
                    let delay = Duration::from_secs(config.retry_delay_secs);
                    warn!("Retry {attempt}/{} in {}s: {rel}", config.max_retries, delay.as_secs());
                    std::thread::sleep(delay);
                }
            }
        }
    }

    let msg = format!("FAILED after {} attempts: {rel}", config.max_retries);
    error!("{}", msg);
    emit(ProgressEvent::Log(msg));
    emit(ProgressEvent::FileFail {
        path: rel.to_string(),
    });
    CopyResult::Failed
}

pub fn verify_sha256_public(src: &Path, dst: &Path) -> Result<()> {
    verify_sha256(src, dst, "")
}

fn verify_sha256(src: &Path, dst: &Path, _rel: &str) -> Result<()> {
    let src_hash = sha256_file(src)?;
    let dst_hash = sha256_file(dst)?;
    if src_hash != dst_hash {
        return Err(error::Error::Generic(format!(
            "SHA256 mismatch: src={src_hash:x?} dst={dst_hash:x?}"
        )));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<Vec<u8>> {
    let mut file = fs::File::open(path).map_err(|e| error::io_err(path, e))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|e| error::io_err(path, e))?;
    Ok(hasher.finalize().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    fn make_config(src: &Path, dst: &Path, log: &Path, filelist: &Path) -> MigrationConfig {
        MigrationConfig {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
            log_path: log.to_path_buf(),
            filelist_path: filelist.to_path_buf(),
            skipfile_path: None,
            dry_run: false,
            max_retries: 2,
            min_free_gb: 0,
            verify_sha256: false,
            retry_delay_secs: 0,
            force_filelist: false,
            copy_timeout_secs: 30,
            materialize_timeout_secs: 30,
            parallel_jobs: 1,
        }
    }

    #[test]
    fn test_load_completed_set_empty_log() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("empty.log");
        let set = load_completed_set(&log_path).unwrap();
        assert!(set.is_empty());
    }

    #[test]
    fn test_load_completed_set_with_entries() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("migracion.log");
        {
            let mut f = std::fs::File::create(&log_path).unwrap();
            writeln!(f, "OK docs/file1.txt (1024B)").unwrap();
            writeln!(f, "Some other log line").unwrap();
            writeln!(f, "OK docs/file2.pdf (2048B)").unwrap();
            writeln!(f, "FAIL bad_file.txt").unwrap();
            writeln!(f, "OK docs/sub/file3.rs (512B)").unwrap();
        }
        let set = load_completed_set(&log_path).unwrap();
        assert_eq!(set.len(), 3);
        assert!(set.contains("docs/file1.txt"));
        assert!(set.contains("docs/file2.pdf"));
        assert!(set.contains("docs/sub/file3.rs"));
        assert!(!set.contains("bad_file.txt"));
    }

    #[test]
    fn test_migration_state_is_done() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("state.log");
        {
            let mut f = std::fs::File::create(&log_path).unwrap();
            writeln!(f, "OK done_file.txt (100B)").unwrap();
        }
        let state = MigrationState::new(&log_path).unwrap();
        assert!(state.is_done("done_file.txt"));
        assert!(!state.is_done("not_done.txt"));
    }

    #[test]
    fn test_format_ts_is_valid() {
        let ts = format_ts();
        assert_eq!(ts.len(), 8);
        assert!(ts.chars().filter(|&c| c == ':').count() == 2);
    }

    #[test]
    fn test_sha256_file_matches() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("hash_me.txt");
        let mut f = std::fs::File::create(&file_path).unwrap();
        f.write_all(b"hello world").unwrap();
        f.sync_all().unwrap();

        let expected = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
        let hash = sha256_file(&file_path).unwrap();
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, expected);
    }

    #[test]
    fn test_verify_sha256_match() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("src.txt");
        let dst = dir.path().join("dst.txt");
        std::fs::write(&src, b"same content").unwrap();
        std::fs::write(&dst, b"same content").unwrap();
        assert!(verify_sha256(&src, &dst, "").is_ok());
    }

    #[test]
    fn test_verify_sha256_mismatch() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("src.txt");
        let dst = dir.path().join("dst.txt");
        std::fs::write(&src, b"content A").unwrap();
        std::fs::write(&dst, b"content B").unwrap();
        assert!(verify_sha256(&src, &dst, "").is_err());
    }

    #[test]
    fn test_copy_one_dry_run() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("test.txt");
        std::fs::write(&src_file, b"test data").unwrap();

        let mut config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        config.dry_run = true;

        let mut state = MigrationState::new(&log_path).unwrap();
        let events: std::cell::RefCell<Vec<ProgressEvent>> = std::cell::RefCell::new(Vec::new());
        let emit = |ev: ProgressEvent| {
            events.borrow_mut().push(ev);
        };

        let result = copy_one(&config, &src_file, "test.txt", &mut state, &emit, None);
        assert_eq!(result, CopyResult::Ok);

        let events = events.borrow();
        assert!(events.iter().any(|e| matches!(e, ProgressEvent::FileOk { .. })));
        assert!(!dst_dir.join("test.txt").exists());
    }

    #[test]
    fn test_copy_one_real_copy() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("test.txt");
        std::fs::write(&src_file, b"hello world").unwrap();

        let config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        let mut state = MigrationState::new(&log_path).unwrap();

        let result = copy_one(&config, &src_file, "test.txt", &mut state, &|_| {}, None);
        assert_eq!(result, CopyResult::Ok);

        let dst_file = dst_dir.join("test.txt");
        assert!(dst_file.exists());
        assert_eq!(std::fs::read_to_string(&dst_file).unwrap(), "hello world");
        assert!(state.is_done("test.txt"));
    }

    #[test]
    fn test_copy_one_already_done() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("already.txt");
        std::fs::write(&src_file, b"data").unwrap();

        {
            let mut f = std::fs::File::create(&log_path).unwrap();
            writeln!(f, "OK already.txt (4B)").unwrap();
        }

        let config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        let mut state = MigrationState::new(&log_path).unwrap();

        let result = copy_one(&config, &src_file, "already.txt", &mut state, &|_| {}, None);
        assert_eq!(result, CopyResult::Skipped);
    }

    #[test]
    fn test_copy_one_nonexistent_source() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        let mut state = MigrationState::new(&log_path).unwrap();
        let nonexistent = src_dir.join("does_not_exist.txt");

        let result = copy_one(&config, &nonexistent, "does_not_exist.txt", &mut state, &|_| {}, None);
        assert_eq!(result, CopyResult::Failed);
    }

    #[test]
    fn test_copy_one_with_cancel() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("cancel_test.txt");
        std::fs::write(&src_file, b"some data").unwrap();

        let config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        let mut state = MigrationState::new(&log_path).unwrap();

        let cancel = Arc::new(AtomicBool::new(true));
        let result = copy_one(&config, &src_file, "cancel_test.txt", &mut state, &|_| {}, Some(cancel));
        assert_eq!(result, CopyResult::Failed);
    }

    #[test]
    fn test_copy_one_overwrites_existing() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let src_file = src_dir.join("emptysource.txt");
        std::fs::write(&src_file, b"").unwrap();

        let mut config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        config.max_retries = 1;

        let pre_existing = dst_dir.join("emptysource.txt");
        std::fs::write(&pre_existing, b"different content that will be overwritten").unwrap();

        let mut state = MigrationState::new(&log_path).unwrap();
        let result = copy_one(&config, &src_file, "emptysource.txt", &mut state, &|_| {}, None);
        assert_eq!(result, CopyResult::Ok);
        assert_eq!(std::fs::read_to_string(&pre_existing).unwrap(), "");
    }

    #[test]
    fn test_run_migration_with_events_dry_run() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"a").unwrap();
        std::fs::write(src_dir.join("b.txt"), b"bb").unwrap();

        let mut config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        config.dry_run = true;

        let (tx, rx) = mpsc::channel();
        run_migration_with_events(&config, Some(tx)).unwrap();

        let events: Vec<ProgressEvent> = rx.iter().collect();
        assert!(events.iter().any(|e| matches!(e, ProgressEvent::Done { .. })),
            "Migration should complete with Done event");
        let file_oks: Vec<_> = events.iter()
            .filter(|e| matches!(e, ProgressEvent::FileOk { .. }))
            .collect();
        assert_eq!(file_oks.len(), 2, "Both files should be processed");
    }

    #[test]
    fn test_run_migration_with_cancellation() {
        let dir = TempDir::new().unwrap();
        let src_dir = dir.path().join("source");
        let dst_dir = dir.path().join("dest");
        let log_path = dir.path().join("log.txt");
        let filelist_path = dir.path().join("filelist.txt");

        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), b"a").unwrap();

        let config = make_config(&src_dir, &dst_dir, &log_path, &filelist_path);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);

        let (tx, rx) = mpsc::channel();
        cancel_clone.store(true, Ordering::Relaxed);

        run_migration_with_cancel(&config, Some(tx), Some(cancel_clone)).unwrap();

        let events: Vec<ProgressEvent> = rx.iter().collect();
        assert!(events.iter().any(|e| matches!(e, ProgressEvent::Cancelled { .. })),
            "Should emit Cancelled event");
    }
}
