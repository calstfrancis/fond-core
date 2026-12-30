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
    /// history, which stays in the old folder and the old repository), and anything the
    /// caller asked to leave out.
    pub left_out: Vec<String>,
}

/// Copy every file in `src` into `dst`, leaving out `.git`, then verify.
///
/// `dst` must not exist yet or be empty. Neither folder may contain the other. On a
/// mismatch, [`BackupError::CopyMismatch`] names the files, and the caller keeps using the
/// source; `dst` is left as it is for a look, since nothing in it is the only copy.
pub fn copy_verified(src: &Path, dst: &Path) -> Result<CopyReport> {
    copy_verified_leaving_out(src, dst, &[])
}

/// [`copy_verified`], also leaving out `leave_out` (paths relative to `src`, each a file or
/// a folder). They are listed in [`CopyReport::left_out`].
pub fn copy_verified_leaving_out(
    src: &Path,
    dst: &Path,
    leave_out: &[PathBuf],
) -> Result<CopyReport> {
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
            if name == ".git" || leave_out.iter().any(|l| rel_child.starts_with(l)) {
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
    /// Files copied in (for a pick-up: added and updated).
    pub files: usize,
    /// Whether this move started the Fond folder.
    pub created_folder: bool,
    /// The app's folder in the Fond folder already had files (an earlier move, or another
    /// computer's), and the move picked that copy up instead of starting a new one.
    pub picked_up: Option<PickedUp>,
}

/// How a move picked up a copy already in the Fond folder. Paths are relative to the app's
/// folder. Nothing in the old folder changed, and no file in the Fond copy was removed.
#[cfg(feature = "git")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickedUp {
    /// Changed in the old folder since the Fond copy was made, and taken from it. Each
    /// version they replaced was already in the Fond folder's history.
    pub updated: Vec<String>,
    /// Only in the old folder: copied in.
    pub added: Vec<String>,
    /// Changed only in the Fond copy since it was made: kept as they are there.
    pub kept_newer: Vec<String>,
    /// Only in the Fond copy: kept. (Files made there, or removed from the old folder since.)
    pub kept: Vec<String>,
}

/// How a move treats an app's files.
#[cfg(feature = "git")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveOptions {
    /// Folders in the app's folder (`.kartoteka`) that hold only what the app rebuilds by
    /// itself, such as a search index or a cache. When picking up an earlier copy, a file
    /// there that differs is taken from the old folder, to match the rest of the old work.
    pub derived: Vec<PathBuf>,
    /// Files or folders in the old folder (relative to it) that stay out of the move: another
    /// app's file that only happens to sit there, say. Picking up an earlier copy leaves the
    /// same paths alone on both sides: nothing there is copied, compared or removed.
    pub leave_out: Vec<PathBuf>,
}

/// Move an app in: copy `old` into the Fond folder's `app` subfolder (leaving out `.git`),
/// check every file, commit it, and record `old` in the profile's `moved_from`.
///
/// The Fond folder is started here only when nothing has used it yet (no backup repository,
/// no app moved in). A Fond folder that should exist but doesn't stops the move. When the
/// `app` subfolder already has files (the app moved in before and back out, or another
/// computer moved it in), the move picks that copy up: see [`move_app_in_with`]. `old` is
/// only read.
#[cfg(feature = "git")]
pub fn move_app_in(
    fond_dir: &Path,
    app: &str,
    old: &Path,
    author: &crate::Author,
) -> Result<Moved> {
    move_app_in_with(fond_dir, app, old, author, &MoveOptions::default())
}

