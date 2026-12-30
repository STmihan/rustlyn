//! Code that Roslyn accepts, in the shapes that used to be reported as wrong
//! or that overflowed the stack. Every case here was put to Roslyn, and none
//! of them has a diagnostic.

use rustlyn_semantics::Compilation;
use rustlyn_syntax::parse;
use rustlyn_text::SourceText;

/// The codes of every error a file gets.
fn errors(source: &str) -> Vec<String> {
    let compilation = Compilation::create(vec![parse(SourceText::new("Program.cs", source))]);
    compilation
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
        .map(|diagnostic| diagnostic.code().to_string())
        .collect()
}

fn clean(source: &str) {
    assert_eq!(errors(source), Vec::<String>::new(), "{source}");
}

// MARK: - a default value that names its own method

#[test]
fn a_default_value_naming_its_own_method_ends() {
    // Binding the default needs the method group's type, which needs the
    // signature, which needs the default.
    errors("class C { void M(object a = new[] { M }) { } }");
    errors("class C { void M(object a = new object[] { M }) { } }");
    errors("class C { void M(object a = M) { } }");
    errors(
        "class C { void M(object a = new[] { N }) { } void N(object b = new[] { M }) { } void M() { } }",
    );
    errors("class C { void M() { void F(object a = new[] { F }) { } } }");
}

#[test]
fn nameof_of_the_method_is_a_default_value() {
    clean("class C { void M(string a = nameof(M)) { } }");
}

// MARK: - names in the attributes of local functions and lambdas

#[test]
fn an_attribute_on_a_local_function_names_a_constant_of_the_method() {
    clean(
        "using System;
         class A : Attribute { public A(int p) { } public int Prop { get; set; } }
         class Program {
             static void Main() {
                 const int N = 10;
                 void F([A(N)] int x) { }
                 [A(N, Prop = N)][return: A(N)] int G() => N;
                 F(1); G();
             }
         }",
    );
}

#[test]
fn an_attribute_on_a_lambda_names_a_constant_of_the_method() {
    clean(
        "using System;
         class A : Attribute { public A(int p) { } public int Prop { get; set; } }
         class Program {
             static void Main() {
                 const int N = 10;
                 var lam = [A(N, Prop = N)] ([A(Prop = N)] int x) => x;
                 lam(1);
             }
         }",
    );
}

#[test]
fn an_attribute_on_a_local_function_naming_nothing_is_still_wrong() {
    assert_eq!(
        errors(
            "using System;
             class A : Attribute { public A(int p) { } }
             class Program { static void Main() { [A(Missing)] void F() { } F(); } }"
        ),
        vec!["CS0103"]
    );
}

// MARK: - definite assignment

#[test]
fn a_struct_of_empty_structs_is_assigned_where_declared() {
    clean(
        "struct S { }
         struct T { S s1, s2, s3; static T M() { T t; return t; } }",
    );
}

#[test]
fn a_struct_with_a_field_is_not() {
    assert_eq!(
        errors("struct S { int x; } class C { S M() { S s; return s; } }"),
        vec!["CS0165"]
    );
}

#[test]
fn a_conditional_access_on_a_constant_always_runs_its_call() {
    clean(
        "class C {
             void M() {
                 int x, y;
                 _ = \"a\"?.Equals(x = y = 0) == true ? x.ToString() : y.ToString();
             }
         }",
    );
}

#[test]
fn a_cast_conditional_access_coalesced_with_a_throw_ran_its_call() {
    clean(
        "class C {
             void M1(C c1) {
                 int x;
                 _ = (object)c1?.M(x = 0) ?? throw new System.Exception();
                 x.ToString();
             }
             C M(object obj) { return this; }
         }",
    );
}

#[test]
fn a_type_test_or_bool_pattern_of_a_conditional_access_ran_the_call() {
    // `x` is assigned wherever the test holds, `y` is not.
    assert_eq!(
        errors(
            "class C {
                 C M0(object obj) => this;
                 bool B(object obj) => false;
                 void M1(C c) {
                     int x, y;
                     _ = c?.M0(x = y = 0) is C ? x.ToString() : y.ToString();
                 }
                 void M2(C c) {
                     int x, y;
                     _ = c?.B(x = y = 0) is true or false ? x.ToString() : y.ToString();
                 }
             }"
        ),
        vec!["CS0165", "CS0165"]
    );
}

#[test]
fn a_nullable_struct_compared_with_null_after_a_conditional_access() {
    assert_eq!(
        errors(
            "struct S {
                 public S M0(out int x, out int y) { x = 1; y = 1; return this; }
                 public void M1(S? s) {
                     int x, y;
                     _ = s?.M0(out x, out y) != null ? x.ToString() : y.ToString();
                 }
             }"
        ),
        vec!["CS0165"]
    );
}

// MARK: - expression variables

#[test]
fn a_variable_of_the_receiver_is_in_scope_in_the_arguments_of_the_call() {
    clean(
        "public class C {
             public C(out int x) { x = 0; }
             public C(bool b) { }
             C M0(C c) => c;
             C M1(int x) => null;
             bool TP(out int x) { x = 0; return true; }
             void M(int a) {
                 M0(new(out var x)).M1(x);
                 M0(new C(a is var y)).M1(y);
                 M0(new C(a is var z)).M1(z);
                 M0(null).M1(TP(out var w) ? w : 0);
             }
         }",
    );
}

#[test]
fn variables_of_a_target_typed_new_are_in_scope_after_it() {
    clean(
        "public class C {
             public C(bool x) { }
             void M(int a) {
                 M2(new(a is var x), x);
                 M2(new(GetBool(a is var y)), y);
             }
             void M2(C c, int x) { }
             bool GetBool(bool x) => x;
         }",
    );
}

// MARK: - names

