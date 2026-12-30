//! One sync folder's part of a pass: compares the folder with the remote and the database and brings them in line. It reaches both only through the port traits [`BackendClient`] and [`Repository`], so its tests run it against fakes; a network drive's pass goes to [`super::network_drive`] instead.
//!
//! Three submodules cover the three phases of one pass:
//!
//! 1. [`snapshot`] takes the remote side from [`remote_view`] (the database plus the backend's changes, or a full listing when those can't tell), walks the local tree, and loads the DB rows. Bails out on list errors; [`run`] checks for rate-limit warnings around the build call.
//!
//! 2. [`planner`] turns the snapshot into a `Vec<Action>` in a pure function.
//!    Every destructive decision is reducible to a `(local, remote, db)`
//!    triple and lands in exactly one branch.
//!
//! 3. [`applier`] executes the actions. Upload failures re-check whether
//!    the source file raced away (user deleted between planning and the
//!    backend reading it) and silently skip in that case.

use std::time::Instant;

use crate::domain::{
    events::SyncEvent,
    ports::{BackendClient, Cancel, Repository, is_cancelled as cancel_check},
    remote::Remote,
    run_state::{RunState, SyncActivity},
    sync::{Resolution, SyncDir, SyncError, SyncMode},
};

mod applier;
mod case_names;
pub(crate) mod content_hash;
mod editor_temp;
pub mod local_names;
mod mega_crc;
pub mod nomedia;
pub(crate) mod place;
mod planner;
mod remote_view;
mod snapshot;

#[cfg(test)]
mod remote_view_tests;
#[cfg(test)]
mod tests;

/// Outcome of a single [`run`] call.
///
/// - `Synced`: the plan was applied in full.
/// - `Incomplete`: the plan was applied, but some of its actions failed; the next pass tries them again.
/// - `Aborted`: the pass refused to act (cancelled, or list error).
/// - `Degraded`: the pass detected provider rate-limiting (e.g. Proton
///   Drive's `status=429` retry warnings in stderr) and skipped the
///   apply step. Drives the scheduler's linear backoff so we stop
///   hammering a distressed API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Synced,
    Incomplete,
    Aborted,
    Degraded,
}

/// What a folder shows when part of it may not be read.
#[cfg(target_os = "android")]
const NOT_READABLE: &str = "Syncative may not read this. Allow All files access, or on GrapheneOS add the folder to Storage Scopes, then sync again.";
#[cfg(not(target_os = "android"))]
const NOT_READABLE: &str =
    "Syncative may not read this. Change its permissions or exclude it, then sync again.";

