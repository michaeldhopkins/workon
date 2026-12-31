//! What `list` says about a removal that did not finish, and that `destroy` then finishes it.

use std::path::Path;

use serde_json::{json, Value};

use super::{
    add_database, assert_finished, entries, moved_folder, poll, stop_at, wait_for_errors, Made, Project, Stop,
    RM_REFUSES, STOP_CALLER,
};

fn create_for(project: &Project, name: &str, label: &str) -> Made {
    let out = project
        .world
        .workon(&project.proj)
        .args(["create", "--name", name, "--for", label, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    Made {
        id: report["ws_id"].as_str().expect("ws_id").to_string(),
        dir: report["path"].as_str().expect("path").into(),
    }
}

/// `list --json` from a directory that holds no project, as a caller elsewhere runs it.
fn list(project: &Project, filter: &[&str]) -> Vec<Value> {
    let out = project
        .world
        .workon(Path::new("/"))
        .args(["list", "--json"])
        .args(filter)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&out).expect("a json array")
}

fn entry<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter().find(|row| row["ws_id"] == id).unwrap_or_else(|| panic!("{id} is not listed: {rows:?}"))
}

fn records(project: &Project) -> Vec<std::path::PathBuf> {
    let found = entries(&project.world.worktrees().join(".teardown"));
    found.into_iter().filter(|path| path.extension().is_some_and(|ext| ext == "json")).collect()
}

fn edit_record(project: &Project, edit: impl Fn(&mut serde_json::Map<String, Value>)) {
    for record in records(project) {
        let mut body: Value = serde_json::from_str(&std::fs::read_to_string(&record).expect("read")).expect("json");
        edit(body.as_object_mut().expect("an object"));
        std::fs::write(record, body.to_string()).expect("write");
    }
}

fn assert_unfinished(project: &Project, made: &Made, context: &str) {
    for filter in [&[][..], &["--for", "the label"]] {
        let rows = list(project, filter);
        assert_eq!(rows.len(), 1, "{context}: {rows:?}");
        let row = entry(&rows, &made.id);
        assert_eq!(row["ws_dir"], made.dir.to_str().expect("utf-8"), "{context}");
        assert_eq!(row["project"], "proj", "{context}");
        assert_eq!(row["for"], json!(["the label"]), "{context}");
        assert_eq!(row["removal"], "unfinished", "{context}");
        assert_eq!(row["unmerged"], Value::Null, "{context}");
        assert_eq!(row["unmerged_unknown"], "finishing", "{context}");
    }
    assert_eq!(list(project, &["--for", "another"]), Vec::<Value>::new(), "{context}");
    let table = project.world.workon(&project.proj).arg("list").assert().success().get_output().stdout.clone();
    let table = String::from_utf8_lossy(&table);
    assert!(table.lines().any(|line| line.starts_with(&made.id) && line.ends_with("unfinished")), "{context}: {table}");
}

fn assert_gone(project: &Project, made: &Made, context: &str) {
    assert_finished(project, made, context);
    assert_eq!(list(project, &[]), Vec::<Value>::new(), "{context}");
    assert_eq!(records(project), Vec::<std::path::PathBuf>::new(), "{context}");
}

/// Cut a removal short, check what is listed, and finish it by id and by folder.
fn listed_until_finished(cut: Option<Stop>) {
    for by_folder in [false, true] {
        for project in Project::both() {
            let context = format!("{cut:?}, by folder: {by_folder}, jj: {}", project.jj);
            let made = create_for(&project, "halfway", "the label");
            if let Some(stop) = cut {
                stop_at(&project, &made, stop);
            } else {
                project.world.stubs.set("rm", RM_REFUSES);
                project.destroy(&[&made.id]);
                wait_for_errors(&project);
                project.restore("rm");
            }

            assert_unfinished(&project, &made, &context);

            let reference = if by_folder { made.dir.to_str().expect("utf-8") } else { &made.id };
            let (ok, stderr) = project.destroy(&[reference]);
            assert!(ok, "{context}: {stderr}");
            assert_gone(&project, &made, &context);
        }
    }
}

