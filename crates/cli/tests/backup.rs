//! `scry backup` and `scry restore` against a fake `docker`: ClickHouse's data folder travels as a
//! tar archive through a one-off container, so its parts keep their block numbers.

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
#[expect(dead_code, reason = "these tests wait for and kill no process")]
mod process;

use install::Install;

/// A daemon that logs each command. Postgres's dump and ClickHouse's `tar` print fixed bytes, `du`
/// measures ClickHouse's data folder at `FAKE_DOCKER_DU_KIB` KiB, 16 when unset, a one-off `sh`
/// container saves its stdin, and `volume ls` lists the volume it filters for when
/// `FAKE_DOCKER_VOLUMES` is set. A command holding `FAKE_DOCKER_FAILS`, when set, fails.
const FAKE_DOCKER: &str = r#"#!/bin/sh
echo "$*" >> "$FAKE_DOCKER_LOG"
case "$*" in *"${FAKE_DOCKER_FAILS:-no command holds this}"*) exit 1 ;; esac
case "$*" in
*" exec -T postgres pg_dump "*) printf 'postgres dump' ;;
*" --profile files run --rm --no-deps -T --entrypoint tar clickhouse-files "*) printf 'clickhouse files' ;;
*" --profile files run --rm --no-deps -T --entrypoint du clickhouse-files "*) printf '%s\t/var/lib/clickhouse\n' "${FAKE_DOCKER_DU_KIB:-16}" ;;
*" --profile files run --rm --no-deps -T --entrypoint sh clickhouse-files "*) cat > "$FAKE_DOCKER_STDIN" ;;
"volume ls --quiet --filter "*) if [ -n "$FAKE_DOCKER_VOLUMES" ]; then echo "${5#name=}"; fi ;;
esac
exit 0
"#;

/// A `secrets.env` whose every password is `password`.
fn secrets(password: &str) -> String {
    [
        "SCRY_CLICKHOUSE_PASSWORD",
        "SCRY_POSTGRES_PASSWORD",
        "SCRY_CLICKHOUSE_READER_PASSWORD",
        "SCRY_CLICKHOUSE_FEATURE_PASSWORD",
        "SCRY_POSTGRES_FEATURE_PASSWORD",
        "SCRY_SIGN_IN_KEY",
    ]
    .map(|key| format!("{key}={password}\n"))
    .concat()
}

/// [`secrets`] without the sign-in key, as a backup holds them.
fn store_passwords(password: &str) -> String {
    secrets(password).replace(&format!("SCRY_SIGN_IN_KEY={password}\n"), "")
}

const BACKUP: &str = "20261109030836";

impl Install {
    /// An install that started once, with `secrets.env` holding `password`, and that `scry down`
    /// stopped since. Postgres's port is one nothing listens on.
    fn stopped(password: &str) -> Self {
        let install = Self::new(FAKE_DOCKER);
        let state = install.state_dir();
        fs::create_dir_all(&state).expect("creates the state folder");
        fs::write(state.join("secrets.env"), secrets(password)).expect("writes secrets.env");
        fs::write(state.join("down"), "").expect("writes down's mark");
        let free = TcpListener::bind("127.0.0.1:0").expect("binds a port");
        let port = free.local_addr().expect("has an address").port();
        install.write_config(&format!("stores.postgres_port = {port}\n"));
        install
    }

    /// A whole backup named [`BACKUP`] whose `secrets.env` holds `password`.
    fn put_backup(&self, password: &str) -> PathBuf {
        let folder = self.state_dir().join("backups").join(BACKUP);
        fs::create_dir_all(&folder).expect("creates the backup folder");
        fs::write(folder.join("postgres.dump"), "postgres dump").expect("writes the dump");
        fs::write(folder.join("clickhouse.tar"), "clickhouse files").expect("writes the archive");
        fs::write(folder.join("secrets.env"), secrets(password)).expect("writes secrets.env");
        folder
    }

