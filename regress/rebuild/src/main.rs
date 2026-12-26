//! Checks that a compilation made of the last one by taking in the files that
//! changed is what compiling the same files from nothing gives.
//!
//! ```text
//! rebuild chain  (--rsp FILE | --root DIR) --seed N [--edits N] [--minutes N]
//!                [--full N] [--files N] [--plain] [--strict] [--shrink SECONDS] --out DIR
//! rebuild replay --case DIR [--rsp FILE] [--shrink SECONDS --out DIR]
//! rebuild count  (--rsp FILE | --root DIR)
//! rebuild asked  --case DIR
//! rebuild bounds
//! rebuild live   --rsp FILE --seed N [--edits N] [--minutes N] --folder DIR
//! ```
//!
//! `chain` makes random edits one after another. Each failure is made again
//! from its chain, cut down, and written to `--out`; `replay` runs it again.

mod bounds;
mod compare;
mod edits;
mod live;
mod shrink;
mod world;

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use compare::{Difference, Look, compare};
use edits::{Changes, Editor, apply, has_word, type_names};
use shrink::{Case, Step, caught, generated, holds, panicked, reread, save};
use world::{Rng, Texts, World, Writes, edited_files, parallel};

pub static LAST_PANIC: Mutex<String> = Mutex::new(String::new());

/// The most files looked at after an edit, besides those edited.
const MOST_AFFECTED: usize = 24;
/// How often the same kind of failure is cut down.
const CUT_DOWN: usize = 2;
/// How often a question is asked again to see whether its answer varies.
const SAME_AGAIN: usize = 12;
/// An edit that has the project compiled whole is taken back so many times in
/// a row before one is left in, which ends the chain.
const TAKEN_BACK: usize = 12;

pub struct Arguments(HashMap<String, String>);

impl Arguments {
    fn read() -> (String, Self) {
        let mut words = std::env::args().skip(1);
        let command = words.next().unwrap_or_default();
        let words: Vec<String> = words.collect();
        let mut named = HashMap::new();
        let mut at = 0;
        while at < words.len() {
            let name = words[at].trim_start_matches("--").to_owned();
            let value = words.get(at + 1).filter(|next| !next.starts_with("--"));
            at += 1 + usize::from(value.is_some());
            named.insert(name, value.cloned().unwrap_or_default());
        }
        (command, Self(named))
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn number(&self, name: &str, otherwise: usize) -> usize {
        self.text(name)
            .map_or(otherwise, |text| text.parse().expect("a number"))
    }

    pub fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(
            self.text(name)
                .unwrap_or_else(|| panic!("--{name} is needed")),
        )
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map_or(String::new(), |at| {
            format!("{}:{}", at.file().replace('\\', "/"), at.line())
        });
        if let Ok(mut last) = LAST_PANIC.lock() {
            *last = place;
        }
    }));
    let (command, arguments) = Arguments::read();
    let failed = caught(|| match command.as_str() {
        "chain" => chain(&arguments),
        "replay" => replay(&arguments),
        "count" => count(&arguments),
        "asked" => asked(&arguments),
        "bounds" => bounds::run(),
        "live" => live::run(&arguments),
        _ => {
            eprintln!("chain, replay, count, bounds or live");
            std::process::exit(2);
        }
    });
    let failed = failed.unwrap_or_else(|message| {
        println!("panicked: {message}");
        1
    });
    println!("{}", if failed == 0 { "PASSED" } else { "FAILED" });
    std::process::exit(i32::from(failed != 0));
}

/// Who derives from whom, asked first and asked after the diagnostics, of the
/// files a case starts with.
fn asked(arguments: &Arguments) -> usize {
    let (world, case) = shrink::load(&arguments.path("case"), world::framework());
    let paths: Vec<PathBuf> = case.base.keys().cloned().collect();
    let (first, second) = (world.build(&case.base, None), world.build(&case.base, None));
    let before = compare::derivation(&world, &first);
    let errors = compare::diagnostics(&world, &second, &paths);
    let after = compare::derivation(&world, &second);
    println!("diagnostics: {errors:?}");
    println!("asked first: {before:#?}");
    println!("asked after the diagnostics: {after:#?}");
    usize::from(before != after)
}

fn given(arguments: &Arguments) -> (World, Texts) {
    match arguments.text("root") {
        Some(root) => World::discover(
            Path::new(root),
            arguments.text("moved").and_then(|moved| moved.split_once('=')),
        ),
        None => World::of_response_file(&arguments.path("rsp")),
    }
}

