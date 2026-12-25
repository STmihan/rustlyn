# Rustlyn documentation

| Document | Contents |
|---|---|
| [analyzer.md](analyzer.md) | `rustlyn-analyzer`: blast radius, value graph, failability, Unity, NuGet; the CLI tools and extension traits |
| [status.md](status.md) | What works: validation on Roslyn's sources, the self-build, and what each component supports |
| [architecture.md](architecture.md) | The crates, the pipeline, and the design decisions taken from Roslyn |
| [performance.md](performance.md) | Batch compile benchmark against `csc`, where the time goes, memory |
| [editor.md](editor.md) | `rustlyn-ide` and `rustlyn-ffi`: layered editor services, project loading (including Unity), the `rln_*` API |
| [lsp.md](lsp.md) | `rustlyn-lsp` and `tools/genhost`: LSP 3.17/3.18 language server, multi-lane scheduler, virtual documents, Roslyn source generator sidecar |
| [differences-from-roslyn.md](differences-from-roslyn.md) | Known, deliberate differences from Roslyn and the C# spec |
| [roadmap.md](roadmap.md) | What's next, and the list of milestones so far |
| [development.md](development.md) | Building, testing, environment variables, examples, and the `tools/` harnesses |

Harness and sidecar documentation lives next to each tool:
[bench](../tools/bench/README.md), [cav](../tools/cav/README.md),
[diag](../tools/diag/README.md), [genhost](../tools/genhost/README.md),
[oss](../tools/oss/README.md), [unity](../tools/unity/README.md).
