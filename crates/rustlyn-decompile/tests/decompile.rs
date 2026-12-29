//! What the decompiler makes of programs whose source is known.
//!
//! Each program is compiled by rustlyn and read back; the output has to
//! contain the constructs the source used, spelled the way a reader would
//! expect, rather than the IL they became. A Roslyn-compiled fixture checks
//! the same against the other compiler's idioms.

use std::path::{Path, PathBuf};

use rustlyn_decompile::{Options, decompile, decompile_declared, decompile_with_references};
use rustlyn_semantics::Compilation;
use rustlyn_syntax::parse;
use rustlyn_text::SourceText;

/// The .NET host, or `None` when there is none — unless
/// `RUSTLYN_REQUIRE_DOTNET` is set, as CI sets it: there a missing host is a
/// broken setup, and a test that only compiled must not pass as one that ran.
fn host() -> Option<PathBuf> {
    let found = find_host();
    assert!(
        found.is_some() || std::env::var_os("RUSTLYN_REQUIRE_DOTNET").is_none(),
        "RUSTLYN_REQUIRE_DOTNET is set, but no .NET host was found"
    );
    found
}

/// The .NET host, if there is one: `RUSTLYN_DOTNET`, `DOTNET_ROOT`, the
/// path, or a manual install under the home directory.
fn find_host() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("RUSTLYN_DOTNET") {
        let path = PathBuf::from(path);
        return path.exists().then_some(path);
    }
    let exe = if cfg!(windows) {
        "dotnet.exe"
    } else {
        "dotnet"
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(root) = std::env::var("DOTNET_ROOT") {
        roots.push(PathBuf::from(root));
    }
    if let Ok(paths) = std::env::var("PATH") {
        roots.extend(std::env::split_paths(&paths));
    }
    if let Ok(home) = std::env::var("HOME") {
        roots.push(PathBuf::from(home).join("dotnet"));
    }
    // A `dotnet` on the path may be a link to the install (Homebrew's
    // `/opt/homebrew/bin/dotnet`), and the framework is beside the install.
    roots
        .into_iter()
        .map(|directory| directory.join(exe))
        .find(|candidate| candidate.is_file())
        .map(|candidate| std::fs::canonicalize(&candidate).unwrap_or(candidate))
}

/// The newest shared framework next to the host.
fn framework() -> Option<&'static Path> {
    static FRAMEWORK: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FRAMEWORK
        .get_or_init(|| {
            if let Ok(path) = std::env::var("RUSTLYN_FRAMEWORK") {
                let path = PathBuf::from(path);
                return path.is_dir().then_some(path);
            }
            // `dotnet` on the path is often a link (Homebrew's is); the framework
            // is next to what it points at.
            let host = host()?;
            let root = std::fs::canonicalize(&host)
                .unwrap_or(host)
                .parent()?
                .to_path_buf();
            let mut versions: Vec<_> = std::fs::read_dir(root.join("shared/Microsoft.NETCore.App"))
                .ok()?
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.is_dir())
                .collect();
            // By version, not by text: `10.0.12` is newer than `8.0.31`.
            versions.sort_by_key(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| {
                        name.split(['.', '-'])
                            .map(|part| part.parse::<u32>().unwrap_or(0))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            });
            versions.pop()
        })
        .as_deref()
}

/// Every assembly of the framework, as `-r` would have named them.
/// Read once per test binary instead of re-reading every framework DLL on every test.
fn references() -> Option<&'static [Vec<u8>]> {
    static REFS: std::sync::OnceLock<Option<Vec<Vec<u8>>>> = std::sync::OnceLock::new();
    REFS.get_or_init(|| {
        let mut paths: Vec<_> = std::fs::read_dir(framework()?)
            .ok()?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "dll"))
            .collect();
        paths.sort();
        Some(
            paths
                .iter()
                .filter_map(|path| std::fs::read(path).ok())
                .collect(),
        )
    })
    .as_deref()
}

/// Compiles a program against the framework and decompiles the result, or
/// the part a filter names. Without a framework the test is skipped, with
/// an empty answer that satisfies nothing.
fn roundtrip(source: &str, filter: Option<&str>) -> Option<String> {
    let Some(bytes) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return None;
    };
    let images: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
    let compilation = Compilation::create_with_references(
        vec![parse(SourceText::new("Program.cs", source))],
        &images,
    );
    let diagnostics: Vec<String> = compilation
        .source_diagnostics()
        .into_iter()
        .map(|entry| compilation.render(entry))
        .chain(
            compilation
                .semantic_diagnostics()
                .iter()
                .map(|entry| compilation.render(entry)),
        )
        .collect();
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let emitted =
        rustlyn_emit::emit(&compilation, "Program").unwrap_or_else(|error| panic!("{error}"));
    let text = decompile_with_references(&emitted.assembly, &images, filter, &Options::default())
        .expect("readable");
    println!("{text}");
    Some(text)
}

/// Compiles what the decompiler wrote, which has to be C# without errors.
fn compiles_again(text: &str) {
    let Some(bytes) = references() else {
        return;
    };
    let images: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
    let compilation = Compilation::create_with_references(
        vec![parse(SourceText::new("Program.cs", text))],
        &images,
    );
    let errors: Vec<String> = compilation
        .source_diagnostics()
        .into_iter()
        .chain(
            compilation
                .semantic_diagnostics()
                .iter()
                .filter(|entry| entry.diagnostic.is_error()),
        )
        .map(|entry| compilation.render(entry))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}\n{text}");
    rustlyn_emit::emit(&compilation, "Program").unwrap_or_else(|error| panic!("{error}\n{text}"));
}

/// Asserts that every snippet occurs in the text, in order.
fn expect(text: &str, snippets: &[&str]) {
    let mut at = 0;
    for snippet in snippets {
        match text[at..].find(snippet) {
            Some(found) => at += found + snippet.len(),
            None => panic!("expected `{snippet}` after position {at} in:\n{text}"),
        }
    }
}

#[test]
fn loops_come_back_as_loops() {
    let Some(text) = roundtrip(
        r"
using System;
using System.Collections.Generic;
class C
{
    static int Sum(int[] items, List<string> names)
    {
        int total = 0;
        for (int i = 0; i < items.Length; i++)
        {
            total += items[i];
        }
        foreach (var n in names)
        {
            if (n == null) continue;
            total += n.Length;
        }
        int k = 0;
        while (k < 10) { k++; if (k == 5) break; }
        do { k--; } while (k > 0);
        return total + k;
    }
    static void Main() { }
}",
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "int num = 0;",
            "for (int i = 0; i < items.Length; i++)",
            "num += items[i];",
            "foreach (string name in names)",
            "if (name != null)",
            "num += name.Length;",
            "int num2 = 0;",
            "while (num2 < 10)",
            "num2++;",
            "if (num2 == 5)",
            "break;",
            "do",
            "num2--;",
            "while (num2 > 0);",
            "return num + num2;",
        ],
    );
}

