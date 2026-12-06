//! Unit tests for the new `engine::folder` algorithm. Covers:
//!
//! - plan() decisions on every (local, remote, db) tuple.
//! - apply() mirror-deletes, race-swallow on upload, conflict emission.

#![cfg(test)]

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use super::{Outcome, planner::ancestor_in_set, run};
use crate::{
    domain::{
        events::SyncEvent,
        ports::cancel_never,
        sync::{
            Conflict, ConflictChoice, LinkTarget, NestedFilter, Resolution, SyncDirId, SyncError,
            SyncMode,
        },
    },
    test_support::{FakeBackend, FakeRepo, TempDir, remote, remote_item, sync_dir, touch_mtime},
};

fn run_full(tmp: &TempDir, repo: &FakeRepo, client: &FakeBackend) -> (Outcome, Vec<SyncEvent>) {
    run_resolving(tmp, repo, client, &[])
}

fn run_resolving(
    tmp: &TempDir,
    repo: &FakeRepo,
    client: &FakeBackend,
    resolutions: &[Resolution],
) -> (Outcome, Vec<SyncEvent>) {
    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let cancel = cancel_never();
    let outcome = run(
        &r,
        &sd,
        repo,
        client,
        &[],
        resolutions,
        |e| captured.lock().unwrap().push(e),
        &cancel,
        |_| false,
        false,
    );
    let events = captured.lock().unwrap().clone();
    (outcome, events)
}

fn errors(events: &[SyncEvent]) -> Vec<SyncError> {
    events
        .iter()
        .filter_map(|e| match e {
            SyncEvent::SyncDirError { error, .. } => Some(error.clone()),
            _ => None,
        })
        .collect()
}

/// Snapshot abort path when `client.list` itself errors out (e.g.
/// network loss). Nothing destructive runs.
#[test]
fn snapshot_aborts_when_list_fails() {
    let tmp = TempDir::new("sync_list_err");
    let local = tmp.write_file("a.txt", b"hi");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list("", Err("connection reset".to_owned()));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Aborted);
    assert!(local.exists());
    assert_eq!(repo.item_count(), 1);
}

/// A listing cut short by a pause is no failure: the folder doesn't turn to Error.
#[test]
fn a_listing_stopped_by_a_pause_is_no_failure() {
    let tmp = TempDir::new("sync_list_paused");
    let client = FakeBackend::default();
    client.set_list("", Err("context canceled".to_owned()));
    let cancel = cancel_never();
    cancel.store(true, std::sync::atomic::Ordering::Release);
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());

    let outcome = run(
        &remote(1, "TestRemote"),
        &sync_dir(1, 1, tmp.as_str(), ""),
        &FakeRepo::new(),
        &client,
        &[],
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel,
        |_| false,
        false,
    );

    let events = captured.into_inner().unwrap();
    assert_eq!(outcome, Outcome::Aborted);
    assert!(errors(&events).is_empty());
    assert!(!events.iter().any(|e| matches!(
        e,
        SyncEvent::SyncDirStateChanged {
            state: crate::domain::run_state::RunState::Error,
            ..
        }
    )));
}

/// Everything in sync → no destructive actions, no transfers.
#[test]
fn steady_state_produces_no_actions() {
    let tmp = TempDir::new("sync_steady");
    let local = tmp.write_file("a.txt", b"v1");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("a.txt", false, 1_700_000_000)]));

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(local.exists());
}

/// Local deleted between syncs → mirror on remote. DB row cleared.
#[test]
fn local_deleted_mirrors_to_remote() {
    let tmp = TempDir::new("sync_local_del");
    let repo = FakeRepo::new();
    let local_path = format!("{}/gone.txt", tmp.as_str());
    repo.insert_item(
        SyncDirId(1),
        &local_path,
        "gone.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("gone.txt", false, 1_700_000_000)]));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert_eq!(client.delete_file_calls.lock().unwrap().len(), 1);
    assert!(!repo.has_item(&local_path, "gone.txt"));
}

/// The `.nomedia` files of hidden folders belong to the device: neither uploaded nor downloaded. One in a folder that isn't hidden syncs like any file.
#[test]
fn nomedia_files_of_hidden_folders_stay_on_the_device() {
    let tmp = TempDir::new("sync_nomedia");
    tmp.write_file("Pictures/.nomedia", b"");
    tmp.write_file("Docs/.nomedia", b"");
    let repo = FakeRepo::new();
    *repo.hidden.lock().unwrap() = vec!["Pictures".to_owned(), "Music".to_owned()];
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("Pictures", true, 1_700_000_000),
            remote_item("Docs", true, 1_700_000_000),
            remote_item("Music", true, 1_700_000_000),
            remote_item("Music/.nomedia", false, 1_700_000_000),
        ]),
    );

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    let uploads: Vec<String> = client
        .copy_to_remote_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, remote)| remote.clone())
        .collect();
    assert_eq!(uploads, ["Docs/.nomedia"]);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// A folder with a link to a file (whose earlier upload left a row and a remote copy), a link to a folder with a remote file below it, and a plain file.
fn with_links(name: &str) -> (TempDir, TempDir, FakeRepo, FakeBackend) {
    let tmp = TempDir::new(name);
    let target = TempDir::new(&format!("{name}_target"));
    target.write_file("data.json", b"behind the link");
    target.write_file("dir/inside.txt", b"inside");
    std::os::unix::fs::symlink(
        format!("{}/data.json", target.as_str()),
        format!("{}/linked.json", tmp.as_str()),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        format!("{}/dir", target.as_str()),
        format!("{}/linked-dir", tmp.as_str()),
    )
    .unwrap();
    tmp.write_file("plain.txt", b"plain");
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/linked.json", tmp.as_str()),
        "linked.json",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    let remote_items = vec![
        remote_item("linked.json", false, 1_700_000_000),
        remote_item("linked-dir", true, 1_700_000_000),
        remote_item("linked-dir/new.txt", false, 1_700_000_000),
    ];
    for item in &remote_items {
        client.set_stat(&item.path, Ok(Some(item.clone())));
    }
    client.set_list("", Ok(remote_items));
    (tmp, target, repo, client)
}

/// Symbolic links are put to the user: nothing goes up or down for them, nothing is written through a linked folder, and a remote copy isn't deleted.
#[test]
fn symbolic_links_are_put_to_the_user() {
    let (tmp, target, repo, client) = with_links("sync_links");
    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let reported = conflicts(&events);
    let paths: Vec<&str> = reported.iter().map(|c| c.remote_path.as_str()).collect();
    assert_eq!(paths, ["linked-dir", "linked.json"]);
    let file_link = reported[1].link.as_ref().unwrap();
    assert_eq!(file_link.target, format!("{}/data.json", target.as_str()));
    assert_eq!(file_link.target_kind, LinkTarget::File);
    assert_eq!(reported[1].local.size, Some(15));
    assert!(reported[1].remote.is_some());
    assert_eq!(
        reported[0].link.as_ref().unwrap().target_kind,
        LinkTarget::Folder
    );
    let uploads: Vec<String> = client
        .copy_to_remote_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, remote)| remote.clone())
        .collect();
    assert_eq!(uploads, ["plain.txt"]);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(
        fs::symlink_metadata(format!("{}/linked.json", tmp.as_str()))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!Path::new(&format!("{}/dir/new.txt", target.as_str())).exists());
}

/// "Replace" puts copies in place of both links; the originals stay, and the copies count as new on this side (their rows are gone) for the next pass.
#[test]
fn replacing_links_copies_what_they_point_to() {
    let (tmp, target, repo, client) = with_links("sync_links_replace");
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    let resolutions: Vec<Resolution> = conflicts(&events)
        .iter()
        .map(|c| Resolution {
            remote_path: c.remote_path.clone(),
            choice: ConflictChoice::ReplaceLink,
            local_stamp: c.local_stamp,
            remote_stamp: c.remote_stamp,
        })
        .collect();
    let (_outcome, events) = run_resolving(&tmp, &repo, &client, &resolutions);
    assert!(errors(&events).is_empty());
    assert!(conflicts(&events).is_empty());
    let file = format!("{}/linked.json", tmp.as_str());
    assert!(fs::symlink_metadata(&file).unwrap().is_file());
    assert_eq!(fs::read(&file).unwrap(), b"behind the link");
    let dir = format!("{}/linked-dir", tmp.as_str());
    assert!(fs::symlink_metadata(&dir).unwrap().is_dir());
    assert_eq!(fs::read(format!("{dir}/inside.txt")).unwrap(), b"inside");
    assert!(Path::new(&format!("{}/data.json", target.as_str())).exists());
    assert!(!repo.has_item(&file, "linked.json"));
    assert!(
        fs::read_dir(tmp.as_str()).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".part"))
    );
}

/// A broken link is put to the user too; "Replace" removes it, and without its row the remote copy then comes down instead of being deleted.
#[test]
fn a_broken_link_is_removed_on_request() {
    let (tmp, target, repo, client) = with_links("sync_links_broken");
    fs::remove_file(format!("{}/data.json", target.as_str())).unwrap();
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    let broken = conflicts(&events)
        .into_iter()
        .find(|c| c.remote_path == "linked.json")
        .unwrap();
    assert_eq!(
        broken.link.as_ref().unwrap().target_kind,
        LinkTarget::Missing
    );
    let resolution = Resolution {
        remote_path: "linked.json".into(),
        choice: ConflictChoice::ReplaceLink,
        local_stamp: broken.local_stamp,
        remote_stamp: broken.remote_stamp,
    };
    run_resolving(&tmp, &repo, &client, &[resolution]);
    let file = format!("{}/linked.json", tmp.as_str());
    assert!(fs::symlink_metadata(&file).is_err());
    assert!(!repo.has_item(&file, "linked.json"));
    let (_outcome, _events) = run_full(&tmp, &repo, &client);
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(
        client
            .copy_to_local_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, remote)| remote == "linked.json")
    );
}

