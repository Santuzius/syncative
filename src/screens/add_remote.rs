//! Add-remote flow for every provider Syncative supports:
//!
//! - Nextcloud, ownCloud — URL, username + password
//! - Proton Drive — through the browser, or username + password + optional mailbox password and TOTP
//! - Local folder (beta) — a folder on this device
//! - MEGA (beta) — e-mail + password + optional 2FA code
//! - Filen (beta) — e-mail + password + optional 2FA code
//! - Koofr (beta) — e-mail + app password
//! - Jottacloud (beta) — a personal login token from Jottacloud's web app
//! - Dropbox / Google Drive / OneDrive — OAuth2 via `rclone authorize` (launches the default browser; the user confirms, rclone prints the token, we pass it to config/create)

use iced::{
    Alignment, Element, Length,
    widget::{Space, button, column, container, pick_list, row, text::Shaping, text_input},
};

use std::sync::Arc;

use syncative_go::proton::HumanVerification;

use crate::{
    screens::google_guide,
    services::auth::{AuthorizeHandle, OAuthProvider},
    theme::{self, CAPTION, HEADING, ROW_SPACING, TEXT},
    widgets::{icon::accent_icon, segmented::segmented, text},
};

#[derive(Debug, Clone)]
pub enum Msg {
    NameChanged(String),
    ProviderChanged(ProviderKind),
    UrlChanged(String),
    UserChanged(String),
    PassChanged(String),
    TotpChanged(String),
    MailboxPassChanged(String),
    /// Dropbox: sign in with a client ID of the user's own (`true`) or rclone's app.
    OwnClientChanged(bool),
    ClientIdChanged(String),
    ClientSecretChanged(String),
    FolderChanged(String),
    /// Open the system's folder chooser for a Local folder remote.
    ChooseFolder,
    Submit,
    Cancel,
    /// Switch Proton between signing in through the browser and with the password.
    ToggleProtonPassword,
    /// Re-open the human-verification page in the browser.
    OpenVerification,
    /// Open / copy the link of a running browser sign-in.
    OpenAuthLink,
    CopyAuthLink,
    /// Open or close the guide through creating a Google client ID.
    ToggleGuide,
    /// Show this step of that guide.
    GuideStep(usize),
    /// Open a page of the Google Cloud console the guide leads to.
    OpenLink(&'static str),
    /// Copy a value the guide says to enter.
    Copy(&'static str),
    /// Open the page of Koofr's web app where app passwords are made.
    OpenKoofrAppPasswords,
    /// Open the page of Jottacloud's web app where personal login tokens are made.
    OpenJottacloudLoginToken,
}

/// Syncative's privacy policy, usable as privacy policy link in the Google consent screen's branding.
pub const PRIVACY_POLICY: &str = "https://github.com/Santuzius/syncative/blob/main/PRIVACY.md";

/// The backends the auth code can set up, the same kinds a remote has. The picker offers Proton and Google, which the sync algorithm has been exercised against, and Dropbox, OneDrive, MEGA, Filen, Koofr, Jottacloud, Nextcloud, ownCloud and a local folder as beta features (see [`OFFERED`]).
pub use crate::domain::remote::ProviderKind;

/// What the add-remote dialog needs to know about a provider.
impl ProviderKind {
    pub fn oauth_provider(self) -> Option<OAuthProvider> {
        match self {
            ProviderKind::Dropbox => Some(OAuthProvider::Dropbox),
            ProviderKind::GDrive => Some(OAuthProvider::GDrive),
            ProviderKind::OneDrive => Some(OAuthProvider::OneDrive),
            _ => None,
        }
    }

    /// Nextcloud and ownCloud: the form asks for the server's address, username and password.
    pub fn is_dav(self) -> bool {
        matches!(self, ProviderKind::Nextcloud | ProviderKind::OwnCloud)
    }

    pub fn is_oauth(self) -> bool {
        self.oauth_provider().is_some()
    }

    pub fn is_proton_drive(self) -> bool {
        matches!(self, ProviderKind::ProtonDrive)
    }

    pub fn is_local(self) -> bool {
        matches!(self, ProviderKind::Local)
    }

    pub fn is_mega(self) -> bool {
        matches!(self, ProviderKind::Mega)
    }

    pub fn is_filen(self) -> bool {
        matches!(self, ProviderKind::Filen)
    }

    pub fn is_koofr(self) -> bool {
        matches!(self, ProviderKind::Koofr)
    }

    pub fn is_jottacloud(self) -> bool {
        matches!(self, ProviderKind::Jottacloud)
    }

    /// The name in the window, with the beta mark where it applies.
    pub fn label(self) -> String {
        crate::services::preferences::beta::marked(&self.to_string(), self.is_beta())
    }
}

/// Pick-list wrapper over `ProviderKind`. Kept as a distinct type so future UI annotations (e.g. per-provider glyphs) have a place to live without polluting the core enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProviderOption(ProviderKind);

impl std::fmt::Display for ProviderOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.label())
    }
}

