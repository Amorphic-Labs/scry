//! scry's command as the status line in Claude Code's `settings.json`, set and taken out with
//! every other byte kept.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use scry_pipeline::Roots;
use scry_schema::{ExtId, HarnessKind};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use thiserror::Error;

use crate::capture::{config_dir, shell_path, shell_word};

/// What tells scry's command from another.
const ARGUMENTS: &str = " statusline --format claude-code";
/// Names the config file, before [`ARGUMENTS`].
const CONFIG: &str = " --config ";
/// Names the person's own command, after [`ARGUMENTS`].
const AFTER: &str = " --after ";

/// Why the settings stay as they are.
#[derive(Debug, Error)]
pub enum EditError {
    /// The file holds something else, or a comment.
    #[error("the settings aren't a JSON object")]
    NotAnObject(#[source] serde_json::Error),
    /// The status line has a shape scry doesn't know.
    #[error("the status line in the settings isn't a command")]
    NotACommand,
    /// Removing the entire status line would discard the person's options.
    #[error("the status line has changed; remove scry's command by hand")]
    Changed,
}

/// Claude Code's user settings under `roots`.
pub fn settings_file(roots: &Roots) -> PathBuf {
    roots
        .resolve(&ExtId::from(&HarnessKind::ClaudeCode), &config_dir())
        .join("settings.json")
}

/// The command that prints scry's line: `scry_binary`, on `config_file` when it isn't the default.
pub fn command(scry_binary: &Path, config_file: Option<&Path>) -> String {
    let config = config_file.map(|file| format!("{CONFIG}{}", shell_word(file)));
    format!(
        "{}{}{ARGUMENTS}",
        shell_word(scry_binary),
        config.unwrap_or_default()
    )
}

/// `settings` with `command` as the status line. One that is there is kept: `command` runs it
/// first.
pub fn install(settings: &str, command: &str) -> Result<String, EditError> {
    let Some(line) = Line::find(settings)? else {
        let open = settings.find('{').expect("an object opens") + 1;
        let (start, rest) = settings.split_at(open);
        let value = format!(
            "{{\n    \"type\": \"command\",\n    \"command\": {},\n    \"refreshInterval\": 10\n  }}",
            quoted(command)
        );
        let comma = if rest.trim_start().starts_with('}') {
            ""
        } else {
            ","
        };
        return Ok(format!("{start}\n  \"statusLine\": {value}{comma}{rest}"));
    };
    let own = match line.scrys() {
        Some(Scrys { own, .. }) => own,
        None => Some(line.command.to_string()),
    };
    let after = own.map(|own| format!("{AFTER}{}", shell_word(Path::new(&own))));
    let command = format!("{command}{}", after.unwrap_or_default());
    Ok(replaced(settings, line.command_range, &quoted(&command)))
}

/// `settings` without scry's command, and with the person's own status line as it was.
///
/// They come back the same when scry's isn't there. `copy` holds the settings from before, whose
/// bytes come back when nothing else changed since.
pub fn uninstall(settings: &str, copy: Option<&str>) -> Result<String, EditError> {
    let Some(line) = Line::find(settings)? else {
        return Ok(settings.to_owned());
    };
    let Some(Scrys { command, own }) = line.scrys() else {
        return Ok(settings.to_owned());
    };
    if let Some(copy) = copy
        && install(copy, command).is_ok_and(|installed| installed == settings)
    {
        return Ok(copy.to_owned());
    }
    if let Some(own) = own {
        return Ok(replaced(settings, line.command_range, &quoted(&own)));
    }
    // A settings editor may have reordered the keys or dropped the default interval.
    let fields: BTreeMap<String, &RawValue> =
        serde_json::from_str(&settings[line.range.clone()]).map_err(EditError::NotAnObject)?;
    if fields.iter().any(|(name, value)| match name.as_str() {
        "command" | "type" => false,
        "refreshInterval" => value.get() != "10",
        _ => true,
    }) {
        return Err(EditError::Changed);
    }
    let Range { start, end } = line.range;
    let before = settings[..start]
        .trim_end()
        .strip_suffix(':')
        .and_then(|before| before.trim_end().strip_suffix("\"statusLine\""))
        .ok_or(EditError::NotACommand)?
        .trim_end();
    let rest = &settings[end..];
    Ok(match rest.trim_start().strip_prefix(',') {
        Some(rest) => format!("{before}{rest}"),
        None => format!("{}{rest}", before.strip_suffix(',').unwrap_or(before)),
    })
}

/// Where Claude Code finds the settings of the whole machine.
pub const MANAGED_DIR: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/ClaudeCode"
} else {
    "/etc/claude-code"
};

