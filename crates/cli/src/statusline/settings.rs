//! `scry statusline install` and `uninstall`: the edit of Claude Code's settings file.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use scry_harness_claude_code::status_line::settings::{self, Scope};
use uuid::Uuid;

use crate::files::{remove_file_if_exists, sync_dir};
use crate::terminal::{AtPath as _, Failure, Next, PathError};

/// Makes `command` the status line in the settings at `file`, with a copy of them beside it, and
/// says what changed.
pub(crate) fn install(file: &Path, command: &str) -> anyhow::Result<String> {
    let (file, _lock) = &for_edit(file)?;
    let before = read(file)?;
    let text = before.as_deref().unwrap_or("{\n}\n");
    let after = settings::install(text, command).with_context(|| cannot_change(file))?;
    // A renamed binary or ambiguous quoted path must never wrap itself on a second install.
    anyhow::ensure!(
        settings::install(&after, command)? == after,
        settings_error("cannot recognize the installed command in", file)
    );
    if after == text {
        return Ok(format!("{} already has scry's line\n", file.display()));
    }
    let mut told = format!("Added scry to {}\n", file.display());
    let copy = copy_of(file);
    // A moved binary keeps the original backup. If the settings disappeared, an old
    // backup must not make uninstall think there was a file to restore.
    if settings::uninstall(text, None).is_ok_and(|without| without == text)
        && read(&copy)? != before
    {
        set_aside(&copy)?;
        if let Some(before) = &before {
            replace(&copy, None, before)?;
        }
    }
    if copy.is_file() {
        writeln!(told, "Saved a copy in {}", copy.display())
            .expect("writing to a String cannot fail");
    }
    replace(file, before.as_deref(), &after)?;
    told.push_str("Run `scry statusline uninstall` to remove it.\n");
    Ok(told)
}

/// Takes scry's line out of the settings, deleting the copy only after restoring its exact text.
pub(crate) fn uninstall(file: &Path) -> anyhow::Result<String> {
    let (file, _lock) = &for_edit(file)?;
    let backup = copy_of(file);
    let (before, copy) = (read(file)?, read(&backup)?);
    let text = before.as_deref().unwrap_or("{}");
    let after = settings::uninstall(text, copy.as_deref()).with_context(|| cannot_change(file))?;
    if after == text {
        return Ok(format!("{} doesn't have scry's line\n", file.display()));
    }
    // Without a copy there was no file before.
    if copy.is_none() && settings::is_empty(&after) {
        check_unchanged(file, before.as_deref())?;
        remove_file_if_exists(file)?;
        sync_dir(parent(file)?)?;
        return Ok(format!(
            "removed {}, which held nothing else\n",
            file.display()
        ));
    }
    replace(file, before.as_deref(), &after)?;
    // An edited backup may be the only copy of the person's changes.
    if copy.as_deref() == Some(&after) && read(&backup)? == copy {
        remove_file_if_exists(&backup)?;
        sync_dir(parent(file)?)?;
    }
    Ok(format!("Removed scry's line from {}\n", file.display()))
}

fn settings_error(what: &'static str, file: &Path) -> Failure {
    let next = Next::run(
        "check the settings file, then see ",
        "scry statusline --help",
        "",
    );
    Failure::of(
        PathError {
            what,
            path: file.to_owned(),
        },
        next,
    )
}

fn cannot_change(file: &Path) -> Failure {
    settings_error("cannot change", file)
}

fn parent(file: &Path) -> anyhow::Result<&Path> {
    file.parent().with_context(|| cannot_change(file))
}

/// Serialize edits on the directory: a lock on the settings would go with the old inode.
fn for_edit(file: &Path) -> anyhow::Result<(PathBuf, File)> {
    let file = match fs::canonicalize(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !file.is_symlink() => file.to_owned(),
        resolved => resolved.with_context(|| cannot_change(file))?,
    };
    let lock = File::open(parent(&file)?).with_context(|| cannot_change(&file))?;
    lock.lock().with_context(|| cannot_change(&file))?;
    if let Ok(metadata) = fs::metadata(&file) {
        anyhow::ensure!(
            metadata.is_file() && !metadata.permissions().readonly(),
            settings_error("expected a writable file at", &file)
        );
    }
    Ok((file, lock))
}

fn copy_of(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".before-scry");
    name.into()
}

/// Renames the `copy` an interrupted run left, if any, to the first free name. Settings from
/// another day may be in no other file.
fn set_aside(copy: &Path) -> anyhow::Result<()> {
    if !copy.exists() {
        return Ok(());
    }
    for number in 1_u32.. {
        let mut name = copy.as_os_str().to_owned();
        name.push(format!("-{number}"));
        // A link, as a rename would replace a file that is there.
        match fs::hard_link(copy, name) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            linked => {
                linked.at("cannot keep", copy)?;
                break;
            }
        }
    }
    remove_file_if_exists(copy)
}

