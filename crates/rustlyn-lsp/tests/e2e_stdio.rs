//! End-to-end stdio JSON-RPC integration tests spawning the real `rustlyn-lsp`
//! binary and exercising Phases 1, 2, and 3 over LSP Content-Length frames.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use rustlyn_lsp::uri::path_to_file_uri_string;
use serde_json::{Value, json};

struct TempWorkspace {
    root: PathBuf,
    cache: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "rustlyn-lsp-e2e-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("workspace");
        let cache = base.join("cache");
        std::fs::create_dir_all(&root).expect("create workspace");
        std::fs::create_dir_all(&cache).expect("create cache");
        Self { root, cache }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        if let Some(parent) = self.root.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

struct LspClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl LspClient {
    fn spawn(cache_dir: &Path) -> Self {
        let bin = env!("CARGO_BIN_EXE_rustlyn-lsp");
        let mut child = Command::new(bin)
            .args([
                "--stdio",
                "--cache-dir",
                &cache_dir.to_string_lossy(),
                "--log-level",
                "debug",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn rustlyn-lsp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send(&mut self, msg: &Value) {
        let body = serde_json::to_string(msg).expect("serialize JSON-RPC");
        write!(self.stdin, "Content-Length: {}\r\n\r\n{}", body.len(), body)
            .expect("write LSP frame");
        self.stdin.flush().expect("flush stdin");
    }

    fn read_message(&mut self) -> Value {
        let mut content_length: Option<usize> = None;
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("read LSP header");
            assert!(n > 0, "rustlyn-lsp closed stdout unexpectedly");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(val) = trimmed.strip_prefix("Content-Length:") {
                content_length = Some(val.trim().parse().expect("valid Content-Length"));
            }
        }
        let len = content_length.expect("Content-Length header");
        let mut buf = vec![0u8; len];
        self.stdout.read_exact(&mut buf).expect("read LSP body");
        serde_json::from_slice(&buf).expect("valid JSON body")
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        loop {
            let msg = self.read_message();
            // Answer any server->client requests (progress/create, refresh, registerCapability).
            if msg.get("method").is_some() && msg.get("id").is_some() {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": Value::Null,
                }));
                continue;
            }
            if msg.get("id").and_then(Value::as_i64) == Some(id) {
                return msg;
            }
        }
    }

    fn request_with_progress(
        &mut self,
        method: &str,
        params: Value,
        token: &str,
    ) -> (Value, Vec<Value>) {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        let mut partial_values = Vec::new();
        loop {
            let msg = self.read_message();
            if msg.get("method").is_some() && msg.get("id").is_some() {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": Value::Null,
                }));
                continue;
            }
            if msg.get("method").and_then(Value::as_str) == Some("$/progress")
                && msg.pointer("/params/token").and_then(Value::as_str) == Some(token)
                && let Some(val) = msg.pointer("/params/value")
            {
                partial_values.push(val.clone());
                continue;
            }
            if msg.get("id").and_then(Value::as_i64) == Some(id) {
                return (msg, partial_values);
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    fn wait_until_quiescent(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let msg = self.read_message();
            if msg.get("method").is_some() && msg.get("id").is_some() {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": Value::Null,
                }));
                continue;
            }
            if msg.get("method").and_then(Value::as_str) == Some("experimental/serverStatus")
                && msg.pointer("/params/quiescent").and_then(Value::as_bool) == Some(true)
            {
                return;
            }
        }
        panic!("timed out waiting for experimental/serverStatus quiescent=true");
    }

    fn shutdown(mut self) {
        let resp = self.request("shutdown", Value::Null);
        assert!(resp.get("error").is_none(), "shutdown error: {resp}");
        self.notify("exit", Value::Null);
        let status = self.child.wait().expect("wait for rustlyn-lsp exit");
        assert!(status.success(), "rustlyn-lsp exited with {status}");
    }
}