#[test]
fn conditions_and_ternaries() {
    let Some(text) = roundtrip(
        r#"
class C
{
    static string Describe(int x, bool flag, string s)
    {
        string size = x > 10 ? "big" : "small";
        if (x == 1 || x == 2 && flag)
        {
            return size + "!";
        }
        return s ?? "none";
    }
    static bool Check(object o, double d)
    {
        if (o is string text) return text.Length > 0;
        return !(d < 1.0) && o != null;
    }
    static void Main() { }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            r#"string text = ((x > 10) ? "big" : "small");"#,
            "if (x == 1 || (x == 2 && flag))",
            r#"return text + "!";"#,
            r#"return s ?? "none";"#,
            "if (o is string text)",
            "return text.Length > 0;",
            "return !(d < 1.0) && o != null;",
        ],
    );
}

#[test]
fn exception_handling() {
    let Some(text) = roundtrip(
        r"
using System;
using System.IO;
class C
{
    static int Count;
    static string Read(string path)
    {
        string result = null;
        try
        {
            result = File.ReadAllText(path);
        }
        catch (IOException e) when (e.Message.Length > 0)
        {
            Console.WriteLine(e);
        }
        catch (Exception)
        {
            throw;
        }
        finally
        {
            Count++;
        }
        using (var reader = new StringReader(path))
        {
            reader.Read();
        }
        return result;
    }
    static void Main() { }
}",
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "string result = null;",
            "try",
            "result = File.ReadAllText(path);",
            "catch (IOException ex) when (ex.Message.Length > 0)",
            "Console.WriteLine(ex);",
            "catch (Exception)",
            "throw;",
            "finally",
            "Count++;",
            "using (StringReader stringReader = new StringReader(path))",
            "stringReader.Read();",
            "return result;",
        ],
    );
}

#[test]
fn declarations_and_members() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Collections.Generic;
namespace Demo
{
    public enum Color { Red, Green = 5, Blue }
    public interface IShape { double Area { get; } }
    public abstract class Shape : IShape
    {
        public const int Max = 100;
        public static int Count;
        private readonly List<string> tags = new List<string>();
        public string Name { get; set; }
        public Color Color { get; private set; }
        protected Shape(string name) { Name = name; Count++; }
        public abstract double Area { get; }
        public virtual string Describe() => $"{Name}: {Area}";
        public override string ToString() => Describe();
        public static Shape operator +(Shape a, Shape b) => a;
        public int this[int i] { get { return i * 2; } }
        public event EventHandler Changed;
        public T First<T>(IEnumerable<T> items) where T : class
        {
            foreach (var item in items) return item;
            return null;
        }
    }
    public sealed class Circle : Shape
    {
        private readonly double radius;
        public Circle(double radius) : base("circle") { this.radius = radius; }
        public override double Area => Math.PI * radius * radius;
        public bool TryGet(out int value) { value = 3; return true; }
    }
    public struct Point
    {
        public int X;
        public int Y;
        public Point(int x, int y) { X = x; Y = y; }
    }
    static class Program { static void Main() { } }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "namespace Demo",
            "public enum Color",
            "Red,",
            "Green = 5,",
            "Blue",
            "public interface IShape",
            "double Area { get; }",
            "public abstract class Shape : IShape",
            "public const int Max = 100;",
            "public static int Count;",
            "private readonly List<string> tags = new List<string>();",
            "public string Name { get; set; }",
            "public Color Color { get; private set; }",
            "public abstract double Area { get; }",
            "public int this[int i]",
            "return i * 2;",
            "public event EventHandler Changed;",
            "protected Shape(string name)",
            "Name = name;",
            "Count++;",
            "public virtual string Describe()",
            "return $\"{Name}: {Area}\";",
            "public override string ToString()",
            "return Describe();",
            "public static Shape operator +(Shape a, Shape b)",
            "public T First<T>(IEnumerable<T> items) where T : class",
            "foreach (T item in items)",
            "return item;",
            "public sealed class Circle : Shape",
            "private readonly double radius;",
            "public override double Area",
            "return Math.PI * radius * radius;",
            "public Circle(double radius) : base(\"circle\")",
            "this.radius = radius;",
            "public bool TryGet(out int value)",
            "value = 3;",
            "return true;",
            "public struct Point",
            "public Point(int x, int y)",
        ],
    );
}

#[test]
fn initializers_and_calls() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Collections.Generic;
class Item { public int Id; public string Name { get; set; } }
class C
{
    static void Main()
    {
        var item = new Item { Id = 1, Name = "a" };
        int[] numbers = { 1, 2, 3 };
        var list = new List<int>(numbers.Length);
        list.Add(numbers[0]);
        Console.WriteLine(item.Name + ":" + list.Count);
        Console.WriteLine(string.Format("{0} of {1}", item.Id, numbers.Length));
        Func<int, int> twice = v => v * 2;
        Console.WriteLine(twice(21));
        Console.WriteLine(typeof(Item).Name);
        Console.WriteLine(default(DateTime).Ticks);
    }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            r#"Item item = new Item { Id = 1, Name = "a" };"#,
            "int[] array = new int[3] { 1, 2, 3 };",
            "List<int> list = new List<int>(array.Length);",
            "list.Add(array[0]);",
            r#"Console.WriteLine(item.Name + ":" + list.Count);"#,
            r#"Console.WriteLine($"{item.Id} of {array.Length}");"#,
            "Console.WriteLine(func(21));",
            "typeof(Item).Name",
            "default(DateTime).Ticks",
        ],
    );
}