/// A link to a folder that holds the link itself can't be replaced by a copy: that copy would never end.
#[test]
fn a_link_to_its_own_ancestor_is_not_copied() {
    let tmp = TempDir::new("sync_links_loop");
    std::os::unix::fs::symlink(tmp.as_str(), format!("{}/me", tmp.as_str())).unwrap();
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    let c = conflicts(&events).remove(0);
    let resolution = Resolution {
        remote_path: "me".into(),
        choice: ConflictChoice::ReplaceLink,
        local_stamp: c.local_stamp,
        remote_stamp: c.remote_stamp,
    };
    let (_outcome, events) = run_resolving(&tmp, &repo, &client, &[resolution]);
    assert_eq!(errors(&events).len(), 1);
    assert!(
        fs::symlink_metadata(format!("{}/me", tmp.as_str()))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// A delete whose target vanished since the listing did what it wanted: no warning, and the row goes.
#[test]
fn deleting_what_is_already_gone_is_no_problem() {
    let tmp = TempDir::new("sync_del_gone");
    let repo = FakeRepo::new();
    let local_path = format!("{}/gone.txt", tmp.as_str());
    repo.insert_item(
        SyncDirId(1),
        &local_path,
        "gone.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("gone.txt", false, 1_700_000_000)]));
    *client.delete_file_result.lock().unwrap() =
        Err("path 'gone.txt' not found on remote".to_owned());

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(!repo.has_item(&local_path, "gone.txt"));
}

/// A folder deleted locally is purged on the remote as a whole; its files are not deleted one by one afterwards, which would only fail because they are gone already.
#[test]
fn a_deleted_folder_is_purged_once() {
    let tmp = TempDir::new("sync_del_folder");
    let repo = FakeRepo::new();
    let keep = tmp.write_file("keep.txt", b"k");
    touch_mtime(&keep, 1_700_000_000);
    repo.insert_item(
        SyncDirId(1),
        keep.to_str().unwrap(),
        "keep.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/old", tmp.as_str()),
        "old",
        1_700_000_000,
        1_700_000_000,
    );
    let mut listing = vec![
        remote_item("keep.txt", false, 1_700_000_000),
        remote_item("old", true, 1_700_000_000),
    ];
    for i in 0..3 {
        repo.insert_item(
            SyncDirId(1),
            &format!("{}/old/file_{i}.txt", tmp.as_str()),
            &format!("old/file_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
        listing.push(remote_item(
            &format!("old/file_{i}.txt"),
            false,
            1_700_000_000,
        ));
    }
    let client = FakeBackend::default();
    client.set_list("", Ok(listing));

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert_eq!(*client.purge_calls.lock().unwrap(), vec!["old".to_owned()]);
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
}

/// A folder deleted on the remote takes only what is synced and unchanged here: a file edited here and a new one are uploaded, and the folder stays for them.
#[test]
fn a_remote_folder_delete_keeps_edits_and_new_files() {
    let tmp = TempDir::new("sync_del_folder_keeps_local");
    let repo = FakeRepo::new();
    let keep = tmp.write_file("keep.txt", b"k");
    touch_mtime(&keep, 1_700_000_000);
    repo.insert_item(
        SyncDirId(1),
        keep.to_str().unwrap(),
        "keep.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/old", tmp.as_str()),
        "old",
        1_700_000_000,
        1_700_000_000,
    );
    let synced = tmp.write_file("old/synced.txt", b"s");
    touch_mtime(&synced, 1_700_000_000);
    let edited = tmp.write_file("old/edited.txt", b"e2");
    touch_mtime(&edited, 1_700_000_500);
    let new = tmp.write_file("old/new.txt", b"n");
    for (file, name) in [(&synced, "old/synced.txt"), (&edited, "old/edited.txt")] {
        repo.insert_item(
            SyncDirId(1),
            file.to_str().unwrap(),
            name,
            1_700_000_000,
            1_700_000_000,
        );
    }
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("keep.txt", false, 1_700_000_000)]));

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(errors(&events).is_empty());
    assert!(!synced.exists());
    assert!(edited.exists() && new.exists());
    let mut uploaded: Vec<String> = client
        .copy_to_remote_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, r)| r.clone())
        .collect();
    uploaded.sort();
    assert_eq!(
        uploaded,
        vec!["old/edited.txt".to_owned(), "old/new.txt".to_owned()]
    );
    assert!(!repo.has_item(synced.to_str().unwrap(), "old/synced.txt"));
}

/// A folder deleted here takes only what is synced and unchanged on the remote: a file edited there and a new one are downloaded instead of purged with the folder.
#[test]
fn a_local_folder_delete_keeps_remote_edits_and_new_files() {
    let tmp = TempDir::new("sync_del_folder_keeps_remote");
    let repo = FakeRepo::new();
    let keep = tmp.write_file("keep.txt", b"k");
    touch_mtime(&keep, 1_700_000_000);
    repo.insert_item(
        SyncDirId(1),
        keep.to_str().unwrap(),
        "keep.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/old", tmp.as_str()),
        "old",
        1_700_000_000,
        1_700_000_000,
    );
    for name in ["old/synced.txt", "old/edited.txt"] {
        repo.insert_item(
            SyncDirId(1),
            &format!("{}/{name}", tmp.as_str()),
            name,
            1_700_000_000,
            1_700_000_000,
        );
    }
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("old", true, 1_700_000_000),
            remote_item("old/synced.txt", false, 1_700_000_000),
            remote_item("old/edited.txt", false, 1_700_000_500),
            remote_item("old/new.txt", false, 1_700_000_500),
        ]),
    );

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(errors(&events).is_empty());
    assert!(client.purge_calls.lock().unwrap().is_empty());
    assert_eq!(
        *client.delete_file_calls.lock().unwrap(),
        vec!["old/synced.txt".to_owned()]
    );
    let mut downloaded: Vec<String> = client
        .copy_to_local_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, r)| r.clone())
        .collect();
    downloaded.sort();
    assert_eq!(
        downloaded,
        vec!["old/edited.txt".to_owned(), "old/new.txt".to_owned()]
    );
}

/// A file that turns up in a remote folder after the pass planned to purge it stays, and so does the folder; the synced files go one by one.
#[test]
fn a_file_new_since_planning_keeps_its_remote_folder() {
    let tmp = TempDir::new("sync_del_folder_race");
    let repo = FakeRepo::new();
    let keep = tmp.write_file("keep.txt", b"k");
    touch_mtime(&keep, 1_700_000_000);
    repo.insert_item(
        SyncDirId(1),
        keep.to_str().unwrap(),
        "keep.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/old", tmp.as_str()),
        "old",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/old/a.txt", tmp.as_str()),
        "old/a.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("old", true, 1_700_000_000),
            remote_item("old/a.txt", false, 1_700_000_000),
        ]),
    );
    client.set_list(
        "old",
        Ok(vec![
            remote_item("old/a.txt", false, 1_700_000_000),
            remote_item("old/late.txt", false, 1_700_000_900),
        ]),
    );

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(errors(&events).is_empty());
    assert!(client.purge_calls.lock().unwrap().is_empty());
    assert_eq!(
        *client.delete_file_calls.lock().unwrap(),
        vec!["old/a.txt".to_owned()]
    );
    assert!(!repo.has_item(&format!("{}/old/a.txt", tmp.as_str()), "old/a.txt"));
    assert!(repo.has_item(&format!("{}/old", tmp.as_str()), "old"));
}

/// A local folder whose remote copy is gone loses only its synced, unchanged files: one the sync never saw (left out, or written after planning) stays with its folder.
#[test]
fn a_file_the_sync_never_saw_keeps_its_local_folder() {
    use super::applier::{Removed, remove_synced_local};
    let tmp = TempDir::new("sync_del_folder_unseen");
    let synced = tmp.write_file("old/sub/a.txt", b"a");
    touch_mtime(&synced, 1_700_000_000);
    let unseen = tmp.write_file("old/other/b.txt", b"b");
    let row = |local: String, remote: &str| crate::domain::sync::SyncItem {
        id: crate::domain::sync::SyncItemId(0),
        sync_dir_id: SyncDirId(1),
        local_path: local,
        remote_path: remote.to_owned(),
        last_local_timestamp: 1_700_000_000,
        last_remote_timestamp: 1_700_000_000,
        remote: Default::default(),
    };
    let db: std::collections::HashMap<String, _> = [
        row(format!("{}/old", tmp.as_str()), "old"),
        row(format!("{}/old/sub", tmp.as_str()), "old/sub"),
        row(synced.to_str().unwrap().to_owned(), "old/sub/a.txt"),
    ]
    .into_iter()
    .map(|r| (r.remote_path.clone(), r))
    .collect();

    let Ok(Removed::Some(mut removed)) = remove_synced_local(&tmp.path.join("old"), &db) else {
        panic!("the folder must stay");
    };
    removed.sort();
    assert!(!tmp.path.join("old/sub").exists());
    assert!(unseen.exists());
    let remote_paths: Vec<&str> = removed.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(remote_paths, vec!["old/sub", "old/sub/a.txt"]);
}

/// A file here and a folder of the same name on the remote: nothing goes either way and nothing is recorded as synced; the user is told to rename one.
#[test]
fn a_file_against_a_folder_is_put_to_the_user() {
    let tmp = TempDir::new("sync_file_vs_folder");
    let repo = FakeRepo::new();
    touch_mtime(&tmp.write_file("x", b"file"), 1_700_000_900);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("x", true, 1_700_000_000),
            remote_item("x/a.txt", false, 1_700_000_000),
        ]),
    );

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(errors(&events).len(), 1);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.mkdir_calls.lock().unwrap().is_empty());
    assert!(!repo.has_item(&format!("{}/x", tmp.as_str()), "x"));
    assert_eq!(fs::read(tmp.path.join("x")).unwrap(), b"file");
}

/// A synced file replaced here by a folder: the folder and its files aren't uploaded over the remote file.
#[test]
fn a_synced_file_replaced_by_a_folder_is_put_to_the_user() {
    let tmp = TempDir::new("sync_file_became_folder");
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/x", tmp.as_str()),
        "x",
        1_700_000_000,
        1_700_000_000,
    );
    touch_mtime(&tmp.write_file("x/a.txt", b"a"), 1_700_000_900);
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("x", false, 1_700_000_000)]));

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(errors(&events).len(), 1);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.mkdir_calls.lock().unwrap().is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
}

/// A downloaded file carries the remote's modification time, not the time of the download, so a later first pass doesn't take it for newer.
#[test]
fn a_download_keeps_the_remote_modification_time() {
    let tmp = TempDir::new("sync_download_mtime");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("new.txt", false, 1_600_000_000)]));
    client.set_stat(
        "new.txt",
        Ok(Some(remote_item("new.txt", false, 1_600_000_000))),
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let local_path = tmp.path.join("new.txt");
    let mtime = fs::metadata(&local_path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(mtime, 1_600_000_000);
    assert!(repo.has_item(local_path.to_str().unwrap(), "new.txt"));
}

/// Without the details a downloaded file keeps the time its download gave it, not the listed time, which on Proton is the upload's (issue 25).
#[test]
fn a_download_without_details_keeps_its_own_time() {
    let tmp = TempDir::new("sync_download_no_details");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("new.txt", false, 1_600_000_000)]));
    client.set_stat(
        "new.txt",
        Ok(Some(remote_item("new.txt", false, 1_600_000_000))),
    );
    *client.details_error.lock().unwrap() = Some("Proton didn't answer".to_owned());

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let local_path = tmp.path.join("new.txt");
    let mtime = fs::metadata(&local_path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_ne!(mtime, 1_600_000_000);
    assert!(repo.has_item(local_path.to_str().unwrap(), "new.txt"));
}