    /// A snapshot keeps its ClickHouse files in the volume instead of a tar archive.
    fn put_snapshot(&self, password: &str) -> String {
        let name = format!("{BACKUP}-pre-migration");
        let folder = self.put_backup(password);
        fs::remove_file(folder.join("clickhouse.tar")).expect("removes the archive");
        fs::rename(&folder, folder.with_file_name(&name)).expect("renames the backup");
        name
    }

    /// Runs `scry <args>` to its end against the fake `docker`, which lists the store volumes
    /// when `has_volumes`.
    fn run(&self, args: &[&str], has_volumes: bool) -> Output {
        self.run_failing(args, has_volumes, "")
    }

    /// [`Self::run`], with every `docker` command that holds `fails` failing; none when empty.
    fn run_failing(&self, args: &[&str], has_volumes: bool, fails: &str) -> Output {
        self.command(args, has_volumes, fails)
            .output()
            .expect("runs scry")
    }

    /// `scry <args>` against the fake `docker`, as [`Self::run_failing`] runs it.
    fn command(&self, args: &[&str], has_volumes: bool, fails: &str) -> Command {
        let mut command = self.scry(args);
        command
            .env("FAKE_DOCKER_FAILS", fails)
            .env("FAKE_DOCKER_LOG", self.docker_log())
            .env("FAKE_DOCKER_STDIN", self.home.path().join("docker.stdin"))
            .env("FAKE_DOCKER_VOLUMES", if has_volumes { "1" } else { "" });
        command
    }

    fn docker_log(&self) -> PathBuf {
        self.home.path().join("docker.log")
    }

    fn logged(&self) -> String {
        fs::read_to_string(self.docker_log()).unwrap_or_default()
    }
}

#[test]
fn a_backup_copies_clickhouses_stopped_data_folder_as_a_private_tar_archive() {
    let install = Install::stopped("synthetic");
    let output = install.run(&["backup"], false);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let folder = PathBuf::from(String::from_utf8(output.stdout).expect("UTF-8").trim());

    for (file, bytes) in [
        ("clickhouse.tar", "clickhouse files"),
        ("postgres.dump", "postgres dump"),
    ] {
        let path = folder.join(file);
        assert_eq!(fs::read_to_string(&path).expect("reads"), bytes, "{file}");
        let mode = fs::metadata(&path).expect("exists").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }
    assert_eq!(
        fs::read_to_string(folder.join("secrets.env")).expect("the backup holds secrets.env"),
        store_passwords("synthetic"),
        "a restore takes only a backup that holds its secrets.env, which holds no sign-in key"
    );
    let logged = install.logged();
    assert!(
        logged
            .lines()
            .filter(|line| line.contains("clickhouse"))
            .all(
                |line| line.contains(" --profile files run --rm --no-deps -T --entrypoint ")
                    && line.contains(" clickhouse-files ")
            ),
        "ClickHouse stays stopped, as `scry down` left it; only one-off containers read its files: \
         {logged}"
    );
    let measured = logged
        .find("--entrypoint du clickhouse-files -sk --exclude=scry-snapshots /var/lib/clickhouse");
    let archived = logged.find("--entrypoint tar clickhouse-files");
    assert!(
        measured.is_some_and(|measured| archived.is_some_and(|archived| measured < archived)),
        "the backup measures ClickHouse's data before it archives it: {logged}"
    );
    assert!(
        logged.contains(
            "--profile files run --rm --no-deps -T --entrypoint tar clickhouse-files \
             -C /var/lib/clickhouse --exclude=./scry-snapshots -cf - ."
        ),
        "{logged}"
    );
    assert!(
        logged.contains("up --detach --wait postgres\n") && !logged.contains("clickhouse postgres"),
        "only Postgres starts: {logged}"
    );
    assert!(logged.contains("stop postgres"), "{logged}");
}