/// What keeps Claude Code from showing the line the settings at `user` have, a line for each
/// setting it reads in `folder` that wins over them.
pub(crate) fn overrides(user: &Path, folder: &Path, home: &Path, managed: &Path) -> String {
    let mut told = String::new();
    for (setting, scope, file) in settings::hiding(user, folder, home, managed) {
        let here = match scope {
            Scope::Project => " in this folder",
            Scope::User | Scope::Managed => "",
        };
        writeln!(
            told,
            "Claude Code won't show it{here} while {} sets {setting}.",
            file.display()
        )
        .expect("writing to a String cannot fail");
    }
    told
}

/// The text of `file`; `None` when there is none.
fn read(file: &Path) -> anyhow::Result<Option<String>> {
    if let Ok(metadata) = file.symlink_metadata() {
        anyhow::ensure!(
            metadata.is_file(),
            settings_error("expected a regular file at", file)
        );
    }
    match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        text => text.map(Some).at("cannot read", file),
    }
}

/// Puts `after` in the place of `file`, whose text was `before`, in one step.
fn replace(file: &Path, before: Option<&str>, after: &str) -> anyhow::Result<()> {
    let folder = parent(file)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "a unique temporary name beside the settings"
    )]
    let new = folder.join(format!(".scry-{}", Uuid::new_v4()));
    let mut out = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)
        .with_context(|| cannot_change(file))?;
    let mut publish = || -> anyhow::Result<()> {
        out.write_all(after.as_bytes())?;
        if before.is_some() {
            out.set_permissions(fs::metadata(file)?.permissions())?;
        }
        out.sync_all()?;
        if before.is_some() {
            check_unchanged(file, before)?;
            fs::rename(&new, file)?;
        } else {
            // Publish a complete file only if nobody else has claimed this name.
            fs::hard_link(&new, file)?;
        }
        Ok(())
    };
    let published = publish();
    if before.is_none() || published.is_err() {
        remove_file_if_exists(&new)?;
    }
    published.with_context(|| cannot_change(file))?;
    sync_dir(folder)
}

