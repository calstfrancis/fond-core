//! The GitHub token, kept once for the whole suite.
//!
//! It lives in the system keyring (the Secret Service) under [`SERVICE`]. Each Flatpak
//! that talks to `org.freedesktop.secrets` sees the same default collection, so every
//! Fond app reads the same entry: sign in once, signed in everywhere.
//!
//! Before this, each app kept its own entry under its app ID. [`load`] still finds one
//! of those when the shared entry is missing and copies it across, so nobody has to sign
//! in again after updating. [`sign_out`] removes the shared entry and the old ones,
//! otherwise an old entry would quietly sign the person back in.
//!
//! The token is also remembered for the rest of the session, for one case: a keyring
//! that can't store anything (none running, or it refuses). Then the sign-in still works
//! until the app closes instead of failing straight after the person approved it.
//!
//! Every call may block on D-Bus. Never call these on the GTK main thread.

use std::sync::{Mutex, MutexGuard};

/// The keyring service every Fond app shares.
pub const SERVICE: &str = "io.github.calstfrancis.Fond";

/// Where each app kept its token before the shared entry existed.
pub const OLD_SERVICES: [&str; 3] = [
    "io.github.calstfrancis.Kartoteka",
    "io.github.calstfrancis.Zerkalo",
    "io.github.calstfrancis.Sputnik",
];

const USERNAME: &str = "github_token";

/// The keyring couldn't be used (locked, no Secret Service running, it refused). Not the
/// same as "not signed in", so it shouldn't send anyone through sign-in again.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the system keyring didn't answer ({detail})")]
pub struct StoreError {
    /// The keyring's own words, for whoever wants the detail.
    pub detail: String,
}

/// Where tokens are kept: the system keyring, or a map in tests.
trait Store {
    fn get(&self, service: &str) -> Result<Option<String>, StoreError>;
    fn set(&self, service: &str, token: &str) -> Result<(), StoreError>;
    fn delete(&self, service: &str) -> Result<(), StoreError>;
}

struct Keyring;

fn trouble(e: keyring::Error) -> StoreError {
    StoreError {
        detail: e.to_string(),
    }
}

impl Store for Keyring {
    fn get(&self, service: &str) -> Result<Option<String>, StoreError> {
        match keyring::Entry::new(service, USERNAME).and_then(|e| e.get_password()) {
            Ok(token) if !token.is_empty() => Ok(Some(token)),
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(trouble(e)),
        }
    }

    fn set(&self, service: &str, token: &str) -> Result<(), StoreError> {
        keyring::Entry::new(service, USERNAME)
            .and_then(|e| e.set_password(token))
            .map_err(trouble)
    }

    fn delete(&self, service: &str) -> Result<(), StoreError> {
        match keyring::Entry::new(service, USERNAME).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(trouble(e)),
        }
    }
}

/// The session's copy, and whether the keyring holds it too.
#[derive(Debug, Clone, Default)]
struct Session {
    token: Option<String>,
    stored: bool,
}

static SESSION: Mutex<Session> = Mutex::new(Session {
    token: None,
    stored: false,
});

fn session() -> MutexGuard<'static, Session> {
    SESSION.lock().unwrap_or_else(|p| p.into_inner())
}

fn load_from(store: &dyn Store, session: &mut Session) -> Result<Option<String>, StoreError> {
    let found = match store.get(SERVICE) {
        Ok(Some(token)) => Some(token),
        Ok(None) => {
            // Pick up a token an older app version kept under its own name.
            let mut old = None;
            for service in OLD_SERVICES {
                if let Ok(Some(token)) = store.get(service) {
                    old = Some(token);
                    break;
                }
            }
            if let Some(token) = &old {
                let _ = store.set(SERVICE, token);
            }
            old
        }
        Err(e) => {
            // The keyring can't be read: go on with what this session already knows.
            return match &session.token {
                Some(token) => Ok(Some(token.clone())),
                None => Err(e),
            };
        }
    };
    match found {
        Some(token) => {
            *session = Session {
                token: Some(token.clone()),
                stored: true,
            };
            Ok(Some(token))
        }
        // Signed out elsewhere, unless this session's sign-in never reached the keyring.
        None if session.stored => {
            *session = Session::default();
            Ok(None)
        }
        None => Ok(session.token.clone()),
    }
}

fn save_to(store: &dyn Store, session: &mut Session, token: &str) -> Result<(), StoreError> {
    let result = store.set(SERVICE, token);
    *session = Session {
        token: Some(token.to_string()),
        stored: result.is_ok(),
    };
    result
}

