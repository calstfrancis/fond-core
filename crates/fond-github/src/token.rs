//! The GitHub token, kept once for the whole suite.
//!
//! It lives in the system keyring (the Secret Service) under [`SERVICE`]. Each Flatpak
//! that talks to `org.freedesktop.secrets` sees the same default collection, so every
//! Fond app reads the same entry: sign in once, signed in everywhere.
//!
//! Before this, each app kept its own sign-in. The first time [`load`] runs and finds
//! no shared entry, it looks for every one of those (see [`OLD_SIGN_INS`]) and shares the
//! one that still works, so nobody has to sign in again after updating. That happens
//! once: after it, or after any sign-in or sign-out here, old sign-ins are left alone, so
//! one can't quietly sign the person back in. The old entries themselves are kept, so an
//! app that hasn't moved over yet stays signed in.
//!
//! [`sign_out`] removes the shared entry and the old entries of the apps that use it.
//!
//! The token is also remembered for the rest of the session, for one case: a keyring
//! that can't store anything (none running, or it refuses). Then the sign-in still works
//! until the app closes instead of failing straight after the person approved it.
//!
//! Every call may block on D-Bus, and the one-time move may ask GitHub which old sign-in
//! still works. Never call these on the GTK main thread.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

/// The keyring service every Fond app shares.
pub const SERVICE: &str = "io.github.calstfrancis.Fond";

/// Apps that now use the shared sign-in and kept their own before it (keyring crate
/// entries: service = app ID, username = `github_token`). Signing out clears these too.
pub const OLD_SERVICES: [&str; 3] = [
    "io.github.calstfrancis.Kartoteka",
    "io.github.calstfrancis.Zerkalo",
    "io.github.calstfrancis.Sputnik",
];

/// Every old sign-in that [`load`] can carry over, in the order it tries them.
pub const OLD_SIGN_INS: [OldSignIn; 5] = [
    OldSignIn::App("io.github.calstfrancis.Kartoteka"),
    OldSignIn::App("io.github.calstfrancis.Zerkalo"),
    OldSignIn::App("io.github.calstfrancis.Sputnik"),
    OldSignIn::App("io.github.calstfrancis.Iskra"),
    OldSignIn::Rubric,
];

/// Where an app kept its own GitHub token before the shared one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OldSignIn {
    /// A Rust app's keyring crate entry: service = this app ID, username = `github_token`.
    App(&'static str),
    /// Rubric's libsecret item: schema `io.github.calstfrancis.rubric`,
    /// `account` = `github_token`.
    Rubric,
}

const USERNAME: &str = "github_token";
/// Set once old sign-ins have been dealt with, so they're never carried over again.
const MOVED: &str = "old_sign_ins_moved";

const RUBRIC_SCHEMA: &str = "io.github.calstfrancis.rubric";

/// The keyring couldn't be used (locked, no Secret Service running, it refused). Not the
/// same as "not signed in", so it shouldn't send anyone through sign-in again.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the system keyring didn't answer ({detail})")]
pub struct StoreError {
    /// The keyring's own words, for whoever wants the detail.
    pub detail: String,
}

/// A place a secret can be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    Shared,
    Moved,
    Old(OldSignIn),
}

/// Where tokens are kept: the system keyring, or a map in tests.
trait Store {
    fn get(&self, place: Place) -> Result<Option<String>, StoreError>;
    fn set(&self, place: Place, secret: &str) -> Result<(), StoreError>;
    fn delete(&self, place: Place) -> Result<(), StoreError>;
}

/// What GitHub says about an old token during the move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Works,
    Refused,
    /// Couldn't ask (offline, GitHub down): it may well work.
    Unknown,
}

struct Keyring;

fn trouble(e: impl std::fmt::Display) -> StoreError {
    StoreError {
        detail: e.to_string(),
    }
}

/// The system keyring. A new connection each time, as the keyring crate made before:
/// the Secret Service may start, stop or lock between calls.
fn store() -> keyring_core::Result<std::sync::Arc<zbus_secret_service_keyring_store::Store>> {
    zbus_secret_service_keyring_store::Store::new()
}