#[test]
fn full_stdio_lifecycle_all_phases() {
    let ws = TempWorkspace::new("all-phases");
    let player_src = "\
namespace Game
{
    public interface IActor { void Act(); }
    public class Player : IActor
    {
        public int Health;
        /// <summary>Restores health points.</summary>
        public void Heal(int amount) { Health += amount; }
        public void Act() { Heal(10); }
    }
}
";
    let tools_src = "\
namespace Lib.Tools
{
    public class Hammer { }
}
";
    let game_src = "\
using Game;
namespace App
{
    public class Runner
    {
        public void Run(Player p)
        {
            p.Heal(5);
            var h = p.Health;
            int unused = 1;
        }
    }
}
";
    let player_path = ws.write("Player.cs", player_src);
    let _tools_path = ws.write("Tools.cs", tools_src);
    let game_path = ws.write("Runner.cs", game_src);

    let root_uri = path_to_file_uri_string(&ws.root);
    let player_uri = path_to_file_uri_string(&player_path);
    let game_uri = path_to_file_uri_string(&game_path);

    let mut client = LspClient::spawn(&ws.cache);

    // 1. Initialize handshake with full LSP 3.17/3.18 capabilities.
    let init = client.request(
        "initialize",
        json!({
            "processId": null,
            "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
            "capabilities": {
                "window": { "workDoneProgress": true },
                "workspace": {
                    "workspaceEdit": {
                        "documentChanges": true,
                        "resourceOperations": ["create", "rename", "delete"]
                    },
                    "diagnostics": { "refreshSupport": true },
                    "semanticTokens": { "refreshSupport": true },
                    "inlayHint": { "refreshSupport": true },
                    "textDocumentContent": { "dynamicRegistration": true }
                },
                "textDocument": {
                    "diagnostic": {},
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "completion": { "completionItem": { "snippetSupport": true } },
                    "semanticTokens": { "requests": { "range": true, "full": { "delta": true } } }
                },
                "experimental": {
                    "serverStatusNotification": true
                }
            }
        }),
    );
    let caps = &init["result"]["capabilities"];
    assert_eq!(caps["positionEncoding"], "utf-16");
    assert!(caps.get("codeLensProvider").is_none());
    assert_eq!(
        caps.pointer("/semanticTokensProvider/range"),
        Some(&json!(true))
    );
    assert!(
        caps.pointer("/semanticTokensProvider/full").is_none(),
        "must advertise range-only semanticTokens when client supports requests.range: {caps}"
    );
    assert_eq!(
        caps.pointer("/workspace/textDocumentContent/schemes"),
        Some(&json!(["rustlyn-decompiled", "rustlyn-generated"]))
    );
    let cmds = caps
        .pointer("/executeCommandProvider/commands")
        .and_then(Value::as_array)
        .expect("commands");
    assert!(cmds.iter().any(|c| c == "openidea.workspace.coveredRoots"));
    assert!(cmds.iter().any(|c| c == "openidea.workspace.coveredFiles"));

    client.notify("initialized", json!({}));
    client.wait_until_quiescent(Duration::from_secs(30));

    // 2. Workspace scope commands (`coveredRoots` & `coveredFiles`).
    let covered_roots = client.request(
        "workspace/executeCommand",
        json!({ "command": "openidea.workspace.coveredRoots", "arguments": [] }),
    );
    assert_eq!(covered_roots["result"], json!([root_uri]));

    let covered_files = client.request(
        "workspace/executeCommand",
        json!({ "command": "openidea.workspace.coveredFiles", "arguments": [[game_uri]] }),
    );
    assert_eq!(covered_files["result"], json!([game_uri]));

    // 3. didOpen + Phase 1 navigation & diagnostics.
    client.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": game_uri,
                "languageId": "csharp",
                "version": 1,
                "text": game_src,
            }
        }),
    );
    client.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": player_uri,
                "languageId": "csharp",
                "version": 1,
                "text": player_src,
            }
        }),
    );

    // Go to Definition on `Heal` in `p.Heal(5);` (line 7, col 14).
    let def = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": game_uri },
            "position": { "line": 7, "character": 14 }
        }),
    );
    assert_eq!(def["result"]["uri"], player_uri, "definition: {def}");
    assert_eq!(def["result"]["range"]["start"]["line"], 7);

    // Type Definition on `p` in `p.Heal(5);` (line 7, col 12).
    let type_def = client.request(
        "textDocument/typeDefinition",
        json!({
            "textDocument": { "uri": game_uri },
            "position": { "line": 7, "character": 12 }
        }),
    );
    assert_eq!(type_def["result"]["uri"], player_uri, "typeDef: {type_def}");
    assert_eq!(type_def["result"]["range"]["start"]["line"], 3);

    // Implementation on `IActor` (line 2, col 22 in Player.cs).
    let impls = client.request(
        "textDocument/implementation",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 2, "character": 22 }
        }),
    );
    assert_eq!(impls["result"]["uri"], player_uri, "impls: {impls}");
    assert_eq!(impls["result"]["range"]["start"]["line"], 3);

    // References on `Health` in Player.cs (line 5, col 19).
    let refs = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 5, "character": 19 },
            "context": { "includeDeclaration": true }
        }),
    );
    let ref_items = refs["result"].as_array().expect("references array");
    assert!(ref_items.len() >= 3, "expected >=3 refs, got {refs}");

    // Streaming references with LSP 3.17 `partialResultToken` (`HeavyHigh` lane).
    let (stream_resp, progress_chunks) = client.request_with_progress(
        "textDocument/references",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 5, "character": 19 },
            "context": { "includeDeclaration": true },
            "partialResultToken": "refs-stream-1"
        }),
        "refs-stream-1",
    );
    assert!(
        !progress_chunks.is_empty(),
        "expected $/progress chunks for partialResultToken"
    );
    let mut combined: Vec<Value> = progress_chunks
        .into_iter()
        .flat_map(|chunk| chunk.as_array().cloned().unwrap_or_default())
        .collect();
    combined.extend(
        stream_resp["result"]
            .as_array()
            .expect("final references array")
            .iter()
            .cloned(),
    );
    assert_eq!(
        combined.len(),
        ref_items.len(),
        "streamed partial chunks + final response must match total references without duplicates"
    );

    // Document highlight on `Health` in Player.cs.
    let hl = client.request(
        "textDocument/documentHighlight",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 5, "character": 19 }
        }),
    );
    assert!(
        hl["result"].as_array().is_some_and(|a| a.len() >= 2),
        "highlights: {hl}"
    );

    // Document symbols & workspace/symbol.
    let doc_syms = client.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": player_uri } }),
    );
    assert!(
        doc_syms["result"].as_array().is_some_and(|a| !a.is_empty()),
        "doc symbols: {doc_syms}"
    );
    let ws_syms = client.request("workspace/symbol", json!({ "query": "Player" }));
    assert!(
        ws_syms["result"]
            .as_array()
            .is_some_and(|a| a.iter().any(|s| s["name"] == "Player")),
        "workspace/symbol: {ws_syms}"
    );

    // Hover on `Heal` in Runner.cs.
    let hover = client.request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": game_uri },
            "position": { "line": 7, "character": 14 }
        }),
    );
    let hover_text = hover
        .pointer("/result/contents/value")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(hover_text.contains("Heal"), "hover: {hover}");
    assert!(hover_text.contains("Restores health"), "hover: {hover}");

    // Pull diagnostics + unchanged round-trip.
    let diag1 = client.request(
        "textDocument/diagnostic",
        json!({ "textDocument": { "uri": game_uri } }),
    );
    assert_eq!(diag1["result"]["kind"], "full", "diag1: {diag1}");
    let result_id = diag1["result"]["resultId"]
        .as_str()
        .expect("resultId")
        .to_owned();
    let diag2 = client.request(
        "textDocument/diagnostic",
        json!({
            "textDocument": { "uri": game_uri },
            "previousResultId": result_id
        }),
    );
    assert_eq!(diag2["result"]["kind"], "unchanged", "diag2: {diag2}");

    // 4. Phase 2: semantic tokens (both range and full), inlay hints, prepareRename/rename.
    let range_tokens = client.request(
        "textDocument/semanticTokens/range",
        json!({
            "textDocument": { "uri": game_uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 12, "character": 0 }
            }
        }),
    );
    assert!(
        range_tokens
            .pointer("/result/data")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()),
        "semantic tokens range: {range_tokens}"
    );

    let tokens = client.request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": game_uri } }),
    );
    assert!(
        tokens
            .pointer("/result/data")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()),
        "semantic tokens: {tokens}"
    );

    let hints = client.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": game_uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 12, "character": 0 }
            }
        }),
    );
    assert!(
        hints["result"].as_array().is_some_and(|a| !a.is_empty()),
        "inlay hints: {hints}"
    );

    let prep_rename = client.request(
        "textDocument/prepareRename",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 5, "character": 19 }
        }),
    );
    assert_eq!(prep_rename["result"]["placeholder"], "Health");

    let renamed = client.request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 5, "character": 19 },
            "newName": "HitPoints"
        }),
    );
    assert!(
        renamed["result"].get("changes").is_some()
            || renamed["result"].get("documentChanges").is_some(),
        "rename: {renamed}"
    );

    // 5. Phase 3: Call Hierarchy, Type Hierarchy, Formatting, Selection Range.
    let call_prep = client.request(
        "textDocument/prepareCallHierarchy",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 7, "character": 20 }
        }),
    );
    let call_item = call_prep["result"][0].clone();
    assert_eq!(call_item["name"], "Heal", "callHierarchy: {call_prep}");
    let incoming = client.request("callHierarchy/incomingCalls", json!({ "item": call_item }));
    assert!(
        incoming["result"].as_array().is_some_and(|a| a.len() >= 2),
        "incomingCalls: {incoming}"
    );

    let type_prep = client.request(
        "textDocument/prepareTypeHierarchy",
        json!({
            "textDocument": { "uri": player_uri },
            "position": { "line": 2, "character": 22 }
        }),
    );
    let type_item = type_prep["result"][0].clone();
    assert_eq!(type_item["name"], "IActor");
    let subs = client.request("typeHierarchy/subtypes", json!({ "item": type_item }));
    assert!(
        subs["result"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t["name"] == "Player")),
        "subtypes: {subs}"
    );

    let fmt = client.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": game_uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    assert!(fmt["result"].is_array(), "formatting: {fmt}");

    let sel = client.request(
        "textDocument/selectionRange",
        json!({
            "textDocument": { "uri": game_uri },
            "positions": [{ "line": 7, "character": 14 }]
        }),
    );
    assert!(
        sel["result"].as_array().is_some_and(|a| !a.is_empty()),
        "selectionRange: {sel}"
    );

    // 6. Incremental `didChange` -> live `completion` + `resolve` + `codeAction` (auto-import).
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": game_uri, "version": 2 },
            "contentChanges": [{
                "range": {
                    "start": { "line": 9, "character": 12 },
                    "end": { "line": 9, "character": 27 }
                },
                "text": "p.; var tool = new Hammer();"
            }]
        }),
    );

    // Completion right after `p.` (line 9, col 14).
    let comp = client.request(
        "textDocument/completion",
        json!({
            "textDocument": { "uri": game_uri },
            "position": { "line": 9, "character": 14 }
        }),
    );
    let items = comp
        .pointer("/result/items")
        .and_then(Value::as_array)
        .expect("completion items");
    let heal_item = items
        .iter()
        .find(|i| i["label"] == "Heal")
        .expect("Heal completion item")
        .clone();

    let resolved = client.request("completionItem/resolve", heal_item);
    let doc_md = resolved
        .pointer("/result/documentation/value")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        doc_md.contains("Restores health"),
        "resolved completion doc: {resolved}"
    );

    // Auto-import code action on `Hammer` (line 9, col 31) -> title `using Lib.Tools;`.
    let actions = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": { "uri": game_uri },
            "range": {
                "start": { "line": 9, "character": 31 },
                "end": { "line": 9, "character": 37 }
            },
            "context": { "diagnostics": [] }
        }),
    );
    assert!(
        actions["result"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|a| a["title"] == "using Lib.Tools;")),
        "expected `using Lib.Tools;` code action: {actions}"
    );

    client.shutdown();
}

