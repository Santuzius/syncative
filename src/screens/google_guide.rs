//! The guide through creating a Google OAuth client of the user's own, shown in the add-remote dialog for Google Drive: one step at a time, each with a button that opens the matching page of the Google Cloud console and copy buttons beside the instructions that say what to enter there. Google has no API that creates such a client, so the user clicks through the console.
//!
//! The console links are the ones Google's own guides use: [create a project](https://developers.google.com/workspace/guides/create-project), [Drive API quickstart](https://developers.google.com/workspace/drive/api/quickstart/python) (enable the API, Branding, Audience, Data Access, Clients).

use iced::{
    Alignment, Element, Length,
    widget::{Space, button, column, container, row, rule, tooltip},
};

use crate::{
    screens::add_remote::{Msg, PRIVACY_POLICY},
    theme::{self, CAPTION, ROW_SPACING, TEXT},
    widgets::{
        icon::{accent_icon, icon},
        text,
    },
};

/// One instruction of a step, with the value it says to enter when there is one to copy: its tooltip and the text.
pub struct Instruction {
    pub text: &'static str,
    pub copy: Option<(&'static str, &'static str)>,
}

/// An instruction with nothing to copy.
const fn plain(text: &'static str) -> Instruction {
    Instruction { text, copy: None }
}

/// An instruction whose value the copy button beside it puts on the clipboard.
const fn copying(text: &'static str, tip: &'static str, value: &'static str) -> Instruction {
    Instruction {
        text,
        copy: Some((tip, value)),
    }
}

/// One step of the guide.
pub struct Step {
    pub title: &'static str,
    /// The console page the step happens on: button label and address.
    pub page: (&'static str, &'static str),
    pub instructions: &'static [Instruction],
}

const APP_NAME: &str = "Syncative";

/// The Drive scope Syncative signs in with: rclone's default, all of the user's Drive files.
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive";

pub const STEPS: &[Step] = &[
    Step {
        title: "Create a project",
        page: (
            "Open Google Cloud",
            "https://console.cloud.google.com/projectcreate",
        ),
        instructions: &[
            plain(
                "Sign in with any Google account. It doesn't have to be the one whose Drive you sync.",
            ),
            plain("If Google asks, accept its terms of service."),
            copying(
                "Enter Syncative as project name and click Create.",
                "Copy “Syncative”",
                APP_NAME,
            ),
        ],
    },
    Step {
        title: "Turn on the Google Drive API",
        page: (
            "Open the Drive API",
            "https://console.cloud.google.com/flows/enableapi?apiid=drive.googleapis.com",
        ),
        instructions: &[plain("Click Next, then Enable.")],
    },
    Step {
        title: "Set up the sign-in screen",
        page: (
            "Open Google Auth Platform",
            "https://console.cloud.google.com/auth/overview",
        ),
        instructions: &[
            plain("Click Get started."),
            copying(
                "App information: enter Syncative as app name and choose your e-mail address as user support email. Click Next.",
                "Copy “Syncative”",
                APP_NAME,
            ),
            plain("Audience: choose External. Click Next."),
            plain("Contact information: enter your e-mail address. Click Next."),
            plain("Agree to Google's user data policy, click Continue, then Create."),
        ],
    },
    Step {
        title: "Add the links Google asks for",
        page: (
            "Open Branding",
            "https://console.cloud.google.com/auth/branding",
        ),
        instructions: &[
            plain(
                "Application home page: your website or social media profile, e.g. https://t.me/YourTelegramName",
            ),
            copying(
                "Application privacy policy link: Syncative's privacy policy.",
                "Copy the privacy policy link",
                PRIVACY_POLICY,
            ),
            plain(
                "Under Authorized domains, Google names the domains of both links as missing: click Add domain for each and enter it, e.g. t.me and github.com.",
            ),
            plain("Click Save at the bottom of the page."),
        ],
    },
    Step {
        title: "Allow access to Google Drive",
        page: (
            "Open Data Access",
            "https://console.cloud.google.com/auth/scopes",
        ),
        instructions: &[
            plain("Click Add or remove scopes."),
            copying(
                "Scroll down to Manually add scopes, paste the scope, click Add to table, then Update.",
                "Copy the scope",
                DRIVE_SCOPE,
            ),
            plain("Click Save at the bottom of the page."),
        ],
    },
    Step {
        title: "Publish the app",
        page: (
            "Open Audience",
            "https://console.cloud.google.com/auth/audience",
        ),
        instructions: &[
            plain(
                "Under Publishing status, click Publish app and confirm. Otherwise Google ends Syncative's access after 7 days.",
            ),
            plain(
                "Google then says the app requires verification. You can ignore that: the app is only for you.",
            ),
            plain("If the button can't be clicked, check that both links of step 4 are saved."),
        ],
    },
    Step {
        title: "Create the client ID",
        page: (
            "Open Clients",
            "https://console.cloud.google.com/auth/clients",
        ),
        instructions: &[
            plain("Click Create client."),
            plain(
                "Application type: Desktop app. Keep the name or enter Syncative, then click Create.",
            ),
            plain(
                "Copy the client ID and the client secret into the fields below before you close Google's dialog: Google doesn't show the secret again.",
            ),
            plain(
                "Keep both in a password manager as well: signing in again later or on another device asks for them.",
            ),
        ],
    },
];

