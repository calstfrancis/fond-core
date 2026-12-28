//! Moving an app's existing folder into the Fond folder: a copy, never a move. The source is
//! only ever read. Every file is checked byte for byte (BLAKE3) after copying, and the set of
//! files on both sides is compared, before the caller switches the app over.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::error::{BackupError, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyReport {
    /// Files copied and verified.
    pub files: usize,
    pub bytes: u64,
    /// Left out on purpose, relative to the source: `.git` folders (the old backup's
    /// history, which stays in the old folder and the old repository).
    pub left_out: Vec<String>,
}

/// Copy every file in `src` into `dst`, leaving out `.git`, then verify.
///
/// `dst` must not exist yet or be empty. Neither folder may contain the other. On a
/// mismatch, [`BackupError::CopyMismatch`] names the files, and the caller keeps using the
/// source; `dst` is left as it is for a look, since nothing in it is the only copy.
pub fn copy_verified(src: &Path, dst: &Path) -> Result<CopyReport> {
    if !src.is_dir() {
        return Err(BackupError::FolderMissing(src.to_path_buf()));
    }
    if dst.exists() && std::fs::read_dir(dst)?.next().is_some() {
        return Err(BackupError::TargetNotEmpty(dst.to_path_buf()));
    }
    let src_c = std::fs::canonicalize(src)?;
    if let Some(parent) = dst.parent().filter(|p| p.exists()) {
        let dst_c = std::fs::canonicalize(parent)?.join(dst.file_name().unwrap_or_default());
        if dst_c.starts_with(&src_c) || src_c.starts_with(&dst_c) {
            return Err(BackupError::TargetNotEmpty(dst.to_path_buf()));
        }
    }

    let mut report = CopyReport::default();
    let mut copied = BTreeSet::new();
    std::fs::create_dir_all(dst)?;
    let mut stack: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in std::fs::read_dir(src.join(&rel))? {
            let entry = entry?;
            let name = entry.file_name();
            let rel_child = rel.join(&name);
            if name == ".git" {
                report
                    .left_out
                    .push(rel_child.to_string_lossy().into_owned());
                continue;
            }
            let ty = entry.file_type()?;
            let to = dst.join(&rel_child);
            if ty.is_dir() {
                std::fs::create_dir_all(&to)?;
                stack.push(rel_child);
            } else if ty.is_symlink() {
                copy_link(&entry.path(), &to)?;
                copied.insert(rel_child);
            } else {
                report.bytes += std::fs::copy(entry.path(), &to)?;
                report.files += 1;
                copied.insert(rel_child);
            }
        }
    }

    let mut bad = Vec::new();
    for rel in &copied {
        let a = src.join(rel);
        if std::fs::symlink_metadata(&a)?.file_type().is_symlink() {
            if std::fs::read_link(&a).ok() != std::fs::read_link(dst.join(rel)).ok() {
                bad.push(rel.to_string_lossy().into_owned());
            }
        } else if hash(&a)? != hash(&dst.join(rel)).unwrap_or_default() {
            bad.push(rel.to_string_lossy().into_owned());
        }
    }
    let on_dst = list_files(dst)?;
    for extra in on_dst.difference(&copied) {
        bad.push(extra.to_string_lossy().into_owned());
    }
    for missing in copied.difference(&on_dst) {
        bad.push(missing.to_string_lossy().into_owned());
    }
    if !bad.is_empty() {
        bad.sort();
        bad.dedup();
        return Err(BackupError::CopyMismatch(bad));
    }
    report.left_out.sort();
    Ok(report)
}

fn hash(p: &Path) -> Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    let mut f = std::fs::File::open(p)?;
    std::io::copy(&mut f, &mut hasher)?;
    Ok(*hasher.finalize().as_bytes())
}

fn list_files(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut out = BTreeSet::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in std::fs::read_dir(root.join(&rel))? {
            let entry = entry?;
            let rel_child = rel.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                stack.push(rel_child);
            } else {
                out.insert(rel_child);
            }
        }
    }
    Ok(out)
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> Result<()> {
    std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
    Ok(())
}

#[cfg(not(unix))]
fn copy_link(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to)?;
    Ok(())
}

/// What [`move_app_in`] did.
#[cfg(feature = "git")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The Fond folder.
    pub root: PathBuf,
    /// The app's folder in it.
    pub dir: PathBuf,
    pub files: usize,
    /// Whether this move started the Fond folder.
    pub created_folder: bool,
}

