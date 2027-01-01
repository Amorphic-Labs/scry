use super::*;
use crate::ClaudeCode;
use proptest::prelude::*;
use scry_pipeline::{Harness, Roots};
use serde_json::{Value, json};
use tokio::fs;
use tokio::process::Command;
use tokio::time::timeout;

fn registration(pid: u32) -> Value {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).expect("stat for a running process");
    let ns = std::fs::read_link("/proc/self/ns/pid").expect("the test process namespace");
    json!({"pid":pid,"sessionId":"one","procStart":process_start(&stat).expect("a process start time"),"pidDomain":format!("linux:{}",ns.display()),"status":"busy","statusUpdatedAt":5000,"entrypoint":"cli","kind":"interactive"})
}

#[test]
fn start_time_is_field_twenty_two_even_with_parentheses_in_the_command() {
    let stat = b"1 (a ) b) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 987 23";
    assert_eq!(process_start(stat), Some("987"));
    assert_eq!(
        process_start(b"1 (z) Z 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 987 23"),
        None
    );
}

#[tokio::test]
async fn linked_settings_cannot_enable_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir(&sessions).await.unwrap();
    let pid = std::process::id();
    fs::write(
        sessions.join(format!("{pid}.json")),
        registration(pid).to_string(),
    )
    .await
    .unwrap();
    let key = dir.path().join("token.key");
    fs::write(&key, b"{}").await.unwrap();
    std::os::unix::fs::symlink(key, dir.path().join("settings.json")).unwrap();
    let snapshot = Sessions(dir.path().into())
        .snapshot(&mut BTreeMap::new())
        .await
        .unwrap();
    assert!(!snapshot[0].continues_at_limit);
}

