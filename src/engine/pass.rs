//! One sync pass over all folders of a remote.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use crate::{
    domain::{
        events::SyncEvent,
        ports::{BackendClient, Cancel, Repository},
        remote::RemoteId,
        sync::{ModeChange, Resolution, SyncDir, SyncDirId},
    },
    engine::folder::{self, Outcome},
    infrastructure::{errors::RATE_LIMIT_MARKERS, stderr_capture::CaptureHandle},
};

/// Aggregate outcome across every sync_dir of one remote's pass. The scheduler uses this to drive linear backoff on provider rate-limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassVerdict {
    /// Every sync_dir finished cleanly.
    Clean,
    /// At least one sync_dir detected rate-limiting (stderr tap fired). Scheduler bumps `consecutive_degraded` and skips more cycles.
    Degraded,
    /// Pass aborted for a non-rate-limit reason (cancel, list error). Backoff counter is left alone.
    Aborted,
}

/// How a pass ended: its verdict and the folders it synced to the end, which applied the user's latest changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassEnd {
    pub verdict: PassVerdict,
    pub synced: HashSet<SyncDirId>,
}

impl PassEnd {
    /// A pass that synced no folder.
    pub fn without_folders(verdict: PassVerdict) -> Self {
        Self {
            verdict,
            synced: HashSet::new(),
        }
    }
}

/// Everything a pass needs, taken from the engine when it starts.
pub(crate) struct Pass {
    pub remote_id: RemoteId,
    pub repo: Arc<dyn Repository>,
    pub backend: Arc<dyn BackendClient>,
    pub stderr: CaptureHandle,
    pub cancel: Cancel,
    /// The user's conflict choices for this pass.
    pub resolutions: HashMap<SyncDirId, Vec<Resolution>>,
    pub emit: Arc<dyn Fn(SyncEvent) + Send + Sync>,
}

impl Pass {
    /// Load the remote and its folders, then sync them one after the other off the async runtime.
    pub async fn run(self) -> PassEnd {
        let Pass {
            remote_id,
            repo,
            backend,
            stderr,
            cancel,
            resolutions,
            emit,
        } = self;
        let mut remote = match repo.find_remote(remote_id).await {
            Ok(Some(r)) => r,
            _ => return PassEnd::without_folders(PassVerdict::Aborted),
        };
        // The database doesn't store the provider; the folder sync needs it to know whether the remote ignores case.
        backend.fill_provider_kinds(std::slice::from_mut(&mut remote));
        let sync_dirs = repo.list_sync_dirs(remote_id).await.unwrap_or_default();
        let all_sync_dirs = repo.list_all_sync_dirs().await.unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            // The stderr probe: rclone's own backends log rate-limit warnings to stderr while they retry; Syncative's Proton backend logs none. A line matching the markers flips the pass to Degraded.
            let use_stderr_probe = remote
                .provider_kind
                .is_none_or(|k| k.uses_rclone_transport());
            let rate_limit_seen_since = move |since: Instant| -> bool {
                use_stderr_probe
                    && stderr.any_line_since(since, |line| {
                        RATE_LIMIT_MARKERS
                            .iter()
                            .any(|m| m.iter().all(|needle| line.contains(needle)))
                    })
            };
            let emit = move |event: SyncEvent| emit(event);
            let (mut any_degraded, mut any_error) = (false, false);
            let mut synced = HashSet::new();
            let mut dirs = sync_dirs.into_iter();
            while let Some(mut sd) = dirs.next() {
                if cancel.load(Ordering::Acquire) {
                    // A change waiting on a folder this pass doesn't reach is dropped, so the folder isn't held until some later pass.
                    for sd in std::iter::once(sd).chain(dirs.by_ref()) {
                        if let Some(change) = sd.pending {
                            drop_change(&*repo, &sd, change, &emit);
                        }
                    }
                    break;
                }
                let detailed = crate::infrastructure::stderr_capture::detailed();
                let run = |sd: &SyncDir| {
                    folder::run(
                        &remote,
                        sd,
                        &*repo,
                        &*backend,
                        &all_sync_dirs,
                        resolutions.get(&sd.id).map_or(&[], |v| v.as_slice()),
                        emit.clone(),
                        &cancel,
                        rate_limit_seen_since.clone(),
                        detailed,
                    )
                };
                // A folder without rows hasn't synced anything in its current mode, so it owes that mode nothing.
                if let Some(change) = sd.pending
                    && crate::util::await_future(repo.list_sync_items(sd.id))
                        .is_ok_and(|rows| rows.is_empty())
                {
                    sd = switch_mode(&*repo, sd, change, &emit);
                }
                let mut outcome = run(&sd);
                // A new mode applies only after a pass in the current one went through without failures, so what the current mode owes doesn't read as deletions to the new one; then the folder syncs again in the new mode. Otherwise the folder keeps its mode.
                if let Some(change) = sd.pending {
                    if outcome == Outcome::Synced && !cancel.load(Ordering::Acquire) {
                        sd = switch_mode(&*repo, sd, change, &emit);
                        outcome = run(&sd);
                    } else {
                        drop_change(&*repo, &sd, change, &emit);
                    }
                }
                match outcome {
                    Outcome::Synced | Outcome::Incomplete => {
                        synced.insert(sd.id);
                    }
                    Outcome::Degraded => any_degraded = true,
                    Outcome::Aborted => any_error = true,
                }
            }
            // rclone renews OAuth tokens while it works on the remote; the keyring needs the newest one for the next start.
            crate::infrastructure::rclone::client::store_watched_config();
            let verdict = if any_degraded {
                PassVerdict::Degraded
            } else if !synced.is_empty() {
                PassVerdict::Clean
            } else if any_error {
                PassVerdict::Aborted
            } else {
                // No sync_dirs to run (or everything cancelled before the first): no reason to accrue backoff.
                PassVerdict::Clean
            };
            PassEnd { verdict, synced }
        })
        .await
        .unwrap_or(PassEnd::without_folders(PassVerdict::Aborted))
    }
}