/// How many errors there are of each number, before anything is edited.
fn count(arguments: &Arguments) -> usize {
    let (world, texts) = given(arguments);
    let started = Instant::now();
    let whole = world.build(&texts, None);
    let built = started.elapsed();
    let paths: Vec<PathBuf> = texts.keys().cloned().collect();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, lines) in compare::diagnostics(&world, &whole, &paths) {
        for line in lines.iter().filter(|line| line.contains(" Error ")) {
            *counts
                .entry(line.split(' ').next().unwrap_or("").to_owned())
                .or_default() += 1;
        }
    }
    println!(
        "{} files, {} references, {} assemblies, {} symbols, compiled in {built:?}, all in {:?}",
        texts.len(),
        world.references.len(),
        world.project.assemblies.len(),
        whole.compilation().symbols().len(),
        started.elapsed()
    );
    println!("{} errors: {counts:?}", counts.values().sum::<usize>());
    0
}

fn replay(arguments: &Arguments) -> usize {
    let references = match arguments.text("rsp") {
        Some(rsp) => World::of_response_file(Path::new(rsp)).0.references,
        None => world::framework(),
    };
    let folder = arguments.path("case");
    let (world, case) = shrink::load(&folder, references);
    println!("compiled whole: {} of {} steps", case.whole_compiles(&world), case.steps.len());
    let found = case.run(&world);
    for one in &found {
        println!("## {}", one.sign);
        for (title, lines) in [("only as edited", &one.made), ("only from nothing", &one.whole)] {
            println!("{title}: {}", lines.len());
            for line in lines.iter().take(12) {
                println!("    {}", line.chars().take(1500).collect::<String>());
            }
        }
    }
    if let (Some(seconds), Some(first)) = (arguments.text("shrink"), found.first()) {
        let until = Instant::now() + Duration::from_secs(seconds.parse().expect("seconds"));
        if let Some((less, found)) = shrink::shrink(&world, &case, first, until) {
            save(&world, &less, &found, "cut down again", &arguments.path("out"));
        }
    }
    found.len()
}

/// What came of the edits of one kind.
#[derive(Default)]
struct Tally {
    made: usize,
    /// Declared again by file.
    spliced: usize,
    /// Nothing declared but moved.
    moved: usize,
    whole: usize,
    differed: usize,
}

struct Run<'a> {
    world: &'a World,
    out: PathBuf,
    shrinking: Duration,
    log: std::fs::File,
    known: BTreeMap<String, usize>,
    flaky: BTreeMap<String, usize>,
    saved: usize,
    note: String,
}

impl Run<'_> {
    fn say(&mut self, text: &str) {
        let _ = writeln!(self.log, "{text}");
        let _ = self.log.flush();
    }

    /// Counts a failure, and cuts it down where it is new.
    fn failed(&mut self, case: &Case, one: &Difference, at: usize, kind: &str) {
        let sign = if case.own_order {
            format!("order: {}", one.sign)
        } else {
            one.sign.clone()
        };
        // Compiled twice from nothing, does it differ from itself?
        let mut texts = case.base.clone();
        for step in &case.steps {
            apply(&mut texts, &step.changes);
        }
        let world = self.world;
        let twice = caught(|| {
            let (first, second) = (world.build(&texts, None), world.build(&texts, None));
            let mut found = compare(world, &first, &second, &case.look);
            // Some lists are in the order of a hash map, which is another
            // each time: one more question shows it as well as one more
            // compile.
            if one.what == "answers" {
                let mut look = case.look.clone();
                look.only = Some("answers");
                look.asked = one.paths.clone();
                for _ in 0..SAME_AGAIN {
                    found.extend(compare(world, &first, &second, &look));
                }
            }
            found
        });
        if twice.is_ok_and(|found| found.iter().any(|other| other.what == one.what)) {
            *self.flaky.entry(sign.clone()).or_default() += 1;
            self.say(&format!("edit {at} ({kind}): varies by itself: {sign}"));
            return;
        }
        let count = self.known.entry(sign.clone()).or_default();
        *count += 1;
        let count = *count;
        println!("edit {at} ({kind}): {sign}");
        self.say(&format!("edit {at} ({kind}): {sign}"));
        for line in one.made.iter().take(3) {
            self.say(&format!("    made:  {}", line.chars().take(600).collect::<String>()));
        }
        for line in one.whole.iter().take(3) {
            self.say(&format!("    whole: {}", line.chars().take(600).collect::<String>()));
        }
        if count > CUT_DOWN || self.saved > 40 {
            return;
        }
        self.saved += 1;
        let folder = self.out.join(format!("failure-{:02}", self.saved));
        let started = Instant::now();
        let until = started + self.shrinking;
        let note = format!("{}\nedit {at} ({kind}): {sign}", self.note);
        match shrink::shrink(world, case, one, until) {
            Some((less, found)) => {
                self.say(&format!(
                    "    cut down to {} steps, {} files at the start, in {:?}: {}",
                    less.steps.len(),
                    less.base.len(),
                    started.elapsed(),
                    folder.display()
                ));
                save(world, &less, &found, &note, &folder);
            }
            None => {
                self.say("    not seen again from its chain");
                let note = format!("{note}\nnot seen again from its chain");
                save(world, case, std::slice::from_ref(one), &note, &folder);
            }
        }
    }
}