/// What the organization's account last sent, beside the person's settings.
const REMOTE: &str = "remote-settings.json";
/// Says whether the weaker of the managed settings count too.
const SOURCES: &str = "managedSourcesBehavior";

/// Whose settings a file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The person's, for every project.
    User,
    /// A project's, shared or the person's own, which win over the user's.
    Project,
    /// The machine's or the organization's, which win over all others.
    Managed,
}

/// What keeps the line of the person's settings at `user` from showing in `folder`: each setting
/// with the file it stands in.
///
/// `home` is the person's folder and `managed` the machine's. A file named with `--settings` and
/// device management aren't looked at.
pub fn hiding(
    user: &Path,
    folder: &Path,
    home: &Path,
    managed: &Path,
) -> Vec<(&'static str, Scope, PathBuf)> {
    let mut files: Vec<_> = files_read(user, folder, home, managed)
        .into_iter()
        .filter_map(|(scope, file)| {
            let text = fs::read_to_string(&file).ok()?;
            // Claude Code skips settings that don't parse.
            let keys: BTreeMap<String, Value> = serde_json::from_str(&text).ok()?;
            Some((scope, file, text, keys))
        })
        .collect();
    // Delivery controls alone don't select a policy. When policies merge, either source
    // can require managed hooks, even if the other explicitly allows user hooks.
    if let Some((Scope::Managed, first, _, keys)) = files.first_mut()
        && first.ends_with(REMOTE)
    {
        if keys.get(SOURCES).is_some_and(|sources| sources == "merge") {
            if keys.get("allowManagedHooksOnly").and_then(Value::as_bool) == Some(false) {
                keys.remove("allowManagedHooksOnly");
            }
        } else if keys
            .keys()
            .any(|key| !matches!(key.as_str(), SOURCES | "wslInheritsWindowsSettings"))
        {
            let mut is_first = true;
            files.retain(|(scope, ..)| std::mem::take(&mut is_first) || *scope != Scope::Managed);
        }
    }
    // The strongest file that has a setting decides it.
    let decided = |setting: &'static str, hides: &dyn Fn(Scope, &str, &Value) -> bool| {
        let has = |(_, _, _, keys): &&(_, _, _, BTreeMap<_, _>)| keys.contains_key(setting);
        let (scope, file, text, keys) = files.iter().find(has)?;
        hides(*scope, text, &keys[setting]).then(|| (setting, *scope, file.clone()))
    };
    let is_on = |_, _: &str, value: &Value| *value == true;
    // Only the managed files can set this one, and they are the strongest.
    let is_managed = |scope, _: &str, value: &Value| scope == Scope::Managed && *value == true;
    let is_another = |scope, text: &str, _: &Value| scope != Scope::User && !runs_scry(text);
    [
        decided("disableAllHooks", &is_on),
        decided("allowManagedHooksOnly", &is_managed),
        decided("statusLine", &is_another),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn runs_scry(settings: &str) -> bool {
    Line::find(settings).is_ok_and(|line| line.is_some_and(|line| line.scrys().is_some()))
}

/// The settings files Claude Code reads in `folder`, the strongest first.
fn files_read(user: &Path, folder: &Path, home: &Path, managed: &Path) -> Vec<(Scope, PathBuf)> {
    let mut files = vec![(Scope::Managed, user.with_file_name(REMOTE))];
    let dropped_in = fs::read_dir(managed.join("managed-settings.d"));
    let mut dropped_in: Vec<_> = dropped_in
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with(".json") && !name.starts_with('.')
        })
        .collect();
    // The last by name wins.
    dropped_in.sort();
    dropped_in.reverse();
    dropped_in.push(managed.join("managed-settings.json"));
    files.extend(dropped_in.into_iter().map(|file| (Scope::Managed, file)));

    // The folder comes with its links followed, and a home folder can be behind one.
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let (home, user_file) = (real(home), real(user));
    let repository = folder
        .ancestors()
        .find(|folder| folder.join(".git").exists())
        .map(main_checkout)
        .filter(|root| *root != home);
    let local = repository.map(|root| root.join(".claude/settings.local.json"));
    let here =
        ["settings.local.json", "settings.json"].map(|name| folder.join(".claude").join(name));
    let project = local
        .into_iter()
        .chain(here)
        .filter(|file| real(file) != user_file);
    files.extend(project.map(|file| (Scope::Project, file)));
    files.push((Scope::User, user.to_owned()));
    files
}

