//! What is compiled: a project, its references, its files, and the source
//! generators that write more of them.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustlyn_ide::generators::{
    GeneratedSource, Generation, GeneratorInput, Generators, SourceGenerator,
};
use rustlyn_ide::project::Project;
use rustlyn_ide::semantic::Semantic;
use rustlyn_syntax::{SyntaxKind, SyntaxNode};

/// The files by path: what is on the disk of an imagined machine.
pub type Texts = BTreeMap<PathBuf, Arc<str>>;

/// Deep enough for any code the corpus has.
const STACK: usize = 256 << 20;

/// A small generator of random numbers (splitmix64): the same seed gives the
/// same run everywhere.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next() % bound as u64) as usize
    }

    /// Whether something of `percent` chances in a hundred happens.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> Option<&'a T> {
        (!of.is_empty()).then(|| &of[self.below(of.len())])
    }
}

/// How many threads compare: each has the bodies of a file at a time.
fn most_threads() -> usize {
    std::env::var("REBUILD_THREADS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(8)
}

/// `f` of each of `items`, side by side, in order.
pub fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .min(items.len().max(1))
        .min(most_threads());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut found: Vec<(usize, R)> = std::thread::scope(|scope| {
        let running: Vec<_> = (0..threads)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(scope, || {
                        let mut own = Vec::new();
                        loop {
                            let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(item) = items.get(at) else {
                                return own;
                            };
                            own.push((at, f(item)));
                        }
                    })
                    .expect("a thread")
            })
            .collect();
        running
            .into_iter()
            .flat_map(|thread| match thread.join() {
                Ok(own) => own,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, result)| result).collect()
}

/// Which generators run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Writes {
    Nothing,
    /// Shown what files declare.
    Declarations,
    /// Shown bodies as well: the way without skeletons.
    Bodies,
}

/// Writes what no single file decides: for each partial class how many
/// members its parts have together, and for each assembly a list of its
/// types. So an edit of one file changes code generated for others.
struct Counts(Writes);

fn type_kind(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::RecordStructDeclaration
            | SyntaxKind::EnumDeclaration
    )
}

/// The top-level types under `scope`, each with its namespace.
fn top_types(scope: &SyntaxNode, namespace: &str, found: &mut Vec<(String, SyntaxNode)>) {
    for child in scope.children() {
        match child.kind() {
            SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration => {
                let name: String = child
                    .children()
                    .find(|node| {
                        matches!(
                            node.kind(),
                            SyntaxKind::QualifiedName | SyntaxKind::IdentifierName
                        )
                    })
                    .map(|node| node.text().split_whitespace().collect())
                    .unwrap_or_default();
                let inner = if namespace.is_empty() {
                    name
                } else {
                    format!("{namespace}.{name}")
                };
                top_types(&child, &inner, found);
            }
            kind if type_kind(kind) => found.push((namespace.to_owned(), child)),
            _ => {}
        }
    }
}

pub fn name_of(ty: &SyntaxNode) -> Option<String> {
    ty.child_tokens()
        .find(|token| token.kind() == SyntaxKind::IdentifierToken && !token.is_missing())
        .map(|token| token.text().to_owned())
}

impl SourceGenerator for Counts {
    fn name(&self) -> &str {
        "Counts"
    }

    #[cfg(not(feature = "before"))]
    fn reads_bodies(&self) -> bool {
        self.0 == Writes::Bodies
    }

    fn generate(&self, input: &GeneratorInput<'_>) -> Vec<GeneratedSource> {
        let mut parts: BTreeMap<(u16, String, String), usize> = BTreeMap::new();
        let mut all: BTreeMap<u16, Vec<String>> = BTreeMap::new();
        for file in input.files() {
            let mut types = Vec::new();
            top_types(&file.tree.root(), "", &mut types);
            for (namespace, ty) in types {
                let Some(name) = name_of(&ty) else { continue };
                all.entry(file.assembly).or_default().push(name.clone());
                let partial = ty
                    .child_tokens()
                    .any(|token| token.text() == "partial" && !token.is_missing());
                if partial
                    && ty.kind() == SyntaxKind::ClassDeclaration
                    && ty.child_of_kind(SyntaxKind::TypeParameterList).is_none()
                {
                    *parts.entry((file.assembly, namespace, name)).or_default() +=
                        ty.children().count();
                }
            }
        }
        let mut written = Vec::new();
        for ((assembly, namespace, name), count) in parts {
            let class = format!(
                "partial class {name} {{ internal const int ZqMembers = {count}; internal int Zq{} => ZqMembers; }}",
                count % 14
            );
            let text = if namespace.is_empty() {
                class
            } else {
                format!("namespace {namespace} {{ {class} }}")
            };
            written.push(GeneratedSource {
                assembly,
                hint: format!("{namespace}.{name}.g.cs"),
                text,
            });
        }
        for (assembly, mut names) in all {
            names.sort();
            names.dedup();
            let count = names.len();
            let last = names.last().cloned().unwrap_or_default();
            written.push(GeneratedSource {
                assembly,
                hint: "ZqTypes.g.cs".into(),
                text: format!(
                    "internal static class ZqTypes {{ public const int Count = {count}; public const string Last = \"{last}\"; public static int {last}_Zq; }}"
                ),
            });
        }
        written
    }
}

