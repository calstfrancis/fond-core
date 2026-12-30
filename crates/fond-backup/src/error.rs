use std::path::PathBuf;

/// Why a backup step didn't happen, sorted by what the person should do about it. Every
/// variant means nothing in their folder was changed by the step that failed.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[cfg(feature = "git")]
    #[error("git: {0}")]
    Git(#[from] git2::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("the Fond profile couldn't be read: {0}")]
    Profile(String),
    /// The Fond name doesn't fit the rules ([`crate::validate_name`]).
    #[error("{0}")]
    BadName(String),
    /// An app's folder name isn't a plain name (`Zerkalo`), so it could point elsewhere.
    #[error("\"{0}\" isn't a usable app folder name")]
    BadApp(String),
    /// The Fond folder isn't there (a drive not mounted, a folder renamed). Never
    /// re-created here: an empty stand-in could later look like everything was deleted.
    #[error("the Fond folder {0} is missing")]
    FolderMissing(PathBuf),
    /// The folder exists but isn't a Fond folder (no git repository of its own, or no
    /// Fond README).
    #[error("{0} isn't a Fond folder")]
    NotAFondFolder(PathBuf),
    /// A folder to create or copy into already has files in it.
    #[error("{0} already has files in it")]
    TargetNotEmpty(PathBuf),
    /// A subfolder is a git repository of its own. Committing it would record only a
    /// pointer, not the files inside, so the backup refuses instead.
    #[error("{0} is a separate git repository, so its files wouldn't be backed up")]
    NestedRepo(PathBuf),
    /// Most of an app's files vanished since the last backup. Recording that waits for the
    /// person's yes ([`crate::CommitOptions::allow_mass_delete`]).
    #[error("{deleted} of {tracked} files in {app} are gone since the last backup")]
    MassDeletion {
        app: String,
        deleted: usize,
        tracked: usize,
    },
    /// The same files changed here and on another computer. Nothing was written.
    #[error("changed here and on another computer: {}", .0.join(", "))]
    BothChanged(Vec<String>),
    /// Files that the other computer changed have unsaved-to-backup edits here. Nothing
    /// was written.
    #[error("edited here and not yet backed up: {}", .0.join(", "))]
    LocalEditsInTheWay(Vec<String>),
    /// Another app held the backup lock for longer than the wait.
    #[error("another Fond app is backing up right now")]
    LockBusy,
    #[error("GitHub couldn't be reached: {0}")]
    Offline(String),
    #[error("GitHub turned the sign-in away; sign in again")]
    SignInExpired,
    /// GitHub refused the push (usually: another computer pushed a moment ago). The next
    /// backup brings that in first.
    #[error("GitHub refused the backup: {0}")]
    PushRejected(String),
    /// A commit landed while a pull was running; the branch was left alone.
    #[error("a backup was made while bringing in changes; try again")]
    HeadMoved,
    /// Moving in again: these files (relative to the app's folder) changed both in the old
    /// folder and in the copy already in the Fond folder, or can't be told apart. Nothing
    /// was written.
    #[error("changed both in the old folder and in the Fond folder's copy: {}", .0.join(", "))]
    ChangedInBoth(Vec<String>),
    /// A copied file didn't match its source byte for byte.
    #[error("these files didn't copy exactly: {}", .0.join(", "))]
    CopyMismatch(Vec<String>),
}

pub type Result<T> = std::result::Result<T, BackupError>;
