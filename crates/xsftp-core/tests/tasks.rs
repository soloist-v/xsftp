//! End-to-end behaviour of file operations running as tasks, on the local session.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use xsftp_core::{
    ClipItem, ClipOp, Core, Prompt, Reply, LOCAL_SESSION_ID, TASK_CANCELLED, TASK_COMPLETED,
    TASK_FAILED, TASK_PAUSED, TASK_QUEUED, TASK_SKIPPED,
};

struct Fixture {
    core: Arc<Core>,
    root: PathBuf,
    _guard: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    let guard = tempfile::tempdir().expect("tempdir");
    let core = Core::start(guard.path().join("data")).await.expect("core");
    let root = guard.path().join("files");
    std::fs::create_dir_all(&root).expect("files");
    Fixture {
        core,
        root,
        _guard: guard,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_finished_tasks_does_not_wait_for_offline_staging_cleanup() {
    use xsftp_core::{Db, NewSession, NewTask, AUTH_NONE, OP_OVERWRITE, PROTOCOL_SFTP};

    let guard = tempfile::tempdir().unwrap();
    let data = guard.path().join("data");
    let db = Db::open(&data.join("xsftp.db")).await.unwrap();
    // Accept TCP but never send an SSH greeting, reproducing a dead connection
    // without relying on routing, a real server, or its timeout settings.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (connected, accepted) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        let _ = connected.send(());
        std::future::pending::<()>().await;
    });
    db.insert_session("offline", &NewSession {
        name: "offline cleanup".into(), protocol: PROTOCOL_SFTP.into(),
        host: Some("127.0.0.1".into()), port: Some(port), username: Some("tester".into()),
        auth_kind: AUTH_NONE.into(), key_path: None, secret: None,
        ftp_passive: true, ftp_explicit_tls: false, home_dir: "/".into(),
    }, None).await.unwrap();
    for number in 0..3 {
        let id = db.insert_task(&NewTask {
            parent_id: None, op: OP_OVERWRITE.into(), source_session_id: LOCAL_SESSION_ID.into(),
            source_name: "local".into(), source_path: "/source".into(),
            dest_session_id: "offline".into(), dest_name: "offline cleanup".into(),
            dest_path: format!("/target-{number}"), is_dir: false, total_bytes: None, cache_path: None,
            payload: Some(format!(r#"{{"target_path":"/target-{number}","staging_path":"/.xsftp-{number}.part","mode":420}}"#)),
        }).await.unwrap();
        db.set_task_status(&id, TASK_FAILED, Some("connection lost")).await.unwrap();
    }
    let core = Core::start(data).await.unwrap();
    wait_for_tasks(&core, 3).await;
    let removed = tokio::time::timeout(Duration::from_secs(1), core.clear_finished_tasks())
        .await.expect("clearing history must not wait for remote file cleanup").unwrap();
    assert_eq!(removed, 3);
    assert!(core.tasks().is_empty(), "the snapshot must be updated before clear returns");
    assert!(db.list_tasks().await.unwrap().is_empty());
    assert_eq!(tokio::time::timeout(Duration::from_secs(1), core.clear_finished_tasks()).await.unwrap().unwrap(), 0);
    tokio::time::timeout(Duration::from_secs(2), accepted).await.expect("staging cleanup must still be attempted").unwrap();
    // A scheduler refresh cannot resurrect the cleared rows.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(core.tasks().is_empty());
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clearing_history_still_removes_staging_and_cache_files_without_touching_the_target() {
    use xsftp_core::{Db, NewTask, OP_OVERWRITE};

    let guard = tempfile::tempdir().unwrap();
    let data = guard.path().join("data");
    std::fs::create_dir_all(data.join("cache")).unwrap();
    let target = guard.path().join("target");
    let staging = guard.path().join(".xsftp-test.part");
    let cached = data.join("cache/test-cache");
    for (path, contents) in [(&target, "original"), (&staging, "incomplete upload"), (&cached, "cached bytes")] {
        std::fs::write(path, contents).unwrap();
    }
    let db = Db::open(&data.join("xsftp.db")).await.unwrap();
    let id = db.insert_task(&NewTask {
        parent_id: None, op: OP_OVERWRITE.into(), source_session_id: LOCAL_SESSION_ID.into(),
        source_name: "local".into(), source_path: text(&guard.path().join("source")),
        dest_session_id: LOCAL_SESSION_ID.into(), dest_name: "local".into(), dest_path: text(&target),
        is_dir: false, total_bytes: None, cache_path: Some(text(&cached)),
        payload: Some(serde_json::json!({"target_path":text(&target), "staging_path":text(&staging), "mode":420}).to_string()),
    }).await.unwrap();
    db.set_task_status(&id, TASK_FAILED, Some("interrupted upload")).await.unwrap();
    let core = Core::start(data).await.unwrap();
    wait_for_tasks(&core, 1).await;
    assert_eq!(core.clear_finished_tasks().await.unwrap(), 1);
    wait_until(&core, || !staging.exists() && !cached.exists()).await;
    assert_eq!(read(&target), "original");
    assert!(core.tasks().is_empty());
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read")
}

fn item(path: &Path, is_dir: bool) -> ClipItem {
    ClipItem {
        session_id: LOCAL_SESSION_ID.into(),
        path: path.to_string_lossy().into_owned(),
        name: path.file_name().expect("name").to_string_lossy().into_owned(),
        is_dir,
        size: None,
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Waits for the engine's task list to show `count` tasks (it refreshes a few times a second).
async fn wait_for_tasks(core: &Core, count: usize) {
    let started = Instant::now();
    while core.tasks().len() < count {
        assert!(started.elapsed() < Duration::from_secs(5), "task list stayed at {}", core.tasks().len());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_until(core: &Core, ready: impl Fn() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < Duration::from_secs(10), "timed out: {:?}", core.tasks());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Runs until every task is finished, answering conflicts with `answer`.
/// Returns how many questions were asked.
async fn settle(core: &Core, mut answer: impl FnMut(&Prompt) -> (Reply, bool)) -> usize {
    let started = Instant::now();
    let mut asked = 0;
    loop {
        if let Some(conflict) = core.prompt() {
            asked += 1;
            let (choice, all) = answer(&conflict);
            core.answer(&conflict.task_id, choice, all);
        }
        let tasks = core.tasks();
        let finished = tasks.iter().all(|task| {
            matches!(
                task.status.as_str(),
                TASK_COMPLETED | TASK_FAILED | TASK_CANCELLED | TASK_SKIPPED
            )
        });
        // A parent folder finishes before the files below it are queued, so
        // wait for the engine to be quiet for a moment before trusting this.
        if !tasks.is_empty() && finished && core.prompt().is_none() {
            tokio::time::sleep(Duration::from_millis(900)).await;
            let again = core.tasks();
            if again.len() == tasks.len() && again.iter().all(|task| {
                matches!(
                    task.status.as_str(),
                    TASK_COMPLETED | TASK_FAILED | TASK_CANCELLED | TASK_SKIPPED
                )
            }) {
                return asked;
            }
        }
        assert!(started.elapsed() < Duration::from_secs(30), "tasks did not settle: {tasks:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn importing_local_files_copies_trees_once_and_preserves_sources() {
    let fx = fixture().await;
    let folder = fx.root.join("本地 目录");
    let child = folder.join("nested/报告.txt");
    let empty = fx.root.join("empty.txt");
    let destination = fx.root.join("destination");
    write(&child, "nested contents");
    write(&empty, "");
    std::fs::create_dir_all(&destination).unwrap();

    let count = fx.core.import_local_paths(
        &[child.clone(), folder.clone(), empty.clone(), folder.clone()],
        LOCAL_SESSION_ID, &text(&destination),
    ).await.unwrap();
    assert_eq!(count, 2, "overlapping selections must queue the tree only once");
    wait_for_tasks(&fx.core, 2).await;
    settle(&fx.core, |_| unreachable!("new destination has no conflicts")).await;
    assert_eq!(read(&destination.join("本地 目录/nested/报告.txt")), "nested contents");
    assert_eq!(read(&destination.join("empty.txt")), "");
    assert_eq!(read(&child), "nested contents", "external files are always copied");
    assert!(empty.exists());
    assert!(fx.core.tasks().iter().all(|task| task.status == TASK_COMPLETED));
    assert_eq!(fx.core.tasks().len(), 2, "one task per imported root, including the whole directory");
    assert!(fx.core.tasks().iter().all(|task| task.parent_id.is_none()));
    assert_eq!(fx.core.tasks().iter().filter(|task| task.source_path == text(&folder)).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn importing_validates_all_paths_before_creating_tasks() {
    let fx = fixture().await;
    let source = fx.root.join("exists.txt");
    write(&source, "source");
    assert!(fx.core.import_local_paths(
        &[source.clone(), fx.root.join("missing.txt")], LOCAL_SESSION_ID, &text(&fx.root),
    ).await.is_err());
    assert!(fx.core.import_local_paths(&[source], LOCAL_SESSION_ID, "").await.is_err());
    assert!(fx.core.tasks().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_runs_as_tasks_and_missing_paths_count_as_deleted() {
    let fx = fixture().await;
    let dir = fx.root.join("tree");
    write(&dir.join("a/b/c.txt"), "c");
    write(&dir.join("top.txt"), "t");
    let lone = fx.root.join("lone.txt");
    write(&lone, "x");
    let gone = fx.root.join("never-existed.txt");

    let queued = fx
        .core
        .delete_paths(LOCAL_SESSION_ID, &[(text(&dir), true), (text(&lone), false), (text(&gone), false)])
        .await
        .expect("queue");
    assert_eq!(queued, 3);
    wait_for_tasks(&fx.core, 3).await;
    settle(&fx.core, |_| unreachable!("deleting never asks")).await;

    assert!(!dir.exists());
    assert!(!lone.exists());
    assert!(fx.core.tasks().iter().all(|task| task.status == TASK_COMPLETED));
    assert!(fx.core.tasks().iter().all(|task| task.op == "delete"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_root_cannot_be_deleted() {
    let fx = fixture().await;
    let err = fx
        .core
        .delete_paths(LOCAL_SESSION_ID, &[("/".to_string(), true)])
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("根目录"));
    assert!(fx.core.tasks().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failures_are_reported_with_their_reason() {
    let fx = fixture().await;
    let cursor = fx.core.task_failure_cursor();
    let missing = fx.root.join("missing.txt");
    fx.core
        .transfer(ClipOp::Copy, &[item(&missing, false)], LOCAL_SESSION_ID, &text(&fx.root.join("dest")))
        .await
        .expect("queue");
    settle(&fx.core, |_| unreachable!()).await;
    let tasks = fx.core.tasks();
    assert_eq!(tasks[0].status, TASK_FAILED);
    assert!(tasks[0].error.as_deref().is_some_and(|reason| !reason.is_empty()));
    let (_, failures) = fx.core.task_failures_since(cursor);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].name, "missing.txt");
    assert_eq!(failures[0].message, tasks[0].error.clone().unwrap_or_default());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_onto_an_existing_file_asks_and_overwrite_applies_to_all() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    for name in ["a.txt", "b.txt", "c.txt"] {
        write(&src.join(name), &format!("new {name}"));
    }
    write(&dest.join("a.txt"), "old a");
    write(&dest.join("b.txt"), "old b");

    let items: Vec<_> = ["a.txt", "b.txt", "c.txt"].iter().map(|name| item(&src.join(name), false)).collect();
    fx.core.transfer(ClipOp::Cut, &items, LOCAL_SESSION_ID, &text(&dest)).await.expect("queue");
    let asked = settle(&fx.core, |_| (Reply::Overwrite, true)).await;

    assert_eq!(asked, 1, "one answer covers the whole paste");
    assert_eq!(read(&dest.join("a.txt")), "new a.txt");
    assert_eq!(read(&dest.join("b.txt")), "new b.txt");
    assert_eq!(read(&dest.join("c.txt")), "new c.txt");
    assert!(!src.join("a.txt").exists() && !src.join("c.txt").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skipping_keeps_both_files_and_without_apply_all_each_conflict_is_asked() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("a.txt"), "new a");
    write(&src.join("b.txt"), "new b");
    write(&dest.join("a.txt"), "old a");
    write(&dest.join("b.txt"), "old b");

    let items = [item(&src.join("a.txt"), false), item(&src.join("b.txt"), false)];
    fx.core.transfer(ClipOp::Cut, &items, LOCAL_SESSION_ID, &text(&dest)).await.expect("queue");
    let asked = settle(&fx.core, |_| (Reply::Skip, false)).await;

    assert_eq!(asked, 2);
    assert_eq!(read(&dest.join("a.txt")), "old a");
    assert_eq!(read(&src.join("a.txt")), "new a", "a skipped move leaves the source alone");
    assert!(fx.core.tasks().iter().all(|task| task.status == TASK_SKIPPED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copying_with_rename_picks_a_free_name() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("a.txt"), "incoming");
    write(&dest.join("a.txt"), "existing");

    fx.core
        .transfer(ClipOp::Copy, &[item(&src.join("a.txt"), false)], LOCAL_SESSION_ID, &text(&dest))
        .await
        .expect("queue");
    settle(&fx.core, |_| (Reply::Rename, false)).await;

    assert_eq!(read(&dest.join("a.txt")), "existing");
    assert_eq!(read(&dest.join("a (1).txt")), "incoming");
    assert_eq!(read(&src.join("a.txt")), "incoming");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_file_does_not_silently_replace_an_existing_one() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("empty.txt"), "");
    write(&dest.join("empty.txt"), "precious");

    fx.core
        .transfer(ClipOp::Copy, &[item(&src.join("empty.txt"), false)], LOCAL_SESSION_ID, &text(&dest))
        .await
        .expect("queue");
    let asked = settle(&fx.core, |_| (Reply::Skip, false)).await;

    assert_eq!(asked, 1);
    assert_eq!(read(&dest.join("empty.txt")), "precious");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_a_folder_into_an_existing_one_merges_and_keeps_skipped_files() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("d/x.txt"), "new x");
    write(&src.join("d/sub/y.txt"), "new y");
    write(&dest.join("d/x.txt"), "old x");

    fx.core
        .transfer(ClipOp::Cut, &[item(&src.join("d"), true)], LOCAL_SESSION_ID, &text(&dest))
        .await
        .expect("queue");
    let asked = settle(&fx.core, |_| (Reply::Skip, false)).await;

    assert_eq!(asked, 1);
    assert_eq!(read(&dest.join("d/x.txt")), "old x");
    assert_eq!(read(&dest.join("d/sub/y.txt")), "new y");
    assert_eq!(read(&src.join("d/x.txt")), "new x", "the skipped file must not be lost");
    assert_eq!(fx.core.tasks().len(), 1);
    assert_eq!(fx.core.tasks()[0].status, TASK_SKIPPED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merged_move_removes_the_source_only_when_everything_arrived() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("d/x.txt"), "new x");
    write(&src.join("d/sub/deeper/y.txt"), "new y");
    write(&dest.join("d/x.txt"), "old x");

    fx.core
        .transfer(ClipOp::Cut, &[item(&src.join("d"), true)], LOCAL_SESSION_ID, &text(&dest))
        .await
        .expect("queue");
    settle(&fx.core, |_| (Reply::Overwrite, true)).await;
    tokio::time::sleep(Duration::from_millis(900)).await;

    assert_eq!(read(&dest.join("d/x.txt")), "new x");
    assert_eq!(read(&dest.join("d/sub/deeper/y.txt")), "new y");
    assert!(!src.join("d").exists(), "source folder is gone after a complete move");
    assert_eq!(fx.core.tasks().len(), 1);
    assert_eq!(fx.core.tasks()[0].status, TASK_COMPLETED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renaming_a_conflicting_child_keeps_the_directory_as_one_root_task() {
    let fx = fixture().await;
    let src = fx.root.join("src/d");
    let dest = fx.root.join("dest");
    write(&src.join("x.txt"), "new");
    write(&src.join("sub/y.txt"), "nested");
    write(&dest.join("d/x.txt"), "old");
    fx.core.transfer(ClipOp::Copy, &[item(&src, true)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
    settle(&fx.core, |_| (Reply::Rename, false)).await;
    assert_eq!(fx.core.tasks().len(), 1);
    assert_eq!(fx.core.tasks()[0].dest_path, text(&dest.join("d")));
    assert_eq!(fx.core.tasks()[0].status, TASK_COMPLETED);
    assert_eq!(read(&dest.join("d/x.txt")), "old");
    assert_eq!(read(&dest.join("d/sub/y.txt")), "nested");
    let contents: Vec<_> = std::fs::read_dir(dest.join("d")).unwrap().filter_map(|e| {
        let p = e.unwrap().path(); p.is_file().then(|| read(&p))
    }).collect();
    assert!(contents.iter().any(|text| text == "new"));
    assert_eq!(read(&src.join("x.txt")), "new");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merged_directory_move_preserves_links_to_siblings_that_also_move() {
    let fx = fixture().await;
    let src = fx.root.join("src/d");
    let dest = fx.root.join("dest");
    write(&src.join("sub/a"), "new");
    write(&dest.join("d/sub/a"), "old");
    std::os::unix::fs::symlink("sub", src.join("link")).unwrap();
    std::os::unix::fs::symlink("sub", dest.join("d/link")).unwrap();
    fx.core.transfer(ClipOp::Cut, &[item(&src, true)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
    settle(&fx.core, |_| (Reply::Overwrite, true)).await;
    assert!(!src.exists());
    assert!(dest.join("d/link").is_symlink());
    assert_eq!(read(&dest.join("d/link/a")), "new");
    assert_eq!(fx.core.tasks().len(), 1);
    assert_eq!(fx.core.tasks()[0].status, TASK_COMPLETED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_cannot_be_copied_into_itself() {
    let fx = fixture().await;
    let dir = fx.root.join("loop");
    write(&dir.join("f.txt"), "f");
    let err = fx
        .core
        .transfer(ClipOp::Copy, &[item(&dir, true)], LOCAL_SESSION_ID, &text(&dir.join("inside")))
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("自己里面"));
    assert!(fx.core.tasks().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moving_into_the_same_folder_is_a_no_op() {
    let fx = fixture().await;
    let file = fx.root.join("stay.txt");
    write(&file, "stay");
    fx.core
        .transfer(ClipOp::Cut, &[item(&file, false)], LOCAL_SESSION_ID, &text(&fx.root))
        .await
        .expect("queue");
    assert!(fx.core.tasks().is_empty());
    assert_eq!(read(&file), "stay");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_task_that_waits_for_an_answer_withdraws_the_question() {
    let fx = fixture().await;
    let (src, dest) = (fx.root.join("src"), fx.root.join("dest"));
    write(&src.join("a.txt"), "new");
    write(&dest.join("a.txt"), "old");
    fx.core
        .transfer(ClipOp::Copy, &[item(&src.join("a.txt"), false)], LOCAL_SESSION_ID, &text(&dest))
        .await
        .expect("queue");

    let started = Instant::now();
    let conflict = loop {
        if let Some(conflict) = fx.core.prompt() {
            break conflict;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "no conflict raised");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(conflict.subject.ends_with("a.txt"));
    assert_eq!(conflict.title, "目标已存在");
    assert_eq!(conflict.options, vec![Reply::Skip, Reply::Rename, Reply::Overwrite]);
    assert!(conflict.batchable);
    assert!(conflict.context.as_deref().is_some_and(|line| line.starts_with("来源：") && line.ends_with("a.txt")));
    fx.core.cancel_task(&conflict.task_id).await.expect("cancel");
    let started = Instant::now();
    while fx.core.prompt().is_some() {
        assert!(started.elapsed() < Duration::from_secs(5), "question was never withdrawn");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    settle(&fx.core, |_| unreachable!("the question was withdrawn")).await;

    assert!(fx.core.prompt().is_none());
    assert_eq!(fx.core.tasks()[0].status, TASK_CANCELLED);
    assert_eq!(read(&dest.join("a.txt")), "old");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copying_to_a_dot_alias_creates_a_duplicate_without_truncating_the_source() {
    let fx = fixture().await;
    let source = fx.root.join("report.txt");
    write(&source, "irreplaceable source");
    fx.core.transfer(ClipOp::Copy, &[item(&source, false)], LOCAL_SESSION_ID, &text(&fx.root.join(".")))
        .await.expect("queue copy");
    settle(&fx.core, |_| panic!("a same-folder copy should use a new name")).await;
    assert_eq!(fx.core.tasks()[0].status, TASK_COMPLETED);
    assert_eq!(read(&source), "irreplaceable source");
    assert_eq!(read(&fx.root.join("report (1).txt")), "irreplaceable source");

    fx.core.transfer(ClipOp::Cut, &[item(&source, false)], LOCAL_SESSION_ID, &text(&fx.root.join(".")))
        .await.expect("same-folder move");
    assert_eq!(fx.core.tasks().len(), 1);
    assert_eq!(read(&source), "irreplaceable source");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_and_move_reject_hard_links_to_the_source() {
    let fx = fixture().await;
    let source = fx.root.join("source/report.txt");
    let dest = fx.root.join("dest");
    write(&source, "keep both links intact");
    std::fs::create_dir(&dest).unwrap();
    std::fs::hard_link(&source, dest.join("report.txt")).unwrap();
    for op in [ClipOp::Copy, ClipOp::Cut] {
        fx.core.transfer(op, &[item(&source, false)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
        settle(&fx.core, |_| panic!("the same file must be rejected before an overwrite prompt")).await;
        assert!(fx.core.tasks().iter().all(|task| task.status == TASK_FAILED));
        assert_eq!(read(&source), "keep both links intact");
        assert_eq!(read(&dest.join("report.txt")), "keep both links intact");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copying_through_symlink_aliases_cannot_overwrite_or_recurse_into_the_source() {
    let fx = fixture().await;
    let source = fx.root.join("source");
    let alias = fx.root.join("alias");
    write(&source.join("report.txt"), "original");
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    fx.core.transfer(ClipOp::Copy, &[item(&source.join("report.txt"), false)], LOCAL_SESSION_ID, &text(&alias))
        .await.unwrap();
    settle(&fx.core, |_| panic!("self-copy should fail safely")).await;
    assert_eq!(read(&source.join("report.txt")), "original");
    fx.core.transfer(ClipOp::Copy, &[item(&source, true)], LOCAL_SESSION_ID, &text(&alias))
        .await.unwrap();
    settle(&fx.core, |_| panic!("recursive copy should fail safely")).await;
    assert!(fx.core.tasks().iter().all(|task| task.status == TASK_FAILED));
    assert!(!source.join("source").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overwrite_rechecks_file_identity_after_waiting_for_an_answer() {
    let fx = fixture().await;
    let source = fx.root.join("source/report.txt");
    let dest = fx.root.join("dest");
    write(&source, "original source");
    write(&dest.join("report.txt"), "old destination");
    fx.core.transfer(ClipOp::Copy, &[item(&source, false)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
    wait_until(&fx.core, || fx.core.prompt().is_some()).await;
    std::fs::remove_file(dest.join("report.txt")).unwrap();
    std::fs::hard_link(&source, dest.join("report.txt")).unwrap();
    let prompt = fx.core.prompt().unwrap();
    fx.core.answer(&prompt.task_id, Reply::Overwrite, false);
    settle(&fx.core, |_| panic!("only one conflict")).await;
    assert_eq!(fx.core.tasks()[0].status, TASK_FAILED);
    assert_eq!(read(&source), "original source");
    assert_eq!(read(&dest.join("report.txt")), "original source");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_queued_delete_is_immediate_and_retry_still_works() {
    let fx = fixture().await;
    let mut settings = fx.core.settings().await.unwrap();
    settings.concurrent_transfers = 1;
    fx.core.update_settings(&settings).await.unwrap();
    let blocker = fx.root.join("source/block.txt");
    let dest = fx.root.join("dest");
    let victim = fx.root.join("keep-me.txt");
    write(&blocker, "new");
    write(&dest.join("block.txt"), "old");
    write(&victim, "keep me");
    fx.core.transfer(ClipOp::Copy, &[item(&blocker, false)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
    wait_until(&fx.core, || fx.core.prompt().is_some()).await;
    fx.core.delete_paths(LOCAL_SESSION_ID, &[(text(&victim), false)]).await.unwrap();
    wait_until(&fx.core, || fx.core.tasks().iter().any(|task| task.source_path == text(&victim) && task.status == TASK_QUEUED)).await;
    let id = fx.core.tasks().into_iter().find(|task| task.source_path == text(&victim)).unwrap().id;
    fx.core.cancel_task(&id).await.unwrap();
    wait_until(&fx.core, || fx.core.tasks().iter().any(|task| task.id == id && task.status == TASK_CANCELLED)).await;
    assert_eq!(read(&victim), "keep me");
    assert!(fx.core.prompt().is_some(), "the first task is still blocking the worker");
    let prompt = fx.core.prompt().unwrap();
    fx.core.answer(&prompt.task_id, Reply::Skip, false);
    settle(&fx.core, |_| panic!("blocker was answered")).await;
    assert_eq!(read(&victim), "keep me");

    fx.core.retry_task(&id).await.unwrap();
    wait_until(&fx.core, || fx.core.tasks().iter().any(|task| task.id == id && task.status == TASK_COMPLETED)).await;
    assert!(!victim.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_task_can_be_cancelled_and_retried() {
    let fx = fixture().await;
    let source = fx.root.join("source/a.txt");
    let dest = fx.root.join("dest");
    write(&source, "new");
    write(&dest.join("a.txt"), "old");
    fx.core.transfer(ClipOp::Copy, &[item(&source, false)], LOCAL_SESSION_ID, &text(&dest)).await.unwrap();
    wait_until(&fx.core, || fx.core.prompt().is_some()).await;
    let id = fx.core.prompt().unwrap().task_id;
    fx.core.pause_task(&id);
    wait_until(&fx.core, || fx.core.tasks().iter().any(|task| task.id == id && task.status == TASK_PAUSED)).await;
    fx.core.cancel_task(&id).await.unwrap();
    wait_until(&fx.core, || fx.core.tasks().iter().any(|task| task.id == id && task.status == TASK_CANCELLED)).await;
    assert_eq!(read(&dest.join("a.txt")), "old");
    fx.core.retry_task(&id).await.unwrap();
    settle(&fx.core, |_| (Reply::Overwrite, false)).await;
    assert_eq!(fx.core.tasks()[0].status, TASK_COMPLETED);
    assert_eq!(read(&dest.join("a.txt")), "new");
}

#[tokio::test]
async fn rename_rejects_existing_files_and_directories_and_invalid_names() {
    let fx = fixture().await;
    let a = fx.root.join("a.txt");
    let b = fx.root.join("b.txt");
    write(&a, "source");
    write(&b, "existing destination");
    assert!(fx.core.rename(LOCAL_SESSION_ID, &text(&a), "b.txt").await.is_err());
    assert_eq!(read(&a), "source");
    assert_eq!(read(&b), "existing destination");
    for bad in [".", "..", "../b.txt", "nested/b.txt", ""] {
        assert!(fx.core.rename(LOCAL_SESSION_ID, &text(&a), bad).await.is_err());
    }
    fx.core.rename(LOCAL_SESSION_ID, &text(&a), "a.txt").await.unwrap();
    fx.core.rename(LOCAL_SESSION_ID, &text(&a), "renamed.txt").await.unwrap();
    assert!(!a.exists());
    assert_eq!(read(&fx.root.join("renamed.txt")), "source");

    std::fs::create_dir(fx.root.join("first")).unwrap();
    std::fs::create_dir(fx.root.join("second")).unwrap();
    assert!(fx.core.rename(LOCAL_SESSION_ID, &text(&fx.root.join("first")), "second").await.is_err());
    assert!(fx.root.join("first").is_dir());
    assert!(fx.root.join("second").is_dir());
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_a_root_alias_is_rejected_before_queuing_anything() {
    let fx = fixture().await;
    let alias = fx.root.join("root-link");
    let victim = fx.root.join("keep-me.txt");
    write(&victim, "safe");
    std::os::unix::fs::symlink("/", &alias).unwrap();
    // Fail safely before submitting a delete if protection ever regresses.
    assert!(xsftp_core::paths::check_delete_path("local", &text(&alias)).await.is_err());
    assert!(fx.core.delete_paths(LOCAL_SESSION_ID, &[(text(&victim), false), (text(&alias), true)]).await.is_err());
    assert!(fx.core.tasks().is_empty());
    assert_eq!(read(&victim), "safe");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compressing_is_a_task_and_an_existing_archive_asks_first() {
    let fx = fixture().await;
    let dir = fx.root.join("docs");
    write(&dir.join("one.txt"), "1");
    let names = vec!["one.txt".to_string()];
    let format = xsftp_core::archive::ArchiveFormat::TarGz;

    let archive = fx
        .core
        .compress(LOCAL_SESSION_ID, &text(&dir), &text(&dir), &names, "pack", format)
        .await
        .expect("queue");
    assert!(archive.ends_with("pack.tar.gz"));
    settle(&fx.core, |_| unreachable!("nothing to clash with yet")).await;
    assert!(Path::new(&archive).exists());
    let first = std::fs::metadata(&archive).expect("meta").len();
    assert!(first > 0);

    fx.core
        .compress(LOCAL_SESSION_ID, &text(&dir), &text(&dir), &names, "pack", format)
        .await
        .expect("queue again");
    let asked = settle(&fx.core, |prompt| {
        assert_eq!(prompt.title, "压缩包已存在");
        (Reply::Rename, false)
    })
    .await;
    assert_eq!(asked, 1);
    assert!(dir.join("pack (1).tar.gz").exists(), "renamed archive written next to the first");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_compression_reports_why() {
    let fx = fixture().await;
    let dir = fx.root.join("docs");
    write(&dir.join("one.txt"), "1");
    let cursor = fx.core.task_failure_cursor();
    fx.core
        .compress(
            LOCAL_SESSION_ID,
            &text(&dir),
            &text(&dir),
            &["does-not-exist.txt".to_string()],
            "broken",
            xsftp_core::archive::ArchiveFormat::TarGz,
        )
        .await
        .expect("queue");
    settle(&fx.core, |_| unreachable!()).await;
    let (_, failures) = fx.core.task_failures_since(cursor);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].message.contains("压缩失败"), "{}", failures[0].message);
    assert!(!dir.join("broken.tar.gz").exists(), "no half-written archive is left behind");
}
