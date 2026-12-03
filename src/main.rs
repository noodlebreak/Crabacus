//! Crabacus GUI. Pick a root folder, index it once, then browse every
//! subfolder's file count and size from memory.
//!
//! The only file this program writes is its own index:
//!   Windows  %APPDATA%\crabacus\index.json
//!   macOS    ~/Library/Application Support/crabacus/index.json
//!   Linux    $XDG_DATA_HOME/crabacus/index.json (default ~/.local/share)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use crabacus::drive::{detect_cached, DriveKind};
use crabacus::{commas, human, scan, Node, Progress};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize)]
struct Data {
    tree: Node,
    /// Unix seconds when the scan finished.
    scanned_at: u64,
    scan_ms: f64,
    /// Missing in index files saved before drive detection existed.
    #[serde(default)]
    drive: Option<DriveKind>,
}

struct Job {
    progress: Arc<Progress>,
    result: mpsc::Receiver<Option<(Node, f64, DriveKind)>>,
    started: Instant,
}

struct Root {
    path: PathBuf,
    data: Option<Data>,
    job: Option<Job>,
    /// Child indexes from the root down to the folder on screen.
    nav: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Files,
    Size,
    Dirs,
}

enum Action {
    Select(usize),
    Scan(usize),
    Cancel(usize),
    Remove(usize),
    Enter(usize),
    Up(usize), // keep this many nav levels
    SortBy(Sort),
}

struct App {
    roots: Vec<Root>,
    selected: Option<usize>,
    sort: Sort,
    descending: bool,
    notice: Option<String>,
}

fn index_file() -> Option<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var_os("APPDATA")?)
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support")
    } else if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(xdg)
    } else {
        PathBuf::from(std::env::var_os("HOME")?).join(".local/share")
    };
    let file = base.join("crabacus").join("index.json");
    // Versions before the rename saved to a "dir-stats" folder. Copy that
    // index once so saved totals survive; the old file is left untouched.
    let old = base.join("dir-stats").join("index.json");
    if !file.exists() && old.exists() {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::copy(&old, &file);
    }
    Some(file)
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn age(scanned_at: u64) -> String {
    let secs = now_secs().saturating_sub(scanned_at);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

fn node_at<'a>(tree: &'a Node, nav: &[usize]) -> &'a Node {
    let mut node = tree;
    for &i in nav {
        match node.children.get(i) {
            Some(child) => node = child,
            None => break,
        }
    }
    node
}

impl App {
    fn load() -> Self {
        let mut roots = Vec::new();
        if let Some(text) = index_file().and_then(|f| std::fs::read_to_string(f).ok()) {
            if let Ok(saved) = serde_json::from_str::<Vec<(PathBuf, Data)>>(&text) {
                for (path, data) in saved {
                    roots.push(Root { path, data: Some(data), job: None, nav: Vec::new() });
                }
            }
        }
        let selected = if roots.is_empty() { None } else { Some(0) };
        App { roots, selected, sort: Sort::Size, descending: true, notice: None }
    }

