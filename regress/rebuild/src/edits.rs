//! Random edits of C#: each takes the files as they are and says what some of
//! them are after it.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustlyn_ide::project::Project;
use rustlyn_syntax::{SyntaxKind, SyntaxNode, SyntaxTree, parse_with};
use rustlyn_text::SourceText;

use crate::world::{Rng, Texts, name_of};

/// What a file is after an edit; `None` where it is gone.
pub type Changes = BTreeMap<PathBuf, Option<Arc<str>>>;

/// So few names that they meet: one edit declares what another uses, hides
/// or declares again.
const NAMES: usize = 14;
/// The files most edits are made in, so that they add up.
const FOCUS: usize = 8;
/// How many earlier states of the project can be gone back to.
const REMEMBERED: usize = 60;
/// The most files a rename goes through.
const MOST_RENAMED: usize = 60;

pub struct Editor {
    pub rng: Rng,
    pub focus: Vec<PathBuf>,
    /// Names of types, and of namespaces, of the project.
    types: Vec<String>,
    near: Vec<String>,
    namespaces: Vec<String>,
    states: VecDeque<Texts>,
    made: usize,
}

/// The words after `keyword` in `text`: what it declares, near enough.
fn declared_after<'a>(text: &'a str, keyword: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices(keyword) {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let rest = &text[at + keyword.len()..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .unwrap_or(rest.len());
        if end > 1 && rest.starts_with(|c: char| c.is_uppercase()) {
            out.push(&rest[..end]);
        }
    }
    out
}

pub fn type_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = ["class ", "struct ", "interface ", "enum ", "record "]
        .iter()
        .flat_map(|keyword| declared_after(text, keyword))
        .filter(|name| !name.contains('.'))
        .map(str::to_owned)
        .collect();
    out.sort();
    out.dedup();
    out
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

pub fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        !is_word(text[..at].chars().next_back()) && !is_word(text[at + word.len()..].chars().next())
    })
}

fn replace_word(text: &str, word: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in text.match_indices(word) {
        if is_word(text[..at].chars().next_back())
            || is_word(text[at + word.len()..].chars().next())
        {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = at + word.len();
    }
    out + &text[last..]
}

fn is_type(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::ClassDeclaration
            | SyntaxKind::StructDeclaration
            | SyntaxKind::InterfaceDeclaration
            | SyntaxKind::RecordDeclaration
            | SyntaxKind::RecordStructDeclaration
    )
}

fn is_member(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::FieldDeclaration
            | SyntaxKind::EventFieldDeclaration
            | SyntaxKind::MethodDeclaration
            | SyntaxKind::OperatorDeclaration
            | SyntaxKind::ConversionOperatorDeclaration
            | SyntaxKind::ConstructorDeclaration
            | SyntaxKind::DestructorDeclaration
            | SyntaxKind::PropertyDeclaration
            | SyntaxKind::EventDeclaration
            | SyntaxKind::IndexerDeclaration
            | SyntaxKind::EnumMemberDeclaration
            | SyntaxKind::DelegateDeclaration
            | SyntaxKind::EnumDeclaration
            | SyntaxKind::ExtensionBlockDeclaration
    ) || is_type(kind)
}

fn is_statement(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::LocalDeclarationStatement
            | SyntaxKind::ExpressionStatement
            | SyntaxKind::ReturnStatement
            | SyntaxKind::IfStatement
            | SyntaxKind::ForEachStatement
            | SyntaxKind::ForStatement
            | SyntaxKind::ThrowStatement
            | SyntaxKind::UsingStatement
            | SyntaxKind::LocalFunctionStatement
            | SyntaxKind::TryStatement
    )
}

/// A file's nodes that edits are made at.
struct Nodes {
    text: Arc<str>,
    root: SyntaxNode,
    all: Vec<SyntaxNode>,
}

impl Nodes {
    fn of(tree: &SyntaxTree, text: Arc<str>) -> Self {
        let root = tree.root();
        let all = root.descendants().collect();
        Self { text, root, all }
    }

    fn some(&self, rng: &mut Rng, wanted: impl Fn(&SyntaxNode) -> bool) -> Option<SyntaxNode> {
        let fitting: Vec<&SyntaxNode> = self.all.iter().filter(|node| wanted(node)).collect();
        rng.pick(&fitting).map(|node| (*node).clone())
    }

    fn some_type(&self, rng: &mut Rng) -> Option<SyntaxNode> {
        self.some(rng, |node| {
            is_type(node.kind()) && has_body(node, SyntaxKind::OpenBraceToken)
        })
    }

    fn at(&self, at: u32, put: &str) -> String {
        self.instead(at, at, put)
    }

    fn instead(&self, from: u32, to: u32, put: &str) -> String {
        let (from, to) = (from as usize, to as usize);
        format!("{}{put}{}", &self.text[..from], &self.text[to..])
    }

    fn without(&self, node: &SyntaxNode) -> String {
        self.instead(node.full_span().start(), node.full_span().end(), "")
    }

    /// Where usings go: past those there are, or at the start.
    fn top(&self) -> u32 {
        self.root
            .children()
            .filter(|node| node.kind() == SyntaxKind::UsingDirective)
            .last()
            .map_or(0, |node| node.span().end())
    }
}

fn has_body(node: &SyntaxNode, kind: SyntaxKind) -> bool {
    node.child_token_of_kind(kind)
        .is_some_and(|token| !token.is_missing())
}

/// Just inside the opening brace of a type or a block, or before its end.
fn inside(node: &SyntaxNode, rng: &mut Rng) -> Option<u32> {
    let open = node.child_token_of_kind(SyntaxKind::OpenBraceToken)?;
    let close = node.child_token_of_kind(SyntaxKind::CloseBraceToken)?;
    if open.is_missing() || close.is_missing() {
        return None;
    }
    Some(if rng.chance(50) {
        open.span().end()
    } else {
        close.span().start()
    })
}