/// The edited files there still are, and those that name a type of theirs.
fn affected(
    rng: &mut Rng,
    before: &Texts,
    after: &Texts,
    changes: &Changes,
    most: usize,
) -> Vec<PathBuf> {
    let mut names: Vec<String> = Vec::new();
    for path in changes.keys().take(12) {
        for texts in [before, after] {
            if let Some(text) = texts.get(path) {
                names.extend(type_names(text));
            }
        }
    }
    names.sort();
    names.dedup();
    names.truncate(40);
    let all: Vec<&PathBuf> = after.keys().collect();
    let naming = parallel(&all, |path| {
        !changes.contains_key(*path) && names.iter().any(|name| has_word(&after[*path], name))
    });
    let mut others: Vec<&PathBuf> = all
        .iter()
        .zip(naming)
        .filter(|(_, names)| *names)
        .map(|(path, _)| *path)
        .collect();
    while others.len() > most {
        let at = rng.below(others.len());
        others.swap_remove(at);
    }
    let mut paths: Vec<PathBuf> = changes
        .keys()
        .filter(|path| after.contains_key(*path))
        .take(60)
        .cloned()
        .collect();
    paths.extend(others.into_iter().cloned());
    paths
}

fn chain(arguments: &Arguments) -> usize {
    let seed = arguments.number("seed", 1) as u64;
    let mut rng = Rng::new(seed.wrapping_mul(0x5851_f42d_4c95_7f2d));
    let (mut world, mut texts) = given(arguments);
    let large = arguments.text("root").is_some();
    let strict = arguments.text("strict").is_some();
    let mut written: BTreeMap<String, usize> = BTreeMap::new();
    let keep = arguments.number("files", usize::MAX);
    while texts.len() > keep {
        let paths: Vec<PathBuf> = texts.keys().cloned().collect();
        texts.remove(&paths[rng.below(paths.len())]);
    }
    if arguments.text("plain").is_none() {
        if !large && rng.chance(50) {
            world.split(&texts, &mut rng);
        }
        world.writes = match rng.below(20) {
            0..=8 => Writes::Nothing,
            9..=18 => Writes::Declarations,
            _ if large => Writes::Declarations,
            _ => Writes::Bodies,
        };
        if !large && rng.chance(8) {
            world.project.generated = "global using global::System.Text;".into();
        }
    }
    let most = if large { MOST_AFFECTED / 2 } else { MOST_AFFECTED };
    let edits = arguments.number("edits", 100);
    let full = arguments.number("full", 10);
    let until = Instant::now() + Duration::from_secs(60 * arguments.number("minutes", 600) as u64);
    let out = arguments.path("out");
    std::fs::create_dir_all(&out).expect("the folder for what is found");
    let note = format!(
        "seed {seed}, {} files, {} references, writes {:?}, assemblies {}",
        texts.len(),
        world.references.len(),
        world.writes,
        world.project.assemblies.len()
    );
    println!("{note}");
    let mut run = Run {
        world: &world,
        log: std::fs::File::create(out.join("log.txt")).expect("a log"),
        out,
        shrinking: Duration::from_secs(arguments.number("shrink", 240) as u64),
        known: BTreeMap::new(),
        flaky: BTreeMap::new(),
        saved: 0,
        note: note.clone(),
    };
    run.say(&note);

    let mut editor = Editor::new(seed, &texts);
    let mut made = world.build(&texts, None);
    let mut derived = false;
    let mut base = texts.clone();
    let mut steps: Vec<Step> = Vec::new();
    let mut tallies: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let (mut taken_back, mut longest, mut chains, mut compared, mut everything) = (0, 0, 0, 0, 0);
    let (mut in_edits, mut in_whole) = (Duration::ZERO, Duration::ZERO);
    let (mut rereads, mut dropped, mut in_both) = (0, 0, 0);
    let mut largest = 0;
    let mut at = 0;
    while at < edits && Instant::now() < until {
        at += 1;
        editor.remember(&texts);
        let (kind, changes) = editor.edit(&world.project, &texts);
        let mut now = texts.clone();
        apply(&mut now, &changes);
        let looked = affected(&mut rng, &texts, &now, &changes, most);
        let step = Step {
            changes,
            reread: rng.chance(12),
            derived,
        };
        let asked: Vec<PathBuf> = [rng.pick(&looked), rng.pick(&looked)]
            .into_iter()
            .flatten()
            .take(if large { 1 } else { 2 })
            .cloned()
            .collect();
        let all = at % full == 0;
        let look = Look {
            paths: if all { now.keys().cloned().collect() } else { looked },
            everything: all,
            asked,
            seed: rng.next(),
            questions: if large { 3 } else { 6 },
            only: None,
        };
        let reread_it = step.reread;
        let mut tried = steps.clone();
        tried.push(step);
        let case = Case {
            base: base.clone(),
            steps: tried,
            look: look.clone(),
            own_order: false,
            strict,
        };
        let tally = tallies.entry(kind).or_default();
        tally.made += 1;

        let started = Instant::now();
        let before = made.compilation().symbols().len();
        let next = caught(|| {
            let next = world.build(&now, Some(&made));
            // What was read back does not say how it was made. One compiled
            // whole starts a chain, and is kept as it is.
            let taken = edited_files(&next);
            if reread_it && taken.is_some() {
                reread(&next).map(|read| (read, taken))
            } else {
                Some((next, taken))
            }
        });
        let took = started.elapsed();
        in_edits += took;
        let (next, taken) = match next {
            Ok(Some(next)) => next,
            Ok(None) => {
                tally.differed += 1;
                run.failed(&case, &panicked("snapshot does not read back"), at, kind);
                continue;
            }
            Err(message) => {
                if caught(|| world.build(&now, None)).is_err() {
                    in_both += 1;
                    run.say(&format!("edit {at} ({kind}): panics from nothing too: {message}"));
                } else {
                    tally.differed += 1;
                    run.failed(&case, &panicked(&message), at, kind);
                }
                continue;
            }
        };
        let count = next.compilation().symbols().len();
        let whole_again = taken.is_none();
        run.say(&format!(
            "{at} {kind}: {} files, {}, {count} symbols, {} ms{}",
            case.steps.last().map_or(0, |step| step.changes.len()),
            if whole_again { "whole".to_owned() } else { format!("{taken:?}") },
            took.as_millis(),
            if reread_it { ", read back" } else { "" },
        ));
        if whole_again {
            tally.whole += 1;
            // Where it brings what takes the whole into the project, it is left
            // in now and then: the edits after it have to live with it.
            let brings = matches!(kind, "takes the whole" | "primary constructor" | "records");
            if taken_back < TAKEN_BACK && !(brings && rng.chance(40)) {
                taken_back += 1;
                // A file with what takes the whole is worth no more edits.
                if case.steps.last().is_some_and(|step| step.changes.len() == 1) {
                    editor.leave(case.steps.last().and_then(|step| step.changes.keys().next()));
                }
                continue;
            }
            taken_back = 0;
            chains += 1;
            longest = longest.max(steps.len());
            steps.clear();
            base = now.clone();
            texts = now;
            made = next;
            derived = false;
            continue;
        }
        taken_back = 0;
        if count == before {
            tally.moved += 1;
        } else {
            tally.spliced += 1;
        }
        rereads += usize::from(reread_it);
        largest = largest.max(count);

        let started = Instant::now();
        let mut whole = None;
        let found = caught(|| {
            let mut found: Vec<(bool, Difference)> = Vec::new();
            found.extend(holds(&world, &next, &now).map(|one| (false, one)));
            let same = whole.insert(world.build_like(&next, &now));
            found.extend(
                compare(&world, &next, same, &look)
                    .into_iter()
                    .map(|one| (false, one)),
            );
            let writes = world.writes != Writes::Nothing;
            if writes || at % (full * 2) == 5 {
                let own = world.build(&now, None);
                found.extend(
                    compare::difference(
                        "generated",
                        &generated(&world, &next),
                        &generated(&world, &own),
                        &[],
                    )
                    .map(|one| (false, one)),
                );
                let mut look = look.clone();
                look.asked.clear();
                look.everything = false;
                found.extend(
                    compare(&world, &next, &own, &look)
                        .into_iter()
                        .filter(|one| one.what == "diagnostics")
                        .map(|one| (true, one)),
                );
            }
            found
        });
        in_whole += started.elapsed();
        if large {
            run.say(&format!("    compared in {:?}", started.elapsed()));
        }
        compared += 1;
        everything += usize::from(all);
        let found = match found {
            Ok(found) => found,
            Err(message) => {
                let alone = caught(|| {
                    let own = world.build(&now, None);
                    compare(&world, &own, &own, &look)
                });
                if alone.is_err() {
                    in_both += 1;
                    run.say(&format!("edit {at} ({kind}): panics from nothing too: {message}"));
                    continue;
                }
                vec![(false, panicked(&message))]
            }
        };
        let found = if strict {
            found
        } else {
            let after_snapshot = case.steps.iter().any(|step| step.reread);
            let mut left = Vec::new();
            for (own_order, one) in found {
                // Which of two declarations is the second, and which part of a
                // type an error is told at, is by the order of files, and an
                // edit puts a new one last: written down already. In the same
                // order they have to be the same.
                if own_order {
                    *written
                        .entry(format!("in the order of a compile from nothing: {}", one.sign))
                        .or_default() += 1;
                    continue;
                }
                let (some, known) = compare::without_known(vec![one], after_snapshot);
                left.extend(some.into_iter().map(|one| (own_order, one)));
                for one in known {
                    *written.entry(one.to_owned()).or_default() += 1;
                }
            }
            left
        };
        let damaged = found.iter().any(|(own_order, _)| !own_order);
        if damaged {
            tally.differed += 1;
        }
        for (own_order, one) in &found {
            // In its own order it differs by whatever it differs by at all.
            if *own_order && damaged {
                continue;
            }
            let case = Case { own_order: *own_order, ..case.clone() };
            run.failed(&case, one, at, kind);
        }
        if damaged {
            // Damage does not go on into the edits after it.
            chains += 1;
            longest = longest.max(steps.len());
            steps.clear();
            base = now.clone();
            made = world.build(&now, None);
            texts = now;
            derived = false;
            continue;
        }
        if rng.chance(8) {
            // One made of it and let go must leave it as it was.
            dropped += 1;
            continue;
        }
        derived = all;
        steps = case.steps;
        texts = now;
        made = next;
        if at % 50 == 0 {
            println!(
                "{at} edits, chain of {}, {} files, {} symbols, {:?} by edits, {:?} compared",
                steps.len(),
                texts.len(),
                made.compilation().symbols().len(),
                in_edits,
                in_whole
            );
        }
    }
    longest = longest.max(steps.len());

    let mut said = format!(
        "{note}\n{at} edits, {compared} compared with a compile from nothing, {everything} of them in everything\n\
         {} chains, the longest of {longest} edits; {rereads} read back from a snapshot, {dropped} made and let go\n\
         {largest} symbols at most; {in_both} panicked from nothing as well\n\
         {in_edits:?} in edits, {in_whole:?} in comparing\n\n\
         {:<24}{:>7}{:>9}{:>7}{:>7}{:>9}\n",
        chains + 1, "kind", "made", "spliced", "moved", "whole", "differed"
    );
    for (kind, tally) in &tallies {
        said.push_str(&format!(
            "{kind:<24}{:>7}{:>9}{:>7}{:>7}{:>9}\n",
            tally.made, tally.spliced, tally.moved, tally.whole, tally.differed
        ));
    }
    for (title, list) in [("differences", &run.known), ("varying by themselves", &run.flaky)] {
        said.push_str(&format!("\n{title}: {}\n", list.len()));
        for (sign, count) in list {
            said.push_str(&format!("{count:>6}  {sign}\n"));
        }
    }
    said.push_str(&format!("
written down already: {}
", written.len()));
    for (what, count) in &written {
        said.push_str(&format!("{count:>6}  known: {what}
"));
    }
    println!("{said}");
    let _ = std::fs::write(run.out.join("summary.txt"), &said);
    run.known.values().sum()
}