#[test]
fn a_member_that_cannot_be_called_does_not_hide_a_method_further_out() {
    clean(
        "class A {
             delegate void D();
             static void Goo() { }
             class B {
                 const int Goo = 123;
                 static void Main() { Goo(); Bar(Goo); }
                 static void Bar(int x) { }
                 static void Bar(D x) { }
             }
         }",
    );
    clean(
        "class A {
             static void Goo(object x) { }
             class B {
                 class Goo { public const int N = 3; }
                 static void Main() { Goo(Goo.N); }
             }
         }",
    );
}

#[test]
fn a_name_with_type_arguments_is_no_local() {
    clean(
        "struct @var<T> { public static T field; }
         class Program {
             static void Main() { var var = \"A\"; var xs = var<int>.field; }
         }",
    );
}

#[test]
fn a_generic_attribute_is_found_by_its_arity() {
    clean(
        "using System;
         class MarkAttribute<T> : Attribute { }
         [Mark<int>] class C { }",
    );
}

// MARK: - types

#[test]
fn a_pointer_minus_null_is_a_pointer_difference() {
    clean(
        "unsafe class C { long M(int* p) { return p - null; } long N(int* p) { return null - p; } }",
    );
}

#[test]
fn a_covariant_return_is_the_overriding_type() {
    clean(
        "public class Base { public virtual object M() => null; public virtual object P => null; }
         public class Derived : Base { public override string M() => null; public override string P => null; }
         public class Program : Derived {
             string A(Derived d) { return d.M(); }
             string B(Derived d) { return d.P; }
             string C() { return M(); }
         }",
    );
    assert_eq!(
        errors(
            "public class Base { public virtual object M() => null; }
             public class Derived : Base { public override string M() => null; }
             public class Program { string A(Base b) { return b.M(); } }"
        ),
        vec!["CS0266"]
    );
}

#[test]
fn an_override_keeps_the_struct_constraint_of_what_it_overrides() {
    clean(
        "class A { public virtual T? Goo<T>() where T : struct { return null; } }
         class B : A { public override T? Goo<T>() { return null; } }",
    );
    clean(
        "abstract class Base { public abstract void Goo<T>(T? value) where T : struct; }
         class Derived : Base { public override void Goo<T>(T? value) { } }",
    );
}

#[test]
fn dynamic_and_object_bounds_are_one_type_to_inference() {
    clean(
        "class C {
             static void Main() {
                 object o = null; dynamic d = null;
                 var doc = (new[] { ((a: d, b: o), c: 2) }).ToList2();
                 var odc = (new[] { ((a: o, b: d), c: 2) }).ToList2();
                 var t1 = Test1(ref doc, odc);
                 var t2 = Test2(doc, ref odc);
                 var t3 = Test3(ref doc, ref odc);
             }
             static T Test1<T>(ref T x, T y) => x;
             static T Test2<T>(T x, ref T y) => x;
             static T Test3<T>(ref T x, ref T y) => x;
         }
         static class X { public static T[] ToList2<T>(this T[] a) => a; }",
    );
}

#[test]
fn function_pointer_types_are_inferred_through() {
    clean(
        "unsafe class C {
             public void M1<T>(delegate*<T, void> param) { }
             public void M2<T>(delegate*<T> param) { }
             public void M3<T>(delegate*<T, T> param) { }
             public void M() {
                 delegate*<string, void> p = null;
                 M1(p);
                 delegate*<string> q = null;
                 M2(q);
                 delegate*<int, int> r = null;
                 M3(r);
             }
         }",
    );
}

#[test]
fn function_pointer_inference_follows_the_variance_of_reference_types() {
    clean(
        "unsafe class C {
             public void M1<T>(delegate*<T, void> a, delegate*<T, void> b) { }
             public void M2<T>(delegate*<T> a, delegate*<T> b) { }
             public void M() {
                 delegate*<string, void> p1 = null;
                 delegate*<object, void> p2 = null;
                 M1(p1, p2);
                 delegate*<string> q1 = null;
                 delegate*<object> q2 = null;
                 M2(q1, q2);
             }
         }",
    );
    assert_eq!(
        errors(
            "unsafe class C {
                 public void M1<T>(delegate*<T, void> a, delegate*<T, void> b) { }
                 public void M() {
                     delegate*<int*, void> p3 = null;
                     delegate*<void*, void> p4 = null;
                     M1(p3, p4);
                 }
             }"
        ),
        vec!["CS0411"]
    );
}

#[test]
fn function_pointers_differing_in_object_and_dynamic_are_one_signature() {
    clean(
        "unsafe class Base {
             protected virtual void M1(delegate*<dynamic> ptr) { }
             protected virtual delegate*<object, void> M4() => throw null;
         }
         unsafe class Derived : Base {
             protected override void M1(delegate*<object> ptr) { }
             protected override delegate*<dynamic, void> M4() => throw null;
         }",
    );
}

#[test]
fn constants_in_a_collection_expression_reach_a_byte_parameter_of_an_extension() {
    clean(
        "class Foo { }
         static class E { public static bool Eq(this Foo s, byte[] o) => true; }
         class C { void M(Foo f) { f.Eq([0, 1]); } }",
    );
}

// MARK: - syntax

#[test]
fn an_enum_may_have_no_body() {
    clean("enum Figure; enum Other : int;");
}

#[test]
fn partial_before_a_name_and_a_semicolon_is_a_type() {
    clean(
        "partial class EnumPartial {
             internal enum @partial { }
             partial M;
         }",
    );
}

#[test]
fn an_event_may_have_an_empty_nested_initializer() {
    clean(
        "class Program {
             public event System.Action F;
             static Program M() => new Program() { F = { } };
         }",
    );
}

#[test]
fn an_out_variable_of_with_is_in_scope_in_the_elements() {
    clean("class C { void M() { int[] a = [with(out var x), x, x + 1]; } }");
}

// MARK: - `dynamic` beside another type

