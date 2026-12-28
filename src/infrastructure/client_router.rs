//! Router that dispatches [`BackendClient`] calls to the appropriate
//! adapter per-remote. Holds a default (rclone-backed) client plus a
//! name-keyed override map that points Proton remotes at a
//! `ProtonClient`, which keeps their session. Sync code keeps talking to
//! `Arc<dyn BackendClient>` — the router is transparent.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::Duration,
};

use crate::domain::{
    ports::{BackendClient, Cancel},
    remote::RemoteUsage,
    sync::{Changes, FileDetails, ListFilter, RemoteItem},
};

pub struct ClientRouter {
    default: Arc<dyn BackendClient>,
    overrides: RwLock<HashMap<String, Arc<dyn BackendClient>>>,
}

impl ClientRouter {
    /// Create a router whose fallback is `default`. No overrides
    /// registered initially — call [`register`] for each native
    /// remote at startup.
    pub fn new(default: Arc<dyn BackendClient>) -> Self {
        Self {
            default,
            overrides: RwLock::new(HashMap::new()),
        }
    }

    /// Register a per-remote override. Subsequent calls with that
    /// `remote` name route to `client` instead of the default.
    /// Replaces any existing override for the same name.
    pub fn register(&self, remote: String, client: Arc<dyn BackendClient>) {
        self.overrides.write().unwrap().insert(remote, client);
    }

    /// Drop an override — future calls with that name fall back to
    /// the default. No-op if the name isn't registered.
    pub fn unregister(&self, remote: &str) {
        self.overrides.write().unwrap().remove(remote);
    }

    /// Resolve which client should handle `remote`. Cheap read-lock
    /// hot path; the override map only mutates at app startup +
    /// add/remove remote.
    fn pick(&self, remote: &str) -> Arc<dyn BackendClient> {
        if let Some(client) = self.overrides.read().unwrap().get(remote) {
            return client.clone();
        }
        self.default.clone()
    }
}

impl BackendClient for ClientRouter {
    fn stat(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<RemoteItem>, String> {
        self.pick(remote).stat(remote, path, cancel)
    }
    fn stat_file(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<RemoteItem>, String> {
        self.pick(remote).stat_file(remote, path, cancel)
    }
    fn list(
        &self,
        remote: &str,
        path: &str,
        recursive: bool,
        filter: ListFilter,
        cancel: &Cancel,
    ) -> Result<Vec<RemoteItem>, String> {
        self.pick(remote)
            .list(remote, path, recursive, filter, cancel)
    }
    fn details(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<FileDetails>, String> {
        self.pick(remote).details(remote, path, cancel)
    }
    fn mkdir(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        self.pick(remote).mkdir(remote, path, cancel)
    }
    fn delete_file(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        self.pick(remote).delete_file(remote, path, cancel)
    }
    fn purge(&self, remote: &str, path: &str, cancel: &Cancel) -> Result<(), String> {
        self.pick(remote).purge(remote, path, cancel)
    }
    fn rename(
        &self,
        remote: &str,
        from: &str,
        to: &str,
        is_dir: bool,
        cancel: &Cancel,
    ) -> Result<(), String> {
        self.pick(remote).rename(remote, from, to, is_dir, cancel)
    }
    fn copy_to_remote(
        &self,
        local_path: &str,
        remote: &str,
        remote_path: &str,
        cancel: &Cancel,
    ) -> Result<(), String> {
        self.pick(remote)
            .copy_to_remote(local_path, remote, remote_path, cancel)
    }
    fn copy_to_local(
        &self,
        local_path: &str,
        remote: &str,
        remote_path: &str,
        cancel: &Cancel,
    ) -> Result<(), String> {
        self.pick(remote)
            .copy_to_local(local_path, remote, remote_path, cancel)
    }
    fn delete_config(&self, remote: &str) -> Result<(), String> {
        self.pick(remote).delete_config(remote)
    }
    fn create_config(&self, payload_json: String) -> Result<(), String> {
        // There's no remote name to route on here; create_config is
        // only called from the rclone-side add-remote flow. Always
        // route to the default (librclone) — native-backend adds
        // bypass this method entirely.
        self.default.create_config(payload_json)
    }
    fn remote_type(&self, remote: &str) -> Result<Option<String>, String> {
        self.pick(remote).remote_type(remote)
    }
    /// Both clients' messages go through the same check.
    fn is_offline(&self, err: &str) -> bool {
        crate::infrastructure::errors::is_offline(err)
    }
    fn needs_reauth(&self, remote: &str) -> bool {
        self.pick(remote).needs_reauth(remote)
    }
    fn uses_shared_oauth_client(&self, remote: &str) -> bool {
        self.pick(remote).uses_shared_oauth_client(remote)
    }
    fn config(&self, remote: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.pick(remote).config(remote)
    }
    fn usage(&self, remote: &str, cancel: &Cancel) -> Result<Option<RemoteUsage>, String> {
        self.pick(remote).usage(remote, cancel)
    }
    fn changes(
        &self,
        remote: &str,
        path: &str,
        cursor: Option<&str>,
        cancel: &Cancel,
    ) -> Result<Changes, String> {
        self.pick(remote).changes(remote, path, cursor, cancel)
    }
    fn full_listing_every(&self, remote: &str) -> Option<Duration> {
        self.pick(remote).full_listing_every(remote)
    }
    fn folder_tags(
        &self,
        remote: &str,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<HashMap<String, String>>, String> {
        self.pick(remote).folder_tags(remote, path, cancel)
    }
}