/// The repository's own folder, when `root` is that of a linked worktree.
fn main_checkout(root: &Path) -> PathBuf {
    let common = || {
        let link = fs::read_to_string(root.join(".git")).ok()?;
        let git_dir = root.join(link.strip_prefix("gitdir:")?.trim());
        let common = fs::read_to_string(git_dir.join("commondir")).ok()?;
        let common = fs::canonicalize(git_dir.join(common.trim())).ok()?;
        Some(common.parent()?.to_owned())
    };
    common().unwrap_or_else(|| root.to_owned())
}

/// Whether `settings` set nothing.
pub fn is_empty(settings: &str) -> bool {
    serde_json::from_str::<BTreeMap<Cow<'_, str>, &RawValue>>(settings)
        .is_ok_and(|settings| settings.is_empty())
}

/// The status line of some settings, and where in their text it stands.
struct Line {
    command: Box<str>,
    range: Range<usize>,
    command_range: Range<usize>,
}

/// A status line that is scry's.
struct Scrys<'a> {
    /// The command without the person's own.
    command: &'a str,
    /// The person's own, which it runs first.
    own: Option<String>,
}

impl Line {
    fn find(settings: &str) -> Result<Option<Self>, EditError> {
        #[derive(Deserialize)]
        struct Fields<'a> {
            #[serde(rename = "type")]
            kind: Box<str>,
            #[serde(borrow)]
            command: &'a RawValue,
        }
        let keys: BTreeMap<Cow<'_, str>, &RawValue> =
            serde_json::from_str(settings).map_err(EditError::NotAnObject)?;
        let Some(value) = keys.get("statusLine") else {
            return Ok(None);
        };
        let fields: Fields<'_> =
            serde_json::from_str(value.get()).map_err(|_| EditError::NotACommand)?;
        let command =
            serde_json::from_str(fields.command.get()).map_err(|_| EditError::NotACommand)?;
        if &*fields.kind != "command" {
            return Err(EditError::NotACommand);
        }
        let range = |value: &RawValue| {
            let start = value.get().as_ptr().addr() - settings.as_ptr().addr();
            start..start + value.get().len()
        };
        Ok(Some(Self {
            command,
            range: range(value),
            command_range: range(fields.command),
        }))
    }

    /// The command as scry's, as [`command`] and [`install`] write it; `None` for any other.
    fn scrys(&self) -> Option<Scrys<'_>> {
        let (program, after) = self.command.split_once(ARGUMENTS)?;
        let (binary, config) = match program.split_once(CONFIG) {
            Some((binary, config)) => (binary, Some(config)),
            None => (program, None),
        };
        let binary = shell_path(binary)?;
        if let Some(config) = config {
            shell_path(config)?;
        }
        let own = match after {
            "" => None,
            after => Some(shell_path(after.strip_prefix(AFTER)?)?),
        };
        let is_scry = Path::new(&binary).file_name() == Some("scry".as_ref());
        is_scry.then(|| Scrys {
            command: &self.command[..program.len() + ARGUMENTS.len()],
            own,
        })
    }
}

fn replaced(text: &str, range: Range<usize>, with: &str) -> String {
    format!("{}{with}{}", &text[..range.start], &text[range.end..])
}