#[test]
fn a_roslyn_compiled_assembly_reads_the_same_way() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/roslyn_sample.dll"
    ))
    .expect("fixture");
    let text = decompile(&bytes, Some("Point"), &Options::default()).expect("readable");
    println!("{text}");
    expect(
        &text,
        &[
            "public class Point",
            "private readonly List<string> names = new List<string>();",
            "public int Y { get; set; }",
            "for (int i = 0; i < items.Length; i++)",
            "foreach (string name in names)",
            "if (name != null && (name.Length <= 3 || name[0] != 'a'))",
            "if (o is string text)",
            r#"return "string " + text;"#,
            r#"string text2 = ((X > Y) ? "wide" : "tall");"#,
            "text2 += o.ToString();",
            "catch (InvalidOperationException ex) when (ex.Message.Length > 0)",
            "catch (Exception)",
            "throw;",
            "finally",
            "Count++;",
            r#"return text2 ?? "none";"#,
            "while (d > 1.0)",
            "d /= 2.0;",
            "do",
            "d++;",
            "while (d < 0.5);",
            // As it was written: `c == Color.Green && !flag || d != 0`.
            "return (c == Color.Green && !flag) || d != 0.0;",
            "using (IEnumerator<T> enumerator = xs.GetEnumerator())",
            "return enumerator.Current;",
            "return default(T);",
            "return $\"({X}, {Y})\";",
        ],
    );
}

/// The source of the second Roslyn fixture, compiled by rustlyn as well.
const FEATURES: &str = include_str!("fixtures/roslyn_features.cs");

/// What both compilers' output of the features fixture has to read as.
const FEATURE_SNIPPETS: &[&str] = &[
    "public IEnumerable<int> Evens(int[] data, int extra)",
    "int seen = 0;",
    "seen++;",
    "yield return",
    "if (seen >= limit)",
    "yield break;",
    "yield return -1;",
    "public IEnumerable<string> Lines(string path)",
    "using StreamReader reader = new StreamReader(path);",
    // Roslyn drops the name of a local that no `yield` keeps alive;
    // rustlyn hoists it under its own name.
    " = reader.ReadLine()) != null)",
    "yield return ",
    "finally",
    "Console.WriteLine(\"after\");",
    "public async Task<int> SumAsync(Task<int> a, Task<int> b)",
    "int x = await a;",
    "if (x > 10)",
    "return x;",
    "return x + await b.ConfigureAwait(continueOnCapturedContext: false) + limit;",
    "public async Task RunAsync()",
    "await Task.Delay(10);",
    "Console.WriteLine(\"done\");",
    "public List<int> Query(int[] data, int threshold)",
    "data.Where((int x) => x > threshold).Select((int x) => x * 2).ToList();",
    "Func<int, int> func = (int a) => a + threshold;",
    "threshold = 5;",
    "Console.WriteLine(func(1) + list.Count);",
    "public int Closures(int[] data)",
    "Func<int> func = () => d * limit + count;",
    "count += func();",
    "return count + Local(2);",
    "int Local(int v)",
    "return v * limit;",
    "public int? Length(Machines other)",
    "other?.RunAsync();",
    "name ??= \"x\";",
];

#[test]
fn state_machines_and_closures_from_roslyn() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/roslyn_features.dll"
    ))
    .expect("fixture");
    let Some(references) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return;
    };
    let images: Vec<&[u8]> = references.iter().map(Vec::as_slice).collect();
    let text =
        decompile_with_references(&bytes, &images, None, &Options::default()).expect("readable");
    println!("{text}");
    expect(&text, FEATURE_SNIPPETS);
    // The machinery is folded away, not shown beside the methods.
    assert!(
        !text.contains("MoveNext"),
        "a state machine was left behind"
    );
    assert!(
        !text.contains("<>c__DisplayClass"),
        "a display class was left behind"
    );
}

#[test]
fn state_machines_and_closures_from_rustlyn() {
    let Some(text) = roundtrip(
        &format!("{FEATURES}\nstatic class Program {{ static void Main() {{ }} }}"),
        None,
    ) else {
        return;
    };
    expect(&text, FEATURE_SNIPPETS);
    assert!(
        !text.contains("MoveNext"),
        "a state machine was left behind"
    );
    assert!(
        !text.contains("<>c__DisplayClass"),
        "a display class was left behind"
    );
}

#[test]
fn a_lambda_holding_its_machine_is_not_the_machine() {
    // The lambda reaches `collected`, hoisted into the generic machine,
    // through a local that holds the machine. Taking that local for the
    // machine the lambda starts folded the method into its own lambda,
    // again and again, until the stack ran out.
    let Some(text) = roundtrip(
        r#"
using System;
using System.Threading.Tasks;
class Program
{
    static bool Next(string[] items, ref int index, out string item)
    {
        item = index < items.Length ? items[index] : null;
        index++;
        return item != null;
    }

    static async Task<string> Go<T>(T value) where T : class
    {
        var items = new[] { "x", "y" };
        var index = 0;
        var collected = "";
        while (Next(items, ref index, out var item))
        {
            var full = item + value;
            Func<string> describe = () => collected + full + item;
            await Task.Yield();
            collected = describe();
        }
        return collected;
    }

    static void Main() { Console.WriteLine(Go("!").Result); }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "async Task<string> Go<T>(T value)",
            "Func<string> describe = () =>",
        ],
    );
    assert_eq!(
        text.matches("async").count(),
        1,
        "the method was folded into its lambda"
    );
}