#[tokio::test]
async fn a_linked_sessions_folder_cannot_supply_processes() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("sessions")).unwrap();
    let pid = std::process::id();
    fs::write(
        outside.path().join(format!("{pid}.json")),
        registration(pid).to_string(),
    )
    .await
    .unwrap();
    assert!(
        Sessions(dir.path().into())
            .snapshot(&mut BTreeMap::new())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_partial_rewrite_is_not_a_disappearance() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir(&sessions).await.unwrap();
    let pid = std::process::id();
    let path = sessions.join(format!("{pid}.json"));
    let reader = Sessions(dir.path().into());
    let mut cache = BTreeMap::new();
    let row = registration(pid).to_string();
    fs::write(&path, &row).await.unwrap();
    assert_eq!(reader.snapshot(&mut cache).await.unwrap().len(), 1);
    fs::write(&path, b"{\"pid\":\"\xc3").await.unwrap();
    assert!(reader.snapshot(&mut cache).await.is_err());
    assert!(reader.snapshot(&mut cache).await.is_err());
    fs::write(&path, row).await.unwrap();
    assert_eq!(reader.snapshot(&mut cache).await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_oversized_registration_does_not_count_as_a_live_process() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir(&sessions).await.unwrap();
    let pid = std::process::id();
    let mut row = registration(pid);
    row["extra"] = json!("x".repeat(2 * 1024 * 1024));
    fs::write(sessions.join(format!("{pid}.json")), row.to_string())
        .await
        .unwrap();
    assert!(
        Sessions(dir.path().into())
            .snapshot(&mut BTreeMap::new())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_killed_process_disappears_even_when_its_file_has_not_changed() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join(".claude/sessions");
    fs::create_dir_all(&sessions).await.unwrap();
    let mut child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    fs::write(
        sessions.join(format!("{pid}.json")),
        registration(pid).to_string(),
    )
    .await
    .unwrap();
    let roots = Roots::new(dir.path().to_owned(), |_| None, None);
    let reader = ClaudeCode::default().live_readers(&roots).pop().unwrap();
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let (tx, mut rx) = watch::channel(None);
    let task = tokio::spawn(async move { reader.run(tx, stop).await });
    let deadline = Duration::from_secs(2);
    timeout(deadline, rx.changed()).await.unwrap().unwrap();
    assert_eq!(rx.borrow().as_ref().unwrap()[0].status, LiveStatus::Working);
    child.kill().await.unwrap();
    timeout(deadline, rx.changed()).await.unwrap().unwrap();
    assert!(rx.borrow().as_ref().unwrap().is_empty());
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn only_valid_local_sessions_are_read_and_keys_stay_unopened() {
    let dir = tempfile::tempdir().unwrap();
    let reader = Sessions(dir.path().into());
    let folder = dir.path().join("sessions");
    fs::create_dir(&folder).await.unwrap();
    let pid = std::process::id();
    let file = folder.join(format!("{pid}.json"));
    let key = folder.join(format!("{pid}.key"));
    let key_file = std::fs::File::create(&key).unwrap();
    key_file
        .set_times(std::fs::FileTimes::new().set_accessed(SystemTime::UNIX_EPOCH))
        .unwrap();
    let mut cache = BTreeMap::new();
    std::os::unix::fs::symlink(&key, &file).unwrap();
    assert!(reader.snapshot(&mut cache).await.unwrap().is_empty());
    fs::remove_file(&file).await.unwrap();
    std::fs::hard_link(&key, &file).unwrap();
    assert!(reader.snapshot(&mut cache).await.unwrap().is_empty());
    fs::remove_file(&file).await.unwrap();
    fs::write(&file, b"{").await.unwrap();
    assert!(reader.snapshot(&mut cache).await.unwrap().is_empty());
    for (field, bad) in [("procStart", "1"), ("pidDomain", "linux:pid:[0]")] {
        let mut row = registration(pid);
        row[field] = json!(bad);
        fs::write(&file, row.to_string()).await.unwrap();
        assert!(reader.snapshot(&mut cache).await.unwrap().is_empty());
    }
    let mut row = registration(pid);
    row.as_object_mut().unwrap().remove("status");
    fs::write(&file, row.to_string()).await.unwrap();
    let snapshot = reader.snapshot(&mut cache).await.unwrap();
    assert_eq!(snapshot[0].status, LiveStatus::Alive);
    assert!(!snapshot[0].can_see_waits);
    assert!(snapshot[0].continues_at_limit);
    fs::write(
        dir.path().join("settings.json"),
        br#"{"autoContinueAtUsageLimit":false}"#,
    )
    .await
    .unwrap();
    assert!(!reader.snapshot(&mut cache).await.unwrap()[0].continues_at_limit);
    assert_eq!(
        key_file.metadata().unwrap().accessed().unwrap(),
        SystemTime::UNIX_EPOCH
    );
}

#[tokio::test]
async fn a_wait_takes_precedence_over_a_second_writer() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("sessions");
    fs::create_dir(&folder).await.unwrap();
    let mut child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    fs::write(
        folder.join(format!("{pid}.json")),
        registration(pid).to_string(),
    )
    .await
    .unwrap();
    let current = std::process::id();
    let mut row = registration(current);
    row["status"] = json!("waiting");
    row["waitingFor"] = json!("permission prompt");
    fs::write(folder.join(format!("{current}.json")), row.to_string())
        .await
        .unwrap();
    let snapshot = Sessions(dir.path().into())
        .snapshot(&mut BTreeMap::new())
        .await
        .unwrap();
    child.kill().await.unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].status, LiveStatus::NeedsApproval);
    assert!(snapshot[0].can_see_waits);
    assert_eq!(snapshot[0].at.timestamp(), 5);
}

#[test]
fn dialog_and_unknown_waits_differ_and_sdk_status_does_not_suppress_hooks() {
    let mut row = registration(std::process::id());
    row["status"] = json!("waiting");
    row["entrypoint"] = json!("sdk");
    for (reason, status) in [
        ("dialog open", LiveStatus::Alive),
        ("future", LiveStatus::AskedQuestion),
        ("input needed", LiveStatus::AskedQuestion),
        ("sandbox request", LiveStatus::NeedsApproval),
    ] {
        row["waitingFor"] = json!(reason);
        let record: Registration = serde_json::from_value(row.clone()).unwrap();
        let reading = record.reading(SystemTime::UNIX_EPOCH, true);
        assert_eq!(reading.status, status);
        assert!(!reading.can_see_waits);
        assert!(!reading.continues_at_limit);
    }
}

proptest! {
    #[test]
    fn arbitrary_process_stats_never_panic(bytes in any::<Vec<u8>>()) {
        let _ = process_start(&bytes);
    }
}
