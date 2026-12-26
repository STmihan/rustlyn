//! Checks of what Rustlyn keeps on disk. Built as an example of `rustlyn-ide`:
//! copy it to `crates/rustlyn-ide/examples/` of the version to check.
//!
//! ```text
//! cachelab project <dir> plain|sdk|unity [files]
//! cachelab assembly <cache> <dll> <out>
//! cachelab make <root> <cache>
//! cachelab check <root> <cache>
//! cachelab dump <root> <cache> <out>
//! cachelab sections <file>
//! cachelab fuzz <root> <pristine> <work> <out> compilation|outlines|generated <seed> <count>
//! cachelab race <root> <cache> <rounds> <tag>
//! cachelab threads <root> <cache> <rounds> <sessions>
//! cachelab saveloop <root> <cache> <rounds>
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustlyn_ide::Session;

// MARK: - memory asked for

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);

fn took(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
    LARGEST.fetch_max(size, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        took(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        took(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        took(size);
        unsafe { System.realloc(at, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

// MARK: - a random number

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit.max(1) as u64) as usize
    }
}

fn hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// MARK: - the project

fn sources(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !name.starts_with('.') && !["obj", "bin", "Library", "Temp"].contains(&&*name) {
                    folders.push(path);
                }
            } else if name.ends_with(".cs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn write_project(root: &Path, kind: &str, copies: usize) {
    std::fs::create_dir_all(root).expect("a folder");
    let put = |name: &str, text: String| std::fs::write(root.join(name), text).expect("written");
    if kind == "sdk" {
        put(
            "Lab.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup>\n    <TargetFramework>net8.0</TargetFramework>\n    <Nullable>enable</Nullable>\n    <ImplicitUsings>enable</ImplicitUsings>\n  </PropertyGroup>\n</Project>\n".into(),
        );
    }
    let folder = if kind == "unity" {
        // Generated code of two assemblies, some of it the same in both.
        for (assembly, at) in [("Assembly-CSharp", 0), ("Other", 1)] {
            let code = root.join("Temp/GeneratedCode").join(assembly).join("Maker");
            std::fs::create_dir_all(&code).expect("a folder");
            for (name, text) in [
                ("Same.g.cs".to_string(), "namespace Made { internal class Same { public int One; } }
".to_string()),
                (
                    format!("Own{at}.g.cs"),
                    format!("namespace Made {{ public class Own{at} {{ public static int Value{at} = {at}; }} }}
"),
                ),
            ] {
                std::fs::write(code.join(name), text).expect("written");
            }
        }
        for folder in ["ProjectSettings", "Assets/Other"] {
            std::fs::create_dir_all(root.join(folder)).expect("a folder");
        }
        put("ProjectSettings/ProjectVersion.txt", "m_EditorVersion: 2022.3.1f1
".into());
        put("Assets/Other/Other.asmdef", "{ \"name\": \"Other\" }
".into());
        put(
            "Assets/Other/Asks.cs",
            "public class Asks { public int Get() => Made.Own1.Value1 + Made.Own1.Missing; Made.Same same; }
".into(),
        );
        "Assets/"
    } else {
        ""
    };
    for at in 0..copies {
        put(
            &format!("{folder}Shapes{at}.cs"),
            format!(
                "// Shapes of set {at}.\nnamespace Lab.Set{at};\n\npublic interface IShape{at}\n{{\n    double Area();\n    string Label {{ get; }}\n}}\n\npublic abstract class Shape{at} : IShape{at}\n{{\n    protected readonly int seed = {at};\n    public abstract double Area();\n    public virtual string Label => \"shape{at}\";\n    public const int Limit = {limit};\n    public static int operator +(Shape{at} left, Shape{at} right) => left.seed + right.seed;\n}}\n\npublic sealed class Square{at} : Shape{at}\n{{\n    public Square{at}(double side) {{ Side = side; }}\n    public double Side {{ get; private set; }}\n    public override double Area() => Side * Side;\n    public override string Label => \"square{at}\";\n    public void Grow(ref double by, out double was, params int[] steps)\n    {{\n        was = Side;\n        foreach (var step in steps)\n        {{\n            Side += by * step;\n        }}\n    }}\n}}\n",
                limit = at * 10 + 7
            ),
        );
        put(
            &format!("{folder}Store{at}.cs"),
            format!(
                "using Lab.Set{at};\n\nnamespace Lab.Stores\n{{\n    public enum Mode{at} : byte {{ Idle, Run = 4, Stop = Run << 1 }}\n\n    public partial class Store{at}<T> where T : Shape{at}\n    {{\n        private readonly T[] items;\n        private int count;\n        public Store{at}(int size) {{ items = new T[size]; }}\n        public event System.Action<T> Added;\n        public int Count => count;\n        public T this[int index] => items[index];\n        public (int number, string label) First => (count, items[0].Label);\n        public bool Add(T item)\n        {{\n            if (count == items.Length) {{ return false; }}\n            items[count++] = item;\n            Added?.Invoke(item);\n            return true;\n        }}\n        [System.Obsolete(\"use Add\")]\n        public void Put(T item) {{ Add(item); }}\n    }}\n\n    public static class Extensions{at}\n    {{\n        public static double Total<T>(this Store{at}<T> store, int most = Shape{at}.Limit) where T : Shape{at}\n        {{\n            double total = 0;\n            for (int i = 0; i < store.Count && i < most; i++) {{ total += store[i].Area(); }}\n            return total;\n        }}\n    }}\n}}\n"
            ),
        );
        put(
            &format!("{folder}Use{at}.cs"),
            format!(
                "using Lab.Set{at};\nusing Lab.Stores;\n\nnamespace Lab.Uses\n{{\n    public record struct Point{at}(int X, int Y);\n\n    public class Use{at}\n    {{\n        public double Run()\n        {{\n            var store = new Store{at}<Square{at}>(4);\n            store.Added += one => System.Console.WriteLine(one.Label);\n            store.Add(new Square{at}(3));\n            store.Put(new Square{at}(4));\n            var first = store.First;\n            Mode{at} mode = Mode{at}.Run;\n            var point = new Point{at}(first.number, (int)mode);\n            int wrong = store.First.label;\n            double by = 1;\n            store[0].Grow(ref by, out var was, 1, 2, 3);\n            return store.Total() + point.X + was + Missing{at};\n        }}\n    }}\n}}\n"
            ),
        );
    }
}

// MARK: - what a session answers

type Answers = BTreeMap<String, String>;

/// Every answer of the compilation, by kind and place. `tables` adds the whole
/// symbol table, which holds what no question here is about.
fn answers(session: &Session, files: &[PathBuf], tables: bool) -> Answers {
    let mut all = Answers::new();
    let Some(semantic) = session.semantic() else {
        all.insert("none".into(), "no compilation".into());
        return all;
    };
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let text = semantic.text(path);
        all.insert(
            format!("text {name}"),
            text.map_or("none".into(), |text| {
                format!("{:016x}", hash(text.as_bytes()))
            }),
        );
        all.insert(
            format!("diagnostics {name}"),
            format!("{:?}", session.diagnostics(path, None)),
        );
        let bytes = std::fs::read(path).unwrap_or_default();
        let mut inside = false;
        let mut names = 0;
        for (at, byte) in bytes.iter().enumerate() {
            let is_name = byte.is_ascii_alphabetic() || *byte == b'_' || (inside && byte.is_ascii_digit());
            if is_name && !inside {
                names += 1;
                // Every third is enough, and three times as fast.
                if names % 3 == 0 {
                    let at = at as u32;
                    all.insert(
                        format!("definition {name}:{at}"),
                        format!("{:?}", session.definition_in(path, at, None)),
                    );
                    all.insert(
                        format!("describe {name}:{at}"),
                        format!("{:?}", session.describe(path, at, None)),
                    );
                }
            }
            inside = is_name;
        }
    }
    if tables {
        let compilation = semantic.compilation();
        let mut table = String::new();
        for symbol in compilation.symbols().iter() {
            let _ = writeln!(table, "{symbol:?}");
        }
        all.insert("table".into(), format!("{:016x}", hash(table.as_bytes())));
    }
    all
}

fn index_answers(session: &Session) -> Answers {
    let index = session.index();
    let mut all = Answers::new();
    for (at, file) in index.files().iter().enumerate() {
        all.insert(format!("file {at}"), format!("{file:?}"));
    }
    for (at, entry) in index.entries().iter().enumerate() {
        all.insert(format!("entry {at}"), format!("{entry:?}"));
    }
    all
}

/// The kinds of answers that differ, how many, and the first of them.
fn difference(expected: &Answers, found: &Answers) -> Option<(String, String)> {
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut first = String::new();
    let none = String::from("(nothing)");
    let keys: std::collections::BTreeSet<&String> = expected.keys().chain(found.keys()).collect();
    for key in keys {
        let (a, b) = (
            expected.get(key).unwrap_or(&none),
            found.get(key).unwrap_or(&none),
        );
        if a != b {
            *kinds.entry(key.split(' ').next().unwrap_or(key)).or_default() += 1;
            if first.is_empty() || first.starts_with("table") || first.starts_with("text") {
                let cut = |text: &str| text.chars().take(300).collect::<String>();
                first = format!("{key}: {} => {}", cut(a), cut(b));
            }
        }
    }
    (!kinds.is_empty()).then(|| {
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}:{n}")).collect();
        (kinds.join(","), first)
    })
}

fn session(root: &Path, cache: &Path) -> Session {
    Session::new(root, Some(cache.to_path_buf()), Vec::new())
}

/// Compiles from nothing, saves, and answers.
fn made(root: &Path, cache: &Path, files: &[PathBuf], tables: bool) -> Answers {
    let session = session(root, cache);
    session.reindex(files);
    session.compile(files);
    session.save_compilation().expect("saved");
    answers(&session, files, tables)
}

// MARK: - the layout of the file, for saying where the damage is

fn sections(bytes: &[u8]) -> Vec<(usize, usize, String)> {
    const NAMES: [&str; 7] = [
        "head",
        "loaded",
        "tables",
        "trees",
        "arena",
        "names",
        "declarations",
    ];
    let long = |at: usize| -> Option<usize> {
        let bytes = bytes.get(at..at + 8)?;
        usize::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok()
    };
    let mut found = Vec::new();
    let Some(header) = long(0).filter(|&length| length < bytes.len()) else {
        return vec![(0, bytes.len(), "unknown".into())];
    };
    found.push((0, 8 + header, "header".to_string()));
    let mut at = 8 + header;
    found.push((at, at + 12, "magic".to_string()));
    at += 12;
    while at < bytes.len() {
        let kind = usize::from(bytes[at]);
        let Some(length) = long(at + 1).filter(|&length| length <= bytes.len() - at - 9) else {
            return vec![(0, bytes.len(), "unknown".into())];
        };
        let name = NAMES.get(kind).copied().unwrap_or("unknown");
        found.push((at, at + 9 + length, name.to_string()));
        at += 9 + length;
    }
    found
}

struct Damage {
    bytes: Vec<u8>,
    kind: &'static str,
    at: usize,
    what: String,
}

fn damage(pristine: &[u8], other: &[u8], random: &mut Random, target: &str, case: usize) -> Damage {
    let parts = if target == "compilation" {
        sections(pristine)
    } else {
        vec![(0, pristine.len(), target.to_string())]
    };
    let length = pristine.len();
    let mut bytes = pristine.to_vec();
    let kinds = [
        "bit", "bit", "bit", "bit", "byte", "sector0", "page0", "tail0", "garbage", "cut",
        "boundary", "swap", "repeat", "drop", "huge", "varint", "append", "empty", "noise", "torn",
        "shift",
    ];
    let kind = kinds[case % kinds.len()];
    let mut at = random.below(length);
    let mut what = String::new();
    let zero = |bytes: &mut Vec<u8>, at: usize, size: usize| {
        let from = at / size * size;
        let to = (from + size).min(bytes.len());
        bytes[from..to].fill(0);
        from
    };
    let part = parts[random.below(parts.len())].clone();
    // Every other case is even over the parts, not over the bytes: most of the
    // file is what came out of the referenced assemblies.
    if case / kinds.len() % 2 == 1 {
        let names: std::collections::BTreeSet<&str> = parts.iter().map(|part| &*part.2).collect();
        let name = names.iter().nth(random.below(names.len())).expect("a name");
        let named: Vec<_> = parts.iter().filter(|part| part.2 == *name).collect();
        let part = named[random.below(named.len())];
        at = part.0 + random.below(part.1 - part.0);
    }
    let second = parts[random.below(parts.len())].clone();
    match kind {
        "bit" => {
            let bit = random.below(8);
            bytes[at] ^= 1 << bit;
            what = format!("bit {bit}");
        }
        "byte" => bytes[at] = random.next() as u8,
        "sector0" => at = zero(&mut bytes, at, 512),
        "page0" => at = zero(&mut bytes, at, 4096),
        "tail0" => bytes[at..].fill(0),
        "garbage" => {
            let to = (at + 1 + random.below(64)).min(length);
            for byte in &mut bytes[at..to] {
                *byte = random.next() as u8;
            }
        }
        "cut" => bytes.truncate(at),
        "boundary" => {
            at = part.0;
            bytes.truncate(at);
        }
        "swap" => {
            let (a, b) = if part.0 <= second.0 { (&part, &second) } else { (&second, &part) };
            at = a.0;
            what = format!("{} with {}", a.2, b.2);
            if a.0 != b.0 {
                bytes = [
                    &pristine[..a.0],
                    &pristine[b.0..b.1],
                    &pristine[a.1..b.0],
                    &pristine[a.0..a.1],
                    &pristine[b.1..],
                ]
                .concat();
            }
        }
        "repeat" => {
            at = part.0;
            what = part.2.clone();
            bytes = [&pristine[..part.1], &pristine[part.0..part.1], &pristine[part.1..]].concat();
        }
        "drop" => {
            at = part.0;
            what = part.2.clone();
            bytes = [&pristine[..part.0], &pristine[part.1..]].concat();
        }
        "huge" => {
            // The length of a part, or eight bytes anywhere.
            at = if part.0 == 0 { 0 } else { part.0 + 1 };
            let value = [u64::MAX, 1 << 62, 1 << 40, 1 << 32, length as u64][random.below(5)];
            let to = (at + 8).min(length);
            bytes[at..to].copy_from_slice(&value.to_le_bytes()[..to - at]);
            what = format!("{value:#x} for the length of {}", part.2);
        }
        "varint" => {
            let to = (at + 1 + random.below(9)).min(length);
            bytes[at..to].fill(0xff);
        }
        "append" => {
            at = length;
            bytes.extend((0..1 + random.below(4096)).map(|_| random.next() as u8));
        }
        "empty" => {
            at = 0;
            bytes.clear();
        }
        "noise" => {
            at = 0;
            for byte in &mut bytes {
                *byte = random.next() as u8;
            }
        }
        "torn" => {
            // The new file up to a page, the old one after it.
            at = at / 4096 * 4096;
            bytes.truncate(at);
            bytes.extend_from_slice(other.get(at..).unwrap_or_default());
        }
        _ => {
            bytes.remove(at);
        }
    }
    let region = parts
        .iter()
        .find(|part| part.0 <= at && at < part.1)
        .map_or("end", |part| part.2.as_str());
    Damage {
        kind,
        at,
        what: format!("{region} {what}"),
        bytes,
    }
}

fn json(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 32 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const FILE_OF: [(&str, &str); 3] = [
    ("compilation", "compilation.bin"),
    ("outlines", "outlines.bin"),
    ("generated", "generated-files.bin"),
];

/// Runs cases `from..to`, a line of the output for each, `started` before it.
fn fuzz_child(args: &[String]) {
    let (root, pristine, work) = (Path::new(&args[0]), Path::new(&args[1]), Path::new(&args[2]));
    let target = args[4].as_str();
    let seed: u64 = args[5].parse().expect("a seed");
    let (from, to): (usize, usize) = (args[6].parse().expect("n"), args[7].parse().expect("n"));
    let mut out = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&args[3])
        .expect("the output");
    let files = sources(root);
    let file = FILE_OF.iter().find(|(name, _)| *name == target).expect("a target").1;
    let good = std::fs::read(pristine.join(file)).expect("the pristine file");
    let other = std::fs::read(pristine.join(format!("{file}.other"))).unwrap_or_default();
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work).expect("a folder");
    let nowhere = work.join("nowhere");
    // The list of generated files is also kept in the memory of the process:
    // what to expect was worked out by another.
    let expected = if target == "generated" {
        std::fs::read_to_string(Path::new(&args[3]).with_extension("expected"))
            .expect("what to expect")
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    } else {
        made(root, &nowhere, &files, true)
    };
    let expected_index = {
        let session = session(root, &nowhere);
        session.reindex(&files);
        index_answers(&session)
    };
    std::panic::set_hook(Box::new(|_| {}));
    for case in from..to {
        let mut random = Random(seed.wrapping_mul(1_000_003).wrapping_add(case as u64));
        let damage = damage(&good, &other, &mut random, target, case);
        let _ = writeln!(
            out,
            "{{\"case\":{case},\"started\":true,\"kind\":{},\"at\":{},\"what\":{}}}",
            json(damage.kind),
            damage.at,
            json(&damage.what)
        );
        let same = damage.bytes == good;
        for (_, name) in FILE_OF {
            let _ = std::fs::remove_file(work.join(name));
        }
        std::fs::write(work.join(file), &damage.bytes).expect("written");
        PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        LARGEST.store(0, Ordering::Relaxed);
        let base = LIVE.load(Ordering::Relaxed);
        let started = Instant::now();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if target == "compilation" {
                let session = session(root, work);
                let loaded = session.load_compilation().is_some();
                // What the server answers before it has looked at the files.
                let before = if loaded {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        difference(&expected, &answers(&session, &files, true))
                    }));
                    outcome.unwrap_or_else(|_| Some(("panic".into(), String::new())))
                } else {
                    None
                };
                let compiled = session.compile(&files);
                let found = difference(&expected, &answers(&session, &files, true));
                (loaded, before, compiled.unchanged, found)
            } else {
                let session = session(root, work);
                let report = session.reindex(&files);
                let found = difference(&expected_index, &index_answers(&session));
                let mut found_after = found;
                if target == "generated" {
                    session.compile(&files);
                    found_after = difference(&expected, &answers(&session, &files, true));
                }
                (report.reused > 0, None, false, found_after)
            }
        }));
        let millis = started.elapsed().as_millis();
        let peak = PEAK.load(Ordering::Relaxed).saturating_sub(base);
        let largest = LARGEST.load(Ordering::Relaxed);
        let mut line = format!(
            "{{\"case\":{case},\"same\":{same},\"ms\":{millis},\"peak\":{peak},\"largest\":{largest}"
        );
        match outcome {
            Ok((loaded, before, unchanged, found)) => {
                let _ = write!(line, ",\"loaded\":{loaded},\"unchanged\":{unchanged}");
                if let Some((kinds, first)) = before {
                    let _ = write!(line, ",\"before\":{},\"beforeFirst\":{}", json(&kinds), json(&first));
                }
                if let Some((kinds, first)) = found {
                    let _ = write!(line, ",\"wrong\":{},\"first\":{}", json(&kinds), json(&first));
                }
            }
            Err(panic) => {
                let text = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_string()))
                    .unwrap_or_default();
                let _ = write!(line, ",\"panic\":{}", json(&text));
            }
        }
        line.push('}');
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

