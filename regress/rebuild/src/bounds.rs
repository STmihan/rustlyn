//! The limits: how many files are taken in at once, how many empty records the
//! table may have, a project of nothing and one of a single file.

use std::path::PathBuf;
use std::sync::Arc;

use rustlyn_ide::semantic::Semantic;

use crate::compare::{Look, compare};
use crate::shrink::{caught, holds, reread};
use crate::world::{Texts, World, edited_files, framework};

const FILES: usize = 1200;
/// `MOST_FILES` of the splice, and `MOST_EDITED` of the editor.
const LIMIT: usize = 400;

struct Checks {
    world: World,
    failed: usize,
}

fn path(at: usize) -> PathBuf {
    PathBuf::from(format!("/p/{:02}/C{at}.cs", at % 20))
}

fn text(at: usize, more: &str) -> Arc<str> {
    let other = (at * 7 + 1) % FILES;
    let base = if at % 3 == 0 && at > 0 {
        format!(" : N{}.C{}", (at - 1) % 20, at - 1)
    } else {
        String::new()
    };
    Arc::from(format!(
        "namespace N{} {{ public class C{at}{base} {{ public int F{at}; public int M(N{}.C{other} o) {{ return o.F{other}; }} {more} }} }}",
        at % 20,
        other % 20,
    ))
}

fn project() -> Texts {
    (0..FILES).map(|at| (path(at), text(at, ""))).collect()
}

impl Checks {
    /// Compares, and says whether it was compiled as `whole` says.
    fn check(&mut self, what: &str, texts: &Texts, before: &Semantic, whole: Option<bool>) -> Semantic {
        let made = self.world.build(texts, Some(before));
        let taken = edited_files(&made);
        let as_said = whole.is_none_or(|whole| taken.is_none() == whole);
        let look = Look {
            paths: texts.keys().cloned().collect(),
            everything: true,
            asked: texts.keys().take(2).cloned().collect(),
            seed: 1,
            questions: 6,
            only: None,
        };
        let world = &self.world;
        let mut wrong: Vec<String> = Vec::new();
        for (from, made) in [("", Some(&made)), ("read back: ", reread(&made).as_ref())] {
            let Some(made) = made else {
                wrong.push("does not read back".into());
                continue;
            };
            wrong.extend(holds(world, made, texts).map(|one| format!("{from}{one:?}")));
            let like = world.build_like(made, texts);
            wrong.extend(
                compare(world, made, &like, &look)
                    .into_iter()
                    .map(|one| format!("{from}{one:?}").chars().take(1500).collect()),
            );
        }
        let good = wrong.is_empty() && as_said;
        self.failed += usize::from(!good);
        println!(
            "{} {what}: {} files, taken in {taken:?}, {} symbols{}",
            if good { "ok  " } else { "FAIL" },
            texts.len(),
            made.compilation().symbols().len(),
            if as_said { "" } else { " (not compiled the way expected)" }
        );
        for one in wrong {
            println!("     {one}");
        }
        made
    }
}

pub fn run() -> usize {
    match caught(all) {
        Ok(failed) => failed,
        Err(message) => {
            println!("FAIL panicked: {message}");
            1
        }
    }
}