#[test]
fn a_backup_its_disk_has_no_room_for_is_refused_before_it_writes_anything() {
    let install = Install::stopped("synthetic");
    // 1 PiB of ClickHouse data, more than any test machine's disk has free.
    let output = install
        .command(&["backup"], false, "")
        .env("FAKE_DOCKER_DU_KIB", (1_u64 << 40).to_string())
        .output()
        .expect("runs scry");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("a backup needs at least"), "{stderr}");

    let logged = install.logged();
    assert!(
        !logged.contains(" pg_dump ") && !logged.contains("--entrypoint tar"),
        "nothing is copied: {logged}"
    );
    let backups = fs::read_dir(install.state_dir().join("backups"))
        .expect("the backups folder exists")
        .map(|entry| entry.expect("reads").file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        backups,
        Vec::<std::ffi::OsString>::new(),
        "no backup folder"
    );
    let (_, after_measure) = logged
        .split_once("--entrypoint du clickhouse-files")
        .expect("ClickHouse's data was measured");
    assert!(
        after_measure.contains(" stop postgres"),
        "Postgres is stopped as `scry down` left it: {logged}"
    );
}

#[test]
fn a_restore_refills_clickhouses_data_folder_and_keeps_the_spool() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    let state = install.state_dir();
    fs::create_dir_all(state.join("agent")).expect("creates the agent's state folder");
    fs::write(state.join("agent/agent-cursors.json"), "[]").expect("writes the cursors");
    fs::create_dir_all(state.join("spool/4319")).expect("creates the spool");
    fs::write(state.join("spool/4319/hook.json"), "{}").expect("spools a hook");
    fs::write(state.join("migrating"), "20261109020000-pre-migration")
        .expect("marks a start that died while migrating");

    // Nothing listens on Postgres's port, so the restore stops once ClickHouse is restored.
    let output = install.run(&["restore", BACKUP], false);
    assert!(!output.status.success(), "Postgres is unreachable");

    let logged = install.logged();
    let (before_extract, _) = logged
        .split_once("--entrypoint sh clickhouse-files")
        .expect("ClickHouse's data folder is refilled");
    assert!(
        !before_extract.contains(" up "),
        "no store starts before ClickHouse's files are replaced: {logged}"
    );
    assert!(
        logged.contains(
            r#"--profile files run --rm --no-deps -T --entrypoint sh clickhouse-files -c find "$0" -mindepth 1 -maxdepth 1 ! -name scry-snapshots -exec rm"#
        ) && logged.contains("-xpf - /var/lib/clickhouse\n"),
        "{logged}"
    );
    assert_eq!(
        fs::read_to_string(install.home.path().join("docker.stdin")).expect("reads"),
        "clickhouse files"
    );
    assert!(!state.join("agent").exists(), "the cursors are deleted");
    assert!(
        state.join("spool/4319/hook.json").exists(),
        "the spool stays"
    );
    assert!(
        !state.join("migrating").exists(),
        "the next start snapshots the restored stores"
    );
    assert!(
        state.join("restoring").exists(),
        "the restore didn't finish"
    );
}

#[test]
fn a_restore_of_a_snapshot_before_migrating_needs_its_files_in_clickhouses_volume() {
    let install = Install::stopped("synthetic");
    let name = install.put_snapshot("synthetic");

    let output = install.run_failing(&["restore", &name], true, " --entrypoint test ");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("doesn't hold snapshot"), "{stderr}");
    assert!(
        !install.state_dir().join("restoring").exists(),
        "nothing was replaced"
    );

    // Nothing listens on Postgres's port, so the restore stops once ClickHouse is restored.
    let output = install.run(&["restore", &name, "--yes"], true);
    assert!(!output.status.success(), "Postgres is unreachable");
    let logged = install.logged();
    assert!(
        logged.contains(&format!(
            "clickhouse-snapshot restore /var/lib/clickhouse {name}\n"
        )),
        "{logged}"
    );
    assert!(!logged.contains("--entrypoint sh"), "no archive: {logged}");
}

