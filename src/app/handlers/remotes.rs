//! Remote-level message handlers: load list, add/reauth, delete, refresh, navigation.

use iced::Task;

use crate::{
    domain::{
        ports::BackendClient,
        remote::{ProviderKind, Remote, RemoteId},
    },
    engine::Command,
    screens::{add_remote, remote_page},
    services::auth,
    util::open_in_browser,
};

use super::super::{Message, SyncativeApp};

impl SyncativeApp {
    /// Handle [`Message::RemotesLoaded`] — refresh the in-memory list.
    pub(in crate::app) fn handle_remotes_loaded(
        &mut self,
        mut remotes: Vec<Remote>,
    ) -> Task<Message> {
        // The settings card and the sign-in dialog tell the provider by it; a failed lookup only loses that.
        self.rclone.fill_provider_kinds(&mut remotes);
        self.remotes = remotes;
        // Keep a remote selected whenever there is one, so the window never opens on an empty pane; (re)load its folders if needed.
        let selected = self
            .selected
            .filter(|id| self.remotes.iter().any(|r| r.id == *id))
            .or_else(|| self.remotes.first().map(|r| r.id));
        let repo = self.repo.clone();
        let all_dirs = Task::perform(
            async move { repo.list_all_sync_dirs().await.unwrap_or_default() },
            Message::AllSyncDirsRefreshed,
        );
        let select = match selected {
            Some(id) if self.selected != Some(id) || !self.sync_dirs.contains_key(&id) => {
                self.handle_remote_selected(id)
            }
            Some(_) => Task::none(),
            None => {
                self.selected = None;
                Task::none()
            }
        };
        Task::batch([all_dirs, select])
    }

    /// Handle [`main_page::Msg::Selected`] — navigate to a remote and kick off two parallel reads (this remote's sync_dirs + the global sync_dirs list for auto-exclusion).
    pub(in crate::app) fn handle_remote_selected(&mut self, id: RemoteId) -> Task<Message> {
        if self.selected != Some(id) {
            // Per-page UI state doesn't carry over to another remote; expanded logs are dropped to free their text buffers.
            self.add_sync_dir_error = None;
            self.exclusion_panel = None;
            self.settings_open = false;
            self.folder_settings = None;
            self.sync_dir_log_content.clear();
        }
        self.selected = Some(id);
        // Show the storage line without waiting for the next pass to finish.
        self.engine.send(Command::Usage(id));
        let repo = self.repo.clone();
        let repo2 = self.repo.clone();
        Task::batch([
            Task::perform(
                async move { repo.list_sync_dirs(id).await.unwrap_or_default() },
                move |sd| Message::SyncDirsLoaded(id, sd),
            ),
            Task::perform(
                async move { repo2.list_all_sync_dirs().await.unwrap_or_default() },
                Message::AllSyncDirsRefreshed,
            ),
        ])
    }

    /// Handle [`main_page::Msg::RefreshAll`] — start a sync pass for every enabled, idle remote.
    pub(in crate::app) fn handle_refresh_all(&mut self) -> Task<Message> {
        self.engine.send(Command::SyncAll);
        Task::none()
    }

    /// Handle [`main_page::Msg::AddRemote`] — open the Add Remote dialog with a fresh draft.
    pub(in crate::app) fn handle_open_add_remote(&mut self) -> Task<Message> {
        self.add_remote_draft = Some(add_remote::Draft::default());
        Task::none()
    }

