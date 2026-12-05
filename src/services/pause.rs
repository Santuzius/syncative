//! "Pause all now" and "Resume all now" in the tray and in Android's notification: switch automatic sync off or on for every remote, as the Start / Pause button on a remote's page does for one.

use crate::{domain::ports::Repository, domain::remote::SyncPolicy, engine::Command};

/// Pause (`paused`) or resume every remote, then have the engine and an open window read them again. A pass that is running stops after its current action.
pub async fn set_all_paused(repo: &dyn Repository, paused: bool) -> Result<(), String> {
    let remotes = repo.list_remotes().await.map_err(|e| e.to_string())?;
    for remote in remotes.into_iter().filter(|r| r.policy.enabled == paused) {
        let policy = SyncPolicy {
            enabled: !paused,
            ..remote.policy
        };
        repo.set_policy(remote.id, policy)
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Some(engine) = crate::engine::get() {
        engine.send(Command::RemotesChanged);
    }
    Ok(())
}