/// The item for `place`, found by its `service` and `username` attributes in every
/// collection. Those are the attributes the keyring crate (2 and 3) searched on, so
/// entries any Fond app saved before still read; a `target` attribute they carry is
/// ignored, and new items get none.
fn entry(place: Place) -> keyring_core::Result<keyring_core::Entry> {
    use keyring_core::api::CredentialStoreApi;

    let (service, username) = match place {
        Place::Shared => (SERVICE, USERNAME),
        Place::Moved => (SERVICE, MOVED),
        Place::Old(OldSignIn::App(service)) => (service, USERNAME),
        Place::Old(OldSignIn::Rubric) => {
            unreachable!("Rubric's item is read with libsecret attributes")
        }
    };
    store()?.build(service, username, None)
}

/// The secret, if any. Two matching items (an app's keyring crate went from one major
/// version to the next and made a second) count as one: take the first that reads.
fn read(entry: &keyring_core::Entry) -> Result<Option<String>, StoreError> {
    match entry.get_password() {
        Ok(secret) => Ok(tidy(&secret)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(keyring_core::Error::Ambiguous(found)) => {
            Ok(found.iter().find_map(|c| tidy(&c.get_password().ok()?)))
        }
        Err(e) => Err(trouble(e)),
    }
}

/// A token as stored, without the newline a hand-made entry may carry; empty is none.
fn tidy(secret: &str) -> Option<String> {
    let token = secret.trim();
    (!token.is_empty()).then(|| token.to_string())
}

fn remove(entry: &keyring_core::Entry) -> Result<(), StoreError> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(keyring_core::Error::Ambiguous(found)) => {
            for c in found {
                c.delete_credential().map_err(trouble)?;
            }
            Ok(())
        }
        Err(e) => Err(trouble(e)),
    }
}

/// Rubric (Python, libsecret) keyed its item by schema name and one attribute, which the
/// keyring store can't search for, so it is read with the Secret Service directly.
fn rubric_token() -> Result<Option<String>, StoreError> {
    use secret_service::blocking::SecretService;
    use secret_service::EncryptionType;

    let ss = SecretService::connect(EncryptionType::Dh).map_err(trouble)?;
    let attributes = HashMap::from([("xdg:schema", RUBRIC_SCHEMA), ("account", USERNAME)]);
    let found = ss.search_items(attributes).map_err(trouble)?;
    for item in found.unlocked.iter().chain(found.locked.iter()) {
        if item.is_locked().unwrap_or(true) && item.unlock().is_err() {
            continue;
        }
        if let Ok(secret) = item.get_secret() {
            if let Some(token) = String::from_utf8(secret).ok().and_then(|t| tidy(&t)) {
                return Ok(Some(token));
            }
        }
    }
    Ok(None)
}

impl Store for Keyring {
    fn get(&self, place: Place) -> Result<Option<String>, StoreError> {
        match place {
            Place::Old(OldSignIn::Rubric) => rubric_token(),
            _ => read(&entry(place).map_err(trouble)?),
        }
    }

    fn set(&self, place: Place, secret: &str) -> Result<(), StoreError> {
        entry(place)
            .and_then(|e| e.set_password(secret))
            .map_err(trouble)
    }

    fn delete(&self, place: Place) -> Result<(), StoreError> {
        match place {
            // Rubric keeps its own sign-in until it moves over.
            Place::Old(OldSignIn::Rubric) => Ok(()),
            _ => remove(&entry(place).map_err(trouble)?),
        }
    }
}

