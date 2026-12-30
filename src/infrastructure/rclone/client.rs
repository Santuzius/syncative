//! Adapter implementation of [`crate::domain::ports::BackendClient`] for
//! the rclone backend (via the librclone RPC surface).
//!
//! Thin wrapper around [`super::rpc::sync`] — blocking calls underneath,
//! since that's what librclone exposes. Async-ifying is deferred until the
//! orchestrator moves onto a proper tokio runtime.
//!
//! Whenever the rclone config file changes, by `create_config`, `delete_config` or a backend renewing a token, its full text goes into the OS keyring under `Syncative Keys / rclone-config`. That way the on-disk file becomes a transient, regenerable artefact and the source of truth lives behind libsecret.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::domain::{
    ports::{BackendClient, Cancel},
    remote::{ProviderKind, RemoteUsage},
    sync::{Changes, ContentHash, FileDetails, HashKind, ListFilter, RemoteChange, RemoteItem},
};
use crate::infrastructure::secrets;

use super::rpc::{self, BackendListFilter, BackendRemoteItem, RcloneError};

/// The option of a Proton remote's config that holds its session (`rclonefs.SessionOption` in src/go/proton/rclonefs/sessions.go).
pub const PROTON_SESSION: &str = "session";

#[derive(Clone)]
pub struct LibrcloneClient {
    rclone_config_path: PathBuf,
}

impl LibrcloneClient {
    /// `rclone_config_path` is the path librclone writes its config
    /// to. After every mutation we read the file back from this path
    /// and sync the contents to the keyring.
    pub fn new(rclone_config_path: PathBuf) -> Self {
        watch_config(&rclone_config_path);
        Self { rclone_config_path }
    }

    /// Push the current on-disk rclone config into the keyring. False when the keyring didn't take it.
    pub fn sync_to_keyring(&self) -> bool {
        store_config(&self.rclone_config_path)
    }

    fn is_proton(&self, remote: &str) -> bool {
        matches!(self.remote_type(remote), Ok(Some(t)) if t == ProviderKind::ProtonDrive.rclone_type())
    }
}

/// The text of the rclone config file as the keyring last got it, or as the file was when [`watch_config`] took it.
static KEYRING_COPY: Mutex<Option<String>> = Mutex::new(None);

/// The config file [`store_watched_config`] keeps in the keyring.
static WATCHED_CONFIG: OnceLock<PathBuf> = OnceLock::new();

/// Keep the keyring's copy of the config file at `path` current: a thread waits for rclone to write the file and stores it at once. The file as it is now counts as stored, so a start whose keyring read failed doesn't overwrite the keyring with what it found.
///
/// rclone writes the file itself when a backend renews its token, by whatever call: a sync, a mounted network drive, Android's document provider or a change check. Some refresh tokens work only once (Proton, Jottacloud), so a renewed one that isn't in the keyring when the process ends (Android, an update) signs the remote out.
fn watch_config(path: &Path) {
    if WATCHED_CONFIG.set(path.to_owned()).is_err() {
        return;
    }
    *keyring_copy() = std::fs::read_to_string(path).ok();
    let spawned = std::thread::Builder::new()
        .name("rclone-config".to_owned())
        .spawn(|| {
            loop {
                syncative_go::next_config_save();
                store_watched_config();
            }
        });
    if let Err(err) = spawned {
        eprintln!("syncative: couldn't start the thread that stores renewed sign-ins: {err}");
    }
}

/// Store the config file in the keyring if it changed since [`KEYRING_COPY`]. The engine calls this after every pass and before the app quits, in case the keyring refused it when rclone wrote it; reading the small file wakes nothing up between passes.
pub fn store_watched_config() {
    if let Some(path) = WATCHED_CONFIG.get() {
        let _ = store_config(path);
    }
}

fn keyring_copy() -> std::sync::MutexGuard<'static, Option<String>> {
    KEYRING_COPY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Store the config file at `path` in the keyring unless the keyring already has this text; false when that failed. Callers mostly go on: the user-visible operation has already succeeded, and failing it because the keyring is unhappy would just leave them with a broken UI. A failed store is tried again after the next pass.
fn store_config(path: &Path) -> bool {
    // Held from the read on, so two callers can't store an older text over a newer one.
    let mut copy = keyring_copy();
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(err) => {
            eprintln!(
                "syncative: rclone config keyring sync skipped — couldn't read {}: {err}",
                path.display(),
            );
            return false;
        }
    };
    if copy.as_deref() == Some(body.as_str()) {
        return true;
    }
    match secrets::store(secrets::RCLONE_ACCOUNT, &body) {
        Ok(()) => {
            *copy = Some(body);
            true
        }
        Err(err) => {
            eprintln!("syncative: rclone config keyring sync failed: {err}");
            false
        }
    }
}

