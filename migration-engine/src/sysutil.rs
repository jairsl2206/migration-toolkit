use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{self, Result};

const DEFAULT_EXCLUDE_SUBDIRS: &[&str] = &[
    "node_modules",
    "site-packages",
    "__pycache__",
    "venv",
    ".venv",
    "env",
    "virtual",
    ".git",
];

const DEFAULT_SKIP_NAMES: &[&str] = &[".DS_Store", "Thumbs.db"];

pub fn is_excluded_dir(dir_name: &str) -> bool {
    DEFAULT_EXCLUDE_SUBDIRS.iter().any(|ex| ex == &dir_name)
}

pub fn is_skipped_name(name: &str) -> bool {
    DEFAULT_SKIP_NAMES.iter().any(|ex| ex == &name)
}

pub fn file_size(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path).map_err(|e| error::io_err(path, e))?;
    Ok(meta.len())
}

pub fn create_dir_all(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| error::io_err(path, e))
}

pub fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(error::io_err(path, e)),
    }
}

#[cfg(target_os = "macos")]
pub fn disk_free_gb(path: &Path) -> Result<u64> {
    use std::process::Command;
    let mount = find_dir_with_free_space(path)?;
    let output = Command::new("df")
        .arg("-g")
        .arg(&mount)
        .output()
        .map_err(|e| error::Error::Generic(format!("df failed: {e}")))?;
    if !output.status.success() {
        return Err(error::Error::Generic("df returned non-zero".into()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            if let Ok(gb) = cols[3].parse::<u64>() {
                return Ok(gb);
            }
        }
    }
    Err(error::Error::Generic("could not parse df output".into()))
}

#[cfg(target_os = "linux")]
pub fn disk_free_gb(path: &Path) -> Result<u64> {
    use std::process::Command;
    let mount = find_dir_with_free_space(path)?;
    let output = Command::new("df")
        .arg("-B1G")
        .arg(&mount)
        .output()
        .map_err(|e| error::Error::Generic(format!("df failed: {e}")))?;
    if !output.status.success() {
        return Err(error::Error::Generic("df returned non-zero".into()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 4 {
            if let Ok(gb) = cols[3].parse::<u64>() {
                return Ok(gb);
            }
        }
    }
    Err(error::Error::Generic("could not parse df output".into()))
}

#[cfg(target_os = "windows")]
pub fn disk_free_gb(path: &Path) -> Result<u64> {
    use std::process::Command;
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mount = find_dir_with_free_space(&canonical)?;
    let output = Command::new("wmic")
        .args([
            "logicaldisk",
            "where",
            &format!("name='{}'", mount.display()),
            "get",
            "freespace",
            "/value",
        ])
        .output()
        .map_err(|e| error::Error::Generic(format!("wmic failed: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(val) = line.strip_prefix("FreeSpace=") {
            if let Ok(bytes) = val.parse::<u64>() {
                return Ok(bytes / 1_073_741_824);
            }
        }
    }
    Err(error::Error::Generic("could not determine free space".into()))
}

fn find_dir_with_free_space(path: &Path) -> Result<std::path::PathBuf> {
    let canonical = path
        .canonicalize()
        .unwrap_or_else(|_| path.to_path_buf());
    let mut current = canonical.as_path();
    loop {
        if current.exists() {
            return Ok(current.to_path_buf());
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    Ok(path.to_path_buf())
}

pub fn materialize_file(path: &Path, timeout_secs: u64) -> Result<()> {
    let start = Instant::now();
    let mut child = Command::new("cat")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| error::io_err(path, e))?;

    let timeout = Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let elapsed = start.elapsed().as_secs_f64();
                if status.success() {
                    log::info!("Materialized {} in {elapsed:.1}s", path.display());
                    return Ok(());
                } else {
                    return Err(error::Error::Generic(format!(
                        "materialize failed for {}: cat exited with {status}",
                        path.display()
                    )));
                }
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error::Error::Generic(format!(
                        "materialize timeout after {}s for {} — File Provider may be unresponsive",
                        timeout_secs,
                        path.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error::Error::Generic(format!(
                    "materialize wait error for {}: {e}",
                    path.display()
                )));
            }
        }
    }
}

pub fn copy_file_with_timeout(
    src: &Path,
    dst: &Path,
    timeout_secs: u64,
    cancel_flag: Option<Arc<AtomicBool>>,
) -> Result<u64> {
    let src_owned = src.to_path_buf();
    let dst_owned = dst.to_path_buf();
    let src_clone = src_owned.clone();
    let dst_clone = dst_owned.clone();

    let cancel = cancel_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let cancel_clone = Arc::clone(&cancel);

    let handle = thread::spawn(move || -> Result<u64> {
        let bytes = fs::copy(&src_owned, &dst_owned).map_err(|e| error::io_err(&src_owned, e))?;
        if cancel_clone.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&dst_owned);
            return Err(error::Error::Generic("Copy cancelled".into()));
        }
        Ok(bytes)
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        if handle.is_finished() {
            return handle.join().unwrap_or_else(|_| {
                Err(error::Error::Generic("Copy thread panicked".into()))
            });
        }
        if Instant::now() > deadline {
            cancel.store(true, Ordering::Relaxed);
            let _ = handle.join();
            let _ = fs::remove_file(&dst_clone);
            return Err(error::Error::Generic(format!(
                "Copy timeout after {}s for {}",
                timeout_secs,
                src_clone.display()
            )));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn is_cloud_only(path: &Path) -> bool {
    Command::new("xattr")
        .args([
            "-p",
            "com.apple.fileprovider.dataless_item",
            &path.to_string_lossy(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_is_excluded_dir() {
        assert!(is_excluded_dir("node_modules"));
        assert!(is_excluded_dir("site-packages"));
        assert!(is_excluded_dir("__pycache__"));
        assert!(is_excluded_dir("venv"));
        assert!(is_excluded_dir(".venv"));
        assert!(is_excluded_dir("env"));
        assert!(is_excluded_dir("virtual"));
        assert!(is_excluded_dir(".git"));
        assert!(!is_excluded_dir("src"));
        assert!(!is_excluded_dir("Documents"));
        assert!(!is_excluded_dir(""));
    }

    #[test]
    fn test_is_skipped_name() {
        assert!(is_skipped_name(".DS_Store"));
        assert!(is_skipped_name("Thumbs.db"));
        assert!(!is_skipped_name("document.pdf"));
        assert!(!is_skipped_name(""));
    }

    #[test]
    fn test_file_size_on_existing_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("test.txt");
        let mut f = std::fs::File::create(&file_path).unwrap();
        f.write_all(b"hello world").unwrap();
        f.sync_all().unwrap();

        let size = file_size(&file_path).unwrap();
        assert_eq!(size, 11);
    }

    #[test]
    fn test_file_size_nonexistent() {
        assert!(file_size(Path::new("/nonexistent/path/foo.txt")).is_err());
    }

    #[test]
    fn test_create_dir_all() {
        let dir = TempDir::new().unwrap();
        let new_dir = dir.path().join("a/b/c");
        assert!(!new_dir.exists());
        create_dir_all(&new_dir).unwrap();
        assert!(new_dir.exists());
    }

    #[test]
    fn test_remove_file_success() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("rm_me.txt");
        std::fs::File::create(&file_path).unwrap();
        assert!(file_path.exists());
        remove_file(&file_path).unwrap();
        assert!(!file_path.exists());
    }

    #[test]
    fn test_remove_file_not_found() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("nonexistent.txt");
        assert!(remove_file(&file_path).is_ok());
    }

    #[test]
    fn test_find_dir_with_free_space_root() {
        let result = find_dir_with_free_space(Path::new("/")).unwrap();
        assert!(result.exists());
    }

    #[test]
    fn test_find_dir_with_free_space_tempdir() {
        let dir = TempDir::new().unwrap();
        let result = find_dir_with_free_space(dir.path()).unwrap();
        assert!(result.exists());
    }

    #[test]
    fn test_disk_free_gb_returns_value() {
        let dir = TempDir::new().unwrap();
        let free = disk_free_gb(dir.path()).unwrap();
        assert!(free > 0, "Expected some free space, got {free}GB");
    }

    #[test]
    fn test_is_cloud_only_on_normal_file() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("normal.txt");
        std::fs::File::create(&file_path).unwrap();
        assert!(!is_cloud_only(&file_path));
    }
}
