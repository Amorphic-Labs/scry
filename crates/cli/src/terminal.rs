//! What `scry` writes for a person: a command's output, and an error with the next step.

use std::fmt::{self, Write as _};
use std::io::{self, BufRead, ErrorKind, Write};

use anyhow::Context as _;
use scry_pipeline::UnsupportedFormatError;

/// Writes `text` to standard output. A reader that closed it early, as `head` does, has what it
/// wanted, so that is no failure; any other failed write, as on a full disk, is the command's.
pub(crate) fn print(text: impl fmt::Display) -> anyhow::Result<()> {
    let text = printable_lines(&text.to_string()).to_string();
    let mut stdout = io::stdout().lock();
    let written = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush());
    match written {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
        written => written.context(Failure::new(
            "cannot write to standard output",
            "free some space, or send the output elsewhere, then run the command again",
        )),
    }
}

/// Writes `text` and a line end to standard error, whose failure nobody is left to hear of.
pub(crate) fn eprint(text: impl fmt::Display) {
    let text = printable_lines(&text.to_string()).to_string();
    let _ = writeln!(io::stderr(), "{text}");
}

/// Text on one line of a terminal. A session's title or a monitor's name comes from whoever wrote
/// it, so each character that could move the cursor, start a line or turn the text around is
/// escaped.
pub(crate) struct Printable<'a>(pub(crate) &'a str);

impl fmt::Display for Printable<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .chars()
            .try_for_each(|c| write_shown(f, c, controls_terminal(c)))
    }
}

/// JSON whose strings hold no character that [`Printable`] escapes, each written as JSON's own
/// escape, so a program still parses it.
pub(crate) struct PrintableJson<'a>(pub(crate) &'a str);

impl fmt::Display for PrintableJson<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.chars().try_for_each(|c| {
            if controls_terminal(c) && !matches!(c, '\n' | '\t') {
                write!(f, "\\u{:04x}", u32::from(c))
            } else {
                f.write_char(c)
            }
        })
    }
}

/// Asks `question` on `prompt`; whether the line read from `input` is `yes`.
pub(crate) fn is_confirmed(
    question: impl fmt::Display,
    mut input: impl BufRead,
    mut prompt: impl Write,
) -> io::Result<bool> {
    write!(prompt, "{question}")?;
    prompt.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(answer.trim() == "yes")
}

/// `text` as [`Printable`] writes it, with its own line ends and tabs: the last guard over all
/// that a command prints, after each text from outside passed [`Printable`].
fn printable_lines(text: &str) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        text.chars()
            .try_for_each(|c| write_shown(f, c, controls_terminal(c) && !matches!(c, '\n' | '\t')))
    })
}

/// Writes `c`, escaped as in a Rust string when `is_escaped`.
fn write_shown(f: &mut fmt::Formatter<'_>, c: char, is_escaped: bool) -> fmt::Result {
    if is_escaped {
        write!(f, "{}", c.escape_default())
    } else {
        f.write_char(c)
    }
}

/// Whether a terminal acts on `c` instead of showing it: a control character, or one of Unicode's
/// that set the direction of the text after them.
const fn controls_terminal(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A failure with what a person does next. As an [`anyhow`] error or context it reads as what went
/// wrong alone; [`report`] adds the next step.
#[derive(Debug, thiserror::Error)]
#[error("{what}")]
pub(crate) struct Failure {
    what: String,
    next: String,
}

impl Failure {
    /// The failure `what`, such as `cannot reach the server's port 4320`, and the step that gets
    /// past it, with the command to type: ``start it with `scry up` ``.
    pub(crate) fn new(what: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            what: what.into(),
            next: next.into(),
        }
    }
}

/// The step past a file a newer scry wrote.
pub(crate) fn newer_scry(format: &UnsupportedFormatError) -> String {
    format!(
        "use a version of scry that reads format {found}",
        found = format.found
    )
}

/// How every command reports `error`: what went wrong, why when a cause is known, and what to do
/// next, each on a line of its own.
pub(crate) fn report(error: &anyhow::Error) -> String {
    let causes: Vec<String> = error.chain().skip(1).map(ToString::to_string).collect();
    let why = if causes.is_empty() {
        String::new()
    } else {
        format!("why:   {}\n", causes.join(": "))
    };
    let next = if let Some(Failure { next, .. }) = error.downcast_ref() {
        next.clone()
    } else if let Some(format) = error.chain().find_map(|cause| cause.downcast_ref()) {
        newer_scry(format)
    } else {
        "`scry status` shows which part is down, and `scry logs scry` what it logged".to_owned()
    };
    format!("error: {error}\n{why}next:  {next}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_what_why_and_what_to_do_next() {
        let refused = || io::Error::new(ErrorKind::ConnectionRefused, "connection refused");
        let typed = Err::<(), _>(refused())
            .context("cannot connect")
            .context(Failure::new(
                "cannot reach port 1",
                "start it with `scry up`",
            ))
            .expect_err("an error");
        assert_eq!(
            report(&typed),
            "error: cannot reach port 1\n\
             why:   cannot connect: connection refused\n\
             next:  start it with `scry up`"
        );
        // A step named below another message still shows.
        assert!(report(&typed.context("cannot purge")).ends_with("start it with `scry up`"));
        assert_eq!(
            report(&anyhow::anyhow!("the agent stopped")),
            "error: the agent stopped\n\
             next:  `scry status` shows which part is down, and `scry logs scry` what it logged"
        );
    }

    #[test]
    fn printed_json_still_parses_and_loses_what_controls_the_terminal() {
        let body = "{\"path\":\"/srv/\u{200e}a\u{7f}\u{9b}\",\n\"is_on\":true}";
        let printed = PrintableJson(body).to_string();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&printed).expect("JSON"),
            serde_json::from_str::<serde_json::Value>(body).expect("JSON")
        );
        assert_eq!(printable_lines(&printed).to_string(), printed);
    }

    #[test]
    fn printed_lines_keep_their_ends_and_lose_what_controls_the_terminal() {
        let title = "a\u{1b}[2Jb\u{202e}c\u{7}";
        let text = format!("{}\n\tsecond\r\u{1b}]0;x\u{9c}", Printable("one\ntwo"));
        assert_eq!(Printable(title).to_string(), "a\\u{1b}[2Jb\\u{202e}c\\u{7}");
        assert_eq!(
            printable_lines(&text).to_string(),
            "one\\ntwo\n\tsecond\\r\\u{1b}]0;x\\u{9c}"
        );
    }
}