/// The hash the backend of `remote` keeps of each file, of the kinds the sync compares; SHA-1 where it keeps several (a local folder keeps them all, ownCloud SHA-1 and MD5), MD5 on Koofr and Jottacloud, BLAKE3 on Filen, whose files may have SHA-512 instead ([`HashKind::fallback`]). `None` for a backend without one, or when rclone can't say.
fn hash_kind(remote: &str, cancel: &Cancel) -> Option<HashKind> {
    let names = rpc::sync::hash_names(remote, cancel).ok()?;
    [
        HashKind::Sha1,
        HashKind::Dropbox,
        HashKind::QuickXor,
        HashKind::Mega,
        HashKind::Blake3,
        HashKind::Sha512,
        HashKind::Md5,
    ]
    .into_iter()
    .find(|kind| names.iter().any(|name| name == kind.rclone_name()))
}

/// A file's details from rclone's `operations/stat` with the hash of kind `kind`, or of its fallback where the file lacks it, and metadata.
fn file_details(item: BackendRemoteItem, kind: Option<HashKind>) -> FileDetails {
    FileDetails {
        size: u64::try_from(item.size).ok(),
        // The time the file was last modified where the backend keeps it apart from the listing's time (Proton lists the upload's).
        mod_time: item
            .metadata
            .get("mtime")
            .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
            .unwrap_or(item.mod_time),
        hash: kind.and_then(|kind| {
            let of = |kind: HashKind| {
                // MEGA's CRCs come as metadata, rclone's hashes by their names.
                let (found, key) = match kind {
                    HashKind::Mega => (&item.metadata, rpc::MEGA_CRC_KEY),
                    _ => (&item.hashes, kind.rclone_name()),
                };
                found
                    .get(key)
                    .filter(|h| !h.is_empty())
                    .map(|h| ContentHash {
                        kind,
                        value: h.to_lowercase(),
                    })
            };
            of(kind).or_else(|| kind.fallback().and_then(of))
        }),
    }
}

fn map_item(item: BackendRemoteItem) -> RemoteItem {
    RemoteItem {
        is_dir: item.is_dir,
        path: item.path,
        name: item.name,
        mod_time: item.mod_time,
        id: item.id.filter(|id| !id.is_empty()),
        tag: None,
    }
}

/// Whether two files in `items` share a path.
fn has_duplicate_files(items: &[RemoteItem]) -> bool {
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter(|item| !item.is_dir)
        .any(|item| !seen.insert(item.path.as_str()))
}

fn map_filter(filter: ListFilter) -> BackendListFilter {
    match filter {
        ListFilter::All => BackendListFilter::All,
        ListFilter::Dirs => BackendListFilter::Dirs,
        ListFilter::Files => BackendListFilter::Files,
    }
}

/// [`Changes`] from a log that names items by ID (Proton, OneDrive): each item as it is now, placed by the IDs the database recorded.
fn changes_by_id(found: syncative_go::Changes, cursor: Option<&str>) -> Changes {
    let items = found.items.unwrap_or_default();
    if items.is_empty() && cursor == Some(found.cursor.as_str()) {
        return Changes::None;
    }
    let changes = items
        .into_iter()
        .map(|c| {
            if c.gone {
                RemoteChange::Gone(c.id)
            } else {
                RemoteChange::Item {
                    id: c.id,
                    parent_id: c.parent_id,
                    name: c.name,
                    is_dir: c.is_dir,
                    mod_time: time::OffsetDateTime::from_unix_timestamp(c.mod_time_unix)
                        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH),
                }
            }
        })
        .collect();
    Changes::Some {
        cursor: found.cursor,
        root_id: Some(found.root_id),
        changes,
    }
}