/// The namespace a node is in, as it is written.
fn namespace_of(node: &SyntaxNode) -> String {
    let mut parts: Vec<String> = node
        .ancestors()
        .filter(|above| {
            matches!(
                above.kind(),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
            )
        })
        .filter_map(|above| {
            above
                .children()
                .find(|part| {
                    matches!(
                        part.kind(),
                        SyntaxKind::QualifiedName | SyntaxKind::IdentifierName
                    )
                })
                .map(|part| part.text())
        })
        .collect();
    parts.reverse();
    parts.join(".")
}

/// The shortest of a few files: what a long one declared leaves so many empty
/// records that the project is soon compiled whole, and the chain ends.
fn short(rng: &mut Rng, paths: &[&PathBuf], texts: &Texts) -> Option<PathBuf> {
    (0..4)
        .filter_map(|_| rng.pick(paths))
        .min_by_key(|path| texts[**path].len())
        .map(|path| (*path).clone())
}

impl Editor {
    pub fn new(seed: u64, texts: &Texts) -> Self {
        let mut rng = Rng::new(seed);
        let paths: Vec<&PathBuf> = texts.keys().collect();
        let mut types = Vec::new();
        let mut namespaces = Vec::new();
        for text in texts.values() {
            types.extend(type_names(text));
            namespaces.extend(
                declared_after(text, "namespace ")
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        for list in [&mut types, &mut namespaces] {
            list.sort();
            list.dedup();
        }
        let focus = (0..FOCUS)
            .filter_map(|_| short(&mut rng, &paths, texts))
            .collect();
        let mut editor = Self {
            rng,
            focus,
            types,
            near: Vec::new(),
            namespaces,
            states: VecDeque::new(),
            made: 0,
        };
        editor.look_near(texts);
        editor
    }

    fn look_near(&mut self, texts: &Texts) {
        self.near = self
            .focus
            .iter()
            .filter_map(|path| texts.get(path))
            .flat_map(|text| type_names(text))
            .collect();
    }

    /// Keeps `texts` to go back to, and moves to other files now and then.
    pub fn remember(&mut self, texts: &Texts) {
        self.states.push_back(texts.clone());
        if self.states.len() > REMEMBERED {
            self.states.pop_front();
        }
        self.focus.retain(|path| texts.contains_key(path));
        let paths: Vec<&PathBuf> = texts.keys().collect();
        if self.rng.chance(4) && !self.focus.is_empty() {
            let at = self.rng.below(self.focus.len());
            self.focus.remove(at);
        }
        while self.focus.len() < FOCUS.min(paths.len()) {
            let Some(path) = short(&mut self.rng, &paths, texts) else {
                break;
            };
            if self.focus.contains(&path) && paths.len() > FOCUS {
                continue;
            }
            self.focus.push(path);
        }
        self.look_near(texts);
    }

    /// Turns from a file, now and then.
    pub fn leave(&mut self, path: Option<&PathBuf>) {
        if let Some(path) = path
            && self.rng.chance(40)
        {
            self.focus.retain(|kept| kept != path);
        }
    }

    fn name(&mut self) -> String {
        format!("Zq{}", self.rng.below(NAMES))
    }

    fn some_type_name(&mut self) -> String {
        match self.rng.below(10) {
            0..=4 => self.rng.pick(&self.near).cloned(),
            5..=7 => self.rng.pick(&self.types).cloned(),
            _ => None,
        }
        .unwrap_or_else(|| self.name())
    }

    fn written_type(&mut self) -> String {
        match self.rng.below(16) {
            0..=2 => "int".into(),
            3 => "string".into(),
            4 => "object".into(),
            5 => "long".into(),
            6 => format!(
                "System.Collections.Generic.List<{}>",
                self.some_type_name()
            ),
            7 => format!("{}[]", self.some_type_name()),
            8 => "System.Action".into(),
            9 => format!("System.Func<int, {}>", self.some_type_name()),
            10 => "(int A, string B)".into(),
            _ => self.some_type_name(),
        }
    }

    fn expression(&mut self) -> String {
        let name = self.name();
        let ty = self.some_type_name();
        match self.rng.below(16) {
            0 => "1".into(),
            1 => "\"zq\"".into(),
            2 => "default".into(),
            3 => name,
            4 => format!("{ty}.{name}"),
            5 => format!("new {ty}()"),
            6 => format!("nameof({ty})"),
            7 => format!("typeof({ty})"),
            8 => format!("{name}(1)"),
            9 => format!("\"zq\".{name}()"),
            10 if self.rng.chance(10) => format!("new {{ A = 1, {name} = \"x\" }}"),
            10 => "new { X = 1, Y = 2, Z = \"x\" }".into(),
            11 => "new { X = 1, Y = 2 }".into(),
            12 => format!("this.{name}"),
            13 => format!("base.{name}"),
            14 => format!("new {ty}().{name}"),
            _ => format!("{ty}.{name} + {name}"),
        }
    }

    fn constant(&mut self) -> String {
        let name = self.name();
        let ty = self.some_type_name();
        match self.rng.below(6) {
            0 | 1 => self.rng.below(100).to_string(),
            2 => name,
            3 => format!("{ty}.{name} + 1"),
            4 => "ZqTypes.Count".into(),
            _ => format!("(int){ty}.{name}"),
        }
    }

    fn statement(&mut self) -> String {
        self.made += 1;
        let local = format!("zq{}", self.made);
        let value = self.expression();
        let ty = self.written_type();
        let name = self.name();
        match self.rng.below(14) {
            0..=3 => format!("var {local} = {value};"),
            4 => format!("_ = {value};"),
            5 => format!("{ty} {local} = {value};"),
            6 => format!("foreach (var {local} in new {ty}[1]) {{ _ = {local}.{name}; }}"),
            7 => format!("System.Func<int, object> {local} = x => {value};"),
            8 => format!("{ty} {local}({ty} a) {{ return a; }} _ = {local}({value});"),
            9 => format!("if ({value} is {ty} {local}) {{ }}"),
            10 => format!("{name}({value});"),
            11 => format!("switch ({value}) {{ case {ty} {local}: break; default: break; }}"),
            12 => "_ = ZqMembers + ZqTypes.Count;".into(),
            _ => format!("var {local} = $\"{{{value}}}\"; _ = {local}.Length;"),
        }
    }

    fn attribute(&mut self) -> String {
        let ty = self.some_type_name();
        let constant = self.constant();
        match self.rng.below(10) {
            0 | 1 => "[System.Obsolete]".into(),
            2 => "[System.Obsolete(\"zq\", true)]".into(),
            3 => "[System.Flags]".into(),
            4 => format!(
                "[System.Runtime.CompilerServices.OverloadResolutionPriority({})]",
                self.rng.below(3)
            ),
            5 => "[System.Diagnostics.Conditional(\"DEBUG\")]".into(),
            6 => format!("[{ty}]"),
            7 => format!("[System.ComponentModel.DefaultValue({constant})]"),
            8 => format!("[System.ComponentModel.TypeConverter(typeof({ty}))]"),
            _ => "[System.Serializable, System.CLSCompliant(false)]".into(),
        }
    }

    fn field(&mut self) -> String {
        let (name, ty) = (self.name(), self.written_type());
        let (constant, value) = (self.constant(), self.expression());
        match self.rng.below(8) {
            0 | 1 => format!("public {ty} {name};"),
            2 => format!("private static {ty} {name} = {value};"),
            3 | 4 => format!("public const int {name} = {constant};"),
            5 => format!("internal readonly {ty} {name}, {name}_2 = {value};"),
            6 => format!("public event System.Action {name};"),
            _ => format!("protected {ty} {name} = {value};"),
        }
    }

    fn method(&mut self) -> String {
        let (name, ty) = (self.name(), self.written_type());
        let (other, value) = (self.written_type(), self.expression());
        let body = self.statement();
        match self.rng.below(16) {
            0..=2 => format!("public {ty} {name}({other} a) {{ {body} return default; }}"),
            3 => format!("public static {ty} {name}() => {value};"),
            4 => format!("public virtual {ty} {name}() {{ {body} return {value}; }}"),
            5 => format!("public override {ty} {name}() {{ return base.{name}(); }}"),
            6 => format!("public abstract {ty} {name}();"),
            7 => format!("public static {ty} {name}(this {other} a) => default;"),
            8 => format!("public T {name}<T>(T a, {other} b = default) where T : {ty} => a;"),
            9 => format!("void {name}(ref {ty} a, params object[] rest) {{ {body} }}"),
            10 => format!("partial void {name}({ty} a);"),
            11 => format!("partial void {name}({ty} b) {{ {body} }}"),
            12 => format!("public async System.Threading.Tasks.Task<{ty}> {name}() {{ await System.Threading.Tasks.Task.Yield(); {body} return default; }}"),
            13 => format!("public System.Collections.Generic.IEnumerable<{ty}> {name}() {{ {body} yield break; }}"),
            14 => format!("{other} {other}.{name}() => default;"),
            _ => format!("protected internal unsafe {ty} {name}(int* p, {other} q) => {value};"),
        }
    }

    fn member(&mut self) -> String {
        let (name, ty) = (self.name(), self.written_type());
        let (value, constant) = (self.expression(), self.constant());
        match self.rng.below(20) {
            0..=4 => self.field(),
            5..=9 => self.method(),
            10 => format!("public {ty} {name} {{ get; private set; }}"),
            11 => format!("public {ty} {name} => {value};"),
            12 => format!("public {ty} this[int at, {ty} b] => {value};"),
            13 => {
                let member = self.field();
                format!("public class {name} {{ {member} }}")
            }
            14 => format!("public enum {name} {{ A = {constant}, Zq1, Zq2 = A | 4 }}"),
            15 => format!("public delegate {ty} {name}({ty} a);"),
            16 => {
                let holder = self.some_type_name();
                format!("public static int operator +({holder} a, {ty} b) => 1;")
            }
            17 => {
                let holder = self.some_type_name();
                format!("public static implicit operator {ty}({holder} a) => default;")
            }
            18 => {
                let holder = self.some_type_name();
                format!("public {holder}(int zq) {{ {name} = zq; }}")
            }
            _ => {
                let attribute = self.attribute();
                let member = self.field();
                format!("{attribute} {member}")
            }
        }
    }

    /// A type of its own, for a new file or the end of another.
    fn declared_type(&mut self) -> String {
        let name = if self.rng.chance(70) {
            self.name()
        } else {
            self.some_type_name()
        };
        let (base, member, second) = (self.some_type_name(), self.member(), self.member());
        match self.rng.below(12) {
            0..=2 => format!("public class {name} {{ {member} {second} }}"),
            3 => format!("public partial class {name} : {base} {{ {member} {second} }}"),
            4 => format!("public static class {name} {{ {member} {second} }}"),
            5 => format!("public struct {name} {{ {member} }}"),
            6 => format!("public interface {name} {{ int {name}_1 {{ get; }} void Zq3(); }}"),
            7 => format!("internal enum {name} {{ Zq1, Zq2 }}"),
            8 => format!("public class {name}<T> where T : {base} {{ T _t; {member} }}"),
            9 => format!("file class {name} {{ {member} }}"),
            10 => format!("public abstract class {name} : {base} {{ {member} {second} }}"),
            _ => format!("public delegate {base} {name}(int a);"),
        }
    }

    /// The file an edit is in: one of a few mostly.
    fn file(&mut self, texts: &Texts) -> Option<PathBuf> {
        if self.rng.chance(75)
            && let Some(path) = self.rng.pick(&self.focus)
            && texts.contains_key(path)
        {
            return Some(path.clone());
        }
        let paths: Vec<&PathBuf> = texts.keys().collect();
        self.rng.pick(&paths).map(|path| (*path).clone())
    }

    /// An edit, and what kind it is.
    pub fn edit(&mut self, project: &Project, texts: &Texts) -> (&'static str, Changes) {
        if texts.is_empty() {
            let text = self.declared_type();
            let path = PathBuf::from("/p/Zq0.cs");
            return ("new file", one(path, Some(text)));
        }
        loop {
            if self.rng.chance(12) {
                // Several at once, one after the other.
                let mut changed = Changes::new();
                let mut now = texts.clone();
                for _ in 0..2 + self.rng.below(5) {
                    let Some((_, changes)) = self.one_edit(project, &now) else {
                        continue;
                    };
                    apply(&mut now, &changes);
                    changed.extend(changes);
                }
                if differs(texts, &changed) {
                    return ("several", changed);
                }
                continue;
            }
            if let Some((kind, changes)) = self.one_edit(project, texts)
                && differs(texts, &changes)
            {
                return (kind, changes);
            }
        }
    }

    fn one_edit(&mut self, project: &Project, texts: &Texts) -> Option<(&'static str, Changes)> {
        let path = self.file(texts)?;
        let text = texts.get(&path)?.clone();
        let owner = project.owners_of(&[&path])[0];
        let tree = parse_with(
            SourceText::new(path.to_string_lossy(), &*text),
            &project.parse_options(owner),
        );
        let nodes = Nodes::of(&tree, text.clone());
        let roll = self.rng.below(258);
        let here = |text: String| one(path.clone(), Some(text));
        Some(match roll {
            0..=14 => {
                let block = nodes.some(&mut self.rng, |node| node.kind() == SyntaxKind::Block)?;
                let at = block
                    .child_token_of_kind(SyntaxKind::OpenBraceToken)?
                    .span()
                    .end();
                let statement = self.statement();
                ("body: statement added", here(nodes.at(at, &format!(" {statement} "))))
            }
            15..=22 => {
                let gone = nodes.some(&mut self.rng, |node| is_statement(node.kind()))?;
                ("body: statement gone", here(nodes.without(&gone)))
            }
            23..=39 => {
                let ty = nodes.some_type(&mut self.rng)?;
                let at = inside(&ty, &mut self.rng)?;
                let field = self.field();
                ("field added", here(nodes.at(at, &format!("\n    {field}\n"))))
            }
            40..=57 => {
                let ty = nodes.some_type(&mut self.rng)?;
                let at = inside(&ty, &mut self.rng)?;
                let method = self.method();
                ("method added", here(nodes.at(at, &format!("\n    {method}\n"))))
            }
            58..=69 => {
                let ty = nodes.some_type(&mut self.rng)?;
                let at = inside(&ty, &mut self.rng)?;
                let member = self.member();
                ("member added", here(nodes.at(at, &format!("\n    {member}\n"))))
            }
            70..=83 => {
                let gone = nodes.some(&mut self.rng, |node| is_member(node.kind()))?;
                ("member gone", here(nodes.without(&gone)))
            }
            84..=97 => ("signature", here(self.signature(&nodes)?)),
            98..=107 => ("base type", here(self.base(&nodes)?)),
            108..=117 => self.partial(&nodes, texts, &path)?,
            118..=124 => self.rename_type(&nodes, texts, &path)?,
            125..=130 => ("namespace", here(self.namespace(&nodes)?)),
            131..=140 => ("attribute", here(self.attributes(&nodes)?)),
            141..=149 => ("using", here(self.using(&nodes)?)),
            150..=153 => ("global using", self.global_using(&nodes, texts, &path)?),
            154..=161 => ("#if", here(self.directive(&nodes)?)),
            162..=164 => ("takes the whole", here(self.whole(&nodes)?)),
            165..=172 => {
                let folder = path.parent()?.to_path_buf();
                let namespace = self.rng.pick(&self.namespaces).cloned();
                let ty = self.declared_type();
                let using = self.rng.pick(&self.namespaces).cloned();
                let mut text = String::new();
                if let Some(using) = using.filter(|_| self.rng.chance(60)) {
                    text.push_str(&format!("using {using};\n"));
                }
                match namespace {
                    Some(name) if self.rng.chance(40) => {
                        text.push_str(&format!("namespace {name};\n{ty}\n"));
                    }
                    Some(name) if self.rng.chance(70) => {
                        text.push_str(&format!("namespace {name}\n{{\n    {ty}\n}}\n"));
                    }
                    _ => text.push_str(&ty),
                }
                // Sorted among the others, not after them.
                let letter = char::from(b'A' + self.rng.below(26) as u8);
                self.made += 1;
                let new = folder.join(format!("{letter}_zq{}.cs", self.rng.below(200)));
                self.focus.push(new.clone());
                ("new file", one(new, Some(text)))
            }
            173..=177 => ("file gone", one(path, None)),
            178..=182 => {
                let letter = char::from(b'A' + self.rng.below(26) as u8);
                let new = path.with_file_name(format!("{letter}_zq{}.cs", self.rng.below(200)));
                if texts.contains_key(&new) {
                    return None;
                }
                let mut changes = one(new, Some(text.to_string()));
                changes.insert(path, None);
                ("file renamed", changes)
            }
            183..=186 => {
                let new = path.with_file_name(format!("K_zq{}.cs", self.rng.below(200)));
                ("file copied", one(new, Some(text.to_string())))
            }
            187..=200 => ("unfinished", here(self.unfinished(&nodes)?)),
            201..=212 => self.undo(texts, &path)?,
            213..=216 => {
                let other = self.file(texts)?;
                if other == path {
                    return None;
                }
                let moved = nodes.some(&mut self.rng, |node| {
                    is_type(node.kind()) && node.parent().is_some_and(|above| !is_type(above.kind()))
                })?;
                let namespace = namespace_of(&moved);
                let ty = moved.text();
                let ty = if namespace.is_empty() {
                    ty
                } else {
                    format!("namespace {namespace} {{ {ty} }}")
                };
                let mut changes = here(nodes.without(&moved));
                changes.insert(other.clone(), Some(format!("{}\n{ty}\n", texts[&other]).into()));
                ("type moved", changes)
            }
            217..=219 => {
                let other = self.file(texts)?;
                let mut changes = here(texts[&other].to_string());
                changes.insert(other, Some(text));
                ("files exchanged", changes)
            }
            220..=223 => {
                let end = if text.contains("\r\n") {
                    text.replace("\r\n", "\n")
                } else {
                    text.replace('\n', "\r\n")
                };
                ("line ends", here(end))
            }
            230..=239 => self.same_name(&nodes, texts, &path)?,
            240..=245 => self.twice(&nodes, texts, &path)?,
            246..=252 => self.primary(&nodes, texts, &path)?,
            253..=257 => self.records(&path),
            224..=226 => ("comment", here(format!("// zq {}\n{text}", self.rng.below(1000)))),
            _ => {
                let ty = self.declared_type();
                ("type added", here(format!("{text}\n{ty}\n")))
            }
        })
    }

    fn signature(&mut self, nodes: &Nodes) -> Option<String> {
        let ty = self.written_type();
        let name = self.name();
        match self.rng.below(8) {
            0 | 1 => {
                let parameter =
                    nodes.some(&mut self.rng, |node| node.kind() == SyntaxKind::Parameter)?;
                let span = parameter.span();
                Some(match self.rng.below(4) {
                    0 => nodes.instead(span.start(), span.end(), &format!("{ty} {name}")),
                    1 => nodes.at(span.start(), "ref "),
                    2 => nodes.at(span.end(), " = default"),
                    _ => nodes.at(span.end(), &format!(", {ty} {name} = default")),
                })
            }
            2 => {
                let list = nodes.some(&mut self.rng, |node| {
                    node.kind() == SyntaxKind::ParameterList && !node.is_missing()
                })?;
                let span = list.span();
                Some(nodes.instead(span.start(), span.end(), &format!("({ty} {name})")))
            }
            3 | 4 => {
                // The type of a member.
                let member = nodes.some(&mut self.rng, |node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::MethodDeclaration
                            | SyntaxKind::PropertyDeclaration
                            | SyntaxKind::VariableDeclaration
                    )
                })?;
                let written = member.children().find(|node| {
                    !matches!(
                        node.kind(),
                        SyntaxKind::AttributeList | SyntaxKind::VariableDeclarator
                    )
                })?;
                Some(nodes.instead(written.span().start(), written.span().end(), &ty))
            }
            5 | 6 => {
                let member = nodes.some(&mut self.rng, |node| is_member(node.kind()))?;
                let modifiers = [
                    "public", "private", "internal", "protected", "static", "abstract", "virtual",
                    "override", "sealed", "readonly", "partial", "new", "const", "async", "unsafe",
                ];
                let there: Vec<_> = member
                    .child_tokens()
                    .filter(|token| modifiers.contains(&token.text()))
                    .collect();
                let modifier = *self.rng.pick(&modifiers)?;
                if let Some(token) = self.rng.pick(&there) {
                    let span = token.span();
                    let with = if self.rng.chance(40) { "" } else { modifier };
                    return Some(nodes.instead(span.start(), span.end(), with));
                }
                let first = member
                    .child_tokens()
                    .find(|token| !token.is_missing())?
                    .span()
                    .start();
                Some(nodes.at(first, &format!("{modifier} ")))
            }
            _ => {
                let ty = nodes.some(&mut self.rng, |node| is_type(node.kind()))?;
                let keyword = ty.child_tokens().find(|token| {
                    matches!(token.text(), "class" | "struct" | "interface")
                        && !token.is_missing()
                })?;
                let with = *self.rng.pick(&["class", "struct", "interface"])?;
                Some(nodes.instead(keyword.span().start(), keyword.span().end(), with))
            }
        }
    }