/// A link to a folder: on Windows a junction, which takes no rights.
fn link_folder(from: &Path, to: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, from).expect("a link");
    #[cfg(windows)]
    {
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([from, to].map(|path| path.to_string_lossy().replace('/', "\\")))
            .output()
            .expect("cmd");
        assert!(made.status.success(), "{made:?}");
    }
}

#[test]
fn a_project_opened_through_a_link_answers_in_its_spelling() {
    let ws = TempWorkspace::new("through-link");
    let unit = "public class Unit { public int Health; }\n";
    let user = "class User { int F(Unit unit) { return unit.Health + Missing; } }\n";
    ws.write("Unit.cs", unit);
    ws.write("User.cs", user);
    let link = ws.root.with_file_name("link");
    link_folder(&link, &ws.root);
    let user_uri = path_to_file_uri_string(&link.join("User.cs"));

    let mut client = LspClient::spawn(&ws.cache);
    client.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": path_to_file_uri_string(&link),
            "capabilities": {
                "textDocument": { "diagnostic": {} },
                "experimental": { "serverStatusNotification": true }
            }
        }),
    );
    client.notify("initialized", json!({}));
    client.wait_until_quiescent(Duration::from_secs(30));
    client.notify(
        "textDocument/didOpen",
        json!({ "textDocument": {
            "uri": user_uri, "languageId": "csharp", "version": 1, "text": user,
        } }),
    );
    let at = user.find("Health").expect("marker");
    let place = json!({
        "textDocument": { "uri": user_uri },
        "position": { "line": 0, "character": at },
        "context": { "includeDeclaration": true },
    });
    let definition = client.request("textDocument/definition", place.clone());
    let unit_uri = path_to_file_uri_string(&link.join("Unit.cs"));
    assert!(
        definition["result"].to_string().contains(&unit_uri),
        "{definition}"
    );
    let references = client.request("textDocument/references", place);
    let files: Vec<&str> = references["result"]
        .as_array()
        .expect("references")
        .iter()
        .filter_map(|at| at["uri"].as_str())
        .collect();
    assert_eq!(files, [&unit_uri, &user_uri], "in order");
    let errors = client.request(
        "textDocument/diagnostic",
        json!({ "textDocument": { "uri": user_uri } }),
    );
    assert!(
        errors["result"]["items"].to_string().contains("CS0103"),
        "{errors}"
    );
    client.shutdown();
    let _ = std::fs::remove_dir(&link).or_else(|_| std::fs::remove_file(&link));
}

