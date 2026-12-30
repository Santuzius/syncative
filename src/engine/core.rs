//! The engine's state and how each input changes it. Starting a pass is the only side effect; everything else is plain state, so the tests drive this directly.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime},
};

use tokio::sync::mpsc;

use crate::{
    domain::{
        events::SyncEvent,
        ports::{BackendClient, Cancel, Repository, cancel_never},
        remote::{Remote, RemoteId, RemoteUsage},
        run_state::{AppState, DriveTransfers, RunState, SyncActivity},
        sync::{Conflict, ConflictTopic, Resolution, SyncDir, SyncDirId, SyncError, SyncMode},
    },
    infrastructure::errors::is_auth_failure,
    infrastructure::{
        stderr_capture::CaptureHandle,
        tray::{self, TrayStatus},
    },
    services::share,
    util::fmt_home,
};

use super::{
    CASE_LINE_PREFIX, CONFLICT_LINE_PREFIXES, Cadence, Command, Input, LINK_LINE_PREFIX, LogLine,
    Logs, MAX_LOG_LINES, NESTED_LINE_PREFIX, PassEnd, PassVerdict, Snapshot, UploadStatus,
    network_drive,
    pass::{Pass, Shared},
};

/// Tries per shared file before it is given up, not counting those that failed for want of a connection or a sign-in.
pub(crate) const UPLOAD_TRIES: u32 = 3;
/// Wait before a failed upload is tried again, times the tries so far.
const UPLOAD_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// How often the network drives are asked whether they move files while one does.
const DRIVE_CHECK: std::time::Duration = std::time::Duration::from_secs(1);
/// How many checks in a row must find the network drives idle before they are no longer asked: a transfer shows in rclone's lists a moment after the drive reported it starting.
const DRIVE_IDLE_CHECKS: u8 = 3;
/// Wait before a file that changed during its upload goes up again, so a save in progress can finish.
const UPLOAD_SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

/// Why a shared file didn't go up.
#[derive(Debug)]
pub(crate) struct UploadFailure {
    /// The name it was uploaded under in the cloud folder, once chosen; a retry uses it again, so it replaces what the failed try may have left instead of adding "name (1)".
    name: Option<String>,
    /// The file changed while it was read, so the cloud may hold an old or a mixed state; it goes up again without counting as a failed try.
    changed: bool,
    error: String,
}

/// Shared files on their way to a remote (see [`Command::Upload`]).
struct UploadJob {
    upload: share::Upload,
    /// A file of it is being uploaded.
    active: bool,
    /// Failed tries of its first file.
    tries: u32,
    /// The name its first file got in the cloud folder at an earlier try (see [`UploadFailure::name`]).
    name: Option<String>,
    error: Option<String>,
    /// Not tried again before.
    retry_at: Option<Instant>,
    /// Handed to the running pass, which puts its files into their synced folder; nothing else touches them until it ends.
    in_pass: bool,
    /// Goes up on its own although a synced folder holds its target, as that folder couldn't take it.
    direct: bool,
    /// Set when its remote is deleted.
    cancel: Cancel,
}

impl UploadJob {
    /// `file` is saved or given up: off the list, here and on disk, and the next file starts with a clean slate.
    fn file_done(&mut self, file: &Path) {
        self.upload.files.retain(|f| f != file);
        share::file_done(&self.upload, file);
        (self.tries, self.name, self.error, self.retry_at) = (0, None, None, None);
    }
}

pub(crate) struct Core {
    repo: Arc<dyn Repository>,
    backend: Arc<dyn BackendClient>,
    stderr: CaptureHandle,
    /// Where passes send their events and their end.
    tx: mpsc::UnboundedSender<Input>,
    remotes: Vec<Remote>,
    sync_dirs: Vec<SyncDir>,
    /// Hierarchical run-state machine: per-dir states, auth-failure bookkeeping, and backoff counters.
    state: AppState,
    syncing: HashSet<RemoteId>,
    /// When each remote's last pass ended. Drives the interval scheduler.
    last_sync_at: HashMap<RemoteId, Instant>,
    /// The same on the clock, for the grid of [`Command::AdaptiveIntervals`]; stale entries stay until the next pass, as only `last_sync_at` says whether one is due.
    last_sync_wall: HashMap<RemoteId, SystemTime>,
    /// See [`Command::AdaptiveIntervals`]; set by the engine right after it starts.
    adaptive_intervals: bool,
    /// Remotes with a pass requested while one was running; it starts as soon as that one ends.
    refresh_requested_after: HashSet<RemoteId>,
    /// Per-remote cancel flags. Flipping `true` tells the running pass to bail out between actions — set when the user disables or deletes the remote, or the session turns out dead.
    cancel_flags: HashMap<RemoteId, Arc<AtomicBool>>,
    /// The user's conflict choices, handed to the remote's next pass. They stay until a pass reports back on them, so a cancelled pass doesn't lose them.
    resolutions: HashMap<RemoteId, HashMap<SyncDirId, Vec<Resolution>>>,
    conflicts: HashMap<SyncDirId, Vec<Conflict>>,
    /// How many sync folders inside each folder wait for the user's choice, as the last pass reported.
    undecided_nested: HashMap<SyncDirId, usize>,
    /// Folders applying new choices (see [`Command::Apply`]), with their remote and whether a pass of it started since.
    applying: HashMap<SyncDirId, (RemoteId, bool)>,
    pass_lines: HashMap<SyncDirId, String>,
    problems: HashMap<SyncDirId, String>,
    logs: Logs,
    log_versions: HashMap<SyncDirId, u64>,
    conflicts_version: u64,
    passes_finished: u64,
    /// See [`Snapshot::remotes_version`].
    remotes_version: u64,
    /// The summary and whether every remote is paused, as last shown.
    last_status: Option<(TrayStatus, bool)>,
    /// See [`Command::Cadence`].
    cadence: Cadence,
    /// See [`Command::Online`].
    offline: bool,
    /// Remotes whose running pass was stopped because the provider couldn't be reached; their folders show Offline when it ends.
    unreachable: HashSet<RemoteId>,
    /// Space at each provider that reports one, as last fetched at a pass end or when a page opened the remote.
    usage: HashMap<RemoteId, RemoteUsage>,
    /// Remotes whose last `about` failed, so a failure repeated at every pass is logged only once.
    usage_failed: HashSet<RemoteId>,
    /// Shared files to upload, oldest first; one file per remote at a time.
    uploads: Vec<UploadJob>,
    /// When the network drives are asked next.
    next_drive_check: Instant,
    /// While the network drives are asked every [`DRIVE_CHECK`]: how many checks in a row found them idle. `None` while they wait for a drive to start moving a file ([`Input::DriveActivity`]).
    drive_idle_checks: Option<u8>,
    /// What each network drive moved since it was last idle, for its log (see [`Core::log_drive`]).
    drive_logs: HashMap<SyncDirId, DriveLog>,
    /// Remotes whose last pass went through, so on Android their network drives are attached (see [`Core::interval`]).
    drives_ready: HashSet<RemoteId>,
    /// Whether network drives ask the remote for changes when they are listed instead of at each pass, as on Android; a function so tests choose.
    pub(super) drives_on_demand: fn() -> bool,
    /// Whether the detailed log is on, which keeps every action's line in the log; a function so tests choose without the global switch.
    pub(super) detailed_log: fn() -> bool,
    /// Notifies the user that the remote of this name waits for a new sign-in; tests set their own.
    pub(super) notify_sign_in: Box<dyn Fn(&str) + Send>,
}