    fn base(&mut self, nodes: &Nodes) -> Option<String> {
        let base = self.some_type_name();
        if self.rng.chance(35) {
            let list = nodes.some(&mut self.rng, |node| node.kind() == SyntaxKind::BaseList)?;
            return Some(if self.rng.chance(50) {
                nodes.without(&list)
            } else {
                nodes.at(list.span().end(), &format!(", {base}"))
            });
        }
        let ty = nodes.some_type(&mut self.rng)?;
        if let Some(list) = ty.child_of_kind(SyntaxKind::BaseList) {
            let first = list.children().next()?;
            return Some(nodes.instead(first.span().start(), first.span().end(), &base));
        }
        let name = ty.child_token_of_kind(SyntaxKind::IdentifierToken)?;
        let end = ty
            .child_of_kind(SyntaxKind::ParameterList)
            .or_else(|| ty.child_of_kind(SyntaxKind::TypeParameterList))
            .map_or(name.span().end(), |list| list.span().end());
        Some(nodes.at(end, &format!(" : {base}")))
    }

    fn partial(
        &mut self,
        nodes: &Nodes,
        texts: &Texts,
        path: &Path,
    ) -> Option<(&'static str, Changes)> {
        let ty = nodes.some_type(&mut self.rng)?;
        let name = name_of(&ty)?;
        let keyword = ty
            .child_tokens()
            .find(|token| matches!(token.text(), "class" | "struct" | "interface" | "record"))?;
        let partial = ty.child_tokens().any(|token| token.text() == "partial");
        let mut own = nodes.text.to_string();
        if !partial {
            own.insert_str(keyword.span().start() as usize, "partial ");
        }
        let parameters = ty
            .child_of_kind(SyntaxKind::TypeParameterList)
            .map_or(String::new(), |list| list.text());
        let (member, second) = (self.member(), self.member());
        let mut part = format!(
            "partial {} {name}{parameters} {{ {member} {second} }}",
            keyword.text()
        );
        // The types around it, each partial too, and its namespace.
        for above in ty.ancestors().filter(|above| {
            is_type(above.kind()) && above.full_span() != ty.full_span()
        }) {
            let outer = name_of(&above)?;
            part = format!("partial class {outer} {{ {part} }}");
        }
        let namespace = namespace_of(&ty);
        if !namespace.is_empty() {
            part = format!("namespace {namespace} {{ {part} }}");
        }
        let other = if self.rng.chance(50) {
            self.file(texts)?
        } else {
            path.with_file_name(format!("P_zq{}.cs", self.rng.below(200)))
        };
        let mut changes = one(path.to_owned(), Some(own));
        let before = changes
            .get(&other)
            .cloned()
            .flatten()
            .or_else(|| texts.get(&other).cloned());
        let text = before.map_or(String::new(), |text| text.to_string());
        changes.insert(other, Some(format!("{text}\n{part}\n").into()));
        Some(("partial", changes))
    }

