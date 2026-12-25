# Development

## Building and testing

```sh
cargo build --release
cargo test --all-features --no-fail-fast
crates/rustlyn-ffi/tests/run.sh   # the C header against the real library
dotnet build tools/genhost -c Release
cargo clippy --all-targets --all-features
cargo fmt --all
```

The Rust version is pinned in [`rust-toolchain.toml`](../rust-toolchain.toml): every
stable release brings new clippy lints, and CI builds with `-D warnings`. Bump it in a
separate commit, together with whatever the new clippy finds.

For iterating on the compiler there is a `fast` profile (see the workspace
[`Cargo.toml`](../Cargo.toml)): optimized enough to run the benchmarks, built several
times faster than `release`. `cargo build --profile fast -p rustlyn-emit --example build`
puts the compiler at `target/fast/examples/build`. For faster local `cargo test` runs,
setting `CARGO_PROFILE_TEST_OPT_LEVEL=1` (as CI does) cuts runtime-bound suites such as
`against_references`, `rustlyn-ide`, and `rustlyn-analyzer` by 3–5× while keeping
`debug_assert!` and overflow checks enabled.

## Tests that need .NET

The `rustlyn-emit` tests run what they build. If `dotnet` is not found they still build
the assembly and note that they could not run it; point at a host explicitly with
`RUSTLYN_DOTNET=/path/to/dotnet cargo test`. `RUSTLYN_REQUIRE_DOTNET=1` makes a missing
host an error rather than a note; CI runs the tests that way, with .NET 8 (requested by
the programs in `programs.rs`) and .NET 10.

`RUSTLYN_ROUNDTRIP=1` also runs every program in `against_references.rs` through the
decompiler: the C# read back is compiled again and must print the same thing. Programs
that cannot do this yet are listed in
[`crates/rustlyn-emit/tests/roundtrip_known.txt`](../crates/rustlyn-emit/tests/roundtrip_known.txt);
with `RUSTLYN_ROUNDTRIP=all` they are tried too, and fixed ones report
`ROUNDTRIP-FIXED` so they can be removed from the list.

`RUSTLYN_FRAMEWORK` names a shared framework directory for the tests (and the
decompiler) that read real assemblies. On Windows, framework discovery also checks
`%ProgramFiles%\dotnet` when `DOTNET_ROOT` is unset.

The `rustlyn-lsp` end-to-end generator tests (`crates/rustlyn-lsp/tests/genhost_e2e.rs`)
also require a .NET 8+ SDK: they automatically build `tools/genhost` and a sample Roslyn
incremental generator via `dotnet build`.

## CI workflows

* [`.github/workflows/ci.yml`](../.github/workflows/ci.yml): runs `check` (`cargo fmt`,
  `cargo clippy --all-targets --all-features` with `-D warnings`, and
  `cargo test --all-features --no-fail-fast`), `ffi` (`crates/rustlyn-ffi/tests/run.sh`),
  and `roundtrip` (`RUSTLYN_ROUNDTRIP=1` over `against_references`) in parallel, with
  `Swatinem/rust-cache` workspace caching, NuGet caching for `tools/genhost` /
  `rustlyn-lsp`, and `CARGO_PROFILE_TEST_OPT_LEVEL=1`.
