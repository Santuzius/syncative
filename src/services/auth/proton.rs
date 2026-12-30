//! Proton Drive remote provisioning: Syncative's own rclone backend (`src/go/proton/rclonefs`), whose config holds the session the sign-in returns. The backend resumes it on first use and writes renewed tokens back.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::json;
use syncative_go::proton::{HumanVerification, LoginParams, ReusableCredential};

use super::oauth::{AUTHORIZE_CANCELLED, AuthorizeHandle};

use crate::{
    domain::{
        ports::{BackendClient, Repository},
        remote::{ProviderKind, RemoteId, SyncPolicy},
    },
    engine::network_drive,
    infrastructure::rclone::client::PROTON_SESSION,
    util,
};

/// How often Syncative asks whether the browser sign-in is finished, and for how long; both as in Proton's own Drive CLI.
const BROWSER_POLL_INTERVAL: Duration = Duration::from_secs(5);
const BROWSER_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How the user signs in to Proton.
pub enum ProtonSignIn {
    /// On Proton's account page in the browser; the UI cancels it and shows its link through the handle.
    Browser(Arc<AuthorizeHandle>),
    /// With the password entered in Syncative. Proton's abuse protection refuses this for some accounts and networks (doc/providers/proton.md).
    Password(LoginParams),
}

impl ProtonSignIn {
    fn run(&self) -> Result<ReusableCredential, String> {
        match self {
            ProtonSignIn::Browser(handle) => sign_in_through_browser(handle),
            ProtonSignIn::Password(params) => syncative_go::proton::login(params),
        }
    }
}

/// Opens Proton's sign-in page and blocks until the user has signed in there, cancels through `handle`, or time runs out.
fn sign_in_through_browser(handle: &AuthorizeHandle) -> Result<ReusableCredential, String> {
    let sign_in = syncative_go::proton::start_browser_sign_in()?;
    if handle.is_cancelled() {
        return Err(AUTHORIZE_CANCELLED.to_owned());
    }
    handle.open(sign_in.url.clone());
    let deadline = Instant::now() + BROWSER_SIGN_IN_TIMEOUT;
    while Instant::now() < deadline {
        let next_poll = Instant::now() + BROWSER_POLL_INTERVAL;
        while Instant::now() < next_poll {
            if handle.is_cancelled() {
                return Err(AUTHORIZE_CANCELLED.to_owned());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let Some(cred) = syncative_go::proton::poll_browser_sign_in(&sign_in)? else {
            continue;
        };
        // Cancelled while the answer was on its way: nobody would use the session.
        if handle.is_cancelled() {
            revoke_session(&session_json(&cred)?);
            return Err(AUTHORIZE_CANCELLED.to_owned());
        }
        return Ok(cred);
    }
    Err("The sign-in in the browser wasn't finished within 10 minutes. Try again.".to_owned())
}

/// Login parameters, carrying a solved human-verification challenge when
/// the previous attempt was answered with one (see [`HumanVerification`]).
pub fn login_params(
    username: &str,
    password: &str,
    mailbox_password: &str,
    totp: &str,
    hv: Option<&HumanVerification>,
) -> LoginParams {
    LoginParams {
        username: username.to_owned(),
        password: password.to_owned(),
        mailbox_password: mailbox_password.to_owned(),
        two_fa: totp.to_owned(),
        hv_token: hv.map(|h| h.token.clone()).unwrap_or_default(),
        hv_methods: hv.map(|h| h.methods.clone()).unwrap_or_default(),
    }
}

/// Proton Drive: through the browser, or with username + password + optional mailbox password (two-password mode) + optional TOTP. Proton may answer a
/// password sign-in with a human-verification request (CAPTCHA); the error then
/// parses as a [`HumanVerification`], and the caller retries with it
/// once the user has solved it in the browser.
///
/// Signs in, creates the rclone config with the session, and inserts the remote.
pub fn add_proton_drive_remote(
    name: &str,
    sign_in: &ProtonSignIn,
    repo: &dyn Repository,
    client: &dyn BackendClient,
) -> Result<RemoteId, String> {
    create(name, &sign_in.run()?, client)?;
    let id = util::await_future(repo.insert_remote(name.to_owned())).map_err(|e| e.to_string())?;

    // Proton Drive rate-limits short polls; ship the provider-specific
    // default interval so the user doesn't have to discover this the
    // hard way.
    let policy = SyncPolicy {
        interval: ProviderKind::ProtonDrive.default_interval(),
        enabled: true,
    };
    let _ = util::await_future(repo.set_policy(id, policy));
    Ok(id)
}

/// Sign in to an existing Proton Drive remote again, e.g. after its session expired: replace its rclone config under the same name and keep the DB row with its folders. The session it replaces is ended once the remote's network drives are unmounted, which still use the backend made for it; the next pass mounts them on the new one.
pub fn reauth_proton_drive_remote(
    name: &str,
    sign_in: &ProtonSignIn,
    client: &dyn BackendClient,
) -> Result<(), String> {
    let cred = sign_in.run()?;
    let replaced = session_of(name, client);
    create(name, &cred, client)?;
    network_drive::unmount_remote(name);
    if let Some(replaced) = replaced {
        revoke_session(&replaced);
    }
    Ok(())
}

/// Create the config of remote `name` with the session `cred`, which is ended again if that fails.
fn create(name: &str, cred: &ReusableCredential, client: &dyn BackendClient) -> Result<(), String> {
    let session = session_json(cred)?;
    client
        .create_config(config_payload(name, &session))
        .inspect_err(|_| revoke_session(&session))
}

fn session_json(cred: &ReusableCredential) -> Result<String, String> {
    serde_json::to_string(cred).map_err(|e| e.to_string())
}

/// The `config/create` request for remote `name` with `session`, a credential as JSON.
fn config_payload(name: &str, session: &str) -> String {
    json!({
        "name": name,
        "parameters": { PROTON_SESSION: session },
        "type": ProviderKind::ProtonDrive.rclone_type(),
        "opt": { "nonInteractive": true },
    })
    .to_string()
}

/// The session in the config of remote `name`, for [`revoke_session`]; `None` for another provider's remote or one that isn't signed in.
pub fn session_of(name: &str, client: &dyn BackendClient) -> Option<String> {
    let config = client.config(name)?;
    let field = |key: &str| config.get(key).and_then(|v| v.as_str());
    if field("type") != Some(ProviderKind::ProtonDrive.rclone_type()) {
        return None;
    }
    field(PROTON_SESSION)
        .filter(|session| !session.is_empty())
        .map(str::to_owned)
}

/// End a session on Proton's side, so it doesn't stay in the account's list of sessions. Best effort: offline it stays there until it expires, and one that expired already can't be ended.
pub fn revoke_session(session: &str) {
    if let Err(err) = syncative_go::proton::revoke(session) {
        eprintln!("syncative: couldn't end a Proton session: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_holds_the_session_as_text() {
        let cred = ReusableCredential {
            uid: "u".to_owned(),
            access_token: "a".to_owned(),
            refresh_token: "r".to_owned(),
            salted_key_pass: "k".to_owned(),
        };
        let session = session_json(&cred).unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&config_payload("P", &session)).unwrap();
        assert_eq!(payload["type"], "native-proton");
        // rclone refuses a value with a line break.
        let text = payload["parameters"]["session"].as_str().unwrap();
        assert!(!text.contains('\n'));
        let back: ReusableCredential = serde_json::from_str(text).unwrap();
        assert_eq!(
            (back.uid, back.refresh_token),
            (cred.uid, cred.refresh_token)
        );
    }
}