#[test]
fn a_conditional_with_a_dynamic_branch_is_dynamic_whichever_comes_first() {
    // The type was the first branch's where that converted to the other's,
    // so `flag ? text : dyn` was a `string` and the call on it was bound at
    // compile time (and failed at run time); `flag ? dyn : text` was right.
    clean(
        "class C {
             void M(bool flag, object o, string s, dynamic d, int i) {
                 var a = flag ? o : d; int a1 = a.Length;
                 var b = flag ? d : o; int b1 = b.Length;
                 var c = flag ? s : d; int c1 = c.Missing();
                 var e = flag ? i : d; int e1 = e.Missing;
                 var f = flag ? null : d; int f1 = f.Missing;
             }
         }",
    );
}

#[test]
fn the_best_common_type_with_a_dynamic_among_the_elements_is_dynamic() {
    clean(
        "class C {
             void M(bool flag, object o, string s, dynamic d, int i) {
                 var a = new[] { o, d }; int a1 = a[0].Length;
                 var b = new[] { d, o }; int b1 = b[0].Length;
                 var c = new[] { s, d }; int c1 = c[1].Missing;
                 var e = new[] { i, d }; int e1 = e[0].Missing;
                 var f = flag switch { true => o, _ => d }; int f1 = f.Length;
                 var g = flag switch { true => d, _ => o }; int g1 = g.Length;
             }
         }",
    );
}

#[test]
fn a_lambda_that_gives_back_a_dynamic_value_has_that_type_to_inference() {
    // The conversion of the body to the `object` the probe asks for took the
    // `dynamic` with it, so `T` was inferred as `object` and `a.Length` was
    // reported as missing.
    clean(
        "class C {
             static T Make<T>(System.Func<T> f) => f();
             static T Apply<A, T>(A a, System.Func<A, T> f) => f(a);
             void M(dynamic d, object o, bool flag) {
                 var a = Make(() => (dynamic)\"abc\"); int a1 = a.Length;
                 var b = Make(() => d); int b1 = b.Length;
                 var c = Apply(1, x => (dynamic)x); int c1 = c.Missing;
                 var e = Make(() => { if (flag) return o; return d; }); int e1 = e.Length;
                 var f = Make(() => { if (flag) return d; return o; }); int f1 = f.Length;
                 var g = Make(() => flag ? o : d); int g1 = g.Length;
             }
         }",
    );
}

#[test]
fn a_lambda_that_gives_back_an_object_stays_an_object() {
    assert_eq!(
        errors(
            "class C {
                 static T Make<T>(System.Func<T> f) => f();
                 void M(object o) {
                     var a = Make(() => o); int a1 = a.Length;
                     var b = Make(() => (object)\"abc\"); int b1 = b.Length;
                 }
             }"
        ),
        ["CS1061", "CS1061"]
    );
}

// MARK: - `+` and `-` on delegates

#[test]
fn a_delegate_combined_with_a_lambda_or_a_method_group_takes_the_delegates_type() {
    clean(
        "class C {
             static void Log(int x) { }
             static int One() => 1;
             void M() {
                 System.Action<int> a = x => { };
                 System.Action<int> b = a + (x => Log(x));
                 System.Action<int> c = (x => Log(x)) + a;
                 System.Action<int> d = a + Log;
                 System.Action<int> e = Log + a;
                 System.Action<int> f = a - Log;
                 System.Action<int> g = a + delegate (int x) { };
                 System.Func<int> h = One;
                 System.Func<int> i = h + (() => 2);
                 var j = a + (x => Log(x));
                 object k = a - (x => { });
                 a += x => Log(x);
                 a -= Log;
             }
         }",
    );
}

#[test]
fn a_delegate_combined_with_what_cannot_be_it_is_an_operator_error() {
    // Two functions say nothing to each other, and a lambda with another
    // number of parameters than the delegate cannot be the delegate.
    assert_eq!(
        errors(
            "class C {
                 static void Log(int x) { }
                 void M() {
                     System.Action<int> a = x => { };
                     var b = (x => { }) + (y => { });
                     var c = a + (() => { });
                     var d = Log + Log;
                     var e = a + ((x, y) => { });
                 }
             }"
        ),
        ["CS0019", "CS0019", "CS0019", "CS0019"]
    );
}

// MARK: - `is` patterns that take every value

#[test]
fn a_pattern_that_takes_every_value_leaves_nothing_unassigned() {
    // `or` of what does not match and what does covers the input, which
    // Roslyn knows, and the `else` it implies is never taken.
    clean(
        "class C {
             void M(object o, int? ni, string s, int n, bool? nb, byte by, N link) {
                 int a; if (ni is int or null) a = 1; Use(a);
                 int b; if (o is string or not string) b = 1; Use(b);
                 int c; if (s is null or not null) c = 1; Use(c);
                 int d; if (o is object or null) d = 1; Use(d);
                 int e; if (o is not null or null) e = 1; Use(e);
                 int f; if (ni is { } or null) f = 1; Use(f);
                 int g; if (ni is null or int) g = 1; Use(g);
                 int h; if (s is object or null) h = 1; Use(h);
                 int i; if (o is not object or object) i = 1; Use(i);
                 int j; if ((o is string or not string) && true) j = 1; Use(j);
                 int k; if (ni is int or not int) k = 1; Use(k);
                 int l; if (nb is true or false or null) l = 1; Use(l);
                 int m; if (n is < 0 or >= 0) m = 1; Use(m);
                 int p; if (ni is (< 0 or >= 0) or null) p = 1; Use(p);
                 int q; if (by is >= 0 and <= 255) q = 1; Use(q);
                 int r; if (n is (> 0 and < 10) or not (> 0 and < 10)) r = 1; Use(r);
                 int t; if (link is { Next: null } or { Next: not null } or null) t = 1; Use(t);
             }
             static void Use(int x) { }
         }
         class N { public N Next; }",
    );
}