impl BackendClient for LibrcloneClient {
    fn stat(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<RemoteItem>, String> {
        rpc::sync::stat(remote, path, cancel)
            .map(|opt| opt.map(map_item))
            .map_err(|err| err.error)
    }

    fn stat_file(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<RemoteItem>, String> {
        rpc::sync::stat_file(remote, path, cancel)
            .map(|opt| opt.map(map_item))
            .map_err(|err| err.error)
    }

    fn list(
        &self,
        remote: &str,
        path: &str,
        recursive: bool,
        filter: ListFilter,
        cancel: &Cancel,
    ) -> Result<Vec<RemoteItem>, String> {
        let list = || {
            rpc::sync::list(remote, path, recursive, map_filter(filter), cancel)
                .map(|items| items.into_iter().map(map_item).collect::<Vec<_>>())
                .map_err(|err| err.error)
        };
        let items = list()?;
        if !has_duplicate_files(&items) || self.remote_type(remote)?.as_deref() != Some("drive") {
            return Ok(items);
        }
        // Google Drive keeps several files under one name, e.g. after an upload that rclone started again; the sync would see only one of them.
        let duplicates = rpc::sync::remove_duplicates(remote, path, recursive, cancel)
            .map_err(|err| err.error)?;
        for removed in &duplicates.removed {
            eprintln!(
                "sync: moved the identical copies of '{removed}' on {remote}, which kept several files under that name, to the trash."
            );
        }
        if !duplicates.differing.is_empty() {
            return Err(tr::tr!(
                "Google Drive holds several different files named '{}'. Keep one of them in Google Drive, then sync again.",
                duplicates.differing.join("', '")
            ));
        }
        // Without removals, the shared paths come from several folders of one name, which stay as they are.
        if duplicates.removed.is_empty() {
            return Ok(items);
        }
        list()
    }

    fn details(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<FileDetails>, String> {
        let kind = hash_kind(remote, cancel);
        let item = rpc::sync::details(remote, path, kind, cancel)
            .map_err(|err| err.error)?
            .filter(|item| !item.is_dir);
        // Proton's backend gives every file's time as "mtime" and leaves it out when Proton didn't answer: the listed time, the upload's, would give the file a wrong date.
        if item
            .as_ref()
            .is_some_and(|item| !item.metadata.contains_key("mtime"))
            && self.is_proton(remote)
        {
            return Err(format!(
                "Proton didn't give the modification time of '{path}'; it is asked again in a later pass."
            ));
        }
        Ok(item.map(|item| file_details(item, kind)))
    }

    fn mkdir(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        rpc::sync::mkdir(remote, path, cancel).map_err(|err| err.error)
    }

    fn delete_file(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        rpc::sync::delete(remote, path, cancel).map_err(|err| err.error)
    }

    fn purge(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        rpc::sync::purge(remote, path, cancel).map_err(|err| err.error)
    }

    fn rename(
        &self,
        remote: &str,
        from: &str,
        to: &str,
        is_dir: bool,
        cancel: &Cancel,
    ) -> Result<(), String> {
        rpc::sync::rename(remote, from, to, is_dir, cancel).map_err(|err| err.error)
    }

    fn copy_to_remote(
        &self,
        local_path: &str,
        remote: &str,
        remote_path: &str,
        cancel: &Cancel,
    ) -> Result<(), String> {
        rpc::sync::copy_to_remote(local_path, remote, remote_path, cancel).map_err(|err| err.error)
    }

    fn copy_to_local(
        &self,
        local_path: &str,
        remote: &str,
        remote_path: &str,
        cancel: &Cancel,
    ) -> Result<(), String> {
        // On Proton the copy takes the time the file was last modified from the metadata; the listed time is the upload's.
        let metadata = self.is_proton(remote);
        rpc::sync::copy_to_local(local_path, remote, remote_path, metadata, cancel)
            .map_err(|err| err.error)
    }

    fn delete_config(&self, remote: &str) -> Result<(), String> {
        let result = rpc::sync::delete_config(remote).map_err(|err| err.error);
        syncative_go::forget_remote(remote);
        if result.is_ok() {
            self.sync_to_keyring();
        }
        result
    }

    fn create_config(&self, payload_json: String) -> Result<(), String> {
        let name = serde_json::from_str::<serde_json::Value>(&payload_json)
            .ok()
            .and_then(|v| v.get("name")?.as_str().map(str::to_owned));
        // Reauthentication replaces an existing remote; start its change tracking over with the new credentials.
        if let Some(name) = &name {
            syncative_go::forget_remote(name);
        }
        let result = syncative_go::rpc("config/create", payload_json)
            .map(|_| ())
            .map_err(|reply| RcloneError::from_reply(&reply).error);
        if result.is_ok() {
            // Once more, for a pass that opened the remote with the old config in between.
            if let Some(name) = &name {
                syncative_go::forget_remote(name);
            }
            self.sync_to_keyring();
        }
        result
    }

    fn remote_type(&self, remote: &str) -> Result<Option<String>, String> {
        let payload = serde_json::json!({ "name": remote }).to_string();
        match syncative_go::rpc("config/get", payload) {
            Ok(body) => {
                let parsed: serde_json::Value =
                    serde_json::from_str(&body).map_err(|e| e.to_string())?;
                // `config/get` returns {} for unknown remotes.
                if parsed.as_object().map(|m| m.is_empty()).unwrap_or(true) {
                    return Ok(None);
                }
                Ok(parsed
                    .get("type")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned))
            }
            Err(err) => Err(err),
        }
    }

    fn is_offline(&self, err: &str) -> bool {
        crate::infrastructure::errors::is_offline(err)
    }

    /// A remote without its token or password, e.g. one imported from a settings file, waits for the user to sign in.
    fn needs_reauth(&self, remote: &str) -> bool {
        let Some(config) = self.config(remote) else {
            return false;
        };
        let missing = |key: &str| {
            config
                .get(key)
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty)
        };
        match config.get("type").and_then(|v| v.as_str()) {
            Some("drive" | "dropbox" | "onedrive") => missing("token"),
            Some("webdav") => missing("pass"),
            Some(t) if t == ProviderKind::ProtonDrive.rclone_type() => missing(PROTON_SESSION),
            _ => false,
        }
    }

    fn config(&self, remote: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        let payload = serde_json::json!({ "name": remote }).to_string();
        let body = syncative_go::rpc("config/get", payload).ok()?;
        // `config/get` returns {} for unknown remotes.
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&body)
            .ok()
            .filter(|m| !m.is_empty())
    }