fn sign_out_of(store: &dyn Store, session: &mut Session) -> Result<(), StoreError> {
    *session = Session::default();
    let mut first_error = None;
    for service in std::iter::once(SERVICE).chain(OLD_SERVICES) {
        if let Err(e) = store.delete(service) {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// The token, if signed in. `Ok(None)` means not signed in; `Err` means the keyring
/// couldn't be read and this session has no copy.
pub fn load() -> Result<Option<String>, StoreError> {
    load_from(&Keyring, &mut session())
}

/// Keep `token` for every Fond app. An `Err` means only the keyring part failed: the
/// token still works in this app until it closes.
pub fn save(token: &str) -> Result<(), StoreError> {
    save_to(&Keyring, &mut session(), token)
}

/// Sign out of GitHub in every Fond app. Already signed out counts as success.
pub fn sign_out() -> Result<(), StoreError> {
    sign_out_of(&Keyring, &mut session())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Map {
        entries: RefCell<HashMap<String, String>>,
        broken: bool,
        read_only: bool,
    }

    impl Map {
        fn with(service: &str, token: &str) -> Self {
            let map = Map::default();
            map.entries
                .borrow_mut()
                .insert(service.into(), token.into());
            map
        }
        fn broken_err() -> StoreError {
            StoreError {
                detail: "no secret service".into(),
            }
        }
    }

    impl Store for Map {
        fn get(&self, service: &str) -> Result<Option<String>, StoreError> {
            if self.broken {
                return Err(Map::broken_err());
            }
            Ok(self.entries.borrow().get(service).cloned())
        }
        fn set(&self, service: &str, token: &str) -> Result<(), StoreError> {
            if self.broken || self.read_only {
                return Err(Map::broken_err());
            }
            self.entries
                .borrow_mut()
                .insert(service.into(), token.into());
            Ok(())
        }
        fn delete(&self, service: &str) -> Result<(), StoreError> {
            if self.broken {
                return Err(Map::broken_err());
            }
            self.entries.borrow_mut().remove(service);
            Ok(())
        }
    }

    #[test]
    fn a_sign_in_in_one_app_is_a_sign_in_in_another() {
        let keyring = Map::default();
        save_to(&keyring, &mut Session::default(), "gho_a").unwrap();
        // A second app, with its own empty session.
        assert_eq!(
            load_from(&keyring, &mut Session::default()).unwrap(),
            Some("gho_a".into())
        );
    }

    #[test]
    fn an_old_per_app_token_is_found_and_shared() {
        let keyring = Map::with("io.github.calstfrancis.Zerkalo", "gho_old");
        assert_eq!(
            load_from(&keyring, &mut Session::default()).unwrap(),
            Some("gho_old".into())
        );
        assert_eq!(keyring.get(SERVICE).unwrap(), Some("gho_old".into()));
    }

    #[test]
    fn the_shared_token_wins_over_an_old_one() {
        let keyring = Map::with("io.github.calstfrancis.Kartoteka", "gho_old");
        keyring.set(SERVICE, "gho_new").unwrap();
        assert_eq!(
            load_from(&keyring, &mut Session::default()).unwrap(),
            Some("gho_new".into())
        );
    }

    #[test]
    fn signing_out_removes_old_tokens_too_so_none_signs_back_in() {
        let keyring = Map::with("io.github.calstfrancis.Sputnik", "gho_old");
        let mut session = Session::default();
        load_from(&keyring, &mut session).unwrap();
        sign_out_of(&keyring, &mut session).unwrap();
        assert_eq!(load_from(&keyring, &mut session).unwrap(), None);
        assert!(keyring.entries.borrow().is_empty());
    }

    #[test]
    fn a_sign_out_in_another_app_reaches_this_one() {
        let keyring = Map::default();
        let mut mine = Session::default();
        save_to(&keyring, &mut mine, "gho_a").unwrap();
        sign_out_of(&keyring, &mut Session::default()).unwrap();
        assert_eq!(load_from(&keyring, &mut mine).unwrap(), None);
    }

    #[test]
    fn a_keyring_that_cannot_store_still_keeps_this_session_signed_in() {
        let keyring = Map {
            read_only: true,
            ..Map::default()
        };
        let mut session = Session::default();
        assert!(save_to(&keyring, &mut session, "gho_a").is_err());
        assert_eq!(
            load_from(&keyring, &mut session).unwrap(),
            Some("gho_a".into())
        );
    }

    #[test]
    fn an_unreadable_keyring_is_an_error_not_signed_out() {
        let keyring = Map {
            broken: true,
            ..Map::default()
        };
        assert!(load_from(&keyring, &mut Session::default()).is_err());
        let mut session = Session {
            token: Some("gho_a".into()),
            stored: true,
        };
        assert_eq!(
            load_from(&keyring, &mut session).unwrap(),
            Some("gho_a".into())
        );
    }
}
