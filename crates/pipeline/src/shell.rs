//! A shell call's command read with a bash grammar into the programs it ran, for every harness
//! whose shell tool runs bash.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::ops::ControlFlow;
use std::panic::{self, UnwindSafe};
use std::path::Path;

use scry_schema::{RowHeader, SessionId, ShellParseStatus, ShellStage, ToolCallShellRow};
use shuck_ast::{
    BuiltinCommand, Command, CompoundCommand, Stmt, StmtSeq, Word, WordPart, WordPartNode,
    static_command_name_text, static_word_text,
};
use shuck_parser::parser::{ParseStatus, Parser};

// The parser runs on untrusted text, and its panic is caught so one command can't fail a pass.
#[cfg(not(panic = "unwind"))]
compile_error!("the shell parser's panic catch needs panic = \"unwind\"");

/// A wrapper that runs the command after it: every option it takes, where it reads `NAME=value`
/// words that set the command's environment, and whether it reads a duration before the command
/// (`timeout 5 git`).
struct Wrapper {
    name: &'static str,
    options: &'static [WrapperOption],
    assignments: Assignments,
    extra_option: ExtraOption,
    takes_duration: bool,
}

/// An option word a wrapper reads outside its option table.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExtraOption {
    /// Reads no option word outside its table.
    None,
    /// One lone `-` after its options, a synonym for `-i` (`env - A=1 git`).
    LoneDash,
    /// A numeric adjustment among its options, `-N`, `--N` or `-+N` (`nice -5 git`).
    Adjustment,
}

/// Where a wrapper reads `NAME=value` words.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Assignments {
    /// Nowhere.
    None,
    /// After its options, unless they end at `--` (`sudo`).
    UnlessDoubleDash,
    /// After its options, whether or not they end at `--` (`env`).
    Always,
}

/// One option of a wrapper, by its short letter, its long name or both.
struct WrapperOption {
    short: Option<char>,
    long: Option<&'static str>,
    effect: Effect,
}

/// What an option does to the scan for the wrapper's command.
#[derive(Clone, Copy)]
enum Effect {
    /// Takes no value.
    Flag,
    /// Takes a value: the rest of its word or the next word (`-uroot`, `-u root`), or a long
    /// option's value after `=` or in the next word (`--user=root`, `--user root`).
    Value,
    /// Takes a value only after `=` in its own word (`--block-signal=INT`).
    InlineValue,
    /// Runs no command, so the wrapper is the stage's program (`command -v jq`).
    RunsNothing,
    /// Holds the command in its value, which isn't read (`env -S 'git status'`).
    HidesCommand,
}

use Effect::{Flag, HidesCommand, InlineValue, RunsNothing, Value};

impl WrapperOption {
    const fn both(short: char, long: &'static str, effect: Effect) -> Self {
        Self {
            short: Some(short),
            long: Some(long),
            effect,
        }
    }

    const fn short(short: char, effect: Effect) -> Self {
        Self {
            short: Some(short),
            long: None,
            effect,
        }
    }

    const fn long(long: &'static str, effect: Effect) -> Self {
        Self {
            short: None,
            long: Some(long),
            effect,
        }
    }
}

