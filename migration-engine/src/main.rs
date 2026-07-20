use std::path::PathBuf;

use clap::{Parser, Subcommand};

mod config;
mod error;
mod filelist;
#[cfg(feature = "gui")]
mod gui;
mod migrator;
mod sysutil;

#[derive(Parser, Debug)]
#[command(
    name = "mig",
    version = "1.0.0",
    about = "Cross-platform file migration engine",
    long_about = "Migrate files between directories, cloud providers, or drives. \
                   Designed for OneDrive → iCloud migrations handling cloud-only files gracefully."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    #[command(about = "Run the migration (copy files from source to destination)")]
    Migrate {
        #[arg(short, long, default_value = "~/Library/CloudStorage/OneDrive-InstitutoPolitecnicoNacional")]
        src: PathBuf,

        #[arg(short, long, default_value = "~/Library/Mobile Documents/com~apple~CloudDocs/Migracion_OneDrive")]
        dst: PathBuf,

        #[arg(short, long, default_value = "migracion.log")]
        log: PathBuf,

        #[arg(short = 'L', long, default_value = "filelist.txt")]
        filelist: PathBuf,

        #[arg(short = 'X', long)]
        skipfile: Option<PathBuf>,

        #[arg(short = 'n', long, default_value = "false")]
        dry_run: bool,

        #[arg(short = 'r', long, default_value = "3")]
        max_retries: u32,

        #[arg(short = 'g', long, default_value = "1")]
        min_free_gb: u64,

        #[arg(long = "verify-sha256", default_value = "false")]
        verify: bool,

        #[arg(long = "retry-delay", default_value = "5")]
        retry_delay_secs: u64,

        #[arg(long = "force-filelist", default_value = "false")]
        force_filelist: bool,

        #[arg(long = "jobs", short = 'j', default_value = "1")]
        jobs: usize,
    },

    #[command(about = "Generate file list only (no copy)")]
    Filelist {
        #[arg(short, long)]
        src: PathBuf,

        #[arg(short, long, default_value = "filelist.txt")]
        output: PathBuf,

        #[arg(short = 'X', long)]
        skipfile: Option<PathBuf>,
    },

    #[command(about = "Print migration status from the log file")]
    Status {
        #[arg(short, long, default_value = "migracion.log")]
        log: PathBuf,

        #[arg(short = 'L', long, default_value = "filelist.txt")]
        filelist: PathBuf,
    },

    #[command(about = "Print file provider status of a path (macOS)")]
    FpStatus {
        #[arg(short, long)]
        path: PathBuf,
    },

    #[command(about = "Force materialize (download) a cloud-only file (macOS)")]
    Materialize {
        #[arg(short, long)]
        path: PathBuf,

        #[arg(long, default_value = "120")]
        timeout_secs: u64,
    },

    #[cfg(feature = "gui")]
    #[command(about = "Launch the graphical user interface")]
    Gui,

    #[command(about = "Verify integrity of already-copied files using SHA256")]
    Verify {
        #[arg(short, long)]
        src: PathBuf,

        #[arg(short, long)]
        dst: PathBuf,

        #[arg(short = 'L', long, default_value = "migracion.log")]
        log: PathBuf,
    },
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Migrate {
            src,
            dst,
            log,
            filelist,
            skipfile,
            dry_run,
            max_retries,
            min_free_gb,
            verify,
            retry_delay_secs,
            force_filelist,
            jobs,
        } => {
            let src = expand_tilde(src);
            let dst = expand_tilde(dst);
            let log = expand_tilde(log);
            let filelist = expand_tilde(filelist);
            let skipfile = skipfile.map(expand_tilde);

            let migration_config = migrator::MigrationConfig {
                src,
                dst,
                log_path: log,
                filelist_path: filelist,
                skipfile_path: skipfile,
                dry_run,
                max_retries,
                min_free_gb,
                verify_sha256: verify,
                retry_delay_secs,
                force_filelist,
                copy_timeout_secs: 300,
                materialize_timeout_secs: 120,
                parallel_jobs: jobs,
            };

            config::save_from_migration(&migration_config);

            if let Err(e) = migrator::run_migration_with_events(&migration_config, None) {
                eprintln!("Migration failed: {e}");
                std::process::exit(1);
            }
        }

        Commands::Filelist {
            src,
            output,
            skipfile,
        } => {
            let src = expand_tilde(src);
            let output = expand_tilde(output);
            let skip_patterns = match &skipfile {
                Some(p) => filelist::load_skip_patterns(&expand_tilde(p.clone())).unwrap_or_default(),
                None => std::collections::HashSet::new(),
            };
            match filelist::generate(&src, &output, &skip_patterns) {
                Ok((_, total)) => {
                    println!("Generated file list with {total} files → {}", output.display());
                }
                Err(e) => {
                    eprintln!("Failed to generate file list: {e}");
                    std::process::exit(1);
                }
            }
        }

        Commands::Status { log, filelist } => {
            let log = expand_tilde(log);
            let filelist = expand_tilde(filelist);
            print_status(&log, &filelist);
        }

        Commands::FpStatus { path } => {
            let path = expand_tilde(path);
            fp_status(&path);
        }

        Commands::Materialize { path, timeout_secs } => {
            let path = expand_tilde(path);
            materialize(&path, timeout_secs);
        }

        Commands::Verify { src, dst, log } => {
            let src = expand_tilde(src);
            let dst = expand_tilde(dst);
            let log = expand_tilde(log);
            run_verify(&src, &dst, &log);
        }

        #[cfg(feature = "gui")]
        Commands::Gui => {
            let options = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default()
                    .with_inner_size([900.0, 700.0])
                    .with_min_inner_size([600.0, 400.0]),
                ..Default::default()
            };
            if let Err(e) = eframe::run_native(
                "mig — Migration Engine",
                options,
                Box::new(|_cc| Ok(Box::new(gui::GuiApp::default()))),
            ) {
                eprintln!("GUI error: {e}");
            }
        }
    }
}