#[test]
fn a_file_of_no_project_is_answered_and_not_put_off() {
    let ws = TempWorkspace::new("no-project");
    ws.write(
        "App/App.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup>\
         <TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>",
    );
    ws.write("App/A.cs", "class A { }\n");
    let text = "class Loose { int X; int F() { return X; } }\n";
    let loose = ws.write("Loose/B.cs", text);

    let mut client = LspClient::spawn(&ws.cache);
    client.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": path_to_file_uri_string(&ws.root),
            "capabilities": { "experimental": { "serverStatusNotification": true } }
        }),
    );
    client.notify("initialized", json!({}));
    client.wait_until_quiescent(Duration::from_secs(60));
    let uri = path_to_file_uri_string(&loose);
    client.notify(
        "textDocument/didOpen",
        json!({ "textDocument": {
            "uri": uri, "languageId": "csharp", "version": 1, "text": text,
        } }),
    );
    let at = json!({ "line": 0, "character": text.rfind('X').expect("marker") });
    let everything = json!({ "start": { "line": 0, "character": 0 }, "end": at });
    for method in [
        "hover",
        "typeDefinition",
        "references",
        "documentHighlight",
        "completion",
        "signatureHelp",
        "prepareRename",
        "rename",
        "semanticTokens/range",
        "inlayHint",
        "codeAction",
        "prepareCallHierarchy",
        "prepareTypeHierarchy",
        "diagnostic",
    ] {
        let answer = client.request(
            &format!("textDocument/{method}"),
            json!({
                "textDocument": { "uri": uri },
                "position": at,
                "range": everything,
                "newName": "Y",
                "context": { "includeDeclaration": true, "diagnostics": [] },
            }),
        );
        let code = answer.pointer("/error/code").and_then(Value::as_i64);
        assert_ne!(code, Some(-32802), "{method}: {answer}");
    }
    client.shutdown();
}

#[test]
fn push_diagnostics_fallback_for_legacy_clients() {
    let ws = TempWorkspace::new("push-diags");
    let broken_src = "class Broken { void M() { UnknownType x = 1; } }\n";
    let broken_path = ws.write("Broken.cs", broken_src);
    let root_uri = path_to_file_uri_string(&ws.root);
    let broken_uri = path_to_file_uri_string(&broken_path);

    let mut client = LspClient::spawn(&ws.cache);
    let init = client.request(
        "initialize",
        json!({
            "processId": null,
            "rootUri": root_uri,
            "capabilities": {
                "experimental": { "serverStatusNotification": true }
            }
        }),
    );
    assert!(
        init.pointer("/result/capabilities/diagnosticProvider")
            .is_none(),
        "must not advertise diagnosticProvider when client lacks pull support"
    );
    assert_eq!(
        init.pointer("/result/capabilities/semanticTokensProvider/full"),
        Some(&json!(true)),
        "must keep semanticTokensProvider.full for clients without requests.range"
    );
    client.notify("initialized", json!({}));
    client.wait_until_quiescent(Duration::from_secs(30));

    client.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": broken_uri,
                "languageId": "csharp",
                "version": 1,
                "text": broken_src,
            }
        }),
    );

    // Wait for `textDocument/publishDiagnostics` notification.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut received = false;
    while Instant::now() < deadline {
        let msg = client.read_message();
        if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
            && msg.pointer("/params/uri").and_then(Value::as_str) == Some(broken_uri.as_str())
        {
            let diags = msg
                .pointer("/params/diagnostics")
                .and_then(Value::as_array)
                .expect("diagnostics array");
            assert!(!diags.is_empty(), "expected CS0246 error in {msg}");
            received = true;
            break;
        }
    }
    assert!(received, "did not receive textDocument/publishDiagnostics");
    client.shutdown();
}

