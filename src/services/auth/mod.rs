//! Account-provisioning workflows. Per-backend submodules:
//!
//! - [`dav`] — Nextcloud and ownCloud (URL, username + password; the server's product picks rclone's WebDAV vendor), beta.
//! - [`filen`] — Filen (e-mail + password + optional 2FA code), beta.
//! - [`jottacloud`] — Jottacloud (a personal login token), beta.
//! - [`koofr`] — Koofr (e-mail + app password), beta.
//! - [`local`] — a folder on this device (rclone's `alias`), beta.
//! - [`mega`] — MEGA (e-mail + password + optional 2FA code), beta.
//! - [`oauth`] — Dropbox / Google Drive / OneDrive (rclone's `authorize` flow, run in-process).
//! - [`proton`] — Proton Drive (through the browser, or username + password + optional 2FA; native Go client, no rclone in the path).

pub mod dav;
pub mod filen;
pub mod jottacloud;
pub mod koofr;
pub mod local;
pub mod mega;
pub mod oauth;
pub mod proton;

// Public re-exports so call sites at `crate::services::auth::add_dav_remote` keep working without forcing every caller to spell out the submodule.
pub use dav::{add_dav_remote, reauth_dav_remote, server_vendor};
pub use filen::{add_filen_remote, reauth_filen_remote};
pub use jottacloud::{add_jottacloud_remote, reauth_jottacloud_remote};
pub use koofr::{add_koofr_remote, reauth_koofr_remote};
pub use local::{add_local_remote, change_local_folder, local_folder};
pub use mega::{add_mega_remote, reauth_mega_remote};
pub use oauth::{
    AUTHORIZE_CANCELLED, AuthorizeHandle, OAuthProvider, add_oauth_remote, reauth_oauth_remote,
};
pub use proton::{
    KEYRING_SESSION_MARKER, ProtonSignIn, add_proton_drive_remote,
    forget_session as forget_proton_session, login_params as proton_login_params,
    reauth_proton_drive_remote, remove_stale_tempfiles as remove_stale_proton_tempfiles,
    resume_session_from_keyring as resume_proton_session,
    store_renewed_sessions as store_renewed_proton_sessions,
};