#[test]
fn stopped_before_the_repository_forgets_is_listed_until_finished() {
    listed_until_finished(Some(Stop::BeforeTheRepositoryForgets));
}

#[test]
fn stopped_after_the_repository_forgot_is_listed_until_finished() {
    listed_until_finished(Some(Stop::BeforeDatabasesAreDropped));
}

#[test]
fn stopped_during_the_delete_is_listed_until_finished() {
    listed_until_finished(Some(Stop::WithSomeFilesDeleted));
}

#[test]
fn a_folder_gone_with_the_record_left_is_listed_until_finished() {
    listed_until_finished(Some(Stop::AfterEveryFileIsDeleted));
}

#[test]
fn a_delete_that_failed_is_listed_until_finished() {
    listed_until_finished(None);
}

#[test]
fn a_moved_folder_deleted_by_hand_is_still_listed_and_still_forgotten() {
    for project in Project::both() {
        let made = create_for(&project, "halfway", "the label");
        stop_at(&project, &made, Stop::BeforeTheRepositoryForgets);
        std::fs::remove_dir_all(moved_folder(&project)).expect("delete by hand");

        assert_unfinished(&project, &made, "folder gone, record left");

        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(ok, "{stderr}");
        assert_gone(&project, &made, "folder gone, record left");
    }
}

#[test]
fn a_record_from_0_36_1_takes_the_labels_from_the_folder_or_lists_with_none() {
    for project in Project::both() {
        let made = create_for(&project, "halfway", "the label");
        stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
        edit_record(&project, |record| {
            record.remove("for_labels");
            record.remove("read_from");
        });

        assert_eq!(entry(&list(&project, &[]), &made.id)["for"], json!(["the label"]));

        std::fs::remove_file(moved_folder(&project).join(".workon.json")).expect("remove");
        assert_eq!(entry(&list(&project, &[]), &made.id)["for"], json!([]));
        assert_eq!(list(&project, &["--for", "the label"]), Vec::<Value>::new());

        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(ok, "{stderr}");
        assert_gone(&project, &made, "an old record");
    }
}

#[test]
fn a_new_workspace_with_the_same_name_is_listed_beside_the_removal_and_left_alone() {
    for project in Project::both() {
        let old = create_for(&project, "fix", "the label");
        stop_at(&project, &old, Stop::BeforeAnyFileIsDeleted);
        let new = create_for(&project, "fix", "the label");

        let rows = list(&project, &["--for", "the label"]);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(entry(&rows, &old.id)["removal"], "unfinished");
        assert_eq!(entry(&rows, &new.id).get("removal"), None);

        let (ok, stderr) = project.destroy(&[&old.id]);
        assert!(ok, "{stderr}");
        assert!(new.dir.exists(), "{stderr}");
        assert_eq!(list(&project, &[]).len(), 1);
        assert_eq!(records(&project), Vec::<std::path::PathBuf>::new());
    }
}

#[test]
fn with_the_old_path_taken_the_entry_names_the_moved_folder_and_the_id_still_finishes_it() {
    for project in Project::both() {
        let made = create_for(&project, "work", "the label");
        stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
        let moved = moved_folder(&project);
        std::fs::create_dir(&made.dir).expect("a new folder");
        std::fs::write(made.dir.join("mine"), "new").expect("a file");

        let rows = list(&project, &[]);
        let removal = rows.iter().find(|row| row["removal"] == "unfinished").expect("the removal");
        assert_eq!(removal["ws_dir"], moved.to_str().expect("utf-8"), "{rows:?}");

        let (ok, stderr) = project.destroy(&[&made.id]);
        assert!(ok, "{stderr}");
        assert!(!moved.exists() && made.dir.join("mine").exists(), "{stderr}");
        assert_eq!(records(&project), Vec::<std::path::PathBuf>::new());
    }
}

