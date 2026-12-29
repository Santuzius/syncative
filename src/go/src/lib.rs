//! Syncative's combined Go archive — Rust side.
//!
//! Raw bindings live in `ffi` (bindgen-generated at build time from
//! `wrapper.go`'s `//export`s). The crate root also exposes small safe
//! wrappers matching the upstream `librclone` crate's API (initialize,
//! finalize, rpc) so the rest of Syncative can swap its `librclone` dep
//! for this one with no code changes in the rclone path. New surface
//! area (`proton_drive_version` and future native Drive calls) sits
//! alongside.

#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]

pub mod ffi {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

use std::{
    ffi::{CStr, CString},
    os::raw::c_char,
    path::Path,
};

use serde::{Deserialize, Serialize};

/// Initialize the Go runtime, rclone's librclone, and prepare the
/// native Proton client for use. Must be called once at process
/// startup before any other function in this crate.
pub fn initialize() {
    unsafe { ffi::RcloneInitialize() };
}

/// Finalize the Go runtime. Currently triggers a Go GC. Safe to skip
/// at process exit — the OS reclaims everything.
pub fn finalize() {
    unsafe { ffi::RcloneFinalize() };
}

/// Perform a single rclone RPC call. Identical signature to the
/// upstream `librclone::rpc` so existing Syncative code needn't change.
///
/// - `method`: e.g. `operations/list` — see <https://rclone.org/rc/>.
/// - `input`: a serialised JSON object.
/// - returns `Ok(json)` for HTTP 200, otherwise `Err(json)`.
pub fn rpc<S1: Into<String>, S2: Into<String>>(method: S1, input: S2) -> Result<String, String> {
    let mut method_cstr: Vec<c_char> = method
        .into()
        .into_bytes()
        .into_iter()
        .map(|b| b as c_char)
        .collect();
    method_cstr.push(0);
    let mut input_cstr: Vec<c_char> = input
        .into()
        .into_bytes()
        .into_iter()
        .map(|b| b as c_char)
        .collect();
    input_cstr.push(0);

    let result = unsafe { ffi::RcloneRPC(method_cstr.as_mut_ptr(), input_cstr.as_mut_ptr()) };
    let output = unsafe { CStr::from_ptr(result.Output) }
        .to_string_lossy()
        .into_owned();
    unsafe { ffi::RcloneFreeString(result.Output) };
    if result.Status == 200 {
        Ok(output)
    } else {
        Err(output)
    }
}

/// Like [`rpc`], but the call returns early once `cancel` turns `true`: rclone stops retrying and the error starts with "cancelled". Offline, a single Google Drive call otherwise retries for minutes.
pub fn rpc_cancellable(
    method: &str,
    input: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<String, String> {
    let (Ok(method), Ok(input)) = (CString::new(method), CString::new(input)) else {
        return Err(r#"{"error":"invalid RPC input"}"#.to_owned());
    };
    // AtomicBool has the layout of a u8; the Go side only reads it.
    let flag = cancel.as_ptr() as *mut std::os::raw::c_uchar;
    let result = unsafe {
        ffi::RcloneRPCCancellable(
            method.as_ptr() as *mut c_char,
            input.as_ptr() as *mut c_char,
            flag,
        )
    };
    let output = unsafe { CStr::from_ptr(result.Output) }
        .to_string_lossy()
        .into_owned();
    unsafe { ffi::RcloneFreeString(result.Output) };
    if result.Status == 200 {
        Ok(output)
    } else {
        Err(output)
    }
}

/// What [`authorize`] got for a new remote's config.
#[derive(Debug)]
pub struct Authorized {
    /// The token JSON.
    pub token: String,
    /// The other config parameters the backend needs, such as OneDrive's `drive_id` and `drive_type`.
    pub params: std::collections::HashMap<String, String>,
}

/// Run rclone's OAuth flow for the backend `kind` (`drive`, `dropbox`, `onedrive`) in-process, like `rclone authorize`, with the given client ID and secret unless empty. Blocks until the browser has come back to rclone's local web server or [`authorize_cancel`] is called. Instead of opening a browser, rclone leaves the link to [`authorize_url`].
pub fn authorize(kind: &str, client_id: &str, client_secret: &str) -> Result<Authorized, String> {
    #[derive(Deserialize)]
    struct Reply {
        token: Option<String>,
        #[serde(default)]
        params: std::collections::HashMap<String, String>,
        error: Option<String>,
    }
    let (Ok(kind), Ok(id), Ok(secret)) = (
        CString::new(kind),
        CString::new(client_id),
        CString::new(client_secret),
    ) else {
        return Err("invalid client ID or secret".to_owned());
    };
    let reply = unsafe {
        take_string(ffi::SyncativeAuthorize(
            kind.as_ptr() as *mut c_char,
            id.as_ptr() as *mut c_char,
            secret.as_ptr() as *mut c_char,
        ))
    };
    match serde_json::from_str::<Reply>(&reply) {
        Ok(Reply {
            token: Some(token),
            params,
            ..
        }) => Ok(Authorized { token, params }),
        Ok(Reply {
            error: Some(error), ..
        }) => Err(error),
        _ => Err(format!("unexpected reply from rclone: {reply}")),
    }
}

/// The authorization link of the running [`authorize`], once rclone has made it.
pub fn authorize_url() -> Option<String> {
    let url = unsafe { ffi::SyncativeAuthorizeURL() };
    (!url.is_null()).then(|| unsafe { take_string(url) })
}

/// Make a running [`authorize`] return with an error.
pub fn authorize_cancel() {
    unsafe { ffi::SyncativeAuthorizeCancel() };
}

/// Make rclone encrypt its config file with `password` (rclone's own config encryption) and decrypt it on loading. Call before anything reads the config.
pub fn set_config_password(password: &str) -> Result<(), String> {
    let password = CString::new(password).map_err(|_| "invalid password".to_owned())?;
    let err = unsafe { ffi::SyncativeSetConfigPassword(password.as_ptr() as *mut c_char) };
    if err.is_null() {
        Ok(())
    } else {
        Err(unsafe { take_string(err) })
    }
}

/// Load rclone's config file and write it back, encrypted after [`set_config_password`]. A file rclone cannot read stays as it is.
pub fn save_config() -> Result<(), String> {
    let err = unsafe { ffi::SyncativeSaveConfig() };
    if err.is_null() {
        Ok(())
    } else {
        Err(unsafe { take_string(err) })
    }
}

/// Copy a string the Go side allocated, and free it.
unsafe fn take_string(ptr: *mut c_char) -> String {
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { ffi::RcloneFreeString(ptr) };
    text
}

/// One change a remote's change log reported, see [`changes_since`].
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Changed {
    /// From the remote's root.
    pub path: String,
    pub is_dir: bool,
}

/// What [`changes_since`] found.
#[derive(Debug, Default, serde::Deserialize)]
pub struct Changes {
    /// The backend reports changes (the change logs of Google Drive, Dropbox, OneDrive and Proton, Nextcloud's folder ETags); without that the rest is empty.
    pub supported: bool,
    /// `changes` holds everything after the cursor given. False for no cursor or one of an earlier run; `cursor` then starts from now.
    pub known: bool,
    pub cursor: String,
    #[serde(default)]
    pub changes: Option<Vec<Changed>>,
    /// List these folders again, and each subfolder whose change tag changed (Nextcloud).
    #[serde(default)]
    pub folders: Option<Vec<String>>,
    /// The log names items by ID (Proton, OneDrive): `items` replaces `changes`, and `root_id` is the ID of the folder asked about.
    #[serde(default)]
    pub by_id: bool,
    #[serde(default)]
    pub root_id: String,
    #[serde(default)]
    pub items: Option<Vec<ItemChange>>,
}

/// One change of a log by ID, see [`Changes::by_id`]: the item as it is now (`rclone.ItemChange` in src/go/rclone/changes/changes.go).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ItemChange {
    pub id: String,
    pub parent_id: String,
    #[serde(default)]
    pub name: String,
    pub is_dir: bool,
    pub mod_time_unix: i64,
    /// Trashed or deleted, with everything below it.
    pub gone: bool,
}

/// Asks the change log of the rclone remote `remote` (name without colon) what changed after `cursor` (from an earlier call; `""` for none) for the sync folder at `dir`: one request. The first call creates the backend, which may go over the network; setting `cancel` makes it give up.
pub fn changes_since(
    remote: &str,
    dir: &str,
    cursor: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Changes, String> {
    let c_remote = CString::new(remote).map_err(|e| e.to_string())?;
    let c_dir = CString::new(dir).map_err(|e| e.to_string())?;
    let c_cursor = CString::new(cursor).map_err(|e| e.to_string())?;
    let flag = cancel.as_ptr() as *mut std::os::raw::c_uchar;
    let json = unsafe {
        take_string(ffi::RcloneChanges(
            c_remote.as_ptr() as *mut c_char,
            c_dir.as_ptr() as *mut c_char,
            c_cursor.as_ptr() as *mut c_char,
            flag,
        ))
    };
    let reply: serde_json::Value =
        serde_json::from_str(&json).map_err(|e| format!("changes: {e}: {json}"))?;
    if let Some(err) = reply.get("error").and_then(|e| e.as_str()) {
        return Err(err.to_owned());
    }
    serde_json::from_value(reply).map_err(|e| format!("changes: {e}"))
}

/// The change tags (ETags) of a Nextcloud folder, see [`folder_tags`].
#[derive(Debug, Default, serde::Deserialize)]
pub struct FolderTags {
    /// The folder's own.
    pub tag: String,
    /// Those of the folders directly in it, by path; empty for depth 0.
    #[serde(default)]
    pub children: std::collections::HashMap<String, String>,
}

/// The ETag of folder `path` on the WebDAV remote `remote` and, with `depth` 1, those of its subfolders. `Ok(None)` when the remote isn't a Nextcloud remote, whose folders get a new ETag with every change below them.
pub fn folder_tags(
    remote: &str,
    path: &str,
    depth: u8,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Option<FolderTags>, String> {
    let c_remote = CString::new(remote).map_err(|e| e.to_string())?;
    let c_path = CString::new(path).map_err(|e| e.to_string())?;
    let flag = cancel.as_ptr() as *mut std::os::raw::c_uchar;
    let json = unsafe {
        take_string(ffi::RcloneFolderTags(
            c_remote.as_ptr() as *mut c_char,
            c_path.as_ptr() as *mut c_char,
            i32::from(depth),
            flag,
        ))
    };
    let reply: serde_json::Value =
        serde_json::from_str(&json).map_err(|e| format!("folder tags: {e}: {json}"))?;
    match reply.get("error").and_then(|e| e.as_str()) {
        Some(NO_FOLDER_TAGS) => Ok(None),
        Some(err) => Err(err.to_owned()),
        None => serde_json::from_value(reply)
            .map(Some)
            .map_err(|e| format!("folder tags: {e}")),
    }
}

/// `dav.ErrNoFolderTags` in src/go/rclone/dav/tags.go.
const NO_FOLDER_TAGS: &str = "the remote has no folder ETags";

/// Drop the backend kept for `remote`'s change log, e.g. after its config was replaced or deleted.
pub fn forget_remote(remote: &str) {
    if let Ok(c_remote) = CString::new(remote) {
        unsafe { ffi::RcloneForgetRemote(c_remote.as_ptr() as *mut c_char) };
    }
}

/// Read up to `buf.len()` bytes at `offset` of the open network drive file `handle` (from the RPC call `syncative/doc-open`, src/go/rclone/netdrive/documents.go). Returns how many, 0 at the end of the file; `None` on an error.
pub fn doc_read(handle: i64, offset: i64, buf: &mut [u8]) -> Option<usize> {
    let size = i32::try_from(buf.len()).ok()?;
    let n = unsafe { ffi::SyncativeDocRead(handle, offset, buf.as_mut_ptr().cast(), size) };
    usize::try_from(n).ok()
}

/// Write `buf` at `offset` of the open network drive file `handle`. Returns how many bytes; `None` on an error.
pub fn doc_write(handle: i64, offset: i64, buf: &[u8]) -> Option<usize> {
    let size = i32::try_from(buf.len()).ok()?;
    let n = unsafe { ffi::SyncativeDocWrite(handle, offset, buf.as_ptr().cast_mut().cast(), size) };
    usize::try_from(n).ok()
}

/// Smoke ping across the cgo boundary to `go-proton-api`. Constructs
/// a Manager on the Go side and throws it away; no network work. Used
/// during startup to verify the combined Go archive linked correctly.
pub fn proton_drive_version() -> String {
    read_c_string(unsafe { ffi::ProtonDrive_Version() })
}

/// Native ProtonDrive client — safe wrappers around the `ProtonDrive_*`
/// cgo entry points.
pub mod proton {
    use super::{call_json, ffi, invoke_raw};
    use std::path::Path;

    /// Set the app identity Proton sees in `x-pm-appversion`. Call once at startup, before any login or resume.
    pub fn set_app_version(version: &str) -> Result<(), String> {
        invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_SetAppVersion(payload) },
            &serde_json::json!({ "version": version }),
        )?;
        Ok(())
    }

    /// Make the rclone remote `remote` reach Proton through the registered session `uid`, so rclone calls on it use that session. Returns the UID of the session it replaces, which the caller ends with [`logout`] once nothing uses it.
    pub fn bind_remote(uid: &str, remote: &str) -> Result<Option<String>, String> {
        let data = invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_BindRemote(payload) },
            &serde_json::json!({ "uid": uid, "remote": remote }),
        )?;
        Ok(data
            .and_then(|d| d.get("replaced")?.as_str().map(str::to_owned))
            .filter(|uid| !uid.is_empty()))
    }