/// `text` as a JSON string.
fn quoted(text: &str) -> String {
    serde_json::to_string(text).expect("text serializes")
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const SCRY: &str = "/opt/scry statusline --format claude-code";

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).expect("JSON")
    }

    #[test]
    fn the_command_is_added_to_settings_without_a_status_line() {
        let installed = install("{\n  \"model\": \"opus\"\n}\n", SCRY).expect("installs");
        assert_eq!(
            installed,
            "{\n  \"statusLine\": {\n    \"type\": \"command\",\n    \"command\": \
             \"/opt/scry statusline --format claude-code\",\n    \"refreshInterval\": 10\n  },\n  \
             \"model\": \"opus\"\n}\n"
        );
    }

    #[test]
    fn a_status_line_that_is_there_runs_first_and_keeps_its_other_settings() {
        let settings = r#"{ "statusLine": {"padding":0, "command":"echo \"it's\" | tr a-z A-Z", "type":"command"}, "model": "opus" }"#;
        let installed = install(settings, SCRY).expect("installs");
        assert_eq!(
            parsed(&installed),
            json!({
                "model": "opus",
                "statusLine": {
                    "type": "command", "padding": 0,
                    "command": r#"/opt/scry statusline --format claude-code --after 'echo "it'\''s" | tr a-z A-Z'"#,
                },
            })
        );
        assert_eq!(install(&installed, SCRY).expect("installs"), installed);
        let moved = "'/opt/new tools/scry' --config /etc/s.toml statusline --format claude-code";
        let updated = install(&installed, moved).expect("installs");
        assert_eq!(install(settings, moved).expect("installs"), updated);
        assert_eq!(
            uninstall(&updated, Some(settings)).expect("uninstalls"),
            settings
        );
    }

    #[test]
    fn what_the_person_changed_since_stays() {
        let before = "{\n  \"statusLine\": {\"type\": \"command\", \"command\": \"d\\u0061te\"}\n}";
        let installed = install(before, SCRY).expect("installs");
        let changed = installed.replacen("{\n", "{\n  \"model\": \"opus\",\n", 1);
        assert_eq!(
            uninstall(&changed, Some(before)).expect("uninstalls"),
            "{\n  \"model\": \"opus\",\n  \"statusLine\": {\"type\": \"command\", \"command\": \"date\"}\n}"
        );
        let moved =
            json!({ "model": "opus", "statusLine": { "type": "command", "command": SCRY } });
        assert_eq!(
            uninstall(&moved.to_string(), None).expect("uninstalls"),
            json!({ "model": "opus" }).to_string()
        );
    }

    #[test]
    fn uninstall_keeps_options_added_to_scrys_line() {
        let mut settings = parsed(&install("{}", SCRY).expect("installs"));
        settings["statusLine"]["padding"] = json!(4);
        assert!(matches!(
            uninstall(&settings.to_string(), Some("{}")),
            Err(EditError::Changed)
        ));
    }

    #[test]
    fn a_status_line_that_isnt_scrys_is_left_alone() {
        for command in [
            "date",
            "statusline --format claude-code",
            "/opt/other statusline --format claude-code",
            "cd /x && scry statusline --format claude-code",
            "scry statusline --format claude-code | tail -1",
            "scry --config a b statusline --format claude-code",
        ] {
            let settings = json!({ "statusLine": { "type": "command", "command": command } });
            let settings = settings.to_string();
            assert_eq!(
                uninstall(&settings, None).expect("reads"),
                settings,
                "{command}"
            );
        }
    }

    #[test]
    fn settings_of_an_unknown_shape_are_refused() {
        for settings in [
            "",
            "[]",
            "{ // mine\n}",
            r#"{"statusLine":null}"#,
            r#"{"statusLine":{"type":"command"}}"#,
            r#"{"statusLine":{"type":"static","command":"x"}}"#,
        ] {
            assert!(install(settings, SCRY).is_err(), "{settings}");
        }
    }

    proptest! {
        // Without the copy, too: taking the line out again gives back the same bytes.
        #[test]
        fn taking_the_line_out_undoes_adding_it(
            keys in prop::collection::btree_map("[a-z]{1,4}", ".{0,6}", 0..4),
            is_pretty: bool, binary in "/[ a-z'$é]{0,8}/scry", config in prop::option::of("/[ a-z'-]{1,8}"),
            own in prop::option::of(".{0,12}"),
        ) {
            let mut settings = json!(keys);
            if let Some(own) = &own {
                settings["statusLine"] = json!({ "command": own, "type": "command" });
            }
            let text = if is_pretty { format!("{settings:#}\n") } else { settings.to_string() };
            let command = command(Path::new(&binary), config.as_deref().map(Path::new));
            let installed = install(&text, &command).expect("installs");
            let run = parsed(&installed)["statusLine"]["command"].as_str().expect("text").to_owned();
            prop_assert!(run.starts_with(&command));
            prop_assert_eq!(&install(&installed, &command).expect("installs"), &installed);
            prop_assert_eq!(uninstall(&installed, None).expect("uninstalls"), text);
        }

        #[test]
        fn no_settings_panic(text in "[{}\":,a-z ]{0,30}|.*") {
            let _ = install(&text, SCRY);
            let _ = uninstall(&text, None);
            let line = text.replace('"', "'");
            let _ = uninstall(&json!({ "statusLine": { "type": "command", "command": line } }).to_string(), None);
        }
    }
}