#[test]
fn a_failed_backup_stops_the_postgres_it_started() {
    let install = Install::stopped("synthetic");
    let output = install.run_failing(&["backup"], false, " pg_dump ");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot dump Postgres"),
        "the dump's failure is reported: {stderr}"
    );
    let logged = install.logged();
    let (_, after_dump) = logged.split_once(" pg_dump ").expect("the dump ran");
    assert!(
        after_dump.contains(" stop postgres"),
        "Postgres is stopped as `scry down` left it: {logged}"
    );
}

#[test]
fn a_backup_refuses_the_stores_of_a_restore_that_didnt_finish() {
    let install = Install::stopped("synthetic");
    fs::write(install.state_dir().join("restoring"), "").expect("writes the restore's mark");
    let output = install.run(&["backup"], false);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("scry restore"), "{stderr}");
    let logged = install.logged();
    assert!(!logged.contains("compose"), "nothing started: {logged}");
    assert!(
        !install.state_dir().join("backups").exists(),
        "no backup folder"
    );
}

#[test]
fn an_interrupted_cleanup_cannot_reuse_another_restores_postgres() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    fs::write(install.state_dir().join("drop-replaced"), "").unwrap();
    let output = install.run(&["restore", BACKUP, "--yes"], true);
    assert!(!output.status.success());
    assert!(!install.logged().contains("clickhouse-snapshot take"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cleanup"));
}

#[test]
fn a_restore_refuses_to_overwrite_one_surviving_store() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    install.write_program(
        "docker",
        &FAKE_DOCKER.replace(
            "case \"$*\" in\n",
            "case \"$*\" in\n*clickhouse-data*) exit 0 ;;\n",
        ),
    );
    let output = install.run(&["restore", BACKUP, "--dry-run"], true);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("only one"));
    assert!(!install.logged().contains("compose"));
}

#[test]
fn a_dry_run_refuses_passwords_that_would_prevent_the_restore() {
    let install = Install::stopped("ours");
    install.put_backup("theirs");
    let before = state_files(&install);
    let output = install.run(&["restore", BACKUP, "--dry-run"], true);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("other passwords"));
    assert_eq!(state_files(&install), before);
}

#[test]
fn a_snapshot_with_other_store_passwords_never_suggests_deleting_its_volume() {
    let install = Install::stopped("ours");
    let name = install.put_snapshot("theirs");

    let output = install.run(&["restore", &name], true);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("--delete-data"), "{stderr}");
    assert!(stderr.contains("secrets.env"), "{stderr}");
    assert!(!install.logged().contains("compose"), "nothing started");
}

#[test]
fn a_restore_refuses_store_volumes_made_under_other_passwords() {
    let install = Install::stopped("ours");
    install.put_backup("theirs");
    let secrets_path = install.state_dir().join("secrets.env");

    let output = install.run(&["restore", BACKUP, "--yes"], true);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("scry down --delete-data"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&secrets_path).expect("reads"),
        secrets("ours")
    );
    assert!(!install.state_dir().join("restoring").exists());
    assert!(!install.logged().contains("compose"), "nothing started");

    // Once the volumes are gone, the backup's passwords go in place.
    let output = install.run(&["restore", BACKUP], false);
    assert!(!output.status.success(), "Postgres is unreachable");
    assert_eq!(
        fs::read_to_string(&secrets_path).expect("reads"),
        format!("{}SCRY_SIGN_IN_KEY=ours\n", store_passwords("theirs")),
        "a key made anew since the backup stays the one that signs in"
    );
}

#[test]
fn an_upgraded_install_backs_up_and_restores_before_its_first_start() {
    // The file of a release that had no sign-in key.
    let older = secrets("synthetic").replace("SCRY_SIGN_IN_KEY=synthetic\n", "");
    for args in [&["backup"][..], &["restore", BACKUP, "--yes"]] {
        let install = Install::stopped("synthetic");
        install.put_backup("synthetic");
        let secrets_path = install.state_dir().join("secrets.env");
        fs::write(&secrets_path, &older).expect("writes secrets.env");

        install.run(args, true);
        let logged = install.logged();
        assert!(
            logged.contains("up --detach --wait postgres"),
            "{args:?}: {logged}"
        );
        let kept = fs::read_to_string(&secrets_path).expect("reads");
        let added = kept.strip_prefix(&older).expect("every password stays");
        assert!(added.starts_with("SCRY_SIGN_IN_KEY="), "{args:?}");
    }
}