#[test]
fn virtual_generated_document_and_warm_snapshot_round_trip() {
    let ws = TempWorkspace::new("virtual-and-warm");
    let morpeh_stubs = "\
namespace Scellecs.Morpeh
{
    public interface IComponent { }
    public struct Stash<T> where T : struct, IComponent { }
    [System.AttributeUsage(System.AttributeTargets.Class, AllowMultiple = true)]
    public class IncludeStashAttribute : System.Attribute
    {
        public IncludeStashAttribute(System.Type t) { }
    }
}
";
    let sys_src = "\
using Scellecs.Morpeh;
public struct Health : IComponent { public int Value; }
[IncludeStash(typeof(Health))]
public partial class HealthSystem
{
    public void Tick()
    {
        var s = _health;
    }
}
";
    let _stubs_path = ws.write("MorpehStubs.cs", morpeh_stubs);
    let sys_path = ws.write("HealthSystem.cs", sys_src);
    let root_uri = path_to_file_uri_string(&ws.root);
    let sys_uri = path_to_file_uri_string(&sys_path);

    // Run 1: compile with Morpeh builtin generator, verify virtual generated doc, and save snapshot on shutdown.
    {
        let mut client = LspClient::spawn(&ws.cache);
        let _ = client.request(
            "initialize",
            json!({
                "processId": null,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                "capabilities": {
                    "workspace": {
                        "textDocumentContent": { "dynamicRegistration": true }
                    },
                    "textDocument": { "diagnostic": {} },
                    "experimental": { "serverStatusNotification": true }
                }
            }),
        );
        client.notify("initialized", json!({}));
        client.wait_until_quiescent(Duration::from_secs(30));

        client.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": sys_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": sys_src,
                }
            }),
        );

        // Go to Definition on `_health` (line 7, col 16) -> `rustlyn-generated:///...`.
        let def = client.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": sys_uri },
                "position": { "line": 7, "character": 16 }
            }),
        );
        let gen_uri = def
            .pointer("/result/uri")
            .and_then(Value::as_str)
            .expect("generated URI in definition")
            .to_owned();
        assert!(
            gen_uri.starts_with("rustlyn-generated:///"),
            "expected rustlyn-generated URI, got {def}"
        );

        // Serve virtual generated source via LSP 3.18 `workspace/textDocumentContent`.
        let content = client.request("workspace/textDocumentContent", json!({ "uri": gen_uri }));
        let gen_text = content
            .pointer("/result/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            gen_text.contains("_health"),
            "expected generated stash field, got: {content}"
        );

        let find_pos = |needle: &str| -> (u32, u32) {
            for (line_idx, line) in gen_text.lines().enumerate() {
                if let Some(col) = line.find(needle) {
                    return (line_idx as u32, col as u32);
                }
            }
            panic!("could not find '{needle}' in generated source:\n{gen_text}");
        };
        let (field_line, field_col) = find_pos("_health");
        let (type_line, type_col) = find_pos("Health>");
        let line_count = gen_text.lines().count() as u32;

        // Read-only LSP features work on `rustlyn-generated://` URIs:
        // 1. Semantic tokens (range)
        let vtokens = client.request(
            "textDocument/semanticTokens/range",
            json!({
                "textDocument": { "uri": gen_uri },
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": line_count, "character": 0 }
                }
            }),
        );
        assert!(
            vtokens
                .pointer("/result/data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "expected non-empty semanticTokens/range for rustlyn-generated URI: {vtokens}"
        );

        // 2. Go to Definition from generated file -> user source `Health` struct.
        let vdef = client.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": gen_uri },
                "position": { "line": type_line, "character": type_col }
            }),
        );
        assert_eq!(
            vdef.pointer("/result/uri").and_then(Value::as_str),
            Some(sys_uri.as_str()),
            "expected definition from generated file to jump to user source: {vdef}"
        );

        // 3. Find Usages (`references`) on `_health` inside generated file finds both declaration and user usage.
        let vrefs = client.request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": gen_uri },
                "position": { "line": field_line, "character": field_col },
                "context": { "includeDeclaration": true }
            }),
        );
        let vref_uris: Vec<&str> = vrefs["result"]
            .as_array()
            .expect("references array for generated file")
            .iter()
            .filter_map(|loc| loc["uri"].as_str())
            .collect();
        assert!(
            vref_uris.len() >= 2 && vref_uris.contains(&sys_uri.as_str()),
            "expected references from generated file to include user source usage: {vrefs}"
        );

        // 4. Hover on `_health` inside generated file.
        let vhover = client.request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": gen_uri },
                "position": { "line": field_line, "character": field_col }
            }),
        );
        assert!(
            vhover
                .pointer("/result/contents/value")
                .and_then(Value::as_str)
                .is_some_and(|md| md.contains("Stash")),
            "expected hover info for generated field: {vhover}"
        );

        // 5. Document symbols on generated file.
        let vsyms = client.request(
            "textDocument/documentSymbol",
            json!({ "textDocument": { "uri": gen_uri } }),
        );
        assert!(
            vsyms["result"].as_array().is_some_and(|a| !a.is_empty()),
            "expected documentSymbol for generated file: {vsyms}"
        );

        // Never emit diagnostics for virtual documents.
        let vdiag = client.request(
            "textDocument/diagnostic",
            json!({ "textDocument": { "uri": gen_uri } }),
        );
        assert_eq!(
            vdiag
                .pointer("/result/items")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0),
            "virtual doc diagnostics must be empty: {vdiag}"
        );

        // Cleanly refuse mutating requests (rename / formatting) in virtual generated document.
        let vrename = client.request(
            "textDocument/prepareRename",
            json!({
                "textDocument": { "uri": gen_uri },
                "position": { "line": field_line, "character": field_col }
            }),
        );
        assert!(
            vrename.get("error").is_some(),
            "expected refusal: {vrename}"
        );
        let vfmt = client.request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": gen_uri },
                "options": { "tabSize": 4, "insertSpaces": true }
            }),
        );
        assert_eq!(
            vfmt["result"].as_array().map(Vec::len),
            Some(0),
            "expected empty formatting edits for generated doc: {vfmt}"
        );

        client.shutdown();
    }

    // Verify snapshot was persisted outside the workspace inside `ws.cache`.
    assert!(
        ws.cache.join("compilation.bin").exists(),
        "compilation.bin should be saved on shutdown"
    );

    // Run 2: warm startup from snapshot — verify semanticTokens/range, definition,
    // and incremental didSave work immediately without waiting for deferred reindex.
    {
        let mut client = LspClient::spawn(&ws.cache);
        let _ = client.request(
            "initialize",
            json!({
                "processId": null,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                "capabilities": {
                    "workspace": { "textDocumentContent": { "dynamicRegistration": true } },
                    "textDocument": {
                        "diagnostic": {},
                        "semanticTokens": { "requests": { "range": true } }
                    },
                    "experimental": { "serverStatusNotification": true }
                }
            }),
        );
        client.notify("initialized", json!({}));
        client.wait_until_quiescent(Duration::from_secs(30));

        client.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": sys_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": sys_src,
                }
            }),
        );
        let warm_tokens = client.request(
            "textDocument/semanticTokens/range",
            json!({
                "textDocument": { "uri": sys_uri },
                "range": {
                    "start": { "line": 0, "character": 0 },
                    "end": { "line": 10, "character": 0 }
                }
            }),
        );
        assert!(
            warm_tokens
                .pointer("/result/data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "warm start semanticTokens/range failed: {warm_tokens}"
        );

        let def = client.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": sys_uri },
                "position": { "line": 7, "character": 16 }
            }),
        );
        assert!(
            def.pointer("/result/uri")
                .and_then(Value::as_str)
                .is_some_and(|u| u.starts_with("rustlyn-generated:///")),
            "warm start definition failed: {def}"
        );

        // Saving a file on a warm-loaded session compiles cleanly without upfront reindex.
        let edited = sys_src.replace("var s = _health;", "var s = _health; int _k = 1;");
        std::fs::write(&sys_path, &edited).expect("write edited HealthSystem.cs");
        client.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": sys_uri, "version": 2 },
                "contentChanges": [{ "text": edited }]
            }),
        );
        client.notify(
            "textDocument/didSave",
            json!({ "textDocument": { "uri": sys_uri } }),
        );
        let diag = client.request(
            "textDocument/diagnostic",
            json!({ "textDocument": { "uri": sys_uri } }),
        );
        assert!(
            diag.pointer("/result/items")
                .and_then(Value::as_array)
                .is_some(),
            "post-save diagnostic failed: {diag}"
        );
        client.shutdown();
    }
}