/// A network drive's transfers since it was last idle, for its log (see [`Core::log_drive`]).
#[derive(Default)]
struct DriveLog {
    /// Every file that moved since the drive was last idle.
    seen: HashSet<network_drive::DriveFile>,
    /// The files on their way as last seen.
    files: HashSet<network_drive::DriveFile>,
    /// Whether a file's last try failed, as far as rclone's finished transfers tell.
    failed: HashMap<network_drive::DriveFile, bool>,
    /// When the newest transfer ended that was logged; `None` before the drive was first asked, whose earlier transfers aren't logged.
    seen_until: Option<i64>,
}

impl Core {
    pub fn new(
        repo: Arc<dyn Repository>,
        backend: Arc<dyn BackendClient>,
        stderr: CaptureHandle,
        logs: Logs,
        tx: mpsc::UnboundedSender<Input>,
    ) -> Self {
        Self {
            repo,
            backend,
            stderr,
            tx,
            remotes: Vec::new(),
            sync_dirs: Vec::new(),
            state: AppState::new(),
            syncing: HashSet::new(),
            last_sync_at: HashMap::new(),
            last_sync_wall: HashMap::new(),
            adaptive_intervals: false,
            refresh_requested_after: HashSet::new(),
            cancel_flags: HashMap::new(),
            resolutions: HashMap::new(),
            conflicts: HashMap::new(),
            undecided_nested: HashMap::new(),
            applying: HashMap::new(),
            pass_lines: HashMap::new(),
            problems: HashMap::new(),
            logs,
            log_versions: HashMap::new(),
            conflicts_version: 0,
            passes_finished: 0,
            remotes_version: 0,
            last_status: None,
            cadence: Cadence::Full,
            offline: false,
            unreachable: HashSet::new(),
            usage: HashMap::new(),
            usage_failed: HashSet::new(),
            uploads: Vec::new(),
            next_drive_check: Instant::now(),
            // A first check notes what the drives moved before, which isn't logged.
            drive_idle_checks: Some(0),
            drive_logs: HashMap::new(),
            drives_ready: HashSet::new(),
            drives_on_demand: || cfg!(target_os = "android"),
            detailed_log: crate::infrastructure::stderr_capture::detailed,
            notify_sign_in: Box::new(crate::infrastructure::notifications::sign_in_needed),
        }
    }

    pub async fn handle(&mut self, input: Input) {
        match input {
            Input::Command(command) => self.handle_command(command).await,
            Input::Event(event) => self.handle_event(event),
            Input::PassFinished(id, end) => self.finish_pass(id, end),
            Input::Usage(id, usage) => self.record_usage(id, usage),
            Input::Uploaded { dir, file, result } => self.uploaded(&dir, file, result),
            Input::Shared(shared) => self.shared(shared),
            Input::DriveActivity => {
                self.drive_idle_checks = Some(0);
                self.next_drive_check = Instant::now();
            }
        }
    }

    /// Keep the last numbers a provider actually reported; an unsupported or failed `about` simply changes nothing.
    fn record_usage(&mut self, id: RemoteId, usage: Result<Option<RemoteUsage>, String>) {
        let Some(name) = self
            .remotes
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
        else {
            return;
        };
        match usage {
            Ok(usage) => {
                self.usage_failed.remove(&id);
                if let Some(usage) = usage {
                    self.usage.insert(id, usage);
                }
            }
            Err(err) => {
                // A remote without folders makes no other calls, so this is where a wrong password shows. Flagging it keeps the scheduler off the remote; otherwise every pass would try again, and servers such as Nextcloud throttle all logins from this address after a few failures.
                if is_auth_failure(&err) {
                    self.sign_in_needed(id);
                }
                if self.usage_failed.insert(id) {
                    eprintln!("syncative: couldn't get the used space of '{name}': {err}");
                }
            }
        }
    }

    /// A call failed because `id`'s sign-in no longer works: hold the remote until the user signs in again, and say so once.
    fn sign_in_needed(&mut self, id: RemoteId) {
        if self.state.needs_reauth(id) {
            return;
        }
        self.state.auth_failure(id);
        if let Some(remote) = self.remotes.iter().find(|r| r.id == id) {
            (self.notify_sign_in)(&remote.name);
        }
    }