    fn rename_type(
        &mut self,
        nodes: &Nodes,
        texts: &Texts,
        path: &Path,
    ) -> Option<(&'static str, Changes)> {
        let ty = nodes.some(&mut self.rng, |node| is_type(node.kind()))?;
        let token = ty.child_token_of_kind(SyntaxKind::IdentifierToken)?;
        let old = token.text().to_owned();
        let new = if self.rng.chance(50) {
            self.name()
        } else {
            self.some_type_name()
        };
        if old.is_empty() || old == new {
            return None;
        }
        if self.rng.chance(50) {
            let text = nodes.instead(token.span().start(), token.span().end(), &new);
            return Some(("type renamed here", one(path.to_owned(), Some(text))));
        }
        let changes: Changes = texts
            .iter()
            .filter(|(_, text)| has_word(text, &old))
            .take(MOST_RENAMED)
            .map(|(path, text)| (path.clone(), Some(replace_word(text, &old, &new).into())))
            .collect();
        Some(("type renamed", changes))
    }

    fn namespace(&mut self, nodes: &Nodes) -> Option<String> {
        let other = self.rng.pick(&self.namespaces).cloned()?;
        let space = nodes.some(&mut self.rng, |node| {
            matches!(
                node.kind(),
                SyntaxKind::NamespaceDeclaration | SyntaxKind::FileScopedNamespaceDeclaration
            )
        });
        let Some(space) = space else {
            return Some(format!("{}\nnamespace {other} {{ }}\n", nodes.text));
        };
        let name = space.children().find(|part| {
            matches!(
                part.kind(),
                SyntaxKind::QualifiedName | SyntaxKind::IdentifierName
            )
        })?;
        let written = match self.rng.below(3) {
            0 => format!("{}.Zq", name.text()),
            1 => self.name(),
            _ => other,
        };
        Some(nodes.instead(name.span().start(), name.span().end(), &written))
    }

