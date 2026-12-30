//! Values that cannot be what they are used as, and members that cannot be
//! what they stand for: what Roslyn says of them, line by line, and that it is
//! said of nothing else. Against the real core library, since of the
//! synthesised one nothing is certain.

use std::path::PathBuf;

use rustlyn_semantics::Compilation;
use rustlyn_syntax::parse;
use rustlyn_text::SourceText;

/// The shared framework directory to read assemblies out of, if there is one
/// (`RUSTLYN_FRAMEWORK`, or beside the `dotnet` that `RUSTLYN_DOTNET` or
/// `DOTNET_ROOT` names, or beside the one on the path).
fn framework() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("RUSTLYN_FRAMEWORK") {
        let path = PathBuf::from(path);
        return path.is_dir().then_some(path);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(path) = std::env::var("RUSTLYN_DOTNET") {
        roots.extend(PathBuf::from(path).parent().map(PathBuf::from));
    }
    if let Ok(root) = std::env::var("DOTNET_ROOT") {
        roots.push(PathBuf::from(root));
    }
    if let Ok(paths) = std::env::var("PATH") {
        roots.extend(std::env::split_paths(&paths));
    }
    let mut versions: Vec<_> = roots
        .into_iter()
        .find_map(|root| std::fs::read_dir(root.join("shared/Microsoft.NETCore.App")).ok())?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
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
}

