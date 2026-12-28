//! One GitHub sign-in for every Fond app.
//!
//! Kartoteka, Zerkalo and Sputnik each back up to GitHub. Before this crate each had its
//! own OAuth app, its own copy of the device flow and its own keyring entry, so signing
//! in to one did nothing for the others, and a bug fixed in one copy stayed in the rest.
//!
//! - [`auth`]: the device flow (a code the person types at github.com/login/device), with
//!   cancel, the server's `slow_down` and the code's expiry handled. Every app uses the
//!   same OAuth app, [`CLIENT_ID`].
//! - [`token`]: the token, kept once in the system keyring under the Fond name, so a
//!   sign-in in any app is a sign-in in all of them, and signing out signs out of all of
//!   them. A token an older app version stored under its own name is picked up the first
//!   time it is needed.
//! - [`api`]: the account as a git identity, and creating the backup repository.
//!
//! Everything here blocks: HTTP on the calling thread, and the keyring over D-Bus, which
//! can hang on some systems. Never call it on the GTK main thread.
//!
//! Errors are plain English for logs. Apps that show them translate by variant.

pub mod api;
pub mod auth;
pub mod token;

pub use api::{create_repo, ensure_private_repo, fetch_identity, Identity};
pub use auth::{poll_for_access_token, request_device_code, DeviceCode};

/// The Fond OAuth app (Device Flow enabled). It was registered for Kartoteka and is now
/// shared by every Fond app, which is why GitHub's approval page names it. Client IDs are
/// not secret.
pub const CLIENT_ID: &str = "Ov23ctQNufYLGyUhrJA6";

/// The permission asked for. An OAuth app has nothing narrower that can both create a
/// private repository and push to it (`public_repo` reaches public ones only). `repo`
/// covers every repository the account can reach, so apps should say so before sign-in.
pub const SCOPE: &str = "repo";

/// What went wrong talking to GitHub.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("sign-in was cancelled or denied")]
    AccessDenied,
    #[error("sign-in was cancelled")]
    Cancelled,
    #[error("the sign-in code expired before it was approved; try again")]
    ExpiredToken,
    #[error("GitHub turned the sign-in away (expired or revoked); sign in again")]
    Unauthorized,
    #[error("GitHub error: {0}")]
    Api(String),
}

impl Error {
    /// GitHub answered 401: the token was revoked or has expired. Sign in again.
    pub fn is_unauthorized(&self) -> bool {
        match self {
            Error::Unauthorized => true,
            Error::Network(e) => e.status() == Some(reqwest::StatusCode::UNAUTHORIZED),
            _ => false,
        }
    }

    /// GitHub couldn't be reached at all (no network, DNS, a timeout), not a refusal.
    pub fn is_offline(&self) -> bool {
        matches!(self, Error::Network(e) if e.is_connect() || e.is_timeout())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// An HTTP client that names the app and gives up in seconds when offline, rather than
/// leaving a window spinning.
pub(crate) fn client(app: &str) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(format!(
            "{app} (Fond suite; https://github.com/calstfrancis)"
        ))
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(30))
        .build()?)
}
