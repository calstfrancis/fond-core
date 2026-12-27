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
