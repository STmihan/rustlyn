//! Parallel C# source file discovery for `Session::reindex`.

use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

/// Directories skipped during workspace `.cs` scanning (build outputs, Unity
/// caches, VCS/tooling directories). Package sources are discovered separately
/// by `rustlyn_ide::project::Project`.
const SKIPPED_DIRS: &[&str] = &[
    "Library",
    "Temp",
    "obj",
    "bin",
    "Logs",
    "node_modules",
    "PackageCache",
    "UserSettings",
    "Builds",
];

const MAX_SCAN_WORKERS: usize = 16;

/// Walks `root` in parallel and collects all workspace `.cs` file paths.
#[must_use]
pub fn discover_cs_files(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() {
        return Vec::new();
    }

    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_SCAN_WORKERS);

    let state = Mutex::new((vec![root.to_path_buf()], 0usize));
    let ready = Condvar::new();
    let collected: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let current = {
                        let mut guard = state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if let Some(next) = guard.0.pop() {
                                guard.1 += 1;
                                break Some(next);
                            }
                            if guard.1 == 0 {
                                break None;
                            }
                            guard = ready
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };
                    let Some(current) = current else { break };

                    let mut subdirs = Vec::new();
                    if let Ok(entries) = std::fs::read_dir(&current) {
                        for entry in entries.flatten() {
                            let Ok(kind) = entry.file_type() else {
                                continue;
                            };
                            let file_name = entry.file_name();
                            let name = file_name.to_string_lossy();
                            if kind.is_dir() {
                                if name.starts_with('.')
                                    || name.ends_with('~')
                                    || SKIPPED_DIRS
                                        .iter()
                                        .any(|&skip| skip.eq_ignore_ascii_case(&name))
                                {
                                    continue;
                                }
                                subdirs.push(entry.path());
                            } else if kind.is_file()
                                && Path::new(name.as_ref())
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cs"))
                            {
                                local.push(entry.path());
                            }
                        }
                    }

                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.1 -= 1;
                    if !subdirs.is_empty() {
                        guard.0.extend(subdirs);
                        ready.notify_all();
                    } else if guard.0.is_empty() && guard.1 == 0 {
                        ready.notify_all();
                    }
                }
                if !local.is_empty() {
                    collected
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend(local);
                }
            });
        }
    });

    let mut files = collected
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    files.sort();
    files
}