* [`.github/workflows/corpus.yml`](../.github/workflows/corpus.yml): compiles and
  verifies the pinned external corpus
  [`STmihan/csharp-compiler-corpus`](https://github.com/STmihan/csharp-compiler-corpus)
  (25 open-source C# projects, Roslyn among them, plus `Constructions` and
  `UnityConstructions`) against `csc` in parallel with `ci.yml`, for PRs, pushes to
  `master` and on manual dispatch. One job builds Rustlyn; the others take that build,
  one for each of .NET 8, 9, 10 and 11 and each of the corpus's profiles `modern`
  (`preview`, not optimized) and `unity` (C# 9, optimized), and one for `release`
  (`preview`, optimized) on .NET 10. Roslyn has jobs of its own on .NET 10 and 11; the
  corpus does not compile it on 8 and 9, nor as `unity`. Everything has to pass: there
  is no list of known failures.
* [`.github/workflows/fuzz.yml`](../.github/workflows/fuzz.yml): nightly editor-layer
  fuzzing.

## Fuzzing

The editor layer's fuzzer ([`crates/rustlyn-ide/examples/fuzz.rs`](../crates/rustlyn-ide/examples/fuzz.rs))
runs nightly ([`.github/workflows/fuzz.yml`](../.github/workflows/fuzz.yml)):

```sh
cargo run --release -p rustlyn-ide --example fuzz -- \
    --corpus <dir> [--corpus <dir>…] --out <dir> [--jobs 4] [--minutes 30] [--semantic]
cargo run --release -p rustlyn-ide --example fuzz -- --replay <out>/findings/<id>
```

## Useful environment variables

| Variable | Effect |
|---|---|
| `RUSTLYN_TIMINGS=1` | print time per compilation phase |
| `RUSTLYN_THREADS=1` | run on one core (output bytes are the same) |
| `RUSTLYN_DOTNET` | the `dotnet` host tests run programs with |
| `RUSTLYN_REQUIRE_DOTNET=1` | fail instead of skipping when no host is found |
| `RUSTLYN_ROUNDTRIP=1` / `all` | round-trip emitted programs through the decompiler |
| `RUSTLYN_FRAMEWORK` | shared framework directory for the decompiler and reference tests |
| `RUSTLYN_GENHOST` | path to the `rustlyn-genhost` executable or DLL for `rustlyn-lsp` |
| `RUSTLYN_ILASM` | path to `ilasm` for IL-reference tests |
| `RUSTLYN_DECOMPILE_DEBUG=1` | print intermediate IR stages during decompilation |
| `RUSTLYN_DECOMPILE_TRACE=1` | trace decompiled methods and nesting depth |
| `RUSTLYN_BLAST_DEBUG=1` | print panic backtraces in `rustlyn-blast` |
| `RUSTLYN_REACH_DEBUG=1` | print panic backtraces in `rustlyn-reach` |
| `RUSTLYN_FAIL_CACHE` | override cache directory for `rustlyn-fail` |

## Harnesses and sidecars in `tools/`

Most harnesses measure the compiler against something it did not write (expecting inputs
such as a Roslyn checkout, .NET SDKs, or library sources under a configurable root);
`tools/genhost` is the runtime sidecar used by `rustlyn-lsp`. See each README.

| Directory | What it does |
|---|---|
| [`tools/bench`](../tools/bench/README.md) | batch compile time, CPU and memory against `csc`, on Roslyn's own sources ([results](performance.md)) |
| [`tools/cav`](../tools/cav/README.md) | Roslyn's `CompileAndVerify` tests as programs with expected output, built by Rustlyn and run on .NET |
| [`tools/diag`](../tools/diag/README.md) | Roslyn's `VerifyDiagnostics` tests: does Rustlyn reject wrong programs with the right errors |
| [`tools/genhost`](../tools/genhost/README.md) | out-of-process .NET 8 Roslyn source generator host driven by `rustlyn-lsp` over NDJSON |
| [`tools/oss`](../tools/oss/README.md) | open-source libraries compiled from source, then used from small programs |
| [`tools/selfhost`](../tools/selfhost) | the driver that makes the Roslyn built by Rustlyn compile Roslyn again |
| [`tools/unity`](../tools/unity/README.md) | hot reload into a running Unity editor, and its fuzzing |

## Examples and binaries

Most compiler entry points are examples; `rustlyn-lsp`, `rustlyn-decompile`, and
`rustlyn-analyzer` ship binaries. The main ones:

| Crate | Binaries & examples |
|---|---|
| `rustlyn-syntax` | `dump` (parse tree), `fidelity` (round-trip a corpus), `diverge`, `shapes` |
| `rustlyn-semantics` | `symbols`, `typecheck`, `typeof`, `bound`, `bind` (corpus sweep), `untyped`, `diagnose`, `load`, `resx`, `constraints`, `redeclare` |
| `rustlyn-interpret` | `run` |
| `rustlyn-emit` | `build` (the compiler driver), `assemble` (one assembly from a corpus), `coverage`, `incremental`, `serve`, `mutate` |
| `rustlyn-metadata` | `dump`, `disasm`, `inspect`, `sweep`, `verify` |
| `rustlyn-ide` | `semantic`, `save`, `fuzz`, `hot`, `stubs`, `errors`, `failability`, `morpeh`, `threads` |
| `rustlyn-decompile` | `decompile` binary (`cargo run -p rustlyn-decompile -- <assembly.dll>`) |
| `rustlyn-lsp` | `rustlyn-lsp` binary (`cargo run --release -p rustlyn-lsp -- --stdio`) |
| `rustlyn-analyzer` | `rustlyn-blast`, `rustlyn-reach`, `rustlyn-graph`, `rustlyn-fail` binaries |

Each example's source starts with a comment explaining its arguments.
