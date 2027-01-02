//! A value read from standard input, as `scry purge secret` and `scry fingerprint` take one, so
//! it never sits in shell history. A terminal is refused: it would show the value as it is typed
//! and wait for an end of input a typed line doesn't give.

use std::fmt::Display;
use std::io::{BufRead, IsTerminal, Read, Write};

use anyhow::{Context as _, bail, ensure};

use crate::terminal::{Failure, Next, is_confirmed};

/// What standard input is: a terminal, which a command refuses, or a pipe or file it reads its
/// value from.
pub(crate) enum Input<R> {
    /// A terminal, which the command refuses.
    Terminal,
    /// Anything else, read to its end.
    Piped(R),
}

impl<R: Read + IsTerminal> Input<R> {
    /// `input` as a command reads its value from it.
    pub(crate) fn new(input: R) -> Self {
        if input.is_terminal() {
            Self::Terminal
        } else {
            Self::Piped(input)
        }
    }
}

/// That a command can't read its value from standard input, as `why` says.
#[derive(Debug, thiserror::Error)]
#[error("{how_to_pipe}: {why}")]
struct NothingPipedError {
    how_to_pipe: &'static str,
    why: &'static str,
}

/// The value piped on `input`, without one trailing line end. Each refusal, of a terminal or of
/// empty input, starts with `how_to_pipe`, which tells the user how to pipe the value to their
/// command.
pub(crate) fn read_value(
    input: Input<impl Read>,
    how_to_pipe: &'static str,
) -> anyhow::Result<String> {
    let refusal = |why| {
        let next = Next::run(
            "run the command that way; ",
            "scry --help",
            " lists every command",
        );
        Failure::of(NothingPipedError { how_to_pipe, why }, next)
    };
    let Input::Piped(mut input) = input else {
        bail!(refusal("a terminal would show it as you type"));
    };
    let mut value = String::new();
    input
        .read_to_string(&mut value)
        .context("cannot read standard input")?;
    let trimmed = value.strip_suffix('\n').map_or(value.as_str(), |line| {
        line.strip_suffix('\r').unwrap_or(line)
    });
    if trimmed.is_empty() {
        bail!(refusal("standard input was empty"));
    }
    Ok(trimmed.to_owned())
}

/// Shows `effect`, whole lines that say what a `yes` does, on `prompt`, and fails unless that is the
/// answer read from `input`. `action` names the deed in the question.
pub(crate) fn confirm(
    effect: impl Display,
    action: &str,
    refusal: Failure,
    input: impl BufRead,
    prompt: impl Write,
) -> anyhow::Result<()> {
    let question = format_args!("{effect}Type `yes` to {action}: ");
    ensure!(is_confirmed(question, input, prompt)?, refusal);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOW_TO_PIPE: &str = "pipe the value";

    fn piped(text: &str) -> Input<&[u8]> {
        Input::Piped(text.as_bytes())
    }

    #[test]
    fn a_value_loses_one_line_end_and_an_empty_one_is_refused() {
        for (text, expected) in [
            ("abc\r\n", Some("abc")),
            ("abc\n\n", Some("abc\n")),
            ("abc", Some("abc")),
            ("\n", None),
        ] {
            assert_eq!(
                read_value(piped(text), HOW_TO_PIPE).ok().as_deref(),
                expected,
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_file_on_standard_input_is_read_as_piped() {
        let file = tempfile::tempfile().expect("creates a file");
        assert!(matches!(Input::new(file), Input::Piped(_)));
    }

    #[test]
    fn a_terminal_is_refused_with_how_to_pipe() {
        let error = read_value(Input::<&[u8]>::Terminal, HOW_TO_PIPE)
            .expect_err("a terminal is refused")
            .to_string();
        assert!(error.starts_with(HOW_TO_PIPE), "{error}");
    }
}