fn check_unchanged(file: &Path, before: Option<&str>) -> anyhow::Result<()> {
    anyhow::ensure!(
        read(file)?.as_deref() == before,
        settings_error("the file just changed at", file)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use tempfile::{TempDir, tempdir};

    use super::*;

    const SCRY: &str = "/opt/scry statusline --format claude-code";

    fn settings_with(text: &str) -> (TempDir, PathBuf) {
        let folder = tempdir().expect("a temporary folder");
        let file = folder.path().join("settings.json");
        fs::write(&file, text).expect("writes");
        (folder, file)
    }

    /// The names and texts in `folder`.
    fn held(folder: &TempDir) -> Vec<(String, String)> {
        let mut held: Vec<_> = fs::read_dir(folder.path())
            .expect("lists")
            .map(|entry| {
                let entry = entry.expect("an entry");
                let name = entry.file_name().into_string().expect("UTF-8");
                (name, fs::read_to_string(entry.path()).expect("reads"))
            })
            .collect();
        held.sort();
        held
    }

    #[test]
    fn uninstall_gives_back_the_bytes_install_found() {
        for text in [
            "{}",
            "{ \"model\" : \"opus\" }",
            "{\n\t\"statusLine\": {\"type\": \"command\", \"command\": \"d\\u0061te\\/x 'a'\"}}\r\n",
        ] {
            let (folder, file) = settings_with(text);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("restricts");
            let before = held(&folder);

            install(&file, SCRY).expect("installs");
            let installed = held(&folder);
            let [(name, now), (copy, kept)] = &*installed else {
                panic!("the settings and their copy: {installed:?}");
            };
            assert_eq!(
                (&**name, &**copy),
                ("settings.json", "settings.json.before-scry")
            );
            assert!(now.contains(SCRY), "{now}");
            assert_eq!(kept, text);

            install(&file, SCRY).expect("installs again");
            assert_eq!(held(&folder), installed);
            install(&file, &SCRY.replace("/opt", "/usr/bin")).expect("installs a moved scry");

            uninstall(&file).expect("uninstalls");
            assert_eq!(held(&folder), before);
            let mode = fs::metadata(&file).expect("exists").permissions().mode();
            assert_eq!(mode & 0o777, 0o640);
            uninstall(&file).expect("nothing to take out");
            assert_eq!(held(&folder), before);
        }
    }

    #[test]
    fn a_file_install_made_goes_with_it() {
        let folder = tempdir().expect("a temporary folder");
        let file = folder.path().join("settings.json");
        install(&file, SCRY).expect("installs");
        assert_eq!(held(&folder).len(), 1);
        uninstall(&file).expect("uninstalls");
        assert_eq!(held(&folder), []);
    }

    #[test]
    fn a_copy_left_without_settings_does_not_belong_to_the_next_install() {
        let folder = tempdir().expect("a temporary folder");
        let file = folder.path().join("settings.json");
        fs::write(copy_of(&file), "old").expect("writes");
        install(&file, SCRY).expect("installs");
        uninstall(&file).expect("uninstalls");
        assert_eq!(
            held(&folder),
            [("settings.json.before-scry-1".into(), "old".into())]
        );
    }

    #[test]
    fn an_unrecognized_binary_never_wraps_itself() {
        let (folder, file) = settings_with("{}");
        let before = held(&folder);
        assert!(install(&file, "/opt/other statusline --format claude-code").is_err());
        assert_eq!(held(&folder), before);
    }

    #[test]
    fn install_never_writes_through_an_existing_neighbor() {
        let (folder, file) = settings_with("{}");
        let target = folder.path().join("mine");
        fs::write(&target, "mine").expect("writes");
        let link = copy_of(&file);
        symlink(&target, &link).expect("links");
        install(&file, SCRY).expect_err("refuses");
        assert_eq!(fs::read_to_string(&target).expect("reads"), "mine");
        assert!(link.is_symlink());
    }

    #[test]
    fn a_moved_scry_is_installed_over_a_line_with_other_options() {
        let (folder, file) = settings_with("{}");
        install(&file, SCRY).expect("installs");
        let changed = fs::read_to_string(&file).expect("reads").replace("10", "5");
        fs::write(&file, &changed).expect("writes");
        install(&file, &SCRY.replace("/opt", "/usr/bin")).expect("installs a moved scry");
        let now = fs::read_to_string(&file).expect("reads");
        assert_eq!(now, changed.replace("/opt", "/usr/bin"));
        assert_eq!(held(&folder).len(), 2);
    }

    #[test]
    fn refuse_a_broken_link_or_read_only_settings() {
        let (folder, file) = settings_with("{}");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).expect("restricts");
        assert!(install(&file, SCRY).is_err());
        assert_eq!(fs::read_to_string(&file).expect("reads"), "{}");
        let link = folder.path().join("link");
        symlink(folder.path().join("missing"), &link).expect("links");
        assert!(install(&link, SCRY).is_err());
        assert!(link.is_symlink());
    }

    #[test]
    fn edited_backups_survive_uninstall() {
        let (_folder, file) = settings_with("{}");
        install(&file, SCRY).expect("installs");
        let copy = copy_of(&file);
        fs::write(&copy, "mine").expect("writes");
        uninstall(&file).expect("uninstalls");
        assert_eq!(fs::read_to_string(&copy).expect("reads"), "mine");
    }

    #[test]
    fn an_install_after_an_interrupted_one_works_and_loses_no_copy() {
        let (folder, file) = settings_with("{}");
        let copy = copy_of(&file);
        let installed = settings::install("{}", SCRY).expect("installs");
        let texts = |names: &[&str]| {
            names
                .iter()
                .map(|n| fs::read_to_string(folder.path().join(n)).expect("reads"))
                .collect::<Vec<_>>()
        };
        // It ended before it changed the settings, or an uninstall before it removed the copy.
        fs::write(&copy, "{}").expect("writes");
        install(&file, SCRY).expect("installs");
        assert_eq!(held(&folder).len(), 2);
        assert_eq!(
            texts(&["settings.json", "settings.json.before-scry"]),
            [&*installed, "{}"]
        );

        // The settings changed before the next try, twice.
        for (text, kept) in [("{\"model\": \"opus\"}", 3), ("{\"model\": \"haiku\"}", 4)] {
            fs::write(&file, text).expect("writes");
            install(&file, SCRY).expect("installs");
            assert_eq!(held(&folder).len(), kept);
            assert_eq!(fs::read_to_string(&copy).expect("reads"), text);
        }
        let aside = ["settings.json.before-scry-1", "settings.json.before-scry-2"];
        assert_eq!(texts(&aside), ["{}", "{\"model\": \"opus\"}"]);
        uninstall(&file).expect("uninstalls");
        assert_eq!(held(&folder).len(), 3);
        assert_eq!(texts(&["settings.json"]), ["{\"model\": \"haiku\"}"]);
    }

    #[test]
    fn install_names_the_files_that_win_over_the_users() {
        let home = tempdir().expect("a temporary folder");
        let home = fs::canonicalize(home.path()).expect("exists");
        let at = |name: &str| home.join(name);
        let write = |name: &str, text: &str| {
            fs::create_dir_all(at(name).parent().expect("a folder")).expect("creates");
            fs::write(at(name), text).expect("writes");
        };
        let user = at(".claude/settings.json");
        let told = |folder: &str| overrides(&user, &at(folder), &home, &at("etc"));
        let here = |file, setting| {
            let file = at(file);
            format!(
                "Claude Code won't show it in this folder while {} sets {setting}.\n",
                file.display()
            )
        };
        let line = r#"{"statusLine": {"type": "command", "command": "date"}}"#;
        write(".claude/settings.json", line);
        write("repo/.git/HEAD", "");
        write("repo/app/.claude/keep", "");
        assert_eq!(told("repo/app"), "");
        // In the home folder the user's file is no project's, and a repository there isn't one
        // whose local settings count elsewhere.
        write(".git/HEAD", "");
        write(".claude/settings.local.json", line);
        write("notes/.claude/keep", "");
        assert_eq!(told("notes"), "");
        // Nor when the home folder is behind a link.
        let link = at("link");
        symlink(&home, &link).expect("links");
        let user = link.join(".claude/settings.json");
        assert_eq!(overrides(&user, &at("notes"), &link, &at("etc")), "");
        let own = "notes/.claude/settings.local.json";
        write("notes/.claude/settings.json", line);
        write(own, line);
        assert_eq!(told("notes"), here(own, "statusLine"));

        let (shared, local) = (
            "repo/app/.claude/settings.json",
            "repo/.claude/settings.local.json",
        );
        write(shared, line);
        assert_eq!(told("repo/app"), here(shared, "statusLine"));
        write(local, line);
        assert_eq!(told("repo/app"), here(local, "statusLine"));
        // A linked worktree reads the local settings of the repository's own folder.
        write("repo/.git/worktrees/fix/commondir", "../..\n");
        write(
            "fix/.git",
            &format!("gitdir: {}\n", at("repo/.git/worktrees/fix").display()),
        );
        assert_eq!(told("fix"), here(local, "statusLine"));

        // The stronger file's value counts, also when it turns something back on.
        write(shared, r#"{"disableAllHooks": true}"#);
        write(local, r#"{"disableAllHooks": false}"#);
        assert_eq!(told("repo/app"), "");

        let managed = "etc/managed-settings.d/10-hooks.json";
        for ignored in [
            "etc/managed-settings.d/10-hooks.json.bak",
            "etc/managed-settings.d/.10.json",
        ] {
            write(ignored, r#"{"allowManagedHooksOnly": true}"#);
        }
        assert_eq!(told("repo/app"), "");
        write(managed, r#"{"allowManagedHooksOnly": true}"#);
        assert_eq!(
            told("repo/app"),
            here(managed, "allowManagedHooksOnly").replace(" in this folder", "")
        );
        // The organization's settings leave the machine's unread unless they ask for both.
        let organization = ".claude/remote-settings.json";
        write(organization, r#"{"permissions": {}}"#);
        assert_eq!(told("repo/app"), "");
        write(
            organization,
            r#"{"permissions": {}, "managedSourcesBehavior": "merge"}"#,
        );
        assert!(told("repo/app").contains("10-hooks.json"));
        for remote in [
            r#"{"wslInheritsWindowsSettings":true}"#,
            r#"{"managedSourcesBehavior":"merge","allowManagedHooksOnly":false}"#,
        ] {
            write(organization, remote);
            assert_eq!(
                told("repo/app"),
                here(managed, "allowManagedHooksOnly").replace(" in this folder", ""),
                "{remote}"
            );
        }
    }

    #[test]
    fn a_link_stays_a_link() {
        let (folder, file) = settings_with("{}");
        let home = tempdir().expect("a temporary folder");
        let link = home.path().join("settings.json");
        symlink(&file, &link).expect("links");
        install(&link, SCRY).expect("installs");
        assert!(fs::read_to_string(&file).expect("reads").contains(SCRY));
        assert_eq!(fs::read_link(&link).expect("still a link"), file);
        drop(folder);
    }

    #[test]
    fn settings_scry_cant_read_stay_as_they_are() {
        let (folder, file) = settings_with("{ // mine\n}");
        let before = held(&folder);
        let error = install(&file, SCRY).expect_err("refuses");
        assert!(
            format!("{error:#}").contains("aren't a JSON object"),
            "{error:#}"
        );
        assert_eq!(held(&folder), before);
    }

    #[test]
    fn a_change_made_meanwhile_is_kept() {
        let (folder, file) = settings_with("{\"model\": \"opus\"}");
        let before = held(&folder);
        replace(&file, Some("{}"), "{\"statusLine\": 1}").expect_err("the file changed");
        assert_eq!(held(&folder), before);
    }
}
