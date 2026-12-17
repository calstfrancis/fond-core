//! The OAuth device flow.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::{client, Error, Result, CLIENT_ID, SCOPE};

/// What to show while waiting: the code to type, and where to type it.
#[derive(Debug, Clone, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
    error: Option<String>,
}

/// Start a sign-in. `app` names the app in the request (for GitHub's logs), not on the
/// approval page, which always shows the Fond OAuth app.
pub fn request_device_code(app: &str) -> Result<DeviceCode> {
    let resp = client(app)?
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", CLIENT_ID), ("scope", SCOPE)])
        .send()?
        .error_for_status()?;
    Ok(resp.json()?)
}

/// What one poll answer means.
#[derive(Debug, PartialEq)]
enum Poll {
    Token(String),
    Wait,
    SlowDown,
}

fn read_poll(resp: AccessTokenResponse) -> Result<Poll> {
    if let Some(token) = resp.access_token.filter(|t| !t.is_empty()) {
        return Ok(Poll::Token(token));
    }
    match resp.error.as_deref() {
        Some("authorization_pending") => Ok(Poll::Wait),
        Some("slow_down") => Ok(Poll::SlowDown),
        Some("expired_token") => Err(Error::ExpiredToken),
        Some("access_denied") => Err(Error::AccessDenied),
        Some(other) => Err(Error::Api(other.to_string())),
        None => Err(Error::Api("unknown response".to_string())),
    }
}

/// Wait for the person to approve `device` on GitHub, then return the token. Checks
/// `cancelled` every second. Does not store the token: pass it to
/// [`crate::token::save`] once the app is happy with it.
pub fn poll_for_access_token(
    app: &str,
    device: &DeviceCode,
    cancelled: &AtomicBool,
) -> Result<String> {
    let http = client(app)?;
    let mut interval = Duration::from_secs(device.interval.max(1));
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);

    loop {
        let mut slept = Duration::ZERO;
        while slept < interval {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            let step = Duration::from_secs(1).min(interval - slept);
            std::thread::sleep(step);
            slept += step;
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(Error::ExpiredToken);
        }

        let resp: AccessTokenResponse = http
            .post("https://github.com/login/oauth/access_token")
            .header("Accept", "application/json")
            .form(&[
                ("client_id", CLIENT_ID),
                ("device_code", device.device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()?
            .error_for_status()?
            .json()?;

        match read_poll(resp)? {
            Poll::Token(token) => return Ok(token),
            Poll::Wait => {}
            // RFC 8628: add five seconds to the interval for this and every later poll.
            Poll::SlowDown => interval += Duration::from_secs(5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(json: &str) -> Result<Poll> {
        read_poll(serde_json::from_str(json).unwrap())
    }

    #[test]
    fn a_token_ends_the_wait() {
        assert_eq!(
            answer(r#"{"access_token":"gho_x","token_type":"bearer","scope":"repo"}"#).unwrap(),
            Poll::Token("gho_x".into())
        );
    }

    #[test]
    fn pending_and_slow_down_keep_waiting() {
        assert_eq!(
            answer(r#"{"error":"authorization_pending"}"#).unwrap(),
            Poll::Wait
        );
        assert_eq!(
            answer(r#"{"error":"slow_down","interval":10}"#).unwrap(),
            Poll::SlowDown
        );
    }

    #[test]
    fn denial_and_expiry_are_their_own_errors() {
        assert!(matches!(
            answer(r#"{"error":"access_denied"}"#),
            Err(Error::AccessDenied)
        ));
        assert!(matches!(
            answer(r#"{"error":"expired_token"}"#),
            Err(Error::ExpiredToken)
        ));
        assert!(matches!(
            answer(r#"{"error":"incorrect_client_credentials"}"#),
            Err(Error::Api(_))
        ));
        assert!(matches!(answer(r#"{}"#), Err(Error::Api(_))));
    }

    #[test]
    fn an_empty_token_is_not_a_sign_in() {
        assert!(matches!(
            answer(r#"{"access_token":""}"#),
            Err(Error::Api(_))
        ));
    }

    #[test]
    fn a_cancel_before_the_first_poll_returns_at_once() {
        let device = DeviceCode {
            device_code: "d".into(),
            user_code: "ABCD-1234".into(),
            verification_uri: "https://github.com/login/device".into(),
            expires_in: 900,
            interval: 5,
        };
        let cancelled = AtomicBool::new(true);
        let started = Instant::now();
        assert!(matches!(
            poll_for_access_token("test", &device, &cancelled),
            Err(Error::Cancelled)
        ));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