    /// Undo [`bind_remote`], e.g. when the remote is removed; its session is revoked on Proton's side.
    pub fn unbind_remote(remote: &str) {
        let _ = invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_UnbindRemote(payload) },
            &serde_json::json!({ "remote": remote }),
        );
    }

    /// Close every connection to Proton after a network change: requests cut off by it fail at once instead of waiting for data that never comes, and their retries dial over the new network.
    pub fn reset_connections() {
        unsafe { ffi::ProtonDrive_ResetConnections() };
    }

    /// Credentials required for a fresh login. `mailbox_password` is
    /// only needed for two-password accounts; `two_fa` only for those
    /// with TOTP enabled — when required and missing, `login` returns
    /// `Err` with a descriptive message.
    #[derive(Clone, Debug, Default, serde::Serialize)]
    pub struct LoginParams {
        pub username: String,
        pub password: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub mailbox_password: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub two_fa: String,
        /// Solved human-verification challenge from a previous attempt.
        #[serde(skip_serializing_if = "String::is_empty")]
        pub hv_token: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub hv_methods: Vec<String>,
    }

    /// Prefix of a login error that is really Proton asking for human
    /// verification (CAPTCHA). Mirrors `drive.HVErrorPrefix`.
    const HV_ERROR_PREFIX: &str = "HUMAN_VERIFICATION_REQUIRED ";

    /// A human-verification challenge returned by a login attempt.
    #[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
    pub struct HumanVerification {
        pub token: String,
        #[serde(default)]
        pub methods: Vec<String>,
    }

    impl HumanVerification {
        /// Parse a [`login`] error; `None` for every other error.
        pub fn from_login_error(err: &str) -> Option<Self> {
            serde_json::from_str(err.strip_prefix(HV_ERROR_PREFIX)?).ok()
        }

        /// Page where the user solves the challenge in a normal browser.
        pub fn url(&self) -> String {
            let methods = if self.methods.is_empty() {
                "captcha".to_owned()
            } else {
                self.methods.join(",")
            };
            format!(
                "https://verify.proton.me/?methods={methods}&token={}",
                self.token
            )
        }
    }

    /// Reusable credential — the JSON shape stored on disk and handed
    /// back from `login` / `resume`. `uid` is the session handle used
    /// by subsequent operations.
    #[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
    pub struct ReusableCredential {
        pub uid: String,
        pub access_token: String,
        pub refresh_token: String,
        pub salted_key_pass: String,
    }

    /// Log in to ProtonDrive with username + password (+ optional
    /// TOTP / mailbox password). Returns the reusable credential on
    /// success; error string on failure (bad password, missing 2FA,
    /// transport error, etc.).
    pub fn login(params: &LoginParams) -> Result<ReusableCredential, String> {
        call_json::<_, ReusableCredential>(
            |payload| unsafe { ffi::ProtonDrive_Login(payload) },
            params,
        )
    }

    /// A sign-in the user finishes on Proton's account page, at `url`. The rest is for [`poll_browser_sign_in`]; the key opens the account's key password, so none of it belongs in a log.
    #[derive(Clone, serde::Deserialize, serde::Serialize)]
    pub struct BrowserSignIn {
        pub url: String,
        selector: String,
        key: String,
    }

    /// Begin a sign-in through the browser: Proton's own page asks for the password, the 2FA code and a CAPTCHA, and hands over a session.
    pub fn start_browser_sign_in() -> Result<BrowserSignIn, String> {
        call_json::<_, BrowserSignIn>(
            |payload| unsafe { ffi::ProtonDrive_StartBrowserSignIn(payload) },
            &serde_json::json!({}),
        )
    }

    /// Ask once whether the user has finished `sign_in`. `Ok(None)`: not yet. The credential is registered like one from [`login`].
    pub fn poll_browser_sign_in(
        sign_in: &BrowserSignIn,
    ) -> Result<Option<ReusableCredential>, String> {
        invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_PollBrowserSignIn(payload) },
            sign_in,
        )?
        .map(|data| {
            serde_json::from_value(data).map_err(|e| format!("invalid response shape: {e}"))
        })
        .transpose()
    }

    /// Log out — revokes the session server-side AND drops local state.
    pub fn logout(uid: &str) -> Result<(), String> {
        invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_Logout(payload) },
            &serde_json::json!({ "uid": uid }),
        )?;
        Ok(())
    }

    /// Persist the named session's reusable credential blob to disk.
    /// File is written with 0600 perms (Unix) by the Go side.
    pub fn save_session(uid: &str, path: &Path) -> Result<(), String> {
        invoke_raw(
            |payload| unsafe { ffi::ProtonDrive_SaveSession(payload) },
            &serde_json::json!({
                "uid": uid,
                "path": path.to_string_lossy(),
            }),
        )?;
        Ok(())
    }

    /// Persist the named session's credential blob to `path` only when
    /// the tokens have rotated (via a background refresh) since the
    /// last save. Returns `true` when a fresh blob was written — the
    /// caller then re-stores it in the keyring; `false` means nothing
    /// changed and no file was touched. Cheap to call after every sync
    /// pass.
    pub fn save_session_if_rotated(uid: &str, path: &Path) -> Result<bool, String> {
        #[derive(serde::Deserialize)]
        struct Saved {
            saved: bool,
        }
        let out = call_json::<_, Saved>(
            |payload| unsafe { ffi::ProtonDrive_SaveSessionIfRotated(payload) },
            &serde_json::json!({
                "uid": uid,
                "path": path.to_string_lossy(),
            }),
        )?;
        Ok(out.saved)
    }

    /// A session whose tokens were renewed, and the remotes bound to it.
    #[derive(Clone, Debug, serde::Deserialize)]
    pub struct Rotation {
        pub uid: String,
        #[serde(default)]
        pub remotes: Vec<String>,
    }

    /// Blocks until the tokens of a session were renewed, by whatever call renewed them. Call it in a loop from a thread of its own.
    pub fn next_rotation() -> Result<Rotation, String> {
        call_json::<_, Rotation>(
            |payload| unsafe { ffi::ProtonDrive_NextRotation(payload) },
            &serde_json::json!({}),
        )
    }

    /// Rehydrate a session from a credential blob previously written
    /// by `save_session`. Returns the credential so the caller can
    /// pick up the `uid`.
    pub fn resume_session(path: &Path) -> Result<ReusableCredential, String> {
        call_json::<_, ReusableCredential>(
            |payload| unsafe { ffi::ProtonDrive_ResumeSession(payload) },
            &serde_json::json!({ "path": path.to_string_lossy() }),
        )
    }

    /// Internal: the caller-visible error type for every `ProtonDrive_*`
    /// entry point is just a String, to keep the FFI boundary narrow.
    /// Errors-as-strings leaves room to add structured variants later
    /// without churning the Rust surface.
    ///
    /// (Re-exported Envelope type so downstream users can write their
    /// own FFI wrappers on top of the raw bindings if needed.)
    pub use super::Envelope as RawEnvelope;
    pub use super::call_json as raw_call_json;
    pub use super::invoke_raw as raw_invoke;
}