#[test]
fn a_constant_put_in_place_of_its_variable_keeps_the_variables_type() {
    // `0xFFFFFFFF` is loaded as the `int` -1; written where `u` was read,
    // it has to stay a `uint`, or `l += u` adds minus one.
    let Some(text) = roundtrip(
        r#"
class Program
{
    static void Main()
    {
        uint u = 0xFFFFFFFF;
        ulong ul = ulong.MaxValue;
        long l = 0;
        double d = 0;
        l += u;
        d += ul;
        System.Console.WriteLine(l + " " + d);
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(&text, &["uint.MaxValue", "ulong.MaxValue"]);
    assert!(!text.contains("+= -1"), "the constant lost its type");
}

#[test]
fn a_number_added_to_text_leaves_the_next_operand_alone() {
    // `u + " "` is a string: taken for a `uint`, it had the `sbyte` after it
    // cast to `uint`, and -1 printed as 4294967295.
    let Some(text) = roundtrip(
        r#"
class Program
{
    static void Main()
    {
        uint u = 3;
        sbyte s = -1;
        System.Console.WriteLine(u + " " + s);
    }
}
"#,
        None,
    ) else {
        return;
    };
    assert!(
        !text.contains("(uint)s"),
        "the sbyte was cast to the uint before it"
    );
    assert!(
        !text.contains("(uint)(sbyte)"),
        "the sbyte was cast to the uint before it"
    );
}

#[test]
fn what_the_stack_does_not_say_is_kept() {
    // A `bool` is a number on the stack, an implicit conversion a call, and
    // a filter whose type test was folded away a bare `return false`: each
    // came back meaning something else (`1` printed for `True`, a `Mask`
    // given to `+` unconverted, a filter that caught everything).
    let Some(text) = roundtrip(
        r#"
struct Mask
{
    public int value;
    public static implicit operator int(Mask m) => m.value;
}
class Program
{
    static void Main()
    {
        double d = double.NaN;
        Mask m = default;
        System.Console.WriteLine($"{d is double.NaN}");
        System.Console.WriteLine((int)m + " ");
        try
        {
            try { throw new System.Exception(); }
            catch (System.Exception) when (false) { System.Console.Write("unreachable"); }
        }
        catch { System.Console.WriteLine("outer"); }
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(&text, &["(int)", "catch when (", "catch"]);
    assert!(!text.contains("? 1 : 0"), "a bool came back a number");
    assert!(
        !text.contains("true)"),
        "a filter came back catching everything"
    );
    assert!(!text.contains("catch (object)"), "catch (object) is not C#");
}

#[test]
fn every_declaration_points_at_its_own_name() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/roslyn_sample.dll"
    ))
    .expect("fixture");
    let (text, declared) = decompile_declared(&bytes, &[], &Options::default()).expect("readable");
    for declaration in &declared {
        let start = declaration.start as usize;
        let written = &text[start..start + declaration.length as usize];
        // A type is known by its metadata name, a constructor by its type's;
        // either way the text there is the name as C# writes it.
        let expected = declaration
            .name
            .rsplit(['.', '/'])
            .next()
            .unwrap_or(&declaration.name)
            .split('`')
            .next()
            .unwrap_or_default();
        assert_eq!(written, expected, "{declaration:?}");
    }
    let named = |name: &str, is_type: bool| {
        declared
            .iter()
            .find(|declaration| declaration.name == name && declaration.is_type == is_type)
    };
    assert!(named("Demo.Point", true).is_some(), "{declared:?}");
    assert!(named("Demo.Color", true).is_some());
    for member in [
        "X", "Y", "Max", "Point", "Sum", "Describe", "First", "Red", "Blue",
    ] {
        assert!(named(member, false).is_some(), "{member} in {declared:?}");
    }
    // `Sum` is written after the type that declares it, and before the next
    // type: that is the order a member is looked up in.
    let point = declared
        .iter()
        .position(|d| d.name == "Demo.Point")
        .expect("Point");
    let sum = declared.iter().position(|d| d.name == "Sum").expect("Sum");
    assert!(point < sum && declared[point + 1..sum].iter().all(|d| !d.is_type));
}

/// What the printer used to write that C# does not parse — each of them
/// derailed an editor reading the text back for the rest of the file.
#[test]
fn what_it_writes_parses() {
    let source = "using System;\n\
        public class Holder\n\
        {\n\
            public string Name { get; }\n\
            public event Action<int> Changed;\n\
            public Holder(string name) { Name = name; }\n\
            public Holder(int a, int b) : this(((long)a).ToString() + b) { }\n\
            public string Separators() { return \"a\\u2028b\\u2029c\"; }\n\
            public void Fire(int v) { Changed?.Invoke(v); }\n\
            public static bool Allow(Delegate @delegate) { return @delegate.Target == null; }\n\
            public static void Main() { }\n\
        }\n";
    let Some(text) = roundtrip(source, Some("Holder")) else {
        return;
    };
    expect(
        &text,
        &[
            "Name = name;",
            ": this(((long)a).ToString() + b)",
            "\"a\\u2028b\\u2029c\"",
            // Behind `?` the delegate call keeps its name, and the field
            // the event was read from is what it is called on.
            "Changed?.Invoke(v);",
            "@delegate.Target",
        ],
    );
    let tree = parse(SourceText::new("Holder.cs", text.clone()));
    let errors: Vec<String> = tree
        .diagnostics()
        .iter()
        .map(|diagnostic| format!("{diagnostic:?}"))
        .collect();
    assert!(errors.is_empty(), "{errors:#?}\n{text}");
}

/// What both builds of the modern fixture have to read as, in order.
const MODERN_SNIPPETS: &[&str] = &[
    "public record Point(int X, int Y)",
    "public double Length",
    "public class Person(string name, int age)",
    "public int Age { get; } = age;",
    "return $\"{name} ({age})\";",
    "[AttributeUsage(AttributeTargets.Class | AttributeTargets.Field)]",
    "[Tag(\"settings\", Level = 2)]",
    "[Obsolete(\"use Limit\")]",
    "[NonSerialized]",
    "public const decimal Rate = 0.25m;",
    "public required string Title { get; init; }",
    "return (object)a == b;",
    "switch (s)",
    "switch (command)",
    "case \"sub\":\n\t\t\tcase \"minus\":",
    "value = x - 1;",
    "case \"noop\":",
    "Console.WriteLine(\"unknown \" + command);",
    "Console.WriteLine(value);",
    "if (o is int num)",
    "if (o is string text)",
    "return (object)a == b;",
    "return h is null;",
    "return p with { Y = 5 };",
    "return new T();",
    "return a >>> 3;",
    "public static async Task<int> Sum(IAsyncEnumerable<int> xs)",
    "await foreach (int ",
    "public static async Task Finally(Task t)",
    "await t;",
    "finally",
    "await Task.Delay(1);",
    "public static async IAsyncEnumerable<int> Count(int n, [EnumeratorCancellation] CancellationToken ct = default)",
    "for (int i = 0; i < n; i++)",
    "await Task.Delay(1, ct);",
    "yield return i;",
    "public static unsafe int Pointers(int* p, int n, string s)",
    "result += p[i];",
    "fixed (char* ptr = s)",
];

/// Cases, in whatever order each build searches for them.
const MODERN_CASES: &[&str] = &[
    "names.ConvertAll((string n) => new { n, Size = n.Length })",
    "new[] { new { Size = 1 } }",
    "case \"alpha\":\n\t\t\t\treturn 1;",
    "case \"beta\":\n\t\t\t\treturn 2;",
    "case \"gamma\":\n\t\t\t\treturn 3;",
    "case \"eta\":\n\t\t\t\treturn 7;",
    "case \"add\":\n\t\t\t\tvalue = x + 1;\n\t\t\t\tbreak;",
    "_words[i >> 5] |= ",
    "public static readonly int[,] Grid = new int[2, 3] { { 1, 2, 3 }, { 4, 5, 6 } };",
    "ref readonly Holder current = ref Current;",
    "bool Equal<TValue>(List<TValue> x, List<TValue> y)",
    "(string s, out int value) =>",
    "return Total((IEnumerable<int>)xs);",
    "return _kind == Kind.Some;",
    "slot.Size = 4;\n\t\t\t*d = slot;",
    "return 1L << t;",
];

#[test]
fn modern_csharp_from_roslyn_optimized_or_not() {
    let Some(references) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return;
    };
    let images: Vec<&[u8]> = references.iter().map(Vec::as_slice).collect();
    for fixture in ["roslyn_modern.dll", "roslyn_modern_debug.dll"] {
        let path = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
        let bytes = std::fs::read(path).expect("fixture");
        let text = decompile_with_references(&bytes, &images, None, &Options::default())
            .expect("readable");
        println!("{text}");
        expect(&text, MODERN_SNIPPETS);
        for case in MODERN_CASES {
            assert!(text.contains(case), "{fixture}: no `{case}` in:\n{text}");
        }
        // Nothing of the lowering is left: jumps, state machines, the
        // members a record or a primary constructor has the compiler write.
        for machinery in [
            "goto ",
            "<Clone>$",
            "EqualityContract",
            "<name>P",
            "ComputeStringHash",
            "MoveNext",
            "GetAwaiter",
            "ExceptionDispatchInfo",
            "DisposeAsync",
            "GetPinnableReference",
            "Activator",
            "DecimalConstant",
            "DisplayClass",
        ] {
            assert!(
                !text.contains(machinery),
                "{fixture}: `{machinery}` in:\n{text}"
            );
        }
        let tree = parse(SourceText::new("Modern.cs", text.clone()));
        let errors: Vec<String> = tree
            .diagnostics()
            .iter()
            .map(|diagnostic| format!("{diagnostic:?}"))
            .collect();
        assert!(errors.is_empty(), "{fixture}: {errors:#?}\n{text}");
    }
}

#[test]
fn expression_tree_method_and_field_handles_roundtrip() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Linq.Expressions;

class Box<T>
{
    public T Value;
    public T Echo(T x) => x;
}

struct Wrap<T>
{
    public T V;
    public Wrap(T v) => V = v;
    public static explicit operator T(Wrap<T> w) => w.V;
}

class Program
{
    static T Id<T>(T x) => x;
    static string Pick(int x) => "non-generic:" + x;
    static string Pick<T>(int x) => typeof(T).Name + ":" + x;
    static string Pick<T, U>(int x) => typeof(T).Name + "," + typeof(U).Name + ":" + x;

    static void Main()
    {
        Expression<Func<int, int>> e1 = x => Id(x);
        Expression<Func<Box<int>, int>> e2 = b => b.Echo(7);
        Expression<Func<Box<int>, int>> e3 = b => b.Value;
        Expression<Func<Wrap<int>, int>> e4 = w => (int)w;
        Expression<Func<int, string>> e5 = x => Pick(x);
        Expression<Func<int, string>> e6 = x => Pick<string>(x);
        Expression<Func<int, string>> e7 = x => Pick<string, int>(x);
        var box = new Box<int> { Value = 42 };
        Console.WriteLine(e1.Compile()(5));
        Console.WriteLine(e2.Compile()(box));
        Console.WriteLine(e3.Compile()(box));
        Console.WriteLine(e4.Compile()(new Wrap<int>(9)));
        Console.WriteLine(e5.Compile()(1));
        Console.WriteLine(e6.Compile()(2));
        Console.WriteLine(e7.Compile()(3));
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "(int x) => Id(x)",
            "(Box<int> b) => b.Echo(7)",
            "(Box<int> b) => b.Value",
            "(Wrap<int> w) => (int)w",
            "(int x) => Pick(x)",
            "(int x) => Pick<string>(x)",
            "(int x) => Pick<string, int>(x)",
        ],
    );
}

#[test]
fn nullable_side_effects_overloads_and_null_receiver_roundtrip() {
    let Some(text) = roundtrip(
        r#"
using System;

class Program
{
    static int Side(string tag)
    {
        Console.Write(tag + " ");
        return 10;
    }

    static void M(int x) => Console.Write("int:" + x + " ");
    static void M(int? x) => Console.Write("int?:" + x + " ");

    static void Main()
    {
        Console.Write(new int?(Side("A")).HasValue + " ");
        Console.Write(new int?(1).GetValueOrDefault(Side("B")) + " ");
        M((int?)5);
        M(5);
        Console.Write("[" + ((int?)null).ToString() + "]");
        Console.WriteLine();
    }
}
"#,
        None,
    ) else {
        return;
    };
    assert!(!text.contains("((object)null).ToString()"), "{text}");
}

#[test]
fn volatile_decimal_default_and_goto_try_roundtrip() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Runtime.CompilerServices;

class Program
{
    static volatile int flag = 1;

    static decimal Defaulted(decimal d = 2.5m) => d;
    static decimal NonOptional([DecimalConstant(0, 0, 0, 0, 1)] decimal a, int b) => a + b;

    static void Main()
    {
        Console.WriteLine(flag + " " + Defaulted() + " " + NonOptional(3m, 4));
        int i = 0;
        try
        {
        L:
            try
            {
                i++;
                goto L;
            }
            finally
            {
                if (i == 3) throw new Exception();
            }
        }
        catch (Exception)
        {
            Console.WriteLine("caught " + i);
        }
        int j = 0;
        if (j == 0) goto Enter;
        Console.WriteLine("skip");
    Enter:
        try
        {
            j++;
            Console.WriteLine("entered " + j);
        }
        finally
        {
            Console.WriteLine("fin " + j);
        }
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(&text, &["volatile ", "2.5m"]);
    assert!(
        !text.contains("decimal a = 1m, int b"),
        "non-optional DecimalConstant became optional:\n{text}"
    );
}

#[test]
fn csharp_14_members_are_written_as_they_were() {
    let Some(text) = roundtrip(
        r#"
using System;

struct V { public int X; }

static class Extensions
{
    extension(V)
    {
        public static V operator +(V a, V b) => new V { X = a.X + b.X };
    }

    extension<T>(T[] items)
    {
        public static T[] operator *(T[] a, int n) => a;
    }
}

struct Counter
{
    public int N;
    public void operator +=(int n) { N += n; }
    public void operator ++() { N += 100; }
    public static Counter operator ++(Counter c) { c.N++; return c; }
}

class Named
{
    public string Name { get; set => field = value.Trim(); } = "none";
    public int Twice { get => field * 2; init; }
}

class Shape { public virtual object Kind() => "shape"; }
class Circle : Shape { public override string Kind() => "circle"; }

class Program
{
    static void Main()
    {
        Counter c = default;
        c += 2;
        c++;
        Counter old = c++;
        Console.WriteLine(old.N + " " + c.N);
        Console.WriteLine((new V { X = 1 } + new V { X = 2 }).X);
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "extension(V)",
            "public static V operator +(V a, V b)",
            "extension<T>(T[]",
            "public static T[] operator *(T[] a, int n)",
            "public void operator +=(int n)",
            "public void operator ++()",
            "public static Counter operator ++(Counter c)",
            "get;",
            "field = value.Trim();",
            "} = \"none\";",
            "return field * 2;",
            "public override string Kind()",
            "counter += 2;",
        ],
    );
    assert!(!text.contains("BackingField"), "{text}");
}

#[test]
fn what_metadata_says_beside_the_code_is_written() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;

[AttributeUsage(AttributeTargets.All)]
class TagAttribute : Attribute { public TagAttribute(object o) { } }

unsafe class Program
{
    [DllImport("lib", EntryPoint = "f", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool F([MarshalAs(UnmanagedType.LPWStr)] string s);

    [MethodImpl(MethodImplOptions.NoInlining)]
    [return: Tag((byte)3)]
    static int M([Tag("p")] int a) => a;

    static int Twice(int x) => x * 2;

    static void Main()
    {
        [Tag("local")] static int Local([Tag("lp")] int a, int b = 4) => a + b;
        delegate*<int, int> p = &Twice;
        Console.WriteLine(p(4) + M(1) + Local(1));
        Func<int, int> f = Local1;
        static int Local1(int a) => a;
        Console.WriteLine(f(1));
        (int, int, int, int, int, int, int, int, string) t = (1, 2, 3, 4, 5, 6, 7, 8, "nine");
        Console.WriteLine(t);
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "[System.Runtime.InteropServices.DllImport(\"lib\", EntryPoint = \"f\"",
            "SetLastError = true",
            "[System.Runtime.InteropServices.MarshalAs((System.Runtime.InteropServices.UnmanagedType)21)] string s",
            "MethodImplOptions.NoInlining",
            "[return: Tag((byte)(3))]",
            "[Tag(\"p\")] int a",
            "delegate*<int, int>",
            "= &Twice;",
            "[Tag(\"local\")]",
            "[Tag(\"lp\")] int a, int b = 4",
            "static int Local1(int a)",
        ],
    );
    assert!(!text.contains(".Rest"), "{text}");
}

#[test]
fn expression_trees_are_the_lambdas_they_describe() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Collections.Generic;
using System.Linq;
using System.Linq.Expressions;

class Person { public int Id; public string Name; public List<int> Marks; }

class Program
{
    static void Show<T>(Expression<T> e) => Console.WriteLine(e);

    static void Main()
    {
        var people = new List<Person>().AsQueryable();
        int least = 3;
        Show<Func<IQueryable<Person>>>(() => people.Where(p => p.Id > least && p.Marks.Any(m => m > p.Id)));
        Show<Func<Person, string>>(p => p == null ? null : p.Name);
        Expression<Func<Person, object>> made = p => new { p.Id, Upper = p.Name.ToUpper() };
        Console.WriteLine(made);
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "(Person p) => p.Id > least && p.Marks.Any((int m) => m > p.Id)",
            "(p == null) ? null : p.Name",
            "new { p.Id, Upper = p.Name.ToUpper() }",
        ],
    );
    assert!(!text.contains("Expression.Lambda"), "{text}");
}

#[test]
fn a_variable_read_unassigned_is_declared_with_a_value() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Threading.Tasks;

class Program
{
    static async Task<int> Id(int n) { await Task.Yield(); return n; }

    static async Task Main()
    {
        object o = 5;
        Console.WriteLine((o is int n ? n : -1) + await Id(1));
        string s = null;
        Console.WriteLine(s ?? (await Id(2)).ToString());
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(&text, &["= default("]);
}

/// What `csc` and this compiler make of these has more than one reading,
/// and the text has to keep the one that prints the same.
#[test]
fn values_and_references_keep_what_they_are() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Linq.Expressions;

struct T
{
    public string S;
    public static implicit operator T(string s) => new T { S = s };
}

class Program
{
    static void Show(T t) => Console.WriteLine(t.S);
    static void M(DayOfWeek a = DayOfWeek.Friday, long l = 5, bool b = false, params string[] c)
        => Console.WriteLine(a + " " + l + " " + b + " " + c.Length);

    static void Main()
    {
        T t = "b";
        Show(t);
        Show("c");
        M();
        M(DayOfWeek.Monday, 1, true, "x");
        int?[] a = { 1, null };
        int i = 0;
        a[i++] += 2;
        a[i++] += 2;
        Console.WriteLine(a[0] + "|" + a[1] + "|" + i);
        Expression<Func<string, char>> first = s => s[0];
        Console.WriteLine(first + " " + first.Compile()("hi"));
    }
}
"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "DayOfWeek a = DayOfWeek.Friday, long l = 5, bool b = false, params string[] c",
            "Show((T)\"b\")",
            "s[0]",
        ],
    );
}

/// The same assembly is the same text, however often it is read.
#[test]
fn the_text_is_the_same_every_time() {
    let Some(references) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return;
    };
    let images: Vec<&[u8]> = references.iter().map(Vec::as_slice).collect();
    let path = format!(
        "{}/tests/fixtures/roslyn_modern_debug.dll",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(path).expect("fixture");
    let read =
        || decompile_with_references(&bytes, &images, None, &Options::default()).expect("readable");
    let first = read();
    for _ in 0..4 {
        assert!(read() == first, "two readings differ");
    }
}

/// Roslyn keeps the address of `values[at++]` on the stack where this
/// compiler works out the parts again: what is stored through it stays. And
/// a captured variable whose value is not found is left without one, for
/// the text not to compile, rather than be given a zero nobody wrote.
#[test]
fn a_store_through_a_reference_stays_and_no_zero_is_made_up() {
    let Some(references) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return;
    };
    let images: Vec<&[u8]> = references.iter().map(Vec::as_slice).collect();
    let path = format!(
        "{}/tests/fixtures/roslyn_stores.dll",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(path).expect("fixture");
    let text =
        decompile_with_references(&bytes, &images, None, &Options::default()).expect("readable");
    expect(
        &text,
        &[
            "ref int? num2 = ref values[at++];",
            "num2 = (num.HasValue ? (num.GetValueOrDefault() + 2) : default(int?));",
            "ref int? num2 = ref slots[at].Count;",
            "num2 = (num.HasValue ? (num.GetValueOrDefault() - 1) : default(int?));",
        ],
    );
    assert!(!text.contains("factor = default"), "{text}");
}

/// `Changed(null)` is no `Changed()` where the parameter is
/// `[CallerMemberName]`, and `derived.Say(1)` is no `derived.Say()` where the
/// override has another default. A default that is one stays unwritten.
#[test]
fn an_argument_a_shorter_call_would_not_give_is_written() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Runtime.CompilerServices;

class Model
{
    public void Changed([CallerMemberName] string name = null) => Console.WriteLine(name);
    public void Line(int a = 0, [CallerLineNumber] int line = 0, int b = 0) => Console.WriteLine(line);
    public static void Checked(object o, [CallerArgumentExpression("o")] string text = null) => Console.WriteLine(text);
    public void Plain(int a = 0, string name = null) => Console.WriteLine(name);
    public void All()
    {
        Changed(null);
        Line(0, 0, 0);
        Checked(this, null);
        Plain(0, null);
        ArgumentNullException.ThrowIfNull(this, null);
    }
}

class Base
{
    public virtual void Say(int n = 1) => Console.WriteLine(n);
    public virtual void Name(string name = null) => Console.WriteLine(name);
}

class Derived : Base
{
    public override void Say(int n = 2) => Console.WriteLine(n);
    public override void Name([CallerMemberName] string name = null) => Console.WriteLine(name);
}

class Program
{
    static void Speak(Base b, Derived d)
    {
        b.Say(1);
        b.Say(2);
        b.Name(null);
        d.Say(1);
        d.Say(2);
        d.Name(null);
    }
    static void Main() { }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "Changed(null);",
            "Line(0, 0);",
            "Checked(this, null);",
            "Plain();",
            "ArgumentNullException.ThrowIfNull(this, null);",
            "b.Say();",
            "b.Say(2);",
            "b.Name();",
            "d.Say(1);",
            "d.Say();",
            "d.Name(null);",
        ],
    );
    compiles_again(&text);
}