    fn attributes(&mut self, nodes: &Nodes) -> Option<String> {
        match self.rng.below(10) {
            0..=2 => {
                let list =
                    nodes.some(&mut self.rng, |node| node.kind() == SyntaxKind::AttributeList)?;
                Some(nodes.without(&list))
            }
            3 => {
                let said = *self.rng.pick(&[
                    "[assembly: System.Runtime.CompilerServices.InternalsVisibleTo(\"Two\")]",
                    "[assembly: System.Runtime.CompilerServices.InternalsVisibleTo(\"One\")]",
                    "[assembly: System.CLSCompliant(true)]",
                    "[module: System.Runtime.CompilerServices.SkipLocalsInit]",
                    "[assembly: System.Obsolete]",
                ])?;
                Some(nodes.at(nodes.top(), &format!("\n{said}\n")))
            }
            _ => {
                let member = nodes.some(&mut self.rng, |node| is_member(node.kind()))?;
                let attribute = self.attribute();
                Some(nodes.at(member.span().start(), &format!("{attribute} ")))
            }
        }
    }

    fn using_text(&mut self) -> String {
        let (name, ty) = (self.name(), self.some_type_name());
        let space = self
            .rng
            .pick(&self.namespaces)
            .cloned()
            .unwrap_or_else(|| "System".into());
        match self.rng.below(7) {
            0..=2 => format!("using {space};"),
            3 => format!("using {name} = {space}.{ty};"),
            4 => format!("using static {space}.{ty};"),
            5 => "using System.Linq;".into(),
            _ => format!("using {ty} = System.Collections.Generic.List<int>;"),
        }
    }

