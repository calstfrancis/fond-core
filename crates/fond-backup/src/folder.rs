//! The Fond folder: one git repository whose top level holds a subfolder per app. Each app
//! commits only its own subfolder; any app's sync brings in what other computers did and
//! pushes everything this computer committed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use git2::{
    build::CheckoutBuilder, Cred, Delta, DiffOptions, ErrorClass, ErrorCode, FetchOptions, Oid,
    PushOptions, RemoteCallbacks, Repository, RepositoryInitOptions, Status, StatusOptions, Tree,
};

use crate::error::{BackupError, Result};
use crate::lock::BackupLock;

/// The branch a Fond folder uses.
pub const BRANCH: &str = "main";
const REMOTE: &str = "origin";
/// The README every Fond folder has; its first line marks the folder as a Fond folder.
pub const README: &str = "README.md";
pub const README_MARK: &str = "# Fond folder";
const GITIGNORE_TEXT: &str = "# Half-written files from a save in progress\n*.part\n*.tmp\n~*\n";
/// GitHub refuses files over 100 MB, so a larger file is left out of the backup and named,
/// instead of failing every backup after it.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 95 * 1024 * 1024;
/// How long a backup waits for another app's backup to finish.
const LOCK_WAIT: Duration = Duration::from_secs(120);

/// Who a backup commit is from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    pub email: String,
}