/// Checks that each line has the errors its `// CS…` comment lists, in any
/// order, and that no other line has one.
#[track_caller]
fn check(source: &str) {
    let Some(directory) = framework() else {
        eprintln!("no .NET shared framework found; skipping");
        return;
    };
    let bytes: Vec<Vec<u8>> = [
        "System.Private.CoreLib.dll",
        "System.Runtime.dll",
        "System.Console.dll",
        "System.Collections.dll",
        "System.Collections.Immutable.dll",
        "System.Linq.dll",
    ]
    .iter()
    .filter_map(|name| std::fs::read(directory.join(name)).ok())
    .collect();
    let images: Vec<&[u8]> = bytes.iter().map(Vec::as_slice).collect();
    let tree = parse(SourceText::new("Program.cs", source));
    let compilation = Compilation::create_with_references(vec![tree], &images);
    let mut found: Vec<(usize, String)> = compilation
        .source_diagnostics()
        .into_iter()
        .map(|entry| entry.diagnostic.clone())
        .chain(
            compilation
                .semantic_diagnostics()
                .into_iter()
                .map(|entry| entry.diagnostic),
        )
        .filter(|diagnostic| diagnostic.is_error())
        .map(|diagnostic| {
            let before = &source[..diagnostic.span().start() as usize];
            (
                before.matches('\n').count() + 1,
                diagnostic.code().to_string(),
            )
        })
        .collect();
    let mut wanted: Vec<(usize, String)> = source
        .lines()
        .enumerate()
        .filter_map(|(at, line)| Some((at + 1, line.split_once("// CS")?.1)))
        .flat_map(|(at, codes)| {
            format!("CS{codes}")
                .split_whitespace()
                .map(|code| (at, code.to_string()))
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort();
    wanted.sort();
    assert_eq!(found, wanted, "{source}");
}

#[test]
fn a_collection_expression_is_for_a_collection() {
    check(
        r#"using System; using System.Collections; using System.Collections.Generic;
class NoAdd : IEnumerable { public IEnumerator GetEnumerator() => null; }
class Wants : List<int> { public Wants(int x) { } }
class Hidden : List<int> { private Hidden() { } }
abstract class Abstract : List<int> { }
class Through { public static implicit operator Through(int[] a) => null; }
interface IMine : IEnumerable<int> { }
class P<Z> {
    static object F() => [1]; // CS9174
    int p => [1]; // CS9174
    static void O(object o) { } static void S(int a) { } static void S(string a) { } static void T<X>(X x) { } static void L<X>(List<X> x) { }
    static IEnumerable<object> It() { yield return [1]; } // CS9174
    static void M(Z z, object o, bool q, dynamic d) {
        int a = [1]; // CS9174
        int? b = [1]; // CS9174
        object c = [1]; // CS9174
        d = [1]; // CS9174
        z = [1]; // CS9174
        IEnumerator e = [1]; // CS9174
        ISet<int> f = [1]; // CS9174
        IMine g = [1]; // CS9174
        IList h = [1]; // CS9174
        Action i = [1]; // CS9174
        int[,] j = [1]; // CS9174
        (int, int) k = [1, 2]; // CS9174
        Through l = [1]; // CS9174
        KeyValuePair<int, int> m = [1]; // CS9174
        NoAdd n = [1]; // CS1061
        NoAdd n0 = [];
        Wants w = [1]; // CS9214
        Hidden r = [1]; // CS0122
        Abstract s = [1]; // CS0144
        string t = []; // CS1729
        object[] u = [[1]]; // CS9174
        object v = (object)[1]; // CS9174
        int x = q ? [1] : 2; // CS9174
        Func<object> y = () => [1]; // CS1662 CS9174
        throw [1]; // CS9174
    }
    static void Calls() {
        O([1]); // CS9174
        S([1]); // CS9174
        T([1]); // CS0411
        T([]); // CS0411
        L([]); // CS0411
        T<object>([1]); // CS9174
        L([1]);
        T<int[]>([1]);
    }
    static void Nothing(bool q, object o) {
        var a = [1]; // CS9176
        var b = []; // CS9176
        _ = [1]; // CS9176
        [1].ToString(); // CS9176
        if ([1]) { } // CS9176
        foreach (var c in [1, 2]) { } // CS9176
        using var d = [1]; // CS9176
        lock ([1]) { } // CS9176
        switch ([1]) { } // CS9176
        var e = new { A = [1] }; // CS9176
        var f = ([1], 2); // CS9176
        var g = [1] as object; // CS9176
        var h = [1] ?? [2]; // CS9176
        var i = -[1]; // CS9176
    }
}
"#,
    );
}

#[test]
fn what_is_walked_has_an_enumerator() {
    check(
        r#"using System; using System.Collections; using System.Collections.Generic; using System.Threading.Tasks;
class E { } struct S { }
class Private { IEnumerator GetEnumerator() => null; }
class Static { public static IEnumerator GetEnumerator() => null; }
class P {
    static void V() { }
    static async Task M(int n, object o, dynamic d, int? m, E e, S s, Action a, Private p, Static t, IEnumerable<int> i, IAsyncEnumerable<int> y) {
        foreach (var x in 5) { } // CS1579
        foreach (int x in n) { } // CS1579
        foreach (var x in m) { } // CS1579
        foreach (var x in o) { x.Anything(); } // CS1579
        foreach (var x in e) { } // CS1579
        foreach (var x in s) { } // CS1579
        foreach (var x in a) { } // CS1579
        foreach (var x in p) { } // CS1579
        foreach (var x in t) { } // CS1579
        foreach (var x in (1, 2)) { } // CS1579
        foreach (var x in V()) { } // CS1579
        foreach (var x in null) { } // CS0186
        foreach (var x in default) { } // CS8716
        foreach (var x in V) { } // CS0446
        foreach (var x in () => 1) { } // CS0446
        foreach (var x in y) { } // CS8414
        await foreach (var x in i) { } // CS8415
        await foreach (var x in e) { } // CS8411
        await foreach (var x in 5) { } // CS8411
        await foreach (var x in y) { }
        foreach (var x in d) { }
        int[] b = [.. 5]; // CS9212
        List<int> c = [1, .. o]; // CS9212
        int[] f = [.. null]; // CS0186
        int[] g = [.. V]; // CS0446
        int[] h = [.. y]; // CS8414
        object[] j = [.. d, .. i];
    }
    [System.Runtime.CompilerServices.InlineArray(4)] struct Four { int first; public IAsyncEnumerator<int> GetAsyncEnumerator() => null; }
    static async Task Buffers(Four f) { foreach (var x in f) { } await foreach (var x in f) { } int[] a = [.. f]; List<int> b = [.. f, 1]; }
    static object Pick(int a) => null; static List<Pair> Pick(string a) => null; class Pair { public object A; public int[] B; }
    static void Guess() {
        var a = Pick(undefined); // CS0103
        foreach (var x in a) { }
        foreach (var x in Pick(undefined)) { } // CS0103
        var b = Pick(undefined).ToString(); // CS0103
        foreach (var x in b) foreach (var y in x) { }
    }
    static void G<X, Y, Z>(X x, Y y, Z z) where Y : IEnumerable where Z : IEnumerable<int> {
        foreach (var v in x) { } // CS1579
        foreach (var v in y) { }
        int[] a = [.. x]; // CS9212
        int[] b = [.. z];
    }
}
"#,
    );
}

#[test]
fn a_tuple_with_a_null_in_it_is_only_a_tuple() {
    check(
        r#"using System; using System.Collections.Generic;
class C { public static implicit operator C((int, string) t) => null; }
struct Cast { public static explicit operator Cast((byte, string) t) => default; }
class P {
    static void V() { } static void O(object o) { }
    static object F() => (1, null); // CS8135
    static void M<T>(bool q) {
        object a = (1, null); // CS8135
        object b = (1, V); // CS8135
        object c = (1, () => 1); // CS8135
        object d = (1, default); // CS8135
        object e = ((1, null), 2); // CS8135
        ValueType f = (1, null); // CS8135
        int g = (1, null); // CS8135
        dynamic h = (1, null); // CS8135
        T i = (1, null); // CS8135
        (int, int, int) j = (1, null); // CS8135
        (int, object) k = (1, (1, null)); // CS8135
        (object, int)? l = (1, null); // CS8135
        object m = (object)(1, null); // CS8135
        object n = q ? (1, null) : 2; // CS8135
        object[] o = [(1, null)]; // CS8135
        Func<object> p = () => (1, null); // CS1662 CS8135
        O((1, null)); // CS1503
        var r = (1, null); // CS0815
        var s = (1, V); // CS0815
        var t = default; // CS8716
        _ = (1, null); // CS8183
        _ = null; // CS8183
        _ = default; // CS8716
        _ = default(int);
        var c1 = (Cast)(1, null);
        var c2 = (Cast?)(1, null);
        var c3 = (Cast)(q ? 1 : 2, null); // CS8135
        object u = (1, undefined, null); // CS0103
    }
    static (int, string) Right(bool q) {
        (int, string) a = (1, null); (byte, string)? b = (1, null); (object, int[]) c = (null, [1]); C d = (1, null);
        object e = (1, "a"); object f = ((object)null, 1); IEquatable<(int, int)> g = (1, 2); var h = (a: (string)null, 1);
        var i = new[] { (1, null), (2, "b") }; List<(int, string)> j = [(1, null)]; j.Add((1, null)); bool k = (1, null) == (1, "b");
        _ = q ? (1, null) : (2, "b"); (int l, string m) = (1, null); (string, Func<int>) n = (null, () => 1); (int, string) o = (1, default);
        return (1, null);
    }
}
"#,
    );
}

#[test]
fn a_member_is_what_it_overrides_or_implements() {
    check(
        r#"using System; using System.Collections; using System.Collections.Generic;
interface I { void M(); int P { get; } event Action E; T G<T>(T t); T? N<T>(T? t) where T : class; void L<T>(List<T?> t) where T : class; }
interface J : I { }
class A {
    public virtual int R() => 1; public virtual A Self() => null; public virtual object O => null; public virtual string S { get; set; }
    public virtual dynamic D() => null; public virtual (int a, int b) T() => default; public virtual List<X> G<X>(X x) => null; public virtual nint I() => 0;
    public virtual Y? N<Y>(Y? y) where Y : class => null; public virtual Y? K<Y>() where Y : class => null; public virtual Y? W<Y>(Y? y) where Y : struct => null;
}
class Right : A {
    public override int R() => 1; public override Right Self() => null; public override string O => null; public override string S { get; set; }
    public override object D() => null; public override (int, int) T() => default; public override List<U> G<U>(U x) => null; public override IntPtr I() => 0;
    public override Y? N<Y>(Y? y) where Y : class => null; public override Y? K<Y>() where Y : class => null; public override Y? W<Y>(Y? y) => null;
}
class N { } class Q : N { }
class Base { public virtual N M() => null; public virtual N P => null; public virtual T G<T, U>() where T : class where U : class, T => null; }
class Derived<T> : Base where T : N { public override T M() => null; public override T P => null; public override U G<T1, U>() => null; }
class ByRef { public virtual int M(out int x) { x = 1; return 1; } public virtual int N(ref int x) => 1; public virtual int O(in int x) => 1; public virtual int P(ref readonly int x) => 1; }
class ByRefToo : ByRef {
    public override int M(ref int x) => 1; // CS0115
    public override string N(out int x) { x = 1; return null; } // CS0115
    public override int O(ref readonly int x) => 1;
    public override string P(in int x) => null; // CS0508
}
class Wrong : A {
    public override long R() => 1; // CS0508
    public override object Self() => null; // CS0508
    public override object S { get; set; } // CS1715
    public override Y? K<Y>() => null; // CS0453 CS0508
    public override Y? N<Y>(Y? y) => null; // CS0115 CS0453 CS0453
}
class Implements : I, IEnumerable<int> {
    void I.M() { } int I.P => 1; event Action I.E { add { } remove { } } T I.G<T>(T t) => t; T? I.N<T>(T? t) where T : class => null; void I.L<T>(List<T?> t) where T : class { }
    IEnumerator<int> IEnumerable<int>.GetEnumerator() => null; IEnumerator IEnumerable.GetEnumerator() => null;
    void I.M(int x) { } // CS0539
    int I.G<T>(T t) => 1; // CS9334
    int I.Q => 1; // CS0539
    void I.L<T>(T? t) { } // CS0453 CS0539
}
interface H { int P { get; } List<int> L(); }
class Mistyped : H { // CS0535 CS0535
    long H.P => 1; // CS9333
    List<long> H.L() => null; // CS9334
}
class Inherited : J {
    void I.M() { } int I.P => 1; event Action I.E { add { } remove { } } T I.G<T>(T t) => t; T? I.N<T>(T? t) where T : class => null; void I.L<T>(List<T?> t) where T : class { }
    void J.M() { } // CS0539
}
"#,
    );
}
