//! Filen remote provisioning: rclone's Filen backend from Syncative's fork, signed in with e-mail, password and, where the account uses it, a 2FA code. Creating the config runs the backend's login step, which saves the API key it gets; later runs sign in with that key and the password, so the code is needed only here.

use serde_json::json;

use crate::{
    domain::{
        ports::{BackendClient, Repository, cancel_never},
        remote::{ProviderKind, RemoteId},
        sync::ListFilter,
    },
    util,
};

/// Add a new Filen remote: create the rclone config, which signs in, check that it lists, insert the DB row, and return the new `RemoteId`. A config that can't sign in is removed again.
pub fn add_filen_remote(
    name: &str,
    email: &str,
    pass: &str,
    code: &str,
    repo: &dyn Repository,
    client: &dyn BackendClient,
) -> Result<RemoteId, String> {
    if let Err(err) = create(name, email, pass, code, client) {
        let _ = client.delete_config(name);
        return Err(err);
    }
    util::await_future(repo.insert_remote(name.to_owned())).map_err(|e| e.to_string())
}

/// Sign in to an existing Filen remote again (e.g. after a password change): replace its rclone config under the same name and keep the DB row with its folders.
pub fn reauth_filen_remote(
    name: &str,
    email: &str,
    pass: &str,
    code: &str,
    client: &dyn BackendClient,
) -> Result<(), String> {
    let _ = client.delete_config(name);
    create(name, email, pass, code, client)
}

fn create(
    name: &str,
    email: &str,
    pass: &str,
    code: &str,
    client: &dyn BackendClient,
) -> Result<(), String> {
    client
        .create_config(config_payload(name, email, pass, code))
        .map_err(|err| sign_in_error(&err))?;
    // List the top folder once, so a config that signed in but can't decrypt shows in the dialog instead of at the first sync.
    client
        .list(name, "", false, ListFilter::Dirs, &cancel_never())
        .map(drop)
        .map_err(|err| sign_in_error(&err))
}

/// What the dialog says for rclone's error `err` at sign-in, from the Filen API's error codes.
fn sign_in_error(err: &str) -> String {
    if err.contains("enter_2fa") {
        "This account uses two-factor authentication: enter the current code from your authenticator app.".to_owned()
    } else if err.contains("wrong_2fa") {
        "Wrong 2FA code.".to_owned()
    } else if err.contains("email_or_password_wrong") {
        "Wrong e-mail address or password.".to_owned()
    } else {
        format!("Couldn't sign in to Filen: {err}")
    }
}

/// The config, with the backend's login step run at once: its state `login` signs in with the code as the answer and saves the API key.
fn config_payload(name: &str, email: &str, pass: &str, code: &str) -> String {
    json!({
        "name": name,
        "parameters": {
            "email": email.trim(),
            "password": pass,
        },
        "type": ProviderKind::Filen.rclone_type(),
        "opt": {
            "obscure": true,
            "nonInteractive": true,
            "state": "login",
            "result": code.trim(),
        },
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_runs_the_login_step_with_the_code() {
        let payload: serde_json::Value =
            serde_json::from_str(&config_payload("F", " a@b.c ", "pw", " 123456 ")).unwrap();
        assert_eq!(payload["type"], "filen");
        assert_eq!(payload["parameters"]["email"], "a@b.c");
        assert_eq!(payload["opt"]["state"], "login");
        assert_eq!(payload["opt"]["result"], "123456");
        assert_eq!(payload["opt"]["obscure"], true);
    }

    #[test]
    fn sign_in_errors_say_what_to_do() {
        assert!(
            sign_in_error("login failed: response error: Please enter your 2FA code enter_2fa")
                .contains("two-factor")
        );
        assert!(
            sign_in_error(
                "response error: Invalid email address or password email_or_password_wrong"
            )
            .starts_with("Wrong e-mail")
        );
        assert!(sign_in_error("timeout").ends_with("timeout"));
    }
}