fn expand_tilde(p: PathBuf) -> PathBuf {
    if let Some(s) = p.to_str() {
        if s.starts_with("~/") {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join(&s[2..]);
            }
        }
        if s == "~" {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home);
            }
        }
    }
    p
}

fn print_status(log_path: &std::path::Path, filelist_path: &std::path::Path) {
    let total = match filelist::load(filelist_path) {
        Ok(files) => files.len(),
        Err(_) => {
            eprintln!("Could not read file list: {}", filelist_path.display());
            return;
        }
    };

    let ok_count = count_ok_lines(log_path);
    eprintln!(
        "Status: {}/{} files copied ({:.1}%)",
        ok_count,
        total,
        ok_count as f64 / total.max(1) as f64 * 100.0
    );
}

fn count_ok_lines(log_path: &std::path::Path) -> usize {
    let content = match std::fs::read_to_string(log_path) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    content.lines().filter(|l| l.starts_with("OK ")).count()
}

#[cfg(target_os = "macos")]
fn fp_status(path: &std::path::Path) {
    use std::process::Command;
    let output = Command::new("xattr")
        .args([
            "-p",
            "com.apple.fileprovider.dataless_item",
            &path.to_string_lossy(),
        ])
        .output();

    match output {
        Ok(o) if o.status.success() => {
            println!("dataless (cloud-only)");
        }
        _ => {
            if path.exists() {
                let meta = match std::fs::symlink_metadata(path) {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("Error: {e}");
                        return;
                    }
                };
                if meta.len() > 0 {
                    println!("materialized (local copy exists, {:.1} MB)", meta.len() as f64 / 1_048_576.0);
                } else {
                    println!("unknown (zero-length file or sparse)");
                }
            } else {
                println!("not found");
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn fp_status(path: &std::path::Path) {
    if path.exists() {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("Error: {e}");
                return;
            }
        };
        println!("exists on disk, size={} bytes", meta.len());
    } else {
        println!("not found");
    }
}

#[cfg(target_os = "macos")]
fn materialize(path: &std::path::Path, timeout_secs: u64) {
    use std::process::Command;
    use std::time::{Duration, Instant};

    println!("Materializing: {}", path.display());
    let start = Instant::now();

    let mut child = match Command::new("cat")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            eprintln!("Failed to spawn cat: {e}");
            return;
        }
    };

    let timeout = Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let elapsed = start.elapsed().as_secs_f64();
                if status.success() {
                    println!("Materialized in {elapsed:.1}s");
                } else {
                    eprintln!("cat failed with status: {status}");
                }
                return;
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    eprintln!("Timeout after {timeout_secs}s — File Provider may be unresponsive");
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        Err(e) => {
            eprintln!("Error waiting on cat: {e}");
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
    }
    }
}

#[cfg(not(target_os = "macos"))]
fn materialize(path: &std::path::Path, _timeout_secs: u64) {
    if path.exists() {
        println!("File exists on disk: {}", path.display());
    } else {
        eprintln!("File not found: {}", path.display());
    }
}