/// Every file under the install's state folder with its bytes, but the locks a command takes.
fn state_files(install: &Install) -> Vec<(PathBuf, Vec<u8>)> {
    fn add(folder: &std::path::Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(folder).expect("lists") {
            let path = entry.expect("reads").path();
            if path.is_dir() {
                add(&path, files);
            } else if path.extension().is_none_or(|extension| extension != "lock") {
                let bytes = fs::read(&path).expect("reads");
                files.push((path, bytes));
            }
        }
    }
    let mut files = Vec::new();
    add(&install.state_dir(), &mut files);
    files.sort();
    files
}

#[test]
fn a_restore_rejects_paths_and_links_outside_the_backup_even_in_a_dry_run() {
    let install = Install::stopped("synthetic");
    let folder = install.put_backup("synthetic");
    let outside = folder.parent().unwrap().join("outside");
    fs::write(&outside, b"").unwrap();
    let manifest = folder.join("manifest.json");
    let empty = serde_json::json!({"bytes":0, "sha256":scry_schema::Sha256Hash::of(b"")});
    for name in ["../outside", outside.to_str().unwrap()] {
        fs::write(
            &manifest,
            serde_json::json!({"last_deletion":0, "files":{(name):empty}}).to_string(),
        )
        .unwrap();
        assert!(
            !install
                .run(&["restore", BACKUP, "--dry-run"], true)
                .status
                .success(),
            "{name}"
        );
    }
    fs::remove_file(&manifest).unwrap();
    for name in [
        "postgres.dump",
        "clickhouse.tar",
        "secrets.env",
        "manifest.json",
    ] {
        let path = folder.join(name);
        if name == "manifest.json" {
            fs::write(&path, r#"{"last_deletion":0,"files":{}}"#).unwrap();
        }
        fs::rename(&path, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(
            !install
                .run(&["restore", BACKUP, "--dry-run"], true)
                .status
                .success(),
            "{name}"
        );
        fs::rename(&outside, &path).unwrap();
    }
}

#[test]
fn a_new_backup_requires_every_checksum_and_a_known_format() {
    let install = Install::stopped("synthetic");
    let taken = install.run(&["backup"], false);
    let folder = PathBuf::from(String::from_utf8(taken.stdout).unwrap().trim());
    let name = folder.file_name().unwrap().to_str().unwrap();
    let path = folder.join("manifest.json");
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let accepts = || {
        install
            .run(&["restore", name, "--dry-run"], true)
            .status
            .success()
    };
    assert!(accepts());
    for key in ["postgres.dump", "clickhouse.tar", "secrets.env"] {
        let mut edited = manifest.clone();
        edited["files"].as_object_mut().unwrap().remove(key);
        fs::write(&path, edited.to_string()).unwrap();
        assert!(!accepts(), "{key}");
    }
    let mut newer = manifest.clone();
    newer["format"] = serde_json::json!(999);
    fs::write(&path, newer.to_string()).unwrap();
    assert!(!accepts());
    fs::write(&path, manifest.to_string()).unwrap();
    fs::write(folder.join("secrets.env"), store_passwords("changed")).unwrap();
    assert!(!accepts());
}

#[test]
fn a_restore_of_a_damaged_backup_changes_nothing() {
    let read_by_docker = [
        (
            " --entrypoint tar clickhouse/",
            "ClickHouse archive is damaged",
        ),
        (" --file=/dev/null", "Postgres dump is damaged"),
    ];
    for (fails, reason) in read_by_docker {
        let install = Install::stopped("synthetic");
        install.put_backup("synthetic");
        let before = state_files(&install);
        let output = install.run_failing(&["restore", BACKUP], true, fails);
        assert!(!output.status.success(), "{fails}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(reason) && stderr.contains("nothing was changed"),
            "{stderr}"
        );
        assert_eq!(state_files(&install), before, "{fails}");
        let logged = install.logged();
        assert!(!logged.contains("compose"), "nothing started: {logged}");
    }

    // Damage tar doesn't see: an archive cut where it would take the end for the archive's own, and
    // one whose files' bytes changed in place.
    let unseen_by_tar = [
        ("", "clickhouse.tar holds 0 of its 16 bytes"),
        (
            "clickhouse fiXes",
            "clickhouse.tar doesn't hold what the backup wrote",
        ),
    ];
    let install = Install::stopped("synthetic");
    let taken = install.run(&["backup"], false);
    let folder = PathBuf::from(String::from_utf8(taken.stdout).expect("UTF-8").trim());
    let name = folder.file_name().and_then(|name| name.to_str());
    let name = name.expect("a backup's name");
    for (archive, reason) in unseen_by_tar {
        fs::write(folder.join("clickhouse.tar"), archive).expect("damages the archive");
        let output = install.run(&["restore", name, "--yes"], true);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{stderr}");
        assert!(!install.state_dir().join("restoring").exists());
    }
    fs::write(folder.join("clickhouse.tar"), "clickhouse files").expect("mends the archive");
    let output = install.run(&["restore", name, "--dry-run"], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
}

/// What a start writes beside an empty list of deleted sessions, as copy `copy_id` of the list.
fn witness(copy_id: u128) -> serde_json::Value {
    let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    serde_json::json!({
        "copy_id": format!("00000000-0000-0000-0000-{copy_id:012x}"),
        "install_id": "00000000-0000-0000-0000-0000000000ff",
        "receipt": {
            "last_number": 0, "session_count": 0, "bytes": 0, "sha256": empty, "sessions": empty,
        },
    })
}

#[test]
fn a_backup_says_which_list_of_deleted_sessions_went_with_it() {
    let install = Install::stopped("synthetic");
    fs::write(
        install.state_dir().join("last-deletion.json"),
        witness(1).to_string(),
    )
    .expect("writes the witness");
    let output = install.run(&["backup"], false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let folder = PathBuf::from(String::from_utf8(output.stdout).expect("UTF-8").trim());
    let manifest = fs::read(folder.join("manifest.json")).expect("reads the manifest");
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).expect("parses");
    assert_eq!(manifest["deletion_list"], witness(1));
}

#[test]
fn a_deletion_after_a_clock_rollback_still_counts_as_newer_than_the_backup() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    let state = install.state_dir();
    fs::write(state.join("last-deletion.json"), witness(1).to_string()).expect("writes witness");
    fs::write(
        state.join("backups").join(BACKUP).join("manifest.json"),
        serde_json::json!({"last_deletion": 0, "files": {}, "deletion_list": witness(1)})
            .to_string(),
    )
    .expect("writes manifest");
    fs::write(
        state.join("deleted-sessions.jsonl"),
        concat!(
            r#"{"number":1,"change":"deleted","session_id":"00000000000000000000000000000001","#,
            r#""harness":"codex","deleted_at":"2026-11-01T00:00:00Z","cause":"asked","#,
            r#""keeps_usage":true}"#,
            "\n",
        ),
    )
    .expect("writes list");
    let output = install.run(&["restore", BACKUP, "--dry-run", "--json"], true);
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).expect("prints JSON");
    assert_eq!(plan["sessions_deleted_since"], 1);
}

#[test]
fn a_dry_run_says_what_a_restore_does_and_changes_nothing() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    // scry may run meanwhile: nothing says it is down.
    fs::remove_file(install.state_dir().join("down")).expect("removes down's mark");
    fs::write(
        install.state_dir().join("deleted-sessions.jsonl"),
        concat!(
            r#"{"number":1,"change":"deleted","session_id":"00000000000000000000000000000001","#,
            r#""harness":"codex","deleted_at":"2026-11-01T00:00:00Z","cause":"asked","#,
            r#""keeps_usage":true}"#,
            "\n",
            r#"{"number":2,"change":"deleted","session_id":"00000000000000000000000000000002","#,
            r#""harness":"codex","deleted_at":"2026-11-20T00:00:00Z","cause":"asked","#,
            r#""keeps_usage":true}"#,
            "\n",
        ),
    )
    .expect("writes the list");
    fs::write(
        install
            .state_dir()
            .join("backups")
            .join(BACKUP)
            .join("manifest.json"),
        r#"{"last_deletion":5,"files":{}}"#,
    )
    .expect("writes the manifest");
    let before = state_files(&install);

    let output = install.run(&["restore", BACKUP, "--dry-run", "--json"], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).expect("prints JSON");
    assert_eq!(plan["backup"], BACKUP);
    assert_eq!(plan["taken_at"], "2026-11-09T03:08:36Z");
    assert_eq!(plan["replaces_stores"], true);
    assert_eq!(plan["sessions_deleted_since"], 1);
    assert_eq!(plan["is_deletion_list_older"], true);
    let output = install.run(&["restore", BACKUP, "--dry-run"], true);
    let text = String::from_utf8_lossy(&output.stdout);
    for line in [
        "taken 2026-11-09 03:08 UTC",
        "1 session deleted since",
        "they come back",
        "scry restore --undo",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert_eq!(state_files(&install), before);
    assert!(
        !install.logged().contains("compose"),
        "{}",
        install.logged()
    );
}

#[test]
fn a_restore_of_another_installs_backup_keeps_its_sessions_hidden() {
    let cannot_tell = "scry can't tell which sessions were deleted after 2026-11-09 03:08 UTC";
    for (backups_copy, is_hidden) in [(1, false), (2, true)] {
        let install = Install::stopped("synthetic");
        let state = install.state_dir();
        let folder = install.put_backup("synthetic");
        fs::write(state.join("last-deletion.json"), witness(1).to_string())
            .expect("writes the witness");
        let manifest = serde_json::json!({
            "last_deletion": 0, "deletion_list": witness(backups_copy), "files": {},
        });
        fs::write(folder.join("manifest.json"), manifest.to_string()).expect("writes the manifest");

        // Nothing listens on Postgres's port, so the restore stops once ClickHouse is restored.
        let output = install.run(&["restore", BACKUP, "--yes"], true);
        let plan = String::from_utf8_lossy(&output.stdout);
        assert_eq!(plan.contains(cannot_tell), is_hidden, "{plan}");
        assert_eq!(plan.contains("scry purge confirm-list"), is_hidden);
        // Each start checks again, since the list can change until then.
        let asked = fs::read(state.join("unknown-deletions.json")).expect("the restore asks");
        let asked: serde_json::Value = serde_json::from_slice(&asked).expect("parses");
        assert_eq!(asked["answer"], "open");
        assert_eq!(asked["restored"]["taken_at"], "2026-11-09T03:08:36Z");
        assert_eq!(asked["restored"]["deletion_list"], witness(backups_copy));
        assert_eq!(asked["restored"]["replaced"]["last_number"], 0);

        // A backup of these stores can't say which list goes with them.
        fs::remove_file(state.join("restoring")).expect("ends the restore");
        let output = install.run(&["backup"], true);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let taken = PathBuf::from(String::from_utf8(output.stdout).expect("UTF-8").trim());
        let manifest = fs::read(taken.join("manifest.json")).expect("reads the manifest");
        let manifest: serde_json::Value = serde_json::from_slice(&manifest).expect("parses");
        assert!(manifest["deletion_list"].is_null(), "{manifest}");
    }
}

#[test]
fn restoring_twice_does_not_turn_a_fresh_host_into_the_original() {
    let install = Install::stopped("synthetic");
    let state = install.state_dir();
    let folder = install.put_backup("synthetic");
    fs::write(state.join("last-deletion.json"), witness(1).to_string()).unwrap();
    let manifest = serde_json::json!({
        "last_deletion": 0, "deletion_list": witness(1), "files": {},
    });
    fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
    // The first restore creates the volumes. Simulate finishing the two store writes.
    install.run(&["restore", BACKUP, "--yes"], false);
    fs::write(state.join("restoring"), "checking deletions").unwrap();
    let output = install.run(&["restore", BACKUP, "--dry-run"], true);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan = String::from_utf8_lossy(&output.stdout);
    assert!(plan.contains("scry purge confirm-list"), "{plan}");
}

#[test]
fn a_restore_keeps_the_question_of_the_stores_it_replaces() {
    let install = Install::stopped("synthetic");
    let state = install.state_dir();
    install.put_backup("synthetic");
    let asked = r#"{"restored":null,"answer":"open"}"#;
    fs::write(state.join("unknown-deletions.json"), asked).expect("writes the question");
    for _ in 0..2 {
        install.run(&["restore", BACKUP, "--yes"], true);
        let kept = fs::read_to_string(state.join("before-restore")).expect("reads the mark");
        assert_eq!(kept, asked);
        let now = fs::read_to_string(state.join("unknown-deletions.json")).expect("reads");
        assert_ne!(now, asked);
    }
}

#[test]
fn a_restore_keeps_what_it_replaces_first_and_undo_puts_it_back() {
    let install = Install::stopped("synthetic");
    install.put_backup("synthetic");
    let state = install.state_dir();
    let take = "clickhouse-snapshot take /var/lib/clickhouse before-restore\n";

    // Without a terminal to ask on, only `--yes` replaces what the install holds.
    let before = state_files(&install);
    let output = install.run(&["restore", BACKUP], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("pass `--yes`"),
        "{stderr}"
    );
    assert_eq!(state_files(&install), before);

    // Nothing listens on Postgres's port, so each restore stops once ClickHouse is restored.
    let output = install.run(&["restore", BACKUP, "--yes"], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("scry restore --undo"), "{stderr}");
    let logged = install.logged();
    let (before_extract, _) = logged
        .split_once("--entrypoint sh clickhouse-files")
        .expect("ClickHouse's data folder is refilled");
    assert!(before_extract.contains(take), "{logged}");
    assert!(state.join("before-restore").exists());

    // Another try keeps the install's own data, not the half-restored.
    install.run(&["restore", BACKUP, "--yes"], true);
    assert_eq!(install.logged().matches(take).count(), 1);

    let output = install.run(&["restore", "--undo"], true);
    assert!(!output.status.success(), "Postgres is unreachable");
    let logged = install.logged();
    assert!(
        logged.contains("clickhouse-snapshot restore /var/lib/clickhouse before-restore\n"),
        "{logged}"
    );
    assert!(state.join("restoring").exists(), "it isn't whole yet");

    let fresh = Install::stopped("synthetic");
    let output = fresh.run(&["restore", "--undo"], true);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("there is nothing to put back"), "{stderr}");
}

#[test]
fn a_deleted_session_is_recorded_again_only_once_taken_back() {
    let install = Install::stopped("synthetic");
    let state = install.state_dir();
    let session = "00000000000000000000000000000001";
    let list = state.join("deleted-sessions.jsonl");
    let deleted = format!(
        r#"{{"number":1,"change":"deleted","session_id":"{session}","harness":"codex","deleted_at":"2026-11-01T00:00:00Z","cause":"asked","keeps_usage":true}}"#
    );
    fs::write(&list, format!("{deleted}\n")).expect("writes the list");
    fs::create_dir_all(state.join("agent")).expect("creates the agent's state folder");

    let output = install.run(&["purge", "take-back", session], false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let kept = fs::read_to_string(&list).expect("reads");
    let added = kept
        .strip_prefix(&format!("{deleted}\n"))
        .expect("the list only grows");
    assert!(
        added.contains(r#""number":2,"change":"taken_back""#) && added.contains(session),
        "{added}"
    );
    assert!(
        !state.join("agent").exists(),
        "the next start reads the session's file from its beginning"
    );

    let output = install.run(&["purge", "take-back", session], false);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("isn't deleted"), "{stderr}");
}
