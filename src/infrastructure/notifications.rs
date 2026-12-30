//! Desktop and Android notifications.

/// Tell the user that `remote_name` waits for a new sign-in. Best effort: the remote page's banner and button are the place to sign in again; the notification nudges someone whose window is closed.
///
/// Sent from a detached thread: at autostart the notification daemon may not be up yet, and a blocking D-Bus activation would hold up the caller for the call's timeout.
pub fn sign_in_needed(remote_name: &str) {
    let remote_name = remote_name.to_owned();
    std::thread::spawn(move || show_sign_in_needed(&remote_name));
}

#[cfg(target_os = "android")]
fn show_sign_in_needed(remote_name: &str) {
    super::android::notify(
        "Sign-in needed",
        &format!("Syncing '{remote_name}' is on hold. Open Syncative and tap Sign in again."),
    );
}

#[cfg(not(target_os = "android"))]
fn show_sign_in_needed(remote_name: &str) {
    let mut notification = notify_rust::Notification::new();
    notification
        .summary("Syncative: sign-in needed")
        .body(&format!(
            "Syncing '{remote_name}' is on hold. Open Syncative and click Sign in again.",
        ))
        .appname("Syncative");
    if let Some(icon) = crate::branding::icon_file_path() {
        notification.icon(icon);
    }
    let _ = notification.show();
}
