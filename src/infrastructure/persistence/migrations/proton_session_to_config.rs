//! Moves the Proton sessions of versions up to 0.31.0 into the rclone config: they kept one keyring entry per remote (`proton-session-<name>`), and the remote's row said `backend = 'native-proton'` instead of rclone's config. Now the session is an option of the remote's config section, like any provider's token.
//!
//! Runs at startup once the database and the rclone config are open. A remote it couldn't move keeps its row as it is and is tried again at the next start. The columns `backend` and `session_path` stay in the table, unused otherwise.

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr, Statement};

use crate::{
    domain::{ports::BackendClient, remote::ProviderKind},
    infrastructure::{
        rclone::{LibrcloneClient, client::PROTON_SESSION},
        secrets,
    },
};

/// What the move needs from outside the database, so the tests can stand in for the keyring and rclone.
trait Store {
    fn old_session(&self, remote: &str) -> Result<Option<String>, String>;
    fn has_config(&self, remote: &str) -> Result<bool, String>;
    fn create_config(&self, payload: String) -> Result<(), String>;
    /// Whether the config is stored for the next start.
    fn config_is_durable(&self) -> bool;
    fn delete_old_session(&self, remote: &str) -> Result<(), String>;
}

struct Keyring<'a>(&'a LibrcloneClient);

/// The keyring entry of a remote's session in versions up to 0.31.0.
pub(super) fn account(remote: &str) -> String {
    format!("proton-session-{remote}")
}

impl Store for Keyring<'_> {
    fn old_session(&self, remote: &str) -> Result<Option<String>, String> {
        secrets::load(&account(remote))
    }
    fn has_config(&self, remote: &str) -> Result<bool, String> {
        Ok(self.0.remote_type(remote)?.is_some())
    }
    fn create_config(&self, payload: String) -> Result<(), String> {
        self.0.create_config(payload)
    }
    fn config_is_durable(&self) -> bool {
        self.0.sync_to_keyring()
    }
    fn delete_old_session(&self, remote: &str) -> Result<(), String> {
        secrets::delete(&account(remote))
    }
}

pub async fn run(db: &DatabaseConnection, client: &LibrcloneClient) {
    move_all(db, &Keyring(client)).await;
}

async fn move_all(db: &DatabaseConnection, store: &impl Store) {
    let remotes = match remotes_to_move(db).await {
        Ok(remotes) => remotes,
        Err(err) => {
            eprintln!("syncative: couldn't look for Proton sessions to move: {err}");
            return;
        }
    };
    for remote in remotes {
        let moved = match move_session(&remote, store) {
            Ok(()) => mark_moved(db, &remote).await.map_err(|e| e.to_string()),
            Err(err) => Err(err),
        };
        match moved {
            Ok(()) => eprintln!(
                "syncative: moved the Proton session of '{remote}' into the rclone config."
            ),
            Err(err) => eprintln!(
                "syncative: couldn't move the Proton session of '{remote}' into the rclone config, trying again at the next start: {err}"
            ),
        }
    }
}

async fn remotes_to_move(db: &DatabaseConnection) -> Result<Vec<String>, DbErr> {
    db.query_all_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        "SELECT name FROM remotes WHERE backend = 'native-proton'".to_owned(),
    ))
    .await?
    .iter()
    .map(|row| row.try_get("", "name"))
    .collect()
}

async fn mark_moved(db: &DatabaseConnection, remote: &str) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Sqlite,
        "UPDATE remotes SET backend = 'rclone', session_path = NULL WHERE name = ?",
        [remote.into()],
    ))
    .await
    .map(|_| ())
}