/// A receiver of a type parameter's type is copied first, in case it is a
/// class and something sets the variable meanwhile; where nothing does, the
/// copy is not told of.
#[test]
fn a_receiver_replaced_while_it_is_assigned_to_is_kept() {
    let Some(text) = roundtrip(
        r"
using System;

interface IMove { int At { get; set; } int this[int i] { get; set; } void Go(int n); }

class Program
{
    static int Swap<T>(ref T item, T other) { item = other; return 1; }
    static void Passed<T>(T item, T other) where T : IMove { item[Swap(ref item, other)]++; }
    static void Aliased<T>(T item, T other) where T : IMove
    {
        ref T alias = ref item;
        item.At += Swap(ref alias, other);
    }
    static void Captured<T>(T item, T other) where T : IMove
    {
        Func<int> swap = () => Swap(ref item, other);
        item.At += swap();
    }
    static void Referred<T>(ref T given, T other) where T : IMove { given.At += Swap(ref given, other); }
    static void Called<T>(T item, T other) where T : IMove { item.Go(Swap(ref item, other)); }
    static void Steady<T>(T item, int n) where T : IMove { item.At += n; }
    static void Main() { }
}",
        None,
    ) else {
        return;
    };
    let copied = |place: &str| format!("= ref ((default(T) == null) ? ref val2 : ref {place});");
    expect(
        &text,
        &[
            "void Passed<T>",
            "T val2 = item;",
            &copied("item"),
            "void Aliased<T>",
            "T val3 = item;",
            "= ref ((default(T) == null) ? ref val3 : ref item);",
            "void Captured<T>",
            "T val2 = item;",
            &copied("item"),
            "void Referred<T>",
            "T val2 = given;",
            &copied("given"),
            "void Called<T>",
            "item.Go(Swap(ref item, other));",
            "void Steady<T>",
            "ref T val = ref item;",
        ],
    );
    compiles_again(&text);
}