    /// Ask the provider for its space in the background — the call blocks in FFI, so it must not run on the engine loop — and report back through the input channel.
    fn fetch_usage(&self, id: RemoteId) {
        let Some(name) = self
            .remotes
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
        else {
            return;
        };
        let backend = self.backend.clone();
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let usage = backend.usage(&name, &cancel_never());
            let _ = tx.send(Input::Usage(id, usage));
        });
    }

    async fn handle_command(&mut self, command: Command) {
        match command {
            Command::Reload => self.reload().await,
            Command::RemotesChanged => {
                self.remotes_version += 1;
                self.reload().await;
            }
            Command::SyncNow(id) => self.sync_now(id),
            Command::SyncAll => {
                if self.offline {
                    return;
                }
                let ids: Vec<RemoteId> = self
                    .remotes
                    .iter()
                    .map(|r| r.id)
                    .filter(|id| self.is_schedulable(*id))
                    .collect();
                for id in ids {
                    self.start_sync(id);
                }
            }
            Command::SyncSoon(id) => {
                // A running pass has its folders fixed; a folder added meanwhile gets the next one, right after it.
                if self.syncing.contains(&id) {
                    self.refresh_requested_after.insert(id);
                } else {
                    self.last_sync_at.remove(&id);
                }
            }
            Command::Usage(id) => {
                if !self.usage.contains_key(&id) {
                    self.fetch_usage(id);
                }
            }
            Command::SignedIn(id) => {
                self.state.reauth_complete(id);
                self.state.set_remote_enabled(id, true);
                // Sync right away instead of waiting out the interval.
                self.last_sync_at.remove(&id);
                self.reload().await;
            }
            Command::Resolve {
                remote_id,
                sync_dir_id,
                resolutions,
            } => self.resolve(remote_id, sync_dir_id, resolutions),
            Command::Apply {
                remote_id,
                sync_dir_id,
            } => self.apply_choices(remote_id, sync_dir_id),
            Command::Log(sync_dir_id, line) => self.push_log_line(sync_dir_id, line),
            Command::Online(online) => {
                let was_offline = std::mem::replace(&mut self.offline, !online);
                if !online {
                    // A running pass stops after its current action instead of letting every further one time out; downloads in progress go to a part file, so nothing half-written is left.
                    for id in &self.syncing {
                        if let Some(flag) = self.cancel_flags.get(id) {
                            flag.store(true, Ordering::Release);
                        }
                    }
                    self.state.went_offline();
                } else if was_offline {
                    self.state.back_online(None);
                    // Back online: sync everything now instead of at the next interval.
                    for id in self.remotes.iter().map(|r| r.id).collect::<Vec<_>>() {
                        self.last_sync_at.remove(&id);
                    }
                }
            }
            Command::Upload(dir) => self.queue_upload(&dir),
            Command::AdaptiveIntervals(on) => self.adaptive_intervals = on,
            Command::Cadence(cadence) => {
                let woke = cadence.looser_than(self.cadence);
                self.cadence = cadence;
                // The summary may say why syncing is held; send it again.
                self.last_status = None;
                // Up to date by the time someone looks.
                if woke {
                    for id in self.remotes.iter().map(|r| r.id).collect::<Vec<_>>() {
                        self.last_sync_at.remove(&id);
                    }
                }
            }
        }
    }

    /// Record that a remote's pass ended or its turn was used up at `at`.
    fn mark_pass(&mut self, id: RemoteId, at: Instant) {
        self.last_sync_at.insert(id, at);
        let now = Instant::now();
        let wall = SystemTime::now();
        let at_wall = if at >= now {
            wall + (at - now)
        } else {
            wall - (now - at)
        };
        self.last_sync_wall.insert(id, at_wall);
    }

    /// When a remote with this interval is due next; `None` when it has no pass yet and is due now.
    fn due_at(&self, id: RemoteId, interval: std::time::Duration) -> Option<Instant> {
        let last = *self.last_sync_at.get(&id)?;
        let wait = match self.last_sync_wall.get(&id) {
            Some(wall) if self.adaptive_intervals => super::until_grid(*wall, interval),
            _ => interval,
        };
        Some(last + wait)
    }

    /// A remote's interval under the current cadence; `None` while held, and on Android for a remote with only network drives once a pass went through (see [`network_drive::drives_only`]).
    pub(super) fn interval(&self, remote: &Remote) -> Option<std::time::Duration> {
        if (self.drives_on_demand)()
            && self.drives_ready.contains(&remote.id)
            && network_drive::drives_only(
                self.sync_dirs.iter().filter(|d| d.remote_id == remote.id),
            )
        {
            return None;
        }
        self.cadence.interval(remote.policy.interval.duration())
    }

    /// Read remotes and folders from the database and align the state with them.
    pub async fn reload(&mut self) {
        let Ok(mut remotes) = self.repo.list_remotes().await else {
            return;
        };
        let Ok(sync_dirs) = self.repo.list_all_sync_dirs().await else {
            return;
        };
        // The provider decides whether a pass watches stderr for rate-limit warnings; a failed lookup only loses that.
        self.backend.fill_provider_kinds(&mut remotes);
        network_drive::retain(&sync_dirs);
        network_drive::publish(&remotes, &sync_dirs);
        self.apply(remotes, sync_dirs);
    }

    fn apply(&mut self, remotes: Vec<Remote>, sync_dirs: Vec<SyncDir>) {
        for gone in self
            .remotes
            .iter()
            .filter(|old| !remotes.iter().any(|r| r.id == old.id))
        {
            if let Some(flag) = self.cancel_flags.remove(&gone.id) {
                flag.store(true, Ordering::Release);
            }
            self.state.remove_remote(gone.id);
            self.last_sync_at.remove(&gone.id);
            self.drives_ready.remove(&gone.id);
            self.refresh_requested_after.remove(&gone.id);
            self.resolutions.remove(&gone.id);
            self.usage.remove(&gone.id);
            // Nowhere to upload them any more.
            for job in self
                .uploads
                .iter()
                .filter(|j| j.upload.remote_id == gone.id)
            {
                job.cancel.store(true, Ordering::Release);
                share::discard(&job.upload.dir);
            }
            self.uploads.retain(|j| j.upload.remote_id != gone.id);
        }
        for r in &remotes {
            let was_enabled = self
                .remotes
                .iter()
                .find(|old| old.id == r.id)
                .map(|old| old.policy.enabled);
            // Disabled while syncing: the running pass bails out between actions. Re-enabling waits for the scheduler.
            if was_enabled == Some(true) && !r.policy.enabled {
                if let Some(flag) = self.cancel_flags.get(&r.id) {
                    flag.store(true, Ordering::Release);
                }
                self.refresh_requested_after.remove(&r.id);
            }
            self.state.ensure_remote(r.id, r.policy.enabled);
            // A session that already failed to resume at startup needs reauth even if the remote is (auto-)paused and so never gets a pass that would discover it.
            if self.backend.needs_reauth(&r.name) {
                self.state.auth_failure(r.id);
            }
            let ids: Vec<SyncDirId> = sync_dirs
                .iter()
                .filter(|d| d.remote_id == r.id)
                .map(|d| d.id)
                .collect();
            self.state.set_dirs(r.id, &ids);
        }
        // Forget everything about deleted folders, so a stale Error can't keep colouring the remote's roll-up.
        let gone: Vec<SyncDirId> = self
            .sync_dirs
            .iter()
            .map(|d| d.id)
            .filter(|id| !sync_dirs.iter().any(|d| d.id == *id))
            .collect();
        // A running pass would go on syncing a removed folder to its end; stop it and sync the remote's other folders right after.
        let interrupted: HashSet<RemoteId> = self
            .sync_dirs
            .iter()
            .filter(|d| gone.contains(&d.id) && self.syncing.contains(&d.remote_id))
            .map(|d| d.remote_id)
            .collect();
        for id in interrupted {
            if let Some(flag) = self.cancel_flags.get(&id) {
                flag.store(true, Ordering::Release);
            }
            if remotes.iter().any(|r| r.id == id && r.policy.enabled) {
                self.refresh_requested_after.insert(id);
            }
        }
        if !gone.is_empty() {
            let mut logs = self.logs.lock().unwrap();
            for id in &gone {
                logs.remove(id);
                self.log_versions.remove(id);
                self.pass_lines.remove(id);
                self.problems.remove(id);
                self.undecided_nested.remove(id);
                self.applying.remove(id);
                if self.conflicts.remove(id).is_some() {
                    self.conflicts_version += 1;
                }
                for dirs in self.resolutions.values_mut() {
                    dirs.remove(id);
                }
            }
        }
        // A new drive's first check notes what it moved before, which isn't logged.
        let new_drive = sync_dirs
            .iter()
            .any(|d| d.mode == SyncMode::NetworkDrive && !self.drive_logs.contains_key(&d.id));
        if new_drive && self.drive_idle_checks.is_none() {
            self.drive_idle_checks = Some(0);
        }
        self.remotes = remotes;
        self.sync_dirs = sync_dirs;
    }

    /// Enabled by the user and not blocked on reauthentication.
    fn is_schedulable(&self, id: RemoteId) -> bool {
        self.remotes.iter().any(|r| r.id == id && r.policy.enabled) && !self.state.needs_reauth(id)
    }

    /// Start a pass now, or queue one behind the running pass.
    fn sync_now(&mut self, id: RemoteId) {
        // Without any network a pass can only wait for timeouts, which take minutes with Google Drive. Coming back online syncs everything anyway.
        if self.offline {
            let dirs: Vec<SyncDirId> = self
                .sync_dirs
                .iter()
                .filter(|d| d.remote_id == id)
                .map(|d| d.id)
                .collect();
            for sd in dirs {
                self.push_log_line(
                    sd,
                    "Offline — syncs as soon as the connection is back.".to_owned(),
                );
            }
            return;
        }
        if !self.syncing.contains(&id) {
            self.start_sync(id);
            return;
        }
        // Leave a note on each folder so the click doesn't look lost.
        self.refresh_requested_after.insert(id);
        let queued: Vec<SyncDirId> = self
            .sync_dirs
            .iter()
            .filter(|d| d.remote_id == id)
            .map(|d| d.id)
            .collect();
        for sd in queued {
            self.push_log_line(
                sd,
                "Refresh queued — starts after the current pass finishes.".to_owned(),
            );
        }
    }

    /// Ask the network drives whether they move files, every [`DRIVE_CHECK`] from when one started moving a file until they are idle again, and show it on their folders.
    fn check_drives(&mut self, now: Instant) {
        let Some(idle_checks) = self.drive_idle_checks else {
            return;
        };
        if now < self.next_drive_check {
            return;
        }
        self.next_drive_check = now + DRIVE_CHECK;
        let drives: Vec<(&SyncDir, &Remote, String)> = self
            .sync_dirs
            .iter()
            .filter(|d| d.mode == SyncMode::NetworkDrive)
            .filter_map(|d| {
                let remote = self.remotes.iter().find(|r| r.id == d.remote_id)?;
                Some((
                    d,
                    remote,
                    network_drive::mount_fs(&remote.name, &d.remote_path, d.id.0),
                ))
            })
            .collect();
        let found = if drives.is_empty() {
            HashMap::new()
        } else {
            let names: Vec<String> = drives.iter().map(|(_, _, fs)| fs.clone()).collect();
            network_drive::transfers(&names)
        };
        let reports: Vec<(SyncDir, RemoteId, network_drive::DriveReport)> = drives
            .iter()
            .map(|(d, r, fs)| {
                (
                    (*d).clone(),
                    r.id,
                    found.get(fs).cloned().unwrap_or_default(),
                )
            })
            .collect();
        let transfers: HashMap<SyncDirId, (RemoteId, DriveTransfers)> = reports
            .iter()
            .filter(|(_, _, report)| !report.files.is_empty())
            .map(|(d, r, report)| (d.id, (*r, report.transfers())))
            .collect();
        self.state.set_transfers(&transfers);
        self.drive_logs
            .retain(|id, _| reports.iter().any(|(d, _, _)| d.id == *id));
        let idle = reports.iter().all(|(_, _, report)| report.files.is_empty());
        self.drive_idle_checks = match idle {
            false => Some(0),
            true if idle_checks + 1 >= DRIVE_IDLE_CHECKS => None,
            true => Some(idle_checks + 1),
        };
        for (sync_dir, remote_id, report) in reports {
            self.log_drive(&sync_dir, remote_id, &report);
        }
    }

    /// Log what network drive `sync_dir` moves as a synced folder's pass logs its progress: with the detailed log a line per file that sets off, with how many files of its direction are done ("[3/10] Downloading '~/Drive/a.txt'…"); a problem line with the error when a transfer failed, and when the drive is idle again, how many went through.
    pub(super) fn log_drive(
        &mut self,
        sync_dir: &SyncDir,
        remote_id: RemoteId,
        report: &network_drive::DriveReport,
    ) {
        let log = self.drive_logs.entry(sync_dir.id).or_default();
        let mut lines = Vec::new();
        let mut problem = false;
        if let Some(seen_until) = log.seen_until {
            for end in report.finished.iter().filter(|f| f.at > seen_until) {
                let error = !end.error.is_empty();
                if error {
                    problem = true;
                    lines.push(format!(
                        "⚠ {}: {}",
                        network_drive::file_display(sync_dir, &end.file.name),
                        end.error
                    ));
                }
                // A transfer too short to be seen on its way still counts.
                log.seen.insert(end.file.clone());
                log.failed.insert(end.file.clone(), error);
            }
        }
        let newest = report.finished.iter().map(|f| f.at).max();
        log.seen_until = log.seen_until.max(newest).or(Some(i64::MIN));
        log.files = report.files.iter().cloned().collect();
        let mut started: Vec<_> = report
            .files
            .iter()
            .filter(|f| !log.seen.contains(*f))
            .cloned()
            .collect();
        started.sort_by(|a, b| a.name.cmp(&b.name));
        // Done: seen moving and no longer on its way. New files don't change it.
        let done = |upload: bool| {
            log.seen
                .iter()
                .filter(|f| f.upload == upload && !log.files.contains(*f))
                .count()
        };
        let done = [done(false), done(true)];
        // The files themselves show in the drive's transfers; the log names them only with the detailed log.
        let detailed = (self.detailed_log)();
        for file in started {
            log.seen.insert(file.clone());
            if !detailed {
                continue;
            }
            let total = log.seen.iter().filter(|f| f.upload == file.upload).count();
            let finished = done[usize::from(file.upload)];
            let shown = network_drive::file_display(sync_dir, &file.name);
            lines.push(if file.upload {
                tr::tr!("[{}/{}] Uploading '{}'…", finished, total, shown)
            } else {
                tr::tr!("[{}/{}] Downloading '{}'…", finished, total, shown)
            });
        }
        if log.files.is_empty() && !log.seen.is_empty() {
            let failures = log
                .seen
                .iter()
                .filter(|f| log.failed.get(*f) == Some(&true))
                .count();
            lines.push(super::folder::done_text(log.seen.len(), failures, 0));
            log.seen.clear();
            log.failed.clear();
        }
        for line in lines {
            self.push_log_line(sync_dir.id, line);
        }
        if problem {
            self.state.problem(remote_id, sync_dir.id);
        }
    }

    /// Start every remote whose interval is up. Remotes inside a backoff window skip the turn instead: the counter goes down and the interval starts over.
    pub fn start_due(&mut self, now: Instant) {
        self.check_drives(now);
        let candidates: Vec<(RemoteId, std::time::Duration)> = self
            .remotes
            .iter()
            .filter(|r| self.is_schedulable(r.id) && !self.syncing.contains(&r.id))
            .filter_map(|r| Some((r.id, self.interval(r)?)))
            .collect();
        let mut recheck = false;
        for (id, interval) in candidates {
            if self.due_at(id, interval).is_some_and(|due| now < due) {
                continue;
            }
            // Offline a due remote only asks the platform again, in case it missed telling us that the network is back; that then syncs everything.
            if self.offline {
                self.mark_pass(id, now);
                recheck = true;
                continue;
            }
            if self.state.should_skip_and_decrement(id) {
                self.mark_pass(id, now);
                continue;
            }
            self.start_sync(id);
        }
        if recheck {
            tokio::task::spawn_blocking(crate::services::network::recheck);
        }
        self.start_uploads(now);
    }

    /// When the next remote or the next retry of an upload is due; `None` when nothing is scheduled.
    pub fn next_due(&self) -> Option<Instant> {
        let now = Instant::now();
        let retry = self
            .uploads
            .iter()
            .filter(|j| !j.active && self.can_upload(j.upload.remote_id))
            .filter_map(|j| j.retry_at.filter(|at| *at > now))
            .min();
        let pass = self
            .remotes
            .iter()
            .filter(|r| self.is_schedulable(r.id) && !self.syncing.contains(&r.id))
            .filter_map(|r| {
                let interval = self.interval(r)?;
                Some(self.due_at(r.id, interval).unwrap_or(now))
            })
            .min();
        let drives = (self.drive_idle_checks.is_some()
            && self
                .sync_dirs
                .iter()
                .any(|d| d.mode == SyncMode::NetworkDrive))
        .then_some(self.next_drive_check);
        [pass, retry, drives].into_iter().flatten().min()
    }

    /// Spawn a pass for one remote. No-op if one is running or the session is dead.
    fn start_sync(&mut self, id: RemoteId) {
        if self.syncing.contains(&id)
            || self.state.needs_reauth(id)
            || !self.remotes.iter().any(|r| r.id == id)
        {
            return;
        }
        // Reuse the remote's flag (flip it back) rather than swapping the Arc.
        let cancel = self
            .cancel_flags
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        cancel.store(false, Ordering::Release);
        self.syncing.insert(id);
        for (remote, started) in self.applying.values_mut() {
            *started |= *remote == id;
        }
        // Folders after the first would show Offline from the last pass until their turn.
        self.state.back_online(Some(id));
        let targets: Vec<Option<SyncDirId>> = self
            .uploads
            .iter()
            .map(|j| self.sync_dir_for(j).filter(|_| j.upload.remote_id == id))
            .collect();
        let mut shares = Vec::new();
        for (job, target) in self.uploads.iter_mut().zip(targets) {
            if let Some(target) = target {
                job.in_pass = true;
                shares.push((target, job.upload.clone()));
            }
        }
        let events = self.tx.clone();
        let shared = self.tx.clone();
        let pass = Pass {
            remote_id: id,
            repo: self.repo.clone(),
            backend: self.backend.clone(),
            stderr: self.stderr.clone(),
            cancel,
            // A choice that no longer fits is dropped by the pass and the conflict reported again.
            resolutions: self.resolutions.get(&id).cloned().unwrap_or_default(),
            emit: Arc::new(move |event| {
                let _ = events.send(Input::Event(event));
            }),
            shares,
            shared: Arc::new(move |file| {
                let _ = shared.send(Input::Shared(file));
            }),
        };
        let done = self.tx.clone();
        tokio::spawn(async move {
            let end = pass.run().await;
            let _ = done.send(Input::PassFinished(id, end));
        });
    }

    /// Record the verdict, update the backoff and start a queued pass.
    fn finish_pass(&mut self, id: RemoteId, PassEnd { verdict, synced }: PassEnd) {
        self.syncing.remove(&id);
        self.passes_finished += 1;
        if !self.remotes.iter().any(|r| r.id == id) {
            return;
        }
        self.state.finish_pass(id);
        // A pass that started after the choices and synced the folder to the end applied them; one stopped before (paused, cancelled, the listing failed) leaves them to the next.
        self.applying.retain(|dir, (remote, started)| {
            if *remote != id {
                return true;
            }
            let applied = *started && synced.contains(dir);
            *started = false;
            !applied
        });
        let stopped = self.offline
            || self.state.needs_reauth(id)
            || self
                .cancel_flags
                .get(&id)
                .is_some_and(|flag| flag.load(Ordering::Acquire));
        for job in self.uploads.iter_mut().filter(|j| j.upload.remote_id == id) {
            // Still there: the pass didn't get its folder synced. After a few of those the files go up on their own.
            if std::mem::take(&mut job.in_pass) && !job.direct && !stopped {
                job.tries += 1;
                job.error = Some("its folder couldn't be synced".to_owned());
                if job.tries >= UPLOAD_TRIES {
                    job.direct = true;
                    job.tries = 0;
                }
            }
        }
        // A pass cut off by the network leaves its folders Offline, not Waiting, also those it didn't get to.
        if self.unreachable.remove(&id) {
            self.state.remote_went_offline(id);
        }
        if self.offline {
            self.state.went_offline();
        }
        self.mark_pass(id, Instant::now());
        if verdict == PassVerdict::Clean {
            self.drives_ready.insert(id);
        } else {
            self.drives_ready.remove(&id);
        }
        match verdict {
            PassVerdict::Clean => self.state.on_clean_pass(id),
            // Linear backoff: skip N cycles after the N-th consecutive degraded pass; resets with the first clean one. Rclone already backs off exponentially; this just stops us hammering.
            PassVerdict::Degraded => {
                self.state.on_degraded_pass(id);
            }
            // A cancel or list error isn't a sign the backend is overloaded.
            PassVerdict::Aborted => {}
        }
        // A pass proved the provider is reachable; ask it for its space for the storage line.
        if !matches!(verdict, PassVerdict::Aborted) {
            self.fetch_usage(id);
        }
        if self.refresh_requested_after.remove(&id) {
            self.start_sync(id);
        }
    }

    /// `remote_id`'s provider couldn't be reached: stop its pass, as every further call would wait out the backend's retries (minutes per call with rclone), and show all its folders Offline when the pass ends.
    fn provider_unreachable(&mut self, remote_id: RemoteId) {
        if let Some(flag) = self.cancel_flags.get(&remote_id) {
            flag.store(true, Ordering::Release);
        }
        self.unreachable.insert(remote_id);
    }

    /// Route a single sync event through the state machine and the log.
    fn handle_event(&mut self, event: SyncEvent) {
        // A folder removed during its pass still gets the pass's last events, such as the error of its cancelled listing; they would bring it back into the remote's state, where no later pass clears them.
        let dir = match &event {
            SyncEvent::SyncDirStatus { sync_dir_id, .. }
            | SyncEvent::SyncDirPending { sync_dir_id, .. }
            | SyncEvent::SyncDirProgress { sync_dir_id, .. }
            | SyncEvent::SyncDirError { sync_dir_id, .. }
            | SyncEvent::SyncDirConflicts { sync_dir_id, .. }
            | SyncEvent::SyncDirStateChanged { sync_dir_id, .. } => *sync_dir_id,
        };
        if !self.sync_dirs.iter().any(|d| d.id == dir) {
            return;
        }
        match event {
            SyncEvent::SyncDirStatus {
                sync_dir_id, text, ..
            } => self.push_log_line(sync_dir_id, text),
            SyncEvent::SyncDirPending {
                sync_dir_id, text, ..
            } => self.push_log_line(sync_dir_id, text),
            SyncEvent::SyncDirProgress {
                sync_dir_id, text, ..
            } => {
                if (self.detailed_log)() {
                    self.push_log_line(sync_dir_id, text);
                } else {
                    self.pass_lines.insert(sync_dir_id, text);
                }
            }
            SyncEvent::SyncDirError {
                remote_id,
                sync_dir_id,
                error,
            } => {
                let line = match &error {
                    SyncError::General(path, msg) if path.is_empty() => format!("⚠ {msg}"),
                    SyncError::General(path, msg) => format!("⚠ {path}: {msg}"),
                };
                // HTTP 401 and the matching rclone phrasing mean the session is dead and only reauth fixes it. Flag the whole remote (the session is per remote) and stop the running pass. The flag alone keeps the scheduler off the remote; the user's Enabled setting stays, so a successful reauth resumes syncing without a detour through the settings.
                let auth_failure =
                    matches!(&error, SyncError::General(_, msg) if is_auth_failure(msg));
                let offline = matches!(&error, SyncError::General(_, msg) if crate::infrastructure::errors::is_offline(msg));
                // A call cut short because the pass was stopped (network gone, remote paused or deleted) says nothing about the file.
                let stopped = self
                    .cancel_flags
                    .get(&remote_id)
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                if stopped && !auth_failure {
                    self.push_log_line(
                        sync_dir_id,
                        format!("Stopped: {}", line.trim_start_matches('⚠').trim_start()),
                    );
                    return;
                }
                if offline && !auth_failure {
                    // Not a problem with the file: logged without ⚠, so it doesn't stay as the folder's problem once the connection is back.
                    self.push_log_line(
                        sync_dir_id,
                        format!("Offline: {}", line.trim_start_matches('⚠').trim_start()),
                    );
                    self.state
                        .transition_dir(remote_id, sync_dir_id, RunState::Offline);
                    self.provider_unreachable(remote_id);
                    return;
                }
                self.push_log_line(sync_dir_id, line);
                if auth_failure {
                    self.sign_in_needed(remote_id);
                    if let Some(flag) = self.cancel_flags.get(&remote_id) {
                        flag.store(true, Ordering::Release);
                    }
                    self.refresh_requested_after.remove(&remote_id);
                } else {
                    // Per-file errors show as Warning even if the pass ends Synced.
                    self.state.problem(remote_id, sync_dir_id);
                }
            }
            SyncEvent::SyncDirStateChanged {
                remote_id,
                sync_dir_id,
                state,
            } => {
                // Every pass starts by listing; from here on only this pass's lines describe what's going on.
                if state == RunState::Syncing(SyncActivity::Listing) {
                    self.pass_lines.remove(&sync_dir_id);
                }
                self.state.transition_dir(remote_id, sync_dir_id, state);
                // A listing that couldn't reach the provider: the other folders can't either.
                if state == RunState::Offline {
                    self.provider_unreachable(remote_id);
                }
            }
            SyncEvent::SyncDirConflicts {
                remote_id,
                sync_dir_id,
                conflicts,
                resolutions,
                undecided_nested,
            } => {
                self.conflicts_reported(remote_id, sync_dir_id, conflicts, resolutions);
                self.undecided_nested_reported(remote_id, sync_dir_id, undecided_nested);
            }
        }
    }

    /// A pass reported the complete conflict list of a folder. New entries are logged once (not on every pass); files the user already decided on stay hidden until a pass that was given that choice reports back.
    fn conflicts_reported(
        &mut self,
        remote_id: RemoteId,
        sync_dir_id: SyncDirId,
        mut conflicts: Vec<Conflict>,
        handled: Vec<Resolution>,
    ) {
        if let Some(pending) = self
            .resolutions
            .get_mut(&remote_id)
            .and_then(|dirs| dirs.get_mut(&sync_dir_id))
        {
            pending.retain(|r| !handled.contains(r));
            conflicts.retain(|c| !pending.iter().any(|r| r.remote_path == c.remote_path));
        }
        let known = self.conflicts.remove(&sync_dir_id).unwrap_or_default();
        for c in &conflicts {
            if !known.iter().any(|k| k.remote_path == c.remote_path) {
                let prefix = match c.topic() {
                    ConflictTopic::Link => LINK_LINE_PREFIX,
                    ConflictTopic::Case => CASE_LINE_PREFIX,
                    ConflictTopic::Versions => CONFLICT_LINE_PREFIXES[usize::from(!c.first_sync)],
                };
                self.push_log_line(
                    sync_dir_id,
                    format!("{prefix}: {}", fmt_home(&c.local_path)),
                );
            }
        }
        if !conflicts.is_empty() {
            self.state.problem(remote_id, sync_dir_id);
            self.conflicts.insert(sync_dir_id, conflicts);
        }
        self.conflicts_version += 1;
    }

    /// A pass reported how many sync folders inside the folder wait for the user's choice: like conflicts, they leave the folder in Warning, and a new one is logged once.
    fn undecided_nested_reported(
        &mut self,
        remote_id: RemoteId,
        sync_dir_id: SyncDirId,
        count: usize,
    ) {
        // A pass that started before the user's choices still counts the folders as undecided.
        if self
            .applying
            .get(&sync_dir_id)
            .is_some_and(|(_, started)| !started)
        {
            return;
        }
        let known = if count == 0 {
            self.undecided_nested.remove(&sync_dir_id)
        } else {
            self.undecided_nested.insert(sync_dir_id, count)
        };
        if count > known.unwrap_or(0) {
            self.push_log_line(sync_dir_id, format!("{NESTED_LINE_PREFIX}: {count}"));
        }
        if count > 0 {
            self.state.problem(remote_id, sync_dir_id);
        }
    }

    /// The folder's choices for the folders inside it changed: drop the Warning the undecided ones caused, as it would last until the next pass reports, and start that pass.
    fn apply_choices(&mut self, remote_id: RemoteId, sync_dir_id: SyncDirId) {
        self.applying.insert(sync_dir_id, (remote_id, false));
        if !self.conflicts.contains_key(&sync_dir_id) {
            self.state
                .transition_dir(remote_id, sync_dir_id, RunState::Waiting);
        }
        self.sync_now(remote_id);
    }

    /// Store the user's choice for the next pass, hide the conflict and start that pass.
    fn resolve(
        &mut self,
        remote_id: RemoteId,
        sync_dir_id: SyncDirId,
        resolutions: Vec<Resolution>,
    ) {
        if let Some(list) = self.conflicts.get_mut(&sync_dir_id) {
            list.retain(|c| !resolutions.iter().any(|r| r.remote_path == c.remote_path));
            // Nothing left to decide: drop the Warning the conflicts caused (it would outlast the next Synced) until the pass that applies the choices reports.
            if list.is_empty() {
                self.conflicts.remove(&sync_dir_id);
                self.state
                    .transition_dir(remote_id, sync_dir_id, RunState::Waiting);
            }
            self.conflicts_version += 1;
        }
        let pending = self
            .resolutions
            .entry(remote_id)
            .or_default()
            .entry(sync_dir_id)
            .or_default();
        pending.retain(|p| !resolutions.iter().any(|r| r.remote_path == p.remote_path));
        pending.extend(resolutions);
        self.sync_now(remote_id);
    }

    /// Append a line to the folder's log and drop the oldest beyond [`MAX_LOG_LINES`].
    fn push_log_line(&mut self, sync_dir_id: SyncDirId, line: String) {
        self.pass_lines.insert(sync_dir_id, line.clone());
        if line.starts_with('⚠') && !CONFLICT_LINE_PREFIXES.iter().any(|p| line.starts_with(p)) {
            self.problems.insert(sync_dir_id, line.clone());
        }
        let mut logs = self.logs.lock().unwrap();
        let lines = logs.entry(sync_dir_id).or_default();
        lines.push_back(LogLine {
            at: crate::util::local_clock(),
            text: line,
        });
        while lines.len() > MAX_LOG_LINES {
            lines.pop_front();
        }
        *self.log_versions.entry(sync_dir_id).or_default() += 1;
    }

    /// Whether a pass, an upload of shared files or a network drive's transfer is running.
    pub fn busy(&self) -> bool {
        !self.syncing.is_empty()
            || self.uploads.iter().any(|j| j.active)
            || self.state.drives_moving()
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            state: self.state.clone(),
            syncing: self.syncing.clone(),
            last_sync_at: self.last_sync_at.clone(),
            next_pass_at: self
                .remotes
                .iter()
                .filter_map(|r| {
                    let interval = self.interval(r)?;
                    Some((
                        r.id,
                        self.due_at(r.id, interval).unwrap_or_else(Instant::now),
                    ))
                })
                .collect(),
            conflicts: self.conflicts.clone(),
            pass_lines: self.pass_lines.clone(),
            problems: self.problems.clone(),
            log_versions: self.log_versions.clone(),
            conflicts_version: self.conflicts_version,
            passes_finished: self.passes_finished,
            applying: self
                .applying
                .keys()
                .copied()
                .chain(self.uploads.iter().filter_map(|j| self.sync_dir_for(j)))
                .collect(),
            offline: self.offline,
            usage: self.usage.clone(),
            uploads: self.upload_status(),
            cadence: self.cadence,
            remotes_version: self.remotes_version,
        }
    }

    /// See [`Command::Cadence`].
    pub fn cadence(&self) -> Cadence {
        self.cadence
    }

    /// Per remote: how many shared files wait, whether one is going up and why the last try failed.
    fn upload_status(&self) -> HashMap<RemoteId, UploadStatus> {
        let mut status: HashMap<RemoteId, UploadStatus> = HashMap::new();
        for job in &self.uploads {
            let entry = status.entry(job.upload.remote_id).or_default();
            entry.files += job.upload.files.len();
            entry.active |= job.active;
            if entry.error.is_none() {
                entry.error = job.error.clone();
            }
        }
        status
    }

    /// Take over the upload queued in `dir`; one already known or without files is ignored.
    fn queue_upload(&mut self, dir: &Path) {
        if self.uploads.iter().any(|j| j.upload.dir == dir) {
            return;
        }
        let Some(upload) = share::load(dir) else {
            return;
        };
        if upload.files.is_empty() || !self.remotes.iter().any(|r| r.id == upload.remote_id) {
            share::discard(dir);
            return;
        }
        let remote_id = upload.remote_id;
        let job = UploadJob {
            upload,
            active: false,
            tries: 0,
            name: None,
            error: None,
            retry_at: None,
            in_pass: false,
            direct: false,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let into_folder = self.sync_dir_for(&job).is_some();
        self.uploads.push(job);
        if into_folder {
            self.sync_now(remote_id);
        }
    }

    /// The synced folder that takes the job's files and uploads them with its next pass: the innermost one syncing both ways around their target. `None` when they go up on their own: no such folder (a cloud backup would hold files its user didn't put there, a local backup uploads nothing, a network drive has no copies), a paused remote, which has no passes, or a folder that couldn't take them.
    fn sync_dir_for(&self, job: &UploadJob) -> Option<SyncDirId> {
        let upload = &job.upload;
        let paused = !self
            .remotes
            .iter()
            .any(|r| r.id == upload.remote_id && r.policy.enabled);
        if job.direct || job.active || job.name.is_some() || paused {
            return None;
        }
        self.sync_dirs
            .iter()
            .filter(|d| d.remote_id == upload.remote_id && d.mode == SyncMode::TwoWay)
            .filter(|d| {
                d.remote_path.is_empty() || crate::util::is_under(&upload.folder, &d.remote_path)
            })
            .max_by_key(|d| d.remote_path.len())
            .map(|d| d.id)
    }

    /// A shared file is in its synced folder, whose settings stay locked until the pass has uploaded it, or it goes up on its own.
    fn shared(&mut self, shared: Shared) {
        let Some(index) = self.uploads.iter().position(|j| j.upload.dir == shared.dir) else {
            return;
        };
        let job = &mut self.uploads[index];
        if shared.result.is_err() {
            (job.direct, job.tries, job.error) = (true, 0, None);
            return;
        }
        job.upload.files.retain(|f| *f != shared.file);
        let remote_id = job.upload.remote_id;
        if job.upload.files.is_empty() {
            share::discard(&shared.dir);
            self.uploads.remove(index);
        }
        self.applying.insert(shared.sync_dir_id, (remote_id, true));
    }

    /// Whether uploads to the remote can go ahead: online and signed in.
    fn can_upload(&self, id: RemoteId) -> bool {
        !self.offline && !self.state.needs_reauth(id) && self.remotes.iter().any(|r| r.id == id)
    }

    /// Start the next file for every remote that has shared files waiting and none going up.
    pub(super) fn start_uploads(&mut self, now: Instant) {
        let busy: HashSet<RemoteId> = self
            .uploads
            .iter()
            .filter(|j| j.active)
            .map(|j| j.upload.remote_id)
            .collect();
        let mut started = HashSet::new();
        for i in 0..self.uploads.len() {
            let id = self.uploads[i].upload.remote_id;
            if self.uploads[i].in_pass || self.sync_dir_for(&self.uploads[i]).is_some() {
                continue;
            }
            if busy.contains(&id) || started.contains(&id) || !self.can_upload(id) {
                continue;
            }
            // In order per remote: a later share doesn't overtake one waiting for its retry.
            started.insert(id);
            let job = &mut self.uploads[i];
            if job.retry_at.is_some_and(|at| at > now) {
                continue;
            }
            let Some(file) = job.upload.files.first().cloned() else {
                continue;
            };
            let Some(remote) = self
                .remotes
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.name.clone())
            else {
                continue;
            };
            job.active = true;
            let (backend, folder, dir, cancel, tx, name) = (
                self.backend.clone(),
                job.upload.folder.clone(),
                job.upload.dir.clone(),
                job.cancel.clone(),
                self.tx.clone(),
                job.name.clone(),
            );
            tokio::task::spawn_blocking(move || {
                let result = upload_shared(&*backend, &remote, &folder, &file, name, &cancel);
                let _ = tx.send(Input::Uploaded { dir, file, result });
            });
        }
    }

    /// A shared file went up or not: on to the next, try again later, or give it up after [`UPLOAD_TRIES`].
    fn uploaded(&mut self, dir: &Path, file: PathBuf, result: Result<String, UploadFailure>) {
        let Some(index) = self.uploads.iter().position(|j| j.upload.dir == dir) else {
            return;
        };
        let remote_id = self.uploads[index].upload.remote_id;
        let remote_name = self
            .remotes
            .iter()
            .find(|r| r.id == remote_id)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let job = &mut self.uploads[index];
        job.active = false;
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match result {
            Ok(saved_as) => {
                let target = if job.upload.folder.is_empty() {
                    saved_as
                } else {
                    format!("{}/{saved_as}", job.upload.folder)
                };
                eprintln!("syncative: uploaded the shared file {name} to {remote_name}:{target}");
                job.file_done(&file);
            }
            Err(_) if job.cancel.load(Ordering::Acquire) => return,
            // An original moved or deleted since it was handed over: trying again won't find it either.
            Err(_) if !job.upload.copies && !file.is_file() => {
                shared_file_given_up(
                    &name,
                    &remote_name,
                    "it was moved or deleted before it was saved",
                );
                job.file_done(&file);
            }
            // Saved while it went up: up again under the same name once the save is done, without counting it as a failure.
            Err(UploadFailure {
                name: chosen,
                changed: true,
                error,
            }) => {
                eprintln!(
                    "syncative: the shared file {name} changed during its upload to {remote_name}; uploading it again ({error})"
                );
                job.name = chosen;
                job.error = Some("it changed while it was uploading".to_owned());
                job.retry_at = Some(Instant::now() + UPLOAD_SETTLE);
            }
            Err(UploadFailure {
                name: chosen,
                error: err,
                ..
            }) => {
                job.name = chosen;
                let auth = is_auth_failure(&err);
                let offline = self.offline || crate::infrastructure::errors::is_offline(&err);
                if auth {
                    self.sign_in_needed(remote_id);
                }
                let job = &mut self.uploads[index];
                if !auth && !offline {
                    job.tries += 1;
                }
                eprintln!(
                    "syncative: couldn't upload the shared file {name} to {remote_name} (try {}): {err}",
                    job.tries
                );
                if job.tries >= UPLOAD_TRIES {
                    shared_file_given_up(&name, &remote_name, &err);
                    job.file_done(&file);
                } else {
                    job.error = Some(err);
                    job.retry_at = Some(Instant::now() + UPLOAD_RETRY * job.tries.max(1));
                }
            }
        }
        let job = &self.uploads[index];
        if !job.upload.files.is_empty() {
            return;
        }
        let folder = job.upload.folder.clone();
        share::discard(dir);
        self.uploads.remove(index);
        // Into a synced folder, the files come down to this device right away instead of at the next scheduled pass.
        let synced = self.sync_dirs.iter().any(|d| {
            d.remote_id == remote_id
                && (d.remote_path.is_empty() || crate::util::is_under(&folder, &d.remote_path))
        });
        if synced && self.is_schedulable(remote_id) {
            self.sync_now(remote_id);
        }
    }

    /// The one-line summary and whether every remote is paused (which turns "Pause all now" into "Resume all now"), when either differs from the last call's. A remote uploading shared files counts as syncing.
    pub fn take_status_change(&mut self) -> Option<(TrayStatus, bool)> {
        let mut syncing = self.syncing.clone();
        syncing.extend(
            self.uploads
                .iter()
                .filter(|j| j.active)
                .map(|j| j.upload.remote_id),
        );
        syncing.extend(self.state.remotes_with_transfers());
        let status = (
            tray::compute_status(&self.state, &self.remotes, &syncing, &self.last_sync_at),
            tray::all_paused(&self.remotes),
        );
        if self.last_status.as_ref() == Some(&status) {
            return None;
        }
        self.last_status = Some(status.clone());
        Some(status)
    }
}

