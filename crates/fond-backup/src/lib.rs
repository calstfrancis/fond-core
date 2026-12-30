//! `fond-backup` — one Fond folder and one backup repository for the whole suite.
//!
//! A person picks a Fond name (`svoboda`). Their apps then keep their work in one folder,
//! `~/Documents/fond-svoboda/`, with a subfolder per app (`Zerkalo/`, `Podstrochnik/`, …),
//! and back it all up to one private GitHub repository, `fond-svoboda`. The name is a label
//! kept on their own computer ([`profile`]): no password, no account, no server.
//!
//! The rules this crate exists to keep, each with a test in `tests/`:
//!
//! 1. Nothing is deleted, moved or overwritten to switch over: [`migrate::copy_verified`]
//!    copies, checks every byte, and never writes to the source.
//! 2. A pull writes only files that haven't changed here since the last backup. If the same
//!    file changed on two computers, [`FondFolder::sync`] stops, names it, and writes nothing.
//! 3. No force push and no history rewriting, ever.
//! 4. Each app commits only its own subfolder ([`FondFolder::commit_app`]).
//! 5. A sudden mass deletion waits for a yes ([`CommitOptions::allow_mass_delete`]).
//! 6. A missing Fond folder is never quietly re-created ([`FondFolder::open`]).
//! 7. A backup that stops part-way leaves every file as it was: commits only add, the
//!    branch moves last, and the push is the final step.
//!
//! Two apps on one computer never back up at the same moment: every write takes
//! [`lock::BackupLock`], a file lock beside the profile that works across Flatpak sandboxes.
//!
//! Everything here blocks on disk and network: run it off the GTK thread.

pub mod error;
#[cfg(feature = "git")]
pub mod folder;
pub mod lock;
pub mod migrate;
pub mod profile;

pub use error::{BackupError, Result};
#[cfg(feature = "git")]
pub use folder::{
    Author, CommitOptions, CommitOutcome, FondFolder, Remote, SyncOutcome, DEFAULT_MAX_FILE_BYTES,
};
pub use lock::BackupLock;
pub use migrate::{copy_verified, copy_verified_leaving_out, CopyReport};
#[cfg(feature = "git")]
pub use migrate::{
    move_app_back, move_app_in, move_app_in_with, move_file_in, MoveOptions, Moved, PickedUp,
};
pub use profile::{fond_dir, validate_name, Profile};