/// Entry point. Builds the snapshot, plans, applies. `cancel` is polled
/// at the start of each destructive action so the pass can bail out
/// promptly when the user disables the remote or shuts down the app —
/// in-flight client calls still run to completion (we can't interrupt
/// `copy_to_remote` cleanly), but nothing new fires.
#[allow(clippy::too_many_arguments)]
pub fn run<FE, FD>(
    remote: &Remote,
    sync_dir: &SyncDir,
    repo: &dyn Repository,
    client: &dyn BackendClient,
    all_sync_dirs: &[SyncDir],
    resolutions: &[Resolution],
    emit: FE,
    cancel: &Cancel,
    rate_limit_seen_since: FD,
    detailed: bool,
) -> Outcome
where
    FE: Fn(SyncEvent) + Clone,
    FD: Fn(Instant) -> bool + Clone,
{
    let is_cancelled = || cancel_check(cancel);
    let pass_start = Instant::now();
    let emit_pending = |text: String| {
        emit(SyncEvent::SyncDirPending {
            remote_id: remote.id,
            sync_dir_id: sync_dir.id,
            text,
        });
    };
    let emit_error = |error: SyncError| {
        emit(SyncEvent::SyncDirError {
            remote_id: remote.id,
            sync_dir_id: sync_dir.id,
            error,
        });
    };
    let emit_status = |text: String| {
        emit(SyncEvent::SyncDirStatus {
            remote_id: remote.id,
            sync_dir_id: sync_dir.id,
            text,
        });
    };
    let emit_state = |state: RunState| {
        emit(SyncEvent::SyncDirStateChanged {
            remote_id: remote.id,
            sync_dir_id: sync_dir.id,
            state,
        });
    };

    if sync_dir.mode == SyncMode::NetworkDrive {
        // As a synced folder's pass, this one starts by checking for changes, which clears an error a previous pass left: Error stays over a later Synced.
        emit_state(RunState::Syncing(SyncActivity::Listing));
        let drive = super::network_drive::ensure_mounted(
            &remote.name,
            &sync_dir.remote_path,
            &sync_dir.local_path,
            sync_dir.id.0,
        )
        .and_then(|mounted| {
            if mounted {
                emit_status(tr::tr!(
                    "Network drive at {}",
                    crate::util::fmt_home(&sync_dir.local_path)
                ));
            }
            // Like a synced folder's pass, each pass asks for the remote's changes; the mount then lists the changed folders anew.
            super::network_drive::poll(&remote.name, &sync_dir.remote_path, sync_dir.id.0, mounted)
        });
        return match drive {
            Ok(_) => {
                emit_state(RunState::Synced);
                Outcome::Synced
            }
            Err(err) if client.is_offline(&err) => {
                eprintln!(
                    "sync: offline, network drive {}: {err}",
                    sync_dir.local_path
                );
                emit_status(tr::tr!(
                    "Offline — couldn't reach {}; trying again later.",
                    remote.name
                ));
                emit_state(RunState::Offline);
                Outcome::Aborted
            }
            Err(err) => {
                eprintln!("sync: network drive {}: {err}", sync_dir.local_path);
                emit_error(SyncError::General(sync_dir.remote_path.clone(), err));
                emit_state(RunState::Error);
                Outcome::Aborted
            }
        };
    }

    emit_state(RunState::Syncing(SyncActivity::Listing));
    let snapshot_result =
        snapshot::Snapshot::build(remote, sync_dir, repo, client, all_sync_dirs, cancel);

    // Classify rate-limit *before* we commit to a success/failure path:
    // list failures caused by quota exhaustion still need to route
    // through the Degraded / backoff branch, not be treated as plain
    // network errors that retry at the normal cadence.
    let rate_limited_during_list = rate_limit_seen_since(pass_start);
    if rate_limited_during_list {
        eprintln!(
            "sync: DEGRADED for '{}' — rate-limit warnings observed during listing; skipping this pass for backoff.",
            remote.name,
        );
        emit_error(SyncError::General(
            sync_dir.remote_path.clone(),
            tr::tr!("Rate-limit warnings detected during listing; skipping this pass for backoff."),
        ));
        emit_status(tr::tr!("Sync skipped — provider rate-limited."));
        emit_state(RunState::Warning);
        return Outcome::Degraded;
    }

    let snapshot = match snapshot_result {
        Ok(s) => s,
        // Stopped by a pause, a removal or the end of the app: nothing failed, and the next pass lists again.
        Err(err) if is_cancelled() => {
            eprintln!("sync: listing stopped for {}: {err}", remote.name);
            emit_status(tr::tr!("Sync cancelled."));
            return Outcome::Aborted;
        }
        Err(err) if client.is_offline(&err) => {
            eprintln!("sync: offline, list failed for {}: {err}", remote.name);
            emit_status(tr::tr!(
                "Offline — couldn't reach {}; trying again later.",
                remote.name
            ));
            emit_state(RunState::Offline);
            return Outcome::Aborted;
        }
        Err(err) => {
            eprintln!("sync: list failed for {}: {err}", remote.name);
            // The error line + Error icon already tell the user what
            // happened; a separate "will retry" status was redundant
            // and made the green/red mismatch jarring when the next
            // tick succeeded but the line stuck around in the log.
            emit_error(SyncError::General(sync_dir.remote_path.clone(), err));
            emit_state(RunState::Error);
            return Outcome::Aborted;
        }
    };

    // A directory Syncative may not read hides everything below it, which would look deleted or never synced. Do nothing for this folder until a later pass can read it all.
    if let Some(dir) = &snapshot.walk_denied {
        eprintln!(
            "sync: STOP for '{}' — not allowed to read '{dir}'; nothing is synced until a pass can read the whole folder.",
            sync_dir.local_path
        );
        emit_error(SyncError::General(
            crate::util::fmt_home(dir),
            NOT_READABLE.to_owned(),
        ));
        emit_state(RunState::Error);
        return Outcome::Aborted;
    }

    // Hidden folders get their `.nomedia` before new files arrive in them, and again below for folders this pass created.
    let ensure_nomedia = || {
        if nomedia::APPLIES {
            let hidden = crate::util::await_future(repo.list_hidden_folders(sync_dir.id))
                .unwrap_or_default();
            for file in nomedia::ensure(&sync_dir.local_path, &hidden) {
                emit_status(tr::tr!(
                    "Hidden from the gallery: {}",
                    crate::util::fmt_home(&file.parent().unwrap_or(&file).display().to_string())
                ));
            }
        }
    };
    ensure_nomedia();

    if is_cancelled() {
        emit_status(tr::tr!("Sync cancelled."));
        return Outcome::Aborted;
    }
    let actions = planner::plan(&snapshot, sync_dir);
    // After a switch of mode the rows follow the new one; back to two-way only once no row a one-way mode kept for a file missing here is left.
    if sync_dir.rows_mode != sync_dir.mode
        && (sync_dir.mode != SyncMode::TwoWay || planner::rows_settled(&snapshot))
        && let Err(err) =
            crate::util::await_future(repo.set_sync_dir_rows_mode(sync_dir.id, sync_dir.mode))
    {
        eprintln!(
            "sync: could not record the mode of '{}': {err}",
            sync_dir.remote_path
        );
    }
    planner::log_plan_summary(remote, sync_dir, &snapshot, &actions, detailed);
    // Replace the "Listing remote…" pending with a phase-level
    // description of what apply() is about to do. Without this, a
    // multi-hundred-action pass (e.g. first-ever sync of a large
    // remote) leaves the user staring at "Listing…" for as long as
    // the per-action status churn takes to dominate the UI.
    // DB-only actions run silently; the user only hears about real changes.
    let total = actions.iter().filter(|a| !a.is_bookkeeping()).count();
    if total > 0 {
        emit_pending(plan_text(&actions));
    }
    let applied = applier::apply(
        actions,
        &snapshot,
        remote,
        sync_dir,
        repo,
        client,
        resolutions,
        &emit,
        cancel,
    );
    // The complete list replaces the previous one, so conflicts the user resolved by hand disappear. A cancelled pass only saw part of them.
    if !applied.cancelled {
        emit(SyncEvent::SyncDirConflicts {
            remote_id: remote.id,
            sync_dir_id: sync_dir.id,
            conflicts: applied.conflicts.clone(),
            resolutions: resolutions.to_vec(),
            undecided_nested: snapshot.undecided_nested,
        });
    }
    ensure_nomedia();
    let failed = applied.failures;
    // Conflicts waiting for the user are neither synced nor failed.
    let total = total - applied.conflicts.len();

    if is_cancelled() {
        emit_status(tr::tr!("Sync cancelled."));
        return Outcome::Aborted;
    }
    // Post-apply check: even if the pass reached the end cleanly, a
    // rate-limit warning at any point during upload/download means the
    // backend was stressed. Flag Degraded so the scheduler backs off
    // before the next tick — we don't undo the work we already did.
    if rate_limit_seen_since(pass_start) {
        eprintln!(
            "sync: pass for '{}' completed but rate-limit warnings surfaced during apply; flagging Degraded for backoff.",
            remote.name,
        );
        emit_status(tr::tr!(
            "Files are synced — provider rate-limited, backing off next tick."
        ));
        emit_state(RunState::Warning);
        return Outcome::Degraded;
    }
    // Close the pass in the log, but only when something happened —
    // an idle pass every few seconds would bury the useful lines.
    if total > 0 {
        emit_status(done_text(total, failed, applied.skipped));
    }
    emit_state(RunState::Synced);
    if failed == 0 {
        Outcome::Synced
    } else {
        Outcome::Incomplete
    }
}

