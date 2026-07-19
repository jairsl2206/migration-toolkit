use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;

use egui::{Color32, RichText, Vec2};

use crate::filelist;
use crate::migrator::{self, load_completed_set, MigrationConfig, ProgressEvent};

fn load_saved_config(app: &mut GuiApp) {
    if let Some(saved) = crate::config::load_saved() {
        if let Some(s) = saved.src { app.src = s; }
        if let Some(s) = saved.dst { app.dst = s; }
        if let Some(s) = saved.log_path { app.log_path = s; }
        if let Some(s) = saved.filelist_path { app.filelist_path = s; }
        if let Some(s) = saved.skipfile_path { app.skipfile_path = s; }
        if let Some(v) = saved.dry_run { app.dry_run = v; }
        if let Some(v) = saved.verify_sha256 { app.verify_sha256 = v; }
        if let Some(v) = saved.max_retries { app.max_retries = v; }
        if let Some(v) = saved.min_free_gb { app.min_free_gb = v; }
        if let Some(v) = saved.retry_delay_secs { app.retry_delay_secs = v; }
    }
}

const MAX_CONSOLE_CHARS: usize = 32_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PipelineStep {
    Scan,
    Compare,
    Migrate,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PipelineStatus {
    Idle,
    Running,
    Ok,
    Fail(String),
}

pub struct GuiApp {
    src: String,
    dst: String,
    log_path: String,
    filelist_path: String,
    skipfile_path: String,
    dry_run: bool,
    verify_sha256: bool,
    force_filelist: bool,
    max_retries: u32,
    min_free_gb: u64,
    retry_delay_secs: u64,

    step: PipelineStep,
    scan_status: PipelineStatus,
    compare_status: PipelineStatus,
    migrate_status: PipelineStatus,

    scanned_files: usize,
    already_copied: usize,
    pending_files: usize,
    failed_prev: usize,

    running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    progress_rx: Option<Receiver<ProgressEvent>>,
    console_text: String,

    total: usize,
    ok: usize,
    failed: usize,
    skipped: usize,
}

impl Default for GuiApp {
    fn default() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut app = Self {
            src: format!("{}/Library/CloudStorage/OneDrive-InstitutoPolitecnicoNacional", home),
            dst: format!("{}/Library/Mobile Documents/com~apple~CloudDocs/Migracion_OneDrive", home),
            log_path: "migracion.log".into(),
            filelist_path: "filelist.txt".into(),
            skipfile_path: String::new(),
            dry_run: false,
            verify_sha256: false,
            force_filelist: false,
            max_retries: 3,
            min_free_gb: 1,
            retry_delay_secs: 5,
            step: PipelineStep::Scan,
            scan_status: PipelineStatus::Idle,
            compare_status: PipelineStatus::Idle,
            migrate_status: PipelineStatus::Idle,
            scanned_files: 0,
            already_copied: 0,
            pending_files: 0,
            failed_prev: 0,
            running: false,
            cancel_flag: None,
            progress_rx: None,
            console_text: String::new(),
            total: 0,
            ok: 0,
            failed: 0,
            skipped: 0,
        };
        load_saved_config(&mut app);
        app
    }
}

