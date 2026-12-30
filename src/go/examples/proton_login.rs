//! Live Proton login, then a listing of the drive's root through rclone.
//!
//! Reads credentials from env vars — keeps them out of shell history
//! and argv — then exercises: login → a remote with the session in an
//! rclone config in memory → list the root through it → revoke. For changing the drive, see
//! `cmd/protonctl`.
//!
//!     PROTON_USERNAME=alice@proton.me \
//!     PROTON_PASSWORD='…' \
//!     PROTON_TOTP=123456 \            # optional
//!     PROTON_MAILBOX_PASSWORD='…' \   # optional, two-password mode only
//!     nix-shell --run "cargo run --manifest-path src/go/Cargo.toml \
//!         --example proton_login"
//!
//! On success you should see a UID, the root's listing and a clean
//! revoke line. Any error surfaces as an `Err(...)` from Rust — Go side can't crash the
//! process across the FFI boundary.

use std::env;

use syncative_go::{self as native, proton};

fn main() {
    // One-time Go runtime + rclone/native init.
    native::initialize();
    eprintln!("identity: {}", native::proton_drive_version());

    let params = proton::LoginParams {
        username: require("PROTON_USERNAME"),
        password: require("PROTON_PASSWORD"),
        two_fa: env::var("PROTON_TOTP").unwrap_or_default(),
        mailbox_password: env::var("PROTON_MAILBOX_PASSWORD").unwrap_or_default(),
        ..Default::default()
    };

    eprintln!("logging in as {}…", mask(&params.username));
    let cred = match proton::login(&params) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("login failed: {err}");
            std::process::exit(1);
        }
    };
    eprintln!("  login OK — uid={}", cred.uid);

    // A config in memory only: the session must not end up in the user's own rclone config.
    let run = |method: &str, input: serde_json::Value| native::rpc(method, input.to_string());
    let listing = run("config/setpath", serde_json::json!({ "path": "" }))
        .and_then(|_| {
            run(
                "config/create",
                serde_json::json!({
                    "name": "smoke",
                    "type": "native-proton",
                    "parameters": { "session": serde_json::to_string(&cred).unwrap() },
                    "opt": { "nonInteractive": true },
                }),
            )
        })
        // The backend resumes the session, the way the sync reaches it.
        .and_then(|_| {
            run(
                "operations/list",
                serde_json::json!({ "fs": "smoke:", "remote": "" }),
            )
        });
    match listing {
        Ok(listing) => eprintln!("  root listing: {listing}"),
        Err(err) => eprintln!("  listing failed: {err}"),
    }

    // The session with the tokens the backend may have renewed.
    let session = run("config/get", serde_json::json!({ "name": "smoke" }))
        .ok()
        .and_then(|config| serde_json::from_str::<serde_json::Value>(&config).ok())
        .and_then(|config| config["session"].as_str().map(str::to_owned));
    match session.map(|session| proton::revoke(&session)) {
        Some(Ok(())) => eprintln!("  revoke OK"),
        other => eprintln!("  revoke returned: {other:?}"),
    }
    eprintln!("done.");
}

fn require(var: &str) -> String {
    match env::var(var) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("{var} is required (export it before running)");
            std::process::exit(2);
        }
    }
}

/// Redact all but the first character and the domain so the log shows
/// enough to identify the account while keeping the full email out of
/// terminal history.
fn mask(username: &str) -> String {
    let (local, at, domain) = match username.find('@') {
        Some(i) => (&username[..i], "@", &username[i + 1..]),
        None => (username, "", ""),
    };
    let first = local.chars().next().unwrap_or('?');
    format!("{first}***{at}{domain}")
}