/// Nothing but its name reaches a parameter of a primary constructor: a
/// variable beside it goes by another. A field is reached through `this`.
#[test]
fn no_variable_takes_the_name_of_a_captured_parameter() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Collections.Generic;

class Locked(object gate)
{
    public void Run() { lock (gate) { Console.WriteLine("in " + gate); } }
}

class Copied(string name, int num)
{
    public string Run() { var copy = name; name = "changed"; return copy + name; }
    public IEnumerable<int> Each() { Func<int, int> f = num => num * 2; yield return f(num); }
}

class Plain
{
    string name = "p";
    public string Run() { var copy = name; name = "changed"; return copy + name; }
}

class Program
{
    static void Main() { }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "object gate2 = gate;",
            "lock (gate2)",
            "string name2 = name;",
            "name = \"changed\";",
            "(int num2) => num2 * 2",
            "string name = this.name;",
        ],
    );
    assert!(!text.contains("this.gate"), "{text}");
    compiles_again(&text);
}

/// The elements of a tuple past the seventh are in another, which only the
/// compiler has to know; and one given to `Add` is one argument.
#[test]
fn a_tuple_of_more_than_seven_is_one_tuple() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Collections.Generic;

class Program
{
    static object Boxed() => ('c', true, 3, 4, 5, 6, 7, false);
    static object Chosen(bool b, string s) => (b ? 'x' : 'y', s == null);
    static int Last((int, int, int, int, int, int, int, int, int) t) => t.Item9 + t.Rest.Item1;
    static ValueTuple<int, int, int, int, int, int, int, T> Odd<T>(T rest) where T : struct
        => new ValueTuple<int, int, int, int, int, int, int, T>(1, 2, 3, 4, 5, 6, 7, rest);
    static (int, int, int, int, int, int, int, int) Given(ValueTuple<int> rest)
        => new ValueTuple<int, int, int, int, int, int, int, ValueTuple<int>>(1, 2, 3, 4, 5, 6, 7, rest);