/// [`move_app_in`], with options.
///
/// Picking up a copy already in the Fond folder compares each file three ways: the old
/// folder, the Fond copy, and the Fond copy as it was when the app last moved in (the
/// "base"). A file the same on both sides stays. A file only in the old folder is copied in.
/// A file only in the Fond copy is kept. A file that changed only in the old folder is taken
/// from it, but only when the version it replaces is the one in the Fond folder's last
/// backup, so nothing that isn't already in its history is replaced. A file that changed only
/// in the Fond copy is kept. A file that changed on both sides, or that can't be told apart,
/// stops the move with [`BackupError::ChangedInBoth`] before anything is written.
#[cfg(feature = "git")]
pub fn move_app_in_with(
    fond_dir: &Path,
    app: &str,
    old: &Path,
    author: &crate::Author,
    opts: &MoveOptions,
) -> Result<Moved> {
    use crate::CommitOptions;
    let (root, folder, created_folder) = folder_for_move(fond_dir, app, author)?;
    let dir = folder.app_dir(app)?;
    let has_files = dir.is_dir() && std::fs::read_dir(&dir)?.next().is_some();
    let (files, picked_up) = if has_files && old.is_dir() {
        let picked = pick_up(fond_dir, &root, app, &dir, old, opts)?;
        (picked.added.len() + picked.updated.len(), Some(picked))
    } else if has_files {
        // Nothing to bring: the copy in the Fond folder is the app's work.
        (
            0,
            Some(PickedUp {
                kept: list_files(&dir)?
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                ..PickedUp::default()
            }),
        )
    } else if old.is_dir() {
        (
            copy_verified_leaving_out(old, &dir, &opts.leave_out)?.files,
            None,
        )
    } else {
        folder.ensure_app_dir(app)?;
        (0, None)
    };
    folder.commit_app(app, author, &CommitOptions::default())?;
    record_move(fond_dir, &root, app, old)?;
    Ok(Moved {
        root,
        dir,
        files,
        created_folder,
        picked_up,
    })
}

/// Move one file in, for an app whose data is a single file that sits in another app's folder
/// (Skrizhal's `cv-elements.yaml` in Zerkalo's): copy `old_file` into the Fond folder's `app`
/// subfolder under the same name, check it byte for byte, commit it, and record `old_file` in
/// the profile's `moved_from`. Otherwise as [`move_app_in`]: the Fond folder is started only
/// when nothing has used it yet, a file already there is picked up by the same three-way rule,
/// and `old_file` is only read. [`Moved::dir`] is the app's subfolder; the file is
/// `dir.join(old_file's name)`.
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
    let rel = PathBuf::from(name);
    let mut picked_up = None;
    let mut files = 1;
    if std::fs::symlink_metadata(&target).is_ok() {
        let _lock = crate::BackupLock::acquire(fond_dir, LOCK_WAIT)?;
        let repo = git2::Repository::open(&root)?;
        let head = repo.head()?.peel_to_tree()?;
        let base = base_tree(&repo, fond_dir, app)?;
        let mut picked = PickedUp::default();
        let here = blob_id(&target)?;
        let there = blob_id(old_file)?;
        let in_base = base.as_ref().and_then(|t| entry_id(t, app, &rel));
        let in_head = entry_id(&head, app, &rel);
        let shown = rel.to_string_lossy().into_owned();
        if here == there {
            files = 0;
        } else if Some(here) == in_base && Some(here) == in_head {
            place(&std::fs::symlink_metadata(old_file)?, old_file, &target)?;
            picked.updated.push(shown);
        } else if Some(there) == in_base {
            picked.kept_newer.push(shown);
            files = 0;
        } else {
            return Err(BackupError::ChangedInBoth(vec![shown]));
        }
        picked_up = Some(picked);
    } else {
        let part = dir.join(format!(".{}.part", name.to_string_lossy()));
        std::fs::write(&part, &source)?;
        if blake3::hash(&std::fs::read(&part)?) != blake3::hash(&source) {
            let _ = std::fs::remove_file(&part);
            return Err(BackupError::CopyMismatch(vec![name
                .to_string_lossy()
                .into_owned()]));
        }
        std::fs::rename(&part, &target)?;
    }
    folder.commit_app(app, author, &CommitOptions::default())?;
    record_move(fond_dir, &root, app, old_file)?;
    Ok(Moved {
        root,
        dir,
        files,
        created_folder,
        picked_up,
    })
}

#[cfg(feature = "git")]
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// What to do with one file when picking up a copy.
#[cfg(feature = "git")]
enum Step {
    Add,
    Update,
}