/// Every provider the picker can offer, in its order; the beta ones only with the beta features on.
const OFFERED: [ProviderKind; 11] = [
    ProviderKind::ProtonDrive,
    ProviderKind::GDrive,
    ProviderKind::Dropbox,
    ProviderKind::OneDrive,
    ProviderKind::Mega,
    ProviderKind::Filen,
    ProviderKind::Koofr,
    ProviderKind::Jottacloud,
    ProviderKind::Nextcloud,
    ProviderKind::OwnCloud,
    ProviderKind::Local,
];

/// The providers in the picker; `beta`: the beta features are on.
fn provider_options(beta: bool) -> Vec<ProviderOption> {
    OFFERED
        .into_iter()
        .filter(|kind| beta || !kind.is_beta())
        .map(ProviderOption)
        .collect()
}

/// The beta providers of the picker, as entries of the list of beta features.
pub fn beta_providers() -> impl Iterator<Item = String> {
    OFFERED
        .into_iter()
        .filter(|kind| kind.is_beta())
        .map(|kind| match kind {
            ProviderKind::Local => "Local folder as a remote".to_owned(),
            _ => format!("{kind} integration"),
        })
}

impl std::fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            ProviderKind::Nextcloud => "Nextcloud",
            ProviderKind::OwnCloud => "ownCloud",
            ProviderKind::ProtonDrive => "Proton Drive",
            ProviderKind::Dropbox => "Dropbox",
            ProviderKind::GDrive => "Google Drive",
            ProviderKind::OneDrive => "OneDrive",
            ProviderKind::Local => "Local",
            ProviderKind::Mega => "MEGA",
            ProviderKind::Filen => "Filen",
            ProviderKind::Koofr => "Koofr",
            ProviderKind::Jottacloud => "Jottacloud",
        };
        f.write_str(label)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Draft {
    pub name: String,
    pub provider: Option<ProviderKind>,
    // WebDAV-family:
    pub url: String,
    // WebDAV, Proton Drive, MEGA, Filen, Koofr:
    pub user: String,
    pub pass: String,
    // Proton Drive, MEGA, Filen:
    pub totp: String,
    /// The second password of a Proton account in two-password mode.
    pub mailbox_pass: String,
    // OAuth:
    /// Dropbox: sign in with a client ID of the user's own instead of rclone's app. Google Drive always needs one, OneDrive never offers it.
    pub own_client: bool,
    pub client_id: String,
    pub client_secret: String,
    /// Google Drive: the client ID guide shows, in place of the client ID fields until its last step.
    pub guide_open: bool,
    /// The step of that guide, kept while it is closed.
    pub guide_step: usize,
    // Local folder:
    pub folder: String,

    pub error: Option<String>,
    /// True while `rclone authorize` is running (or the blocking WebDAV validation is in flight). Disables the Submit button and swaps the header for a "please wait" hint.
    pub busy: bool,
    /// When `Some`, the dialog is a reauthentication flow for an existing remote (not a new one). The name and provider are locked, submit reuses the existing DB row + session path instead of inserting a new one.
    pub reauth: bool,
    /// Proton: sign in with the password entered here instead of through the browser.
    pub proton_password: bool,
    /// Pending Proton human-verification challenge (CAPTCHA). Sent along with the next submit once the user has solved it in the browser.
    pub hv: Option<HumanVerification>,
    /// Running browser sign-in, OAuth's or Proton's (cancel handle + authorization link).
    pub oauth: Option<Arc<AuthorizeHandle>>,
    /// The value the user copied last from the client ID guide; its button says so.
    pub copied: Option<&'static str>,
}