    static void Main()
    {
        var eight = (1, 2, 3, 4, 5, 6, 7, 8);
        eight.Item8 = 9;
        Console.WriteLine(eight);
        Console.WriteLine(Odd(5L).Rest);
        var many = (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, "x");
        Console.WriteLine(many.Item15);
        Console.WriteLine(many);
        var pairs = new List<(int, int)> { (1, 2) };
        var map = new Dictionary<int, (int, int)> { { 1, (2, 3) } };
        Console.WriteLine(pairs.Count + map.Count);
    }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "return ('c', true, 3, 4, 5, 6, 7, false);",
            "return (b ? 'x' : 'y', s == null);",
            "return t.Item9 + t.Item8;",
            "return new ValueTuple<int, int, int, int, int, int, int, T>(1, 2, 3, 4, 5, 6, 7, rest);",
            "return new System.ValueTuple<int, int, int, int, int, int, int, ValueTuple<int>>(1, 2, 3, 4, 5, 6, 7, rest);",
            "= (1, 2, 3, 4, 5, 6, 7, 8);",
            ".Item8 = 9;",
            "Odd(5L).Rest",
            "9, 10, 11, 12, 13, 14, \"x\");",
            ".Item15);",
            "new List<(int, int)> { (1, 2) }",
            "new Dictionary<int, (int, int)> { { 1, (2, 3) } }",
        ],
    );
    compiles_again(&text);
}