/// A file put back from a backup keeps its old modification time; it still counts as changed and goes up.
#[test]
fn a_file_restored_with_an_older_time_is_uploaded() {
    let tmp = TempDir::new("sync_restored");
    let restored = tmp.write_file("letter.pdf", b"the real content");
    touch_mtime(&restored, 1_560_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        restored.to_str().unwrap(),
        "letter.pdf",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("letter.pdf", false, 1_700_000_000)]),
    );
    client.set_stat(
        "letter.pdf",
        Ok(Some(remote_item("letter.pdf", false, 1_700_000_000))),
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert_eq!(client.copy_to_remote_calls.lock().unwrap().len(), 1);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// Another device uploaded a file put back from a backup; Google Drive takes over its old time. It still counts as changed and comes down.
#[test]
fn a_remote_file_replaced_by_an_older_version_is_downloaded() {
    let tmp = TempDir::new("sync_remote_restored");
    let local = tmp.write_file("letter.pdf", b"");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "letter.pdf",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("letter.pdf", false, 1_560_000_000)]),
    );
    client.set_stat(
        "letter.pdf",
        Ok(Some(remote_item("letter.pdf", false, 1_560_000_000))),
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert_eq!(client.copy_to_local_calls.lock().unwrap().len(), 1);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// Adding a file to a folder changes the folder's time; the folder itself is not uploaded again for that.
#[test]
fn a_folder_whose_time_changed_is_left_alone() {
    let tmp = TempDir::new("sync_dir_time");
    let dir = tmp.path.join("docs");
    fs::create_dir_all(&dir).unwrap();
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        dir.to_str().unwrap(),
        "docs",
        1_600_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("docs", true, 1_700_000_000)]));

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.mkdir_calls.lock().unwrap().is_empty());
}

/// Proton lists the time of the upload but keeps the time the file was last modified; a download gets the latter, the row the former.
#[test]
fn a_download_gets_the_time_the_file_was_last_modified() {
    let tmp = TempDir::new("sync_download_original_time");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("scan.pdf", false, 1_776_000_000)]));
    client.set_stat(
        "scan.pdf",
        Ok(Some(remote_item("scan.pdf", false, 1_776_000_000))),
    );
    client
        .details_time_map
        .lock()
        .unwrap()
        .insert("scan.pdf".to_owned(), 1_772_000_000);

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let local_path = tmp.path.join("scan.pdf");
    let mtime = fs::metadata(&local_path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(mtime, 1_772_000_000);
    let row = repo
        .items
        .lock()
        .unwrap()
        .iter()
        .find(|i| i.remote_path == "scan.pdf")
        .cloned()
        .unwrap();
    assert_eq!(
        (row.last_local_timestamp, row.last_remote_timestamp),
        (1_772_000_000, 1_776_000_000)
    );
}

/// A tracked file whose time changed on one side but whose content is the same on both is not transferred. Changed on the remote, the local file takes over the time the file was last modified there; changed here, it keeps its own.
#[test]
fn a_changed_time_with_the_same_content_transfers_nothing() {
    let tmp = TempDir::new("sync_same_content");
    let pulled = tmp.write_file("pulled.txt", b"same");
    touch_mtime(&pulled, 1_700_000_000);
    let restored = tmp.write_file("restored.txt", b"also same");
    touch_mtime(&restored, 1_500_000_000);
    let repo = FakeRepo::new();
    // Remote time differs from the row (an older version recorded another one): would download.
    repo.insert_item(
        SyncDirId(1),
        pulled.to_str().unwrap(),
        "pulled.txt",
        1_700_000_000,
        1_700_000_500,
    );
    // Local time differs from the row (put back from a backup): would upload.
    repo.insert_item(
        SyncDirId(1),
        restored.to_str().unwrap(),
        "restored.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("pulled.txt", false, 1_700_000_000),
            remote_item("restored.txt", false, 1_700_000_000),
        ]),
    );
    client.set_stat(
        "pulled.txt",
        Ok(Some(remote_item("pulled.txt", false, 1_700_000_000))),
    );
    client.set_stat(
        "restored.txt",
        Ok(Some(remote_item("restored.txt", false, 1_700_000_000))),
    );
    let pulled_sha1 = {
        use sha1::{Digest, Sha1};
        Sha1::digest(b"same")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let restored_sha1 = {
        use sha1::{Digest, Sha1};
        Sha1::digest(b"also same")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    client
        .sha1_map
        .lock()
        .unwrap()
        .insert("pulled.txt".to_owned(), pulled_sha1);
    client
        .details_time_map
        .lock()
        .unwrap()
        .insert("pulled.txt".to_owned(), 1_600_000_000);
    client
        .sha1_map
        .lock()
        .unwrap()
        .insert("restored.txt".to_owned(), restored_sha1);

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    let mtime = fs::metadata(&restored)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(mtime, 1_500_000_000);
    // The file pulled only by time takes over the time it was last modified; the row follows.
    let pulled_mtime = fs::metadata(&pulled)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(pulled_mtime, 1_600_000_000);
    let row = repo
        .items
        .lock()
        .unwrap()
        .iter()
        .find(|i| i.remote_path == "pulled.txt")
        .cloned()
        .unwrap();
    assert_eq!(
        (row.last_local_timestamp, row.last_remote_timestamp),
        (1_600_000_000, 1_700_000_000)
    );
}

/// The part file of a download cut off by Syncative's end is removed and never uploaded; other programs' part files stay untouched.
#[test]
fn an_unfinished_download_is_cleaned_up_and_not_uploaded() {
    let tmp = TempDir::new("sync_part");
    let leftover = tmp.write_file(".syncative-123456.part", b"half");
    let foreign = tmp.write_file("movie.part", b"browser");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(!leftover.exists());
    assert!(foreign.exists());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// Rows below a folder another sync folder covers are forgotten once their local copies are gone, so stopping that other folder later can't delete them remotely. Rows of copies still there stay for the leftover clean-up.
#[test]
fn rows_of_vanished_copies_under_a_nested_folder_are_forgotten() {
    let tmp = TempDir::new("sync_nested_rows");
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/Obsidian", tmp.as_str()),
        "Obsidian",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/Obsidian/note.md", tmp.as_str()),
        "Obsidian/note.md",
        1_700_000_000,
        1_700_000_000,
    );
    let leftover = tmp.write_file("Music/song.ogg", b"s");
    repo.insert_item(
        SyncDirId(1),
        leftover.to_str().unwrap(),
        "Music/song.ogg",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    let nested = [
        sync_dir(2, 1, "/elsewhere/Obsidian", "Obsidian"),
        sync_dir(3, 1, "/elsewhere/Music", "Music"),
    ];

    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let outcome = run(
        &r,
        &sd,
        &repo,
        &client,
        &nested,
        &[],
        |_| {},
        &cancel_never(),
        |_| false,
        false,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(!repo.has_item(
        &format!("{}/Obsidian/note.md", tmp.as_str()),
        "Obsidian/note.md"
    ));
    assert!(!repo.has_item(&format!("{}/Obsidian", tmp.as_str()), "Obsidian"));
    assert!(repo.has_item(leftover.to_str().unwrap(), "Music/song.ogg"));
}

/// A folder also synced as its own folder stays out until the user decides; "Sync in both" syncs it here too, a symlink in its place is left alone.
#[test]
fn a_nested_folder_follows_its_filter() {
    let tmp = TempDir::new("sync_nested_filter");
    let elsewhere = TempDir::new("sync_nested_filter_target");
    std::os::unix::fs::symlink(elsewhere.as_str(), tmp.path.join("Linked")).unwrap();
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("Both", true, 1_700_000_000),
            remote_item("Both/a.txt", false, 1_700_000_000),
            remote_item("Open", true, 1_700_000_000),
            remote_item("Open/b.txt", false, 1_700_000_000),
            remote_item("Linked", true, 1_700_000_000),
            remote_item("Linked/c.txt", false, 1_700_000_000),
        ]),
    );
    let nested = [
        sync_dir(2, 1, "/elsewhere/Both", "Both"),
        sync_dir(3, 1, "/elsewhere/Open", "Open"),
        sync_dir(4, 1, elsewhere.as_str(), "Linked"),
    ];
    repo.nested_filters.lock().unwrap().extend([
        (SyncDirId(2), NestedFilter::SyncInBoth),
        (SyncDirId(4), NestedFilter::Symlink),
    ]);

    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let outcome = run(
        &r,
        &sd,
        &repo,
        &client,
        &nested,
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel_never(),
        |_| false,
        false,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(conflicts(&captured.lock().unwrap()).is_empty());
    let downloads: Vec<String> = client
        .copy_to_local_calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.1.clone())
        .collect();
    assert_eq!(downloads, ["Both/a.txt"]);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// A sub-folder Syncative may not read stops the whole folder's pass: nothing below it may pass for deleted, and nothing else is done either.
#[test]
fn an_unreadable_sub_folder_stops_the_pass() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new("sync_denied");
    tmp.write_file("new.txt", b"n");
    let locked = tmp.path.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("inside.txt"), b"i").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("locked", true, 1_700_000_000),
            remote_item("locked/inside.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(outcome, Outcome::Aborted);
    assert_eq!(errors(&events).len(), 1);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// Remote deleted between syncs → mirror locally. DB row cleared.
#[test]
fn remote_deleted_mirrors_locally() {
    let tmp = TempDir::new("sync_remote_del");
    let local = tmp.write_file("gone.txt", b"v1");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "gone.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(!local.exists());
    assert!(!repo.has_item(local.to_str().unwrap(), "gone.txt"));
}

fn conflicts(events: &[SyncEvent]) -> Vec<Conflict> {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            SyncEvent::SyncDirConflicts { conflicts, .. } => Some(conflicts.clone()),
            _ => None,
        })
        .expect("pass reported no conflict list")
}