/// Ask GitHub whether `token` still works.
fn ask_github(token: &str) -> Verdict {
    match crate::fetch_identity("Fond", token) {
        Ok(_) => Verdict::Works,
        Err(e) if e.is_unauthorized() => Verdict::Refused,
        Err(_) => Verdict::Unknown,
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

/// Find the old sign-ins, pick the one to share, and mark the move done.
///
/// One token found is shared as it is. Several different ones are checked with GitHub
/// (one may have been revoked): the first that works is shared, else the first GitHub
/// couldn't be asked about. Returns `Err` only if nothing could be read at all, so the
/// move is tried again next time.
fn move_old_sign_ins(
    store: &dyn Store,
    check: &dyn Fn(&str) -> Verdict,
) -> Result<Option<String>, StoreError> {
    let mut found: Vec<String> = Vec::new();
    let mut unreadable = None;
    for old in OLD_SIGN_INS {
        match store.get(Place::Old(old)) {
            Ok(Some(token)) if !found.contains(&token) => found.push(token),
            Ok(_) => {}
            Err(e) => {
                unreadable.get_or_insert(e);
            }
        }
    }
    if found.is_empty() {
        if let Some(e) = unreadable {
            return Err(e);
        }
    }
    let chosen = if found.len() <= 1 {
        found.into_iter().next()
    } else {
        let mut maybe = None;
        let mut works = None;
        for token in found {
            match check(&token) {
                Verdict::Works => {
                    works = Some(token);
                    break;
                }
                Verdict::Unknown => {
                    maybe.get_or_insert(token);
                }
                Verdict::Refused => {}
            }
        }
        works.or(maybe)
    };
    if let Some(token) = &chosen {
        store.set(Place::Shared, token)?;
    }
    let _ = store.set(Place::Moved, "1");
    Ok(chosen)
}

fn load_from(
    store: &dyn Store,
    session: &mut Session,
    check: &dyn Fn(&str) -> Verdict,
) -> Result<Option<String>, StoreError> {
    let read = store.get(Place::Shared).and_then(|shared| match shared {
        Some(token) => Ok(Some(token)),
        None => match store.get(Place::Moved)? {
            Some(_) => Ok(None),
            None => move_old_sign_ins(store, check),
        },
    });
    let found = match read {
        Ok(found) => found,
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
    let result = store.set(Place::Shared, token);
    if result.is_ok() {
        let _ = store.set(Place::Moved, "1");
    }
    *session = Session {
        token: Some(token.to_string()),
        stored: result.is_ok(),
    };
    result
}

fn adopt_into(store: &dyn Store, session: &mut Session, token: &str) -> Result<(), StoreError> {
    if store.get(Place::Shared)?.is_some() || store.get(Place::Moved)?.is_some() {
        return Ok(());
    }
    save_to(store, session, token)
}

fn sign_out_of(store: &dyn Store, session: &mut Session) -> Result<(), StoreError> {
    *session = Session::default();
    let mut first_error = store.set(Place::Moved, "1").err();
    let places =
        std::iter::once(Place::Shared).chain(OLD_SERVICES.map(|s| Place::Old(OldSignIn::App(s))));
    for place in places {
        if let Err(e) = store.delete(place) {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// The token, if signed in. `Ok(None)` means not signed in; `Err` means the keyring
/// couldn't be read and this session has no copy.
pub fn load() -> Result<Option<String>, StoreError> {
    load_from(&Keyring, &mut session(), &ask_github)
}

/// Keep `token` for every Fond app. An `Err` means only the keyring part failed: the
/// token still works in this app until it closes.
pub fn save(token: &str) -> Result<(), StoreError> {
    save_to(&Keyring, &mut session(), token)
}

/// Keep a token an app found in its own old settings (outside the keyring), unless a
/// shared sign-in or sign-out has already happened: an old copy never replaces a newer
/// sign-in or undoes a sign-out. `Ok` means the old copy can be thrown away.
pub fn adopt(token: &str) -> Result<(), StoreError> {
    adopt_into(&Keyring, &mut session(), token)
}

/// Sign out of GitHub in every Fond app. Already signed out counts as success.
pub fn sign_out() -> Result<(), StoreError> {
    sign_out_of(&Keyring, &mut session())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Map {
        entries: RefCell<HashMap<Place, String>>,
        broken: bool,
        read_only: bool,
    }

    const KARTOTEKA: Place = Place::Old(OldSignIn::App("io.github.calstfrancis.Kartoteka"));
    const ZERKALO: Place = Place::Old(OldSignIn::App("io.github.calstfrancis.Zerkalo"));
    const SPUTNIK: Place = Place::Old(OldSignIn::App("io.github.calstfrancis.Sputnik"));
    const ISKRA: Place = Place::Old(OldSignIn::App("io.github.calstfrancis.Iskra"));
    const RUBRIC: Place = Place::Old(OldSignIn::Rubric);

    fn offline(_: &str) -> Verdict {
        Verdict::Unknown
    }
    fn never_asked(_: &str) -> Verdict {
        panic!("GitHub shouldn't be asked")
    }

    impl Map {
        fn with(entries: &[(Place, &str)]) -> Self {
            let map = Map::default();
            for (place, token) in entries {
                map.entries.borrow_mut().insert(*place, token.to_string());
            }
            map
        }
        fn broken_err() -> StoreError {
            StoreError {
                detail: "no secret service".into(),
            }
        }
        fn has(&self, place: Place) -> Option<String> {
            self.entries.borrow().get(&place).cloned()
        }
    }

    impl Store for Map {
        fn get(&self, place: Place) -> Result<Option<String>, StoreError> {
            if self.broken {
                return Err(Map::broken_err());
            }
            Ok(self.has(place))
        }
        fn set(&self, place: Place, secret: &str) -> Result<(), StoreError> {
            if self.broken || self.read_only {
                return Err(Map::broken_err());
            }
            self.entries.borrow_mut().insert(place, secret.into());
            Ok(())
        }
        fn delete(&self, place: Place) -> Result<(), StoreError> {
            if self.broken {
                return Err(Map::broken_err());
            }
            if place != RUBRIC {
                self.entries.borrow_mut().remove(&place);
            }
            Ok(())
        }
    }

    fn load(map: &Map, session: &mut Session, check: &dyn Fn(&str) -> Verdict) -> Option<String> {
        load_from(map, session, check).unwrap()
    }

    #[test]
    fn a_sign_in_in_one_app_is_a_sign_in_in_another() {
        let keyring = Map::default();
        save_to(&keyring, &mut Session::default(), "gho_a").unwrap();
        // A second app, with its own empty session.
        assert_eq!(
            load(&keyring, &mut Session::default(), &never_asked),
            Some("gho_a".into())
        );
    }

    #[test]
    fn every_old_app_sign_in_is_carried_over() {
        for place in [KARTOTEKA, ZERKALO, SPUTNIK, ISKRA, RUBRIC] {
            let keyring = Map::with(&[(place, "gho_old")]);
            assert_eq!(
                load(&keyring, &mut Session::default(), &never_asked),
                Some("gho_old".into()),
                "{place:?}"
            );
            assert_eq!(keyring.has(Place::Shared), Some("gho_old".into()));
            // The old entry stays, so an app that hasn't moved over is still signed in.
            assert_eq!(keyring.has(place), Some("gho_old".into()));
        }
    }

    #[test]
    fn the_same_token_in_several_apps_needs_no_check() {
        let keyring = Map::with(&[(KARTOTEKA, "gho_same"), (ISKRA, "gho_same")]);
        assert_eq!(
            load(&keyring, &mut Session::default(), &never_asked),
            Some("gho_same".into())
        );
    }

    #[test]
    fn of_several_old_tokens_the_one_github_still_accepts_is_shared() {
        let keyring = Map::with(&[
            (KARTOTEKA, "gho_revoked"),
            (ZERKALO, "gho_good"),
            (RUBRIC, "gho_other"),
        ]);
        let check = |t: &str| match t {
            "gho_revoked" => Verdict::Refused,
            _ => Verdict::Works,
        };
        assert_eq!(
            load(&keyring, &mut Session::default(), &check),
            Some("gho_good".into())
        );
    }

    #[test]
    fn offline_the_first_old_token_github_did_not_refuse_is_shared() {
        let keyring = Map::with(&[(KARTOTEKA, "gho_a"), (ZERKALO, "gho_b")]);
        assert_eq!(
            load(&keyring, &mut Session::default(), &offline),
            Some("gho_a".into())
        );
    }

    #[test]
    fn old_tokens_github_refuses_all_leave_the_person_signed_out() {
        let keyring = Map::with(&[(KARTOTEKA, "gho_a"), (ZERKALO, "gho_b")]);
        let refused = |_: &str| Verdict::Refused;
        assert_eq!(load(&keyring, &mut Session::default(), &refused), None);
        assert_eq!(keyring.has(Place::Shared), None);
    }

    #[test]
    fn the_shared_token_wins_over_an_old_one() {
        let keyring = Map::with(&[(KARTOTEKA, "gho_old"), (Place::Shared, "gho_new")]);
        assert_eq!(
            load(&keyring, &mut Session::default(), &never_asked),
            Some("gho_new".into())
        );
    }

    #[test]
    fn old_sign_ins_are_carried_over_only_once() {
        let keyring = Map::with(&[(KARTOTEKA, "gho_old")]);
        load(&keyring, &mut Session::default(), &never_asked);
        keyring.entries.borrow_mut().remove(&Place::Shared);
        keyring
            .entries
            .borrow_mut()
            .insert(ISKRA, "gho_later".into());
        assert_eq!(load(&keyring, &mut Session::default(), &never_asked), None);
    }

    #[test]
    fn signing_out_keeps_the_person_signed_out_whatever_old_sign_ins_remain() {
        let keyring = Map::with(&[
            (SPUTNIK, "gho_old"),
            (ISKRA, "gho_iskra"),
            (RUBRIC, "gho_rubric"),
        ]);
        let mut session = Session::default();
        load(&keyring, &mut session, &offline);
        sign_out_of(&keyring, &mut session).unwrap();
        assert_eq!(load(&keyring, &mut session, &never_asked), None);
        assert_eq!(load(&keyring, &mut Session::default(), &never_asked), None);
        // The apps that use the shared sign-in lose their old entries; the others keep theirs.
        assert_eq!(keyring.has(SPUTNIK), None);
        assert_eq!(keyring.has(ISKRA), Some("gho_iskra".into()));
        assert_eq!(keyring.has(RUBRIC), Some("gho_rubric".into()));
    }

    #[test]
    fn a_sign_out_before_any_move_also_stops_old_sign_ins_coming_back() {
        let keyring = Map::with(&[(ISKRA, "gho_iskra")]);
        sign_out_of(&keyring, &mut Session::default()).unwrap();
        assert_eq!(load(&keyring, &mut Session::default(), &never_asked), None);
    }

    #[test]
    fn a_sign_out_in_another_app_reaches_this_one() {
        let keyring = Map::default();
        let mut mine = Session::default();
        save_to(&keyring, &mut mine, "gho_a").unwrap();
        sign_out_of(&keyring, &mut Session::default()).unwrap();
        assert_eq!(load(&keyring, &mut mine, &never_asked), None);
    }

    #[test]
    fn an_old_token_from_settings_is_kept_only_when_nothing_newer_exists() {
        let fresh = Map::default();
        adopt_into(&fresh, &mut Session::default(), "gho_plain").unwrap();
        assert_eq!(fresh.has(Place::Shared), Some("gho_plain".into()));

        let signed_in = Map::with(&[(Place::Shared, "gho_new")]);
        adopt_into(&signed_in, &mut Session::default(), "gho_plain").unwrap();
        assert_eq!(signed_in.has(Place::Shared), Some("gho_new".into()));

        let signed_out = Map::default();
        sign_out_of(&signed_out, &mut Session::default()).unwrap();
        adopt_into(&signed_out, &mut Session::default(), "gho_plain").unwrap();
        assert_eq!(signed_out.has(Place::Shared), None);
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
            load(&keyring, &mut session, &never_asked),
            Some("gho_a".into())
        );
    }

    #[test]
    fn an_unreadable_keyring_is_an_error_not_signed_out() {
        let keyring = Map {
            broken: true,
            ..Map::default()
        };
        assert!(load_from(&keyring, &mut Session::default(), &never_asked).is_err());
        let mut session = Session {
            token: Some("gho_a".into()),
            stored: true,
        };
        assert_eq!(
            load(&keyring, &mut session, &never_asked),
            Some("gho_a".into())
        );
    }
}