/// Move an app in: copy `old` into the Fond folder's `app` subfolder (leaving out `.git`),
/// check every file, commit it, and record `old` in the profile's `moved_from`.
///
/// The Fond folder is started here only when nothing has used it yet (no backup repository,
/// no app moved in). A Fond folder that should exist but doesn't stops the move, as does an
/// `app` subfolder that already has files. `old` is only read.
#[cfg(feature = "git")]
pub fn move_app_in(
    fond_dir: &Path,
    app: &str,
    old: &Path,
    author: &crate::Author,
) -> Result<Moved> {
    use crate::CommitOptions;
    let (root, folder, created_folder) = folder_for_move(fond_dir, app, author)?;
    let dir = folder.app_dir(app)?;
    let files = if old.is_dir() {
        copy_verified(old, &dir)?.files
    } else {
        folder.ensure_app_dir(app)?;
        0
    };
    folder.commit_app(app, author, &CommitOptions::default())?;
    record_move(fond_dir, app, old)?;
    Ok(Moved {
        root,
        dir,
        files,
        created_folder,
    })
}

/// Move one file in, for an app whose data is a single file that sits in another app's folder
/// (Skrizhal's `cv-elements.yaml` in Zerkalo's): copy `old_file` into the Fond folder's `app`
/// subfolder under the same name, check it byte for byte, commit it, and record `old_file` in
/// the profile's `moved_from`. Otherwise as [`move_app_in`]: the Fond folder is started only
/// when nothing has used it yet, a file already there stops the move, and `old_file` is only
/// read. [`Moved::dir`] is the app's subfolder; the file is `dir.join(old_file's name)`.
#[cfg(feature = "git")]
pub fn move_file_in(
    fond_dir: &Path,
    app: &str,
    old_file: &Path,
    author: &crate::Author,
) -> Result<Moved> {
    use crate::CommitOptions;
    let name = old_file
        .file_name()
        .ok_or_else(|| BackupError::Io(std::io::Error::other("the file has no name")))?;
    let source = std::fs::read(old_file)?;
    let (root, folder, created_folder) = folder_for_move(fond_dir, app, author)?;
    let dir = folder.ensure_app_dir(app)?;
    let target = dir.join(name);
    if target.exists() {
        return Err(BackupError::TargetNotEmpty(target));
    }
    let part = dir.join(format!(".{}.part", name.to_string_lossy()));
    std::fs::write(&part, &source)?;
    if blake3::hash(&std::fs::read(&part)?) != blake3::hash(&source) {
        let _ = std::fs::remove_file(&part);
        return Err(BackupError::CopyMismatch(vec![name
            .to_string_lossy()
            .into_owned()]));
    }
    std::fs::rename(&part, &target)?;
    folder.commit_app(app, author, &CommitOptions::default())?;
    record_move(fond_dir, app, old_file)?;
    Ok(Moved {
        root,
        dir,
        files: 1,
        created_folder,
    })
}

/// The Fond folder a move goes into: opened, or started when nothing has used it yet.
#[cfg(feature = "git")]
fn folder_for_move(
    fond_dir: &Path,
    app: &str,
    author: &crate::Author,
) -> Result<(PathBuf, crate::FondFolder, bool)> {
    use crate::{FondFolder, Profile};
    let profile = Profile::load(fond_dir)?.ok_or_else(|| {
        BackupError::Profile("choose a Fond name first, in Porog (menu, Your Fond)".into())
    })?;
    if profile.moved_from.contains_key(app) {
        return Err(BackupError::Profile(format!(
            "{app} is already in your Fond folder"
        )));
    }
    let root = profile.folder.clone();
    if root.is_dir() {
        Ok((root.clone(), FondFolder::open(&root, fond_dir)?, false))
    } else if profile.untouched() {
        let folder = FondFolder::create(&root, fond_dir, &profile.name, author)?;
        Ok((root, folder, true))
    } else {
        Err(BackupError::FolderMissing(root))
    }
}

/// Record that `app` moved in from `old`, reading the profile again just before writing it:
/// another app may have saved since.
#[cfg(feature = "git")]
fn record_move(fond_dir: &Path, app: &str, old: &Path) -> Result<()> {
    let mut latest = crate::Profile::load(fond_dir)?
        .ok_or_else(|| BackupError::Profile("the Fond profile went away during the move".into()))?;
    latest.moved_from.insert(app.to_string(), old.to_path_buf());
    latest.started = true;
    latest.save(fond_dir)?;
    Ok(())
}

/// Undo a move: forget it in the profile and return the old folder, so the app can point back
/// at it. Nothing is deleted: the copy in the Fond folder stays.
#[cfg(feature = "git")]
pub fn move_app_back(fond_dir: &Path, app: &str) -> Result<Option<PathBuf>> {
    let Some(mut p) = crate::Profile::load(fond_dir)? else {
        return Ok(None);
    };
    let old = p.moved_from.remove(app);
    if old.is_some() {
        p.save(fond_dir)?;
    }
    Ok(old)
}