/// Where backups go, and the token to reach it (`None` for a local path, as in tests).
#[derive(Debug, Clone)]
pub struct Remote {
    pub url: String,
    pub token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CommitOptions {
    /// The person said yes to recording that most of the app's files were deleted.
    pub allow_mass_delete: bool,
    /// Files larger than this are left out and listed in [`CommitOutcome::too_large`].
    pub max_file_bytes: u64,
}

impl Default for CommitOptions {
    fn default() -> Self {
        CommitOptions {
            allow_mass_delete: false,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitOutcome {
    /// The new commit, or `None` when nothing in the app's folder had changed.
    pub commit: Option<String>,
    /// Files left out because they are too large for GitHub, relative to the Fond folder.
    pub too_large: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncOutcome {
    /// Files that arrived or changed from another computer, relative to the Fond folder.
    pub brought_in: Vec<String>,
    /// Whether GitHub now has everything committed here.
    pub pushed: bool,
}

pub struct FondFolder {
    root: PathBuf,
    lock_dir: PathBuf,
}

impl FondFolder {
    /// Start a new, empty Fond folder at `root`, with its README and `.gitignore` as the
    /// first commit. Refuses a folder that already has anything in it.
    pub fn create(root: &Path, lock_dir: &Path, name: &str, author: &Author) -> Result<FondFolder> {
        let name = crate::profile::validate_name(name)?;
        if root.exists() && std::fs::read_dir(root)?.next().is_some() {
            return Err(BackupError::TargetNotEmpty(root.to_path_buf()));
        }
        let _lock = BackupLock::acquire(lock_dir, LOCK_WAIT)?;
        std::fs::create_dir_all(root)?;
        let mut opts = RepositoryInitOptions::new();
        opts.initial_head(BRANCH).no_reinit(true);
        let repo = Repository::init_opts(root, &opts)?;
        std::fs::write(root.join(README), readme_text(&name))?;
        std::fs::write(root.join(".gitignore"), GITIGNORE_TEXT)?;
        let mut index = repo.index()?;
        index.add_path(Path::new(README))?;
        index.add_path(Path::new(".gitignore"))?;
        index.write()?;
        let tree = repo.find_tree(index.write_tree()?)?;
        let sig = git2::Signature::now(&author.name, &author.email)?;
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            "Start the Fond folder",
            &tree,
            &[],
        )?;
        Ok(FondFolder {
            root: root.to_path_buf(),
            lock_dir: lock_dir.to_path_buf(),
        })
    }

    /// Set up a second computer: clone an existing Fond repository into `root`, which must
    /// be empty or not yet exist.
    pub fn clone_into(root: &Path, lock_dir: &Path, remote: &Remote) -> Result<FondFolder> {
        if root.exists() && std::fs::read_dir(root)?.next().is_some() {
            return Err(BackupError::TargetNotEmpty(root.to_path_buf()));
        }
        let _lock = BackupLock::acquire(lock_dir, LOCK_WAIT)?;
        let mut builder = git2::build::RepoBuilder::new();
        builder.fetch_options(fetch_options(remote.token.as_deref()));
        builder.branch(BRANCH);
        builder.clone(&remote.url, root).map_err(classify)?;
        drop(_lock);
        FondFolder::open(root, lock_dir)
    }

    /// Open the Fond folder at `root`. Never creates anything: a missing folder is
    /// [`BackupError::FolderMissing`], so new work is never saved into an empty stand-in.
    pub fn open(root: &Path, lock_dir: &Path) -> Result<FondFolder> {
        if !root.is_dir() {
            return Err(BackupError::FolderMissing(root.to_path_buf()));
        }
        let not_fond = || BackupError::NotAFondFolder(root.to_path_buf());
        // Repository::open, not discover: a folder inside some other repository is not a
        // Fond folder just because a parent has a .git.
        let repo = Repository::open(root).map_err(|_| not_fond())?;
        let workdir = repo.workdir().ok_or_else(not_fond)?;
        if canon(workdir) != canon(root) {
            return Err(not_fond());
        }
        let readme = std::fs::read_to_string(root.join(README)).map_err(|_| not_fond())?;
        if readme.lines().next().map(str::trim) != Some(README_MARK) {
            return Err(not_fond());
        }
        Ok(FondFolder {
            root: root.to_path_buf(),
            lock_dir: lock_dir.to_path_buf(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The subfolder for `app` (`Zerkalo`). Doesn't create it.
    pub fn app_dir(&self, app: &str) -> Result<PathBuf> {
        check_app(app)?;
        Ok(self.root.join(app))
    }

    /// The subfolder for `app`, created if missing. The Fond folder itself must exist.
    pub fn ensure_app_dir(&self, app: &str) -> Result<PathBuf> {
        if !self.root.is_dir() {
            return Err(BackupError::FolderMissing(self.root.clone()));
        }
        let dir = self.app_dir(app)?;
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Point backups at `url`.
    pub fn set_remote(&self, url: &str) -> Result<()> {
        let _lock = BackupLock::acquire(&self.lock_dir, LOCK_WAIT)?;
        let repo = self.repo()?;
        if repo.find_remote(REMOTE).is_ok() {
            repo.remote_set_url(REMOTE, url)?;
        } else {
            repo.remote(REMOTE, url)?;
        }
        Ok(())
    }

    pub fn remote_url(&self) -> Option<String> {
        let repo = self.repo().ok()?;
        let remote = repo.find_remote(REMOTE).ok()?;
        remote.url().ok().map(str::to_string)
    }

    /// When `app`'s subfolder last changed in a commit, in seconds since the Unix epoch:
    /// the newest commit on `main` whose `app` subtree differs from its first parent's.
    /// `None` when no commit has touched it. Looks back at most 2000 commits. Apps show it
    /// as their last backup; another app's commit doesn't count.
    pub fn last_change(&self, app: &str) -> Result<Option<i64>> {
        check_app(app)?;
        let repo = self.repo()?;
        let Ok(head) = repo.head() else {
            return Ok(None);
        };
        let mut walk = repo.revwalk()?;
        walk.push(head.peel_to_commit()?.id())?;
        walk.simplify_first_parent()?;
        for oid in walk.take(2000) {
            let commit = repo.find_commit(oid?)?;
            let here = commit.tree()?.get_name(app).map(|e| e.id());
            let before = match commit.parent(0) {
                Ok(parent) => parent.tree()?.get_name(app).map(|e| e.id()),
                Err(_) => None,
            };
            if here != before {
                return Ok(Some(commit.time().seconds()));
            }
        }
        Ok(None)
    }

    /// Commit what changed in `app`'s subfolder, and nothing else. Other apps' files, even
    /// ones staged by hand, stay out of this commit. Returns `commit: None` when nothing
    /// changed.
    pub fn commit_app(
        &self,
        app: &str,
        author: &Author,
        opts: &CommitOptions,
    ) -> Result<CommitOutcome> {
        check_app(app)?;
        let _lock = BackupLock::acquire(&self.lock_dir, LOCK_WAIT)?;
        let repo = self.repo()?;
        let app_dir = self.root.join(app);

        if let Some(nested) = find_nested_repo(&app_dir)? {
            return Err(BackupError::NestedRepo(nested));
        }

        let head = repo.head()?.peel_to_commit()?;
        let head_tree = head.tree()?;
        let tracked = files_under(&repo, &head_tree, app)?;
        if !tracked.is_empty() && !opts.allow_mass_delete {
            let deleted = tracked
                .iter()
                .filter(|p| std::fs::symlink_metadata(self.root.join(p)).is_err())
                .count();
            let all_gone = deleted == tracked.len();
            let most_gone = tracked.len() >= 10 && deleted * 2 > tracked.len();
            if all_gone || most_gone {
                return Err(BackupError::MassDeletion {
                    app: app.to_string(),
                    deleted,
                    tracked: tracked.len(),
                });
            }
        }

        // Stage this app's folder in the repository's index, leaving big files out.
        let mut index = repo.index()?;
        index.read(true)?;
        let pathspec = [format!("{app}/")];
        let mut too_large = Vec::new();
        let max = opts.max_file_bytes;
        let root = self.root.clone();
        let mut skip_big = |path: &Path, _spec: &[u8]| -> i32 {
            match std::fs::metadata(root.join(path)) {
                Ok(m) if m.is_file() && m.len() > max => {
                    too_large.push(path.to_string_lossy().into_owned());
                    1
                }
                _ => 0,
            }
        };
        if app_dir.is_dir() {
            index.add_all(
                pathspec.iter(),
                git2::IndexAddOption::DEFAULT,
                Some(&mut skip_big),
            )?;
        }
        index.update_all(pathspec.iter(), Some(&mut skip_big))?;
        index.write()?;
        too_large.sort();
        too_large.dedup();

        // Build the commit's tree from HEAD, with only this app's subtree taken from the
        // index, so nothing else that happens to be staged can ride along.
        let staged_tree = repo.find_tree(index.write_tree()?)?;
        let mut builder = repo.treebuilder(Some(&head_tree))?;
        match staged_tree.get_name(app) {
            Some(entry) => {
                builder.insert(app, entry.id(), entry.filemode())?;
            }
            None => {
                if builder.get(app)?.is_some() {
                    builder.remove(app)?;
                }
            }
        }
        let new_tree = repo.find_tree(builder.write()?)?;
        if new_tree.id() == head_tree.id() {
            return Ok(CommitOutcome {
                commit: None,
                too_large,
            });
        }

        let changed = changed_paths(&repo, &head_tree, &new_tree)?;
        let message = commit_message(app, &changed);
        let sig = git2::Signature::now(&author.name, &author.email)?;
        let oid = repo.commit(Some("HEAD"), &sig, &sig, &message, &new_tree, &[&head])?;
        Ok(CommitOutcome {
            commit: Some(oid.to_string()),
            too_large,
        })
    }

    /// Commit exactly `paths` (relative to `app`'s subfolder) with `message`: each one as it
    /// is on disk, or as removed if it is gone. For apps that commit every save on its own
    /// (Sputnik). Nothing else is staged or committed, whatever else has changed or is
    /// staged. Returns `None` when those paths already match the last backup.
    pub fn commit_paths(
        &self,
        app: &str,
        paths: &[PathBuf],
        message: &str,
        author: &Author,
    ) -> Result<Option<String>> {
        check_app(app)?;
        let _lock = BackupLock::acquire(&self.lock_dir, LOCK_WAIT)?;
        let repo = self.repo()?;
        let head = repo.head()?.peel_to_commit()?;
        let head_tree = head.tree()?;

        // An index of its own, built from HEAD, so the repository's index (and whatever
        // another app may have staged in it) plays no part in this commit.
        let mut scratch = git2::Index::new()?;
        scratch.read_tree(&head_tree)?;
        let mut on_disk_index = repo.index()?;
        on_disk_index.read(true)?;
        for rel in paths {
            let rel = clean_relative(rel)
                .ok_or_else(|| BackupError::BadApp(rel.display().to_string()))?;
            let in_repo = Path::new(app).join(&rel);
            let full = self.root.join(&in_repo);
            match std::fs::symlink_metadata(&full) {
                Ok(meta) if meta.is_file() => {
                    let oid = repo.blob_path(&full)?;
                    let entry = index_entry(&in_repo, oid, &meta)?;
                    scratch.add(&entry)?;
                    on_disk_index.add_path(&in_repo)?;
                }
                Ok(_) => {}
                Err(_) => {
                    // Gone: remove the file, or every file under it if it was a folder.
                    scratch.remove_all([in_repo.to_string_lossy().as_ref()].iter(), None)?;
                    on_disk_index.remove_all([in_repo.to_string_lossy().as_ref()].iter(), None)?;
                }
            }
        }
        let tree = repo.find_tree(scratch.write_tree_to(&repo)?)?;
        if tree.id() == head_tree.id() {
            return Ok(None);
        }
        let sig = git2::Signature::now(&author.name, &author.email)?;
        let oid = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&head])?;
        on_disk_index.write()?;
        Ok(Some(oid.to_string()))
    }

    /// Bring in what other computers backed up, then push everything committed here.
    ///
    /// - GitHub behind or level: push.
    /// - GitHub ahead: fast-forward, writing only files unchanged here.
    /// - Both changed: merge only if no file changed on both sides; otherwise stop with
    ///   [`BackupError::BothChanged`] and write nothing.
    ///
    /// Never forces a push and never rewrites a commit.
    pub fn sync(&self, remote: &Remote, author: &Author) -> Result<SyncOutcome> {
        let _lock = BackupLock::acquire(&self.lock_dir, LOCK_WAIT)?;
        let repo = self.repo()?;
        self.set_remote_unlocked(&repo, &remote.url)?;

        {
            let mut r = repo.find_remote(REMOTE)?;
            let refspec = format!("+refs/heads/{BRANCH}:refs/remotes/{REMOTE}/{BRANCH}");
            r.fetch(
                &[refspec.as_str()],
                Some(&mut fetch_options(remote.token.as_deref())),
                None,
            )
            .map_err(classify)?;
        }

        let local = repo.head()?.peel_to_commit()?;
        let remote_ref = format!("refs/remotes/{REMOTE}/{BRANCH}");
        let theirs = match repo.find_reference(&remote_ref) {
            Ok(r) => Some(r.peel_to_commit()?),
            Err(e) if e.code() == ErrorCode::NotFound => None,
            Err(e) => return Err(e.into()),
        };

        let mut brought_in = Vec::new();
        if let Some(theirs) = theirs {
            if theirs.id() != local.id() && !repo.graph_descendant_of(local.id(), theirs.id())? {
                let target = if repo.graph_descendant_of(theirs.id(), local.id())? {
                    theirs.id()
                } else {
                    self.merge_without_overlap(&repo, &local, &theirs, author)?
                };
                brought_in = self.apply(&repo, local.id(), target)?;
            }
        }

        push(&repo, remote.token.as_deref())?;
        Ok(SyncOutcome {
            brought_in,
            pushed: true,
        })
    }

    fn merge_without_overlap(
        &self,
        repo: &Repository,
        local: &git2::Commit,
        theirs: &git2::Commit,
        author: &Author,
    ) -> Result<Oid> {
        // Two computers that each started a Fond folder of the same name (the second before
        // it had fetched the first) share no history. They are joined like any other two
        // sides, against an empty starting point: the shared README and .gitignore are the
        // same on both, so only real differences stop the merge.
        let base_tree = match repo.merge_base(local.id(), theirs.id()) {
            Ok(base) => repo.find_commit(base)?.tree()?,
            Err(e) if e.code() == ErrorCode::NotFound => {
                repo.find_tree(repo.treebuilder(None)?.write()?)?
            }
            Err(e) => return Err(e.into()),
        };
        let local_tree = local.tree()?;
        let their_tree = theirs.tree()?;
        let ours: BTreeSet<String> = changed_paths(repo, &base_tree, &local_tree)?
            .into_iter()
            .collect();
        // A path changed on both sides to the very same content isn't a disagreement.
        let same = |p: &str| {
            let at = |t: &Tree| t.get_path(Path::new(p)).ok().map(|e| e.id());
            at(&local_tree) == at(&their_tree)
        };
        let both: Vec<String> = changed_paths(repo, &base_tree, &their_tree)?
            .into_iter()
            .filter(|p| ours.contains(p) && !same(p))
            .collect();
        if !both.is_empty() {
            return Err(BackupError::BothChanged(both));
        }
        let mut merged = repo.merge_trees(&base_tree, &local_tree, &their_tree, None)?;
        if merged.has_conflicts() {
            let names = merged
                .conflicts()?
                .filter_map(|c| c.ok())
                .filter_map(|c| c.our.or(c.their).or(c.ancestor))
                .map(|e| String::from_utf8_lossy(&e.path).into_owned())
                .collect();
            return Err(BackupError::BothChanged(names));
        }
        let tree = repo.find_tree(merged.write_tree_to(repo)?)?;
        let sig = git2::Signature::now(&author.name, &author.email)?;
        // Not on any branch yet: the branch moves only after the files are in place.
        Ok(repo.commit(
            None,
            &sig,
            &sig,
            "Bring in backups from another computer",
            &tree,
            &[local, theirs],
        )?)
    }

    /// Put `target`'s files in place and then move the branch to it. Files the target
    /// changes must be unchanged here (or already equal to the target's), or nothing is
    /// written. If the app stops between the checkout and the branch move, the next sync
    /// finds the files already right and only moves the branch.
    fn apply(&self, repo: &Repository, head: Oid, target: Oid) -> Result<Vec<String>> {
        let head_tree = repo.find_commit(head)?.tree()?;
        let target_tree = repo.find_commit(target)?.tree()?;
        let incoming = changed_paths(repo, &head_tree, &target_tree)?;

        let dirty = dirty_paths(repo)?;
        let in_the_way: Vec<String> = incoming
            .iter()
            .filter(|p| dirty.contains(*p))
            .filter(|p| !matches_tree(repo, &target_tree, &self.root, p))
            .cloned()
            .collect();
        if !in_the_way.is_empty() {
            return Err(BackupError::LocalEditsInTheWay(in_the_way));
        }

        // Safe checkout: a file is only written if it still matches HEAD. Files in the way
        // were checked above and already hold the target's content, so they are left as
        // they are rather than stopping the whole checkout. If an app saves a file in the
        // instant between the check and here, that file is skipped too: the edit stays, and
        // its app's next backup records it.
        let mut checkout = CheckoutBuilder::new();
        checkout.safe().allow_conflicts(true);
        repo.checkout_tree(target_tree.as_object(), Some(&mut checkout))?;

        let branch = format!("refs/heads/{BRANCH}");
        match repo.reference_matching(&branch, target, true, head, "fond-backup: bring in") {
            Ok(_) => {}
            Err(e) if e.code() == ErrorCode::Modified => return Err(BackupError::HeadMoved),
            Err(e) => return Err(e.into()),
        }
        Ok(incoming)
    }

    fn repo(&self) -> Result<Repository> {
        if !self.root.is_dir() {
            return Err(BackupError::FolderMissing(self.root.clone()));
        }
        Repository::open(&self.root).map_err(|_| BackupError::NotAFondFolder(self.root.clone()))
    }

    fn set_remote_unlocked(&self, repo: &Repository, url: &str) -> Result<()> {
        match repo.find_remote(REMOTE) {
            Ok(r) if r.url().ok() == Some(url) => Ok(()),
            Ok(_) => Ok(repo.remote_set_url(REMOTE, url)?),
            Err(_) => {
                repo.remote(REMOTE, url)?;
                Ok(())
            }
        }
    }
}

/// A path relative to an app folder, with no `..`, root or prefix that could leave it.
fn clean_relative(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// An index entry for a file whose blob is already written.
fn index_entry(path: &Path, oid: Oid, meta: &std::fs::Metadata) -> Result<git2::IndexEntry> {
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            0o100755
        } else {
            0o100644
        }
    };
    #[cfg(not(unix))]
    let mode = 0o100644;
    let path_bytes = path.to_string_lossy().replace('\\', "/").into_bytes();
    Ok(git2::IndexEntry {
        ctime: git2::IndexTime::new(0, 0),
        mtime: git2::IndexTime::new(0, 0),
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        file_size: meta.len() as u32,
        id: oid,
        flags: (path_bytes.len().min(0xfff)) as u16,
        flags_extended: 0,
        path: path_bytes,
    })
}

fn readme_text(name: &str) -> String {
    format!(
        "{README_MARK}\n\nThis is fond-{name}, the folder where the Fond apps keep your work. \
         Each app keeps its files in a folder of its own, named after the app.\n\nThe apps back \
         this folder up for you. Please don't add a .git folder inside it.\n"
    )
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// An app folder name: starts with a letter, then letters, digits or hyphens, at most 40.
fn check_app(app: &str) -> Result<()> {
    let ok = !app.is_empty()
        && app.len() <= 40
        && app.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && app.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(BackupError::BadApp(app.to_string()))
    }
}

/// A `.git` anywhere inside `dir`.
fn find_nested_repo(dir: &Path) -> Result<Option<PathBuf>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            if entry.file_name() == ".git" {
                return Ok(Some(d));
            }
            if ty.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    Ok(None)
}

/// Every file path under `app/` in `tree`.
fn files_under(repo: &Repository, tree: &Tree, app: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let Some(entry) = tree.get_name(app) else {
        return Ok(out);
    };
    let Ok(sub) = repo.find_tree(entry.id()) else {
        return Ok(out);
    };
    sub.walk(git2::TreeWalkMode::PreOrder, |dir, e| {
        if e.kind() != Some(git2::ObjectType::Tree) {
            if let Ok(name) = e.name() {
                out.push(format!("{app}/{dir}{name}"));
            }
        }
        git2::TreeWalkResult::Ok
    })?;
    Ok(out)
}

/// Paths that differ between two trees (renames count as both paths).
fn changed_paths(repo: &Repository, old: &Tree, new: &Tree) -> Result<Vec<String>> {
    let mut opts = DiffOptions::new();
    opts.include_typechange(true);
    let diff = repo.diff_tree_to_tree(Some(old), Some(new), Some(&mut opts))?;
    let mut out = BTreeSet::new();
    for d in diff.deltas() {
        for f in [d.old_file(), d.new_file()] {
            if let Some(p) = f.path() {
                if d.status() != Delta::Unmodified {
                    out.insert(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// Paths whose working copy or index differs from HEAD, untracked files included.
fn dirty_paths(repo: &Repository) -> Result<BTreeSet<String>> {
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    let mut out = BTreeSet::new();
    for s in statuses.iter() {
        if s.status() != Status::CURRENT {
            if let Ok(p) = s.path() {
                out.insert(p.to_string());
            }
        }
    }
    Ok(out)
}

/// Whether the working copy of `path` already matches `tree`'s version (or both lack it).
fn matches_tree(repo: &Repository, tree: &Tree, root: &Path, path: &str) -> bool {
    let on_disk = std::fs::read(root.join(path)).ok();
    let in_tree = tree
        .get_path(Path::new(path))
        .ok()
        .and_then(|e| repo.find_blob(e.id()).ok())
        .map(|b| b.content().to_vec());
    on_disk == in_tree
}

fn commit_message(app: &str, changed: &[String]) -> String {
    let names: Vec<&str> = changed
        .iter()
        .map(|p| p.rsplit('/').next().unwrap_or(p))
        .collect();
    match names.len() {
        0 => format!("{app}: backup"),
        1 => format!("{app}: {}", names[0]),
        2 => format!("{app}: {} and {}", names[0], names[1]),
        n => format!("{app}: {}, {} and {} more", names[0], names[1], n - 2),
    }
}

fn callbacks(token: Option<&str>) -> RemoteCallbacks<'static> {
    let mut cb = RemoteCallbacks::new();
    if let Some(token) = token {
        let token = token.to_string();
        let mut tries = 0u32;
        cb.credentials(move |_url, _user, allowed| {
            tries += 1;
            if tries > 1 {
                return Err(git2::Error::new(
                    ErrorCode::Auth,
                    ErrorClass::Http,
                    "GitHub turned the sign-in away",
                ));
            }
            if allowed.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
                Cred::userpass_plaintext("x-access-token", &token)
            } else {
                Err(git2::Error::from_str(
                    "only HTTPS token sign-in is supported",
                ))
            }
        });
    }
    cb
}

fn fetch_options(token: Option<&str>) -> FetchOptions<'static> {
    let mut fo = FetchOptions::new();
    fo.remote_callbacks(callbacks(token));
    fo
}

fn push(repo: &Repository, token: Option<&str>) -> Result<()> {
    let mut remote = repo.find_remote(REMOTE)?;
    let rejection = std::rc::Rc::new(std::cell::RefCell::new(None::<String>));
    let mut cb = callbacks(token);
    {
        let rejection = rejection.clone();
        cb.push_update_reference(move |reference, status| {
            if let Some(msg) = status {
                *rejection.borrow_mut() = Some(format!("{reference}: {msg}"));
            }
            Ok(())
        });
    }
    let mut po = PushOptions::new();
    po.remote_callbacks(cb);
    // No leading "+": a push that isn't a fast-forward is refused, never forced.
    let refspec = format!("refs/heads/{BRANCH}:refs/heads/{BRANCH}");
    remote
        .push(&[refspec.as_str()], Some(&mut po))
        .map_err(classify)?;
    if let Some(msg) = rejection.borrow_mut().take() {
        return Err(BackupError::PushRejected(msg));
    }
    Ok(())
}

fn classify(e: git2::Error) -> BackupError {
    match (e.code(), e.class()) {
        (ErrorCode::Auth, _) => BackupError::SignInExpired,
        (_, ErrorClass::Net) | (_, ErrorClass::Os) | (_, ErrorClass::Ssl) => {
            BackupError::Offline(e.message().to_string())
        }
        (_, ErrorClass::Http) if e.message().contains("401") => BackupError::SignInExpired,
        _ => BackupError::Git(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names_are_plain() {
        assert!(check_app("Zerkalo").is_ok());
        assert!(check_app("Podstrochnik").is_ok());
        for bad in ["", "..", "a/b", "Zer kalo", "-x", ".git", "1st"] {
            assert!(check_app(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commit_messages_name_a_few_files() {
        assert_eq!(commit_message("Zerkalo", &[]), "Zerkalo: backup");
        assert_eq!(
            commit_message("Zerkalo", &["Zerkalo/a.typ".into()]),
            "Zerkalo: a.typ"
        );
        assert_eq!(
            commit_message(
                "Zerkalo",
                &[
                    "Zerkalo/a.typ".into(),
                    "Zerkalo/x/b.typ".into(),
                    "Zerkalo/c.typ".into(),
                    "Zerkalo/d.typ".into()
                ]
            ),
            "Zerkalo: a.typ, b.typ and 2 more"
        );
    }
}
