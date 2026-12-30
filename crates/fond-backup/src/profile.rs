//! The Fond profile: the name a person picks, and where their Fond folder is. It lives in
//! `~/.local/share/fond/profile.json`, beside the status files Porog reads. It is a label on
//! this computer, not a login: no password, nothing sent anywhere. GitHub sees the name only
//! as a repository name, and only once the person chooses to back up.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{BackupError, Result};

/// Overrides the shared Fond data folder (tests, and people who keep it elsewhere).
pub const DIR_ENV: &str = "FOND_DATA_DIR";
const FILE: &str = "profile.json";
pub const SCHEMA: u32 = 1;

/// The shared Fond data folder: `$FOND_DATA_DIR`, otherwise `$HOME/.local/share/fond`.
///
/// Deliberately not `$XDG_DATA_HOME`: inside a flatpak that is the app's private folder, and
/// every app must find the same profile and lock. Apps need
/// `--filesystem=xdg-data/fond:create`.
pub fn fond_dir() -> Option<PathBuf> {
    dir_from(std::env::var_os(DIR_ENV), std::env::var_os("HOME"))
}

fn dir_from(
    override_dir: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = home.filter(|h| !h.is_empty())?;
    Some(PathBuf::from(home).join(".local/share/fond"))
}

/// Check a Fond name and return it in its stored form (trimmed, lower-case). Letters a to z,
/// digits and single hyphens, 1 to 30 characters, starting and ending with a letter or digit,
/// so `fond-<name>` is always a repository name GitHub accepts and a plain folder name.
pub fn validate_name(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Err(BackupError::BadName("Choose a name first.".into()));
    }
    if name.chars().count() > 30 {
        return Err(BackupError::BadName(
            "Keep the name to 30 characters or fewer.".into(),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(BackupError::BadName(
            "Use only letters a to z, digits and hyphens.".into(),
        ));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Err(BackupError::BadName(
            "Hyphens go between letters or digits, one at a time.".into(),
        ));
    }
    Ok(name)
}

/// `fond-<name>`: the repository's name, and the folder's.
pub fn repo_name(name: &str) -> String {
    format!("fond-{name}")
}

/// Where a new Fond folder goes: `<Documents>/fond-<name>`.
pub fn default_folder(documents: &Path, name: &str) -> PathBuf {
    documents.join(repo_name(name))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub schema: u32,
    /// The Fond name, as [`validate_name`] returns it.
    pub name: String,
    /// The Fond folder.
    pub folder: PathBuf,
    /// The backup repository's HTTPS address, once there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Each app's folder from before it moved in, by app folder name, so the move can be
    /// undone by pointing the app back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub moved_from: BTreeMap<String, PathBuf>,
    /// The Fond folder's commit at each app's last move in, by app folder name. Kept when
    /// the app moves back out, so moving in again can tell which side changed a file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub moved_in_at: BTreeMap<String, String>,
    /// The Fond folder has been started. From then on a missing folder is never started
    /// again, even after every app has moved back out: it may be on a drive not connected.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub started: bool,
    /// Fields a newer app wrote, kept and written back unchanged.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Profile {
    /// A new profile. Changing the name later is the caller's to offer: it never renames the
    /// folder or the repository by itself.
    pub fn new(name: &str, folder: PathBuf) -> Result<Profile> {
        Ok(Profile {
            schema: SCHEMA,
            name: validate_name(name)?,
            folder,
            repo: None,
            moved_from: BTreeMap::new(),
            moved_in_at: BTreeMap::new(),
            started: false,
            extra: serde_json::Map::new(),
        })
    }

    /// The profile in `dir`, or `None` when there is none yet. A profile with a newer
    /// `schema` is refused rather than guessed at.
    pub fn load(dir: &Path) -> Result<Option<Profile>> {
        let path = dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let profile: Profile =
            serde_json::from_str(&text).map_err(|e| BackupError::Profile(e.to_string()))?;
        if profile.schema > SCHEMA {
            return Err(BackupError::Profile(format!(
                "it was written by a newer Fond app (schema {})",
                profile.schema
            )));
        }
        validate_name(&profile.name)?;
        Ok(Some(profile))
    }

    /// Write the profile to `dir`, creating `dir` if needed. Written to a temporary file and
    /// renamed into place, so a crash leaves the old profile or the new one, never half.
    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let text =
            serde_json::to_string_pretty(self).map_err(|e| BackupError::Profile(e.to_string()))?;
        let tmp = dir.join(format!("{FILE}.part"));
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, dir.join(FILE))?;
        Ok(())
    }

    pub fn repo_name(&self) -> String {
        repo_name(&self.name)
    }

    /// Whether nothing has used the Fond folder yet, so it may be started (or renamed).
    pub fn untouched(&self) -> bool {
        !self.started && self.repo.is_none() && self.moved_from.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_wins_then_home() {
        assert_eq!(
            dir_from(Some("/x".into()), Some("/home/p".into())),
            Some(PathBuf::from("/x"))
        );
        assert_eq!(
            dir_from(None, Some("/home/p".into())),
            Some(PathBuf::from("/home/p/.local/share/fond"))
        );
        assert_eq!(dir_from(Some("".into()), None), None);
    }
}