#[test]
fn a_pattern_that_may_miss_a_value_still_leaves_a_variable_unassigned() {
    // Each of these takes everything but one kind of value, and the use after
    // it is CS0165 in Roslyn.
    for pattern in [
        "ni is int",
        "ni is null",
        "ni is not null",
        "o is string",
        "o is string or int",
        "o is not null",
        "s is object",
        "s is string",
        "s is not null or \"a\"",
        "o is not int and not null or null",
        "ni is int or not null",
        "ni is (> 0 or < 0) or null",
        "ni is (> 0 or < 0)",
        "by is >= 0 and < 255",
        "link is { Next: null } or { Next: not null }",
        "link is { Next: null } or null",
    ] {
        assert_eq!(
            errors(&format!(
                "class C {{
                     void M(object o, int? ni, string s, byte by, N link) {{
                         int r; if ({pattern}) r = 1; Use(r);
                     }}
                     static void Use(int x) {{ }}
                 }}
                 class N {{ public N Next; }}"
            )),
            ["CS0165"],
            "{pattern}"
        );
    }
}

/// A `switch` expression on the right of a compound assignment goes to the
/// type on the left arm by arm, as it does in a plain assignment: the arms
/// alone would make an `int`, and judging that `int` against a `byte` was a
/// CS0266 Roslyn does not report. A conditional has a type of its own, and
/// is judged by it.
#[test]
fn a_switch_expression_on_the_right_of_a_compound_assignment_is_not_judged_by_its_arms() {
    clean(
        "enum K { A, B }
         class C {
             void M(K k, byte b, short s, sbyte sb) {
                 b |= k switch { K.A => 1, K.B => 0, _ => 2 };
                 b += k switch { K.A => 1, _ => 2 };
                 s *= k switch { K.A => 3, _ => 4 };
                 sb ^= (k switch { K.A => 1, _ => 2 });
             }
         }",
    );
    assert_eq!(
        errors(
            "class C {
                 void M(bool f, byte b) {
                     b |= f ? 1 : 0;
                 }
             }"
        ),
        ["CS0266"]
    );
}

// MARK: - the target of a null-conditional assignment

#[test]
fn the_target_of_a_null_conditional_assignment_is_written_and_not_read() {
    // `x?.F += 3;` has no value to hand back, so a `T` that cannot be made nullable is no
    // trouble; where the value of the assignment is used (`var r = x?.F += 2;`) it is CS8978.
    clean(
        "interface I1 { void operator +=(int x); }
         class C2<T> where T : I1 { public T F; }
         class P {
             static void M<T>(C2<T> x) where T : I1 { x?.F += 3; x?.F = default; }
         }",
    );
    assert_eq!(
        errors(
            "interface I1 { void operator +=(int x); }
             class C2<T> where T : I1 { public T F; }
             class P {
                 static void M<T>(C2<T> x) where T : I1 { var r = x?.F += 2; }
             }"
        ),
        ["CS8978"]
    );
}

// MARK: - instance operators

#[test]
fn an_instance_operator_is_called_on_a_variable_and_a_static_one_where_there_is_none() {
    clean(
        "class K {
             public int F;
             public void operator +=(int x) { F += x; }
             public void operator ++() { F++; }
             public void operator checked --() { F--; }
             public void operator --() { F--; }
         }
         struct S {
             public static S operator +(S a, int b) => a;
             public void operator ++() { }
             public void Self() { this += 1; ++this; }
         }
         class P {
             K k = new K(); S s; K[] ks = new K[1];
             void M(ref S r) { k += 1; ++k; k++; ks[0] += 2; s += 1; ++s; s++; r += 1; checked { --k; } var a = k += 1; var b = s += 2; }
         }",
    );
}

// MARK: - local functions, conversions and queries that were reported as wrong

#[test]
fn a_generic_local_function_infers_its_type_parameter_from_a_lambda_argument() {
    // `U Conv<U>(F<int, U> f)` called with `x => x + 1` is `Conv<int>`, as a method of that shape
    // is: the call was resolved on the types of the arguments alone, which a lambda has none of.
    clean(
        r#"delegate R F<A, R>(A a);
         delegate void G<A>(A a);
         class Gen<T> {
             public int Run(T seed) {
                 U Conv<U>(F<T, U> f) => f(seed);
                 return Conv(x => 5);
             }
         }
         class P {
             static int A() { U Conv<U>(F<int, U> f) => f(1); return Conv(x => x + 1); }
             static string B() { var r = Conv(x => "s"); return r; static U Conv<U>(F<int, U> f) => f(7); }
             static int C() {
                 int Outer() {
                     V Twice<V>(F<int, V> f, F<V, V> g) => g(f(0));
                     return Twice(i => 3, v => v * 2);
                 }
                 return Outer();
             }
             static int D() {
                 R Map<S, R>(S s, F<S, R> f) => f(s);
                 void Do<X>(X x, G<X> a) { a(x); }
                 Do(5, v => { });
                 return Map(4, x => x + 1) + Map("ab", s => 1);
             }
         }"#,
    );
}

#[test]
fn a_user_defined_conversion_is_followed_by_a_lifted_standard_one() {
    // §10.5.4: the second step of a user-defined implicit conversion is any standard implicit
    // conversion, `int?` to `long?` and `double?` among them, and an `S?` is lifted over an
    // operator that gives a nullable itself.
    clean(
        "class N1 { public static implicit operator int?(N1 n) { return 5; } }
         class N2 { public static implicit operator int(N2 n) { return 6; } }
         struct S1 { public static implicit operator int?(S1 n) { return 8; } }
         struct S2 { public static implicit operator int(S2 n) { return 9; } }
         class N3 { public static implicit operator int?(N3 n) { return 5; } public static implicit operator long(N3 n) { return 55; } }
         class P {
             static void Main() {
                 long? a = new N1(); double? b = new N1(); long? c = new N2(); double? d = new N2();
                 S1 s1 = default(S1); S1? n1 = s1; long? e = s1; long? f = n1; double? g = n1;
                 S2? n2 = new S2(); long? h = n2; long? i = new N3();
             }
         }",
    );
}

