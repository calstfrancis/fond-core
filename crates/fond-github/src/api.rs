//! The few GitHub API calls a backup needs.

use serde::Deserialize;

use crate::{client, Error, Result};

/// The signed-in account, in the form git needs to record a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub login: String,
    /// The account's display name, or its login when it has none.
    pub name: String,
    /// The `id+login@users.noreply.github.com` address. Not the public email field: that
    /// is empty for anyone with email privacy on, and GitHub credits a commit only to an
    /// address it knows.
    pub email: String,
}

#[derive(Debug, Deserialize)]
struct User {
    login: String,
    id: u64,
    #[serde(default)]
    name: Option<String>,
}

impl From<User> for Identity {
    fn from(user: User) -> Self {
        let name = user
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| user.login.clone());
        Identity {
            email: format!("{}+{}@users.noreply.github.com", user.id, user.login),
            name,
            login: user.login,
        }
    }
}

fn check(resp: reqwest::blocking::Response) -> Result<reqwest::blocking::Response> {
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(Error::Unauthorized);
    }
    if !status.is_success() {
        let body = resp.text().unwrap_or_default();
        return Err(Error::Api(format!("{status}: {body}")));
    }
    Ok(resp)
}

/// Who `token` belongs to.
pub fn fetch_identity(app: &str, token: &str) -> Result<Identity> {
    let resp = client(app)?
        .get("https://api.github.com/user")
        .bearer_auth(token)
        .send()?;
    let user: User = check(resp)?.json()?;
    Ok(user.into())
}

#[derive(Debug, Deserialize)]
struct CreatedRepo {
    clone_url: String,
}

/// Create `name` under the signed-in account and return its HTTPS clone URL.
pub fn create_repo(app: &str, token: &str, name: &str, private: bool) -> Result<String> {
    let resp = client(app)?
        .post("https://api.github.com/user/repos")
        .bearer_auth(token)
        .json(&serde_json::json!({ "name": name, "private": private }))
        .send()?;
    let repo: CreatedRepo = check(resp)?.json()?;
    Ok(repo.clone_url)
}

/// The HTTPS address of the private repository `name` under the signed-in account: made
/// now if it doesn't exist, or the existing one if another computer made it already (GitHub
/// answers 422 "already exists"). For the shared Fond backup repository.
pub fn ensure_private_repo(app: &str, token: &str, name: &str) -> Result<String> {
    match create_repo(app, token, name, true) {
        Ok(url) => Ok(url),
        Err(Error::Api(msg)) if msg.starts_with("422") && msg.contains("already exists") => {
            let me = fetch_identity(app, token)?;
            Ok(format!("https://github.com/{}/{name}.git", me.login))
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(json: &str) -> Identity {
        serde_json::from_str::<User>(json).unwrap().into()
    }

    #[test]
    fn the_commit_address_is_the_id_prefixed_noreply_form() {
        let me = identity(r#"{"login":"octocat","id":583231,"name":"The Octocat"}"#);
        assert_eq!(me.email, "583231+octocat@users.noreply.github.com");
        assert_eq!(me.name, "The Octocat");
        assert_eq!(me.login, "octocat");
    }

    #[test]
    fn a_missing_or_blank_name_falls_back_to_the_login() {
        assert_eq!(
            identity(r#"{"login":"octocat","id":1,"name":null}"#).name,
            "octocat"
        );
        assert_eq!(identity(r#"{"login":"octocat","id":1}"#).name, "octocat");
        assert_eq!(
            identity(r#"{"login":"octocat","id":1,"name":"   "}"#).name,
            "octocat"
        );
    }
}