// ----------------- internal plumbing -----------------

/// The JSON envelope every `ProtonDrive_*` shim returns. `data` is
/// absent on failure; `error` is absent on success.
#[derive(Debug, Deserialize, Serialize)]
pub struct Envelope {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Call a `ProtonDrive_*` shim that takes a JSON payload and returns
/// a JSON envelope — parse the envelope into `T`, returning the
/// server-side error string as `Err` when the shim reports failure.
pub fn call_json<P, T>(
    shim: impl FnOnce(*mut c_char) -> *mut c_char,
    params: &P,
) -> Result<T, String>
where
    P: Serialize,
    T: for<'de> Deserialize<'de>,
{
    let value = invoke_raw(shim, params)?;
    let Some(value) = value else {
        return Err("shim returned OK but no data to deserialise".to_owned());
    };
    serde_json::from_value(value).map_err(|e| format!("invalid response shape: {e}"))
}

/// Call a `ProtonDrive_*` shim and return the raw `data` field of its
/// envelope (Some on success with payload, None on success without).
pub fn invoke_raw<P>(
    shim: impl FnOnce(*mut c_char) -> *mut c_char,
    params: &P,
) -> Result<Option<serde_json::Value>, String>
where
    P: Serialize,
{
    let json = serde_json::to_string(params).map_err(|e| e.to_string())?;
    let c_params = CString::new(json).map_err(|e| e.to_string())?;
    let raw = shim(c_params.as_ptr() as *mut c_char);
    let envelope_json = read_c_string(raw);
    let envelope: Envelope = serde_json::from_str(&envelope_json)
        .map_err(|e| format!("invalid envelope from Go: {e} — body was: {envelope_json}"))?;
    if !envelope.ok {
        return Err(envelope.error);
    }
    Ok(envelope.data)
}

/// Read a `*mut c_char` returned from the Go side and free it via
/// `RcloneFreeString` (which maps to the same allocator Go used to
/// `C.CString` the bytes). Never panics; non-UTF-8 bytes are replaced.
fn read_c_string(raw: *mut c_char) -> String {
    if raw.is_null() {
        return String::new();
    }
    let out = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { ffi::RcloneFreeString(raw) };
    out
}

// `Path` / `Serialize` need to be in scope somewhere or unused-imports
// screams; re-assert here.
#[allow(dead_code)]
fn _path_used_somewhere(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::proton::HumanVerification;

    /// The in-process `rclone authorize` hands over its link and stops on cancel, freeing its port for the next try. Opens no browser and needs no network.
    #[test]
    fn authorize_hands_over_link_and_cancels() {
        super::initialize();
        for _ in 0..2 {
            let flow = std::thread::spawn(|| {
                super::authorize("drive", "id.apps.googleusercontent.com", "secret")
            });
            let url = loop {
                if let Some(url) = super::authorize_url() {
                    break url;
                }
                assert!(
                    !flow.is_finished(),
                    "authorize ended early: {:?}",
                    flow.join()
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            assert!(
                url.starts_with("http://127.0.0.1:53682/auth?state="),
                "{url}"
            );
            while !flow.is_finished() {
                super::authorize_cancel();
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(flow.join().unwrap().is_err());
        }
    }

    #[test]
    fn parses_human_verification_errors() {
        let err = r#"HUMAN_VERIFICATION_REQUIRED {"methods":["captcha"],"token":"abc123"}"#;
        let hv = HumanVerification::from_login_error(err).expect("HV error");
        assert_eq!(hv.token, "abc123");
        assert_eq!(
            hv.url(),
            "https://verify.proton.me/?methods=captcha&token=abc123"
        );
        assert_eq!(
            HumanVerification::from_login_error("422 POST …: Code=2001"),
            None
        );
    }
}
