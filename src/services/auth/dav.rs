//! Nextcloud and ownCloud remote provisioning: rclone's WebDAV backend with the vendor of the server's product, `nextcloud`, `owncloud` (ownCloud Classic) or `infinitescale` (ownCloud Infinite Scale).

use serde_json::json;

use crate::{
    domain::{
        ports::{BackendClient, Repository, cancel_never},
        remote::{INFINITE_SCALE_VENDOR, OWNCLOUD_VENDOR, ProviderKind, RemoteId},
        sync::ListFilter,
    },
    util,
};

/// Add a new Nextcloud or ownCloud remote with WebDAV vendor `vendor` (see [`server_vendor`]): create the rclone config, check that it signs in, insert the DB row, and return the new `RemoteId`. A config that can't sign in is removed again.
pub fn add_dav_remote(
    name: &str,
    vendor: &str,
    url: &str,
    user: &str,
    pass: &str,
    repo: &dyn Repository,
    client: &dyn BackendClient,
) -> Result<RemoteId, String> {
    client.create_config(config_payload(name, vendor, url, user, pass))?;
    if let Err(err) = check_sign_in(name, client) {
        let _ = client.delete_config(name);
        return Err(err);
    }
    util::await_future(repo.insert_remote(name.to_owned())).map_err(|e| e.to_string())
}

/// Sign in to an existing Nextcloud or ownCloud remote again, e.g. one imported without its password: replace its rclone config under the same name and keep the DB row with its folders.
pub fn reauth_dav_remote(
    name: &str,
    vendor: &str,
    url: &str,
    user: &str,
    pass: &str,
    client: &dyn BackendClient,
) -> Result<(), String> {
    // Not needed for the new config, which `config/create` puts in place of the old one by itself.
    let _ = client.delete_config(name);
    client.create_config(config_payload(name, vendor, url, user, pass))?;
    check_sign_in(name, client)
}

/// The WebDAV vendor for the server at `url`, read from its status.php by the Go side (`syncative/server-product`, src/go/rclone/dav/product.go); an error when no server of `kind` answers there.
pub fn server_vendor(kind: ProviderKind, url: &str) -> Result<String, String> {
    let reply = syncative_go::rpc(
        "syncative/server-product",
        json!({ "url": url.trim() }).to_string(),
    )
    .map_err(|reply| {
        let err = serde_json::from_str::<serde_json::Value>(&reply)
            .ok()
            .and_then(|v| v.get("error")?.as_str().map(str::to_owned))
            .unwrap_or(reply);
        format!("Couldn't open the account at this address: {err}")
    })?;
    let reply: serde_json::Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
    let vendor = reply
        .get("vendor")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    vendor_for(kind, vendor).map(str::to_owned)
}

/// Vendor `found` on the server, checked against the provider the form was filled in for.
fn vendor_for(kind: ProviderKind, found: &str) -> Result<&str, String> {
    match (kind, found) {
        (ProviderKind::Nextcloud, "nextcloud") => Ok("nextcloud"),
        (ProviderKind::OwnCloud, OWNCLOUD_VENDOR) => Ok(OWNCLOUD_VENDOR),
        (ProviderKind::OwnCloud, INFINITE_SCALE_VENDOR) => Ok(INFINITE_SCALE_VENDOR),
        (ProviderKind::Nextcloud, _) => {
            Err("This is an ownCloud server: choose ownCloud as the provider.".to_owned())
        }
        (ProviderKind::OwnCloud, "nextcloud") => {
            Err("This is a Nextcloud server: choose Nextcloud as the provider.".to_owned())
        }
        _ => Err(format!("No {kind} server answers at this address.")),
    }
}

/// List the top folder once, so wrong credentials or a wrong address show in the dialog instead of at the first sync.
fn check_sign_in(name: &str, client: &dyn BackendClient) -> Result<(), String> {
    client.list(name, "", false, ListFilter::Dirs, &cancel_never()).map(drop).map_err(|err| {
        if err.contains("401") || err.contains("Unauthorized") {
            "Wrong username or password. With two-factor authentication on, use an app password from the security settings instead; ownCloud Infinite Scale takes an app token, or the password where its admin allows that.".to_owned()
        } else if err.contains("429") {
            "The server refuses sign-ins from this device for now, after too many failed attempts. Try again in a few minutes.".to_owned()
        } else {
            format!("Couldn't open the account at this address: {err}")
        }
    })
}

/// The URL the form takes back from a stored config: the WebDAV path is appended again on saving.
pub fn form_url(stored_url: &str, user: &str) -> String {
    stored_url
        .strip_suffix(&format!("/remote.php/dav/files/{user}"))
        .unwrap_or(stored_url)
        .to_owned()
}