/// Make the pending `change` the folder's mode and switch (see [`SyncDir::pending`]) and say so in its log. If the database refuses, the folder keeps its mode, and the change is dropped as after a failed pass.
fn switch_mode(
    repo: &dyn Repository,
    sd: SyncDir,
    change: ModeChange,
    emit: &impl Fn(SyncEvent),
) -> SyncDir {
    let text = match crate::util::await_future(repo.apply_sync_dir_pending(sd.id, change)) {
        Ok(()) => tr::tr!("Mode changed to {}.", change.mode.label()),
        Err(err) => {
            let _ = crate::util::await_future(repo.set_sync_dir_pending(sd.id, None));
            emit_line(
                &sd,
                tr::tr!("⚠ Couldn't change the folder's mode: {}", err),
                emit,
            );
            return SyncDir {
                pending: None,
                ..sd
            };
        }
    };
    emit_line(&sd, text, emit);
    SyncDir {
        mode: change.mode,
        sync_deletions: change.sync_deletions,
        pending: None,
        ..sd
    }
}

/// The pass in the current mode didn't go through: the folder keeps its mode, and the user can apply the change again.
fn drop_change(repo: &dyn Repository, sd: &SyncDir, change: ModeChange, emit: &impl Fn(SyncEvent)) {
    let _ = crate::util::await_future(repo.set_sync_dir_pending(sd.id, None));
    emit_line(
        sd,
        tr::tr!(
            "⚠ Mode not changed to {}: the sync in the current mode didn't finish. Apply it again to retry.",
            change.mode.label()
        ),
        emit,
    );
}