    fn changes(
        &self,
        remote: &str,
        path: &str,
        cursor: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Changes, String> {
        // One request for what changed since the last pass; a backend that can't answer makes the pass list the folder, unless the network is gone.
        let found = match syncative_go::changes_since(remote, path, cursor.unwrap_or(""), cancel) {
            Ok(found) => found,
            Err(err) if crate::infrastructure::errors::is_offline(&err) => return Err(err),
            Err(err) => {
                eprintln!("sync: no changes for '{path}' on {remote}: {err}");
                return Ok(Changes::Unknown { cursor: None });
            }
        };
        if !found.supported {
            return Ok(Changes::Unknown { cursor: None });
        }
        if !found.known {
            // No cursor when the folder is missing: the listing tells what that means.
            return Ok(Changes::Unknown {
                cursor: (!found.cursor.is_empty()).then_some(found.cursor),
            });
        }
        if found.by_id {
            return Ok(changes_by_id(found, cursor));
        }
        let changed = found.changes.unwrap_or_default();
        let folders = found.folders.unwrap_or_default();
        // An empty answer with a new cursor: the log moved on outside the synced folders. Store where it stands, or every later pass would fetch those entries again.
        if changed.is_empty() && folders.is_empty() && cursor == Some(found.cursor.as_str()) {
            return Ok(Changes::None);
        }
        // The folder holding each changed item shows what became of it; a changed folder's own content may have changed too.
        let changes = changed
            .into_iter()
            .flat_map(|c| {
                let parent = crate::util::parent_of(&c.path).to_owned();
                let own = c.is_dir.then(|| RemoteChange::Folder(c.path.clone()));
                std::iter::once(RemoteChange::Folder(parent)).chain(own)
            })
            .chain(folders.into_iter().map(RemoteChange::Folder))
            .collect();
        Ok(Changes::Some {
            cursor: found.cursor,
            root_id: None,
            changes,
        })
    }

    /// Proton's event log misses nothing, and Proton asks clients not to walk the tree on a timer.
    fn full_listing_every(&self, remote: &str) -> Option<Duration> {
        (!self.is_proton(remote)).then_some(crate::domain::ports::FULL_LISTING_EVERY)
    }

    fn folder_tags(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<HashMap<String, String>>, String> {
        Ok(syncative_go::folder_tags(remote, path, 1, cancel)?.map(|tags| tags.children))
    }

    fn usage(&self, remote: &str, cancel: &Cancel) -> Result<Option<RemoteUsage>, String> {
        let about = rpc::sync::about_usage(remote, cancel).map_err(|err| err.error)?;
        // -1 (or a missing field) means the backend doesn't know; drive reports -1 for an unlimited plan.
        if about.used < 0 {
            return Ok(None);
        }
        Ok(Some(RemoteUsage {
            used: about.used as u64,
            total: (about.total > 0).then_some(about.total as u64),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(json: &str) -> BackendRemoteItem {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn only_two_files_of_one_path_are_duplicates() {
        let at = |path: &str, is_dir: bool| RemoteItem {
            is_dir,
            path: path.to_owned(),
            name: path.to_owned(),
            mod_time: OffsetDateTime::UNIX_EPOCH,
            id: None,
            tag: None,
        };
        assert!(!has_duplicate_files(&[at("a", false), at("b", false)]));
        assert!(has_duplicate_files(&[
            at("a", false),
            at("b", false),
            at("a", false)
        ]));
        // Folders of one name are left alone.
        assert!(!has_duplicate_files(&[at("d", true), at("d", true)]));
    }

    #[test]
    fn an_rc_error_keeps_the_request_out_of_the_message() {
        let reply = r#"{"error":"config name contains invalid characters","input":{"name":"-x","parameters":{"pass":"hunter2"}},"path":"config/create","status":500}"#;
        assert_eq!(
            RcloneError::from_reply(reply).error,
            "config name contains invalid characters"
        );
        assert!(
            !RcloneError::from_reply("not json hunter2")
                .error
                .contains("hunter2")
        );
    }

    #[test]
    fn details_take_the_metadata_mtime_over_the_listed_time() {
        let details = file_details(
            item(
                r#"{"IsDir":false,"Path":"a.jpg","Name":"a.jpg","ModTime":"2026-11-20T10:00:00Z","Size":3,"Hashes":{"sha1":"ABC"},"Metadata":{"mtime":"2024-03-01T08:30:00Z"}}"#,
            ),
            Some(HashKind::Sha1),
        );
        assert_eq!(details.mod_time.unix_timestamp(), 1_709_281_800);
        assert_eq!(details.hash.map(|h| h.value).as_deref(), Some("abc"));
    }

    #[test]
    fn details_keep_the_listed_time_without_metadata() {
        let details = file_details(
            item(
                r#"{"IsDir":false,"Path":"a.jpg","Name":"a.jpg","ModTime":"2026-11-20T10:00:00Z","Size":3}"#,
            ),
            Some(HashKind::Sha1),
        );
        assert_eq!(details.mod_time.unix_timestamp(), 1_795_168_800);
    }

    #[test]
    fn details_of_a_mega_file_take_its_crc_from_the_metadata() {
        let details = file_details(
            item(
                r#"{"IsDir":false,"Path":"a.jpg","Name":"a.jpg","ModTime":"2026-11-20T10:00:00Z","Size":3,"Metadata":{"mtime":"2024-03-01T08:30:00Z","mega-crc":"EA2AA9532EC37402B1E4D211837D62FE"}}"#,
            ),
            Some(HashKind::Mega),
        );
        assert_eq!(details.mod_time.unix_timestamp(), 1_709_281_800);
        assert_eq!(
            details.hash,
            Some(ContentHash {
                kind: HashKind::Mega,
                value: "ea2aa9532ec37402b1e4d211837d62fe".to_owned()
            })
        );
    }

    #[test]
    fn details_take_the_hash_of_the_backends_kind() {
        let details = file_details(
            item(
                r#"{"IsDir":false,"Path":"a.jpg","Name":"a.jpg","ModTime":"2026-11-20T10:00:00Z","Size":3,"Hashes":{"quickxor":"4A00"}}"#,
            ),
            Some(HashKind::QuickXor),
        );
        assert_eq!(
            details.hash,
            Some(ContentHash {
                kind: HashKind::QuickXor,
                value: "4a00".to_owned()
            })
        );
    }

    #[test]
    fn a_filen_file_without_blake3_gives_its_sha512() {
        let of = |hashes: &str| {
            file_details(
                item(&format!(
                    r#"{{"IsDir":false,"Path":"a.jpg","Name":"a.jpg","ModTime":"2026-11-20T10:00:00Z","Size":3,"Hashes":{hashes}}}"#
                )),
                Some(HashKind::Blake3),
            )
            .hash
            .map(|h| (h.kind, h.value))
        };
        assert_eq!(
            of(r#"{"blake3":"AF13","sha512":"DDAF"}"#),
            Some((HashKind::Blake3, "af13".to_owned()))
        );
        assert_eq!(
            of(r#"{"blake3":"","sha512":"DDAF"}"#),
            Some((HashKind::Sha512, "ddaf".to_owned()))
        );
        assert_eq!(of(r#"{"blake3":"","sha512":""}"#), None);
    }
}