/// Local copy at 1_700_000_500 and remote copy at 1_700_000_700, both edited since the sync at 1_700_000_000.
fn both_changed(name: &str) -> (TempDir, PathBuf, FakeRepo, FakeBackend) {
    let tmp = TempDir::new(name);
    let local = tmp.write_file("a.txt", b"v2");
    touch_mtime(&local, 1_700_000_500);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("a.txt", false, 1_700_000_700)]));
    client.set_stat(
        "a.txt",
        Ok(Some(remote_item("a.txt", false, 1_700_000_700))),
    );
    (tmp, local, repo, client)
}

/// Both sides changed since the last sync: nothing is transferred and the file is reported as a conflict. The pass itself doesn't set Warning; the app does, for the conflicts it still shows.
#[test]
fn both_sides_changed_is_a_conflict() {
    let (tmp, local, repo, client) = both_changed("sync_conflict_reported");
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    let reported = conflicts(&events);
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].local_path, local.to_str().unwrap());
    assert_eq!(
        (reported[0].local_stamp, reported[0].remote_stamp),
        (1_700_000_500, 1_700_000_700)
    );
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(!events.iter().any(|e| matches!(
        e,
        SyncEvent::SyncDirStateChanged {
            state: crate::domain::run_state::RunState::Warning,
            ..
        }
    )));
}

/// A file waiting for the user doesn't hold up the rest of the folder: other changes in the same pass still go through.
#[test]
fn conflict_does_not_block_other_changes() {
    let (tmp, _local, repo, client) = both_changed("sync_conflict_others");
    let new_local = tmp.write_file("b.txt", b"b");
    client.set_list(
        "",
        Ok(vec![
            remote_item("a.txt", false, 1_700_000_700),
            remote_item("c.txt", false, 1_700_000_000),
        ]),
    );
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(conflicts(&events).len(), 1);
    assert_eq!(
        *client.copy_to_remote_calls.lock().unwrap(),
        vec![(new_local.to_str().unwrap().to_owned(), "b.txt".to_owned())]
    );
    assert_eq!(client.copy_to_local_calls.lock().unwrap().len(), 1);
}

/// The user's choice is applied when the file still looks the way the dialog showed it.
#[test]
fn resolution_keep_local_uploads() {
    let (tmp, _local, repo, client) = both_changed("sync_conflict_keep_local");
    let resolution = Resolution {
        remote_path: "a.txt".into(),
        choice: ConflictChoice::KeepLocal,
        local_stamp: 1_700_000_500,
        remote_stamp: 1_700_000_700,
    };
    let (_outcome, events) = run_resolving(&tmp, &repo, &client, &[resolution]);
    assert!(conflicts(&events).is_empty());
    assert_eq!(client.copy_to_remote_calls.lock().unwrap().len(), 1);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// A choice made for an older state of the file is not applied; the conflict is reported again.
#[test]
fn stale_resolution_is_ignored() {
    let (tmp, _local, repo, client) = both_changed("sync_conflict_stale");
    let resolution = Resolution {
        remote_path: "a.txt".into(),
        choice: ConflictChoice::KeepRemote,
        local_stamp: 1_700_000_400,
        remote_stamp: 1_700_000_700,
    };
    let (_outcome, events) = run_resolving(&tmp, &repo, &client, &[resolution]);
    assert_eq!(conflicts(&events).len(), 1);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// Keep both renames the local copy and fetches the remote one under the original name.
#[test]
fn resolution_keep_both_renames_and_downloads() {
    let (tmp, local, repo, client) = both_changed("sync_conflict_keep_both");
    let resolution = Resolution {
        remote_path: "a.txt".into(),
        choice: ConflictChoice::KeepBoth {
            local_name: "a (1).txt".into(),
        },
        local_stamp: 1_700_000_500,
        remote_stamp: 1_700_000_700,
    };
    let (_outcome, _events) = run_resolving(&tmp, &repo, &client, &[resolution]);
    assert!(local.with_file_name("a (1).txt").exists());
    let downloads = client.copy_to_local_calls.lock().unwrap();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].1, "a.txt");
}

/// Identical content on both sides is no conflict, only a DB update.
#[test]
fn identical_content_is_no_conflict() {
    let (tmp, _local, repo, client) = both_changed("sync_conflict_identical");
    let expected = {
        use sha1::{Digest, Sha1};
        Sha1::digest(b"v2")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    client.set_sha1("a.txt", &expected);
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(conflicts(&events).is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
}

/// A file on both sides that was never tracked, e.g. after a reinstall, with the same time on both sides and no digest on the remote: recorded as synced, not downloaded again.
#[test]
fn untracked_file_with_the_same_time_is_not_downloaded_again() {
    let tmp = TempDir::new("sync_same_time_untracked");
    let local = tmp.write_file("a.txt", b"v1");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("a.txt", false, 1_700_000_000)]));
    client.set_stat(
        "a.txt",
        Ok(Some(remote_item("a.txt", false, 1_700_000_000))),
    );
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(conflicts(&events).is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(repo.has_item(local.to_str().unwrap(), "a.txt"));
}

/// A folder on both sides gets its row from the pass's own listing, also where the remote can't stat it; otherwise every pass would try again.
#[test]
fn a_folder_on_both_sides_is_recorded_once() {
    let tmp = TempDir::new("sync_record_folder");
    let local = PathBuf::from(tmp.as_str()).join("stats");
    fs::create_dir(&local).unwrap();
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("stats", true, 1_700_000_000)]));

    run_full(&tmp, &repo, &client);
    assert!(repo.has_item(local.to_str().unwrap(), "stats"));
    run_full(&tmp, &repo, &client);
    assert_eq!(repo.item_count(), 1);
    assert!(client.stat_calls.lock().unwrap().is_empty());
}

/// Deleted locally but edited remotely: the edit wins and is downloaded instead of deleted.
#[test]
fn remote_edit_beats_local_delete() {
    let tmp = TempDir::new("sync_edit_beats_delete");
    let local = tmp.path.join("a.txt");
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("a.txt", false, 1_700_000_700)]));
    let (_outcome, _events) = run_full(&tmp, &repo, &client);
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert_eq!(client.copy_to_local_calls.lock().unwrap().len(), 1);
}

/// A new local file whose name turned up on the remote after the listing is a conflict, not an upload over the remote copy.
#[test]
fn a_new_file_rechecks_the_remote_before_uploading() {
    let tmp = TempDir::new("sync_new_upload_recheck");
    let local = tmp.write_file("a.txt", b"here");
    touch_mtime(&local, 1_700_000_500);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    client.set_stat(
        "a.txt",
        Ok(Some(remote_item("a.txt", false, 1_700_000_700))),
    );
    client.set_sha1("a.txt", "0000000000000000000000000000000000000000");

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert_eq!(conflicts(&events).len(), 1);
}

/// A new remote file whose name turned up here after the walk is a conflict, not a download over the local copy.
#[test]
fn a_new_file_rechecks_here_before_downloading() {
    let tmp = TempDir::new("sync_new_download_recheck");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("0.txt", false, 1_700_000_700),
            remote_item("a.txt", false, 1_700_000_700),
        ]),
    );
    client.set_sha1("a.txt", "0000000000000000000000000000000000000000");
    client.set_stat(
        "a.txt",
        Ok(Some(remote_item("a.txt", false, 1_700_000_700))),
    );
    // Written here while the pass downloads the file before it.
    let target = tmp.path.join("a.txt");
    *client.during_copy_to_local.lock().unwrap() = Some(Box::new(move |_| {
        if !target.exists() {
            fs::write(&target, b"here").unwrap();
        }
    }));

    let (_outcome, events) = run_full(&tmp, &repo, &client);
    let downloaded: Vec<String> = client
        .copy_to_local_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, r)| r.clone())
        .collect();
    assert_eq!(downloaded, vec!["0.txt".to_owned()]);
    assert_eq!(fs::read(tmp.path.join("a.txt")).unwrap(), b"here");
    assert_eq!(conflicts(&events).len(), 1);
}

/// The listing still shows the old remote copy (cached), but the remote changed meanwhile: the upload turns into a conflict instead of overwriting it.
#[test]
fn upload_rechecks_remote_before_overwriting() {
    let tmp = TempDir::new("sync_preflight_upload");
    let local = tmp.write_file("a.txt", b"v2");
    touch_mtime(&local, 1_700_000_500);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("a.txt", false, 1_700_000_000)]));
    client.set_stat(
        "a.txt",
        Ok(Some(remote_item("a.txt", false, 1_700_000_800))),
    );
    let (_outcome, events) = run_full(&tmp, &repo, &client);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert_eq!(conflicts(&events).len(), 1);
}

/// An app saves the file while it uploads: the row keeps the time of the version sent, so the next pass uploads the new one, and nothing shows as a problem.
#[test]
fn a_save_during_the_upload_is_uploaded_again_next_pass() {
    let tmp = TempDir::new("sync_saved_during_upload");
    let local = tmp.write_file("settings.json", b"{}");
    touch_mtime(&local, 1_700_000_500);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    client.set_stat(
        "settings.json",
        Ok(Some(remote_item("settings.json", false, 1_700_000_500))),
    );
    *client.during_copy_to_remote.lock().unwrap() = Some(Box::new(|path: &str| {
        fs::write(path, b"{\"theme\": \"dark\"}").unwrap();
        touch_mtime(Path::new(path), 1_700_000_900);
    }));
    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let row = repo
        .items
        .lock()
        .unwrap()
        .iter()
        .find(|i| i.remote_path == "settings.json")
        .cloned()
        .unwrap();
    assert_eq!(row.last_local_timestamp, 1_700_000_500);
}

/// rclone stopped reading because the file was written into: the remote keeps its version, the file waits for the next pass, and nothing shows as a problem.
#[test]
fn an_upload_stopped_by_a_write_waits_for_the_next_pass() {
    let tmp = TempDir::new("sync_written_during_upload");
    let local = tmp.write_file("notes.txt", b"draft");
    touch_mtime(&local, 1_700_000_500);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    client.set_copy_to_remote(Err(
        "can't copy - source file is being updated (size changed from 5 to 9)".into(),
    ));
    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(repo.items.lock().unwrap().is_empty());
    // It isn't counted as synced.
    assert_eq!(
        done_line(&events).as_deref(),
        Some("Done — 0 of 1 changes synced, 1 left for the next pass.")
    );
}

/// The line that closes the pass, if it had changes.
fn done_line(events: &[SyncEvent]) -> Option<String> {
    events.iter().find_map(|e| match e {
        SyncEvent::SyncDirStatus { text, .. } if text.starts_with("Done") => Some(text.clone()),
        _ => None,
    })
}