fn all() -> usize {
    let world = World::new(
        PathBuf::from("/p"),
        Vec::new(),
        "preview".into(),
        false,
        framework(),
    );
    let mut checks = Checks { world, failed: 0 };
    let start = project();
    let first = checks.world.build(&start, None);

    for count in [1, LIMIT - 1, LIMIT, LIMIT + 1] {
        let whole = Some(count > LIMIT);
        let mut texts = start.clone();
        for at in 0..count {
            texts.insert(path(at), text(at, "public string Added;"));
        }
        let made = checks.check(&format!("{count} with a field more"), &texts, &first, whole);
        // Two such edits may leave too many empty records.
        checks.check(&format!("{count} back again"), &start, &made, None);

        let mut texts = start.clone();
        for at in 0..count {
            let inside = text(at, "").replace("return ", "return 1 + ");
            texts.insert(path(at), Arc::from(inside));
        }
        checks.check(&format!("{count} edited in a body"), &texts, &first, whole);

        let mut texts = start.clone();
        for at in 0..count {
            texts.insert(
                PathBuf::from(format!("/p/00/A{at}.cs")),
                Arc::from(format!("namespace N0 {{ partial class New {{ C0 _f{at}; }} class New{at} : New {{ }} }}")),
            );
        }
        let made = checks.check(&format!("{count} more"), &texts, &first, whole);
        checks.check(&format!("{count} gone"), &start, &made, whole);

        let mut texts = start.clone();
        for at in 0..count {
            if at % 2 == 0 {
                texts.remove(&path(at));
            } else {
                texts.insert(path(at), text(at, "public long Added { get; set; }"));
            }
        }
        checks.check(&format!("{count} edited or gone"), &texts, &first, whole);
    }

    // Other parts of the edited types count as well.
    for parts in [1, 2, 3] {
        let mut texts = start.clone();
        for part in 0..parts {
            texts.insert(
                PathBuf::from(format!("/p/00/Part{part}.cs")),
                Arc::from(format!("namespace N0 {{ partial class Parts {{ int _p{part}; }} }}")),
            );
        }
        let before = checks.world.build(&texts, None);
        for at in 0..LIMIT - 2 {
            texts.insert(path(at + 20), text(at + 20, "public string Added;"));
        }
        texts.insert(
            PathBuf::from("/p/00/Part0.cs"),
            Arc::from("namespace N0 { partial class Parts { int _p0; int _more; } }"),
        );
        let count = LIMIT - 2 + parts;
        checks.check(
            &format!("{count} with the other parts"),
            &texts,
            &before,
            Some(count > LIMIT),
        );
    }

    // Empty records pile up until the table is made anew.
    let one = |round: usize| -> Texts {
        let members: String = (0..300)
            .map(|at| format!("public int F{at}_{round}; public void M{at}(int a) {{ F{at}_{round}++; }} "))
            .collect();
        Texts::from([(
            PathBuf::from("/p/One.cs"),
            Arc::from(format!("class One {{ {members} }}")),
        )])
    };
    let mut made = checks.world.build(&one(0), None);
    let mut anew = 0;
    for round in 1..=24 {
        made = checks.check(&format!("one file, round {round}"), &one(round), &made, None);
        anew += usize::from(edited_files(&made).is_none());
    }
    println!("{} one file: made anew {anew} times in 24", if anew > 0 { "ok  " } else { "FAIL" });
    checks.failed += usize::from(anew == 0 && !cfg!(feature = "before"));

    let mut made = checks.world.build(&start, None);
    let mut anew = 0;
    for round in 1..=30 {
        let mut texts = start.clone();
        for at in 0..LIMIT {
            texts.insert(path(at), text(at, &format!("public string Added{round};")));
        }
        made = checks.check(&format!("{LIMIT} files, round {round}"), &texts, &made, None);
        anew += usize::from(edited_files(&made).is_none());
        if anew > 1 {
            break;
        }
    }
    println!("{} many files: made anew {anew} times", if anew > 0 { "ok  " } else { "FAIL" });
    checks.failed += usize::from(anew == 0 && !cfg!(feature = "before"));

    // From nothing to something and back.
    for references in [true, false] {
        if !references {
            checks.world.references.clear();
            checks.world.project.references.clear();
        }
        let named = if references { "" } else { ", no references" };
        let empty = Texts::new();
        let single = one(0);
        let blank = Texts::from([(PathBuf::from("/p/One.cs"), Arc::from(""))]);
        let nothing = checks.world.build(&empty, None);
        let made = checks.check(&format!("nothing again{named}"), &empty, &nothing, None);
        let made = checks.check(&format!("a first file{named}"), &single, &made, None);
        let made = checks.check(&format!("it emptied{named}"), &blank, &made, None);
        let made = checks.check(&format!("it gone{named}"), &empty, &made, None);
        let made = checks.check(&format!("it back{named}"), &single, &made, None);
        let mut made = checks.check(&format!("it edited{named}"), &one(1), &made, None);
        for round in 0..12 {
            let texts = if round % 2 == 0 { empty.clone() } else { one(round) };
            made = checks.check(&format!("there and gone {round}{named}"), &texts, &made, None);
        }
    }
    checks.failed
}