#[test]
fn crlf_disk_files_with_lf_client_buffers() {
    let ws = TempWorkspace::new("crlf-lf");
    let morpeh_stubs = concat!(
        "namespace Scellecs.Morpeh\r\n",
        "{\r\n",
        "    public interface IComponent { }\r\n",
        "    public struct Stash<T> where T : struct, IComponent { }\r\n",
        "    [System.AttributeUsage(System.AttributeTargets.Class, AllowMultiple = true)]\r\n",
        "    public class IncludeStashAttribute : System.Attribute\r\n",
        "    {\r\n",
        "        public IncludeStashAttribute(System.Type t) { }\r\n",
        "    }\r\n",
        "}\r\n",
    );
    let service_crlf = concat!(
        "using Scellecs.Morpeh;\r\n",
        "namespace Game\r\n",
        "{\r\n",
        "    public struct Trigger : IComponent { public int Id; }\r\n",
        "    [IncludeStash(typeof(Trigger))]\r\n",
        "    public partial class TriggerService\r\n",
        "    {\r\n",
        "        private int _count;\r\n",
        "        public bool TryGetTriggerParams(int id)\r\n",
        "        {\r\n",
        "            var s = _trigger;\r\n",
        "            return _count == id;\r\n",
        "        }\r\n",
        "    }\r\n",
        "}\r\n",
    );
    let caller_crlf = concat!(
        "namespace Game\r\n",
        "{\r\n",
        "    public class Caller\r\n",
        "    {\r\n",
        "        public bool Run(TriggerService svc) => svc.TryGetTriggerParams(1);\r\n",
        "    }\r\n",
        "}\r\n",
    );

    let _stubs_path = ws.write("MorpehStubs.cs", morpeh_stubs);
    let service_path = ws.write("TriggerService.cs", service_crlf);
    let _caller_path = ws.write("Caller.cs", caller_crlf);

    let root_uri = path_to_file_uri_string(&ws.root);
    let service_uri = path_to_file_uri_string(&service_path);
    // Simulate an editor client sending LF-only text for a CRLF disk file.
    let service_lf = service_crlf.replace("\r\n", "\n");
    assert!(!service_lf.contains("\r\n"));

    let mut client = LspClient::spawn(&ws.cache);
    let _ = client.request(
        "initialize",
        json!({
            "processId": null,
            "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
            "capabilities": {
                "workspace": {
                    "textDocumentContent": { "dynamicRegistration": true }
                },
                "textDocument": { "diagnostic": {} },
                "experimental": { "serverStatusNotification": true }
            }
        }),
    );
    client.notify("initialized", json!({}));
    client.wait_until_quiescent(Duration::from_secs(30));

    client.notify(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": service_uri,
                "languageId": "csharp",
                "version": 1,
                "text": service_lf,
            }
        }),
    );

    // 1. Diagnostics: must have ZERO errors (no spurious CS0103/CS0246 from LF/CRLF mismatch).
    let diag = client.request(
        "textDocument/diagnostic",
        json!({ "textDocument": { "uri": service_uri } }),
    );
    let items = diag
        .pointer("/result/items")
        .and_then(Value::as_array)
        .expect("diagnostic items");
    let errors: Vec<&Value> = items
        .iter()
        .filter(|d| d.get("severity").and_then(Value::as_u64) == Some(1))
        .collect();
    assert!(
        errors.is_empty(),
        "expected 0 errors for LF buffer of CRLF file, got: {errors:?}"
    );

    // 2. References on `TryGetTriggerParams` (line 8, col 20) -> finds declaration + Caller.cs usage.
    let refs = client.request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": service_uri },
            "position": { "line": 8, "character": 20 },
            "context": { "includeDeclaration": true }
        }),
    );
    let ref_items = refs["result"].as_array().expect("references array");
    assert!(
        ref_items.len() >= 2,
        "expected >=2 references for TryGetTriggerParams, got: {refs}"
    );

    // 3. Definition on generated Morpeh field `_trigger` (line 10, col 20) -> rustlyn-generated:///.
    let def = client.request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": service_uri },
            "position": { "line": 10, "character": 20 }
        }),
    );
    assert!(
        def.pointer("/result/uri")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with("rustlyn-generated:///")),
        "expected rustlyn-generated definition for _trigger, got: {def}"
    );

    // 4. Incremental LF didChange -> formatting & diagnostics still work cleanly, edits use LF.
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": service_uri, "version": 2 },
            "contentChanges": [{
                "range": {
                    "start": { "line": 11, "character": 12 },
                    "end": { "line": 11, "character": 32 }
                },
                "text": "return _count==id;"
            }]
        }),
    );

    let diag_after = client.request(
        "textDocument/diagnostic",
        json!({ "textDocument": { "uri": service_uri } }),
    );
    let errors_after: Vec<&Value> = diag_after
        .pointer("/result/items")
        .and_then(Value::as_array)
        .expect("items")
        .iter()
        .filter(|d| d.get("severity").and_then(Value::as_u64) == Some(1))
        .collect();
    assert!(
        errors_after.is_empty(),
        "expected 0 errors after LF didChange, got: {errors_after:?}"
    );

    let fmt = client.request(
        "textDocument/formatting",
        json!({
            "textDocument": { "uri": service_uri },
            "options": { "tabSize": 4, "insertSpaces": true }
        }),
    );
    let fmt_edits = fmt["result"].as_array().expect("formatting edits");
    for edit in fmt_edits {
        let new_text = edit["newText"].as_str().unwrap_or("");
        assert!(
            !new_text.contains("\r\n"),
            "formatting edit for LF client must not contain CRLF: {edit}"
        );
    }

    client.shutdown();
}