/// A lambda has no type of its own to call a member of, nor does an `object`
/// it is given for say which delegate it was made.
#[test]
fn a_lambda_is_said_to_be_of_its_type_where_nothing_else_says_it() {
    let Some(text) = roundtrip(
        r#"
using System;
using System.Linq.Expressions;

delegate int Step(int n);

static class Extensions
{
    public static string Show<A, R>(this Expression<Func<A, R>> e) => e.ToString();
    public static int Twice(this Func<int, int> f, int n) => f(f(n));
    public static string Kind(this Delegate d) => d.GetType().Name;
}

class Program
{
    static void Boxed(object o) => Console.WriteLine(o);
    static T Same<T>(T value) => value;
    static int Call(Step step) => step(1);

    static void Main()
    {
        Console.WriteLine(((Expression<Func<int, int>>)(a => a + 1)).Show());
        Console.WriteLine(((Func<int, int>)(a => a + 2)).Twice(1));
        Console.WriteLine(((Step)(a => a + 3)).Kind());
        Console.WriteLine(((Func<int, int>)(a => a + 4)) + "!");
        Boxed((Step)(a => a + 5));
        Console.WriteLine(Same((Step)(a => a + 6)));
        Console.WriteLine(Call(a => a + 7));
        Step step = a => a + 8;
        Console.WriteLine(step(1) + step(2));
    }
}"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "((Expression<Func<int, int>>)((int a) => a + 1)).Show()",
            "((Func<int, int>)((int a) => a + 2)).Twice(1)",
            "((Step)((int a) => a + 3)).Kind()",
            "((Func<int, int>)((int a) => a + 4)) + \"!\"",
            "Boxed((Step)((int a) => a + 5))",
            "Same<Step>((int a) => a + 6)",
            "Call((int a) => a + 7)",
            "Step step = (int a) => a + 8;",
        ],
    );
    compiles_again(&text);
}

/// The same of an assembly Roslyn made: its copy of a receiver has an `else`,
/// and it calls a tuple's constructor on the variable the tuple goes into.
#[test]
fn what_roslyn_calls_members_on_can_be_compiled() {
    let Some(references) = references() else {
        println!("note: skipped; no .NET shared framework was found");
        return;
    };
    let images: Vec<&[u8]> = references.iter().map(Vec::as_slice).collect();
    let path = format!(
        "{}/tests/fixtures/roslyn_receivers.dll",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(path).expect("fixture");
    let text =
        decompile_with_references(&bytes, &images, None, &Options::default()).expect("readable");
    expect(
        &text,
        &[
            "void Replaced<T>",
            "ref T val3 = ref item;",
            "T val2 = val3;",
            "ref T val = ref ((default(T) == null) ? ref val2 : ref val3);",
            "void Kept<T>",
            "ref T val2 = ref item;",
            "ref T val = ref val2;",
            // Given a shorter-lived reference than the one it starts with.
            "void Again<T>",
            "scoped ref T val3 = ref item;",
            "val3 = ref ((default(T) == null) ? ref val2 : ref val);",
            "((Func<int, int>)((int n) => n * 3)).Twice(2)",
            "((Step)((int n) => n * 3)).Kind()",
            "= (n, 2, 3, 4, 5, 6, 7, 8);",
            "valueTuple.Item8 += valueTuple.Item1;",
        ],
    );
    assert!(!text.contains("Unsafe.NullRef"), "{text}");
}

/// `T?` in an override and an explicit implementation is a `Nullable<T>`
/// unless they say `class` or `default`, which is all they may say. And a
/// local function in a class made for the closures around it has the type
/// parameters of the method, by their names there.
#[test]
fn overrides_say_what_a_nullable_type_parameter_is() {
    let Some(text) = roundtrip(
        r#"
#nullable enable
using System;
interface I { T? Any<T>(T? t); T Plain<T>(T t) where T : class; }
abstract class A
{
    public virtual string Over<T>(T? t) where T : struct => "A struct";
    public virtual string Over<T>(T? t) where T : class => "A class";
    public virtual T? Of<T>(T? t) where T : A => t;
    public virtual T? Disposed<T>(T? t) where T : IDisposable => t;
}
class B : A, I
{
    T? I.Any<T>(T? t) where T : default => t;
    T I.Plain<T>(T t) => t;
    public override string Over<T>(T? t) => "B struct";
    public override string Over<T>(T? t) where T : class => "B class";
    public override T? Of<T>(T? t) where T : class => t;
    public override T? Disposed<T>(T? t) where T : default => t;
    public static U Local<U>(U u)
    {
        U kept = u;
        Action a = () => Console.WriteLine(kept);
        a();
        static U Same(U q) { U r = q; Console.WriteLine(r); return r; }
        return Same(kept);
    }
}
class P { static void Main() { } }"#,
        None,
    ) else {
        return;
    };
    expect(
        &text,
        &[
            "T? I.Any<T>(T? t) where T : default",
            "T I.Plain<T>(T t)\n",
            "string Over<T>(T? t)\n",
            "string Over<T>(T? t) where T : class\n",
            "T? Of<T>(T? t) where T : class\n",
            "T? Disposed<T>(T? t) where T : default\n",
            "U Same(U q)",
        ],
    );
    compiles_again(&text);
}