fn emit_line(sd: &SyncDir, text: String, emit: &impl Fn(SyncEvent)) {
    emit(SyncEvent::SyncDirStatus {
        remote_id: sd.remote_id,
        sync_dir_id: sd.id,
        text,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::sync::SyncMode,
        infrastructure::stderr_capture,
        test_support::{
            FakeBackend, FakeRepo, TempDir, remote, remote_item, sync_dir, touch_mtime,
        },
    };

    /// A local backup of `tmp` with a synced `keep.txt` and a synced `gone.txt` that was deleted here, waiting to become `change`.
    fn local_backup_with_a_file_deleted_here(
        tmp: &TempDir,
        change: ModeChange,
    ) -> (Arc<FakeRepo>, Arc<FakeBackend>) {
        let repo = Arc::new(FakeRepo::new());
        *repo.remotes.lock().unwrap() = vec![remote(1, "One")];
        let mut sd = sync_dir(1, 1, tmp.as_str(), "");
        sd.mode = SyncMode::Download;
        sd.rows_mode = SyncMode::Download;
        sd.pending = Some(change);
        *repo.sync_dirs.lock().unwrap() = vec![sd];
        let ts = 1_700_000_000;
        touch_mtime(&tmp.write_file("keep.txt", b"keep"), ts);
        for name in ["keep.txt", "gone.txt"] {
            repo.insert_item(
                SyncDirId(1),
                &format!("{}/{name}", tmp.as_str()),
                name,
                ts,
                ts,
            );
        }
        let backend = Arc::new(FakeBackend::default());
        backend.set_list(
            "",
            Ok(vec![
                remote_item("keep.txt", false, ts),
                remote_item("gone.txt", false, ts),
            ]),
        );
        (repo, backend)
    }

    async fn run_pass(repo: &Arc<FakeRepo>, backend: &Arc<FakeBackend>) -> PassVerdict {
        Pass {
            remote_id: RemoteId(1),
            repo: repo.clone(),
            backend: backend.clone(),
            stderr: stderr_capture::handle(),
            cancel: Cancel::default(),
            resolutions: HashMap::new(),
            emit: Arc::new(|_| {}),
        }
        .run()
        .await
        .verdict
    }

    /// Local backup to cloud backup with deletions passed on: the pass in the old mode downloads the file deleted here again, so the new mode doesn't delete it from the remote.
    #[tokio::test]
    async fn a_mode_change_waits_for_a_pass_in_the_current_mode() {
        let tmp = TempDir::new("pass_mode_change");
        let change = ModeChange {
            mode: SyncMode::Upload,
            sync_deletions: true,
        };
        let (repo, backend) = local_backup_with_a_file_deleted_here(&tmp, change);

        assert_eq!(run_pass(&repo, &backend).await, PassVerdict::Clean);
        assert!(tmp.path.join("gone.txt").exists());
        assert!(backend.delete_file_calls.lock().unwrap().is_empty());
        let dir = repo.sync_dirs.lock().unwrap()[0].clone();
        assert_eq!(
            (dir.mode, dir.sync_deletions, dir.pending),
            (SyncMode::Upload, true, None)
        );
    }

    /// The same change, but the download of the file deleted here fails: the new mode would delete it from the remote, so the folder keeps its mode.
    #[tokio::test]
    async fn a_mode_change_waits_for_a_pass_without_failures() {
        let tmp = TempDir::new("pass_mode_change_failed");
        let change = ModeChange {
            mode: SyncMode::Upload,
            sync_deletions: true,
        };
        let (repo, backend) = local_backup_with_a_file_deleted_here(&tmp, change);
        backend.set_copy_to_local(Err("network is unreachable".to_owned()));

        run_pass(&repo, &backend).await;
        assert!(backend.delete_file_calls.lock().unwrap().is_empty());
        let dir = repo.sync_dirs.lock().unwrap()[0].clone();
        assert_eq!((dir.mode, dir.pending), (SyncMode::Download, None));
    }

    #[tokio::test]
    async fn a_failed_pass_drops_the_mode_change() {
        let tmp = TempDir::new("pass_mode_change_failed");
        let change = ModeChange {
            mode: SyncMode::Upload,
            sync_deletions: true,
        };
        let (repo, backend) = local_backup_with_a_file_deleted_here(&tmp, change);
        backend.set_list("", Err("connection refused".to_owned()));

        run_pass(&repo, &backend).await;
        assert!(backend.delete_file_calls.lock().unwrap().is_empty());
        let dir = repo.sync_dirs.lock().unwrap()[0].clone();
        assert_eq!(
            (dir.mode, dir.sync_deletions, dir.pending),
            (SyncMode::Download, false, None)
        );
    }
}