/// Upload `file` into `folder` of `remote` under `name` from an earlier try, else under its own name or the first free "name (n)" there; returns the name used. Nothing in the cloud is overwritten but what an earlier try of this file left.
fn upload_shared(
    backend: &dyn BackendClient,
    remote: &str,
    folder: &str,
    file: &Path,
    name: Option<String>,
    cancel: &Cancel,
) -> Result<String, UploadFailure> {
    let fail = |name: Option<String>, changed: bool, error: String| UploadFailure {
        name,
        changed,
        error,
    };
    let name = match name {
        Some(name) => name,
        None => {
            let own = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| fail(None, false, "no file name".to_owned()))?;
            let taken: Vec<String> = match backend.list(
                remote,
                folder,
                false,
                crate::domain::sync::ListFilter::All,
                cancel,
            ) {
                Ok(items) => items.into_iter().map(|item| item.name).collect(),
                // A folder deleted in the meantime is created by the upload; any other failure would risk overwriting a file.
                Err(err) => match backend.stat(remote, folder, cancel) {
                    Ok(None) if !folder.is_empty() => Vec::new(),
                    _ => return Err(fail(None, false, err)),
                },
            };
            share::free_name(&own, |candidate| taken.iter().any(|t| t == candidate))
        }
    };
    let path = if folder.is_empty() {
        name.clone()
    } else {
        format!("{folder}/{name}")
    };
    let before = crate::util::file_state(file);
    if let Err(err) = backend.copy_to_remote(&file.to_string_lossy(), remote, &path, cancel) {
        // rclone stops reading a file that is written into while it reads.
        let changed = err.contains("source file is being updated");
        return Err(fail(Some(name), changed, err));
    }
    // Other backends read on regardless; size and time tell whether the file was saved meanwhile.
    if crate::util::file_state(file) != before {
        return Err(fail(
            Some(name),
            true,
            "size or time changed during the upload".to_owned(),
        ));
    }
    Ok(name)
}

/// Tell the user that a shared file couldn't be saved; on Android as a notification, as nobody may be looking at the window.
fn shared_file_given_up(name: &str, remote: &str, err: &str) {
    eprintln!("syncative: gave up uploading the shared file {name} to {remote}: {err}");
    #[cfg(target_os = "android")]
    crate::infrastructure::android::notify(
        "Shared file not saved",
        &format!("{name} couldn't be saved in {remote}: {err}"),
    );
}