impl GuiApp {
    fn build_config(&self) -> MigrationConfig {
        MigrationConfig {
            src: shellexpand::tilde(&self.src).to_string().into(),
            dst: shellexpand::tilde(&self.dst).to_string().into(),
            log_path: PathBuf::from(&self.log_path),
            filelist_path: PathBuf::from(&self.filelist_path),
            skipfile_path: if self.skipfile_path.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(shellexpand::tilde(&self.skipfile_path).to_string()))
            },
            dry_run: self.dry_run,
            verify_sha256: self.verify_sha256,
            force_filelist: self.force_filelist,
            max_retries: self.max_retries,
            min_free_gb: self.min_free_gb,
            retry_delay_secs: self.retry_delay_secs,
            copy_timeout_secs: 300,
            materialize_timeout_secs: 120,
            parallel_jobs: 1,
        }
    }

    fn start_scan(&mut self) {
        if self.running { return; }
        self.running = true;
        self.scan_status = PipelineStatus::Running;
        self.console_text.clear();
        self.append_console("--- Scanning source directory... ---\n");

        let src = shellexpand::tilde(&self.src).to_string();
        let src_path = PathBuf::from(&src);
        let filelist_path = PathBuf::from(&self.filelist_path);
        let skipfile = if self.skipfile_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(shellexpand::tilde(&self.skipfile_path).to_string()))
        };
        let force = self.force_filelist;

        let (tx, rx) = mpsc::channel();
        self.progress_rx = Some(rx);

        thread::spawn(move || {
            let skip_patterns = match skipfile.as_ref().filter(|p| p.exists()) {
                Some(p) => filelist::load_skip_patterns(p).unwrap_or_default(),
                _ => std::collections::HashSet::new(),
            };

            let count = if filelist_path.exists() && !force {
                filelist::load(&filelist_path).map(|f| f.len()).unwrap_or(0)
            } else {
                filelist::generate_streaming(&src_path, &filelist_path, &skip_patterns).unwrap_or(0)
            };

            let _ = tx.send(ProgressEvent::Log(format!("Found {} files in source", count)));
            let _ = tx.send(ProgressEvent::Progress { total: count, ok: count, failed: 0, skipped: 0 });
            let _ = tx.send(ProgressEvent::Done { total: count, ok: count, failed: 0, skipped: 0 });
        });
    }

    fn start_compare(&mut self) {
        if self.running { return; }
        self.running = true;
        self.compare_status = PipelineStatus::Running;
        self.append_console("--- Comparing against log file... ---\n");

        let log_path = PathBuf::from(&self.log_path);
        let filelist_path = PathBuf::from(&self.filelist_path);
        let (tx, rx) = mpsc::channel();
        self.progress_rx = Some(rx);

        thread::spawn(move || {
            let completed = load_completed_set(&log_path).unwrap_or_default();
            let total = filelist::load(&filelist_path).map(|f| f.len()).unwrap_or(0);
            let already = completed.len();
            let pending = total.saturating_sub(already);
            let _ = tx.send(ProgressEvent::Log(format!("Total: {} | Already copied: {} | Pending: {}", total, already, pending)));
            let _ = tx.send(ProgressEvent::Progress { total, ok: already, failed: 0, skipped: pending });
            let _ = tx.send(ProgressEvent::Done { total, ok: already, failed: 0, skipped: pending });
        });
    }

    fn start_migration(&mut self) {
        if self.running { return; }

        self.console_text.clear();
        self.total = 0;
        self.ok = 0;
        self.failed = 0;
        self.skipped = 0;
        self.migrate_status = PipelineStatus::Running;

        let config = self.build_config();
        let (tx, rx) = mpsc::channel();
        self.progress_rx = Some(rx);
        self.running = true;

        crate::config::save_from_migration(&config);

        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(Arc::clone(&cancel_flag));

        let error_tx = tx.clone();
        thread::spawn(move || {
            if let Err(e) = migrator::run_migration_with_cancel(&config, Some(tx), Some(cancel_flag)) {
                let _ = error_tx.send(ProgressEvent::Error(format!("Migration error: {e}")));
            }
        });
    }

    fn cancel_operation(&mut self) {
        if let Some(ref flag) = self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.append_console("--- Cancelling... ---\n");
        }
    }

    fn reset_pipeline(&mut self) {
        self.step = PipelineStep::Scan;
        self.scan_status = PipelineStatus::Idle;
        self.compare_status = PipelineStatus::Idle;
        self.migrate_status = PipelineStatus::Idle;
        self.scanned_files = 0;
        self.already_copied = 0;
        self.pending_files = 0;
        self.failed_prev = 0;
        self.total = 0;
        self.ok = 0;
        self.failed = 0;
        self.skipped = 0;
        self.console_text.clear();
        self.running = false;
        self.cancel_flag = None;
        self.progress_rx = None;
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        let mut disconnected = false;

        if let Some(ref rx) = self.progress_rx {
            loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let had_events = !events.is_empty();
        let mut terminal_handled = false;
        for event in events {
            if matches!(event, ProgressEvent::Done { .. } | ProgressEvent::Cancelled { .. } | ProgressEvent::Error(_)) {
                terminal_handled = true;
            }
            self.handle_event(event);
        }

        if disconnected && !terminal_handled {
            self.on_disconnect();
        }

        if had_events || disconnected {
            ctx.request_repaint();
        }
    }

    fn on_disconnect(&mut self) {
        self.running = false;
        self.progress_rx = None;
        self.cancel_flag = None;

        match self.step {
            PipelineStep::Scan => {
                self.scan_status = PipelineStatus::Ok;
                self.step = PipelineStep::Compare;
                self.append_console("--- Scan complete ---\n");
            }
            PipelineStep::Compare => {
                self.compare_status = PipelineStatus::Ok;
                self.step = PipelineStep::Migrate;
                self.append_console("--- Comparison complete ---\n");
            }
            PipelineStep::Migrate => {
                self.migrate_status = PipelineStatus::Ok;
                self.step = PipelineStep::Done;
                self.append_console("--- Migration finished ---\n");
            }
            PipelineStep::Done => {
                self.append_console("--- Operation complete ---\n");
            }
        }
    }

    fn handle_event(&mut self, event: ProgressEvent) {
        match event {
            ProgressEvent::Log(msg) => {
                self.append_console(&msg);
                self.append_console("\n");
            }
            ProgressEvent::FileOk { path, size } => {
                self.ok += 1;
                self.append_console(&format!("OK {path} ({size}B)\n"));
            }
            ProgressEvent::FileFail { path } => {
                self.failed += 1;
                self.append_console(&format!("FAIL {path}\n"));
            }
            ProgressEvent::Progress { total, ok, failed, skipped } => {
                self.total = total;
                self.ok = ok;
                self.failed = failed;
                self.skipped = skipped;
                self.scanned_files = total;
                if self.step == PipelineStep::Compare {
                    self.already_copied = ok;
                    self.pending_files = skipped;
                    self.failed_prev = failed;
                }
            }
            ProgressEvent::Cancelled { total, ok, failed, skipped } => {
                self.total = total;
                self.ok = ok;
                self.failed = failed;
                self.skipped = skipped;
                self.running = false;
                self.progress_rx = None;
                self.cancel_flag = None;
                if self.step == PipelineStep::Migrate {
                    self.migrate_status = PipelineStatus::Fail("Cancelled".into());
                }
                self.append_console("--- Operation cancelled ---\n");
            }
            ProgressEvent::Done { total, ok, failed, skipped } => {
                self.total = total;
                self.ok = ok;
                self.failed = failed;
                self.skipped = skipped;
                self.running = false;
                self.progress_rx = None;
                self.cancel_flag = None;
                match self.step {
                    PipelineStep::Scan => {
                        self.scanned_files = total;
                        self.scan_status = PipelineStatus::Ok;
                        self.step = PipelineStep::Compare;
                        self.append_console("--- Scan complete ---\n");
                    }
                    PipelineStep::Compare => {
                        self.already_copied = ok;
                        self.pending_files = skipped;
                        self.failed_prev = failed;
                        self.compare_status = PipelineStatus::Ok;
                        self.step = PipelineStep::Migrate;
                        self.append_console("--- Comparison complete ---\n");
                    }
                    PipelineStep::Migrate => {
                        self.migrate_status = PipelineStatus::Ok;
                        self.step = PipelineStep::Done;
                        self.append_console("--- Migration finished ---\n");
                    }
                    PipelineStep::Done => {}
                }
            }
            ProgressEvent::Error(msg) => {
                self.append_console(&format!("ERROR: {msg}\n"));
                self.running = false;
                self.progress_rx = None;
                self.cancel_flag = None;
                match self.step {
                    PipelineStep::Scan => self.scan_status = PipelineStatus::Fail(msg),
                    PipelineStep::Compare => self.compare_status = PipelineStatus::Fail(msg),
                    PipelineStep::Migrate => self.migrate_status = PipelineStatus::Fail(msg),
                    PipelineStep::Done => {}
                }
            }
        }
    }

    fn append_console(&mut self, text: &str) {
        self.console_text.push_str(text);
        if self.console_text.len() > MAX_CONSOLE_CHARS {
            let overflow = self.console_text.len() - MAX_CONSOLE_CHARS;
            if let Some(pos) = self.console_text[overflow..].find('\n') {
                let drop_len = overflow + pos + 1;
                if self.console_text.is_char_boundary(drop_len) {
                    self.console_text.replace_range(..drop_len, "");
                } else {
                    self.trim_console_gracefully(overflow);
                }
            } else {
                self.trim_console_gracefully(overflow);
            }
        }
    }

    fn trim_console_gracefully(&mut self, min_drop: usize) {
        let mut drop_len = min_drop;
        while drop_len < self.console_text.len() && !self.console_text.is_char_boundary(drop_len) {
            drop_len += 1;
        }
        if drop_len < self.console_text.len() {
            self.console_text.replace_range(..drop_len, "");
        }
    }

    fn browse_dir(&self, current: &str) -> Option<PathBuf> {
        let initial = if current.is_empty() {
            dirs::home_dir()
        } else {
            let expanded = shellexpand::tilde(current).to_string();
            let p = PathBuf::from(&expanded);
            if p.exists() { Some(p) }
            else if let Some(parent) = p.parent() {
                if parent.exists() { Some(parent.to_path_buf()) }
                else { dirs::home_dir() }
            } else { dirs::home_dir() }
        };
        rfd::FileDialog::new().set_directory(initial.unwrap_or_else(|| PathBuf::from("/"))).pick_folder()
    }

    fn browse_file(&self, current: &str) -> Option<PathBuf> {
        let initial = if current.is_empty() {
            dirs::home_dir()
        } else {
            let expanded = shellexpand::tilde(current).to_string();
            let p = PathBuf::from(&expanded);
            if let Some(parent) = p.parent() {
                if parent.exists() { Some(parent.to_path_buf()) }
                else { dirs::home_dir() }
            } else { dirs::home_dir() }
        };
        rfd::FileDialog::new().set_directory(initial.unwrap_or_else(|| PathBuf::from("/"))).pick_file()
    }

    fn step_icon(done: bool, active: bool) -> &'static str {
        if done { "✔" } else if active { "●" } else { "○" }
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("header").show_inside(ui, |ui| {
            ui.heading(RichText::new("mig — Migration Engine").size(18.0));
            ui.separator();
        });

        egui::CentralPanel::default().show_inside(ui, |ui| {
            ui.add_space(4.0);

                ui.separator();
                ui.label(RichText::new("Configuration").strong());
                ui.add_space(2.0);

                ui.horizontal(|ui| {
                    ui.label("Source:");
                    ui.add_sized([400.0, 20.0], egui::TextEdit::singleline(&mut self.src));
                    if ui.small_button("…").clicked() {
                        let c = self.src.clone();
                        if let Some(p) = self.browse_dir(&c) { self.src = p.to_string_lossy().to_string(); }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Dest:  ");
                    ui.add_sized([400.0, 20.0], egui::TextEdit::singleline(&mut self.dst));
                    if ui.small_button("…").clicked() {
                        let c = self.dst.clone();
                        if let Some(p) = self.browse_dir(&c) { self.dst = p.to_string_lossy().to_string(); }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Log:   ");
                    ui.add_sized([400.0, 20.0], egui::TextEdit::singleline(&mut self.log_path));
                });
                ui.horizontal(|ui| {
                    ui.label("List:  ");
                    ui.add_sized([400.0, 20.0], egui::TextEdit::singleline(&mut self.filelist_path));
                });
                ui.horizontal(|ui| {
                    ui.label("Skip:  ");
                    ui.add_sized([400.0, 20.0], egui::TextEdit::singleline(&mut self.skipfile_path));
                    if ui.small_button("…").clicked() {
                        let c = self.skipfile_path.clone();
                        if let Some(p) = self.browse_file(&c) { self.skipfile_path = p.to_string_lossy().to_string(); }
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.label(RichText::new("Options").strong());
                ui.add_space(2.0);

                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.dry_run, "Dry Run");
                    ui.checkbox(&mut self.verify_sha256, "Verify SHA256");
                    ui.checkbox(&mut self.force_filelist, "Force regenerate filelist");
                });
                ui.horizontal(|ui| {
                    ui.label("Retries:");
                    ui.add(egui::DragValue::new(&mut self.max_retries).range(1..=10));
                    ui.label("  Min free (GB):");
                    ui.add(egui::DragValue::new(&mut self.min_free_gb).range(1..=100));
                    ui.label("  Delay (s):");
                    ui.add(egui::DragValue::new(&mut self.retry_delay_secs).range(1..=60));
                });

                ui.add_space(10.0);
                ui.separator();
                ui.label(RichText::new("Pipeline").strong());
                ui.add_space(6.0);

                self.render_step1(ui);
                ui.add_space(4.0);
                self.render_step2(ui);
                ui.add_space(4.0);
                self.render_step3(ui);

                if self.total > 0 {
                    ui.add_space(8.0);
                    ui.separator();
                    let processed = self.ok + self.failed + self.skipped;
                    let pct = processed as f32 / self.total as f32;
                    ui.add(egui::ProgressBar::new(pct).desired_width(f32::INFINITY).show_percentage());
                    ui.label(format!("OK: {} | FAIL: {} | SKIP: {} | {}/{}", self.ok, self.failed, self.skipped, processed, self.total));
                }

                ui.add_space(8.0);
                ui.separator();
                ui.label(RichText::new("Console").strong());
                ui.add_space(2.0);

                let max_lines = 500;
                let all_lines: Vec<&str> = self.console_text.lines().collect();
                let display = if all_lines.is_empty() {
                    "(output appears here...)".to_string()
                } else if all_lines.len() > max_lines {
                    all_lines[all_lines.len() - max_lines..].join("\n")
                } else {
                    all_lines.join("\n")
                };

                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.label(RichText::new(&display).monospace().size(11.0));
                    });
        });

        self.poll_events(ui.ctx());
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    }
}