impl Draft {
    /// Submit opens the provider's sign-in page in the browser.
    fn signs_in_through_browser(&self) -> bool {
        self.provider
            .is_some_and(|p| p.is_oauth() || (p.is_proton_drive() && !self.proton_password))
    }

    /// The client ID fields of Google Drive show: the guide is closed or has reached its last step, which fills them.
    fn asks_for_google_client(&self) -> bool {
        !self.guide_open || self.guide_step >= google_guide::LAST
    }

    /// Submit is possible: a provider is chosen, nothing is running, and for Google Drive the client ID fields show.
    pub fn can_submit(&self) -> bool {
        !self.busy
            && match self.provider {
                Some(ProviderKind::GDrive) => self.asks_for_google_client(),
                Some(_) => true,
                None => false,
            }
    }

    /// The dialog may be closed: nothing running, or only a browser flow that can be cancelled.
    pub fn can_cancel(&self) -> bool {
        !self.busy || self.oauth.is_some()
    }

    /// Why the entered name can't be submitted, given the names of the existing remotes; `None` when it can. A new remote must not take an existing name: rclone's `config/create` would replace that remote's config.
    pub fn name_error<'a>(&self, existing: impl IntoIterator<Item = &'a str>) -> Option<String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Some("Name is required.".to_owned());
        }
        if !self.reauth && existing.into_iter().any(|n| n == name) {
            return Some(format!(
                "A remote named {name} exists already. Choose another name."
            ));
        }
        None
    }
}

const LABEL_WIDTH: f32 = 110.0;

fn field<'a>(label: &'static str, control: impl Into<Element<'a, Msg>>) -> Element<'a, Msg> {
    row![
        text(label).size(TEXT).width(Length::Fixed(LABEL_WIDTH)),
        control.into()
    ]
    .align_y(Alignment::Center)
    .spacing(ROW_SPACING)
    .into()
}

fn input<'a>(
    placeholder: &'a str,
    value: &'a str,
    on_input: fn(String) -> Msg,
) -> text_input::TextInput<'a, Msg> {
    text_input(placeholder, value)
        .on_input(on_input)
        .on_submit(Msg::Submit)
        .padding(7)
        .size(TEXT)
        .style(theme::input)
}

fn hint<'a>(s: &'a str) -> Element<'a, Msg> {
    text(s).size(TEXT - 1.0).style(theme::muted).into()
}

/// Instruction text the user has to act on — body size and colour.
fn instruction<'a>(s: &'a str) -> Element<'a, Msg> {
    text(s).size(TEXT).into()
}