/// Runs the cases in processes of their own: one that dies or does not end
/// is noted, and the next goes on after the case it was at.
fn fuzz(args: &[String]) {
    const LIMIT: Duration = Duration::from_secs(60);
    let out = Path::new(&args[3]);
    let count: usize = args[6].parse().expect("a count");
    let _ = std::fs::remove_file(out);
    let batch = if args[4] == "generated" { 1 } else { 400 };
    if batch == 1 {
        let root = Path::new(&args[0]);
        let expected = made(root, &out.with_extension("made"), &sources(root), true);
        let text: String = expected.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
        std::fs::write(out.with_extension("expected"), text).expect("written");
    }
    let mut from = 0;
    while from < count {
        let to = count.min(from + batch);
        let mut child = std::process::Command::new(std::env::current_exe().expect("this program"))
            .arg("fuzz-child")
            .args(&args[..6])
            .arg(from.to_string())
            .arg(to.to_string())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("a child");
        let last = || -> (usize, bool) {
            let text = std::fs::read_to_string(out).unwrap_or_default();
            let line = text.lines().last().unwrap_or_default();
            let case = line
                .strip_prefix("{\"case\":")
                .and_then(|rest| rest.split([',', '}']).next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(from);
            (case, line.contains("\"started\":true"))
        };
        let mut seen = (usize::MAX, false);
        let mut since = Instant::now();
        let ended = loop {
            if let Some(status) = child.try_wait().expect("waited") {
                break status.success().then_some(()).ok_or(format!("{status}"));
            }
            let now = last();
            if now != seen {
                seen = now;
                since = Instant::now();
            } else if since.elapsed() > LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                break Err("hang".to_string());
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        match ended {
            Ok(()) => from = to,
            Err(why) => {
                let (case, _) = last();
                let mut file = std::fs::OpenOptions::new().append(true).open(out).expect("out");
                let _ = writeln!(file, "{{\"case\":{case},\"died\":{}}}", json(&why));
                from = case + 1;
            }
        }
    }
}

// MARK: - several at once

/// Loads, checks, compiles from nothing and saves, over and over.
fn race(root: &Path, cache: &Path, rounds: usize, tag: &str) -> usize {
    let files = sources(root);
    let quiet = cache.join(format!("own-{tag}"));
    let expected = made(root, &quiet, &files, true);
    let (mut wrong, mut loads, mut refused, mut failed) = (0, 0, 0, 0);
    for round in 0..rounds {
        let first = session(root, cache);
        if first.load_compilation().is_some() {
            loads += 1;
            if let Some((kinds, first)) = difference(&expected, &answers(&first, &files, true)) {
                wrong += 1;
                println!("WRONG {tag} round {round}: {kinds}: {first}");
            }
        } else if cache.join("compilation.bin").is_file() {
            refused += 1;
        }
        let second = session(root, cache);
        // Other symbols: the outlines are written again each time.
        second.reindex(&files);
        second.compile(&files);
        if let Err(error) = second.save_compilation() {
            failed += 1;
            if failed < 4 {
                println!("save {tag} round {round}: {error}");
            }
        }
        // Symbols of its own: what it saves is not what the others save.
        let own = format!("T{tag}_{}", tag.repeat(100 + round % 37));
        let third = Session::new(root, Some(cache.to_path_buf()), vec![own]);
        third.reindex(&files);
        third.compile(&files);
        failed += usize::from(third.save_compilation().is_err());
    }
    println!("{tag}: rounds={rounds} loads={loads} refused={refused} saveFailed={failed} wrong={wrong}");
    wrong
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = |at: usize| PathBuf::from(&args[at]);
    match args.first().map(String::as_str) {
        Some("project") => write_project(
            &path(1),
            &args[2],
            args.get(3).map_or(4, |n| n.parse().expect("a number")),
        ),
        Some("make") => {
            let files = sources(&path(1));
            let found = made(&path(1), &path(2), &files, true);
            let text = format!("{found:?}");
            println!("made files={} answers={} digest={:016x}", files.len(), found.len(), hash(text.as_bytes()));
        }
        Some(what @ ("check" | "dump")) => {
            let files = sources(&path(1));
            let session = session(&path(1), &path(2));
            let report = session.reindex(&files);
            let index = index_answers(&session);
            let loaded = session.load_compilation().is_some();
            let before = loaded.then(|| answers(&session, &files, true));
            let compiled = session.compile(&files);
            let found = answers(&session, &files, true);
            let digest = |answers: &Answers| hash(format!("{answers:?}").as_bytes());
            println!(
                "check loaded={loaded} unchanged={} reused={} parsed={} digest={:016x} before={:016x} index={:016x}",
                compiled.unchanged,
                report.reused,
                report.parsed,
                digest(&found),
                before.as_ref().map_or(0, digest),
                digest(&index)
            );
            if what == "dump" {
                let text: String = found.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
                std::fs::write(path(3), text).expect("written");
            } else {
                println!("saved={:?}", session.save_compilation());
            }
        }
        Some("assembly") => {
            let session = session(&path(1), &path(1));
            let surface = session.assembly(path(2)).expect("read");
            let text = surface.text.as_str();
            println!("assembly length={} digest={:016x} fromDisk={}", text.len(), hash(text.as_bytes()), session.statistics().from_disk);
            std::fs::write(path(3), text).expect("written");
        }
        Some("sections") => {
            let bytes = std::fs::read(path(1)).expect("the file");
            let mut sums: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for (from, to, name) in sections(&bytes) {
                let sum = sums.entry(name).or_default();
                sum.0 += 1;
                sum.1 += to - from;
            }
            println!("{} bytes: {sums:?}", bytes.len());
        }
        Some("fuzz") => fuzz(&args[1..]),
        Some("fuzz-child") => fuzz_child(&args[1..]),
        Some("race") => {
            let wrong = race(&path(1), &path(2), args[3].parse().expect("a number"), &args[4]);
            std::process::exit(i32::from(wrong > 0));
        }
        Some("threads") => {
            let rounds = args[3].parse().expect("a number");
            let sessions: usize = args[4].parse().expect("a number");
            let wrong: usize = std::thread::scope(|scope| {
                let all: Vec<_> = (0..sessions)
                    .map(|at| {
                        let (root, cache) = (path(1), path(2));
                        std::thread::Builder::new()
                            .stack_size(64 << 20)
                            .spawn_scoped(scope, move || race(&root, &cache, rounds, &at.to_string()))
                            .expect("a thread")
                    })
                    .collect();
                all.into_iter().map(|one| one.join().unwrap_or(1000)).sum()
            });
            std::process::exit(i32::from(wrong > 0));
        }
        Some("saveloop") => {
            // For being killed in the middle of a save.
            let files = sources(&path(1));
            println!("ready");
            for _ in 0..args[3].parse::<usize>().expect("a number") {
                let one = Session::new(path(1), Some(path(2)), vec!["LOOP".into()]);
                one.reindex(&files);
                one.compile(&files);
                let _ = one.save_compilation();
                let two = session(&path(1), &path(2));
                two.reindex(&files);
            }
        }
        _ => eprintln!("see the top of the source"),
    }
}