impl GuiApp {
    fn render_step1(&mut self, ui: &mut egui::Ui) {
        let is_current = self.step == PipelineStep::Scan;
        let is_done = matches!(self.step, PipelineStep::Compare | PipelineStep::Migrate | PipelineStep::Done);

        ui.horizontal(|ui| {
            let icon = Self::step_icon(is_done, is_current);
            let color = if is_done { Color32::GREEN } else if is_current { Color32::from_rgb(255, 180, 0) } else { Color32::GRAY };
            ui.label(RichText::new(format!("{icon} Step 1: Scan Source")).size(14.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let enabled = !self.running && self.step == PipelineStep::Scan;
                if ui.add_enabled(enabled, egui::Button::new("Scan Files")).clicked() {
                    self.start_scan();
                }
            });
        });

        ui.horizontal(|ui| {
            ui.add_space(16.0);
            match &self.scan_status {
                PipelineStatus::Idle => { ui.label(RichText::new("Click 'Scan Files' to generate the file list").color(Color32::GRAY)); }
                PipelineStatus::Running => { ui.label(RichText::new("Scanning...").color(Color32::from_rgb(255, 180, 0))); }
                PipelineStatus::Ok => { ui.label(RichText::new(format!("{} files found", self.scanned_files)).color(Color32::GREEN)); }
                PipelineStatus::Fail(e) => { ui.label(RichText::new(format!("Scan failed: {e}")).color(Color32::RED)); }
            }
        });
    }