#[test]
fn decompiled_assembly_references_implementations_hover_and_restored_tab() {
    let ws = TempWorkspace::new("decompiled-ops");
    ws.write(
        "Demo.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
  </PropertyGroup>
</Project>
"#,
    );
    let app_src = "\
using System;
namespace Demo
{
    public sealed class Resource : IDisposable
    {
        public void Dispose() { }
    }
    public static class Runner
    {
        public static void Run(IDisposable item) => item.Dispose();
    }
}
";
    let app_path = ws.write("App.cs", app_src);
    let root_uri = path_to_file_uri_string(&ws.root);
    let app_uri = path_to_file_uri_string(&app_path);

    let find_line_col = |text: &str, needle: &str, offset_in_needle: usize| -> (u32, u32) {
        for (line_idx, line) in text.lines().enumerate() {
            if let Some(col) = line.find(needle) {
                let col_utf16 = line[..col + offset_in_needle].encode_utf16().count() as u32;
                return (line_idx as u32, col_utf16);
            }
        }
        panic!("needle {needle:?} not found in decompiled text");
    };

    let (decompiled_uri, iface_line, iface_col);

    // Run 1: navigate to `IDisposable` in decompiled BCL assembly and test impl/refs/hover.
    {
        let mut client = LspClient::spawn(&ws.cache);
        let _ = client.request(
            "initialize",
            json!({
                "processId": null,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                "capabilities": {
                    "workspace": { "textDocumentContent": { "dynamicRegistration": true } },
                    "textDocument": { "diagnostic": {} },
                    "experimental": { "serverStatusNotification": true }
                }
            }),
        );
        client.notify("initialized", json!({}));
        client.wait_until_quiescent(Duration::from_secs(30));

        client.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": app_uri,
                    "languageId": "csharp",
                    "version": 1,
                    "text": app_src,
                }
            }),
        );

        // `IDisposable` on line 3 (`public sealed class Resource : IDisposable`), col 35.
        let def = client.request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": app_uri },
                "position": { "line": 3, "character": 35 }
            }),
        );
        let uri_opt = def.pointer("/result/uri").and_then(Value::as_str);
        let Some(uri_str) = uri_opt.filter(|u| u.starts_with("rustlyn-decompiled:///")) else {
            // Skip gracefully on machines without .NET SDK reference packs installed.
            client.shutdown();
            return;
        };
        decompiled_uri = uri_str.to_owned();

        let content = client.request(
            "workspace/textDocumentContent",
            json!({ "uri": decompiled_uri }),
        );
        let decomp_text = content
            .pointer("/result/text")
            .and_then(Value::as_str)
            .expect("decompiled surface text");
        let (line, col) = find_line_col(decomp_text, "interface IDisposable", "interface ".len());
        iface_line = line;
        iface_col = col;

        // 1. Implementations from decompiled `IDisposable` -> finds `Demo.Resource` in App.cs.
        let impls = client.request(
            "textDocument/implementation",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col }
            }),
        );
        let impl_uris: Vec<&str> = match &impls["result"] {
            Value::Array(arr) => arr.iter().filter_map(|l| l["uri"].as_str()).collect(),
            Value::Object(obj) => obj.get("uri").and_then(Value::as_str).into_iter().collect(),
            _ => Vec::new(),
        };
        assert!(
            impl_uris.contains(&app_uri.as_str()),
            "expected App.cs Resource implementation from decompiled IDisposable, got: {impls}"
        );

        // 2. Streaming Find Usages (`partialResultToken`) from decompiled `IDisposable`.
        let (refs_resp, chunks) = client.request_with_progress(
            "textDocument/references",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col },
                "context": { "includeDeclaration": true },
                "partialResultToken": "decompiled-refs-1"
            }),
            "decompiled-refs-1",
        );
        assert!(
            !chunks.is_empty(),
            "expected $/progress chunks for decompiled streaming references"
        );
        let mut all_refs: Vec<Value> = chunks
            .into_iter()
            .flat_map(|c| c.as_array().cloned().unwrap_or_default())
            .collect();
        all_refs.extend(
            refs_resp["result"]
                .as_array()
                .expect("final references array")
                .iter()
                .cloned(),
        );
        assert!(
            all_refs.len() >= 2
                && all_refs
                    .iter()
                    .any(|r| r["uri"].as_str() == Some(app_uri.as_str())),
            "expected >=2 references in App.cs for decompiled IDisposable, got: {all_refs:?}"
        );

        // 3. Hover on decompiled `IDisposable`.
        let hover = client.request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col }
            }),
        );
        assert!(
            hover
                .pointer("/result/contents/value")
                .and_then(Value::as_str)
                .is_some_and(|md| md.contains("IDisposable")),
            "expected hover for decompiled IDisposable, got: {hover}"
        );

        // 4. Semantic tokens (range) on decompiled assembly around `IDisposable`.
        let tok_range = client.request(
            "textDocument/semanticTokens/range",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "range": {
                    "start": { "line": iface_line.saturating_sub(2), "character": 0 },
                    "end": { "line": iface_line + 10, "character": 0 }
                }
            }),
        );
        assert!(
            tok_range
                .pointer("/result/data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "expected non-empty semanticTokens/range for decompiled assembly: {tok_range}"
        );

        client.shutdown();
    }

    // Run 2: restored `rustlyn-decompiled://` tab after restart (NO prior `definition` call!).
    {
        let mut client = LspClient::spawn(&ws.cache);
        let _ = client.request(
            "initialize",
            json!({
                "processId": null,
                "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                "capabilities": {
                    "workspace": { "textDocumentContent": { "dynamicRegistration": true } },
                    "textDocument": { "diagnostic": {} },
                    "experimental": { "serverStatusNotification": true }
                }
            }),
        );
        client.notify("initialized", json!({}));
        client.wait_until_quiescent(Duration::from_secs(30));

        // 1. Content loads cleanly via `assembly_path` fallback.
        let content = client.request(
            "workspace/textDocumentContent",
            json!({ "uri": decompiled_uri }),
        );
        assert!(
            content
                .pointer("/result/text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains("interface IDisposable")),
            "restored decompiled tab content failed: {content}"
        );

        // 2. Hover works on restored decompiled tab.
        let hover = client.request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col }
            }),
        );
        assert!(
            hover
                .pointer("/result/contents/value")
                .and_then(Value::as_str)
                .is_some_and(|md| md.contains("IDisposable")),
            "restored decompiled tab hover failed: {hover}"
        );

        // 3. Implementations + streaming references work on restored decompiled tab.
        let impls = client.request(
            "textDocument/implementation",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col }
            }),
        );
        let has_app = match &impls["result"] {
            Value::Array(arr) => arr
                .iter()
                .any(|l| l["uri"].as_str() == Some(app_uri.as_str())),
            Value::Object(obj) => obj.get("uri").and_then(Value::as_str) == Some(app_uri.as_str()),
            _ => false,
        };
        assert!(
            has_app,
            "restored decompiled tab implementation failed: {impls}"
        );

        let (refs_resp, chunks) = client.request_with_progress(
            "textDocument/references",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "position": { "line": iface_line, "character": iface_col },
                "context": { "includeDeclaration": true },
                "partialResultToken": "decompiled-restored-1"
            }),
            "decompiled-restored-1",
        );
        let total: usize = chunks
            .iter()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum::<usize>()
            + refs_resp["result"].as_array().map_or(0, Vec::len);
        assert!(
            total >= 2,
            "restored decompiled tab streaming references failed: chunks={chunks:?}, resp={refs_resp}"
        );

        // 4. Semantic tokens (range) work on restored decompiled tab.
        let tok_restored = client.request(
            "textDocument/semanticTokens/range",
            json!({
                "textDocument": { "uri": decompiled_uri },
                "range": {
                    "start": { "line": iface_line.saturating_sub(2), "character": 0 },
                    "end": { "line": iface_line + 10, "character": 0 }
                }
            }),
        );
        assert!(
            tok_restored
                .pointer("/result/data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "restored decompiled tab semanticTokens/range failed: {tok_restored}"
        );

        client.shutdown();
    }
}
