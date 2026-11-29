//! Koofr remote provisioning: rclone's Koofr backend, signed in with the account's e-mail and an app password made in Koofr's web app; Koofr doesn't let other apps use the account password.

use serde_json::json;

use crate::{
    domain::{
        ports::{BackendClient, Repository, cancel_never},
        remote::{ProviderKind, RemoteId},
        sync::ListFilter,
    },
    util,
};

/// Where Koofr's web app makes app passwords (Preferences → Password → App passwords).
pub const APP_PASSWORDS: &str = "https://app.koofr.net/app/admin/preferences/password";

/// Add a new Koofr remote: create the rclone config, check that it signs in, insert the DB row, and return the new `RemoteId`. A config that can't sign in is removed again.
pub fn add_koofr_remote(
    name: &str,
    user: &str,
    pass: &str,
    repo: &dyn Repository,
    client: &dyn BackendClient,
) -> Result<RemoteId, String> {
    client.create_config(config_payload(name, user, pass))?;
    if let Err(err) = check_sign_in(name, client) {
        let _ = client.delete_config(name);
        return Err(err);
    }
    util::await_future(repo.insert_remote(name.to_owned())).map_err(|e| e.to_string())
}

/// Sign in to an existing Koofr remote again, e.g. after its app password was revoked: replace its rclone config under the same name and keep the DB row with its folders.
pub fn reauth_koofr_remote(
    name: &str,
    user: &str,
    pass: &str,
    client: &dyn BackendClient,
) -> Result<(), String> {
    let _ = client.delete_config(name);
    client.create_config(config_payload(name, user, pass))?;
    check_sign_in(name, client)
}

/// List the top folder once, so wrong credentials show in the dialog instead of at the first sync.
fn check_sign_in(name: &str, client: &dyn BackendClient) -> Result<(), String> {
    client
        .list(name, "", false, ListFilter::Dirs, &cancel_never())
        .map(drop)
        .map_err(|err| sign_in_error(&err))
}

/// What the dialog says for rclone's error `err` at sign-in, from go-httpclient's error text.
fn sign_in_error(err: &str) -> String {
    if err.contains("Got 401") {
        "Wrong e-mail address or app password. The password of the Koofr account itself doesn't work here.".to_owned()
    } else {
        format!("Couldn't sign in to Koofr: {err}")
    }
}

fn config_payload(name: &str, user: &str, pass: &str) -> String {
    json!({
        "name": name,
        "parameters": {
            "provider": "koofr",
            "user": user.trim(),
            "password": pass.trim(),
        },
        "type": ProviderKind::Koofr.rclone_type(),
        "opt": { "obscure": true },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_names_the_provider_and_obscures_the_password() {
        let payload: serde_json::Value =
            serde_json::from_str(&config_payload("K", " a@b.c ", "pw")).unwrap();
        assert_eq!(payload["type"], "koofr");
        assert_eq!(payload["parameters"]["provider"], "koofr");
        assert_eq!(payload["parameters"]["user"], "a@b.c");
        assert_eq!(payload["parameters"]["password"], "pw");
        assert_eq!(payload["opt"]["obscure"], true);
    }

    #[test]
    fn sign_in_errors_say_what_to_do() {
        assert!(
            sign_in_error("Invalid response status! Got 401, expected 200; headers: …")
                .starts_with("Wrong")
        );
        assert!(sign_in_error("timeout").ends_with("timeout"));
    }
}