    fn render_step2(&mut self, ui: &mut egui::Ui) {
        let is_current = self.step == PipelineStep::Compare;
        let is_done = matches!(self.step, PipelineStep::Migrate | PipelineStep::Done);

        ui.horizontal(|ui| {
            let icon = Self::step_icon(is_done, is_current);
            let color = if is_done { Color32::GREEN } else if is_current { Color32::from_rgb(255, 180, 0) } else { Color32::GRAY };
            ui.label(RichText::new(format!("{icon} Step 2: Compare")).size(14.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let enabled = is_current && !self.running && matches!(self.scan_status, PipelineStatus::Ok);
                if ui.add_enabled(enabled, egui::Button::new("Compare")).clicked() {
                    self.start_compare();
                }
            });
        });

        ui.horizontal(|ui| {
            ui.add_space(16.0);
            match &self.compare_status {
                PipelineStatus::Idle => { ui.label(RichText::new("Complete Step 1 first").color(Color32::GRAY)); }
                PipelineStatus::Running => { ui.label(RichText::new("Comparing against log...").color(Color32::from_rgb(255, 180, 0))); }
                PipelineStatus::Ok => { ui.label(RichText::new(format!("Copied: {} | Pending: {}", self.already_copied, self.pending_files)).color(Color32::GREEN)); }
                PipelineStatus::Fail(e) => { ui.label(RichText::new(format!("Compare failed: {e}")).color(Color32::RED)); }
            }
        });
    }

