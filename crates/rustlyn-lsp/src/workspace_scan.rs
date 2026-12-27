//! Parallel C# source file discovery for `Session::reindex`.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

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

/// Whether a folder of this name is passed over.
fn is_skipped_folder(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with('~')
        || SKIPPED_DIRS
            .iter()
            .any(|&skip| skip.eq_ignore_ascii_case(name))
}

/// Whether [`discover_cs_files`] passes over a file, given relative to the
/// root: it is in a folder that is not looked into.
#[must_use]
pub fn is_skipped(inside: &Path) -> bool {
    inside
        .parent()
        .into_iter()
        .flat_map(Path::components)
        .any(|part| match part {
            Component::Normal(name) => is_skipped_folder(&name.to_string_lossy()),
            _ => false,
        })
}

/// A folder to look into, with where the links on the way to it are and
/// lead, as the file system knows them.
struct Folder {
    path: PathBuf,
    links: Arc<Vec<PathBuf>>,
}

impl Folder {
    /// The folder the link `path` in this one leads to; `None` where the way
    /// there came through it already, and would go round for ever.
    fn through(&self, path: PathBuf) -> Option<Self> {
        let from = std::fs::canonicalize(&self.path).ok()?;
        let to = std::fs::canonicalize(&path).ok()?;
        let mut links = self.links.to_vec();
        links.push(from);
        if links.iter().any(|been| been.starts_with(&to)) {
            return None;
        }
        links.push(to);
        Some(Self {
            path,
            links: Arc::new(links),
        })
    }
}

/// Walks `root` in parallel and collects all workspace `.cs` file paths,
/// those a link leads to among them, as a build does.
#[must_use]
pub fn discover_cs_files(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() {
        return Vec::new();
    }

    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_SCAN_WORKERS);

    let start = Folder {
        path: root.to_path_buf(),
        links: Arc::default(),
    };
    let state = Mutex::new((vec![start], 0usize));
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
                    if let Ok(entries) = std::fs::read_dir(&current.path) {
                        for entry in entries.flatten() {
                            let Ok(kind) = entry.file_type() else {
                                continue;
                            };
                            let file_name = entry.file_name();
                            let name = file_name.to_string_lossy();
                            // What a link leads to, a junction among them.
                            let (is_link, kind) = if kind.is_symlink() {
                                let Ok(there) = std::fs::metadata(entry.path()) else {
                                    continue;
                                };
                                (true, there.file_type())
                            } else {
                                (false, kind)
                            };
                            if kind.is_dir() {
                                if is_skipped_folder(&name) {
                                    continue;
                                }
                                if is_link {
                                    subdirs.extend(current.through(entry.path()));
                                } else {
                                    subdirs.push(Folder {
                                        path: entry.path(),
                                        links: current.links.clone(),
                                    });
                                }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A link to a folder: on Windows a junction, which takes no rights.
    fn link(from: &Path, to: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, from).expect("a link");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([from, to].map(|path| path.to_string_lossy().replace('/', "\\")))
                .output()
                .expect("cmd");
            assert!(made.status.success(), "{made:?}");
        }
    }

    #[test]
    fn links_are_followed_and_not_round_and_round() {
        let dir = std::env::temp_dir().join(format!("rustlyn-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let write = |name: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("created");
            std::fs::write(path, "class A { }").expect("written");
        };
        for name in [
            "App/Use.cs",
            "Shared/Extra.cs",
            "Shared/Deep/More.cs",
            "App/obj/No.cs",
        ] {
            write(name);
        }
        link(&dir.join("App/Linked"), &dir.join("Shared"));
        link(&dir.join("App/bin"), &dir.join("Shared"));
        // Up, to itself, and to one another.
        link(&dir.join("App/Up"), &dir.join("App"));
        link(&dir.join("Shared/Back"), &dir.join("App"));

        let root = dir.join("App");
        let found: Vec<String> = discover_cs_files(&root)
            .iter()
            .map(|path| {
                let inside = path.strip_prefix(&root).expect("inside");
                inside.to_string_lossy().replace('\\', "/")
            })
            .collect();
        assert_eq!(found, ["Linked/Deep/More.cs", "Linked/Extra.cs", "Use.cs"]);
        assert!(is_skipped(Path::new("obj/No.cs")) && !is_skipped(Path::new("obj.cs")));
        // The links first: what they lead to is not theirs to delete.
        for name in ["App/Linked", "App/bin", "App/Up", "Shared/Back"] {
            let link = dir.join(name);
            let _ = std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