    /// Handle [`Message::AddRemote`] — drive the add/reauth dialog state machine (form-field updates plus `Submit` dispatching to the appropriate auth flow).
    pub(in crate::app) fn handle_add_remote_msg(&mut self, sub: add_remote::Msg) -> Task<Message> {
        let Some(draft) = self.add_remote_draft.as_mut() else {
            return Task::none();
        };
        match sub {
            add_remote::Msg::NameChanged(s) => draft.name = s,
            add_remote::Msg::ProviderChanged(p) => {
                // Suggest a name (unique among the existing remotes) until the user types their own.
                let suggested = |p: add_remote::ProviderKind| p.to_string().replace(' ', "");
                if draft.name.trim().is_empty()
                    || draft
                        .provider
                        .is_some_and(|old| draft.name.starts_with(&suggested(old)))
                {
                    let base = suggested(p);
                    let taken = |n: &str| self.remotes.iter().any(|r| r.name == n);
                    draft.name = (1..)
                        .map(|i| {
                            if i == 1 {
                                base.clone()
                            } else {
                                format!("{base}{i}")
                            }
                        })
                        .find(|n| !taken(n))
                        .unwrap_or(base);
                }
                draft.provider = Some(p);
            }
            add_remote::Msg::UrlChanged(s) => draft.url = s,
            add_remote::Msg::UserChanged(s) => draft.user = s,
            add_remote::Msg::PassChanged(s) => draft.pass = s,
            add_remote::Msg::TotpChanged(s) => draft.totp = s,
            add_remote::Msg::MailboxPassChanged(s) => draft.mailbox_pass = s,
            add_remote::Msg::OwnClientChanged(own) => {
                draft.own_client = own;
                draft.error = None;
            }
            add_remote::Msg::ClientIdChanged(s) => draft.client_id = s,
            add_remote::Msg::ClientSecretChanged(s) => draft.client_secret = s,
            add_remote::Msg::FolderChanged(s) => {
                draft.folder = s;
                draft.error = None;
            }
            add_remote::Msg::ChooseFolder => {
                return Task::perform(
                    async {
                        tokio::task::spawn_blocking(|| {
                            crate::infrastructure::portal::pick_folder("Choose the folder")
                        })
                        .await
                        .ok()
                        .flatten()
                    },
                    |folder| folder,
                )
                .and_then(|folder| {
                    Task::done(Message::AddRemote(add_remote::Msg::FolderChanged(folder)))
                });
            }
            add_remote::Msg::ToggleProtonPassword => {
                draft.proton_password = !draft.proton_password;
                draft.hv = None;
                draft.error = None;
            }
            add_remote::Msg::OpenVerification => {
                if let Some(hv) = &draft.hv {
                    open_in_browser(&hv.url());
                }
            }
            add_remote::Msg::Cancel => {
                // Stops a pending authorization; its result then arrives as a cancellation and is ignored.
                if let Some(handle) = &draft.oauth {
                    handle.cancel();
                }
                self.add_remote_draft = None;
                return Task::none();
            }
            add_remote::Msg::OpenKoofrAppPasswords => {
                open_in_browser(crate::services::auth::koofr::APP_PASSWORDS)
            }
            add_remote::Msg::OpenJottacloudLoginToken => {
                open_in_browser(crate::services::auth::jottacloud::LOGIN_TOKENS)
            }
            add_remote::Msg::GuideStep(step) => {
                draft.guide_step = step;
                draft.copied = None;
            }
            add_remote::Msg::OpenLink(url) => open_in_browser(url),
            add_remote::Msg::Copy(value) => {
                draft.copied = Some(value);
                return iced::clipboard::write(value.to_owned());
            }
            add_remote::Msg::OpenAuthLink => {
                if let Some(url) = draft.oauth.as_ref().and_then(|h| h.url()) {
                    open_in_browser(&url);
                }
            }
            add_remote::Msg::CopyAuthLink => {
                if let Some(url) = draft.oauth.as_ref().and_then(|h| h.url()) {
                    return iced::clipboard::write(url);
                }
            }
            add_remote::Msg::Submit => {
                // Enter in a text field submits as well, also while a sign-in runs.
                if draft.busy {
                    return Task::none();
                }
                let Some(kind) = draft.provider else {
                    draft.error = Some("Pick a provider first.".to_owned());
                    return Task::none();
                };
                if let Some(error) = draft.name_error(self.remotes.iter().map(|r| r.name.as_str()))
                {
                    draft.error = Some(error);
                    return Task::none();
                }
                let name = draft.name.trim().to_owned();
                let repo = self.repo.clone();
                let rclone = self.rclone.clone();
                draft.error = None;
                // Signing in again keeps the DB row and its folders; only the config or session is replaced. Inserting a new row would make the name ambiguous.
                let existing_id = self.remotes.iter().find(|r| r.name == name).map(|r| r.id);
                let found = move || existing_id.ok_or_else(|| "Remote not found.".to_owned());
                type Job = Box<dyn FnOnce() -> Result<RemoteId, String> + Send>;
                let job: Job = if kind.is_dav() {
                    if draft.url.trim().is_empty() || draft.user.trim().is_empty() {
                        draft.error = Some("URL and username are required.".to_owned());
                        return Task::none();
                    }
                    let (url, user, pass) =
                        (draft.url.clone(), draft.user.clone(), draft.pass.clone());
                    if draft.reauth {
                        Box::new(move || {
                            let vendor = auth::server_vendor(kind, &url)?;
                            auth::reauth_dav_remote(&name, &vendor, &url, &user, &pass, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            let vendor = auth::server_vendor(kind, &url)?;
                            auth::add_dav_remote(
                                &name, &vendor, &url, &user, &pass, &*repo, &*rclone,
                            )
                        })
                    }
                } else if kind.is_local() {
                    let folder = draft.folder.clone();
                    if draft.reauth {
                        Box::new(move || {
                            auth::change_local_folder(&name, &folder, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || auth::add_local_remote(&name, &folder, &*repo, &*rclone))
                    }
                } else if kind.is_filen() {
                    if draft.user.trim().is_empty() || draft.pass.is_empty() {
                        draft.error = Some("E-mail and password are required.".to_owned());
                        return Task::none();
                    }
                    let (email, pass, code) =
                        (draft.user.clone(), draft.pass.clone(), draft.totp.clone());
                    if draft.reauth {
                        Box::new(move || {
                            auth::reauth_filen_remote(&name, &email, &pass, &code, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            auth::add_filen_remote(&name, &email, &pass, &code, &*repo, &*rclone)
                        })
                    }
                } else if kind.is_koofr() {
                    if draft.user.trim().is_empty() || draft.pass.trim().is_empty() {
                        draft.error = Some("E-mail and app password are required.".to_owned());
                        return Task::none();
                    }
                    let (user, pass) = (draft.user.clone(), draft.pass.clone());
                    if draft.reauth {
                        Box::new(move || {
                            auth::reauth_koofr_remote(&name, &user, &pass, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            auth::add_koofr_remote(&name, &user, &pass, &*repo, &*rclone)
                        })
                    }
                } else if kind.is_jottacloud() {
                    if draft.pass.trim().is_empty() {
                        draft.error = Some("A personal login token is required.".to_owned());
                        return Task::none();
                    }
                    let token = draft.pass.clone();
                    if draft.reauth {
                        Box::new(move || {
                            auth::reauth_jottacloud_remote(&name, &token, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            auth::add_jottacloud_remote(&name, &token, &*repo, &*rclone)
                        })
                    }
                } else if kind.is_mega() {
                    if draft.user.trim().is_empty() || draft.pass.is_empty() {
                        draft.error = Some("E-mail and password are required.".to_owned());
                        return Task::none();
                    }
                    let (user, pass, code) =
                        (draft.user.clone(), draft.pass.clone(), draft.totp.clone());
                    if draft.reauth {
                        Box::new(move || {
                            auth::reauth_mega_remote(&name, &user, &pass, &code, &*rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            auth::add_mega_remote(&name, &user, &pass, &code, &*repo, &*rclone)
                        })
                    }
                } else if kind.is_proton_drive() {
                    let sign_in = if draft.proton_password {
                        if draft.user.trim().is_empty() {
                            draft.error = Some("Username is required.".to_owned());
                            return Task::none();
                        }
                        auth::ProtonSignIn::Password(auth::proton_login_params(
                            &draft.user,
                            &draft.pass,
                            &draft.mailbox_pass,
                            &draft.totp,
                            draft.hv.as_ref(),
                        ))
                    } else {
                        let handle = std::sync::Arc::new(auth::AuthorizeHandle::default());
                        draft.oauth = Some(handle.clone());
                        auth::ProtonSignIn::Browser(handle)
                    };
                    if draft.reauth {
                        Box::new(move || {
                            auth::reauth_proton_drive_remote(&name, &sign_in, &rclone)?;
                            found()
                        })
                    } else {
                        Box::new(move || {
                            auth::add_proton_drive_remote(&name, &sign_in, &*repo, &rclone)
                        })
                    }
                } else if let Some(provider) = kind.oauth_provider() {
                    // Without the own client chosen, fields typed in before switching back don't count: an empty ID means rclone's app.
                    let own = kind == ProviderKind::GDrive
                        || (kind == ProviderKind::Dropbox && draft.own_client);
                    let (client_id, client_secret) = if own {
                        (
                            draft.client_id.trim().to_owned(),
                            draft.client_secret.trim().to_owned(),
                        )
                    } else {
                        (String::new(), String::new())
                    };
                    if own && (client_id.is_empty() || client_secret.is_empty()) {
                        draft.error = Some(if kind == ProviderKind::GDrive {
                            "Enter the client ID and the client secret Google showed you."
                                .to_owned()
                        } else {
                            "Enter the client ID and the client secret of your app.".to_owned()
                        });
                        return Task::none();
                    }
                    let handle = std::sync::Arc::new(auth::AuthorizeHandle::default());
                    draft.oauth = Some(handle.clone());
                    let reauth = draft.reauth;
                    Box::new(move || {
                        let client_id = (!client_id.is_empty()).then_some(client_id.as_str());
                        let client_secret =
                            (!client_secret.is_empty()).then_some(client_secret.as_str());
                        if reauth {
                            auth::reauth_oauth_remote(
                                &name,
                                provider,
                                client_id,
                                client_secret,
                                &handle,
                                &*rclone,
                            )?;
                            return found();
                        }
                        auth::add_oauth_remote(
                            &name,
                            provider,
                            client_id,
                            client_secret,
                            &handle,
                            &*repo,
                            &*rclone,
                        )
                    })
                } else {
                    return Task::none();
                };
                draft.busy = true;
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(job)
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                    },
                    Message::AddRemoteResult,
                );
            }
        }
        Task::none()
    }

    /// Handle [`Message::AddRemoteResult(Ok)`] — close the dialog, make sure the remote is enabled, have the engine clear the auth flag and sync it, and reload the remotes list.
    ///
    /// Re-enabling covers remotes that older versions auto-paused on an auth failure: signing in again is the user saying "sync this". The policy is persisted *before* the engine and the list reload so neither can read the stale `enabled = false` back.
    pub(in crate::app) fn handle_add_remote_result_ok(&mut self, id: RemoteId) -> Task<Message> {
        self.add_remote_draft = None;
        self.selected = Some(id);
        let mut reenable_policy: Option<crate::domain::remote::SyncPolicy> = None;
        if let Some(remote) = self.remotes.iter_mut().find(|r| r.id == id)
            && !remote.policy.enabled
        {
            remote.policy.enabled = true;
            reenable_policy = Some(remote.policy.clone());
        }
        let repo = self.repo.clone();
        let engine = self.engine.clone();
        Task::perform(
            async move {
                if let Some(policy) = reenable_policy {
                    let _ = repo.set_policy(id, policy).await;
                }
                engine.send(Command::SignedIn(id));
                repo.list_remotes().await.unwrap_or_default()
            },
            Message::RemotesLoaded,
        )
    }

    /// Handle [`Message::AddRemoteResult(Err)`] — surface the message inside the open draft.
    ///
    /// A human-verification request isn't an error the user can fix in the form: open the challenge in the browser right away and keep it on the draft, so the next submit retries with its token.
    pub(in crate::app) fn handle_add_remote_result_err(&mut self, msg: String) -> Task<Message> {
        if msg == crate::services::auth::AUTHORIZE_CANCELLED {
            return Task::none();
        }
        if let Some(draft) = self.add_remote_draft.as_mut() {
            draft.busy = false;
            draft.oauth = None;
            match syncative_go::proton::HumanVerification::from_login_error(&msg) {
                Some(hv) => {
                    open_in_browser(&hv.url());
                    draft.hv = Some(hv);
                    draft.error = None;
                }
                None => draft.error = Some(msg),
            }
        }
        Task::none()
    }

    /// Handle [`remote_page::Msg::RefreshNow`] — kick a fresh pass (the engine queues it if one is already in flight).
    pub(in crate::app) fn handle_refresh_now(&mut self, id: RemoteId) -> Task<Message> {
        self.engine.send(Command::SyncNow(id));
        Task::none()
    }

    /// Handle [`remote_page::Msg::RequestDeleteRemote`] — open the OK/Cancel dialog. The actual delete is deferred until the user presses OK ([`Message::Remote(remote_page::Msg::ConfirmDelete)`]).
    pub(in crate::app) fn handle_request_delete_remote(
        &mut self,
        id: RemoteId,
        name: String,
    ) -> Task<Message> {
        self.pending_delete = Some(remote_page::PendingDelete::Remote(id, name));
        Task::none()
    }

    /// Handle [`remote_page::Msg::RequestDeleteSyncDir`] — open the OK/Cancel dialog. The actual delete is deferred until the user presses OK ([`Message::Remote(remote_page::Msg::ConfirmDelete)`]).
    pub(in crate::app) fn handle_request_delete_sync_dir(
        &mut self,
        local: String,
        remote: String,
        remote_label: String,
    ) -> Task<Message> {
        self.pending_delete = Some(remote_page::PendingDelete::SyncDir {
            local,
            remote,
            remote_label,
        });
        Task::none()
    }

    /// Handle [`remote_page::Msg::ConfirmDelete`] — execute the pending delete (if any) and clear the dialog state.
    pub(in crate::app) fn handle_confirm_delete(&mut self) -> Task<Message> {
        match self.pending_delete.take() {
            Some(remote_page::PendingDelete::Remote(id, name)) => {
                self.settings_open = false;
                self.handle_delete_remote(id, name)
            }
            Some(remote_page::PendingDelete::SyncDir { local, remote, .. }) => {
                self.handle_delete_sync_dir(local, remote)
            }
            Some(remote_page::PendingDelete::Leftovers {
                sync_dir,
                root,
                relative,
                ..
            }) => self.handle_clean_leftovers(sync_dir, root, relative),
            None => Task::none(),
        }
    }

    /// Handle [`remote_page::Msg::CancelDelete`] — drop the pending delete and close the dialog without acting.
    pub(in crate::app) fn handle_cancel_delete(&mut self) -> Task<Message> {
        self.pending_delete = None;
        Task::none()
    }

    /// Handle [`remote_page::Msg::DeleteRemote`] — drop in-memory state, unregister from the router, kick off the DB cascade and rclone-side delete, then let the engine forget the remote (which stops a running pass) and reload the list.
    pub(in crate::app) fn handle_delete_remote(
        &mut self,
        id: RemoteId,
        name: String,
    ) -> Task<Message> {
        self.selected = None;
        // Links between its folders go with them.
        let gone: Vec<&crate::domain::sync::SyncDir> = self
            .all_known_sync_dirs
            .iter()
            .filter(|d| d.remote_id == id)
            .collect();
        let links = crate::services::nested_link::links_of(&gone, &self.all_known_sync_dirs);
        self.sync_dirs.remove(&id);
        self.sync_dir_drafts.remove(&id);
        self.remotes.retain(|r| r.id != id);
        // Drop any native-proton override so the router stops routing its (now-gone) name to a stale session.
        self.rclone.unregister(&name);
        let repo_blocking = self.repo.clone();
        let repo_after = self.repo.clone();
        let rclone = self.rclone.clone();
        let engine = self.engine.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    crate::services::nested_link::remove_all(&links);
                    if let Err(err) = crate::services::remote_lifecycle::delete_remote(
                        &name,
                        &*repo_blocking,
                        &*rclone,
                    ) {
                        eprintln!("syncative: could not remove '{name}': {err}");
                    }
                })
                .await
                .ok();
                engine.send(Command::Reload);
                repo_after.list_remotes().await.unwrap_or_default()
            },
            Message::RemotesLoaded,
        )
    }

    /// Handle [`remote_page::Msg::Reauthenticate`] — open the Add Remote dialog pre-filled for reauth (name + provider locked, the user enters fresh credentials).
    pub(in crate::app) fn handle_reauthenticate(
        &mut self,
        id: RemoteId,
        name: String,
    ) -> Task<Message> {
        let provider = self
            .remotes
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.provider_kind);
        let mut draft = add_remote::Draft {
            provider,
            // Google Drive: someone signing in again likely has a client ID already; Back leads to the guide.
            guide_step: crate::screens::google_guide::LAST,
            ..Default::default()
        };
        // Nextcloud and ownCloud: where and as whom stay as they were; only the password is asked for again.
        if let Some(config) = self.rclone.config(&name).filter(|c| {
            c.get("type").and_then(|v| v.as_str()) == Some(ProviderKind::Nextcloud.rclone_type())
        }) {
            let field = |key: &str| {
                config
                    .get(key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            draft.user = field("user");
            draft.url = crate::services::auth::dav::form_url(&field("url"), &draft.user);
            draft.provider = ProviderKind::from_rclone_config(
                ProviderKind::Nextcloud.rclone_type(),
                Some(&field("vendor")),
            );
        }
        // MEGA, Filen, Koofr: the account stays; the password (and a fresh 2FA code) are asked for again.
        if let Some(user) = self.rclone.config(&name).and_then(|c| {
            let key = match c.get("type").and_then(|v| v.as_str())? {
                t if t == ProviderKind::Mega.rclone_type() => "user",
                t if t == ProviderKind::Filen.rclone_type() => "email",
                t if t == ProviderKind::Koofr.rclone_type() => "user",
                _ => return None,
            };
            c.get(key).and_then(|v| v.as_str()).map(str::to_owned)
        }) {
            draft.user = user;
        }
        if let Some(folder) = crate::services::auth::local_folder(&*self.rclone, &name) {
            draft.folder = folder;
        }
        // Dropbox: a remote set up with an own client ID signs in with it again; the secret is asked for again.
        if let Some(client_id) = self
            .rclone
            .config(&name)
            .filter(|c| {
                c.get("type").and_then(|v| v.as_str()) == Some(ProviderKind::Dropbox.rclone_type())
            })
            .and_then(|c| {
                c.get("client_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            })
            .filter(|id| !id.is_empty())
        {
            draft.own_client = true;
            draft.client_id = client_id;
        }
        draft.name = name;
        draft.reauth = true;
        self.add_remote_draft = Some(draft);
        Task::none()
    }
}