/// The rclone config of a Nextcloud or ownCloud remote: the form takes the server's address, rclone wants the user's WebDAV folder on it, which both products serve at the same path.
fn config_payload(name: &str, vendor: &str, url: &str, user: &str, pass: &str) -> String {
    let webdav_url = format!(
        "{}/remote.php/dav/files/{user}",
        url.trim().trim_end_matches('/')
    );
    json!({
        "name": name,
        "parameters": {
            "url": webdav_url,
            "vendor": vendor,
            "user": user,
            "pass": pass,
        },
        "type": ProviderKind::Nextcloud.rclone_type(),
        "opt": { "obscure": true },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::domain::{
        ports::{BoxFuture, Repository, RepositoryError},
        remote::{Remote, RemoteId, SyncPolicy},
        sync::{
            ListFilter, RemoteItem, SyncDir, SyncDirExclusion, SyncDirExclusionId, SyncDirId,
            SyncItem, SyncItemId,
        },
    };

    #[derive(Default)]
    struct FakeRepo {
        inserted: Mutex<Vec<String>>,
        next_id: Mutex<i32>,
    }

    impl Repository for FakeRepo {
        fn list_remotes(&self) -> BoxFuture<'_, Result<Vec<Remote>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn find_remote(
            &self,
            _id: RemoteId,
        ) -> BoxFuture<'_, Result<Option<Remote>, RepositoryError>> {
            Box::pin(async { Ok(None) })
        }
        fn find_remote_by_name(
            &self,
            _name: &str,
        ) -> BoxFuture<'_, Result<Option<Remote>, RepositoryError>> {
            Box::pin(async { Ok(None) })
        }
        fn insert_remote(&self, name: String) -> BoxFuture<'_, Result<RemoteId, RepositoryError>> {
            let mut inserted = self.inserted.lock().unwrap();
            inserted.push(name);
            let mut next = self.next_id.lock().unwrap();
            *next += 1;
            let id = RemoteId(*next);
            Box::pin(async move { Ok(id) })
        }
        fn insert_native_proton_remote(
            &self,
            name: String,
            _session_path: String,
        ) -> BoxFuture<'_, Result<RemoteId, RepositoryError>> {
            let mut inserted = self.inserted.lock().unwrap();
            inserted.push(name);
            let mut next = self.next_id.lock().unwrap();
            *next += 1;
            let id = RemoteId(*next);
            Box::pin(async move { Ok(id) })
        }
        fn cascade_delete_remote(
            &self,
            _id: RemoteId,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn cascade_delete_sync_dir(
            &self,
            _local: &str,
            _remote: &str,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_policy(
            &self,
            _id: RemoteId,
            _p: SyncPolicy,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_sync_dirs(
            &self,
            _r: RemoteId,
        ) -> BoxFuture<'_, Result<Vec<SyncDir>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn insert_sync_dir(
            &self,
            _r: RemoteId,
            _l: String,
            _rp: String,
            _m: crate::domain::sync::ModeChange,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_sync_dir_mode(
            &self,
            _sd: SyncDirId,
            _m: crate::domain::sync::SyncMode,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_sync_dir_rows_mode(
            &self,
            _sd: SyncDirId,
            _m: crate::domain::sync::SyncMode,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_sync_dir_sync_deletions(
            &self,
            _sd: SyncDirId,
            _on: bool,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_sync_dir_pending(
            &self,
            _sd: SyncDirId,
            _c: Option<crate::domain::sync::ModeChange>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn apply_sync_dir_pending(
            &self,
            _sd: SyncDirId,
            _c: crate::domain::sync::ModeChange,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_sync_items(
            &self,
            _sd: SyncDirId,
        ) -> BoxFuture<'_, Result<Vec<SyncItem>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn find_sync_item_by_paths(
            &self,
            _sd: SyncDirId,
            _l: &str,
            _r: &str,
        ) -> BoxFuture<'_, Result<Option<SyncItem>, RepositoryError>> {
            Box::pin(async { Ok(None) })
        }
        fn insert_sync_item(
            &self,
            _sd: SyncDirId,
            _l: String,
            _r: String,
            _lt: i64,
            _rt: i64,
            _is_dir: bool,
            _remote_id: Option<String>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn update_sync_item_timestamps(
            &self,
            _id: SyncItemId,
            _lt: i64,
            _rt: i64,
            _is_dir: bool,
            _remote_id: Option<String>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn set_remote_meta(
            &self,
            _rows: Vec<(SyncItemId, crate::domain::sync::RemoteMeta)>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn remote_cursor(
            &self,
            _sd: SyncDirId,
        ) -> BoxFuture<'_, Result<Option<crate::domain::sync::RemoteCursor>, RepositoryError>>
        {
            Box::pin(async { Ok(None) })
        }
        fn set_remote_cursor(
            &self,
            _sd: SyncDirId,
            _cursor: Option<crate::domain::sync::RemoteCursor>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn delete_sync_item_by_paths(
            &self,
            _sd: SyncDirId,
            _l: &str,
            _r: &str,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_all_sync_dirs(&self) -> BoxFuture<'_, Result<Vec<SyncDir>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn delete_sync_items_with_local_prefix(
            &self,
            _sd: SyncDirId,
            _prefix: &str,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_exclusions(
            &self,
            _sd: SyncDirId,
        ) -> BoxFuture<'_, Result<Vec<SyncDirExclusion>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn insert_exclusion(
            &self,
            _sd: SyncDirId,
            _remote_path: String,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn delete_exclusion(
            &self,
            _id: SyncDirExclusionId,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_hidden_folders(
            &self,
            _sd: SyncDirId,
        ) -> BoxFuture<'_, Result<Vec<String>, RepositoryError>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn set_hidden_folders(
            &self,
            _sd: SyncDirId,
            _paths: Vec<String>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
        fn list_nested_filters(
            &self,
            _sd: SyncDirId,
        ) -> BoxFuture<
            '_,
            Result<
                std::collections::HashMap<SyncDirId, crate::domain::sync::NestedFilter>,
                RepositoryError,
            >,
        > {
            Box::pin(async { Ok(Default::default()) })
        }
        fn set_nested_filter(
            &self,
            _sd: SyncDirId,
            _nested: SyncDirId,
            _filter: Option<crate::domain::sync::NestedFilter>,
        ) -> BoxFuture<'_, Result<(), RepositoryError>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[derive(Default)]
    struct FakeRclone {
        created: Mutex<Vec<String>>,
    }

    impl crate::domain::ports::BackendClient for FakeRclone {
        fn stat(
            &self,
            _r: &str,
            _p: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<Option<RemoteItem>, String> {
            Ok(None)
        }
        fn list(
            &self,
            _r: &str,
            _p: &str,
            _rec: bool,
            _f: ListFilter,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<Vec<RemoteItem>, String> {
            Ok(vec![])
        }
        fn mkdir(
            &self,
            _r: &str,
            _p: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<(), String> {
            Ok(())
        }
        fn delete_file(
            &self,
            _r: &str,
            _p: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<(), String> {
            Ok(())
        }
        fn purge(
            &self,
            _r: &str,
            _p: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<(), String> {
            Ok(())
        }
        fn copy_to_remote(
            &self,
            _l: &str,
            _r: &str,
            _rp: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<(), String> {
            Ok(())
        }
        fn copy_to_local(
            &self,
            _l: &str,
            _r: &str,
            _rp: &str,
            _c: &crate::domain::ports::Cancel,
        ) -> Result<(), String> {
            Ok(())
        }
        fn delete_config(&self, _r: &str) -> Result<(), String> {
            Ok(())
        }
        fn create_config(&self, payload: String) -> Result<(), String> {
            self.created.lock().unwrap().push(payload);
            Ok(())
        }
        fn remote_type(&self, _r: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn is_offline(&self, _err: &str) -> bool {
            false
        }
    }

    #[test]
    fn nextcloud_reformats_the_url() {
        let repo = FakeRepo::default();
        let client = FakeRclone::default();

        let id = add_dav_remote(
            "Work Nextcloud",
            "nextcloud",
            "https://cloud.example.org/",
            "alex",
            "hunter2",
            &repo,
            &client,
        )
        .unwrap();

        assert_eq!(id.0, 1);
        assert_eq!(
            repo.inserted.lock().unwrap().as_slice(),
            &["Work Nextcloud".to_owned()]
        );
        let created = client.created.lock().unwrap();
        assert_eq!(created.len(), 1);
        assert!(created[0].contains("\"vendor\":\"nextcloud\""));
        assert!(created[0].contains("\"user\":\"alex\""));
        assert!(
            created[0].contains("\"https://cloud.example.org/remote.php/dav/files/alex\""),
            "expected Nextcloud URL to be rewritten, got: {}",
            created[0]
        );
    }

    #[test]
    fn the_server_must_be_the_chosen_product() {
        assert_eq!(
            vendor_for(ProviderKind::OwnCloud, "infinitescale"),
            Ok("infinitescale")
        );
        assert_eq!(
            vendor_for(ProviderKind::OwnCloud, "owncloud"),
            Ok("owncloud")
        );
        assert_eq!(
            vendor_for(ProviderKind::Nextcloud, "nextcloud"),
            Ok("nextcloud")
        );
        assert!(vendor_for(ProviderKind::OwnCloud, "nextcloud").is_err());
        assert!(vendor_for(ProviderKind::Nextcloud, "infinitescale").is_err());
    }
}
