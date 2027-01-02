//! Limits that every product shares.
//!
//! `field` is the field name that the error reports. No message repeats the value.

use crate::error::{Error, Result};

const MAX_LINE: usize = 200;
const MAX_LONG_TEXT: usize = 10_000;
const MAX_IDEMPOTENCY_KEY: usize = 128;

/// A name: 1 to 200 characters on one line, not blank.
pub fn name(field: &str, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Err(invalid(field, "must not be empty").with_hint("Send the name it is known by."));
    }
    line(field, text)
}

/// A short text: at most 200 characters on one line.
pub fn line(field: &str, text: &str) -> Result<()> {
    if text.chars().any(char::is_control) {
        return Err(
            invalid(field, "must be a single line without control characters")
                .with_hint("Send it on one line, without control characters such as tabs."),
        );
    }
    max_chars(field, text, MAX_LINE).map_err(|error| error.with_hint("Send a shorter text."))
}

/// A note: at most 10 000 characters.
pub fn long_text(field: &str, text: &str) -> Result<()> {
    max_chars(field, text, MAX_LONG_TEXT)
}

/// An idempotency key: 1 to 128 printable ASCII characters.
pub fn idempotency_key(field: &str, key: &str) -> Result<()> {
    let valid = (1..=MAX_IDEMPOTENCY_KEY).contains(&key.len())
        && key.bytes().all(|b| matches!(b, b' '..=b'~'));
    if valid {
        return Ok(());
    }
    Err(invalid(
        field,
        "must be 1 to 128 printable ASCII characters",
    ))
}

/// At most `max` characters.
pub fn max_chars(field: &str, text: &str, max: usize) -> Result<()> {
    if text.chars().nth(max).is_none() {
        return Ok(());
    }
    Err(invalid(
        field,
        format!("must have at most {max} characters"),
    ))
}

/// An input error that names the field and the rule.
pub fn invalid(field: &str, rule: impl std::fmt::Display) -> Error {
    Error::invalid_input(field, format!("`{field}` {rule}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    /// Checks the outcome, and that a rejection names the field.
    #[track_caller]
    fn check(result: Result<()>, valid: bool) {
        match result {
            Ok(()) => assert!(valid, "accepted an invalid value"),
            Err(error) => {
                assert!(!valid, "{error}");
                assert_eq!(error.code(), ErrorCode::INVALID_INPUT);
                assert_eq!(error.details()["field"], "f");
            }
        }
    }

    #[test]
    fn names_and_lines() {
        // Characters are counted, not bytes.
        for (text, is_line, is_name) in [
            ("部".repeat(200), true, true),
            ("部".repeat(201), false, false),
            (String::new(), true, false),
            ("  ".to_owned(), true, false),
            ("a\nb".to_owned(), false, false),
            ("a\tb".to_owned(), false, false),
            ("a\u{85}b".to_owned(), false, false),
        ] {
            check(line("f", &text), is_line);
            check(name("f", &text), is_name);
            for error in [line("f", &text).err(), name("f", &text).err()] {
                assert!(error.is_none_or(|error| error.hint().is_some()), "{text:?}");
            }
        }
    }

    #[test]
    fn long_texts() {
        check(long_text("f", &"é\n".repeat(5_000)), true);
        check(long_text("f", &"é".repeat(10_001)), false);
    }

    #[test]
    fn idempotency_keys() {
        for key in ["k", "import 42/~", &"a".repeat(128)] {
            check(idempotency_key("f", key), true);
        }
        for key in ["", "a\n", "é", "\u{7f}", &"a".repeat(129)] {
            check(idempotency_key("f", key), false);
        }
    }
}