    fn using(&mut self, nodes: &Nodes) -> Option<String> {
        if self.rng.chance(45) {
            let gone = nodes.some(&mut self.rng, |node| {
                node.kind() == SyntaxKind::UsingDirective
            })?;
            return Some(nodes.without(&gone));
        }
        let using = self.using_text();
        Some(nodes.at(nodes.top(), &format!("\n{using}\n")))
    }

    fn global_using(&mut self, nodes: &Nodes, texts: &Texts, path: &Path) -> Option<Changes> {
        let global = nodes.some(&mut self.rng, |node| {
            node.kind() == SyntaxKind::UsingDirective && node.text().starts_with("global")
        });
        if let Some(global) = global.filter(|_| self.rng.chance(60)) {
            return Some(one(path.to_owned(), Some(nodes.without(&global))));
        }
        let holder = texts
            .iter()
            .filter(|(_, text)| text.contains("global using "))
            .map(|(path, _)| path.clone())
            .next();
        let using = self.using_text();
        if let Some(holder) = holder.filter(|_| self.rng.chance(50)) {
            let text = format!("global {using}\n{}", texts[&holder]);
            return Some(one(holder, Some(text)));
        }
        Some(one(
            path.to_owned(),
            Some(format!("global {using}\n{}", nodes.text)),
        ))
    }