/// A project to edit.
pub struct World {
    pub project: Project,
    pub references: Vec<(PathBuf, Arc<[u8]>)>,
    pub root: PathBuf,
    pub writes: Writes,
}

impl World {
    /// The files and options of a compiler's response file.
    pub fn of_response_file(path: &Path) -> (Self, Texts) {
        let mut symbols = Vec::new();
        let mut version = String::new();
        let mut nullable = false;
        let mut references = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        let response = std::fs::read_to_string(path).expect("the response file");
        for line in response.lines() {
            let line = line.trim();
            let unquoted = |text: &str| text.trim_matches('"').to_owned();
            if let Some(list) = line.strip_prefix("/define:") {
                symbols.extend(list.split(';').map(str::to_owned));
            } else if let Some(said) = line.strip_prefix("/langversion:") {
                version = said.to_owned();
            } else if let Some(said) = line.strip_prefix("/nullable:") {
                nullable = matches!(said, "enable" | "annotations");
            } else if let Some(reference) = line.strip_prefix("/r:") {
                references.push(PathBuf::from(unquoted(reference)));
            } else if !line.starts_with("/") || line.ends_with(".cs") {
                if !line.is_empty() {
                    files.push(PathBuf::from(unquoted(line)));
                }
            }
        }
        // Everything under one folder, whatever machine it is.
        let common = common_folder(&files);
        let root = PathBuf::from("/p");
        let texts: Texts = files
            .iter()
            .filter_map(|file| {
                let text = std::fs::read(file).ok()?;
                let text = String::from_utf8_lossy(&text);
                let text = text.trim_start_matches('\u{feff}');
                let relative = file.strip_prefix(&common).unwrap_or(file);
                Some((root.join(relative), Arc::from(text)))
            })
            .collect();
        let world = Self::new(root, symbols, version, nullable, read_all(&references));
        (world, texts)
    }

