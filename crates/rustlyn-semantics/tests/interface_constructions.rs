//! An interface that is several constructions of one generic interface has a
//! member of the overload set for each of them (§12.5), and a collection
//! that is both a plain and a generic sequence is walked as the generic one
//! (§13.9.5.2). Every case here was put to Roslyn.

use rustlyn_semantics::Compilation;
use rustlyn_syntax::parse;
use rustlyn_text::SourceText;

/// Every error for a file, as `CS0000 'underlined': message`, in the order of
/// where they are.
fn errors(source: &str) -> Vec<String> {
    let compilation = Compilation::create(vec![parse(SourceText::new("Program.cs", source))]);
    let mut found: Vec<_> = compilation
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
        .collect();
    found.sort_by_key(|diagnostic| (diagnostic.span().start(), diagnostic.code()));
    found
        .iter()
        .map(|diagnostic| {
            let span = diagnostic.span();
            format!(
                "{} '{}': {}",
                diagnostic.code(),
                &source[span.start() as usize..span.end() as usize],
                diagnostic.message()
            )
        })
        .collect()
}

/// The errors of a body beside an `INum` that is an `IOne` of two types.
fn in_body(parameters: &str, body: &str) -> Vec<String> {
    errors(&format!(
        "using System;
         class A {{ }} class B {{ }}
         interface IA {{ }} interface IB {{ }} class AB : IA, IB {{ }}
         interface IOne<T> {{
             void M(T value);
             T Sum(T[] items);
             T Map(Func<T, T> map, T value);
             void Two(T first, T second);
             void Gen<U>(T value, U other);
             void All(params T[] items);
             void N(int always);
         }}
         interface INum : IOne<double>, IOne<float>, IOne<A> {{ void Own(); }}
         interface IDeep : INum, IOne<B> {{ }}
         interface IRef : IOne<IA>, IOne<IB> {{ }}
         class Program {{ static void F({parameters}) {{ {body} }} }}"
    ))
}

fn clean(parameters: &str, body: &str) {
    assert_eq!(in_body(parameters, body), Vec::<String>::new(), "{body}");
}

// MARK: - calls through one of several constructions

#[test]
fn an_overload_is_found_in_every_construction_of_the_interface() {
    clean(
        "INum num, double[] doubles, float[] floats, A[] others",
        "double a = num.Sum(doubles); float b = num.Sum(floats); A c = num.Sum(others);
         num.M(1.5); num.M(1.5f); num.M(new A()); num.Own();",
    );
}

#[test]
fn a_construction_further_up_is_found_beside_a_nearer_one() {
    clean(
        "IDeep num, float[] floats, B[] others",
        "float a = num.Sum(floats); B b = num.Sum(others); num.M(new B()); num.M(new A());",
    );
}

#[test]
fn named_generic_and_params_calls_reach_every_construction() {
    clean(
        "INum num, A a",
        "num.Two(second: a, first: a); num.Two(first: 1f, second: 2f);
         num.Gen(a, 1); num.Gen<string>(1f, null); num.All(a, a, a); num.All(1f, 2f);",
    );
}

#[test]
fn a_lambda_is_bound_against_the_construction_the_call_reaches() {
    clean(
        "INum num, A a",
        "float b = num.Map(x => x + 1f, 2f); A c = num.Map(x => a, a);",
    );
}

#[test]
fn a_conditional_call_and_a_method_group_reach_every_construction() {
    clean(
        "INum num, A a",
        "num?.M(a); Action<A> take = num.M; Func<float[], float> sum = num.Sum;",
    );
}

#[test]
fn a_type_parameter_with_two_constructions_reaches_both() {
    assert_eq!(
        errors(
            "interface IOne<T> { void M(T value); }
             class Program {
                 static void F<T>(T one) where T : IOne<int>, IOne<string> {
                     one.M(1); one.M(\"s\");
                 }
             }"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn an_argument_no_construction_takes_is_still_an_error() {
    assert_eq!(
        in_body("INum num, object o", "num.M(o);"),
        ["CS1503 'o': Argument 1: cannot convert from 'object' to 'double'"]
    );
    assert_eq!(
        in_body("INum num, string[] s", "num.Sum(s);"),
        ["CS1503 's': Argument 1: cannot convert from 'string[]' to 'double[]'"]
    );
    // Each argument fits some construction, and no construction fits both.
    assert_eq!(in_body("INum num, A a", "num.Two(a, 1.5);").len(), 1);
    assert_eq!(
        in_body("INum num", "num.M(1.5, 2.5);"),
        ["CS1501 'M': No overload for method 'M' takes 2 arguments"]
    );
    assert_eq!(
        errors(
            "interface IOne<T> { void M(T value); }
             class Program {
                 static void F<T>(T one) where T : IOne<int>, IOne<string> { one.M(1.5m); }
             }"
        ),
        ["CS1503 '1.5m': Argument 1: cannot convert from 'decimal' to 'int'"]
    );
}

#[test]
fn a_call_two_constructions_take_equally_well_is_ambiguous() {
    assert_eq!(
        in_body(
            "IRef both, AB ab, IA a, IB b",
            "both.M(a); both.M(b); both.M(ab);"
        ),
        [
            "CS0121 'M': The call is ambiguous between the following methods or \
          properties: 'IOne<IA>.M(IA)' and 'IOne<IB>.M(IB)'"
        ]
    );
    assert_eq!(
        in_body("IRef both", "both.N(1);"),
        [
            "CS0121 'N': The call is ambiguous between the following methods or \
          properties: 'IOne<IA>.N(int)' and 'IOne<IB>.N(int)'"
        ]
    );
}

// MARK: - `foreach` over a plain and a generic sequence at once

/// The errors of a loop over a `Both<double>`, whose plain interface is
/// listed first and whose `GetEnumerator`s are both explicit.
fn in_loop(body: &str) -> Vec<String> {
    errors(&format!(
        "using System.Collections; using System.Collections.Generic;
         interface IPlain : IEnumerable {{ }}
         interface IGeneric<T> : IEnumerable<T> {{ }}
         abstract class Both<T> : IPlain, IGeneric<T> {{
             IEnumerator<T> IEnumerable<T>.GetEnumerator() => null;
             IEnumerator IEnumerable.GetEnumerator() => null;
         }}
         class Program {{
             static void F(Both<double> both, IPlain plain) {{ double total = 1; {body} }}
         }}"
    ))
}

#[test]
fn a_loop_prefers_the_generic_sequence_listed_after_a_plain_one() {
    assert_eq!(
        in_loop("foreach (var item in both) total *= item;"),
        Vec::<String>::new()
    );
}

#[test]
fn a_loop_over_a_plain_sequence_still_gives_objects() {
    assert_eq!(
        in_loop("foreach (var item in plain) total *= item;"),
        [
            "CS0019 'total *= item': Operator '*=' cannot be applied to operands \
          of type 'double' and 'object'"
        ]
    );
}
