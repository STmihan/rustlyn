//! The command line of the examples that stand in for `csc`: `bind` here,
//! and `assemble` and `build` in `rustlyn-emit`. They take the same options
//! for the compilation, and none passes over an argument it does not know:
//! a build that silently ignores `--optimize` tests something else.

// Each of the examples uses a part of this.
#![allow(dead_code)]

use rustlyn_semantics::{CompilationOptions, WarningCodes};
use rustlyn_syntax::{LanguageVersion, ParseOptions};

/// The options every one of them takes, with how many values follow each.
const COMMON: &[(&str, usize)] = &[
    ("--define", 1),
    ("--nowarn", 1),
    ("--langversion", 1),
    ("--nullable", 1),
    ("--optimize", 0),
    ("--checked", 0),
    ("--unsafe", 0),
];

/// What `--nullable` takes, as `/nullable:` does.
const NULLABLE: [&str; 4] = ["enable", "annotations", "warnings", "disable"];

/// The common options as they are written in a usage line.
pub(crate) const USAGE: &str = "[--define A;B]... [--nowarn A,B]... [--langversion <version>] \
    [--nullable <enable|annotations|warnings|disable>] [--optimize] [--checked] [--unsafe]";

/// Arguments taken apart: each option with the values given to it.
#[derive(Debug)]
pub(crate) struct Arguments {
    given: Vec<(String, Vec<String>)>,
}

impl Arguments {
    /// Reads the common options and `own`, those of one example.
    pub(crate) fn parse(
        arguments: impl IntoIterator<Item = String>,
        own: &[(&str, usize)],
    ) -> Result<Self, String> {
        let mut arguments = arguments.into_iter();
        let mut given = Vec::new();
        while let Some(name) = arguments.next() {
            let Some((_, count)) = COMMON.iter().chain(own).find(|(known, _)| *known == name)
            else {
                return Err(format!("unknown argument `{name}`"));
            };
            let values: Vec<String> = arguments.by_ref().take(*count).collect();
            if values.len() < *count {
                return Err(format!("`{name}` wants {count} more"));
            }
            given.push((name, values));
        }
        Ok(Self { given })
    }

    /// Whether an option is there.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.given.iter().any(|(given, _)| given == name)
    }

    /// The values of an option, as many times as it was given.
    pub(crate) fn every(&self, name: &str) -> impl Iterator<Item = &[String]> {
        self.given
            .iter()
            .filter(move |(given, _)| given == name)
            .map(|(_, values)| values.as_slice())
    }

    /// The value of an option that takes one; of several the last, as `csc`
    /// has it.
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.every(name).last()?.first().map(String::as_str)
    }

    /// How the sources are read: `--define` and `--langversion`.
    pub(crate) fn parse_options(&self) -> Result<ParseOptions, String> {
        let mut symbols: Vec<String> = Vec::new();
        for list in self.every("--define") {
            for symbol in list[0]
                .split([';', ','])
                .filter(|symbol| !symbol.is_empty())
            {
                if !symbols.iter().any(|known| known == symbol) {
                    symbols.push(symbol.to_string());
                }
            }
        }
        let version = match self.value("--langversion") {
            None => LanguageVersion::default(),
            Some(text) => text
                .parse()
                .map_err(|error: rustlyn_syntax::UnknownLanguageVersion| error.to_string())?,
        };
        Ok(ParseOptions::with_symbols(symbols).with_language_version(version))
    }

    /// How they are compiled.
    pub(crate) fn compilation_options(&self) -> Result<CompilationOptions, String> {
        let nullable = self.value("--nullable").unwrap_or("disable");
        if !NULLABLE.contains(&nullable) {
            return Err(format!(
                "--nullable is one of {}, not `{nullable}`",
                NULLABLE.join(", ")
            ));
        }
        let suppressed: Vec<&str> = self
            .every("--nowarn")
            .map(|values| values[0].as_str())
            .collect();
        Ok(CompilationOptions {
            check_overflow: self.has("--checked"),
            optimize: self.has("--optimize"),
            allow_unsafe: self.has("--unsafe"),
            // The warnings alone do nothing to metadata.
            nullable_annotations: matches!(nullable, "enable" | "annotations"),
            suppressed_warnings: WarningCodes::parse(&suppressed.join(",")),
            ..CompilationOptions::default()
        })
    }
}