/// Upload that fails with "source gone" after planning — raced with a
/// local delete — is silently swallowed. No DB row written, no error
/// surfaced.
#[test]
fn upload_swallows_source_gone_race() {
    let tmp = TempDir::new("sync_upload_race");
    let local = tmp.write_file("a.txt", b"hi");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    // Simulate the race by removing the source before apply() runs —
    // our `!Path::new(local).exists()` early-exit short-circuits the
    // copy call entirely.
    let client_check = &client;
    fs::remove_file(&local).unwrap();
    let (outcome, events) = run_full(&tmp, &repo, client_check);
    assert_eq!(outcome, Outcome::Synced);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(errors(&events).is_empty());
}

/// `is_cancelled` returning true after the snapshot but before apply
/// bails out with `Outcome::Aborted` and no destructive op fires.
#[test]
fn cancellation_between_snapshot_and_apply_stops_the_pass() {
    let tmp = TempDir::new("sync_cancel");
    let repo = FakeRepo::new();
    // Seed a DB row and no local file → plan would normally emit a
    // DeleteRemote, but we cancel first.
    let local_path = format!("{}/doomed.txt", tmp.as_str());
    repo.insert_item(
        SyncDirId(1),
        &local_path,
        "doomed.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("doomed.txt", false, 1_700_000_000)]),
    );

    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());

    // Cancel-on-first-call: the cancel check fires true right after
    // Snapshot::build, before plan/apply.
    use std::sync::atomic::AtomicBool;
    let cancel = std::sync::Arc::new(AtomicBool::new(true));
    let outcome = run(
        &r,
        &sd,
        &repo,
        &client,
        &[],
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel,
        |_| false,
        false,
    );

    assert_eq!(outcome, Outcome::Aborted);
    assert!(
        client.delete_file_calls.lock().unwrap().is_empty(),
        "no remote deletes must fire when cancelled",
    );
    assert!(
        repo.has_item(&local_path, "doomed.txt"),
        "DB row must survive a cancelled pass",
    );
}

/// The rate-limit probe firing during the list step short-circuits the
/// pass to `Outcome::Degraded`. No plan runs, no destructive actions
/// fire, DB rows are preserved.
#[test]
fn rate_limit_probe_short_circuits_to_degraded() {
    let tmp = TempDir::new("sync_rate_limit_probe");
    let local = tmp.write_file("a.txt", b"hi");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        local.to_str().unwrap(),
        "a.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    // Listing is fine on its own — it's the probe that flags the pass.
    client.set_list("", Ok(vec![]));

    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let cancel = cancel_never();
    let outcome = run(
        &r,
        &sd,
        &repo,
        &client,
        &[],
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel,
        |_| true,
        false,
    );

    assert_eq!(outcome, Outcome::Degraded);
    assert!(local.exists(), "local copy must survive degraded pass");
    assert!(
        repo.has_item(local.to_str().unwrap(), "a.txt"),
        "DB row must survive degraded pass",
    );
    assert!(
        client.delete_file_calls.lock().unwrap().is_empty(),
        "no remote deletes may fire on a degraded pass",
    );
}