/// The line that closes a pass, or a network drive's transfers: how many of `total` changes went through, failed, or were `skipped` because their file changed or went away during the pass.
pub(crate) fn done_text(total: usize, failed: usize, skipped: usize) -> String {
    let synced = total.saturating_sub(failed + skipped);
    match (total, failed, skipped) {
        (1, 0, 0) => tr::tr!("Done — 1 change synced."),
        (_, 0, 0) => tr::tr!("Done — {} changes synced.", total),
        (_, _, 0) => tr::tr!(
            "Done — {} of {} changes synced, {} failed.",
            synced,
            total,
            failed
        ),
        (_, 0, _) => tr::tr!(
            "Done — {} of {} changes synced, {} left for the next pass.",
            synced,
            total,
            skipped
        ),
        _ => tr::tr!(
            "Done — {} of {} changes synced, {} failed, {} left for the next pass.",
            synced,
            total,
            failed,
            skipped
        ),
    }
}

/// What a pass is about to do, e.g. "To do: 2 to upload, 714 to compare." Bookkeeping actions are left out.
fn plan_text(actions: &[planner::Action]) -> String {
    use planner::Action;
    let count = |f: fn(&Action) -> bool| actions.iter().filter(|a| f(a)).count();
    let parts = [
        (
            count(|a| matches!(a, Action::Upload { .. })),
            tr::tr!("to upload"),
        ),
        (
            count(|a| matches!(a, Action::Download { .. })),
            tr::tr!("to download"),
        ),
        (
            count(|a| matches!(a, Action::DeleteLocal { .. } | Action::DeleteRemote { .. })),
            tr::tr!("to delete"),
        ),
        (
            count(|a| matches!(a, Action::Rename { .. })),
            tr::tr!("to rename"),
        ),
        (
            count(|a| matches!(a, Action::Conflict { .. } | Action::CaseClash { .. })),
            tr::tr!("to compare on both sides"),
        ),
    ];
    let parts: Vec<String> = parts
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    tr::tr!("To do: {}.", parts.join(", "))
}
