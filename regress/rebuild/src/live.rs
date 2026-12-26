//! A session as an editor has it: files on disk and in buffers, questions from
//! several threads while the project is compiled and saved.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustlyn_ide::Session;
use rustlyn_ide::generators::Generators;
use rustlyn_syntax::{SyntaxKind, parse};
use rustlyn_text::SourceText;

use crate::compare::{Look, compare, without_known};
use crate::edits::{Editor, apply};
use crate::shrink::caught;
use crate::world::{Rng, Texts, World, Writes};
use crate::Arguments;

const ASKING: usize = 6;
const QUESTIONS: usize = 60;
/// A compile of a small project that takes longer than this hangs.
const HANGS: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
struct Question {
    path: PathBuf,
    at: u32,
    what: usize,
}

fn answer(session: &Session, question: &Question) -> String {
    let (path, at) = (&question.path, question.at);
    rustlyn_ide::deep(|| match question.what {
        0 => format!("{:?}", session.definition(path, at)),
        1 => format!("{:?}", session.describe(path, at, None)),
        2 => format!("{:?}", session.references(path, at, None)),
        3 => {
            let Ok(list) = session.completions(path, at, None) else {
                return "none".into();
            };
            let mut items: Vec<String> = list
                .items
                .into_iter()
                .map(|mut item| {
                    item.symbol = None;
                    // Which of the overloads of a method is shown varies from
                    // one question to the next, with nothing edited.
                    item.detail.clear();
                    format!("{item:?}")
                })
                .collect();
            items.sort();
            items.join("\n")
        }
        // Those of declaring are lost by a snapshot: written down already.
        _ => format!(
            "{:?}",
            session.diagnostics(path, None).map(|mut found| {
                found
                    .items
                    .retain(|one| one.code != "CS0101" && one.code != "CS0102");
                found
            })
        ),
    })
}

/// Whether a question has another answer each time, with nothing going on.
fn varies(session: &Session, question: &Question) -> bool {
    let first = answer(session, question);
    (0..24).any(|_| answer(session, question) != first)
}

/// The lines only one of two answers has.
fn apart(one: &str, other: &str) -> String {
    let only = |a: &str, b: &str| -> Vec<String> {
        a.lines()
            .filter(|line| !b.lines().any(|known| known == *line))
            .take(6)
            .map(|line| line.chars().take(400).collect())
            .collect()
    };
    format!(
        "only here {:#?}\n  only there {:#?}",
        only(one, other),
        only(other, one)
    )
}

fn questions(rng: &mut Rng, texts: &Texts) -> Vec<Question> {
    let paths: Vec<&PathBuf> = texts.keys().collect();
    let mut out = Vec::new();
    while out.len() < QUESTIONS {
        let path = (*rng.pick(&paths).expect("files")).clone();
        let text = &texts[&path];
        let tree = parse(SourceText::new("asked", &**text));
        let names: Vec<u32> = tree
            .root()
            .descendant_tokens()
            .filter(|token| token.kind() == SyntaxKind::IdentifierToken && !token.is_missing())
            .map(|token| token.span().start())
            .collect();
        let Some(&start) = rng.pick(&names) else {
            continue;
        };
        // The session counts in UTF-16.
        let at = text[..start as usize].encode_utf16().count() as u32;
        let what = rng.below(5);
        out.push(Question { path, at, what });
    }
    out
}