/// A remote listing that's missing multiple tracked files under the
/// same parent (ProtonDrive rate-limit: partial-but-not-empty result)
/// must not cascade into mirror-delete-locally. Regression for the
/// 2026-04-18 ProtonDrive incident.
#[test]
fn delete_local_skipped_when_parent_listing_has_no_db_siblings() {
    let tmp = TempDir::new("sync_pd_listing_partial");
    // Five tracked siblings under "dir/" — all present locally, all
    // present in the DB, but the listing returns none of them (but
    // still enough root-level items to pass the global 2/3 threshold).
    let mut locals: Vec<PathBuf> = Vec::new();
    for i in 0..5 {
        let p = tmp.write_file(&format!("dir/file_{i}.txt"), b"x");
        touch_mtime(&p, 1_700_000_000);
        locals.push(p);
    }
    // Root-level padding so the global threshold (listing >= 2/3 of db)
    // still passes — isolates the per-parent check.
    let mut roots: Vec<PathBuf> = Vec::new();
    for i in 0..20 {
        let p = tmp.write_file(&format!("root_{i}.txt"), b"r");
        touch_mtime(&p, 1_700_000_000);
        roots.push(p);
    }

    let repo = FakeRepo::new();
    for (i, p) in locals.iter().enumerate() {
        repo.insert_item(
            SyncDirId(1),
            p.to_str().unwrap(),
            &format!("dir/file_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
    }
    for (i, p) in roots.iter().enumerate() {
        repo.insert_item(
            SyncDirId(1),
            p.to_str().unwrap(),
            &format!("root_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
    }

    let client = FakeBackend::default();
    // Listing: all root files present, NONE of the dir/ siblings
    // present (rate-limit returned an empty subfolder).
    let mut listing = Vec::new();
    for i in 0..20 {
        listing.push(remote_item(&format!("root_{i}.txt"), false, 1_700_000_000));
    }
    client.set_list("", Ok(listing));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced, "global threshold should pass");
    // None of the dir/ files should have been removed locally.
    for p in &locals {
        assert!(
            p.exists(),
            "local file must survive a listing missing all DB siblings: {}",
            p.display(),
        );
    }
    // Their DB rows must stick around for the next pass.
    for (i, p) in locals.iter().enumerate() {
        assert!(
            repo.has_item(p.to_str().unwrap(), &format!("dir/file_{i}.txt")),
            "DB row for dir/file_{i}.txt must survive",
        );
    }
}

/// A legitimate remote-side delete of a single file MUST still
/// propagate locally, even with the new sibling check — the parent
/// listing still shows other DB-tracked siblings.
#[test]
fn delete_local_still_fires_with_visible_sibling() {
    let tmp = TempDir::new("sync_pd_sibling_visible");
    let gone = tmp.write_file("dir/gone.txt", b"x");
    let sibling = tmp.write_file("dir/kept.txt", b"y");
    touch_mtime(&gone, 1_700_000_000);
    touch_mtime(&sibling, 1_700_000_000);

    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        gone.to_str().unwrap(),
        "dir/gone.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        sibling.to_str().unwrap(),
        "dir/kept.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    // Listing has the sibling but not the deleted file.
    client.set_list(
        "",
        Ok(vec![remote_item("dir/kept.txt", false, 1_700_000_000)]),
    );

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(!gone.exists(), "legit delete must mirror locally");
    assert!(sibling.exists(), "unaffected sibling must survive");
    assert!(!repo.has_item(gone.to_str().unwrap(), "dir/gone.txt"));
    assert!(repo.has_item(sibling.to_str().unwrap(), "dir/kept.txt"));
}

/// A legitimate mass-delete + replace scenario: the user wiped all
/// DB-tracked files under a parent and populated it with new content.
/// The listing comes back non-empty but doesn't contain any of the
/// old DB-tracked items. The guard must NOT treat this as a rate-
/// limit glitch — a non-empty enumeration of the parent is proof the
/// list call succeeded, so the missing DB-tracked files were really
/// deleted and local copies should mirror the delete.
#[test]
fn delete_local_fires_when_listing_replaced_under_parent() {
    let tmp = TempDir::new("sync_pd_mass_replace");
    let old_a = tmp.write_file("dir/old_a.txt", b"x");
    let old_b = tmp.write_file("dir/old_b.txt", b"y");
    touch_mtime(&old_a, 1_700_000_000);
    touch_mtime(&old_b, 1_700_000_000);

    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        old_a.to_str().unwrap(),
        "dir/old_a.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        old_b.to_str().unwrap(),
        "dir/old_b.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    // Listing: different content under the same parent — none of the
    // DB-tracked files survive, but two new ones are present. A true
    // rate-limit glitch would return zero items under dir/.
    client.set_list(
        "",
        Ok(vec![
            remote_item("dir/new_a.txt", false, 1_700_000_000),
            remote_item("dir/new_b.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(
        !old_a.exists(),
        "old DB-tracked file must be removed locally when listing enumerates the parent",
    );
    assert!(
        !old_b.exists(),
        "second old DB-tracked file must be removed locally",
    );
    assert!(!repo.has_item(old_a.to_str().unwrap(), "dir/old_a.txt"));
    assert!(!repo.has_item(old_b.to_str().unwrap(), "dir/old_b.txt"));
}

/// The symmetric case: a local walk that's missing multiple tracked
/// files under the same parent (concurrent-writer race, permission
/// glitch) must not cascade into mirror-delete-remotely.
#[test]
fn delete_remote_skipped_when_parent_walk_has_no_db_siblings() {
    let tmp = TempDir::new("sync_pd_walk_partial");
    // The DB has five siblings under "dir/" and 20 at root, but the
    // walk sees none of the dir/ siblings (e.g. Syncthing just wiped
    // that subtree mid-pass). The listing still has everything.
    let repo = FakeRepo::new();
    for i in 0..5 {
        let local_path = format!("{}/dir/file_{i}.txt", tmp.as_str());
        repo.insert_item(
            SyncDirId(1),
            &local_path,
            &format!("dir/file_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
    }
    // Root-level padding passes the global threshold.
    let mut roots: Vec<PathBuf> = Vec::new();
    for i in 0..20 {
        let p = tmp.write_file(&format!("root_{i}.txt"), b"r");
        touch_mtime(&p, 1_700_000_000);
        repo.insert_item(
            SyncDirId(1),
            p.to_str().unwrap(),
            &format!("root_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
        roots.push(p);
    }

    let client = FakeBackend::default();
    let mut listing = Vec::new();
    for i in 0..20 {
        listing.push(remote_item(&format!("root_{i}.txt"), false, 1_700_000_000));
    }
    for i in 0..5 {
        listing.push(remote_item(
            &format!("dir/file_{i}.txt"),
            false,
            1_700_000_000,
        ));
    }
    client.set_list("", Ok(listing));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(
        client.delete_file_calls.lock().unwrap().is_empty(),
        "no remote deletes must fire when walk has no DB siblings under the parent",
    );
    assert!(
        client.purge_calls.lock().unwrap().is_empty(),
        "no remote purges must fire either",
    );
    // DB rows under dir/ must survive for the next pass.
    for i in 0..5 {
        let local_path = format!("{}/dir/file_{i}.txt", tmp.as_str());
        assert!(
            repo.has_item(&local_path, &format!("dir/file_{i}.txt")),
            "DB row for dir/file_{i}.txt must survive",
        );
    }
}

/// A sub-folder the user emptied (it still exists, just without files) mirrors the deletes remotely; only a missing folder is a reason to doubt the walk.
#[test]
fn emptied_sub_folder_mirrors_deletes_remotely() {
    let tmp = TempDir::new("sync_emptied_dir");
    fs::create_dir_all(tmp.path.join("dir")).unwrap();
    let repo = FakeRepo::new();
    let mut listing = vec![remote_item("dir", true, 1_700_000_000)];
    for i in 0..3 {
        repo.insert_item(
            SyncDirId(1),
            &format!("{}/dir/file_{i}.txt", tmp.as_str()),
            &format!("dir/file_{i}.txt"),
            1_700_000_000,
            1_700_000_000,
        );
        listing.push(remote_item(
            &format!("dir/file_{i}.txt"),
            false,
            1_700_000_000,
        ));
    }
    let client = FakeBackend::default();
    client.set_list("", Ok(listing));

    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert_eq!(client.delete_file_calls.lock().unwrap().len(), 3);
}

/// A folder that exists on both sides without a DB row gets one, so deleting it later on one side isn't undone from the other.
#[test]
fn untracked_folder_on_both_sides_is_recorded() {
    let tmp = TempDir::new("sync_record_dir");
    let dir = tmp.path.join("dir");
    fs::create_dir_all(&dir).unwrap();
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("dir", true, 1_700_000_000)]));
    client.set_stat("dir", Ok(Some(remote_item("dir", true, 1_700_000_000))));

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(repo.has_item(dir.to_str().unwrap(), "dir"));
    // Bookkeeping isn't reported as a synced change.
    assert!(
        !events.iter().any(
            |e| matches!(e, SyncEvent::SyncDirStatus { text, .. } if text.starts_with("Done"))
        )
    );
}

/// A walk I/O error on a subtree (simulated via chmod 000 so read_dir
/// fails) must NOT cascade into `DeleteRemote` for items under that
/// subtree. The unreliable set is the primary guard; the pass ends
/// without destructive calls to the client.
///
/// This is the regression for the 2026-04-18 ProtonDrive incident
/// where Syncthing was racing Syncative on the same tree: an entry's
/// `file_type()` returned ENOENT mid-walk, the entry got silently
/// dropped, the child appeared "missing locally", and `DeleteRemote`
/// trashed both.
#[test]
fn walk_read_dir_error_blocks_delete_remote_under_subtree() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("sync_walk_err");
    // Layout: one healthy file at root, one unreadable subtree with a
    // tracked child. The unreadable subtree is the simulation of the
    // failure mode.
    let healthy = tmp.write_file("ok.txt", b"x");
    touch_mtime(&healthy, 1_700_000_000);
    let trapped_dir = tmp.write_file("trap/child.txt", b"x");
    touch_mtime(&trapped_dir, 1_700_000_000);
    let trap_dir_path = tmp.path.join("trap");
    fs::set_permissions(&trap_dir_path, fs::Permissions::from_mode(0o000)).unwrap();
    // Cleanup guard — restore so TempDir can be dropped even if the
    // assertion below panics.
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = Restore(trap_dir_path.clone());

    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        healthy.to_str().unwrap(),
        "ok.txt",
        1_700_000_000,
        1_700_000_000,
    );
    repo.insert_item(
        SyncDirId(1),
        trapped_dir.to_str().unwrap(),
        "trap/child.txt",
        1_700_000_000,
        1_700_000_000,
    );

    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("ok.txt", false, 1_700_000_000),
            remote_item("trap", true, 1_700_000_000),
            remote_item("trap/child.txt", false, 1_700_000_000),
        ]),
    );

    // A directory Syncative may not read now stops the pass altogether (see `an_unreadable_sub_folder_stops_the_pass`).
    let (outcome, _events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Aborted);
    assert!(
        client.delete_file_calls.lock().unwrap().is_empty(),
        "no file deletes may fire while the walk reported an error on the subtree",
    );
    assert!(
        client.purge_calls.lock().unwrap().is_empty(),
        "no directory purges may fire either",
    );
    assert!(
        repo.has_item(trapped_dir.to_str().unwrap(), "trap/child.txt"),
        "DB row for trapped child must survive the pass",
    );
}

/// `ancestor_in_set` walks up to the empty-string root. Regression for
/// the edge where the unreliable flag is on the root itself.
#[test]
fn ancestor_in_set_walks_up_to_root() {
    let mut set = HashSet::new();
    assert!(!ancestor_in_set("a/b/c", &set));
    set.insert("a/b".to_owned());
    assert!(ancestor_in_set("a/b/c", &set));
    assert!(ancestor_in_set("a/b", &set));
    assert!(!ancestor_in_set("a", &set));

    let mut root_set = HashSet::new();
    root_set.insert(String::new());
    assert!(ancestor_in_set("any/path", &root_set));
    assert!(ancestor_in_set("a", &root_set));
}

/// Editor swap files are filtered from the local walk — never show up
/// as new items.
#[test]
fn editor_swap_files_are_not_seen() {
    let tmp = TempDir::new("sync_swap");
    let real = tmp.write_file("doc.txt", b"v1");
    touch_mtime(&real, 1_700_000_000);
    let swap = tmp.write_file(".doc.txt.kate-swp", b"tmp");
    touch_mtime(&swap, 1_700_000_000);

    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("doc.txt", false, 1_700_000_000)]));
    // doc.txt is brand new (no DB row); expected action: record it.
    // Stat after upsert returns the same item.
    client.set_stat(
        "doc.txt",
        Ok(Some(remote_item("doc.txt", false, 1_700_000_000))),
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    // No upload for the swap file.
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// One pass of a sync folder synced with the remote folder "Photos", whose only file sits alone in a subfolder: the case an empty listing would delete, as no sibling proves the listing wrong.
fn run_in_photos(
    name: &str,
    synced_before: bool,
    client: &FakeBackend,
) -> (Outcome, Vec<SyncEvent>, PathBuf, FakeRepo, TempDir) {
    let tmp = TempDir::new(name);
    let local = tmp.write_file("sub/x.jpg", b"photo");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    if synced_before {
        repo.insert_item(
            SyncDirId(1),
            local.to_str().unwrap(),
            "Photos/sub/x.jpg",
            1_700_000_000,
            1_700_000_000,
        );
    }
    let r = remote(1, "TestRemote");
    let sd = sync_dir(1, 1, tmp.as_str(), "Photos");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let outcome = run(
        &r,
        &sd,
        &repo,
        client,
        &[],
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel_never(),
        |_| false,
        false,
    );
    let events = captured.lock().unwrap().clone();
    (outcome, events, local, repo, tmp)
}

fn stops_with_remote_folder_not_found(
    outcome: Outcome,
    events: &[SyncEvent],
    local: &Path,
    repo: &FakeRepo,
    client: &FakeBackend,
) {
    assert_eq!(outcome, Outcome::Aborted);
    assert!(
        matches!(errors(events).as_slice(), [SyncError::General(path, msg)] if path == "Photos" && msg == "Remote folder not found"),
        "{:?}",
        errors(events)
    );
    assert!(local.exists());
    assert_eq!(repo.item_count(), 1);
    assert!(client.mkdir_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// The native Proton client lists a folder that is gone (renamed, moved or deleted on the remote) as empty.
#[test]
fn a_synced_folder_listed_empty_and_gone_stops_without_deleting() {
    let client = FakeBackend::default();
    client.set_list("Photos", Ok(Vec::new()));
    let (outcome, events, local, repo, _tmp) = run_in_photos("sync_root_gone_empty", true, &client);
    stops_with_remote_folder_not_found(outcome, &events, &local, &repo, &client);
}

/// rclone reports a folder that is gone as an error.
#[test]
fn a_synced_folder_reported_missing_stops_without_deleting() {
    let client = FakeBackend::default();
    client.set_list("Photos", Err("directory not found".to_owned()));
    let (outcome, events, local, repo, _tmp) = run_in_photos("sync_root_gone_error", true, &client);
    stops_with_remote_folder_not_found(outcome, &events, &local, &repo, &client);
}

/// A folder that was never synced has nothing to lose: the remote folder is created and the files go up.
#[test]
fn a_missing_folder_is_created_for_the_first_sync() {
    let client = FakeBackend::default();
    client.set_list("Photos", Err("directory not found".to_owned()));
    let (outcome, events, _local, _repo, _tmp) = run_in_photos("sync_root_first", false, &client);
    assert_eq!(outcome, Outcome::Synced, "{:?}", errors(&events));
    assert_eq!(
        client
            .mkdir_calls
            .lock()
            .unwrap()
            .first()
            .map(String::as_str),
        Some("Photos")
    );
    assert_eq!(client.copy_to_remote_calls.lock().unwrap().len(), 1);
}

/// An existing folder emptied on the remote is no missing folder.
#[test]
fn an_emptied_folder_is_not_reported_missing() {
    let client = FakeBackend::default();
    client.set_list("Photos", Ok(Vec::new()));
    client.set_stat(
        "Photos",
        Ok(Some(remote_item("Photos", true, 1_700_000_000))),
    );
    let (_outcome, events, _local, _repo, _tmp) = run_in_photos("sync_root_emptied", true, &client);
    assert!(
        !errors(&events)
            .iter()
            .any(|e| matches!(e, SyncError::General(_, msg) if msg == "Remote folder not found"))
    );
}

/// [`run_full`] for a folder of the given mode whose rows were written under `rows_mode`.
fn run_mode(
    tmp: &TempDir,
    repo: &FakeRepo,
    client: &FakeBackend,
    mode: SyncMode,
    rows_mode: SyncMode,
) -> (Outcome, Vec<SyncEvent>) {
    run_backup(tmp, repo, client, mode, rows_mode, false)
}

/// [`run_mode`] with [`SyncDir::sync_deletions`] set to `sync_deletions`.
fn run_backup(
    tmp: &TempDir,
    repo: &FakeRepo,
    client: &FakeBackend,
    mode: SyncMode,
    rows_mode: SyncMode,
    sync_deletions: bool,
) -> (Outcome, Vec<SyncEvent>) {
    let r = remote(1, "TestRemote");
    let mut sd = sync_dir(1, 1, tmp.as_str(), "");
    sd.mode = mode;
    sd.rows_mode = rows_mode;
    sd.sync_deletions = sync_deletions;
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let outcome = run(
        &r,
        &sd,
        repo,
        client,
        &[],
        &[],
        |e| captured.lock().unwrap().push(e),
        &cancel_never(),
        |_| false,
        false,
    );
    let events = captured.lock().unwrap().clone();
    (outcome, events)
}

/// A synced file `name` in `tmp`, recorded at `ts` on both sides, plus a synced sibling `keep.txt` on both sides, so a listing or walk without `name` counts as complete.
fn synced_pair(tmp: &TempDir, repo: &FakeRepo, name: &str, ts: i64) -> String {
    let keep = tmp.write_file("keep.txt", b"keep");
    touch_mtime(&keep, ts);
    repo.insert_item(SyncDirId(1), keep.to_str().unwrap(), "keep.txt", ts, ts);
    let local_path = format!("{}/{name}", tmp.as_str());
    repo.insert_item(SyncDirId(1), &local_path, name, ts, ts);
    local_path
}

#[test]
fn a_cloud_backup_keeps_files_deleted_here() {
    let tmp = TempDir::new("upload_local_del");
    let repo = FakeRepo::new();
    let local_path = synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("gone.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Upload, SyncMode::Upload);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    // The row stays, so the database still stands in for the remote listing.
    assert!(repo.has_item(&local_path, "gone.txt"));
}

#[test]
fn a_cloud_backup_uploads_files_deleted_or_changed_on_the_remote_again() {
    let tmp = TempDir::new("upload_remote_del");
    let repo = FakeRepo::new();
    let deleted = synced_pair(&tmp, &repo, "deleted.txt", 1_700_000_000);
    touch_mtime(&tmp.write_file("deleted.txt", b"mine"), 1_700_000_000);
    let changed = tmp.write_file("changed.txt", b"mine");
    touch_mtime(&changed, 1_700_000_000);
    repo.insert_item(
        SyncDirId(1),
        changed.to_str().unwrap(),
        "changed.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("changed.txt", false, 1_750_000_000),
        ]),
    );
    client.set_stat(
        "changed.txt",
        Ok(Some(remote_item("changed.txt", false, 1_750_000_000))),
    );

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Upload, SyncMode::Upload);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let mut uploaded: Vec<String> = client
        .copy_to_remote_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, remote)| remote.clone())
        .collect();
    uploaded.sort();
    assert_eq!(uploaded, ["changed.txt", "deleted.txt"]);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(Path::new(&deleted).exists());
}