#[test]
fn a_select_after_a_second_from_needs_only_select_many() {
    // The `select` is the result selector of the `SelectMany` (§12.20.3), so a type that has no
    // `Select` still has a query of two `from`s ending in one.
    clean(
        "delegate R F<A, R>(A a);
         delegate R F2<A, B, R>(A a, B b);
         class Box<T> {
             public Box<V> SelectMany<U, V>(F<T, Box<U>> f, F2<T, U, V> r) { return null; }
         }
         class P {
             static void M(Box<int> a, Box<string> b) {
                 var q = from x in a from y in b select x + y;
                 var r = from x in a from y in b from z in a select y + z;
             }
         }",
    );
}

#[test]
fn a_class_deriving_from_a_construction_of_itself_is_bound_and_ends() {
    // `class A<T> : A<A<T>>` is circular (CS0146 in Roslyn); each base of it is a new type, and
    // whatever walks them has to stop. A curiously recurring base is not circular.
    let _ = errors(
        "class A<T> : A<A<T>> { } class P { static void Main() { A<int> a = new A<int>(); } }",
    );
    let _ = errors("class A<T> : B<T> { } class B<T> : C<B<T>> { } class C<T> : A<C<T>> { }");
    clean(
        "class Base<T> { }
         class L<T> : Base<L<L<T>>> { }
         abstract class E<TSelf> where TSelf : E<TSelf> { public TSelf Me { get { return (TSelf)this; } } }
         sealed class F : E<F> { }
         class Outer<T> { public class B : Outer<B> { } }
         class P { static void Main() { object o = new F().Me; } }",
    );
}

// MARK: - a member of the name of a primary constructor parameter

