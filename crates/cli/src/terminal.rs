//! What `scry` writes for a person: a command's output, and an error with the next step.

use std::borrow::Cow;
use std::error::Error;
use std::fmt::{self, Write as _};
use std::io::{self, BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use scry_agent::StateError;
use scry_pipeline::{DeletedSessionsError, UnsupportedFormatError};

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
            Next::run(
                "free some space, which ",
                "df -h",
                " shows, or send the output elsewhere, then run the command again",
            ),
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
    what: Box<dyn Error + Send + Sync>,
    next: Next,
}

impl Failure {
    /// The failure `what`, the same words each time, such as `scry is still running`, and the step
    /// that gets past it. One about a file, a port or a session is [`Self::of`] an error with a
    /// field for it.
    pub(crate) fn new(what: &'static str, next: Next) -> Self {
        Self::of(Said(what), next)
    }

    /// The failure `what`, whose fields hold what it is about, and the step that gets past it.
    pub(crate) fn of(what: impl Error + Send + Sync + 'static, next: Next) -> Self {
        Self {
            what: Box::new(what),
            next,
        }
    }
}

/// A failure that is about nothing in particular.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Said(&'static str);

/// That a command can't do `what` with the file or folder at `path`.
#[derive(Debug, thiserror::Error)]
#[error("{what} {}", path.display())]
pub(crate) struct PathError {
    /// Such as `cannot read`.
    pub(crate) what: &'static str,
    pub(crate) path: PathBuf,
}

/// Puts the path a failed step was about beside its cause.
pub(crate) trait AtPath<T> {
    /// The failure `what`, such as `cannot read`, at `path`, above the cause.
    fn at(self, what: &'static str, path: &Path) -> anyhow::Result<T>;
}

impl<T, E: Into<anyhow::Error>> AtPath<T> for Result<T, E> {
    fn at(self, what: &'static str, path: &Path) -> anyhow::Result<T> {
        self.map_err(|cause| {
            let cause = cause.into();
            let next = Next::past_refusal(&cause, path).unwrap_or_else(Next::look_at_scry);
            let path = path.to_owned();
            cause.context(Failure::of(PathError { what, path }, next))
        })
    }
}

/// What a person does next.
#[derive(Clone, Debug)]
pub(crate) enum Next {
    /// Types `command`, which stands between the words `before` and `after` it.
    Run {
        before: &'static str,
        command: Cow<'static, str>,
        after: &'static str,
    },
    /// Installs the scry that reads the format `found` of a file a newer one wrote, or moves the
    /// spool `discard` aside, which drops its records.
    NewerScry {
        found: u64,
        discard: Option<PathBuf>,
    },
}

impl Next {
    /// Types `command`: `Next::run("start it with ", "scry up", "")`.
    pub(crate) fn run(
        before: &'static str,
        command: impl Into<Cow<'static, str>>,
        after: &'static str,
    ) -> Self {
        Self::Run {
            before,
            command: command.into(),
            after,
        }
    }

    /// Starts scry, which the command needs.
    pub(crate) const fn start_scry() -> Self {
        Self::Run {
            before: "start it with ",
            command: Cow::Borrowed("scry up"),
            after: "",
        }
    }

    /// Finds the part of scry that failed.
    pub(crate) const fn look_at_scry() -> Self {
        Self::Run {
            before: "",
            command: Cow::Borrowed("scry status"),
            after: " shows which part is down, and `scry logs scry` what it logged",
        }
    }

    /// The step past `cause`, a refusal to use `path` that a person can lift: this user may not, or
    /// the disk is full. `None` for any other.
    pub(crate) fn past_refusal(cause: &anyhow::Error, path: &Path) -> Option<Self> {
        Self::past_io(cause.downcast_ref()?, path)
    }

    fn past_io(cause: &io::Error, path: &Path) -> Option<Self> {
        // The file may be missing, or hidden in a folder this user may not enter.
        let shown = path
            .ancestors()
            .find(|path| path.symlink_metadata().is_ok());
        let shown = ShellPath(shown.unwrap_or(path));
        match cause.kind() {
            ErrorKind::PermissionDenied => Some(Self::run(
                "",
                format!("ls -ld {shown}"),
                " shows who may use it: give your user access, then run the command again",
            )),
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => Some(Self::run(
                "free some space, which ",
                format!("df -h {shown}"),
                " shows, then run the command again",
            )),
            _ => None,
        }
    }
}

/// A path as an argument to paste into a shell.
pub(crate) struct ShellPath<'a>(pub(crate) &'a Path);

impl fmt::Display for ShellPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.0.to_string_lossy();
        let is_plain = |c: char| c.is_alphanumeric() || "/._-+:@%,".contains(c);
        if path.chars().all(is_plain) {
            f.write_str(&path)
        } else {
            write!(f, "'{}'", path.replace('\'', r"'\''"))
        }
    }
}

impl fmt::Display for Next {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run {
                before,
                command,
                after,
            } => write!(f, "{before}`{command}`{after}"),
            Self::NewerScry { found, discard } => {
                write!(f, "use a version of scry that reads format {found}")?;
                let Some(spool) = discard else {
                    return Ok(());
                };
                write!(
                    f,
                    "\n       To discard pending records, stop the scry service if installed, run \
                     `scry down`, move \"{}\" aside and retry `scry down --delete-data`.",
                    spool.display()
                )
            }
        }
    }
}

/// The step past `cause` when it is the agent's, or the list of deleted sessions', about a file it
/// keeps.
fn past_state(cause: &(dyn Error + 'static)) -> Option<Next> {
    if let Some(format) = cause.downcast_ref::<UnsupportedFormatError>() {
        return Some(Next::NewerScry {
            found: format.found,
            discard: None,
        });
    }
    match (cause.downcast_ref(), cause.downcast_ref()) {
        (Some(StateError::Read { path, source } | StateError::Write { path, source }), _)
        | (_, Some(DeletedSessionsError::Read { path, source })) => Next::past_io(source, path),
        _ => None,
    }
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
    let next = match error.downcast_ref() {
        Some(Failure { next, .. }) => next.clone(),
        None => error
            .chain()
            .find_map(past_state)
            .unwrap_or_else(Next::look_at_scry),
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
            .context(Failure::new("cannot reach port 1", Next::start_scry()))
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
    fn a_step_that_fails_on_a_file_keeps_the_path_and_the_cause_apart() {
        let path = Path::new("/srv/a: b");
        let refused = Err::<(), _>(io::Error::from(ErrorKind::PermissionDenied))
            .at("cannot read", path)
            .context("cannot start")
            .expect_err("an error");
        let failure: &Failure = refused.downcast_ref().expect("a failure");
        let what: &PathError = failure.what.downcast_ref().expect("a path");
        assert_eq!((what.what, &*what.path), ("cannot read", path));
        let cause: &io::Error = refused.downcast_ref().expect("the cause");
        assert_eq!(cause.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_path_in_a_command_to_type_is_one_argument() {
        for (path, shown) in [
            ("/srv/scry-1/a.b", "/srv/scry-1/a.b"),
            ("/srv/a b", "'/srv/a b'"),
            ("/srv/it's; rm $x", r"'/srv/it'\''s; rm $x'"),
        ] {
            assert_eq!(ShellPath(Path::new(path)).to_string(), shown);
        }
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