#[test]
fn a_cloud_backup_leaves_files_only_on_the_remote_alone_but_records_them() {
    let tmp = TempDir::new("upload_remote_only");
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("theirs.txt", false, 1_700_000_000)]),
    );

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Upload, SyncMode::Upload);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(!tmp.path.join("theirs.txt").exists());
    assert!(repo.has_item(&format!("{}/theirs.txt", tmp.as_str()), "theirs.txt"));
}

#[test]
fn a_local_backup_keeps_files_deleted_on_the_remote() {
    let tmp = TempDir::new("download_remote_del");
    let repo = FakeRepo::new();
    let local_path = synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    touch_mtime(&tmp.write_file("gone.txt", b"mine"), 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("keep.txt", false, 1_700_000_000)]));

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Download, SyncMode::Download);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(Path::new(&local_path).exists());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    // No longer synced: the row goes, the copy stays.
    assert!(!repo.has_item(&local_path, "gone.txt"));
}

#[test]
fn a_local_backup_downloads_files_deleted_or_changed_here_again() {
    let tmp = TempDir::new("download_local_del");
    let repo = FakeRepo::new();
    let deleted = synced_pair(&tmp, &repo, "deleted.txt", 1_700_000_000);
    let changed = tmp.write_file("changed.txt", b"edited here");
    touch_mtime(&changed, 1_750_000_000);
    repo.insert_item(
        SyncDirId(1),
        changed.to_str().unwrap(),
        "changed.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("deleted.txt", false, 1_700_000_000),
            remote_item("changed.txt", false, 1_700_000_000),
        ]),
    );
    client.set_stat(
        "changed.txt",
        Ok(Some(remote_item("changed.txt", false, 1_700_000_000))),
    );

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Download, SyncMode::Download);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let mut downloaded: Vec<String> = client
        .copy_to_local_calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, remote)| remote.clone())
        .collect();
    downloaded.sort();
    assert_eq!(downloaded, ["changed.txt", "deleted.txt"]);
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(Path::new(&deleted).exists());
}

#[test]
fn a_local_backup_leaves_files_only_here_alone() {
    let tmp = TempDir::new("download_local_only");
    touch_mtime(&tmp.write_file("mine.txt", b"mine"), 1_700_000_000);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::Download, SyncMode::Download);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(tmp.path.join("mine.txt").exists());
}

#[test]
fn a_cloud_backup_passing_deletions_on_deletes_files_deleted_here_but_not_files_only_on_the_remote()
{
    let tmp = TempDir::new("upload_sync_del");
    let repo = FakeRepo::new();
    let local_path = synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    // Recorded by an earlier pass as only on the remote: no local time.
    let theirs = format!("{}/theirs.txt", tmp.as_str());
    repo.insert_item(SyncDirId(1), &theirs, "theirs.txt", 0, 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("gone.txt", false, 1_700_000_000),
            remote_item("theirs.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Upload,
        SyncMode::Upload,
        true,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert_eq!(*client.delete_file_calls.lock().unwrap(), ["gone.txt"]);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(!repo.has_item(&local_path, "gone.txt"));
    assert!(repo.has_item(&theirs, "theirs.txt"));
}

#[test]
fn a_cloud_backup_passing_deletions_on_deletes_nothing_when_the_folder_is_empty() {
    // An empty sync folder more likely means an unmounted disk than everything deleted.
    let tmp = TempDir::new("upload_sync_del_empty");
    let repo = FakeRepo::new();
    for name in ["a.txt", "b.txt"] {
        repo.insert_item(
            SyncDirId(1),
            &format!("{}/{name}", tmp.as_str()),
            name,
            1_700_000_000,
            1_700_000_000,
        );
    }
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("a.txt", false, 1_700_000_000),
            remote_item("b.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Upload,
        SyncMode::Upload,
        true,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
}

#[test]
fn a_local_backup_passing_deletions_on_deletes_files_deleted_on_the_remote() {
    let tmp = TempDir::new("download_sync_del");
    let repo = FakeRepo::new();
    let local_path = synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    touch_mtime(&tmp.write_file("gone.txt", b"mine"), 1_700_000_000);
    touch_mtime(&tmp.write_file("mine.txt", b"only here"), 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("keep.txt", false, 1_700_000_000)]));

    let (outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Download,
        SyncMode::Download,
        true,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(!Path::new(&local_path).exists());
    assert!(!repo.has_item(&local_path, "gone.txt"));
    assert!(tmp.path.join("mine.txt").exists());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
}

/// A local backup passing deletions on deletes its copy also when it changed here after the walk: its source is the remote, so it never uploads.
#[test]
fn a_local_backup_never_uploads_a_copy_it_was_to_delete() {
    let tmp = TempDir::new("download_sync_del_edited");
    let repo = FakeRepo::new();
    let local_path = synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    touch_mtime(&tmp.write_file("gone.txt", b"mine"), 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("new.txt", false, 1_700_000_000),
        ]),
    );
    // Edited while the pass downloads new.txt.
    let edited = PathBuf::from(&local_path);
    *client.during_copy_to_local.lock().unwrap() = Some(Box::new(move |_| {
        touch_mtime(&edited, 1_700_000_500);
    }));

    let (outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Download,
        SyncMode::Download,
        true,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(!Path::new(&local_path).exists());
}

/// A cloud backup passing deletions on deletes its remote copy also when it changed there after the listing: its source is here, so it never downloads.
#[test]
fn a_cloud_backup_never_downloads_a_copy_it_was_to_delete() {
    let tmp = TempDir::new("upload_sync_del_edited");
    let repo = FakeRepo::new();
    synced_pair(&tmp, &repo, "gone.txt", 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("gone.txt", false, 1_700_000_000),
        ]),
    );
    client.set_stat(
        "gone.txt",
        Ok(Some(remote_item("gone.txt", false, 1_700_000_500))),
    );

    let (outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Upload,
        SyncMode::Upload,
        true,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert_eq!(*client.delete_file_calls.lock().unwrap(), ["gone.txt"]);
}

/// A local backup with a folder where the remote has a file of that name: the download can't replace the folder, so the user is told instead.
#[test]
fn a_local_backup_puts_a_file_against_a_folder_to_the_user() {
    let tmp = TempDir::new("download_file_vs_folder");
    let repo = FakeRepo::new();
    touch_mtime(&tmp.write_file("x/a.txt", b"a"), 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("x", false, 1_700_000_900)]));

    let (_outcome, events) = run_backup(
        &tmp,
        &repo,
        &client,
        SyncMode::Download,
        SyncMode::Download,
        false,
    );
    assert_eq!(errors(&events).len(), 1);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(tmp.path.join("x/a.txt").exists());
}

/// Back to two-way after a cloud backup: what the backup kept for files deleted here comes down instead of being deleted from the remote, and the rows count as two-way only once none of those is left.
#[test]
fn switching_a_cloud_backup_to_sync_restores_what_it_kept() {
    let tmp = TempDir::new("upload_to_sync");
    let repo = FakeRepo::new();
    synced_pair(&tmp, &repo, "kept.txt", 1_700_000_000);
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("keep.txt", false, 1_700_000_000),
            remote_item("kept.txt", false, 1_700_000_000),
        ]),
    );

    let (outcome, events) = run_mode(&tmp, &repo, &client, SyncMode::TwoWay, SyncMode::Upload);
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert_eq!(client.copy_to_local_calls.lock().unwrap().len(), 1);
    assert_eq!(*repo.rows_mode.lock().unwrap(), None);

    // The next pass finds nothing left to restore.
    let (outcome, _) = run_mode(&tmp, &repo, &client, SyncMode::TwoWay, SyncMode::Upload);
    assert_eq!(outcome, Outcome::Synced);
    assert_eq!(
        *repo.rows_mode.lock().unwrap(),
        Some((SyncDirId(1), SyncMode::TwoWay))
    );
}

/// The folder sync reaches the remote and the database only through the port traits, which is what lets these tests run it against fakes: no code under `src/engine/folder/` names an adapter or the Go library directly.
#[test]
fn the_folder_sync_uses_no_adapter_directly() {
    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/engine/folder"),
        &mut files,
    );
    // Split, so this file doesn't name them itself.
    let forbidden = [concat!("infra", "structure"), concat!("syncative", "_go")];
    let mut found = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            if forbidden.iter().any(|f| code.contains(f)) {
                found.push(format!("{}:{}: {code}", file.display(), n + 1));
            }
        }
    }
    assert!(!files.is_empty());
    assert!(
        found.is_empty(),
        "the folder sync names an adapter:\n{}",
        found.join("\n")
    );
}