    pub fn new(
        root: PathBuf,
        symbols: Vec<String>,
        version: String,
        nullable: bool,
        references: Vec<(PathBuf, Arc<[u8]>)>,
    ) -> Self {
        // What `Project` is made of differs between versions; an empty folder
        // is found as one with nothing in it by all of them.
        let empty = std::env::temp_dir().join(format!("rebuild-empty-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&empty);
        let mut project = Project::discover(&empty, &[]);
        let _ = std::fs::remove_dir(&empty);
        project.roots = Vec::new();
        project.files = Vec::new();
        project.references = references.iter().map(|(path, _)| path.clone()).collect();
        project.symbols = symbols;
        project.generated = String::new();
        project.assemblies = vec!["One".into()];
        project.owned_files = Vec::new();
        project.owned_folders = vec![
            (root.clone(), 0),
            (output(&root).join("One"), 0),
            (output(&root).join("Two"), 1),
        ];
        project.language_versions = vec![version];
        project.assembly_nullable = vec![nullable];
        project.assembly_references = vec![Vec::new()];
        Self {
            project,
            references,
            root,
            writes: Writes::Nothing,
        }
    }

    /// A project as the editor finds it, which `root` is the folder of. A
    /// reference under the first folder of `moved` is read from the second:
    /// for a copy on another machine.
    pub fn discover(root: &Path, moved: Option<(&str, &str)>) -> (Self, Texts) {
        let mut project = Project::discover(root, &[]);
        if let Some((from, to)) = moved {
            for reference in &mut project.references {
                if let Ok(rest) = reference.strip_prefix(from) {
                    *reference = Path::new(to).join(rest);
                }
            }
        }
        let mut known = Vec::new();
        for folder in ["Assets", "Packages"] {
            rustlyn_ide::project::files_under(&root.join(folder), &mut known);
        }
        if known.is_empty() {
            rustlyn_ide::project::files_under(root, &mut known);
        }
        known.retain(|path| path.extension().is_some_and(|extension| extension == "cs"));
        let files = rustlyn_ide::project::compiled_files(&project, &known);
        let texts = parallel(&files, |file| {
            let text = std::fs::read(file).ok()?;
            let text = String::from_utf8_lossy(&text);
            Some((
                file.clone(),
                Arc::<str>::from(text.trim_start_matches('\u{feff}')),
            ))
        });
        let references = read_all(&project.references);
        let missing = project.references.len() - references.len();
        if missing > 0 {
            println!("{missing} references are not there");
            for path in project.references.iter().filter(|path| !path.exists()).take(5) {
                println!("  {}", path.display());
            }
        }
        for (at, name) in project.assemblies.clone().iter().enumerate() {
            let folder = output(root).join(name);
            project.owned_folders.push((folder, at as u16));
        }
        let world = Self {
            project,
            references,
            root: root.to_owned(),
            writes: Writes::Nothing,
        };
        (world, texts.into_iter().flatten().collect())
    }

    /// Puts one of the folders into an assembly of its own, which each of the
    /// two sees the other from.
    pub fn split(&mut self, texts: &Texts, rng: &mut Rng) {
        let mut folders: HashMap<&Path, usize> = HashMap::new();
        for path in texts.keys() {
            for folder in path.ancestors().skip(1) {
                if folder != self.root && folder.starts_with(&self.root) {
                    *folders.entry(folder).or_default() += 1;
                }
            }
        }
        let mut fitting: Vec<&Path> = folders
            .into_iter()
            .filter(|(_, count)| *count >= 3 && *count * 2 <= texts.len())
            .map(|(folder, _)| folder)
            .collect();
        fitting.sort();
        let Some(folder) = rng.pick(&fitting) else {
            return;
        };
        let folder = folder.to_path_buf();
        self.apart(folder);
    }

    /// Puts `folder` into an assembly of its own.
    pub fn apart(&mut self, folder: PathBuf) {
        self.project.owned_folders.push((folder, 1));
        self.project.assemblies = vec!["One".into(), "Two".into()];
        self.project.assembly_references = vec![vec![1], vec![0]];
        let version = self.project.language_versions[0].clone();
        self.project.language_versions.push(version);
        self.project.assembly_symbols =
            vec![Vec::new(), vec!["ZQ_TWO".to_owned(), "NET".to_owned()]];
        let nullable = self.project.assembly_nullable[0];
        self.project.assembly_nullable.push(!nullable);
    }

    /// The generators that write what `writes` says.
    pub fn generators(&self) -> Generators {
        match self.writes {
            Writes::Nothing => Generators::none(),
            writes => Generators::none().with(Counts(writes)),
        }
    }

    fn generation(&self) -> Generation {
        match self.writes {
            Writes::Nothing => Generation::none(),
            _ => Generation {
                generators: self.generators(),
                output: output(&self.root),
                skip: std::collections::HashSet::new(),
            },
        }
    }

    /// `texts` compiled, over `previous` where there is one.
    pub fn build(&self, texts: &Texts, previous: Option<&Semantic>) -> Semantic {
        let sources = texts
            .iter()
            .map(|(path, text)| (path.clone(), text.to_string()))
            .collect();
        Semantic::build_with(
            self.project.clone(),
            sources,
            &self.references,
            previous,
            &self.generation(),
        )
    }

    /// The files of `made`, those generated too, compiled from nothing in the
    /// order `made` has them.
    pub fn build_like(&self, made: &Semantic, texts: &Texts) -> Semantic {
        let mut paths: Vec<(usize, &Path)> = texts
            .keys()
            .map(PathBuf::as_path)
            .chain(made.generated_files())
            .map(|path| (made.tree_index(path).unwrap_or(usize::MAX), path))
            .collect();
        paths.sort();
        let sources = paths
            .into_iter()
            .map(|(_, path)| {
                let text = match texts.get(path) {
                    Some(text) => text.to_string(),
                    None => made.text(path).unwrap_or_default().to_owned(),
                };
                (path.to_path_buf(), text)
            })
            .collect();
        Semantic::build(self.project.clone(), sources, &self.references, None)
    }

    pub fn shown(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

fn output(root: &Path) -> PathBuf {
    root.join("obj").join("written")
}

fn read_all(references: &[PathBuf]) -> Vec<(PathBuf, Arc<[u8]>)> {
    parallel(references, |path| {
        Some((path.clone(), Arc::from(std::fs::read(path).ok()?)))
    })
    .into_iter()
    .flatten()
    .collect()
}

/// The assemblies of the newest framework installed.
pub fn framework() -> Vec<(PathBuf, Arc<[u8]>)> {
    read_all(&rustlyn_ide::project::framework_references(None))
}

fn common_folder(files: &[PathBuf]) -> PathBuf {
    let mut common = files
        .first()
        .and_then(|file| file.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    while !files.iter().all(|file| file.starts_with(&common)) {
        if !common.pop() {
            break;
        }
    }
    common
}

#[cfg(not(feature = "before"))]
pub fn edited_files(made: &Semantic) -> Option<usize> {
    made.edited_files()
}

/// It was not said then; every compilation counts as made of the last.
#[cfg(feature = "before")]
pub fn edited_files(_: &Semantic) -> Option<usize> {
    Some(0)
}