/// Wrappers stripped before the program is read, as atuin's command stats strip them, each with
/// the options of bash 5's builtins, GNU coreutils 9.7, GNU time, `OpenBSD` doas, and sudo 1.9
/// and sudo-rs. An option none of them takes, or a long option abbreviated, which sudo-rs
/// refuses, leaves the program unknown.
const WRAPPERS: &[Wrapper] = &[
    Wrapper {
        name: "command",
        options: &[
            WrapperOption::short('p', Flag),
            WrapperOption::short('v', RunsNothing),
            WrapperOption::short('V', RunsNothing),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "doas",
        options: &[
            WrapperOption::short('n', Flag),
            WrapperOption::short('s', Flag),
            WrapperOption::short('a', Value),
            WrapperOption::short('u', Value),
            // `-C` checks a config file and `-L` clears the persisted login.
            WrapperOption::short('C', RunsNothing),
            WrapperOption::short('L', RunsNothing),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "env",
        options: &[
            WrapperOption::both('i', "ignore-environment", Flag),
            WrapperOption::both('0', "null", Flag),
            WrapperOption::both('v', "debug", Flag),
            WrapperOption::long("list-signal-handling", Flag),
            WrapperOption::both('a', "argv0", Value),
            WrapperOption::both('C', "chdir", Value),
            WrapperOption::both('u', "unset", Value),
            WrapperOption::long("block-signal", InlineValue),
            WrapperOption::long("default-signal", InlineValue),
            WrapperOption::long("ignore-signal", InlineValue),
            WrapperOption::both('S', "split-string", HidesCommand),
        ],
        assignments: Assignments::Always,
        extra_option: ExtraOption::LoneDash,
        takes_duration: false,
    },
    Wrapper {
        name: "exec",
        options: &[
            WrapperOption::short('c', Flag),
            WrapperOption::short('l', Flag),
            WrapperOption::short('a', Value),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "nice",
        options: &[WrapperOption::both('n', "adjustment", Value)],
        assignments: Assignments::None,
        extra_option: ExtraOption::Adjustment,
        takes_duration: false,
    },
    Wrapper {
        name: "nohup",
        options: &[],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "stdbuf",
        options: &[
            WrapperOption::both('i', "input", Value),
            WrapperOption::both('o', "output", Value),
            WrapperOption::both('e', "error", Value),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "sudo",
        options: &[
            WrapperOption::both('A', "askpass", Flag),
            WrapperOption::both('B', "bell", Flag),
            WrapperOption::both('b', "background", Flag),
            WrapperOption::short('E', Flag),
            WrapperOption::both('H', "set-home", Flag),
            WrapperOption::both('i', "login", Flag),
            WrapperOption::both('k', "reset-timestamp", Flag),
            WrapperOption::both('N', "no-update", Flag),
            WrapperOption::both('n', "non-interactive", Flag),
            WrapperOption::both('P', "preserve-groups", Flag),
            WrapperOption::both('S', "stdin", Flag),
            WrapperOption::both('s', "shell", Flag),
            WrapperOption::both('a', "auth-type", Value),
            WrapperOption::both('C', "close-from", Value),
            WrapperOption::both('c', "login-class", Value),
            WrapperOption::both('D', "chdir", Value),
            WrapperOption::both('g', "group", Value),
            WrapperOption::long("host", Value),
            WrapperOption::both('p', "prompt", Value),
            WrapperOption::both('R', "chroot", Value),
            WrapperOption::both('r', "role", Value),
            WrapperOption::both('T', "command-timeout", Value),
            WrapperOption::both('t', "type", Value),
            WrapperOption::both('U', "other-user", Value),
            WrapperOption::both('u', "user", Value),
            WrapperOption::long("preserve-env", InlineValue),
            // Editing files, listing privileges, help, version and timestamp upkeep.
            WrapperOption::both('e', "edit", RunsNothing),
            WrapperOption::both('h', "help", RunsNothing),
            WrapperOption::both('K', "remove-timestamp", RunsNothing),
            WrapperOption::both('l', "list", RunsNothing),
            WrapperOption::both('V', "version", RunsNothing),
            WrapperOption::both('v', "validate", RunsNothing),
        ],
        assignments: Assignments::UnlessDoubleDash,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "time",
        options: &[
            WrapperOption::both('a', "append", Flag),
            WrapperOption::both('p', "portability", Flag),
            WrapperOption::both('q', "quiet", Flag),
            WrapperOption::both('v', "verbose", Flag),
            WrapperOption::both('f', "format", Value),
            WrapperOption::both('o', "output", Value),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: false,
    },
    Wrapper {
        name: "timeout",
        options: &[
            WrapperOption::both('f', "foreground", Flag),
            WrapperOption::both('p', "preserve-status", Flag),
            WrapperOption::both('v', "verbose", Flag),
            WrapperOption::both('k', "kill-after", Value),
            WrapperOption::both('s', "signal", Value),
        ],
        assignments: Assignments::None,
        extra_option: ExtraOption::None,
        takes_duration: true,
    },
];

/// Programs whose next word names what they do (`git status`, `cargo test`); every other
/// program's arguments stay content.
const SUBCOMMAND_PROGRAMS: &[&str] = &[
    "apt",
    "apt-get",
    "brew",
    "bun",
    "cargo",
    "composer",
    "deno",
    "docker",
    "dotnet",
    "entire",
    "gcloud",
    "gh",
    "git",
    "go",
    "helm",
    "jj",
    "just",
    "kubectl",
    "make",
    "mise",
    "npm",
    "npx",
    "pip",
    "pip3",
    "pnpm",
    "podman",
    "poetry",
    "rustup",
    "scry",
    "systemctl",
    "terraform",
    "uv",
    "vp",
    "yarn",
];

/// Subcommands whose next word names what they do (`gh pr create`, `gh pr view`), kept with it
/// as one two-word subcommand, as [`scry_schema::PR_CREATE_STAGE`] reads it.
const NESTED_SUBCOMMANDS: &[(&str, &str)] = &[("gh", "pr")];

/// The longest subcommand kept; a longer word is an argument, not a name.
const SUBCOMMAND_LEN_MAX: usize = 40;

/// The `core_tool_call_shell` row of bash command line `command`, under `header`.
///
/// Its stages are every simple command in source order, inside lists, pipelines, loops,
/// conditionals, subshells and groups, but not inside command substitutions or function
/// definitions. Never panics: a parser panic gives [`ShellParseStatus::Panicked`], and neither it
/// nor a fatal parse has stages.
pub fn shell_row(header: RowHeader, session_id: SessionId, command: &str) -> ToolCallShellRow {
    let Reading { status, stages } = panic_safe_reading(|| reading(command));
    ToolCallShellRow {
        header,
        session_id,
        parse_status: status,
        stages,
    }
}

/// How a command line parsed, and its stages.
struct Reading {
    status: ShellParseStatus,
    stages: Box<[Option<ShellStage>]>,
}

impl Reading {
    /// A parse that stopped with `status`, so it has no stages.
    fn stopped(status: ShellParseStatus) -> Self {
        Self {
            status,
            stages: Box::default(),
        }
    }
}

/// How bash command line `command` parses, and its stages.
fn reading(command: &str) -> Reading {
    let parsed = Parser::new(command).parse();
    let status = match parsed.status {
        ParseStatus::Clean => ShellParseStatus::Clean,
        ParseStatus::Recovered => ShellParseStatus::Recovered,
        ParseStatus::Fatal => return Reading::stopped(ShellParseStatus::Fatal),
    };
    let mut stages = Vec::new();
    push_seq(&mut stages, &parsed.file.body, command);
    Reading {
        status,
        stages: stages.into(),
    }
}

/// `reading`'s result, or a panicked reading when it panics.
fn panic_safe_reading(reading: impl FnOnce() -> Reading + UnwindSafe) -> Reading {
    panic::catch_unwind(reading).unwrap_or_else(|_| Reading::stopped(ShellParseStatus::Panicked))
}

fn push_seq(stages: &mut Vec<Option<ShellStage>>, seq: &StmtSeq, source: &str) {
    for stmt in &seq.stmts {
        push_stmt(stages, stmt, source);
    }
}

fn push_stmt(stages: &mut Vec<Option<ShellStage>>, stmt: &Stmt, source: &str) {
    match &stmt.command {
        Command::Simple(simple) => {
            // A line of assignments alone (`FOO=1`) runs nothing: shuck gives it an empty name.
            if simple.args.is_empty()
                && static_word_text(&simple.name, source).is_some_and(|name| name.is_empty())
            {
                return;
            }
            stages.push(stage(
                std::iter::once(&simple.name).chain(&simple.args),
                source,
            ));
        }
        Command::Builtin(builtin) => stages.push(Some(named(match builtin {
            BuiltinCommand::Break(_) => "break",
            BuiltinCommand::Continue(_) => "continue",
            BuiltinCommand::Return(_) => "return",
            BuiltinCommand::Exit(_) => "exit",
        }))),
        Command::Decl(decl) => stages.push(Some(named(decl.variant.as_str()))),
        Command::Binary(binary) => {
            push_stmt(stages, &binary.left, source);
            push_stmt(stages, &binary.right, source);
        }
        Command::Compound(compound) => push_compound(stages, compound, source),
        Command::AnonymousFunction(function) => push_stmt(stages, &function.body, source),
        // A definition runs nothing until it is called by name.
        Command::Function(_) => {}
    }
}

fn push_compound(stages: &mut Vec<Option<ShellStage>>, compound: &CompoundCommand, source: &str) {
    match compound {
        CompoundCommand::If(command) => {
            push_seq(stages, &command.condition, source);
            push_seq(stages, &command.then_branch, source);
            for (condition, branch) in &command.elif_branches {
                push_seq(stages, condition, source);
                push_seq(stages, branch, source);
            }
            if let Some(branch) = &command.else_branch {
                push_seq(stages, branch, source);
            }
        }
        CompoundCommand::While(command) => {
            push_seq(stages, &command.condition, source);
            push_seq(stages, &command.body, source);
        }
        CompoundCommand::Until(command) => {
            push_seq(stages, &command.condition, source);
            push_seq(stages, &command.body, source);
        }
        CompoundCommand::Case(command) => {
            for item in &command.cases {
                push_seq(stages, &item.body, source);
            }
        }
        CompoundCommand::Always(command) => {
            push_seq(stages, &command.body, source);
            push_seq(stages, &command.always_body, source);
        }
        CompoundCommand::For(command) => push_seq(stages, &command.body, source),
        CompoundCommand::Repeat(command) => push_seq(stages, &command.body, source),
        CompoundCommand::Foreach(command) => push_seq(stages, &command.body, source),
        CompoundCommand::ArithmeticFor(command) => push_seq(stages, &command.body, source),
        CompoundCommand::Select(command) => push_seq(stages, &command.body, source),
        CompoundCommand::Subshell(seq) | CompoundCommand::BraceGroup(seq) => {
            push_seq(stages, seq, source);
        }
        CompoundCommand::Time(command) => {
            if let Some(timed) = &command.command {
                push_stmt(stages, timed, source);
            }
        }
        CompoundCommand::Coproc(command) => push_stmt(stages, &command.body, source),
        // `(( … ))` and `[[ … ]]` are expressions, not programs.
        CompoundCommand::Arithmetic(_) | CompoundCommand::Conditional(_) => {}
    }
}

/// A stage for a shell keyword or builtin with its own syntax.
fn named(program: &str) -> ShellStage {
    ShellStage {
        program: program.into(),
        subcommand: None,
    }
}

/// The stage of a simple command's words: its program after wrappers, and its subcommand;
/// `None` when its program isn't knowable.
fn stage<'a>(words: impl IntoIterator<Item = &'a Word>, source: &'a str) -> Option<ShellStage> {
    let words: Vec<ArgvWord<'_>> = words
        .into_iter()
        .map(|word| ArgvWord::new(word, source))
        .collect();
    let start = match program(&words) {
        Program::Word(start) => start,
        Program::Wrapper(name) => return Some(named(name)),
        Program::Unknown => return None,
    };
    // Any word but a plain command name may be an argument, so it isn't kept.
    let program = words
        .get(start)?
        .text
        .as_deref()
        .map(basename)
        .filter(|program| is_command_name(program))?;
    let subcommand = SUBCOMMAND_PROGRAMS
        .contains(&program)
        .then(|| words.get(start + 1)?.text.as_deref())
        .flatten()
        .filter(|word| is_subcommand(word));
    let subcommand = subcommand.map(|word| {
        let nested = NESTED_SUBCOMMANDS
            .contains(&(program, word))
            .then(|| words.get(start + 2)?.text.as_deref())
            .flatten()
            .filter(|nested| is_subcommand(nested));
        match nested {
            Some(nested) => format!("{word} {nested}").into_boxed_str(),
            None => word.into(),
        }
    });
    Some(ShellStage {
        program: program.into(),
        subcommand,
    })
}

/// Where a simple command's program is, past its wrappers.
enum Program {
    /// The word at this index.
    Word(usize),
    /// The last wrapper itself, which runs no command (`command -v jq`) or has none after it
    /// (`env`, `sudo -u root`).
    Wrapper(&'static str),
    /// Not knowable from the words: an option the wrapper doesn't take, an operand it rejects
    /// (`timeout git log`), or a command an option holds (`env -S 'git status'`).
    Unknown,
}

fn program(words: &[ArgvWord<'_>]) -> Program {
    let mut program = Program::Word(0);
    while let Program::Word(index) = program
        && let Some(ArgvWord {
            text: Some(name), ..
        }) = words.get(index)
        && let Some(wrapper) = WRAPPERS.iter().find(|w| w.name == basename(name))
    {
        program = wrapper.program_after(words, index + 1);
    }
    program
}

/// A simple command's word as the program it runs receives it.
struct ArgvWord<'a> {
    /// Its text after quote removal, or `None` when it holds an expansion.
    text: Option<Cow<'a, str>>,
    /// Whether its static start holds `=`, which `env` and `sudo` read as a `NAME=value` word
    /// even when the value expands (`PATH="$HOME/bin:$PATH"`).
    is_assignment: bool,
}

impl<'a> ArgvWord<'a> {
    fn new(word: &'a Word, source: &'a str) -> Self {
        Self {
            // A command name's decoding is bash's quote removal, which every word gets.
            text: static_command_name_text(word, source),
            is_assignment: equals_before_expansion(&word.parts, source) == ControlFlow::Break(true),
        }
    }
}

/// Whether `parts` hold `=` before their first expansion (`Break`), or neither (`Continue`).
fn equals_before_expansion(parts: &[WordPartNode], source: &str) -> ControlFlow<bool> {
    for part in parts {
        let text = match &part.kind {
            WordPart::Literal(text) => text.as_str(source, part.span),
            WordPart::SingleQuoted { value, .. } => value.slice(source),
            WordPart::DoubleQuoted { parts, .. } => {
                equals_before_expansion(parts, source)?;
                continue;
            }
            _ => return ControlFlow::Break(false),
        };
        if text.contains('=') {
            return ControlFlow::Break(true);
        }
    }
    ControlFlow::Continue(())
}

/// Whether `spelling`, after an option's first `-`, is nice's numeric adjustment: digits after
/// at most one sign (`5`, `-5`, `+5`).
fn is_adjustment(spelling: &str) -> bool {
    let digits = spelling.strip_prefix(['-', '+']).unwrap_or(spelling);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `word` is GNU timeout's duration: a nonnegative number with at most one `s`, `m`,
/// `h` or `d` suffix (`5`, `1.5m`).
fn is_duration(word: &str) -> bool {
    let number = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
    number.parse::<f64>().is_ok_and(|amount| amount >= 0.0)
}

impl Wrapper {
    /// Where the program it runs is among `words`, from `index` on: past its options, the
    /// `NAME=value` words it takes and its duration.
    fn program_after(&self, words: &[ArgvWord<'_>], mut index: usize) -> Program {
        // Its options end at `--` or at the first word that isn't one.
        let mut assignments = self.assignments;
        while let Some(ArgvWord {
            text: Some(word), ..
        }) = words.get(index)
        {
            if word == "--" {
                index += 1;
                if assignments == Assignments::UnlessDoubleDash {
                    assignments = Assignments::None;
                }
                break;
            }
            let Some(spelling) = word.strip_prefix('-').filter(|rest| !rest.is_empty()) else {
                break;
            };
            if self.extra_option == ExtraOption::Adjustment && is_adjustment(spelling) {
                index += 1;
                continue;
            }
            match self.option_word_count(spelling) {
                ControlFlow::Continue(word_count) => index += word_count,
                ControlFlow::Break(program) => return program,
            }
        }
        if self.extra_option == ExtraOption::LoneDash
            && words
                .get(index)
                .is_some_and(|word| word.text.as_deref() == Some("-"))
        {
            index += 1;
        }
        if assignments != Assignments::None {
            while words.get(index).is_some_and(|word| word.is_assignment) {
                index += 1;
            }
        }
        if self.takes_duration {
            // GNU timeout rejects a word that isn't a duration and runs nothing.
            if let Some(ArgvWord {
                text: Some(word), ..
            }) = words.get(index)
                && !is_duration(word)
            {
                return Program::Unknown;
            }
            index += 1;
        }
        if index < words.len() {
            Program::Word(index)
        } else {
            Program::Wrapper(self.name)
        }
    }

    /// How many words the option spelled `spelling` after its first `-` takes, or the program
    /// it decides.
    fn option_word_count(&self, spelling: &str) -> ControlFlow<Program, usize> {
        let stop = |effect: Option<Effect>| match effect {
            Some(RunsNothing) => ControlFlow::Break(Program::Wrapper(self.name)),
            Some(Flag | Value | InlineValue | HidesCommand) | None => {
                ControlFlow::Break(Program::Unknown)
            }
        };
        if let Some(long) = spelling.strip_prefix('-') {
            let (name, has_value) = long
                .split_once('=')
                .map_or((long, false), |(name, _)| (name, true));
            let effect = self
                .options
                .iter()
                .find(|option| option.long == Some(name))
                .map(|option| option.effect);
            return match (effect, has_value) {
                (Some(Value), false) => ControlFlow::Continue(2),
                (Some(Value | InlineValue), true) | (Some(Flag | InlineValue), false) => {
                    ControlFlow::Continue(1)
                }
                // A flag given a value is refused.
                (Some(Flag | RunsNothing | HidesCommand) | None, _) => stop(effect),
            };
        }
        // A cluster of short options (`-Eu`), whose value-taking letter takes the rest of the
        // word, or the next word when it is the last letter.
        for (at, letter) in spelling.char_indices() {
            let effect = self
                .options
                .iter()
                .find(|option| option.short == Some(letter))
                .map(|option| option.effect);
            match effect {
                Some(Flag) => {}
                Some(Value) => {
                    let is_last = at + letter.len_utf8() == spelling.len();
                    return ControlFlow::Continue(if is_last { 2 } else { 1 });
                }
                Some(InlineValue | RunsNothing | HidesCommand) | None => return stop(effect),
            }
        }
        ControlFlow::Continue(1)
    }
}

/// A path's last component: `/usr/bin/git` runs `git`.
fn basename(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(program)
}

/// Whether `word` names a command (`git`, `deploy.sh`): not empty, an option, an assignment or a
/// path, and with no whitespace.
fn is_command_name(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && !word.contains(|c: char| c.is_whitespace() || c == '=' || c == '/')
}

/// Whether `word` can be kept as a subcommand: a plain lower-case name (`status`, `run-tests`)
/// of at most [`SUBCOMMAND_LEN_MAX`] bytes, not an option, path or assignment.
fn is_subcommand(word: &str) -> bool {
    word.len() <= SUBCOMMAND_LEN_MAX
        && word.starts_with(|c: char| c.is_ascii_lowercase())
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn keeps_a_subcommand_only_when_it_is_a_plain_lower_case_name() {
        let long = "a".repeat(SUBCOMMAND_LEN_MAX + 1);
        let cases = [
            ("build-std", true),
            ("test_all", true),
            ("v2", true),
            ("status", true),
            ("2fa", false),
            ("Status", false),
            ("status!", false),
            ("-v", false),
            ("a/b", false),
            (long.as_str(), false),
        ];
        for (word, expected) in cases {
            assert_eq!(is_subcommand(word), expected, "{word}");
        }
    }

    /// The (program, subcommand) pairs of `command`'s stages.
    fn stages(command: &str) -> Vec<(Option<String>, Option<String>)> {
        reading(command)
            .stages
            .iter()
            .map(|stage| {
                stage.as_ref().map_or((None, None), |stage| {
                    (
                        Some(stage.program.to_string()),
                        stage.subcommand.as_deref().map(str::to_owned),
                    )
                })
            })
            .collect()
    }

    fn pair(program: &str, subcommand: Option<&str>) -> (Option<String>, Option<String>) {
        (Some(program.to_owned()), subcommand.map(str::to_owned))
    }

    #[test]
    fn reads_every_stage_of_lists_and_pipelines() {
        assert_eq!(
            stages("cd crates && cargo test -p scry-schema 2>&1 | tail -20; git status"),
            [
                pair("cd", None),
                pair("cargo", Some("test")),
                pair("tail", None),
                pair("git", Some("status")),
            ]
        );
    }

    #[test]
    fn keeps_the_second_word_of_a_nested_subcommand() {
        let (create_program, create_subcommand) = scry_schema::PR_CREATE_STAGE;
        assert_programs(&[
            (
                "gh pr create --fill",
                Some(create_program),
                Some(create_subcommand),
            ),
            ("gh pr view 201 --json state", Some("gh"), Some("pr view")),
            ("gh pr list", Some("gh"), Some("pr list")),
            ("gh pr --help", Some("gh"), Some("pr")),
            ("gh pr", Some("gh"), Some("pr")),
            ("gh issue view 3", Some("gh"), Some("issue")),
            ("git pr create", Some("git"), Some("pr")),
        ]);
    }

    #[test]
    fn strips_assignments_and_wrappers_before_the_program() {
        assert_eq!(
            stages("FOO=1 sudo -u root env -i BAR=2 timeout -s KILL 60 nice -n 5 /usr/bin/git log"),
            [pair("git", Some("log"))]
        );
    }

    /// Asserts that each command line runs one stage, the program and subcommand given beside
    /// it; each case's answer is what the real wrapper runs for that argv.
    fn assert_programs(cases: &[(&str, Option<&str>, Option<&str>)]) {
        for &(command, program, subcommand) in cases {
            let expected = (program.map(str::to_owned), subcommand.map(str::to_owned));
            assert_eq!(stages(command), [expected], "{command}");
        }
    }

    #[test]
    fn skips_each_wrappers_options_and_their_values() {
        assert_programs(&[
            ("sudo -Eu postgres psql -c 'select 1'", Some("psql"), None),
            ("sudo -uroot git log", Some("git"), Some("log")),
            ("sudo --user deploy make build", Some("make"), Some("build")),
            ("sudo --user=deploy make build", Some("make"), Some("build")),
            ("sudo -n -g wheel -- git log", Some("git"), Some("log")),
            ("env -iu FOO git log", Some("git"), Some("log")),
            ("env -uFOO git log", Some("git"), Some("log")),
            ("env --unset FOO git log", Some("git"), Some("log")),
            ("env --unset=FOO git log", Some("git"), Some("log")),
            ("env -C / git log", Some("git"), Some("log")),
            ("env --block-signal git log", Some("git"), Some("log")),
            ("env --block-signal=INT git log", Some("git"), Some("log")),
            ("stdbuf -o L git log", Some("git"), Some("log")),
            ("stdbuf -oL git log", Some("git"), Some("log")),
            ("stdbuf --output=L git log", Some("git"), Some("log")),
            ("stdbuf -i0 -e L git log", Some("git"), Some("log")),
            ("timeout -sKILL 5 git log", Some("git"), Some("log")),
            ("timeout --signal=KILL 5 git log", Some("git"), Some("log")),
            ("timeout -k 1 -s KILL 5 git log", Some("git"), Some("log")),
            ("timeout -fv 5 git log", Some("git"), Some("log")),
            ("timeout 1.5m git log", Some("git"), Some("log")),
            ("nice -n5 git log", Some("git"), Some("log")),
            ("nice --adjustment=5 git log", Some("git"), Some("log")),
            ("nice -5 git log", Some("git"), Some("log")),
            ("nice --5 git log", Some("git"), Some("log")),
            ("nice -+5 git log", Some("git"), Some("log")),
            ("nice -n 1 -5 git log", Some("git"), Some("log")),
            ("nohup -- git push", Some("git"), Some("push")),
            (
                "/usr/bin/time -f %e -o out git log",
                Some("git"),
                Some("log"),
            ),
            ("/usr/bin/time -ao out git log", Some("git"), Some("log")),
            (
                "/usr/bin/time --format=%e git log",
                Some("git"),
                Some("log"),
            ),
            ("exec -a name git log", Some("git"), Some("log")),
            ("exec -aname git log", Some("git"), Some("log")),
            ("exec -cl git log", Some("git"), Some("log")),
            ("command -p git log", Some("git"), Some("log")),
            ("doas -u root git log", Some("git"), Some("log")),
            ("doas -a passwd git log", Some("git"), Some("log")),
        ]);
    }

    #[test]
    fn skips_the_assignments_env_and_sudo_take() {
        assert_programs(&[
            (
                "sudo GITHUB_TOKEN=ghp_secretvalue ./deploy.sh",
                Some("deploy.sh"),
                None,
            ),
            (
                "sudo AWS_SECRET_ACCESS_KEY=abc123 aws s3 ls",
                Some("aws"),
                None,
            ),
            (
                "env -- API_TOKEN=secret git status",
                Some("git"),
                Some("status"),
            ),
            ("env -i A=1 B=2 git status", Some("git"), Some("status")),
            ("env =x git status", Some("git"), Some("status")),
            ("env - A=1 git status", Some("git"), Some("status")),
            ("env -i -- - A=1 git status", Some("git"), Some("status")),
            (
                "env PATH=\"$HOME/bin:$PATH\" cargo test",
                Some("cargo"),
                Some("test"),
            ),
            ("env \"A=$x\" B=$y git log", Some("git"), Some("log")),
            (
                "sudo TOKEN=\"$(cat t)\" ./deploy.sh",
                Some("deploy.sh"),
                None,
            ),
            // GNU env reads one lone `-`, before the assignments, so the next is its command.
            ("env - -i git status", None, None),
            ("env - - git status", None, None),
            ("env A=1 - git status", None, None),
            // A `=` after an expansion doesn't make the word an assignment.
            ("env $x=1 git status", None, None),
            // sudo reads none after `--`, so the assignment is its command.
            ("sudo -u root -- API_TOKEN=secret git log", None, None),
        ]);
    }

    #[test]
    fn a_wrapper_that_runs_no_command_is_the_program() {
        assert_programs(&[
            ("command -v jq", Some("command"), None),
            ("command -V jq", Some("command"), None),
            ("command -pv jq", Some("command"), None),
            ("sudo -l make", Some("sudo"), None),
            ("sudo -e /etc/hosts", Some("sudo"), None),
            ("sudo --list make", Some("sudo"), None),
        ]);
        assert_eq!(
            stages("command -v jq >/dev/null && jq .a f"),
            [pair("command", None), pair("jq", None)]
        );
    }

    #[test]
    fn an_option_the_wrapper_doesnt_take_or_one_holding_the_command_leaves_no_program() {
        assert_programs(&[
            ("env -S 'git status' extra", None, None),
            ("env -S'git status'", None, None),
            ("env --split-string='git status' extra", None, None),
            ("env -x git log", None, None),
            ("sudo -x root make", None, None),
            // sudo-rs refuses an abbreviated long option.
            ("sudo --us root make", None, None),
            ("env --null=1 git log", None, None),
            // GNU nice reads an adjustment only as digits after at most one sign.
            ("nice -5x git log", None, None),
            ("nice ---5 git log", None, None),
            // GNU timeout reads its options before the duration only.
            ("timeout 5 -s KILL git log", None, None),
        ]);
    }

    #[test]
    fn a_timeout_interval_that_isnt_a_duration_leaves_no_program() {
        // GNU timeout rejects a word that isn't a duration and runs nothing.
        assert_programs(&[
            ("timeout git log", None, None),
            ("timeout 5x git log", None, None),
        ]);
    }

    #[test]
    fn keeps_only_a_plain_command_name() {
        assert_programs(&[
            ("./deploy.sh --prod", Some("deploy.sh"), None),
            ("/usr/bin/git log", Some("git"), Some("log")),
            ("'git status' x", None, None),
            ("'A=1' git", None, None),
            ("'-x' git", None, None),
            ("- git", None, None),
            ("sudo 'a b'", None, None),
        ]);
    }

    #[test]
    fn keeps_a_wrapper_with_nothing_after_it() {
        assert_eq!(
            stages("env; sudo -u root"),
            [pair("env", None), pair("sudo", None)]
        );
    }

    #[test]
    fn keeps_no_subcommand_that_is_an_option_path_or_unlisted() {
        assert_eq!(
            stages("git -C repo status; cargo ./x; jq .name f.json; rg 'a b' src"),
            [
                pair("git", None),
                pair("cargo", None),
                pair("jq", None),
                pair("rg", None),
            ]
        );
    }

    #[test]
    fn removes_quotes_and_escapes_from_the_program_and_subcommand() {
        assert_programs(&[
            (r#""git" 'diff' --stat"#, Some("git"), Some("diff")),
            (r"\git status", Some("git"), Some("status")),
            (r"\time git log", Some("git"), Some("log")),
            (r"sudo \git \status", Some("git"), Some("status")),
            // Quoted, the backslash is part of the name bash looks up.
            (r"'\git' status", Some(r"\git"), None),
        ]);
    }

    #[test]
    fn reads_loops_conditionals_and_groups() {
        assert_eq!(
            stages(
                "for f in *.rs; do rg -n x \"$f\"; done; if [ -f a ]; then cat a; else (ls; echo); fi"
            ),
            [
                pair("rg", None),
                pair("[", None),
                pair("cat", None),
                pair("ls", None),
                pair("echo", None),
            ]
        );
    }

    #[test]
    fn reads_heredocs_and_skips_function_bodies() {
        assert_eq!(
            stages("f() { rm -rf /; }\ncat <<'EOF' > out\nhello\nEOF\nFOO=bar"),
            [pair("cat", None)]
        );
    }

    #[test]
    fn an_expanded_program_has_no_name() {
        assert_eq!(stages("$EDITOR notes.md"), [(None, None)]);
    }

    #[test]
    fn each_parse_status_keeps_the_stages_it_read() {
        let cases = [
            (
                "git status",
                ShellParseStatus::Clean,
                vec![pair("git", Some("status"))],
            ),
            // The parser drops the unfinished pipeline and keeps the line before it.
            (
                "git status\nls |",
                ShellParseStatus::Recovered,
                vec![pair("git", Some("status"))],
            ),
            ("echo 'unterminated", ShellParseStatus::Fatal, Vec::new()),
        ];
        for (command, status, expected) in cases {
            assert_eq!(
                (reading(command).status, stages(command)),
                (status, expected),
                "{command:?}"
            );
        }
    }

    #[test]
    fn a_parser_panic_reads_as_panicked_with_no_stages() {
        let Reading { status, stages } = panic_safe_reading(|| panic!("a parser bug"));
        assert_eq!((status, stages.len()), (ShellParseStatus::Panicked, 0));
    }

    // `panic_safe_reading` keeps a parser panic from failing a pass; these check that the pinned
    // parser doesn't panic on these input classes, so a failure is a parser regression to look at.
    proptest! {
        #[test]
        fn the_parser_reads_any_text(command in any::<String>()) {
            let _ = reading(&command);
        }

        #[test]
        fn the_parser_reads_shell_like_text(command in "[a-z $'\"|&;()<>{}=\\\\\n-]{0,80}") {
            let _ = reading(&command);
        }
    }
}
