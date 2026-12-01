//! Parallel directory scanner that returns a tree of folder totals.
//!
//! The scanner only reads: `read_dir` plus one metadata call per file. It
//! never opens, writes, moves or deletes anything under the scanned folder.
//! Symlinks are counted as files and never followed, so loops are impossible.
//! Sizes are logical bytes (file length), not allocated disk blocks.

pub mod drive;

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;

/// One folder. `files`, `bytes` and `dirs` include everything beneath it.
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Node {
    pub name: String,
    /// Files directly inside this folder.
    pub own_files: u64,
    /// Bytes of the files directly inside this folder.
    pub own_bytes: u64,
    pub files: u64,
    pub bytes: u64,
    pub dirs: u64,
    /// Entries or folders that could not be read (permissions, I/O errors).
    pub errors: u64,
    pub children: Vec<Node>,
}

/// Live counters a UI can read while a scan runs, plus the cancel switch.
#[derive(Default)]
pub struct Progress {
    pub dirs: AtomicU64,
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
    /// Set once the drive type is known, before the walk starts.
    pub drive: std::sync::OnceLock<drive::DriveKind>,
}

struct Record {
    id: usize,
    parent: usize,
    name: String,
    own_files: u64,
    own_bytes: u64,
    errors: u64,
}

struct Shared<'a> {
    stack: Mutex<Vec<(PathBuf, usize, usize)>>, // (path, id, parent id)
    wake: Condvar,
    /// Folders queued or being read. Zero means the walk is finished.
    pending: AtomicUsize,
    next_id: AtomicUsize,
    progress: &'a Progress,
}

const NO_PARENT: usize = usize::MAX;

fn worker(shared: &Shared) -> Vec<Record> {
    let mut records = Vec::new();
    let mut subdirs: Vec<(PathBuf, usize, usize)> = Vec::new();
    loop {
        let (dir, id, parent) = {
            let mut stack = shared.stack.lock().unwrap();
            loop {
                if let Some(item) = stack.pop() {
                    break item;
                }
                if shared.pending.load(Ordering::Acquire) == 0 {
                    return records;
                }
                stack = shared.wake.wait(stack).unwrap();
            }
        };

        let mut record = Record {
            id,
            parent,
            name: dir
                .file_name()
                .map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned()),
            own_files: 0,
            own_bytes: 0,
            errors: 0,
        };

        // After a cancel, queued folders are popped and dropped unread, so
        // the stack drains and every worker exits.
        if !shared.progress.cancel.load(Ordering::Relaxed) {
            match fs::read_dir(&dir) {
                Ok(entries) => {
                    for entry in entries {
                        let Ok(entry) = entry else {
                            record.errors += 1;
                            continue;
                        };
                        // The file type comes from the directory entry on
                        // Linux, macOS and Windows: no extra syscall.
                        let Ok(file_type) = entry.file_type() else {
                            record.errors += 1;
                            continue;
                        };
                        if file_type.is_dir() {
                            let child = shared.next_id.fetch_add(1, Ordering::Relaxed);
                            subdirs.push((entry.path(), child, id));
                        } else {
                            record.own_files += 1;
                            // Windows: the size is in the directory entry.
                            // Unix: one lstat per file.
                            match entry.metadata() {
                                Ok(meta) => record.own_bytes += meta.len(),
                                Err(_) => record.errors += 1,
                            }
                        }
                    }
                }
                Err(_) => record.errors += 1,
            }
        }

        shared.progress.dirs.fetch_add(1, Ordering::Relaxed);
        shared.progress.files.fetch_add(record.own_files, Ordering::Relaxed);
        shared.progress.bytes.fetch_add(record.own_bytes, Ordering::Relaxed);
        records.push(record);

        if !subdirs.is_empty() {
            shared.pending.fetch_add(subdirs.len(), Ordering::AcqRel);
            shared.stack.lock().unwrap().append(&mut subdirs);
            shared.wake.notify_all();
        }
        if shared.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Last folder done. Take the lock so no worker misses the wake.
            let _guard = shared.stack.lock().unwrap();
            shared.wake.notify_all();
        }
    }
}

/// Scans `root` with `threads` workers. Returns `None` when cancelled.
pub fn scan(root: &Path, threads: usize, progress: &Progress) -> Option<Node> {
    let shared = Shared {
        stack: Mutex::new(vec![(root.to_path_buf(), 0, NO_PARENT)]),
        wake: Condvar::new(),
        pending: AtomicUsize::new(1),
        next_id: AtomicUsize::new(1),
        progress,
    };
    let records: Vec<Record> = thread::scope(|scope| {
        let handles: Vec<_> = (0..threads.max(1)).map(|_| scope.spawn(|| worker(&shared))).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    if progress.cancel.load(Ordering::Relaxed) {
        return None;
    }

    // A child's id is always larger than its parent's id. Walking ids from
    // high to low therefore finishes every child before its parent needs it.
    let mut slots: Vec<Option<(usize, Node)>> = Vec::new();
    slots.resize_with(shared.next_id.load(Ordering::Relaxed), || None);
    for r in records {
        let node = Node {
            name: r.name,
            own_files: r.own_files,
            own_bytes: r.own_bytes,
            files: r.own_files,
            bytes: r.own_bytes,
            dirs: 0,
            errors: r.errors,
            children: Vec::new(),
        };
        slots[r.id] = Some((r.parent, node));
    }
    for id in (1..slots.len()).rev() {
        let Some((parent, mut node)) = slots[id].take() else { continue };
        node.children.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        if let Some(Some((_, p))) = slots.get_mut(parent) {
            p.files += node.files;
            p.bytes += node.bytes;
            p.dirs += node.dirs + 1;
            p.errors += node.errors;
            p.children.push(node);
        }
    }
    let (_, mut root_node) = slots[0].take()?;
    root_node.children.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    root_node.name = root.display().to_string();
    Some(root_node)
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 1234567 becomes "1,234,567".
pub fn commas(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