#[test]
fn two_unfinished_removals_are_both_listed() {
    for project in Project::both() {
        let first = create_for(&project, "one", "the label");
        stop_at(&project, &first, Stop::BeforeAnyFileIsDeleted);
        let second = create_for(&project, "two", "the label");
        project.world.stubs.set("rm", STOP_CALLER);
        project.destroy(&[&second.id]);
        poll("the second delete ran", || project.world.stubs.calls("rm").len() > 1);
        project.restore("rm");

        let rows = list(&project, &["--for", "the label"]);
        assert_eq!(rows.len(), 2, "{rows:?}");
        for made in [&first, &second] {
            assert_eq!(entry(&rows, &made.id)["removal"], "unfinished");
        }
        for made in [&first, &second] {
            let (ok, stderr) = project.destroy(&[&made.id]);
            assert!(ok, "{stderr}");
        }
        assert_gone(&project, &second, "both");
    }
}

#[test]
fn a_removal_another_process_is_finishing_is_listed_as_running_until_it_is_done() {
    let project = Project::git();
    let made = create_for(&project, "work", "the label");
    add_database(&made);
    project.world.stubs.set("dropdb", STOP_CALLER);
    project.destroy(&[&made.id]);
    let go = project.world.path().join("go");
    project.world.stubs.set("dropdb", &format!("while [ ! -e '{}' ]; do /bin/sleep 0.05; done", go.display()));

    let mut finishing = std::process::Command::new(env!("CARGO_BIN_EXE_workon"))
        .args(["destroy", &made.id])
        .env_clear()
        .envs(project.world.env())
        .current_dir(&project.proj)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("destroy starts");
    poll("the finisher reached the database", || project.world.stubs.calls("dropdb").len() > 1);
    assert_eq!(entry(&list(&project, &["--for", "the label"]), &made.id)["removal"], "running");
    std::fs::write(&go, "").expect("go");
    // Whatever moment a listing lands on, it succeeds and never calls the record broken.
    let ended = loop {
        let ended = finishing.try_wait().expect("destroy runs");
        for row in list(&project, &[]) {
            assert_ne!(row["removal"], "unreadable", "{row}");
        }
        if let Some(ended) = ended {
            break ended;
        }
    };
    assert!(ended.success());
    assert_gone(&project, &made, "finished by another process");
}

#[test]
fn a_delete_still_running_after_destroy_succeeded_is_not_listed() {
    let project = Project::git();
    let made = create_for(&project, "slow", "the label");
    project.world.stubs.set("rm", "/bin/sleep 2; exec /bin/rm \"$@\"");
    let (ok, stderr) = project.destroy(&[&made.id]);
    assert!(ok, "{stderr}");

    assert_eq!(list(&project, &[]), Vec::<Value>::new());
    assert_eq!(records(&project).len(), 1, "the delete had not finished");
}

#[test]
fn a_record_that_cannot_be_read_is_listed_with_its_place() {
    let project = Project::git();
    let made = create_for(&project, "work", "the label");
    stop_at(&project, &made, Stop::BeforeAnyFileIsDeleted);
    let record = records(&project).pop().expect("a record");
    std::fs::write(&record, "{\"ws_id\":").expect("truncate");

    for filter in [&[][..], &["--for", "the label"]] {
        let rows = list(&project, filter);
        let row = entry(&rows, &made.id);
        assert_eq!(row["removal"], "unreadable");
        assert_eq!(row["record"], record.to_str().expect("utf-8"));
        assert_eq!(row["ws_dir"], made.dir.to_str().expect("utf-8"));
        assert_eq!(row["unmerged_unknown"], "finishing");
    }

    // With nothing left to say whose it was, it is still there, under the folder's name.
    std::fs::remove_dir_all(moved_folder(&project)).expect("delete by hand");
    let rows = list(&project, &[]);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["ws_id"], made.dir.file_name().expect("name").to_str().expect("utf-8"));
    assert_eq!(rows[0]["for"], json!([]));
}

#[test]
fn records_that_cannot_be_listed_fail_the_listing() {
    let project = Project::git();
    std::fs::create_dir_all(project.world.worktrees()).expect("worktrees");
    std::fs::write(project.world.worktrees().join(".teardown"), "not a folder").expect("a file");

    project.world.workon(&project.proj).args(["list", "--json"]).assert().failure();
}