/// The last step: the client ID and secret go into the dialog's fields.
pub const LAST: usize = STEPS.len() - 1;

/// A text with a tooltip above it, as the remote page's buttons have.
fn with_tip<'a>(content: impl Into<Element<'a, Msg>>, tip: &'a str) -> Element<'a, Msg> {
    tooltip(
        content,
        container(text(tip).size(CAPTION))
            .padding([4, 8])
            .style(theme::card),
        tooltip::Position::Top,
    )
    .into()
}

/// The small button that copies `value`, a tick once it was the last value copied.
fn copy_button<'a>(
    tip: &'a str,
    value: &'static str,
    copied: Option<&'static str>,
) -> Element<'a, Msg> {
    let glyph = if copied == Some(value) {
        accent_icon(icondata::TbCheckOutline, TEXT + 2.0)
    } else {
        icon(icondata::TbCopyOutline, TEXT + 2.0)
    };
    with_tip(
        button(glyph)
            .padding(4)
            .style(theme::button_flat)
            .on_press(Msg::Copy(value)),
        tip,
    )
}

/// The card of the guide's `index`th step. `copied`: the value the user copied last, whose button then shows a tick.
pub fn view<'a>(index: usize, copied: Option<&'static str>) -> Element<'a, Msg> {
    let index = index.min(LAST);
    let step = &STEPS[index];

    let mut card = column![
        text(format!("Step {} of {}", index + 1, STEPS.len()))
            .size(CAPTION)
            .style(theme::muted),
        text(step.title).size(TEXT + 1.0),
    ]
    .spacing(6);

    for instruction in step.instructions {
        // The dot stays on the first line of a long instruction; a copy button sits beside the whole text.
        let mut line = row![
            row![
                text("•").size(TEXT),
                text(instruction.text).size(TEXT).width(Length::Fill),
            ]
            .spacing(8)
            .width(Length::Fill),
        ]
        .spacing(8)
        .padding(iced::Padding::default().left(8.0))
        .align_y(Alignment::Center);
        if let Some((tip, value)) = instruction.copy {
            line = line.push(copy_button(tip, value, copied));
        }
        card = card.push(line);
    }

    // The page, and for a browser other than the default one its link to copy, as with the authorization link.
    let (label, url) = step.page;
    let link_copied = copied == Some(url);
    card = card.push(
        row![
            button(text(label).size(TEXT))
                .padding([6, 14])
                .style(theme::button_primary)
                .on_press(Msg::OpenLink(url)),
            button(
                row![
                    if link_copied {
                        accent_icon(icondata::TbCheckOutline, TEXT)
                    } else {
                        icon(icondata::TbCopyOutline, TEXT)
                    },
                    text(if link_copied {
                        "Link copied"
                    } else {
                        "Copy link"
                    })
                    .size(CAPTION),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([6, 8])
            .style(theme::button_flat)
            .on_press(Msg::Copy(url)),
        ]
        .spacing(ROW_SPACING)
        .align_y(Alignment::Center),
    );

    let mut nav = row![].spacing(ROW_SPACING).align_y(Alignment::Center);
    if index > 0 {
        nav = nav.push(
            button(text("Back").size(CAPTION))
                .padding([5, 12])
                .style(theme::button_secondary)
                .on_press(Msg::GuideStep(index - 1)),
        );
    }
    nav = nav.push(Space::new().width(Length::Fill));
    if index < LAST {
        nav = nav.push(
            button(text("I have a client ID").size(CAPTION))
                .padding([5, 8])
                .style(theme::button_flat)
                .on_press(Msg::GuideStep(LAST)),
        );
        nav = nav.push(
            button(text("Next").size(CAPTION))
                .padding([5, 12])
                .style(theme::button_secondary)
                .on_press(Msg::GuideStep(index + 1)),
        );
    }
    card = card.push(rule::horizontal(1).style(theme::separator));
    card = card.push(nav);

    container(card)
        .padding([12, 14])
        .width(Length::Fill)
        .style(theme::card)
        .into()
}