    fn save(&mut self) {
        let Some(file) = index_file() else { return };
        let saved: Vec<(&PathBuf, &Data)> =
            self.roots.iter().filter_map(|r| r.data.as_ref().map(|d| (&r.path, d))).collect();
        let written = serde_json::to_string(&saved).map_err(|e| e.to_string()).and_then(|text| {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            // Write a temp file first, so a crash mid-write keeps the old index.
            let tmp = file.with_extension("json.tmp");
            std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &file).map_err(|e| e.to_string())
        });
        if let Err(e) = written {
            self.notice = Some(format!("Index not saved: {e}"));
        }
    }

    fn start_scan(&mut self, i: usize, ctx: &egui::Context) {
        let Some(root) = self.roots.get_mut(i) else { return };
        if root.job.is_some() {
            return;
        }
        if !root.path.is_dir() {
            self.notice = Some(format!("Folder not found (drive unplugged?): {}", root.path.display()));
            return;
        }
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let (path, worker_progress, ctx) = (root.path.clone(), progress.clone(), ctx.clone());
        std::thread::spawn(move || {
            let start = Instant::now();
            let kind = detect_cached(&path);
            let _ = worker_progress.drive.set(kind);
            ctx.request_repaint();
            let tree = scan(&path, kind.threads(), &worker_progress);
            let _ = tx.send(tree.map(|t| (t, start.elapsed().as_secs_f64() * 1000.0, kind)));
            ctx.request_repaint();
        });
        root.job = Some(Job { progress, result: rx, started: Instant::now() });
    }

    fn poll_jobs(&mut self) {
        let mut changed = false;
        for root in &mut self.roots {
            let Some(job) = &root.job else { continue };
            match job.result.try_recv() {
                Ok(Some((tree, scan_ms, kind))) => {
                    root.data = Some(Data { tree, scanned_at: now_secs(), scan_ms, drive: Some(kind) });
                    root.nav.clear();
                    root.job = None;
                    changed = true;
                }
                // Cancelled, or the scan thread died: keep the previous totals.
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => root.job = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if changed {
            self.save();
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Select(i) => self.selected = Some(i),
            Action::Scan(i) => self.start_scan(i, ctx),
            Action::Cancel(i) => {
                if let Some(job) = self.roots.get(i).and_then(|r| r.job.as_ref()) {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
            }
            Action::Remove(i) => {
                if i < self.roots.len() && self.roots[i].job.is_none() {
                    self.roots.remove(i);
                    self.selected = if self.roots.is_empty() { None } else { Some(i.min(self.roots.len() - 1)) };
                    self.save();
                }
            }
            Action::Enter(child) => {
                if let Some(root) = self.selected.and_then(|i| self.roots.get_mut(i)) {
                    root.nav.push(child);
                }
            }
            Action::Up(keep) => {
                if let Some(root) = self.selected.and_then(|i| self.roots.get_mut(i)) {
                    root.nav.truncate(keep);
                }
            }
            Action::SortBy(sort) => {
                if self.sort == sort {
                    self.descending = !self.descending;
                } else {
                    self.sort = sort;
                    self.descending = sort != Sort::Name;
                }
            }
        }
    }

    fn add_root(&mut self, path: PathBuf, ctx: &egui::Context) {
        let i = match self.roots.iter().position(|r| r.path == path) {
            Some(i) => i,
            None => {
                self.roots.push(Root { path, data: None, job: None, nav: Vec::new() });
                self.roots.len() - 1
            }
        };
        self.selected = Some(i);
        self.start_scan(i, ctx);
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("➕ Index a folder…").clicked() {
                if let Some(path) = rfd::FileDialog::new().set_title("Folder to index").pick_folder() {
                    self.add_root(path, &ui.ctx().clone());
                }
            }
            if let Some(notice) = self.notice.clone() {
                ui.colored_label(ui.visuals().warn_fg_color, notice);
                if ui.small_button("✖").clicked() {
                    self.notice = None;
                }
            }
        });
    }

    fn root_list(&self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.heading("Indexed folders");
        ui.separator();
        if self.roots.is_empty() {
            ui.weak("None yet.");
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for (i, root) in self.roots.iter().enumerate() {
                let name = root
                    .path
                    .file_name()
                    .map_or_else(|| root.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                let status = match (&root.job, &root.data) {
                    (Some(job), _) => format!("indexing… {} files", commas(job.progress.files.load(Ordering::Relaxed))),
                    (None, Some(d)) => format!("{} files · {} · {}", commas(d.tree.files), human(d.tree.bytes), age(d.scanned_at)),
                    (None, None) => "not indexed".to_string(),
                };

                // The whole row is one click target. The background shape is
                // reserved first so it paints behind the text drawn after it.
                let background = ui.painter().add(egui::Shape::Noop);
                let content = ui
                    .scope(|ui| {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            if root.job.is_some() {
                                ui.spinner();
                            }
                            ui.strong(name);
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.weak(status);
                        });
                        ui.add_space(4.0);
                    })
                    .response;
                let mut rect = content.rect;
                rect.set_right(ui.max_rect().right());
                let row = ui
                    .interact(rect, ui.scope_id().with(("root_row", i)), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(root.path.display().to_string());
                let fill = if self.selected == Some(i) {
                    ui.visuals().selection.bg_fill.gamma_multiply(0.45)
                } else if row.hovered() {
                    ui.visuals().widgets.hovered.weak_bg_fill
                } else {
                    egui::Color32::TRANSPARENT
                };
                ui.painter().set(background, egui::Shape::rect_filled(rect, 4.0, fill));
                if row.clicked() {
                    actions.push(Action::Select(i));
                }
                ui.add_space(2.0);
            }
        });
    }

    fn scanning_view(&self, ui: &mut egui::Ui, i: usize, root: &Root, job: &Job, actions: &mut Vec<Action>) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(48.0));
            ui.add_space(12.0);
            ui.heading("Indexing…");
            ui.label(root.path.display().to_string());
            ui.add_space(12.0);
            ui.label(format!(
                "{} folders read · {} files · {}",
                commas(job.progress.dirs.load(Ordering::Relaxed)),
                commas(job.progress.files.load(Ordering::Relaxed)),
                human(job.progress.bytes.load(Ordering::Relaxed)),
            ));
            ui.weak(format!("{:.1} s elapsed", job.started.elapsed().as_secs_f64()));
            match job.progress.drive.get() {
                Some(kind) => ui.weak(format!("Drive: {}, {} parallel reads", kind.label(), kind.threads())),
                None => ui.weak("Detecting drive type…"),
            };
            ui.add_space(12.0);
            ui.weak("This folder is locked until indexing finishes. Other indexed folders stay browsable.");
            ui.add_space(12.0);
            if ui.button("Cancel").clicked() {
                actions.push(Action::Cancel(i));
            }
        });
    }

    fn browse_view(&self, ui: &mut egui::Ui, i: usize, root: &Root, data: &Data, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            if ui.button("⟳ Rescan").clicked() {
                actions.push(Action::Scan(i));
            }
            if ui.button("🗑 Remove from list").on_hover_text("Forgets the saved totals. Files on the drive are not touched.").clicked() {
                actions.push(Action::Remove(i));
            }
            let drive = data.drive.map_or(String::new(), |k| format!(" · {}", k.label()));
            ui.weak(format!("Indexed {} in {:.0} ms{drive}", age(data.scanned_at), data.scan_ms));
        });
        ui.separator();

        // Breadcrumbs: root > child > grandchild.
        ui.horizontal_wrapped(|ui| {
            if ui.link(&data.tree.name).clicked() {
                actions.push(Action::Up(0));
            }
            let mut node = &data.tree;
            for (depth, &child) in root.nav.iter().enumerate() {
                let Some(next) = node.children.get(child) else { break };
                node = next;
                ui.label("›");
                if ui.link(&node.name).clicked() {
                    actions.push(Action::Up(depth + 1));
                }
            }
        });

        let node = node_at(&data.tree, &root.nav);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if !root.nav.is_empty() && ui.button("⬆ Up").clicked() {
                actions.push(Action::Up(root.nav.len() - 1));
            }
            ui.heading(format!("{} files · {}", commas(node.files), human(node.bytes)));
            ui.label(format!("in {} subfolders", commas(node.dirs)));
            if node.errors > 0 {
                ui.colored_label(ui.visuals().warn_fg_color, format!("{} unreadable entries skipped", commas(node.errors)));
            }
        });
        ui.separator();

        let mut order: Vec<usize> = (0..node.children.len()).collect();
        match self.sort {
            Sort::Name => {} // children are stored sorted by name
            Sort::Files => order.sort_by_key(|&c| node.children[c].files),
            Sort::Size => order.sort_by_key(|&c| node.children[c].bytes),
            Sort::Dirs => order.sort_by_key(|&c| node.children[c].dirs),
        }
        if self.descending {
            order.reverse();
        }

        let arrow = |sort: Sort| match (self.sort == sort, self.descending) {
            (true, true) => " ⏷",
            (true, false) => " ⏶",
            _ => "",
        };
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("folders").striped(true).num_columns(5).spacing([24.0, 6.0]).show(ui, |ui| {
                for (title, sort) in [("Folder", Sort::Name), ("Files", Sort::Files), ("Size", Sort::Size), ("Subfolders", Sort::Dirs)] {
                    if ui.button(format!("{title}{}", arrow(sort))).clicked() {
                        actions.push(Action::SortBy(sort));
                    }
                }
                ui.strong("Share of this folder");
                ui.end_row();

                let share = |bytes: u64| if node.bytes == 0 { 0.0 } else { bytes as f32 / node.bytes as f32 };
                for c in order {
                    let child = &node.children[c];
                    if ui.link(format!("📁 {}", child.name)).clicked() {
                        actions.push(Action::Enter(c));
                    }
                    ui.label(commas(child.files));
                    ui.label(human(child.bytes));
                    ui.label(commas(child.dirs));
                    ui.add(egui::ProgressBar::new(share(child.bytes)).desired_width(160.0).show_percentage());
                    ui.end_row();
                }
                if node.own_files > 0 {
                    ui.weak("(files directly in this folder)");
                    ui.label(commas(node.own_files));
                    ui.label(human(node.own_bytes));
                    ui.label("");
                    ui.add(egui::ProgressBar::new(share(node.own_bytes)).desired_width(160.0).show_percentage());
                    ui.end_row();
                }
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_jobs();
        let ctx = ui.ctx().clone();
        if self.roots.iter().any(|r| r.job.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });

        let mut actions = Vec::new();
        egui::Panel::left("roots").default_size(260.0).show(ui, |ui| self.root_list(ui, &mut actions));
        egui::CentralPanel::default().show(ui, |ui| {
            let Some((i, root)) = self.selected.and_then(|i| self.roots.get(i).map(|r| (i, r))) else {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.heading("Index a folder to see its file counts and sizes");
                    ui.label("Pick a drive or folder once. Every subfolder's totals are then instant.");
                });
                return;
            };
            match (&root.job, &root.data) {
                (Some(job), _) => self.scanning_view(ui, i, root, job, &mut actions),
                (None, Some(data)) => self.browse_view(ui, i, root, data, &mut actions),
                (None, None) => {
                    ui.label(format!("{} is not indexed.", root.path.display()));
                    ui.horizontal(|ui| {
                        if ui.button("Index now").clicked() {
                            actions.push(Action::Scan(i));
                        }
                        if ui.button("Remove from list").clicked() {
                            actions.push(Action::Remove(i));
                        }
                    });
                }
            }
        });
        for action in actions {
            self.apply(action, &ctx);
        }
    }
}

/// Sets the window, taskbar and Dock icon. Without it eframe shows its own
/// default logo while the app runs. macOS gets the version with Apple's
/// 100 px margin so it matches the size of other Dock icons.
fn window_icon(builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
    let png: &[u8] = if cfg!(target_os = "macos") {
        include_bytes!("../assets/icon-macos-256.png")
    } else {
        include_bytes!("../assets/icon-256.png")
    };
    match eframe::icon_data::from_png_bytes(png) {
        Ok(icon) => builder.with_icon(icon),
        Err(_) => builder,
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: window_icon(
            egui::ViewportBuilder::default().with_inner_size([1000.0, 640.0]).with_min_inner_size([640.0, 400.0]),
        ),
        ..Default::default()
    };
    eframe::run_native(
        "Crabacus",
        options,
        Box::new(|cc| {
            let mut app = App::load();
            // Folders passed as arguments (or dropped on the executable in
            // Windows Explorer) are indexed at startup.
            for arg in std::env::args_os().skip(1) {
                let path = PathBuf::from(arg);
                if path.is_dir() {
                    app.add_root(path.canonicalize().unwrap_or(path), &cc.egui_ctx);
                }
            }
            Ok(Box::new(app))
        }),
    )
}