fn run_verify(src: &std::path::Path, dst: &std::path::Path, log_path: &std::path::Path) {
    let Ok(completed) = migrator::load_completed_set(log_path) else {
        eprintln!("Could not read log file: {}", log_path.display());
        std::process::exit(1);
    };

    if completed.is_empty() {
        println!("No completed files found in log.");
        return;
    }

    println!("Verifying {} files...", completed.len());
    let mut ok = 0usize;
    let mut fail = 0usize;
    let mut missing = 0usize;

    for rel in &completed {
        let src_file = src.join(rel);
        let dst_file = dst.join(rel);

        if !src_file.exists() {
            println!("MISS (src gone)  {rel}");
            missing += 1;
            continue;
        }
        if !dst_file.exists() {
            println!("MISS (dst gone)  {rel}");
            missing += 1;
            continue;
        }

        match migrator::verify_sha256_public(&src_file, &dst_file) {
            Ok(_) => ok += 1,
            Err(e) => {
                println!("FAIL {rel}: {e}");
                fail += 1;
            }
        }
    }

    println!(
        "Verify complete: {ok} OK, {fail} FAIL, {missing} MISSING (of {})",
        completed.len()
    );

    if fail > 0 || missing > 0 {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_expand_tilde_with_home() {
        std::env::set_var("HOME", "/Users/testuser");
        let result = expand_tilde(PathBuf::from("~/Documents"));
        assert_eq!(result, PathBuf::from("/Users/testuser/Documents"));
    }

    #[test]
    fn test_expand_tilde_bare_tilde() {
        std::env::set_var("HOME", "/Users/testuser");
        let result = expand_tilde(PathBuf::from("~"));
        assert_eq!(result, PathBuf::from("/Users/testuser"));
    }

    #[test]
    fn test_expand_tilde_no_tilde() {
        let result = expand_tilde(PathBuf::from("/usr/local/bin"));
        assert_eq!(result, PathBuf::from("/usr/local/bin"));
    }

    #[test]
    fn test_count_ok_lines_empty() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("empty.log");
        std::fs::File::create(&log_path).unwrap();
        assert_eq!(count_ok_lines(&log_path), 0);
    }

    #[test]
    fn test_count_ok_lines_with_content() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("log.txt");
        let mut f = std::fs::File::create(&log_path).unwrap();
        writeln!(f, "OK file1.txt (100B)").unwrap();
        writeln!(f, "Some random line").unwrap();
        writeln!(f, "FAIL bad_file.txt").unwrap();
        writeln!(f, "OK file2.pdf (200B)").unwrap();
        writeln!(f, "OK file3.rs (50B)").unwrap();
        f.sync_all().unwrap();
        assert_eq!(count_ok_lines(&log_path), 3);
    }

    #[test]
    fn test_count_ok_lines_nonexistent_file() {
        let dir = TempDir::new().unwrap();
        let log_path = dir.path().join("nonexistent.log");
        assert_eq!(count_ok_lines(&log_path), 0);
    }

    #[test]
    fn test_cli_parse_migrate_defaults() {
        let cli = Cli::parse_from(["mig", "migrate"]);
        match cli.command {
            Commands::Migrate {
                dry_run,
                max_retries,
                min_free_gb,
                verify,
                retry_delay_secs,
                force_filelist,
                ..
            } => {
                assert!(!dry_run);
                assert_eq!(max_retries, 3);
                assert_eq!(min_free_gb, 1);
                assert!(!verify);
                assert_eq!(retry_delay_secs, 5);
                assert!(!force_filelist);
            }
            _ => panic!("Expected Migrate command"),
        }
    }

    #[test]
    fn test_cli_parse_migrate_with_options() {
        let cli = Cli::parse_from([
            "mig",
            "migrate",
            "-n",
            "-r", "5",
            "-g", "10",
            "--verify-sha256",
            "--retry-delay", "10",
            "--force-filelist",
        ]);
        match cli.command {
            Commands::Migrate {
                dry_run,
                max_retries,
                min_free_gb,
                verify,
                retry_delay_secs,
                force_filelist,
                ..
            } => {
                assert!(dry_run);
                assert_eq!(max_retries, 5);
                assert_eq!(min_free_gb, 10);
                assert!(verify);
                assert_eq!(retry_delay_secs, 10);
                assert!(force_filelist);
            }
            _ => panic!("Expected Migrate command"),
        }
    }

    #[test]
    fn test_cli_parse_status() {
        let cli = Cli::parse_from(["mig", "status"]);
        assert!(matches!(cli.command, Commands::Status { .. }));
    }

    #[test]
    fn test_cli_parse_fpstatus() {
        let cli = Cli::parse_from(["mig", "fp-status", "-p", "/tmp/test"]);
        assert!(matches!(cli.command, Commands::FpStatus { .. }));
    }

    #[test]
    fn test_cli_parse_filelist() {
        let cli = Cli::parse_from(["mig", "filelist", "-s", "/tmp/src"]);
        assert!(matches!(cli.command, Commands::Filelist { .. }));
    }

    #[test]
    fn test_cli_parse_materialize() {
        let cli = Cli::parse_from(["mig", "materialize", "-p", "/tmp/file"]);
        assert!(matches!(cli.command, Commands::Materialize { .. }));
    }
}
