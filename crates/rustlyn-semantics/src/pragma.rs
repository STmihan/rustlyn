//! `#pragma warning disable` and `#pragma warning restore`: which warnings a
//! file has switched off, and from where to where.
//!
//! The directives are trivia, read in the order they are written; a warning
//! is reported unless the last directive before it that names its code, or
//! names none and so means every code, disabled it. Errors cannot be turned
//! off this way, except those about experimental APIs.

use rustlyn_diagnostics::Diagnostic;
use rustlyn_syntax::{SyntaxKind, SyntaxNode};

/// The warnings a list names, in a `#pragma warning`, a `/nowarn:` or a
/// `<NoWarn>`: the compiler's by number, and the ids attributes and other
/// tools give.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WarningCodes {
    pub numbers: Vec<u32>,
    pub ids: Vec<String>,
}

impl WarningCodes {
    /// Reads a list: `CS0618`, `0618` and `618` alike.
    #[must_use]
    pub fn parse(list: &str) -> Self {
        let mut found = Self::default();
        for code in list.split([',', ';']).map(str::trim) {
            let digits = code
                .strip_prefix("CS")
                .or_else(|| code.strip_prefix("cs"))
                .unwrap_or(code);
            if let Ok(number) = digits.parse() {
                found.numbers.push(number);
            } else if !code.is_empty() && !code.starts_with("$(") {
                found.ids.push(code.to_string());
            }
        }
        found
    }

    /// Adds what another list names.
    pub fn extend(&mut self, other: Self) {
        self.numbers.extend(other.numbers);
        self.ids.extend(other.ids);
    }

    /// Whether the list names the diagnostic. An id is told apart by case,
    /// as `csc` does.
    #[must_use]
    pub fn names(&self, diagnostic: &Diagnostic) -> bool {
        match diagnostic.own_id() {
            Some(id) => self.ids.iter().any(|named| named == id),
            None => self
                .numbers
                .contains(&u32::from(diagnostic.code().number())),
        }
    }
}

/// The `#pragma warning` directives of one file, in order.
#[derive(Clone, Debug, Default)]
pub struct WarningState {
    /// Where each directive is, whether it disables, and the codes it names
    /// (`None` for all of them).
    directives: Vec<(u32, bool, Option<WarningCodes>)>,
}

impl WarningState {
    /// Reads the directives out of a file.
    #[must_use]
    pub fn of(root: &SyntaxNode) -> Self {
        let mut directives = Vec::new();
        for token in root.descendant_tokens() {
            for trivia in token
                .leading_trivia()
                .into_iter()
                .chain(token.trailing_trivia())
            {
                if trivia.kind() != SyntaxKind::PragmaWarningDirectiveTrivia {
                    continue;
                }
                if let Some((disable, codes)) = parse(trivia.text()) {
                    directives.push((trivia.span().start(), disable, codes));
                }
            }
        }
        directives.sort_by_key(|(at, _, _)| *at);
        Self { directives }
    }

    /// Whether a directive before the diagnostic switched it off.
    #[must_use]
    pub fn is_suppressed(&self, diagnostic: &Diagnostic) -> bool {
        if !diagnostic.can_be_suppressed() {
            return false;
        }
        let at = diagnostic.span().start();
        let mut disabled = false;
        for (position, disable, codes) in &self.directives {
            if *position > at {
                break;
            }
            if codes.as_ref().is_none_or(|codes| codes.names(diagnostic)) {
                disabled = *disable;
            }
        }
        disabled
    }

    /// Whether the file has any directive at all, which is most files not.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.directives.is_empty()
    }
}

/// `#pragma warning disable CS0618, 168 // why` as whether it disables and
/// which codes it names; `None` for a `#pragma` that is not about warnings.
fn parse(text: &str) -> Option<(bool, Option<WarningCodes>)> {
    let text = text.split("//").next().unwrap_or(text);
    let mut words = text
        .trim()
        .trim_start_matches('#')
        .trim_start()
        .strip_prefix("pragma")?
        .trim_start()
        .strip_prefix("warning")?
        .trim_start()
        .splitn(2, char::is_whitespace);
    let disable = match words.next()? {
        "disable" => true,
        "restore" => false,
        _ => return None,
    };
    let rest = words.next().unwrap_or("").trim();
    if rest.is_empty() {
        return Some((disable, None));
    }
    Some((disable, Some(WarningCodes::parse(rest))))
}

#[cfg(test)]
mod tests {
    use super::{WarningCodes, parse};

    fn codes(numbers: &[u32], ids: &[&str]) -> Option<WarningCodes> {
        Some(WarningCodes {
            numbers: numbers.to_vec(),
            ids: ids.iter().map(ToString::to_string).collect(),
        })
    }

    #[test]
    fn a_directive_names_its_codes_or_all_of_them() {
        assert_eq!(
            parse("#pragma warning disable CS0618 // obsolete"),
            Some((true, codes(&[618], &[])))
        );
        assert_eq!(
            parse("#pragma warning restore 168, CS0219"),
            Some((false, codes(&[168, 219], &[])))
        );
        assert_eq!(parse("#pragma warning disable"), Some((true, None)));
        assert_eq!(
            parse("#pragma warning disable IDE0051"),
            Some((true, codes(&[], &["IDE0051"])))
        );
        assert_eq!(parse("#pragma checksum \"a\" \"{0}\" \"1\""), None);
    }
}