    fn render_step3(&mut self, ui: &mut egui::Ui) {
        let is_current = self.step == PipelineStep::Migrate || self.step == PipelineStep::Done;
        let is_done = self.step == PipelineStep::Done;
        let is_running = is_current && self.running;

        ui.horizontal(|ui| {
            let icon = Self::step_icon(is_done, is_current && !is_running);
            let color = if is_done { Color32::GREEN } else if is_current && !is_running { Color32::from_rgb(255, 180, 0) } else if is_running { Color32::from_rgb(255, 180, 0) } else { Color32::GRAY };
            ui.label(RichText::new(format!("{icon} Step 3: Migrate")).size(14.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.step == PipelineStep::Done {
                    if ui.button(RichText::new("New Migration").color(Color32::GREEN).size(14.0)).clicked() {
                        self.reset_pipeline();
                    }
                }
                let start_enabled = is_current && !self.running && matches!(self.compare_status, PipelineStatus::Ok) && self.step != PipelineStep::Done;
                if ui.add_enabled(start_enabled, egui::Button::new("Start Migration").min_size(Vec2::new(130.0, 24.0))).clicked() {
                    self.start_migration();
                }
                let cancel_enabled = is_running;
                if ui.add_enabled(cancel_enabled, egui::Button::new(RichText::new("Cancel").color(Color32::RED)).min_size(Vec2::new(90.0, 24.0))).clicked() {
                    self.cancel_operation();
                }
            });
        });

        ui.horizontal(|ui| {
            ui.add_space(16.0);
            match &self.migrate_status {
                PipelineStatus::Idle => { ui.label(RichText::new("Complete Steps 1 & 2 first").color(Color32::GRAY)); }
                PipelineStatus::Running => {
                    let text = if self.total > 0 { format!("Copying... {}/{} files", self.ok + self.failed + self.skipped, self.total) }
                    else { "Copying...".into() };
                    ui.label(RichText::new(text).color(Color32::from_rgb(255, 180, 0)));
                }
                PipelineStatus::Ok => { ui.label(RichText::new(format!("OK: {} | FAIL: {} | SKIP: {}", self.ok, self.failed, self.skipped)).color(Color32::GREEN)); }
                PipelineStatus::Fail(e) => { ui.label(RichText::new(format!("Failed: {e}")).color(Color32::RED)); }
            }
        });
    }
}