#[test]
fn a_member_of_the_name_of_a_primary_constructor_parameter_is_what_a_method_reads() {
    // In a method or accessor the type's member, declared or inherited, comes before the
    // parameter (C# 12): `static int x` read by a static method is no use of the parameter,
    // which a static member cannot use; the parameter wins in initializers and in the base
    // constructor's arguments.
    clean(
        "class S(int x) { static int x = 5; static int G() => x; }
         class M(string name) { public static string name() => \"m\"; public static string Call() => name(); }
         class B(int v) { protected int v = v; }
         class D(int v) : B(v) { public int Get() => v; public int Init = v; }
         class T1(int a) { int a = a; public void Inc() { a++; a += 2; a = a * 2; } public int Get() => a; }
         class T3(int p) { public int P { get; } = p; public int Q() { int p = 2; return p; } }
         struct SS(int s) { int s = s; public int Next() => ++s; }",
    );
}

// MARK: - constraints that are not conversions

#[test]
fn a_generic_candidate_whose_new_or_unmanaged_constraint_fails_leaves_the_other() {
    clean(
        "struct W<T> { public T x; }
         abstract class Abs { }
         class P {
             static int Pick<T>(T t) where T : new() { return 1; }
             static int Pick(object o) { return 2; }
             static int Un<T>(T t) where T : unmanaged { return 1; }
             static int Un(object o) { return 2; }
             static int E<T>(System.Collections.Generic.List<T> l) where T : new() { return 1; }
             static int E(System.Collections.Generic.IEnumerable<object> l) { return 2; }
             static void Main(Abs abs, string s, W<string> w) {
                 int a = Pick(s) + Pick(1) + Pick(abs) + Pick(new int[0]) + Un(s) + Un(1) + Un(w);
                 int b = E(new System.Collections.Generic.List<string>());
             }
         }",
    );
}

// MARK: - a string joined to a type with a plus of its own

#[test]
fn a_string_joined_to_a_type_with_a_plus_that_does_not_take_it_is_concatenated() {
    clean(
        "struct Tk {
             public static implicit operator string(Tk t) { return \"c\"; }
             public static string operator +(Tk a, string b) { return b; }
         }
         class P { static void Main() { Tk t = default(Tk); string a = \"a\" + t; string b = t + \"a\"; string c = \"a\" + t + \"a\"; string d = \"x\"; d += t; } }",
    );
}

// MARK: - `union` as a name, under the released language version

#[test]
fn union_is_a_name_where_no_language_version_is_given() {
    // C# 15's unions are read only where the version is named: the default is the newest
    // released version, C# 14, which has no `union` keyword.
    clean(
        "class union { }
         class P { static union Make() { union u = new union(); return u; } static void Main() { var x = Make(); } }",
    );
}

// MARK: - a type nearer than a `using static` member of its name

#[test]
fn a_type_is_found_before_a_static_import_further_out() {
    let source = |body: &str| {
        format!(
            "using static N.Prelude;
             using Array = System.Array;
             namespace N;
             static class Prelude {{
                 public static int Seq() => 0;
                 public static int Seq<A>(A a) => 0;
                 public static int Array() => 0;
                 public static int Fail() => 0;
             }}
             interface IEmpty<A> where A : IEmpty<A> {{ static abstract A Empty {{ get; }} }}
             static class Seq {{ public static int Of() => 1; }}
             struct Seq<A> {{ public static int Empty => 2; }}
             class C {{ {body} }}"
        )
    };
    clean(&source(
        "int A() => Seq.Of(); int B() => Seq<int>.Empty; int D() => Seq(3); int E() => Seq();
         Fail F<Fail>() where Fail : IEmpty<Fail> => Fail.Empty; System.Type G() => typeof(Array);",
    ));
    // Each of them has a type, so each is refused as something else.
    assert_eq!(
        errors(&source(
            "string A() => Seq.Of(); string B() => Seq<int>.Empty; string D() => Seq(3);
             string F<Fail>() where Fail : IEmpty<Fail> => Fail.Empty;"
        )),
        ["CS0029", "CS0029", "CS0029", "CS0029"],
    );
}

// MARK: - a type written with type arguments beside an event of its name

#[test]
fn a_name_with_type_arguments_is_no_event_or_field() {
    clean(
        "class Change<V> { public static Change<V> None => null; }
         class Item<V> { public static int Size => 1; }
         class C<V> {
             event System.Action Change;
             int Item;
             Change<V> A() { if (Change != null) Change(); return Change<V>.None; }
             int B() => Item<V>.Size + Item;
         }",
    );
}

// MARK: - a function named `async`

#[test]
fn a_local_function_may_be_named_async() {
    // The core library here has no `Task`, which is not what this is about.
    let found = errors(
        "using System.Threading.Tasks;
         class C {
             async Task M() {
                 async Task async() { await Task.Yield(); }
                 await async();
             }
         }",
    );
    assert!(!found.contains(&"CS1004".to_string()), "{found:?}");
}

// MARK: - a method group named on a type parameter

#[test]
fn a_method_group_named_on_a_type_parameter_infers_through_its_constraint() {
    clean(
        "using System;
         interface K<in F, A> { }
         interface INum<A> { static abstract A Neg(A x); static abstract A Add(A x, A y); }
         interface IMove<S, T> { static abstract K<S, A> Move<A>(K<T, A> x); }
         interface IPure<F> where F : IPure<F> { static abstract K<F, A> Pure<A>(A a); }
         static class E {
             public static K<F, B> Map<F, A, B>(this K<F, A> a, Func<A, B> f) => null;
             public static K<F, B> Bind<F, A, B>(this K<F, A> a, Func<A, K<F, B>> f) => null;
             public static K<F, C> Apply<F, A, B, C>(this (K<F, A>, K<F, B>) a, Func<A, B, C> f) => null;
         }
         class C {
             K<F, A> M1<N, F, A>(K<F, A> a) where N : INum<A> => a.Map(N.Neg);
             K<F, A> M2<N, F, A>(K<F, A> a) where N : INum<A> => (a, a).Apply(N.Add);
             K<F, K<S, B>> M3<F, S, U, B>(K<F, K<U, B>> a) where S : IMove<S, U> => a.Map(S.Move);
             K<F, int> M4<F>(K<F, int> a) where F : IPure<F> => a.Bind(F.Pure);
         }",
    );
}

// MARK: - a generic method of a group that cannot take what it is handed

#[test]
fn a_generic_method_is_no_delegate_its_type_parameters_cannot_be_inferred_from() {
    let source = |ty: &str| {
        format!(
            "using System;
             class Seq<A> {{
                 public S Fold<S>(S s, Func<A, Func<S, S>> f) => s;
                 public S Fold<S>(S s, Func<S, A, S> f) => s;
             }}
             class C {{
                 static A Combine<A>(A x, A y) => x;
                 static A Combine<A>(Seq<A> xs, params int[] rest) => default;
                 static A Combine<A>(Seq<A> xs) => default;
                 {ty} M<A>(Seq<A> xs, A zero) => xs.Fold(zero, Combine);
             }}"
        )
    };
    clean(&source("A"));
    assert_eq!(errors(&source("string")), ["CS0029"]);
}

// MARK: - an extension method with the name of a tuple element

#[test]
fn a_tuple_element_that_cannot_be_called_hides_no_extension_method() {
    clean(
        "using System;
         static class E { public static R Map<A, B, R>(this (A, B) t, Func<A, B, R> f) => f(t.Item1, t.Item2); }
         class C {
             (int Map, string Value) Pair() => (1, null);
             (Func<int, int> Map, int Value) Held() => (null, 1);
             (string, int) M() => Pair().Map((x, y) => (y, x));
             int N() => Held().Map(3);
         }",
    );
}

// MARK: - a conditional taken apart whose first branch has a null

#[test]
fn a_deconstructed_conditional_gives_its_variables_its_own_types() {
    let source = |ty: &str| {
        format!(
            "class C {{
                 (int, string) Pair() => (1, null);
                 {ty} M(bool flag) {{ var (n, s) = flag ? (2, null) : Pair(); return s; }}
                 {ty} N(bool flag) {{ var (n, s) = flag ? Pair() : (2, null); return s; }}
             }}"
        )
    };
    clean(&source("string"));
    assert_eq!(errors(&source("int")), ["CS0029", "CS0029"]);
}

// MARK: - a query over a type that is no sequence

#[test]
fn a_query_over_no_sequence_ranges_over_what_its_methods_hand_on() {
    clean(
        "using System;
         interface K<in F, A> { }
         class Guard<E> { }
         class Unit { }
         static class E {
             public static K<F, B> Select<F, A, B>(this K<F, A> m, Func<A, B> f) => null;
             public static K<F, C> SelectMany<F, A, B, C>(this K<F, A> m, Func<A, K<F, B>> f, Func<A, B, C> p) => null;
             public static K<F, C> SelectMany<E, F, A, C>(this K<F, A> m, Func<A, Guard<E>> f, Func<A, Unit, C> p) => null;
         }
         class C {
             K<F, B> M1<F, A, B>(K<F, A> m, Func<A, K<F, B>> f) => from a in m from b in f(a) select b;
             K<F, (A, B)> M2<F, A, B>(K<F, A> m, Func<A, K<F, B>> f) =>
                 from a in m from b in f(a) let c = (a, b) from _ in m select c;
             K<F, Unit> M3<F, A>(K<F, A> m, Guard<A> g) => from a in m from b in g select b;
         }",
    );
}

// MARK: - an extension method where no instance one suits the lambda

#[test]
fn a_lambda_that_suits_no_instance_method_goes_to_an_extension() {
    clean(
        "using System;
         interface K<in F, A> { }
         class Tag { }
         class IO<A> : K<Tag, A> {
             public IO<B> Bind<B>(Func<A, K<Tag, B>> f) => null;
             public IO<B> Bind<B>(Func<A, IO<B>> f) => null;
         }
         static class E {
             public static K<M, B> Bind<M, A, B>(this IO<A> io, Func<A, K<M, B>> f) => null;
         }
         class C {
             K<M, B> M1<M, A, B>(IO<A> io, Func<A, K<M, B>> f) => io.Bind(x => f(x));
             IO<B> M2<A, B>(IO<A> io, Func<A, IO<B>> f) => io.Bind(x => f(x));
         }",
    );
}

// MARK: - what a lambda returns

/// `default`, and a tuple with one in it, have no type: another `return`
/// says what the lambda gives (§12.6.3.13), wherever it stands.
#[test]
fn a_return_without_a_type_leaves_the_lambdas_to_the_others() {
    let around = |body: &str| {
        format!(
            "delegate T Func<T>();
             static class C {{
                 static T Call<T>(Func<T> f) => f();
                 static void M(bool b) {{ {body} }}
             }}"
        )
    };
    for body in [
        "var t = Call(() => { if (b) return (1, default); var time = 2; return (1, time); }); int n = t.time;",
        "var t = Call(() => { if (b) return default; return \"a\"; }); string s = t;",
        "var t = Call(() => { if (b) return (1, null); return (2, \"a\"); }); string s = t.Item2;",
        "var t = Call(() => { if (b) return (1, (default, 2)); return (3, (\"a\", 4)); }); string s = t.Item2.Item1;",
        "var t = Call(() => { if (b) return b ? default : null; return \"a\"; }); string s = t;",
        "var t = Call(() => { try { return default; } catch { return 5L; } }); long n = t;",
        "Func<object> f = () => { if (b) return default; return \"a\"; };",
    ] {
        clean(&around(body));
    }
    // With nothing else to go by there is nothing to infer.
    assert_eq!(
        errors(&around("Call(() => { return default; });")),
        ["CS0411"]
    );
}

// MARK: - named arguments

/// An argument out of order is kept in a local ahead of the call where it
/// does something; a constant does nothing, and stays the constant that
/// reaches a `uint`.
#[test]
fn a_constant_out_of_order_still_reaches_a_narrower_parameter() {
    clean(
        "class M { public M(uint limit, int other) { } }
         class C {
             const int Own = 20;
             static int I() => 1;
             C(int a, uint b) { }
             C() : this(b: Own * 2, a: I()) { }
             static void F(byte limit, int other) { }
             static void Run() {
                 new M(other: 1, limit: Own * 2);
                 M m = new(other: I(), limit: Own + 1);
                 F(other: I(), limit: Own * 2);
             }
         }",
    );
    assert_eq!(
        errors(
            "class M { public M(uint limit, int other) { } }
             class C { static void Run(int v) { new M(other: 1, limit: v); } }"
        ),
        ["CS1503"]
    );
}

// MARK: - classes that derive from each other

/// Such classes are an error, but one to come back from: each override is
/// held to what the other one is, round and round.
#[test]
fn an_override_in_a_circle_of_classes_ends() {
    errors(
        "using System;
         class X : Y { public override void M<T>() { Func<object> f = C.Make<T>; } }
         class Y : X { public override void M<T>() { Func<object> f = C.Make<T>; } }
         class C { public static N Make<N>() => default(N); }",
    );
    errors(
        "class X : Y { public override void M<T>(T a) { M<T>(a); a.ToString(); T b = null; } }
         class Y : X { public override void M<T>(T a) { M(a); } }",
    );
}

// MARK: - collections in collections

/// Each element is bound to see what type it has and again to be made, and
/// what is inside it is not asked anew for each level around it.
#[test]
fn calls_with_collections_inside_each_other_are_bound_in_time() {
    let around = |open: &str, close: &str| {
        format!(
            "using System; using System.Collections.Generic;
             class C {{
                 static string S() => null;
                 static string X(List<int> a) => null; static string X(List<string> a) => null;
                 static string T((int, List<int>) a) => null; static string T((int, List<string>) a) => null;
                 static string F(Func<List<int>> f) => null; static string F(Func<List<string>> f) => null;
                 static void M() {{ var s = {}S(){}; }}
             }}",
            open.repeat(24),
            close.repeat(24)
        )
    };
    for (open, close) in [
        ("X([", "])"),
        ("X([null, S() + ", "])"),
        ("T((1, [", "]))"),
        ("F(() => [", "])"),
    ] {
        clean(&around(open, close));
    }
}

// MARK: - constraints that are inherited

const NULLABLE_METHODS: &str = "#nullable enable
interface I { void M<T>(T t) where T : struct; T? N<T>(T? t) where T : struct; T? O<T>(T? t) where T : class; T? Q<T>(T? t);
              void Over<T>(T? t) where T : struct; void Over<T>(T? t) where T : class; }
abstract class A { public abstract T? N<T>(T? t) where T : struct; public abstract T? O<T>(T? t) where T : class; public abstract T? Q<T>(T? t);
                   public virtual void Over<T>(T? t) where T : struct { } public virtual void Over<T>(T? t) where T : class { } }
";

/// `T?` in the signature of an override is a `Nullable<T>` unless it says
/// `class` or `default`, and in the body what the inherited constraint makes
/// it.
#[test]
fn a_nullable_type_parameter_goes_by_the_inherited_constraint() {
    clean(&format!(
        "{NULLABLE_METHODS}
         class X : I {{
             void I.M<T>(T t) {{ T? n = null; if (n.HasValue) n = t; }}
             T? I.N<T>(T? t) => t.HasValue ? t.Value : null;
             T? I.O<T>(T? t) where T : class => t;
             T? I.Q<T>(T? t) where T : default => t;
             void I.Over<T>(T? t) {{ var v = t.Value; }}
             void I.Over<T>(T? t) where T : class {{ t = null; }}
         }}
         class B : A {{
             public override T? N<T>(T? t) {{ T? k = null; return k ?? t; }}
             public override T? O<T>(T? t) where T : class => t;
             public override T? Q<T>(T? t) where T : default => t;
             public override void Over<T>(T? t) {{ var v = t.Value; }}
             public override void Over<T>(T? t) where T : class {{ t = null; }}
         }}
         class C : B {{ public override T? N<T>(T? t) {{ T? k = null; return k ?? t; }} }}"
    ));
}

/// Without `class` or `default` it is a method nobody has to override.
#[test]
fn a_nullable_type_parameter_without_its_constraint_overrides_nothing() {
    assert_eq!(
        errors(&format!(
            "{NULLABLE_METHODS}
             class B : A {{ public override T? N<T>(T? t) => t; public override T? O<T>(T? t) => t; public override T? Q<T>(T? t) => t; }}"
        )),
        [
            "CS0115", "CS0115", "CS0453", "CS0453", "CS0453", "CS0453", "CS0534", "CS0534"
        ]
    );
    assert_eq!(
        errors(
            "interface I { T? O<T>(T? t) where T : class; }
             class X : I { T? I.O<T>(T? t) { return t; } }"
        ),
        ["CS0453", "CS0453", "CS0539", "CS0535"]
    );
}

/// An interface of the same name that takes no type arguments is another one,
/// which the generic one implements.
#[test]
fn an_explicit_implementation_is_of_the_interface_it_names() {
    let types = "interface I { void M(object o); }
                 interface I<T> : I { void M(T t); void I.M(object o) { } }";
    clean(&format!(
        "{types} class C<T> : I<T> {{ void I<T>.M(T t) {{ }} }}"
    ));
    clean(&format!(
        "{types} class C : I<int>, I<string> {{ void I<int>.M(int t) {{ }} void I<string>.M(string t) {{ }} }}"
    ));
    assert_eq!(
        errors(&format!(
            "{types} class C : I<int> {{ void I<int>.M(string t) {{ }} }}"
        )),
        ["CS0539", "CS0535"]
    );
}

// MARK: - what a collection holds

#[test]
fn a_spread_of_something_else_is_an_error() {
    let of = |statement: &str| {
        errors(&format!(
            "using System; using System.Collections.Generic;
             class P {{ static void X(List<int> a) {{ }} static string S() => null; static void M(string[] s, long[] l, int[] i, object[] o) {{ {statement} }} }}"
        ))
    };
    for wrong in [
        "List<int> a = [.. s];",
        "int[] a = [1, .. s, 2];",
        "int[] a = [.. l];",
        "List<string> a = [.. o];",
        "X([.. s]);",
        "List<List<int>> a = [[1], [S()]];",
        "List<List<int>> a = [[1], [.. s]];",
        "List<int> a = [.. i, S()];",
    ] {
        assert_eq!(
            of(wrong).first().map(String::as_str),
            Some("CS0029"),
            "{wrong}"
        );
    }
    for right in [
        "List<long> a = [.. i];",
        "List<object> a = [.. i, .. \"ab\", null];",
        "List<int?> a = [.. i, null];",
        "List<IEnumerable<object>> a = [.. new[] { s }];",
    ] {
        assert!(of(right).is_empty(), "{right}: {:?}", of(right));
    }
}

/// A conditional of tuples without a type takes the one it is given, and
/// says what is wrong where it is.
#[test]
fn branches_that_are_typeless_tuples_are_checked_against_the_target() {
    let of = |statement: &str| {
        errors(&format!(
            "class P {{ static void F((string, int[]) p) {{ }} static void M(bool q, object o) {{ {statement} }} }}"
        ))
    };
    for right in [
        "F(q ? (\"a\", [1]) : (\"b\", [2]));",
        "F(q switch { true => (\"a\", [1]), _ => (\"b\", null) });",
        "F(o switch { int n => (\"a\", [n]), _ => (\"b\", []) });",
        "(string, int[]) t = o switch { int n => (\"a\", [n]), _ => default };",
    ] {
        assert!(of(right).is_empty(), "{right}: {:?}", of(right));
    }
    assert_eq!(of("var x = q ? (\"a\", [1]) : (\"b\", [2]);"), ["CS0173"]);
    assert_eq!(
        of("var x = q switch { true => (\"a\", [1]), _ => (\"b\", [2]) };"),
        ["CS8506"]
    );
    assert_eq!(
        of("(string, int[]) t = q ? (\"a\", [1]) : (\"b\", [\"x\"]);"),
        ["CS0029"]
    );
    assert_eq!(
        of("(string, int[]) t = o switch { int n => (n, [n]), _ => default };"),
        ["CS0029"]
    );
    assert_eq!(of("F(q ? (\"a\", [1]) : (\"b\", [\"x\"]));"), ["CS1503"]);
}

// MARK: - parentheses that are no tuple

#[test]
fn a_cast_in_a_using_declares_nothing() {
    clean(
        "class P { static void M<T>(T result, System.IDisposable d) {
             if (result is System.IDisposable) { using ((System.IDisposable) result) { result.ToString(); } }
             using ((d)) { } using (d) { } using (var x = d) { } using (System.IDisposable y = d) { }
         } }",
    );
}

/// `I4 : I1, I3` has the `I2` of the `I3 : I1` that declares it anew.
#[test]
fn a_nested_type_of_the_nearer_interface_is_meant() {
    clean(
        "interface I1 { interface I2 { } } interface I3 : I1 { new interface I2 { void Test(I2 x); } }
         interface I4 : I1, I3 { class C : I2 { void I2.Test(I2 x) { } } }
         interface I5 : I3, I1 { class C : I2 { void I2.Test(I2 x) { } } }",
    );
}
