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
        secrets("synthetic"),
        "a restore takes only a backup that holds its secrets.env"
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
    let name = format!("{BACKUP}-pre-migration");
    let backups = install.state_dir().join("backups");
    install.put_backup("synthetic");
    fs::rename(backups.join(BACKUP), backups.join(&name)).expect("renames the backup");
    fs::remove_file(backups.join(&name).join("clickhouse.tar")).expect("removes the archive");

    let output = install.run_failing(&["restore", &name], true, " --entrypoint test ");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("doesn't hold snapshot"), "{stderr}");
    assert!(
        !install.state_dir().join("restoring").exists(),
        "nothing was replaced"
    );

    // Nothing listens on Postgres's port, so the restore stops once ClickHouse is restored.
    let output = install.run(&["restore", &name], true);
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
fn a_restore_refuses_store_volumes_made_under_other_passwords() {
    let install = Install::stopped("ours");
    install.put_backup("theirs");
    let secrets_path = install.state_dir().join("secrets.env");

    let output = install.run(&["restore", BACKUP], true);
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
        secrets("theirs")
    );
}

#[test]
fn an_upgraded_install_backs_up_and_restores_before_its_first_start() {
    // The file of a release that had no sign-in key.
    let older = secrets("synthetic").replace("SCRY_SIGN_IN_KEY=synthetic\n", "");
    for args in [&["backup"][..], &["restore", BACKUP]] {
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