/// Every transfer names what it moves, a folder with a slash, as the progress of the pass; the closing line stays a status of its own.
#[test]
fn transfers_name_their_files_and_folders_as_progress() {
    let tmp = TempDir::new("sync_progress_lines");
    fs::create_dir_all(tmp.path.join("docs")).unwrap();
    let local = tmp.write_file("docs/a.txt", b"hi");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![]));
    client.set_stat("docs", Ok(Some(remote_item("docs", true, 1_700_000_000))));
    // Not there before the upload, there after it.
    client.set_stat_sequence(
        "docs/a.txt",
        vec![
            Ok(None),
            Ok(Some(remote_item("docs/a.txt", false, 1_700_000_000))),
        ],
    );

    let (outcome, events) = run_full(&tmp, &repo, &client);
    assert_eq!(outcome, Outcome::Synced);
    let progress: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            SyncEvent::SyncDirProgress { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    let shown = |name: &str| crate::util::fmt_home(&format!("{}/{name}", tmp.as_str()));
    assert_eq!(
        progress,
        [
            format!("[1/2] Uploading '{}/'…", shown("docs")),
            format!("[2/2] Uploading '{}'…", shown("docs/a.txt")),
        ]
    );
    assert_eq!(
        done_line(&events).as_deref(),
        Some("Done — 2 changes synced.")
    );
}

/// A pass against a remote of `kind`, which may ignore case.
fn run_on_kind(
    tmp: &TempDir,
    repo: &FakeRepo,
    client: &FakeBackend,
    kind: crate::domain::remote::ProviderKind,
) -> (Outcome, Vec<SyncEvent>) {
    run_on_kind_resolving(tmp, repo, client, kind, &[])
}

fn run_on_kind_resolving(
    tmp: &TempDir,
    repo: &FakeRepo,
    client: &FakeBackend,
    kind: crate::domain::remote::ProviderKind,
    resolutions: &[Resolution],
) -> (Outcome, Vec<SyncEvent>) {
    let mut r = remote(1, "TestRemote");
    r.provider_kind = Some(kind);
    let sd = sync_dir(1, 1, tmp.as_str(), "");
    let captured: Mutex<Vec<SyncEvent>> = Mutex::new(Vec::new());
    let cancel = cancel_never();
    let outcome = run(
        &r,
        &sd,
        repo,
        client,
        &[],
        resolutions,
        |e| captured.lock().unwrap().push(e),
        &cancel,
        |_| false,
        false,
    );
    let events = captured.lock().unwrap().clone();
    (outcome, events)
}

/// A rename here that only changes the case, on a remote that ignores case: renamed there, never uploaded under the new name and deleted under the old one, which is the same file there. The row follows.
#[test]
fn a_case_only_rename_here_is_renamed_on_a_remote_that_ignores_case() {
    let tmp = TempDir::new("case_rename_here");
    let local = tmp.write_file("Rename.txt", b"r");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    let old_local = format!("{}/rename.txt", tmp.as_str());
    repo.insert_item(
        SyncDirId(1),
        &old_local,
        "rename.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("rename.txt", false, 1_700_000_000)]),
    );

    let (outcome, events) = run_on_kind(
        &tmp,
        &repo,
        &client,
        crate::domain::remote::ProviderKind::Dropbox,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    assert_eq!(
        *client.rename_calls.lock().unwrap(),
        [("rename.txt".to_owned(), "Rename.txt".to_owned())]
    );
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(local.exists());
    assert!(repo.has_item(local.to_str().unwrap(), "Rename.txt"));
    assert!(!repo.has_item(&old_local, "rename.txt"));
}

/// The same rename made on the remote: the local file is renamed, not downloaded anew and deleted under its old name.
#[test]
fn a_case_only_rename_on_the_remote_is_renamed_here() {
    let tmp = TempDir::new("case_rename_remote");
    let old = tmp.write_file("rename.txt", b"r");
    touch_mtime(&old, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        old.to_str().unwrap(),
        "rename.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("Rename.txt", false, 1_700_000_000)]),
    );

    let (outcome, events) = run_on_kind(
        &tmp,
        &repo,
        &client,
        crate::domain::remote::ProviderKind::OneDrive,
    );
    assert_eq!(outcome, Outcome::Synced);
    assert!(errors(&events).is_empty());
    let names: Vec<String> = fs::read_dir(tmp.as_str())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["Rename.txt"]);
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(client.rename_calls.lock().unwrap().is_empty());
    let new_local = format!("{}/Rename.txt", tmp.as_str());
    assert!(repo.has_item(&new_local, "Rename.txt"));
}

/// Two local files whose names differ only in case, against a remote that ignores case: the one the remote has syncs, the other gets an error instead of a question on every pass, and nothing is deleted.
#[test]
fn names_a_remote_cant_keep_apart_are_put_to_the_user() {
    let tmp = TempDir::new("case_clash");
    let upper = tmp.write_file("Both.txt", b"upper");
    let lower = tmp.write_file("both.txt", b"lower");
    touch_mtime(&upper, 1_700_000_000);
    touch_mtime(&lower, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        upper.to_str().unwrap(),
        "Both.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("Both.txt", false, 1_700_000_000)]));

    let (_, events) = run_on_kind(
        &tmp,
        &repo,
        &client,
        crate::domain::remote::ProviderKind::Dropbox,
    );
    assert!(errors(&events).is_empty(), "{:?}", errors(&events));
    let reported = conflicts(&events);
    assert_eq!(reported.len(), 1, "{reported:?}");
    let case = reported[0].case.as_ref().expect("a case clash");
    assert!(reported[0].local_path.ends_with("/both.txt"));
    assert_eq!(reported[0].remote_path, "both.txt");
    assert_eq!(case.kept, "Both.txt");
    assert!(case.local && !case.is_dir);
    assert_eq!(reported[0].local.size, Some(5));
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_remote_calls.lock().unwrap().is_empty());
    assert!(client.copy_to_local_calls.lock().unwrap().is_empty());
    assert!(upper.exists() && lower.exists());
}

/// Folders `Dir` and `dir` here, merged into `Dir` on a remote that ignores case: `dir` is put to the user, and none of its files is deleted on either side.
#[test]
fn a_folder_the_remote_merged_with_another_is_not_deleted() {
    let tmp = TempDir::new("case_folders");
    let x = tmp.write_file("Dir/x.txt", b"x");
    let y = tmp.write_file("dir/y.txt", b"y");
    touch_mtime(&x, 1_700_000_000);
    touch_mtime(&y, 1_700_000_000);
    let repo = FakeRepo::new();
    for (local, remote) in [
        ("Dir", "Dir"),
        ("dir", "dir"),
        ("Dir/x.txt", "Dir/x.txt"),
        ("dir/y.txt", "dir/y.txt"),
    ] {
        repo.insert_item(
            SyncDirId(1),
            &format!("{}/{local}", tmp.as_str()),
            remote,
            1_700_000_000,
            1_700_000_000,
        );
    }
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![
            remote_item("Dir", true, 1_700_000_000),
            remote_item("Dir/x.txt", false, 1_700_000_000),
            remote_item("Dir/y.txt", false, 1_700_000_000),
        ]),
    );

    let (_, events) = run_on_kind(
        &tmp,
        &repo,
        &client,
        crate::domain::remote::ProviderKind::Koofr,
    );
    let reported = conflicts(&events);
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].case.as_ref().is_some_and(|c| c.is_dir));
    assert!(client.delete_file_calls.lock().unwrap().is_empty());
    assert!(client.purge_calls.lock().unwrap().is_empty());
    assert!(client.rename_calls.lock().unwrap().is_empty());
    assert!(x.exists() && y.exists());
}

/// The user's new name for a name a remote can't keep apart from another: renamed here, its row forgotten; the next pass uploads it.
#[test]
fn a_name_that_clashes_in_case_is_renamed_as_the_user_chose() {
    let tmp = TempDir::new("case_clash_rename");
    let upper = tmp.write_file("Both.txt", b"upper");
    let lower = tmp.write_file("both.txt", b"lower");
    touch_mtime(&upper, 1_700_000_000);
    touch_mtime(&lower, 1_700_000_100);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        upper.to_str().unwrap(),
        "Both.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list("", Ok(vec![remote_item("Both.txt", false, 1_700_000_000)]));
    let kind = crate::domain::remote::ProviderKind::Dropbox;
    let (_, events) = run_on_kind(&tmp, &repo, &client, kind);
    let clash = conflicts(&events).remove(0);
    let resolve = |name: &str| Resolution {
        remote_path: clash.remote_path.clone(),
        choice: ConflictChoice::RenameClash {
            name: name.to_owned(),
        },
        local_stamp: clash.local_stamp,
        remote_stamp: clash.remote_stamp,
    };

    // A name that would clash again is refused, and nothing moves.
    let (_, events) = run_on_kind_resolving(&tmp, &repo, &client, kind, &[resolve("BOTH.TXT")]);
    assert_eq!(errors(&events).len(), 1, "{:?}", errors(&events));
    assert!(lower.exists());

    let (_, events) = run_on_kind_resolving(&tmp, &repo, &client, kind, &[resolve("both (1).txt")]);
    assert!(errors(&events).is_empty(), "{:?}", errors(&events));
    assert!(conflicts(&events).is_empty());
    assert!(!lower.exists() && upper.exists());
    assert_eq!(
        std::fs::read(format!("{}/both (1).txt", tmp.as_str())).unwrap(),
        b"lower"
    );
    assert!(client.rename_calls.lock().unwrap().is_empty());
}

/// A remote that keeps case apart, with a folder that does too: a case-only rename is a new name and a deleted one, as before.
#[test]
fn a_case_only_rename_where_both_sides_keep_case_apart_is_a_new_name() {
    let tmp = TempDir::new("case_sensitive");
    let local = tmp.write_file("Rename.txt", b"r");
    touch_mtime(&local, 1_700_000_000);
    let repo = FakeRepo::new();
    repo.insert_item(
        SyncDirId(1),
        &format!("{}/rename.txt", tmp.as_str()),
        "rename.txt",
        1_700_000_000,
        1_700_000_000,
    );
    let client = FakeBackend::default();
    client.set_list(
        "",
        Ok(vec![remote_item("rename.txt", false, 1_700_000_000)]),
    );

    run_on_kind(
        &tmp,
        &repo,
        &client,
        crate::domain::remote::ProviderKind::Mega,
    );
    assert!(client.rename_calls.lock().unwrap().is_empty());
    assert_eq!(client.copy_to_remote_calls.lock().unwrap().len(), 1);
    assert_eq!(*client.delete_file_calls.lock().unwrap(), ["rename.txt"]);
}
