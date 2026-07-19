use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::error::{self, Result};
use crate::sysutil;

pub fn generate(
    src: &Path,
    out_path: &Path,
    skip_substrings: &HashSet<String>,
) -> Result<(Vec<PathBuf>, usize)> {
    let files = walk_files(src)?;
    let filtered: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| {
            let path_str = p.to_string_lossy();
            !skip_substrings.iter().any(|skip| path_str.contains(skip.as_str()))
        })
        .collect();

    let mut f = fs::File::create(out_path).map_err(|e| error::io_err(out_path, e))?;
    for path in &filtered {
        writeln!(f, "{}", path.display()).map_err(|e| error::io_err(out_path, e))?;
    }

    let total = filtered.len();
    Ok((filtered, total))
}

pub fn generate_streaming(
    src: &Path,
    out_path: &Path,
    skip_substrings: &HashSet<String>,
) -> Result<usize> {
    let files = walk_files(src)?;
    let mut f = fs::File::create(out_path).map_err(|e| error::io_err(out_path, e))?;
    let mut count = 0;
    for path in files {
        let path_str = path.to_string_lossy();
        if !skip_substrings.iter().any(|skip| path_str.contains(skip.as_str())) {
            writeln!(f, "{}", path.display()).map_err(|e| error::io_err(out_path, e))?;
            count += 1;
        }
    }
    Ok(count)
}

pub fn load(path: &Path) -> Result<Vec<PathBuf>> {
    let f = fs::File::open(path).map_err(|e| error::io_err(path, e))?;
    let reader = BufReader::new(f);
    let mut files = Vec::new();
    for line in reader.lines() {
        let line = line.map_err(|e| error::io_err(path, e))?;
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            files.push(PathBuf::from(trimmed));
        }
    }
    Ok(files)
}

pub fn load_skip_patterns(path: &Path) -> Result<HashSet<String>> {
    let f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(error::io_err(path, e)),
    };
    let reader = BufReader::new(f);
    let mut patterns = HashSet::new();
    for line in reader.lines() {
        let line = line.map_err(|e| error::io_err(path, e))?;
        let trimmed = line.trim().to_string();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            patterns.insert(trimmed);
        }
    }
    Ok(patterns)
}

fn walk_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| {
            if e.file_type().is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    return !sysutil::is_excluded_dir(name);
                }
            }
            true
        })
    {
        let entry = entry?;
        let path = entry.path().to_path_buf();
        if entry.file_type().is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if !sysutil::is_skipped_name(name) {
                    files.push(path);
                }
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_load_skip_patterns_empty_file() {
        let dir = TempDir::new().unwrap();
        let skipfile = dir.path().join("skip.txt");
        std::fs::File::create(&skipfile).unwrap();
        let patterns = load_skip_patterns(&skipfile).unwrap();
        assert!(patterns.is_empty());
    }

    #[test]
    fn test_load_skip_patterns_with_content() {
        let dir = TempDir::new().unwrap();
        let skipfile = dir.path().join("skip.txt");
        let mut f = std::fs::File::create(&skipfile).unwrap();
        writeln!(f, "fritzing.0.9.3b").unwrap();
        writeln!(f, "# this is a comment").unwrap();
        writeln!(f, "").unwrap();
        writeln!(f, "  Crack.exe").unwrap();
        f.sync_all().unwrap();

        let patterns = load_skip_patterns(&skipfile).unwrap();
        assert_eq!(patterns.len(), 2);
        assert!(patterns.contains("fritzing.0.9.3b"));
        assert!(patterns.contains("Crack.exe"));
        assert!(!patterns.contains("# this is a comment"));
        assert!(!patterns.contains(""));
    }

    #[test]
    fn test_load_skip_patterns_not_found() {
        let dir = TempDir::new().unwrap();
        let skipfile = dir.path().join("nonexistent.txt");
        let patterns = load_skip_patterns(&skipfile).unwrap();
        assert!(patterns.is_empty());
    }

    #[test]
    fn test_generate_filelist() {
        let dir = TempDir::new().unwrap();
        let src = dir.path();

        std::fs::create_dir_all(src.join("subdir")).unwrap();
        std::fs::File::create(src.join("file1.txt")).unwrap();
        std::fs::File::create(src.join("file2.pdf")).unwrap();
        std::fs::File::create(src.join("subdir/file3.txt")).unwrap();

        let skip_patterns = std::collections::HashSet::new();
        let out_path = dir.path().join("filelist.txt");

        let (_files, total) = generate(src, &out_path, &skip_patterns).unwrap();
        assert_eq!(total, 3);
        assert!(out_path.exists());

        let loaded = load(&out_path).unwrap();
        assert_eq!(loaded.len(), 3);
    }

    #[test]
    fn test_generate_skips_node_modules() {
        let dir = TempDir::new().unwrap();
        let src = dir.path();

        std::fs::create_dir_all(src.join("node_modules/package")).unwrap();
        std::fs::create_dir_all(src.join("src")).unwrap();
        std::fs::File::create(src.join("src/main.rs")).unwrap();
        std::fs::File::create(src.join("node_modules/package/index.js")).unwrap();

        let skip_patterns = std::collections::HashSet::new();
        let out_path = dir.path().join("filelist.txt");

        let (files, _total) = generate(src, &out_path, &skip_patterns).unwrap();
        let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().to_string()).collect();
        assert!(!paths.iter().any(|p| p.contains("node_modules")), "Should skip node_modules");
        assert!(paths.iter().any(|p| p.contains("main.rs")));
    }

    #[test]
    fn test_load_filelist() {
        let dir = TempDir::new().unwrap();
        let filelist_path = dir.path().join("list.txt");
        let mut f = std::fs::File::create(&filelist_path).unwrap();
        writeln!(f, "/path/to/file1.txt").unwrap();
        writeln!(f, "").unwrap();
        writeln!(f, "  /path/to/file2.pdf").unwrap();
        f.sync_all().unwrap();

        let files = load(&filelist_path).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0], PathBuf::from("/path/to/file1.txt"));
        assert_eq!(files[1], PathBuf::from("/path/to/file2.pdf"));
    }
}