/// Moves one session. The keyring entry goes last, once the config with the session is stored, so nothing in between loses the sign-in.
fn move_session(remote: &str, store: &impl Store) -> Result<(), String> {
    // A config from an earlier try stays: the session may have renewed its tokens since, and the keyring entry's no longer work.
    if !store.has_config(remote)? {
        // Without a session, e.g. after an import, or with a broken one, the remote waits for a sign-in.
        let session = store
            .old_session(remote)?
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            // On one line, as rclone refuses values with line breaks.
            .map(|session| session.to_string());
        let mut parameters = serde_json::Map::new();
        if let Some(session) = session {
            parameters.insert(PROTON_SESSION.to_owned(), session.into());
        }
        let payload = serde_json::json!({
            "name": remote,
            "type": ProviderKind::ProtonDrive.rclone_type(),
            "parameters": parameters,
            "opt": { "nonInteractive": true },
        });
        store.create_config(payload.to_string())?;
    }
    if !store.config_is_durable() {
        return Err("the keyring didn't take the rclone config".to_owned());
    }
    store.delete_old_session(remote)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        collections::HashMap,
    };

    use sea_orm::Database;
    use serde_json::Value;

    use super::*;
    use crate::infrastructure::persistence::migrations::{Migrator, MigratorTrait};

    #[derive(Default)]
    struct FakeStore {
        old: RefCell<HashMap<String, String>>,
        configs: RefCell<HashMap<String, Value>>,
        keyring_locked: Cell<bool>,
        config_not_stored: Cell<bool>,
    }

    impl Store for FakeStore {
        fn old_session(&self, remote: &str) -> Result<Option<String>, String> {
            if self.keyring_locked.get() {
                return Err("locked".to_owned());
            }
            Ok(self.old.borrow().get(remote).cloned())
        }
        fn has_config(&self, remote: &str) -> Result<bool, String> {
            Ok(self.configs.borrow().contains_key(remote))
        }
        fn create_config(&self, payload: String) -> Result<(), String> {
            let payload: Value = serde_json::from_str(&payload).unwrap();
            let name = payload["name"].as_str().unwrap().to_owned();
            self.configs.borrow_mut().insert(name, payload);
            Ok(())
        }
        fn config_is_durable(&self) -> bool {
            !self.config_not_stored.get()
        }
        fn delete_old_session(&self, remote: &str) -> Result<(), String> {
            self.old.borrow_mut().remove(remote);
            Ok(())
        }
    }

    impl FakeStore {
        fn session(&self, remote: &str) -> Value {
            let configs = self.configs.borrow();
            match configs[remote]["parameters"].get("session") {
                Some(text) => serde_json::from_str(text.as_str().unwrap()).unwrap(),
                None => Value::Null,
            }
        }
    }

    async fn database() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO remotes (name, backend, session_path) VALUES ('Drive', 'rclone', NULL), ('P', 'native-proton', 'keyring'), ('Imported', 'native-proton', 'keyring')",
        )
        .await
        .unwrap();
        db
    }

    /// As versions up to 0.31.0 stored it, over several lines.
    const OLD: &str = "{\n  \"uid\": \"u\",\n  \"access_token\": \"a\",\n  \"refresh_token\": \"r\",\n  \"salted_key_pass\": \"k\"\n}";

    fn store_with_a_session() -> FakeStore {
        let store = FakeStore::default();
        store
            .old
            .borrow_mut()
            .insert("P".to_owned(), OLD.to_owned());
        store
    }

    #[tokio::test]
    async fn a_session_moves_once() {
        let (db, store) = (database().await, store_with_a_session());
        move_all(&db, &store).await;
        assert_eq!(store.session("P")["refresh_token"], "r");
        assert_eq!(store.configs.borrow()["P"]["type"], "native-proton");
        assert!(
            !store.configs.borrow()["P"]["parameters"]["session"]
                .as_str()
                .unwrap()
                .contains('\n')
        );
        assert!(store.old.borrow().is_empty());
        // Never signed in on this device: a config without a session asks for it.
        assert_eq!(store.session("Imported"), Value::Null);
        assert!(!store.configs.borrow().contains_key("Drive"));
        assert!(remotes_to_move(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_locked_keyring_signs_nobody_out() {
        let (db, store) = (database().await, store_with_a_session());
        store.keyring_locked.set(true);
        move_all(&db, &store).await;
        assert!(store.configs.borrow().is_empty());
        assert_eq!(remotes_to_move(&db).await.unwrap().len(), 2);

        store.keyring_locked.set(false);
        move_all(&db, &store).await;
        assert_eq!(store.session("P")["refresh_token"], "r");
    }

    /// The keyring entry stays until the config is stored, and the second try keeps the tokens renewed since the first.
    #[tokio::test]
    async fn a_second_try_keeps_renewed_tokens() {
        let (db, store) = (database().await, store_with_a_session());
        store.config_not_stored.set(true);
        move_all(&db, &store).await;
        assert!(store.old.borrow().contains_key("P"));
        let renewed = OLD.replace("\"r\"", "\"renewed\"");
        store.configs.borrow_mut().get_mut("P").unwrap()["parameters"]["session"] = renewed.into();

        store.config_not_stored.set(false);
        move_all(&db, &store).await;
        assert_eq!(store.session("P")["refresh_token"], "renewed");
        assert!(store.old.borrow().is_empty());
        assert!(remotes_to_move(&db).await.unwrap().is_empty());
    }
}