/// Bring the old folder's work into the copy already at `dir`, by the three-way rule in
/// [`move_app_in_with`]. Reads everything first and writes only once no file is in doubt.
#[cfg(feature = "git")]
fn pick_up(
    fond_dir: &Path,
    root: &Path,
    app: &str,
    dir: &Path,
    old: &Path,
    opts: &MoveOptions,
) -> Result<PickedUp> {
    let old_c = std::fs::canonicalize(old)?;
    let dir_c = std::fs::canonicalize(dir)?;
    if dir_c.starts_with(&old_c) || old_c.starts_with(&dir_c) {
        return Err(BackupError::TargetNotEmpty(dir.to_path_buf()));
    }
    // Held while reading and writing, so another app's sync can't change the copy under us.
    let _lock = crate::BackupLock::acquire(fond_dir, LOCK_WAIT)?;
    let repo = git2::Repository::open(root)?;
    let head = repo.head()?.peel_to_tree()?;
    let base = base_tree(&repo, fond_dir, app)?;

    let left_out = |rel: &PathBuf| opts.leave_out.iter().any(|l| rel.starts_with(l));
    let old_files: BTreeSet<PathBuf> = list_entries(old, false)?
        .into_iter()
        .filter(|r| !left_out(r))
        .collect();
    let fond_files: BTreeSet<PathBuf> = list_entries(dir, true)?
        .into_iter()
        .filter(|r| !left_out(r))
        .collect();
    let derived = |rel: &Path| opts.derived.iter().any(|d| rel.starts_with(d));

    let mut picked = PickedUp::default();
    let mut steps: Vec<(PathBuf, Step)> = Vec::new();
    let mut doubtful = Vec::new();
    for rel in old_files.union(&fond_files) {
        let shown = rel.to_string_lossy().into_owned();
        match (old_files.contains(rel), fond_files.contains(rel)) {
            (true, true) => {
                let a = old.join(rel);
                let b = dir.join(rel);
                let a_link = std::fs::symlink_metadata(&a)?.file_type().is_symlink();
                let b_link = std::fs::symlink_metadata(&b)?.file_type().is_symlink();
                let there = blob_id(&a)?;
                let here = blob_id(&b)?;
                if there == here && a_link == b_link {
                    continue;
                }
                if derived(rel) {
                    steps.push((rel.clone(), Step::Update));
                    picked.updated.push(shown);
                    continue;
                }
                let in_base = base.as_ref().and_then(|t| entry_id(t, app, rel));
                let in_head = entry_id(&head, app, rel);
                if a_link == b_link && Some(here) == in_base && Some(here) == in_head {
                    steps.push((rel.clone(), Step::Update));
                    picked.updated.push(shown);
                } else if a_link == b_link && Some(there) == in_base {
                    picked.kept_newer.push(shown);
                } else {
                    doubtful.push(shown);
                }
            }
            (true, false) => {
                // Something in the copy in the way of the new file (a folder of that name, or
                // a file where a folder should be) can't be settled without a person.
                let blocked = std::fs::symlink_metadata(dir.join(rel)).is_ok()
                    || rel.ancestors().skip(1).any(|a| {
                        !a.as_os_str().is_empty()
                            && std::fs::symlink_metadata(dir.join(a)).is_ok_and(|m| !m.is_dir())
                    });
                if blocked {
                    doubtful.push(shown);
                } else {
                    steps.push((rel.clone(), Step::Add));
                    picked.added.push(shown);
                }
            }
            (false, true) => {
                // A folder in the old copy where the Fond copy has a file: in doubt.
                if old.join(rel).is_dir() {
                    doubtful.push(shown);
                } else {
                    picked.kept.push(shown);
                }
            }
            (false, false) => unreachable!(),
        }
    }
    if !doubtful.is_empty() {
        doubtful.sort();
        return Err(BackupError::ChangedInBoth(doubtful));
    }

    for (rel, step) in &steps {
        let from = old.join(rel);
        let to = dir.join(rel);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if matches!(step, Step::Add) && std::fs::symlink_metadata(&to).is_ok() {
            return Err(BackupError::TargetNotEmpty(to));
        }
        place(&std::fs::symlink_metadata(&from)?, &from, &to)?;
    }

    let mut bad = Vec::new();
    for (rel, _) in &steps {
        if blob_id(&old.join(rel))? != blob_id(&dir.join(rel)).unwrap_or(git2::Oid::ZERO_SHA1) {
            bad.push(rel.to_string_lossy().into_owned());
        }
    }
    if !bad.is_empty() {
        return Err(BackupError::CopyMismatch(bad));
    }
    for list in [
        &mut picked.updated,
        &mut picked.added,
        &mut picked.kept_newer,
        &mut picked.kept,
    ] {
        list.sort();
    }
    Ok(picked)
}

/// Put `from` at `to`: written beside it under a temporary name, checked, then renamed over
/// it, so `to` is always either the version it had or the new one, never half.
#[cfg(feature = "git")]
fn place(meta: &std::fs::Metadata, from: &Path, to: &Path) -> Result<()> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let parent = to.parent().unwrap_or(Path::new("."));
    let mut part = parent.join(format!(".{name}.fond.part"));
    let mut n = 1;
    while std::fs::symlink_metadata(&part).is_ok() {
        part = parent.join(format!(".{name}.fond{n}.part"));
        n += 1;
    }
    if meta.file_type().is_symlink() {
        copy_link(from, &part)?;
    } else {
        std::fs::copy(from, &part)?;
        std::fs::File::open(&part)?.sync_all()?;
    }
    if blob_id(&part)? != blob_id(from)? {
        let _ = std::fs::remove_file(&part);
        return Err(BackupError::CopyMismatch(vec![to
            .to_string_lossy()
            .into_owned()]));
    }
    std::fs::rename(&part, to)?;
    Ok(())
}