/// Notice that Syncative isn't the provider's own app, with a blue info marker. Proton's guidelines for third-party Drive clients require this wording.
fn third_party_notice<'a>(company: &str) -> Element<'a, Msg> {
    row![
        accent_icon(icondata::TbInfoCircleOutline, TEXT + 2.0),
        text(format!(
            "This is a third-party application not officially supported by {company}."
        ))
        .size(TEXT),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

/// Notice that the pages in the browser (the provider's sign-in and rclone's closing page) name rclone, not Syncative, because Syncative signs in through rclone's app.
fn rclone_app_notice<'a>() -> Element<'a, Msg> {
    row![
        accent_icon(icondata::TbInfoCircleOutline, TEXT + 2.0),
        text("Syncative signs in through rclone's app, so the pages in your browser name rclone, not Syncative.")
            .size(TEXT),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

/// The dialog card; the app centres it over a dimmed backdrop. `beta`: the beta features are on, which adds their providers to the picker.
pub fn view(draft: &Draft, beta: bool) -> Element<'_, Msg> {
    let changes_folder = draft.reauth && draft.provider.is_some_and(ProviderKind::is_local);
    let heading = text(if changes_folder {
        "Change folder"
    } else if draft.reauth {
        "Sign in again"
    } else {
        "Add remote"
    })
    .size(HEADING + 2.0);

    // In reauth mode the name and provider are fixed (the name keys the DB row + session), so show them as plain text.
    let mut body = column![heading].spacing(12);
    if draft.reauth {
        let provider = draft.provider.map(ProviderKind::label).unwrap_or_default();
        body = body.push(hint(if changes_folder {
            "Choose where this remote's files are now, e.g. after the disk got a new place. Folders, filters and schedule are kept."
        } else {
            "Enter fresh credentials. Folders, filters and schedule are kept — only the sign-in session is replaced."
        }));
        body = body.push(field(
            "Remote",
            text(format!("{} ({provider})", draft.name)).size(TEXT),
        ));
    } else {
        let picker = pick_list(
            provider_options(beta),
            draft.provider.map(ProviderOption),
            |o| Msg::ProviderChanged(o.0),
        )
        .text_shaping(Shaping::Advanced)
        .text_size(TEXT)
        .padding([6, 10])
        .width(Length::Fill)
        .style(theme::pick_list)
        .menu_style(theme::menu)
        .placeholder("Choose a provider");
        body = body.push(field("Provider", picker));
        body = body.push(field(
            "Name",
            input("e.g. ProtonDrive", &draft.name, Msg::NameChanged),
        ));
    }

    match draft.provider {
        Some(p) if p.is_dav() => {
            if p == ProviderKind::OwnCloud && !draft.reauth {
                body = body.push(instruction("For ownCloud Classic and Infinite Scale. Infinite Scale usually takes an app token in place of the password; its admin decides whether app tokens or passwords are allowed."));
            }
            body = body.push(field(
                "URL",
                input("https://cloud.example.org", &draft.url, Msg::UrlChanged),
            ));
            body = body.push(field(
                "Username",
                input("username", &draft.user, Msg::UserChanged),
            ));
            body = body.push(field(
                "Password",
                input("password", &draft.pass, Msg::PassChanged).secure(true),
            ));
        }
        Some(p) if p.is_local() => {
            if !draft.reauth {
                body = body.push(instruction("A folder on this device takes the place of the cloud: an external disk, a network share or just another folder. The folders you sync are chosen inside it."));
            }
            body = body.push(field(
                "Folder",
                row![
                    input(
                        if cfg!(target_os = "android") {
                            "/storage/emulated/0/Backup"
                        } else {
                            "/media/disk/Backup"
                        },
                        &draft.folder,
                        Msg::FolderChanged
                    )
                    .width(Length::Fill),
                    button(text("Choose…").size(TEXT))
                        .padding([6, 14])
                        .style(theme::button_secondary)
                        .on_press_maybe((!draft.busy).then_some(Msg::ChooseFolder)),
                ]
                .spacing(ROW_SPACING)
                .align_y(Alignment::Center),
            ));
        }
        Some(p) if p.is_proton_drive() => {
            body = body.push(third_party_notice("Proton"));
            let switch = |label| {
                button(text(label).size(CAPTION))
                    .padding([5, 12])
                    .style(theme::button_secondary)
                    .on_press_maybe((!draft.busy).then_some(Msg::ToggleProtonPassword))
            };
            if !draft.proton_password {
                body = body.push(instruction(if draft.reauth {
                    "Click Sign in and sign in on Proton's page in your browser. Syncative never sees your password."
                } else {
                    "Click Connect and sign in on Proton's page in your browser. Syncative never sees your password."
                }));
                body = body.push(switch("Enter the password here instead"));
            } else {
                body = body.push(field(
                    "E-mail",
                    input("example@proton.me", &draft.user, Msg::UserChanged),
                ));
                body = body.push(field(
                    "Password",
                    input("password", &draft.pass, Msg::PassChanged).secure(true),
                ));
                body = body.push(field(
                    "Mailbox password",
                    input(
                        "only if the account uses two passwords",
                        &draft.mailbox_pass,
                        Msg::MailboxPassChanged,
                    )
                    .secure(true),
                ));
                body = body.push(field(
                    "2FA code",
                    input(
                        "only if two-factor authentication is on",
                        &draft.totp,
                        Msg::TotpChanged,
                    ),
                ));
                body = body.push(hint(
                    "With 2FA enabled, Proton eventually expires the session and Syncative can't renew it on its own (the code is single-use). You'll then be asked to sign in again.",
                ));
                body = body.push(switch("Sign in through the browser instead"));
            }
        }
        Some(p) if p.is_mega() || p.is_filen() => {
            body = body.push(third_party_notice(if p.is_filen() {
                "Filen"
            } else {
                "MEGA"
            }));
            body = body.push(field(
                "E-mail",
                input(
                    if p.is_filen() {
                        "example@filen.io"
                    } else {
                        "example@mega.nz"
                    },
                    &draft.user,
                    Msg::UserChanged,
                ),
            ));
            body = body.push(field(
                "Password",
                input("password", &draft.pass, Msg::PassChanged).secure(true),
            ));
            body = body.push(field(
                "2FA code",
                input(
                    "only if two-factor authentication is on",
                    &draft.totp,
                    Msg::TotpChanged,
                ),
            ));
        }
        Some(p) if p.is_koofr() => {
            body = body.push(third_party_notice("Koofr"));
            body = body.push(instruction("Koofr needs an app password for Syncative: in Koofr's web app, open Preferences → Password and generate one under App passwords."));
            body = body.push(
                button(text("Create an app password").size(TEXT))
                    .padding([6, 14])
                    .style(theme::button_secondary)
                    .on_press(Msg::OpenKoofrAppPasswords),
            );
            body = body.push(field(
                "E-mail",
                input("example@koofr.net", &draft.user, Msg::UserChanged),
            ));
            body = body.push(field(
                "App password",
                input("app password", &draft.pass, Msg::PassChanged).secure(true),
            ));
        }
        Some(p) if p.is_jottacloud() => {
            body = body.push(third_party_notice("Jottacloud"));
            body = body.push(instruction("Jottacloud signs Syncative in with a personal login token: generate one in the security settings of Jottacloud's web app. Each token works once."));
            body = body.push(
                button(text("Generate a login token").size(TEXT))
                    .padding([6, 14])
                    .style(theme::button_secondary)
                    .on_press(Msg::OpenJottacloudLoginToken),
            );
            body = body.push(field(
                "Personal login token",
                input("login token", &draft.pass, Msg::PassChanged).secure(true),
            ));
        }
        Some(ProviderKind::GDrive) => {
            body = body.push(third_party_notice("Google"));
            if draft.guide_open {
                body = body.push(instruction(
                    "Follow the steps below to create your client ID in the Google Cloud console.",
                ));
                body = body.push(google_guide::view(draft.guide_step, draft.copied));
            } else {
                body = body.push(instruction("Google Drive needs a client ID of your own, which Syncative signs in to Google with. If you don't have one yet, the guide shows you how."));
                body = body.push(
                    button(text("Show the guide").size(TEXT))
                        .padding([6, 14])
                        .style(theme::button_secondary)
                        .on_press_maybe((!draft.busy).then_some(Msg::ToggleGuide)),
                );
            }
            if draft.asks_for_google_client() {
                body = body.push(field(
                    "Client ID",
                    input(
                        "…apps.googleusercontent.com",
                        &draft.client_id,
                        Msg::ClientIdChanged,
                    ),
                ));
                body = body.push(field(
                    "Client secret",
                    input(
                        "client secret",
                        &draft.client_secret,
                        Msg::ClientSecretChanged,
                    )
                    .secure(true),
                ));
                body = body.push(instruction("Then click Connect. Google warns that it hasn't verified the app, because it is your own: click the link to Syncative marked unsafe, then allow access."));
            }
        }
        // rclone's shared app ID only: the sign-in alone, as other OneDrive clients do it.
        Some(ProviderKind::OneDrive) => {
            body = body.push(rclone_app_notice());
            body = body.push(hint(
                "Click Connect and sign in with your Microsoft account in your browser.",
            ));
        }
        Some(p) if p.is_oauth() => {
            body = body.push(field(
                "Sign in with",
                segmented(
                    &[false, true],
                    |own| if own { "Own client ID" } else { "rclone's app" },
                    Some(draft.own_client),
                    Msg::OwnClientChanged,
                ),
            ));
            if draft.own_client {
                body = body.push(field(
                    "Client ID",
                    input("app key", &draft.client_id, Msg::ClientIdChanged),
                ));
                body = body.push(field(
                    "Client secret",
                    input("app secret", &draft.client_secret, Msg::ClientSecretChanged)
                        .secure(true),
                ));
            } else {
                body = body.push(rclone_app_notice());
            }
            body = body.push(hint("Click Connect and grant access in your browser."));
        }
        Some(_) | None => {}
    }

    if draft.proton_password && draft.hv.is_some() && !draft.busy {
        body = body.push(
            container(
                column![
                    text("Proton wants to make sure you're human").size(TEXT),
                    text("1. Solve the CAPTCHA on the page that just opened in your browser.")
                        .size(CAPTION),
                    text(format!(
                        "2. Come back and click {}.",
                        if draft.reauth { "Sign in" } else { "Add" }
                    ))
                    .size(CAPTION),
                    button(text("Open verification page again").size(CAPTION))
                        .padding([5, 12])
                        .style(theme::button_secondary)
                        .on_press(Msg::OpenVerification),
                ]
                .spacing(6),
            )
            .padding([10, 12])
            .width(Length::Fill)
            .style(theme::warning_bar),
        );
    }

    if draft.busy {
        match &draft.oauth {
            Some(handle) => {
                let mut col = column![text("Waiting for you to finish in the browser…").size(TEXT)]
                    .spacing(6);
                // Wrong browser, or none at all? The link works in any browser on this computer.
                if handle.url().is_some() {
                    col = col.push(text(format!("If no browser opened (or the wrong one), open the authorization link in any browser on {}.", crate::util::THIS_DEVICE)).size(CAPTION).style(theme::muted));
                    col = col.push(
                        row![
                            button(text("Copy link").size(CAPTION))
                                .padding([5, 12])
                                .style(theme::button_secondary)
                                .on_press(Msg::CopyAuthLink),
                            button(text("Open again").size(CAPTION))
                                .padding([5, 12])
                                .style(theme::button_secondary)
                                .on_press(Msg::OpenAuthLink),
                        ]
                        .spacing(ROW_SPACING),
                    );
                }
                body = body.push(col);
            }
            None => body = body.push(text("Signing in…").size(CAPTION)),
        }
    }

    if let Some(err) = &draft.error {
        body = body.push(text(err).size(CAPTION).style(theme::danger_text));
    }

    let submit_label = if changes_folder {
        "Save"
    } else if draft.reauth {
        "Sign in"
    } else if draft.signs_in_through_browser() {
        "Connect"
    } else {
        "Add"
    };
    let submit = button(text(submit_label).size(TEXT))
        .padding([6, 16])
        .style(theme::button_primary)
        .on_press_maybe(draft.can_submit().then_some(Msg::Submit));
    let cancel = button(text("Cancel").size(TEXT))
        .padding([6, 16])
        .style(theme::button_secondary)
        .on_press_maybe(draft.can_cancel().then_some(Msg::Cancel));

    body = body.push(Space::new().height(Length::Fixed(4.0)));
    body = body.push(row![Space::new().width(Length::Fill), cancel, submit].spacing(ROW_SPACING));

    container(body)
        .padding(22)
        .max_width(540)
        .style(theme::dialog)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_remote_cannot_take_an_existing_name() {
        let draft = Draft {
            name: " Cloud ".to_owned(),
            ..Draft::default()
        };
        assert!(draft.name_error(["Cloud"]).is_some());
        assert_eq!(draft.name_error(["Other"]), None);

        let blank = Draft {
            name: "  ".to_owned(),
            ..Draft::default()
        };
        assert!(blank.name_error([]).is_some());

        let reauth = Draft {
            name: "Cloud".to_owned(),
            reauth: true,
            ..Draft::default()
        };
        assert_eq!(reauth.name_error(["Cloud"]), None);
    }

    #[test]
    fn google_drive_connects_unless_the_guide_hides_the_fields() {
        let mut draft = Draft {
            provider: Some(ProviderKind::GDrive),
            ..Draft::default()
        };
        assert!(draft.can_submit());
        draft.guide_open = true;
        assert!(!draft.can_submit());
        draft.guide_step = google_guide::LAST;
        assert!(draft.can_submit());
    }
}