    fn directive(&mut self, nodes: &Nodes) -> Option<String> {
        let condition = *self
            .rng
            .pick(&["ZQ_OFF", "NET", "!NET", "ZQ_HERE", "ZQ_TWO", "true", "false"])?;
        match self.rng.below(8) {
            0 => Some(format!("#define ZQ_HERE\n{}", nodes.text)),
            1 => Some(format!("#nullable enable\n{}", nodes.text)),
            2 => {
                // One of the directives there are goes.
                let lines: Vec<&str> = nodes.text.lines().collect();
                let directives: Vec<usize> = (0..lines.len())
                    .filter(|&at| lines[at].trim_start().starts_with('#'))
                    .collect();
                let gone = *self.rng.pick(&directives)?;
                let kept: Vec<&str> = lines
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| *at != gone)
                    .map(|(_, line)| *line)
                    .collect();
                Some(kept.join("\n"))
            }
            _ => {
                let node = nodes.some(&mut self.rng, |node| {
                    is_member(node.kind()) || is_statement(node.kind())
                })?;
                let span = node.span();
                let inside = &nodes.text[span.start() as usize..span.end() as usize];
                let other = if self.rng.chance(40) {
                    let member = self.member();
                    format!("#else\n{member}\n")
                } else {
                    String::new()
                };
                Some(nodes.instead(
                    span.start(),
                    span.end(),
                    &format!("\n#if {condition}\n{inside}\n{other}#endif\n"),
                ))
            }
        }
    }

    /// Another file an edit puts something in, there already or new, which
    /// is edited more from now on.
    fn beside(&mut self, texts: &Texts, path: &Path) -> PathBuf {
        let letter = char::from(b'A' + self.rng.below(26) as u8);
        let other = if self.rng.chance(40) {
            self.file(texts).unwrap_or_else(|| path.to_owned())
        } else {
            path.with_file_name(format!("{letter}_zq{}.cs", self.rng.below(200)))
        };
        for path in [path, other.as_path()] {
            if !self.focus.iter().any(|kept| kept == path) {
                self.focus.push(path.to_owned());
            }
        }
        other
    }

    /// A type of the name of another in its namespace, with more or fewer
    /// type parameters: a lookup meets them in the order they are written.
    fn same_name(
        &mut self,
        nodes: &Nodes,
        texts: &Texts,
        path: &Path,
    ) -> Option<(&'static str, Changes)> {
        let ty = nodes.some(&mut self.rng, |node| {
            is_type(node.kind()) && node.parent().is_some_and(|above| !is_type(above.kind()))
        })?;
        let name = name_of(&ty)?;
        let parameters = if ty.child_of_kind(SyntaxKind::TypeParameterList).is_some() {
            *self.rng.pick(&["", "<T1, T2, T3>"])?
        } else {
            *self.rng.pick(&["<T1>", "<T1, T2>"])?
        };
        let member = self.member();
        let mut text = format!("public class {name}{parameters} {{ {member} }}");
        let namespace = namespace_of(&ty);
        if !namespace.is_empty() {
            text = format!("namespace {namespace} {{ {text} }}");
        }
        let other = self.beside(texts, path);
        if other == path {
            return None;
        }
        let before = texts.get(&other).map_or("", |text| &**text);
        Some((
            "same name, other arity",
            one(other, Some(format!("{before}\n{text}\n"))),
        ))
    }

    /// A type declared once more, in another file.
    fn twice(
        &mut self,
        nodes: &Nodes,
        texts: &Texts,
        path: &Path,
    ) -> Option<(&'static str, Changes)> {
        let ty = nodes.some(&mut self.rng, |node| {
            is_type(node.kind()) && node.parent().is_some_and(|above| !is_type(above.kind()))
        })?;
        let mut text = ty.text();
        let namespace = namespace_of(&ty);
        if !namespace.is_empty() {
            text = format!("namespace {namespace} {{ {text} }}");
        }
        let other = self.beside(texts, path);
        if other == path {
            return None;
        }
        let before = texts.get(&other).map_or("", |text| &**text);
        Some((
            "type declared twice",
            one(other, Some(format!("{before}\n{text}\n"))),
        ))
    }

    /// A class with a constructor in its header, whose parameters are read by
    /// members of it, here or in another part.
    fn primary(
        &mut self,
        nodes: &Nodes,
        texts: &Texts,
        path: &Path,
    ) -> Option<(&'static str, Changes)> {
        let there = nodes.some(&mut self.rng, |node| {
            node.kind() == SyntaxKind::ClassDeclaration
                && node.child_of_kind(SyntaxKind::ParameterList).is_some()
        });
        if let Some(ty) = there.filter(|_| self.rng.chance(70)) {
            // One more member of one there is, which reads a parameter or not.
            let at = inside(&ty, &mut self.rng)?;
            let name = self.name();
            let read = *self.rng.pick(&["zqa", "zqb", "zqa + zqb.Length", "1"])?;
            let member = if self.rng.chance(30) {
                format!("System.Func<object> {name} = () => {read};")
            } else {
                format!("object {name}() => {read};")
            };
            return Some((
                "primary constructor",
                one(path.to_owned(), Some(nodes.at(at, &format!(" {member} ")))),
            ));
        }
        let (name, base, member) = (self.name(), self.some_type_name(), self.member());
        let base = if self.rng.chance(40) {
            format!(" : {base}")
        } else {
            String::new()
        };
        let text = format!(
            "{}\npartial class {name}(int zqa, string zqb){base} {{ int F() => zqa; {member} }}\n",
            nodes.text
        );
        let mut changes = one(path.to_owned(), Some(text));
        let other = self.beside(texts, path);
        if other != path {
            let before = texts.get(&other).map_or("", |text| &**text);
            let text = format!("{before}\npartial class {name} {{ object G() => zqb; }}\n");
            changes.insert(other, Some(text.into()));
        }
        Some(("primary constructor", changes))
    }

    /// A record and one derived from it, in a file each.
    fn records(&mut self, path: &Path) -> (&'static str, Changes) {
        let (number, ty) = (self.rng.below(200), self.written_type());
        let (of, derived) = (
            path.with_file_name(format!("B_zq{number}.cs")),
            path.with_file_name(format!("R_zq{number}.cs")),
        );
        let first = *self.rng.pick(&["int Zq1", "int Zq1, string Zq2", "long Zq1"]).expect("some");
        let more = *self.rng.pick(&["", " public int Zq3;", " public sealed override string ToString() => null;"]).expect("some");
        self.focus.extend([of.clone(), derived.clone()]);
        let mut changes = one(
            of,
            Some(format!("public record ZqBase{number}({first}) {{{more} }}")),
        );
        changes.insert(
            derived,
            Some(
                format!("public record ZqDerived{number}(int Zq1, {ty} Zq3) : ZqBase{number}(Zq1);")
                    .into(),
            ),
        );
        ("records", changes)
    }

    /// What a file alone does not decide.
    fn whole(&mut self, nodes: &Nodes) -> Option<String> {
        let (name, ty, base) = (self.name(), self.written_type(), self.some_type_name());
        let value = self.expression();
        let declared = match self.rng.below(9) {
            0 => format!("public record {name}(int Zq1, {ty} Zq2);"),
            1 => format!("public record {name} : {base} {{ public {ty} Zq3 {{ get; init; }} }}"),
            2 => format!("public record {name}(int Zq5) : {base}(Zq5) {{ }}"),
            3 => format!("public record struct {name}({ty} Zq1);"),
            4 => format!("public class {name}(int zq, {ty} other) {{ int F() => zq; }}"),
            5 => format!(
                "public static class {name} {{ extension({base} it) {{ public int Zq4 => 1; public {ty} Zq6() => default; }} }}"
            ),
            6 => format!("public static class {name} {{ extension({base}) {{ public static int Zq7 => 1; }} }}"),
            7 => {
                let block = nodes.some(&mut self.rng, |node| node.kind() == SyntaxKind::Block)?;
                let at = block
                    .child_token_of_kind(SyntaxKind::OpenBraceToken)?
                    .span()
                    .end();
                self.made += 1;
                return Some(nodes.at(at, &format!(" _ = new {{ N{} = {value} }}; ", self.made)));
            }
            _ => {
                return Some(nodes.at(nodes.top(), &format!("\n_ = {value};\n")));
            }
        };
        Some(format!("{}\n{declared}\n", nodes.text))
    }

    fn unfinished(&mut self, nodes: &Nodes) -> Option<String> {
        let tokens: Vec<_> = nodes
            .root
            .descendant_tokens()
            .filter(|token| !token.is_missing() && !token.span().is_empty())
            .collect();
        let at = self.rng.below(tokens.len());
        let token = tokens.get(at)?;
        let span = token.span();
        Some(match self.rng.below(9) {
            0..=2 => nodes.instead(span.start(), span.end(), ""),
            3 => {
                let last = tokens[(at + self.rng.below(5)).min(tokens.len() - 1)].span();
                nodes.instead(span.start(), last.end(), "")
            }
            4 | 5 => {
                let stray = *self.rng.pick(&[
                    "{", "}", "(", ")", "\"", "/*", "'", ";", "<", "[", ".", "class ", "public ",
                    "namespace ", "new ", "=>", "#if X\n", "record ",
                ])?;
                nodes.at(span.start(), stray)
            }
            6 => nodes.text[..span.start() as usize].to_owned(),
            7 => {
                let name = self.name();
                nodes.at(span.end(), &format!(" {name}."))
            }
            _ => {
                let ty = nodes.some_type(&mut self.rng)?;
                let inner = inside(&ty, &mut self.rng)?;
                let start = *self.rng.pick(&[
                    "public ",
                    "public void Zq1(",
                    "public int Zq2 {",
                    "[System.Obsolete(",
                    "int Zq3 = new ",
                    "void Zq4() { var x = this.",
                    "class Zq5 : ",
                    "public Zq6 ",
                ])?;
                nodes.at(inner, &format!("\n{start}\n"))
            }
        })
    }

    fn undo(&mut self, texts: &Texts, path: &Path) -> Option<(&'static str, Changes)> {
        let back = 1 + self.rng.below(self.states.len().max(1));
        let earlier = self.states.get(self.states.len().checked_sub(back)?)?;
        if self.rng.chance(50) {
            let text = earlier.get(path)?.clone();
            return Some(("one file undone", BTreeMap::from([(path.to_owned(), Some(text))])));
        }
        let mut changes = Changes::new();
        for (path, text) in earlier {
            if texts.get(path) != Some(text) {
                changes.insert(path.clone(), Some(text.clone()));
            }
        }
        for path in texts.keys() {
            if !earlier.contains_key(path) {
                changes.insert(path.clone(), None);
            }
        }
        Some(("all undone", changes))
    }
}

fn one(path: PathBuf, text: Option<String>) -> Changes {
    BTreeMap::from([(path, text.map(Arc::from))])
}

fn differs(texts: &Texts, changes: &Changes) -> bool {
    changes
        .iter()
        .any(|(path, text)| texts.get(path) != text.as_ref())
}

pub fn apply(texts: &mut Texts, changes: &Changes) {
    for (path, text) in changes {
        match text {
            Some(text) => {
                texts.insert(path.clone(), text.clone());
            }
            None => {
                texts.remove(path);
            }
        }
    }
}