fn write(texts: &Texts, paths: impl Iterator<Item = PathBuf>) {
    for path in paths {
        match texts.get(&path) {
            Some(text) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).expect("a folder");
                }
                std::fs::write(&path, &**text).expect("written");
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

pub fn run(arguments: &Arguments) -> usize {
    let seed = arguments.number("seed", 1) as u64;
    let edits = arguments.number("edits", 100);
    let until = Instant::now() + Duration::from_secs(60 * arguments.number("minutes", 600) as u64);
    let folder = arguments.path("folder").join(format!("live-{seed}"));
    let (mut world, given) = World::of_response_file(&arguments.path("rsp"));
    let symbols = world.project.symbols.clone();
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("the folder");
    let folder = std::path::absolute(&folder).expect("a path");
    let mut texts: Texts = given
        .into_iter()
        .map(|(path, text)| {
            let relative = path.strip_prefix(&world.root).unwrap_or(&path).to_owned();
            (folder.join(relative), text)
        })
        .collect();
    write(&texts, texts.keys().cloned());
    world.root = folder.clone();
    let cache = folder.join("cache");
    let open = |generating: bool| {
        let session = Session::new(&folder, Some(cache.clone()), symbols.clone());
        let generators = if generating {
            world_generators()
        } else {
            Generators::none()
        };
        session.set_generators(generators);
        session
    };
    let generating = seed % 2 == 1;
    let mut session = open(generating);
    let list = |texts: &Texts| -> Vec<PathBuf> { texts.keys().cloned().collect() };
    session.compile(&list(&texts));
    let mut rng = Rng::new(seed ^ 0x6c69_7665);
    let mut editor = Editor::new(seed, &texts);
    println!("seed {seed}, {} files, generating {generating}", texts.len());

    let beating = AtomicU64::new(0);
    let started = Instant::now();
    let (mut failed, mut asked, mut meanwhile, mut reopened, mut round) = (0, 0, 0, 0, 0);
    let mut varying = 0;
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                let last = Duration::from_secs(beating.load(Ordering::Relaxed));
                if started.elapsed().saturating_sub(last) > HANGS {
                    println!("FAIL hangs, seed {seed}");
                    println!("FAILED");
                    std::process::exit(3);
                }
            }
        });
        while round < edits && Instant::now() < until {
            round += 1;
            beating.store(started.elapsed().as_secs(), Ordering::Relaxed);
            editor.remember(&texts);
            let project = session.semantic().expect("compiled").project().clone();
            let (kind, changes) = editor.edit(&project, &texts);
            let mut now = texts.clone();
            apply(&mut now, &changes);
            // Of files the edit leaves alone: the text asked about is one.
            let unedited: Texts = now
                .iter()
                .filter(|(path, _)| !changes.contains_key(*path))
                .map(|(path, text)| (path.clone(), text.clone()))
                .collect();
            if unedited.is_empty() {
                continue;
            }
            let questions = questions(&mut rng, &unedited);
            let before: Vec<String> = questions.iter().map(|one| answer(&session, one)).collect();
            let in_buffer = rng.chance(30);
            for (path, text) in &changes {
                match text {
                    Some(text) if in_buffer => {
                        session.open_text(path, text);
                        let _ = session.set_text(path, text);
                    }
                    _ => session.close(path),
                }
            }
            write(&now, changes.keys().cloned());
            let compiling = AtomicBool::new(true);
            let next = AtomicUsize::new(0);
            let (session_here, questions_here) = (&session, &questions);
            let given: Result<Vec<(usize, String)>, String> = caught(|| {
                std::thread::scope(|scope| {
                    let asking: Vec<_> = (0..ASKING)
                        .map(|_| {
                            scope.spawn(|| {
                                let mut own = Vec::new();
                                while compiling.load(Ordering::Relaxed) {
                                    let at = next.fetch_add(1, Ordering::Relaxed) % QUESTIONS;
                                    own.push((at, answer(session_here, &questions_here[at])));
                                }
                                own
                            })
                        })
                        .collect();
                    let compiled = caught(|| {
                        session_here.compile(&list(&now));
                        if round % 4 == 0 {
                            session_here.save_compilation().expect("saved");
                        }
                    });
                    compiling.store(false, Ordering::Relaxed);
                    let mut all = Vec::new();
                    for thread in asking {
                        match thread.join() {
                            Ok(own) => all.extend(own),
                            Err(panic) => std::panic::resume_unwind(panic),
                        }
                    }
                    if let Err(message) = compiled {
                        panic!("compile: {message}");
                    }
                    all
                })
            });
            let given = match given {
                Ok(given) => given,
                Err(message) => {
                    failed += 1;
                    println!("FAIL round {round} ({kind}): panicked: {message}");
                    session = open(generating);
                    session.compile(&list(&now));
                    texts = now;
                    continue;
                }
            };
            let after: Vec<String> = questions.iter().map(|one| answer(&session, one)).collect();
            asked += questions.len() * 2;
            meanwhile += given.len();
            let mut wrong = 0;
            for (at, said) in &given {
                if *said != before[*at] && *said != after[*at] {
                    if varies(&session, &questions[*at]) {
                        varying += 1;
                        continue;
                    }
                    wrong += 1;
                    if wrong == 1 {
                        println!(
                            "FAIL round {round} ({kind}): neither the answer before nor after: {:?}\n  to before: {}\n  to after: {}",
                            questions[*at],
                            apart(said, &before[*at]),
                            apart(said, &after[*at])
                        );
                    }
                }
            }
            failed += usize::from(wrong > 0);

            if let Some(semantic) = session.semantic() {
                world.project = semantic.project().clone();
                world.references = world
                    .project
                    .references
                    .iter()
                    .filter_map(|path| {
                        Some((path.clone(), std::sync::Arc::from(std::fs::read(path).ok()?)))
                    })
                    .collect();
                let look = Look {
                    paths: changes
                        .keys()
                        .chain(questions.iter().map(|one| &one.path))
                        .filter(|path| now.contains_key(*path))
                        .cloned()
                        .collect(),
                    everything: round % 10 == 0,
                    asked: Vec::new(),
                    seed: 1,
                    questions: 0,
                    only: None,
                };
                let found = caught(|| {
                    let whole = world.build_like(&semantic, &now);
                    compare(&world, &semantic, &whole, &look)
                });
                let found = found.unwrap_or_else(|message| vec![crate::panicked(&message)]);
                for one in without_known(found, reopened > 0).0 {
                    failed += 1;
                    println!(
                        "FAIL round {round} ({kind}): {}\n  made {:.900?}\n  whole {:.900?}",
                        one.sign,
                        one.made.first(),
                        one.whole.first()
                    );
                }
            }
            if round % 8 == 0 {
                // Another run of the editor, over what this one saved.
                session.save_compilation().expect("saved");
                let other = open(generating);
                let read = other.load_compilation().is_some();
                let there: Vec<String> = questions.iter().map(|one| answer(&other, one)).collect();
                let differing = (0..there.len())
                    .filter(|&at| there[at] != after[at] && !varies(&other, &questions[at]))
                    .count();
                if !read || differing > 0 {
                    failed += 1;
                    println!("FAIL round {round}: opened again: read {read}, {differing} answers differ");
                    if let Some(at) = (0..there.len()).find(|&at| there[at] != after[at]) {
                        println!("  {:?}\n  {}", questions[at], apart(&there[at], &after[at]));
                    }
                }
                write(&now, now.keys().cloned().filter(|path| session.document(path).is_some()));
                session = other;
                reopened += 1;
            }
            texts = now;
        }
        over.store(true, Ordering::Relaxed);
    });
    println!(
        "{round} edits, {asked} questions while nothing happened, {meanwhile} while compiling, {reopened} times opened again, {varying} answers that vary by themselves, {failed} failures"
    );
    let _ = std::fs::remove_dir_all(&folder);
    failed
}

fn world_generators() -> Generators {
    let mut world = World::new(PathBuf::from("/p"), Vec::new(), String::new(), false, Vec::new());
    world.writes = Writes::Declarations;
    world.generators()
}