/// Every file and link under `root`, relative to it, leaving out `.git` folders. With
/// `refuse_git`, a `.git` is an error instead: inside the Fond folder it would be a nested
/// repository.
#[cfg(feature = "git")]
fn list_entries(root: &Path, refuse_git: bool) -> Result<BTreeSet<PathBuf>> {
    let mut out = BTreeSet::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in std::fs::read_dir(root.join(&rel))? {
            let entry = entry?;
            let rel_child = rel.join(entry.file_name());
            if entry.file_name() == ".git" {
                if refuse_git {
                    return Err(BackupError::NestedRepo(root.join(&rel)));
                }
                continue;
            }
            if entry.file_type()?.is_dir() {
                stack.push(rel_child);
            } else {
                out.insert(rel_child);
            }
        }
    }
    Ok(out)
}

/// The git blob id of a file's content, or of a link's target.
#[cfg(feature = "git")]
fn blob_id(path: &Path) -> Result<git2::Oid> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)?;
        Ok(git2::Oid::hash_object(
            git2::ObjectType::Blob,
            target.to_string_lossy().as_bytes(),
        )?)
    } else {
        Ok(git2::Oid::hash_file(git2::ObjectType::Blob, path)?)
    }
}

/// The blob at `app/rel` in `tree`, if it is a file there.
#[cfg(feature = "git")]
fn entry_id(tree: &git2::Tree, app: &str, rel: &Path) -> Option<git2::Oid> {
    let entry = tree.get_path(&Path::new(app).join(rel)).ok()?;
    (entry.kind() == Some(git2::ObjectType::Blob)).then(|| entry.id())
}

/// The Fond copy as it was when `app` last moved in on this computer: the commit recorded in
/// the profile, if it is in the history, otherwise the newest commit on `main` that brought
/// the app's folder in.
#[cfg(feature = "git")]
fn base_tree<'r>(
    repo: &'r git2::Repository,
    fond_dir: &Path,
    app: &str,
) -> Result<Option<git2::Tree<'r>>> {
    let head = repo.head()?.peel_to_commit()?;
    let recorded = crate::Profile::load(fond_dir)?
        .and_then(|p| p.moved_in_at.get(app).cloned())
        .and_then(|id| git2::Oid::from_str(&id).ok());
    if let Some(id) = recorded {
        if let Ok(commit) = repo.find_commit(id) {
            if id == head.id() || repo.graph_descendant_of(head.id(), id)? {
                return Ok(Some(commit.tree()?));
            }
        }
    }
    let mut walk = repo.revwalk()?;
    walk.push(head.id())?;
    walk.simplify_first_parent()?;
    for oid in walk.take(5000) {
        let commit = repo.find_commit(oid?)?;
        let here = commit.tree()?.get_name(app).is_some();
        let before = match commit.parent(0) {
            Ok(parent) => parent.tree()?.get_name(app).is_some(),
            Err(_) => false,
        };
        if here && !before {
            return Ok(Some(commit.tree()?));
        }
    }
    Ok(None)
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

/// Record that `app` moved in from `old`, and the Fond folder's commit it moved in at (the
/// base for picking the copy up again), reading the profile again just before writing it:
/// another app may have saved since.
#[cfg(feature = "git")]
fn record_move(fond_dir: &Path, root: &Path, app: &str, old: &Path) -> Result<()> {
    let at = git2::Repository::open(root)?
        .head()?
        .target()
        .map(|id| id.to_string());
    let mut latest = crate::Profile::load(fond_dir)?
        .ok_or_else(|| BackupError::Profile("the Fond profile went away during the move".into()))?;
    latest.moved_from.insert(app.to_string(), old.to_path_buf());
    if let Some(at) = at {
        latest.moved_in_at.insert(app.to_string(), at);
    }
    latest.started = true;
    latest.save(fond_dir)?;
    Ok(())
}

/// Undo a move: forget it in the profile and return the old folder, so the app can point back
/// at it. Nothing is deleted: the copy in the Fond folder stays, and moving in again picks it
/// up ([`move_app_in_with`]).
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
