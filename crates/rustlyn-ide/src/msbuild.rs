//! Asking MSBuild where a project keeps what it builds.
//!
//! Project files are read here without it (see [`crate::project`]), and the
//! two folders of a project are where they always are: `obj` and `bin` in
//! it. A repository may move them, in terms only an evaluation of the whole
//! project settles, and then the packages of a project — and the generators
//! they bring — are found only by asking. That starts a process which takes
//! the better part of a second, so it is asked only of a project whose files
//! mention what moves a folder, and once for as long as they stay the same.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::project::{normalized, stamp_of};

/// How long an evaluation may take: a first one of the day, with a cold
/// disk, takes seconds.
const TIMEOUT: Duration = Duration::from_secs(30);

/// What a project file says when a folder of the project is not in its
/// usual place.
const MOVES: [&str; 6] = [
    "BaseIntermediateOutputPath",
    "MSBuildProjectExtensionsPath",
    "UseArtifactsOutput",
    "ArtifactsPath",
    "BaseOutputPath",
    "OutputPath",
];

/// The files imported into every project below them.
const SHARED: [&str; 2] = ["Directory.Build.props", "Directory.Build.targets"];

/// The folder of `project` with what its restore and build leave for later
/// ones, `project.assets.json` first of all.
pub(crate) fn intermediate_folder(project: &Path) -> PathBuf {
    let usual = project.parent().unwrap_or(Path::new("")).join("obj");
    if usual.join("project.assets.json").is_file() {
        return usual;
    }
    property(project, "MSBuildProjectExtensionsPath").unwrap_or(usual)
}

/// The assembly `name` that a build of `project` made last, or `None` where
/// it was not built.
pub(crate) fn built_assembly(project: &Path, name: &str) -> Option<PathBuf> {
    let file = format!("{name}.dll");
    let mut found = Vec::new();
    // `bin/<configuration>/<framework>/`.
    let bin = project.parent()?.join("bin");
    for configuration in crate::project::subdirectories(&bin) {
        found.push(configuration.join(&file));
        for framework in crate::project::subdirectories(&configuration) {
            found.push(framework.join(&file));
        }
    }
    let newest = found
        .into_iter()
        .map(|path| (stamp_of(&path).1, path))
        .filter(|(modified, _)| *modified != 0)
        .max();
    match newest {
        Some((_, path)) => Some(path),
        None => property(project, "TargetPath").filter(|path| path.is_file()),
    }
}

/// The path `name` has in `project`, or `None` where nothing moves a folder
/// of the project, or MSBuild is not there or does not say.
fn property(project: &Path, name: &'static str) -> Option<PathBuf> {
    let files: Vec<PathBuf> = std::iter::once(project.to_path_buf())
        .chain(
            project
                .ancestors()
                .skip(1)
                .flat_map(|folder| SHARED.map(|name| folder.join(name))),
        )
        .filter(|path| path.is_file())
        .collect();
    let moves = files.iter().any(|path| {
        std::fs::read_to_string(path)
            .is_ok_and(|text| MOVES.iter().any(|property| text.contains(property)))
    });
    if !moves {
        return None;
    }
    let stamps: Vec<(u64, u128)> = files.iter().map(|path| stamp_of(path)).collect();

    type Answers = HashMap<(PathBuf, &'static str), (Vec<(u64, u128)>, Option<PathBuf>)>;
    static ANSWERS: Mutex<Option<Answers>> = Mutex::new(None);
    let key = (project.to_path_buf(), name);
    if let Ok(answers) = ANSWERS.lock()
        && let Some((of, answer)) = answers.as_ref().and_then(|answers| answers.get(&key))
        && *of == stamps
    {
        return answer.clone();
    }
    let answer = evaluate(project, name);
    if let Ok(mut answers) = ANSWERS.lock() {
        answers
            .get_or_insert_with(HashMap::new)
            .insert(key, (stamps, answer.clone()));
    }
    answer
}

fn evaluate(project: &Path, name: &str) -> Option<PathBuf> {
    let folder = project.parent()?;
    let mut command = Command::new("dotnet");
    command
        .arg("msbuild")
        .arg(project)
        .args(["-nologo", &format!("-getProperty:{name}")])
        // An SDK is chosen by the `global.json` above the project.
        .current_dir(folder)
        // Never this process's own: a language server talks over them.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if started.elapsed() < TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let path = text.trim();
    (!path.is_empty() && !path.contains('\n'))
        .then(|| normalized(&folder.join(crate::project::native_path(path))))
}
