//! Jottacloud remote provisioning: rclone's Jottacloud backend, signed in with a personal login token made in Jottacloud's web app. Creating the config runs the backend's token step, which trades the single-use token for OAuth tokens kept in the config; the remote uses the default device and mountpoint (Jotta/Archive, the web app's Archive section).

use serde_json::json;

use crate::{
    domain::{
        ports::{BackendClient, Repository, cancel_never},
        remote::{ProviderKind, RemoteId},
        sync::ListFilter,
    },
    util,
};

/// Where Jottacloud's web app makes personal login tokens (rclone's documentation names this page).
pub const LOGIN_TOKENS: &str = "https://www.jottacloud.com/web/secure";

/// Add a new Jottacloud remote: create the rclone config, which signs in, check that it lists, insert the DB row, and return the new `RemoteId`. A config that can't sign in is removed again.
pub fn add_jottacloud_remote(
    name: &str,
    token: &str,
    repo: &dyn Repository,
    client: &dyn BackendClient,
) -> Result<RemoteId, String> {
    if let Err(err) = create(name, token, client) {
        let _ = client.delete_config(name);
        return Err(err);
    }
    util::await_future(repo.insert_remote(name.to_owned())).map_err(|e| e.to_string())
}

/// Sign in to an existing Jottacloud remote again with a new login token, e.g. after Syncative was logged out in the web app: replace its rclone config under the same name and keep the DB row with its folders.
pub fn reauth_jottacloud_remote(
    name: &str,
    token: &str,
    client: &dyn BackendClient,
) -> Result<(), String> {
    let _ = client.delete_config(name);
    create(name, token, client)
}

fn create(name: &str, token: &str, client: &dyn BackendClient) -> Result<(), String> {
    client
        .create_config(config_payload(name, token))
        .map_err(|err| sign_in_error(&err))?;
    // List the top folder once, so a config that signed in but can't reach the files shows in the dialog instead of at the first sync.
    client
        .list(name, "", false, ListFilter::Dirs, &cancel_never())
        .map(drop)
        .map_err(|err| sign_in_error(&err))
}

/// What the dialog says for rclone's error `err` at sign-in: the token step fails to decode a text that isn't a login token, and the token endpoint answers `invalid_grant` for a used or expired one.
fn sign_in_error(err: &str) -> String {
    if err.contains("illegal base64") || err.contains("invalid character") {
        "This isn't a personal login token: copy the whole token from Jottacloud's web app."
            .to_owned()
    } else if err.contains("invalid_grant") {
        "This login token was used already or has expired: generate a new one.".to_owned()
    } else {
        format!("Couldn't sign in to Jottacloud: {err}")
    }
}

/// The config, with the backend's token step run at once: its state `standard_token` takes the login token as the answer; `configVersion` is what the state before it would set.
fn config_payload(name: &str, token: &str) -> String {
    json!({
        "name": name,
        "parameters": {
            "configVersion": "1",
        },
        "type": ProviderKind::Jottacloud.rclone_type(),
        "opt": {
            "nonInteractive": true,
            "state": "standard_token",
            "result": token.trim(),
        },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_runs_the_token_step_with_the_token() {
        let payload: serde_json::Value =
            serde_json::from_str(&config_payload("J", " abc ")).unwrap();
        assert_eq!(payload["type"], "jottacloud");
        assert_eq!(payload["parameters"]["configVersion"], "1");
        assert_eq!(payload["opt"]["state"], "standard_token");
        assert_eq!(payload["opt"]["result"], "abc");
    }

    #[test]
    fn sign_in_errors_say_what_to_do() {
        assert!(
            sign_in_error("failed to get oauth token: illegal base64 data at input byte 3")
                .starts_with("This isn't")
        );
        assert!(sign_in_error("… invalid_grant …").contains("generate a new one"));
        assert!(sign_in_error("timeout").ends_with("timeout"));
    }
}
