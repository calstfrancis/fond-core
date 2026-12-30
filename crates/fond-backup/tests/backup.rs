//! The safety rules, end to end: two "computers" (two Fond folders) sharing one bare
//! repository that stands in for GitHub, with several apps writing into each.

use std::path::{Path, PathBuf};
use std::time::Duration;

use fond_backup::{
    copy_verified, validate_name, Author, BackupError, BackupLock, CommitOptions, FondFolder,
    Profile, Remote,
};

fn me() -> Author {
    Author {
        name: "Test".into(),
        email: "test@example.com".into(),
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).unwrap()
}

/// A stand-in for GitHub, and the first computer's Fond folder, already backed up once.
struct World {
    _tmp: tempfile::TempDir,
    remote: Remote,
    a: FondFolder,
    a_root: PathBuf,
    a_lock: PathBuf,
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("github/fond-svoboda.git");
    git2::Repository::init_bare(&bare).unwrap();
    let remote = Remote {
        url: bare.to_string_lossy().into_owned(),
        token: None,
    };
    let a_root = tmp.path().join("a/Documents/fond-svoboda");
    let a_lock = tmp.path().join("a/fond");
    let a = FondFolder::create(&a_root, &a_lock, "svoboda", &me()).unwrap();
    a.sync(&remote, &me()).unwrap();
    World {
        _tmp: tmp,
        remote,
        a,
        a_root,
        a_lock,
    }
}

impl World {
    /// A second computer, cloned from the stand-in for GitHub.
    fn second(&self) -> (FondFolder, PathBuf) {
        let root = self._tmp.path().join("b/Documents/fond-svoboda");
        let lock = self._tmp.path().join("b/fond");
        (
            FondFolder::clone_into(&root, &lock, &self.remote).unwrap(),
            root,
        )
    }
}

fn head_files(root: &Path) -> Vec<String> {
    let repo = git2::Repository::open(root).unwrap();
    let tree = repo.head().unwrap().peel_to_tree().unwrap();
    let mut out = Vec::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |dir, e| {
        if e.kind() == Some(git2::ObjectType::Blob) {
            out.push(format!("{dir}{}", e.name().unwrap()));
        }
        git2::TreeWalkResult::Ok
    })
    .unwrap();
    out.sort();
    out
}

fn head_id(root: &Path) -> git2::Oid {
    git2::Repository::open(root)
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
}

// ---- The name ---------------------------------------------------------------------------

#[test]
fn a_fond_name_is_a_plain_label() {
    assert_eq!(validate_name("  Svoboda ").unwrap(), "svoboda");
    assert_eq!(validate_name("cal-2").unwrap(), "cal-2");
    for bad in ["", "-x", "x-", "a--b", "a b", "ä", "a/b", &"x".repeat(31)] {
        assert!(validate_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_profile_round_trips_and_keeps_fields_it_does_not_know() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(Profile::load(tmp.path()).unwrap(), None);
    let mut p = Profile::new("Svoboda", tmp.path().join("fond-svoboda")).unwrap();
    p.moved_from
        .insert("Podstrochnik".into(), "/old/Podstrochnik".into());
    p.extra
        .insert("future".into(), serde_json::json!({"kept": true}));
    p.save(tmp.path()).unwrap();
    let back = Profile::load(tmp.path()).unwrap().unwrap();
    assert_eq!(back, p);
    assert_eq!(back.repo_name(), "fond-svoboda");
    assert!(!tmp.path().join("profile.json.part").exists());
}

#[test]
fn a_profile_from_a_newer_app_is_refused_not_guessed() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("profile.json"),
        r#"{"schema": 9, "name": "svoboda", "folder": "/x"}"#,
    )
    .unwrap();
    assert!(matches!(
        Profile::load(tmp.path()),
        Err(BackupError::Profile(_))
    ));
}

// ---- The lock ---------------------------------------------------------------------------

#[test]
fn only_one_app_backs_up_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let first = BackupLock::acquire(tmp.path(), Duration::ZERO).unwrap();
    assert!(matches!(
        BackupLock::acquire(tmp.path(), Duration::from_millis(100)),
        Err(BackupError::LockBusy)
    ));
    drop(first);
    BackupLock::acquire(tmp.path(), Duration::ZERO).unwrap();
}

// ---- The folder -------------------------------------------------------------------------

#[test]
fn a_missing_fond_folder_is_never_recreated() {
    let w = world();
    let moved = w.a_root.with_file_name("elsewhere");
    std::fs::rename(&w.a_root, &moved).unwrap();
    assert!(matches!(
        FondFolder::open(&w.a_root, &w.a_lock),
        Err(BackupError::FolderMissing(_))
    ));
    assert!(matches!(
        w.a.commit_app("Zerkalo", &me(), &CommitOptions::default()),
        Err(BackupError::FolderMissing(_))
    ));
    assert!(matches!(
        w.a.ensure_app_dir("Zerkalo"),
        Err(BackupError::FolderMissing(_))
    ));
    assert!(!w.a_root.exists());
}

#[test]
fn a_new_fond_folder_never_starts_in_a_folder_with_files() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "docs/sermon.typ", "mine");
    let r = FondFolder::create(&tmp.path().join("docs"), tmp.path(), "svoboda", &me());
    assert!(matches!(r, Err(BackupError::TargetNotEmpty(_))));
    assert_eq!(read(tmp.path(), "docs/sermon.typ"), "mine");
    assert!(!tmp.path().join("docs/.git").exists());
}

#[test]
fn only_a_real_fond_folder_opens() {
    let tmp = tempfile::tempdir().unwrap();
    git2::Repository::init(tmp.path().join("other")).unwrap();
    assert!(matches!(
        FondFolder::open(&tmp.path().join("other"), tmp.path()),
        Err(BackupError::NotAFondFolder(_))
    ));
    // A plain folder inside some other repository isn't one either.
    std::fs::create_dir_all(tmp.path().join("other/inside")).unwrap();
    write(
        &tmp.path().join("other/inside"),
        "README.md",
        "# Fond folder\n",
    );
    assert!(matches!(
        FondFolder::open(&tmp.path().join("other/inside"), tmp.path()),
        Err(BackupError::NotAFondFolder(_))
    ));
}

// ---- Committing -------------------------------------------------------------------------

#[test]
fn an_app_commits_only_its_own_folder() {
    let w = world();
    write(&w.a_root, "Zerkalo/sermon.typ", "Advent");
    write(&w.a_root, "Sputnik/week1.md", "notes");
    // Even something staged by hand elsewhere stays out.
    let repo = git2::Repository::open(&w.a_root).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("Sputnik/week1.md")).unwrap();
    index.write().unwrap();

    let out =
        w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
            .unwrap();
    assert!(out.commit.is_some());
    assert_eq!(
        head_files(&w.a_root),
        vec![".gitignore", "README.md", "Zerkalo/sermon.typ"]
    );
    assert_eq!(read(&w.a_root, "Sputnik/week1.md"), "notes");
    let msg = repo
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .message()
        .unwrap()
        .to_string();
    assert_eq!(msg, "Zerkalo: sermon.typ");

    // Nothing new: no empty commit.
    let again =
        w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
            .unwrap();
    assert_eq!(again.commit, None);
}

#[test]
fn deletions_inside_the_app_are_recorded() {
    let w = world();
    for i in 0..4 {
        write(&w.a_root, &format!("Zerkalo/{i}.typ"), "x");
    }
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    std::fs::remove_file(w.a_root.join("Zerkalo/0.typ")).unwrap();
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    assert!(!head_files(&w.a_root).contains(&"Zerkalo/0.typ".to_string()));
    assert!(head_files(&w.a_root).contains(&"Zerkalo/1.typ".to_string()));
}

#[test]
fn a_sudden_mass_deletion_waits_for_a_yes() {
    let w = world();
    for i in 0..12 {
        write(&w.a_root, &format!("Kartoteka/e{i}.yml"), "entry");
    }
    w.a.commit_app("Kartoteka", &me(), &CommitOptions::default())
        .unwrap();
    let before = head_id(&w.a_root);
    for i in 0..7 {
        std::fs::remove_file(w.a_root.join(format!("Kartoteka/e{i}.yml"))).unwrap();
    }
    match w
        .a
        .commit_app("Kartoteka", &me(), &CommitOptions::default())
    {
        Err(BackupError::MassDeletion {
            deleted, tracked, ..
        }) => {
            assert_eq!((deleted, tracked), (7, 12));
        }
        other => panic!("expected MassDeletion, got {other:?}"),
    }
    assert_eq!(head_id(&w.a_root), before);

    let yes = CommitOptions {
        allow_mass_delete: true,
        ..Default::default()
    };
    assert!(w
        .a
        .commit_app("Kartoteka", &me(), &yes)
        .unwrap()
        .commit
        .is_some());
}

#[test]
fn an_emptied_or_vanished_app_folder_waits_for_a_yes() {
    let w = world();
    write(&w.a_root, "Skrizhal/cv-elements.yaml", "cv");
    w.a.commit_app("Skrizhal", &me(), &CommitOptions::default())
        .unwrap();
    std::fs::remove_dir_all(w.a_root.join("Skrizhal")).unwrap();
    assert!(matches!(
        w.a.commit_app("Skrizhal", &me(), &CommitOptions::default()),
        Err(BackupError::MassDeletion { .. })
    ));
}

#[test]
fn a_nested_repository_is_refused_not_half_backed_up() {
    let w = world();
    write(&w.a_root, "Zerkalo/thesis/chapter.typ", "text");
    git2::Repository::init(w.a_root.join("Zerkalo/thesis")).unwrap();
    assert!(matches!(
        w.a.commit_app("Zerkalo", &me(), &CommitOptions::default()),
        Err(BackupError::NestedRepo(_))
    ));
}

#[test]
fn a_file_too_large_for_github_is_left_out_and_named() {
    let w = world();
    write(&w.a_root, "Zerkalo/small.typ", "ok");
    write(&w.a_root, "Zerkalo/scan.pdf", &"x".repeat(2000));
    let opts = CommitOptions {
        max_file_bytes: 1000,
        ..Default::default()
    };
    let out = w.a.commit_app("Zerkalo", &me(), &opts).unwrap();
    assert_eq!(out.too_large, vec!["Zerkalo/scan.pdf"]);
    assert!(head_files(&w.a_root).contains(&"Zerkalo/small.typ".to_string()));
    assert!(!head_files(&w.a_root).contains(&"Zerkalo/scan.pdf".to_string()));
    assert!(w.a_root.join("Zerkalo/scan.pdf").exists());
}

// ---- Two computers ----------------------------------------------------------------------

#[test]
fn a_second_computer_gets_everything() {
    let w = world();
    write(&w.a_root, "Podstrochnik/notes/John-1.typ", "logos");
    w.a.commit_app("Podstrochnik", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();
    let (_b, b_root) = w.second();
    assert_eq!(read(&b_root, "Podstrochnik/notes/John-1.typ"), "logos");
}

#[test]
fn different_apps_on_two_computers_both_keep_their_work() {
    let w = world();
    let (b, b_root) = w.second();

    write(&w.a_root, "Zerkalo/sermon.typ", "from the laptop");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    write(&b_root, "Sputnik/week1.md", "from the desktop");
    b.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    let out = b.sync(&w.remote, &me()).unwrap();
    assert_eq!(out.brought_in, vec!["Zerkalo/sermon.typ"]);
    assert_eq!(read(&b_root, "Zerkalo/sermon.typ"), "from the laptop");
    assert_eq!(read(&b_root, "Sputnik/week1.md"), "from the desktop");

    let back = w.a.sync(&w.remote, &me()).unwrap();
    assert_eq!(back.brought_in, vec!["Sputnik/week1.md"]);
    assert_eq!(read(&w.a_root, "Sputnik/week1.md"), "from the desktop");
    assert_eq!(head_files(&w.a_root), head_files(&b_root));
}

#[test]
fn the_same_file_changed_on_two_computers_stops_and_writes_nothing() {
    let w = world();
    write(&w.a_root, "Zerkalo/sermon.typ", "first");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();
    let (b, b_root) = w.second();

    write(&w.a_root, "Zerkalo/sermon.typ", "laptop edit");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();
    let github_before = git2::Repository::open_bare(&w.remote.url)
        .unwrap()
        .refname_to_id("refs/heads/main")
        .unwrap();

    write(&b_root, "Zerkalo/sermon.typ", "desktop edit");
    b.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    let b_head = head_id(&b_root);
    match b.sync(&w.remote, &me()) {
        Err(BackupError::BothChanged(files)) => assert_eq!(files, vec!["Zerkalo/sermon.typ"]),
        other => panic!("expected BothChanged, got {other:?}"),
    }
    assert_eq!(read(&b_root, "Zerkalo/sermon.typ"), "desktop edit");
    assert_eq!(head_id(&b_root), b_head);
    let github_after = git2::Repository::open_bare(&w.remote.url)
        .unwrap()
        .refname_to_id("refs/heads/main")
        .unwrap();
    assert_eq!(github_before, github_after, "GitHub's copy was not forced");
}

#[test]
fn an_edit_not_yet_backed_up_is_never_overwritten() {
    let w = world();
    write(&w.a_root, "Sputnik/week1.md", "v1");
    w.a.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();
    let (b, b_root) = w.second();

    write(&w.a_root, "Sputnik/week1.md", "v2 from the laptop");
    w.a.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    // On the desktop, Sputnik's edit isn't committed yet when Zerkalo backs up.
    write(&b_root, "Sputnik/week1.md", "desktop edit in progress");
    write(&b_root, "Zerkalo/a.typ", "z");
    b.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    match b.sync(&w.remote, &me()) {
        Err(BackupError::LocalEditsInTheWay(f)) => assert_eq!(f, vec!["Sputnik/week1.md"]),
        other => panic!("expected LocalEditsInTheWay, got {other:?}"),
    }
    assert_eq!(
        read(&b_root, "Sputnik/week1.md"),
        "desktop edit in progress"
    );
}

#[test]
fn an_untracked_file_in_the_way_is_never_overwritten() {
    let w = world();
    let (b, b_root) = w.second();
    write(&w.a_root, "Zerkalo/new.typ", "laptop");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    write(&b_root, "Zerkalo/new.typ", "desktop, never backed up");
    assert!(matches!(
        b.sync(&w.remote, &me()),
        Err(BackupError::LocalEditsInTheWay(_))
    ));
    assert_eq!(read(&b_root, "Zerkalo/new.typ"), "desktop, never backed up");
}

#[test]
fn a_sync_stopped_between_files_and_branch_finishes_next_time() {
    let w = world();
    let (b, b_root) = w.second();
    write(&w.a_root, "Zerkalo/a.typ", "laptop");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    // Simulate the app quitting after the files were written but before the branch moved.
    let repo = git2::Repository::open(&b_root).unwrap();
    repo.find_remote("origin")
        .unwrap()
        .fetch(&["+refs/heads/main:refs/remotes/origin/main"], None, None)
        .unwrap();
    let theirs = repo
        .find_reference("refs/remotes/origin/main")
        .unwrap()
        .peel_to_tree()
        .unwrap();
    let mut co = git2::build::CheckoutBuilder::new();
    co.safe();
    repo.checkout_tree(theirs.as_object(), Some(&mut co))
        .unwrap();

    let out = b.sync(&w.remote, &me()).unwrap();
    assert_eq!(out.brought_in, vec!["Zerkalo/a.typ"]);
    assert_eq!(read(&b_root, "Zerkalo/a.typ"), "laptop");
    assert_eq!(head_files(&w.a_root), head_files(&b_root));
}

// ---- Moving in --------------------------------------------------------------------------

#[test]
fn moving_in_copies_verifies_and_never_touches_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("Documents/Podstrochnik");
    write(&old, "notes/John-1.typ", "logos");
    write(&old, "notes/Gen-1.typ", "bereshit");
    write(&old, ".gitignore", "*.part\n");
    git2::Repository::init(&old).unwrap();
    let before = snapshot(&old);

    let new = tmp.path().join("Documents/fond-svoboda/Podstrochnik");
    let report = copy_verified(&old, &new).unwrap();
    assert_eq!(report.files, 3);
    assert_eq!(report.left_out, vec![".git"]);
    assert_eq!(read(&new, "notes/John-1.typ"), "logos");
    assert!(!new.join(".git").exists());
    assert_eq!(
        snapshot(&old),
        before,
        "the old folder is exactly as it was"
    );
}

#[test]
fn moving_in_refuses_a_target_with_files() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "old/a.typ", "a");
    write(tmp.path(), "new/b.typ", "already here");
    assert!(matches!(
        copy_verified(&tmp.path().join("old"), &tmp.path().join("new")),
        Err(BackupError::TargetNotEmpty(_))
    ));
    assert_eq!(read(tmp.path(), "new/b.typ"), "already here");
}

#[test]
fn moving_in_refuses_a_target_inside_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Documents/a.typ", "a");
    assert!(copy_verified(
        &tmp.path().join("Documents"),
        &tmp.path().join("Documents/fond-svoboda")
    )
    .is_err());
    assert!(!tmp.path().join("Documents/fond-svoboda").exists());
}

/// Every file under `root` (`.git` included) with its contents.
fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.push((e.path(), std::fs::read(e.path()).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn a_deletion_from_another_computer_never_removes_an_edit_here() {
    let w = world();
    write(&w.a_root, "Sputnik/week0.md", "v0");
    write(&w.a_root, "Sputnik/week1.md", "v1");
    w.a.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();
    let (b, b_root) = w.second();

    std::fs::remove_file(w.a_root.join("Sputnik/week1.md")).unwrap();
    write(&w.a_root, "Sputnik/week2.md", "kept");
    w.a.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    write(&b_root, "Sputnik/week1.md", "edited on the desktop");

    assert!(matches!(
        b.sync(&w.remote, &me()),
        Err(BackupError::LocalEditsInTheWay(_))
    ));
    assert_eq!(read(&b_root, "Sputnik/week1.md"), "edited on the desktop");
}

// ---- Committing single saves ---------------------------------------------------------

#[test]
fn a_save_commits_only_the_named_files() {
    let w = world();
    write(&w.a_root, "Sputnik/semesters/f26/notes.md", "week 1");
    write(&w.a_root, "Sputnik/semesters/f26/other.md", "not this one");
    write(&w.a_root, "Zerkalo/draft.typ", "not Sputnik's");
    let id =
        w.a.commit_paths(
            "Sputnik",
            &[PathBuf::from("semesters/f26/notes.md")],
            "note saved",
            &me(),
        )
        .unwrap();
    assert!(id.is_some());
    assert_eq!(
        head_files(&w.a_root),
        vec![".gitignore", "README.md", "Sputnik/semesters/f26/notes.md"]
    );
    let repo = git2::Repository::open(&w.a_root).unwrap();
    assert_eq!(
        repo.status_file(Path::new("Sputnik/semesters/f26/notes.md"))
            .unwrap(),
        git2::Status::CURRENT,
        "the repository's own index agrees with the commit"
    );
    // Saving the same thing again makes no empty commit.
    assert_eq!(
        w.a.commit_paths(
            "Sputnik",
            &[PathBuf::from("semesters/f26/notes.md")],
            "again",
            &me()
        )
        .unwrap(),
        None
    );
    // A removal is recorded.
    std::fs::remove_file(w.a_root.join("Sputnik/semesters/f26/notes.md")).unwrap();
    w.a.commit_paths(
        "Sputnik",
        &[PathBuf::from("semesters/f26/notes.md")],
        "note deleted",
        &me(),
    )
    .unwrap();
    assert_eq!(head_files(&w.a_root), vec![".gitignore", "README.md"]);
}

#[test]
fn a_save_path_cannot_leave_the_app_folder() {
    let w = world();
    write(&w.a_root, "Zerkalo/draft.typ", "x");
    assert!(w
        .a
        .commit_paths(
            "Sputnik",
            &[PathBuf::from("../Zerkalo/draft.typ")],
            "m",
            &me()
        )
        .is_err());
    assert_eq!(head_files(&w.a_root), vec![".gitignore", "README.md"]);
}

// ---- Moving an app in, through the profile -------------------------------------------

#[test]
fn an_app_moves_in_and_back_through_the_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let fond = tmp.path().join("fond");
    let docs = tmp.path().join("Documents");
    write(&docs, "Kartoteka/entries/a.yml", "title: A");
    Profile::new("svoboda", docs.join("fond-svoboda"))
        .unwrap()
        .save(&fond)
        .unwrap();
    let moved =
        fond_backup::move_app_in(&fond, "Kartoteka", &docs.join("Kartoteka"), &me()).unwrap();
    assert!(moved.created_folder);
    assert_eq!(read(&moved.dir, "entries/a.yml"), "title: A");
    assert_eq!(read(&docs, "Kartoteka/entries/a.yml"), "title: A");
    let p = Profile::load(&fond).unwrap().unwrap();
    assert_eq!(p.moved_from["Kartoteka"], docs.join("Kartoteka"));
    assert!(fond_backup::move_app_in(&fond, "Kartoteka", &docs.join("Kartoteka"), &me()).is_err());

    assert_eq!(
        fond_backup::move_app_back(&fond, "Kartoteka").unwrap(),
        Some(docs.join("Kartoteka"))
    );
    assert!(moved.dir.join("entries/a.yml").exists());

    // Once something has used the folder, a missing one is never started again.
    std::fs::rename(&moved.root, tmp.path().join("unplugged")).unwrap();
    assert!(matches!(
        fond_backup::move_app_in(&fond, "Skrizhal", &docs.join("Nothing"), &me()),
        Err(BackupError::FolderMissing(_))
    ));
}

#[test]
fn the_last_backup_of_an_app_is_its_own_last_change_not_another_apps() {
    let w = world();
    write(&w.a_root, "Kartoteka/library.yml", "entries: []");
    let first =
        w.a.commit_app("Kartoteka", &me(), &CommitOptions::default())
            .unwrap()
            .commit
            .unwrap();
    write(&w.a_root, "Zerkalo/sermon.typ", "= Advent");
    w.a.commit_app("Zerkalo", &me(), &CommitOptions::default())
        .unwrap();

    let repo = git2::Repository::open(&w.a_root).unwrap();
    let when = repo
        .find_commit(git2::Oid::from_str(&first).unwrap())
        .unwrap()
        .time()
        .seconds();
    assert_eq!(w.a.last_change("Kartoteka").unwrap(), Some(when));
    assert!(w.a.last_change("Zerkalo").unwrap().is_some());
    assert_eq!(w.a.last_change("Sputnik").unwrap(), None);
}

/// Skrizhal's data is one file inside Zerkalo's folder: only that file moves in, the rest of
/// the folder is left alone, and the file is never copied over one already there.
#[test]
fn one_file_moves_in_without_the_folder_around_it() {
    let tmp = tempfile::tempdir().unwrap();
    let fond = tmp.path().join("fond");
    let docs = tmp.path().join("Documents");
    write(&docs, "Zerkalo/cv-elements.yaml", "entries: []");
    write(&docs, "Zerkalo/sermon.typ", "= Advent");
    Profile::new("svoboda", docs.join("fond-svoboda"))
        .unwrap()
        .save(&fond)
        .unwrap();
    let old = docs.join("Zerkalo/cv-elements.yaml");
    let moved = fond_backup::move_file_in(&fond, "Skrizhal", &old, &me()).unwrap();
    assert!(moved.created_folder);
    assert_eq!(moved.files, 1);
    assert_eq!(read(&moved.dir, "cv-elements.yaml"), "entries: []");
    assert_eq!(read(&docs, "Zerkalo/cv-elements.yaml"), "entries: []");
    assert_eq!(
        head_files(&moved.root),
        vec![".gitignore", "README.md", "Skrizhal/cv-elements.yaml"]
    );
    let p = Profile::load(&fond).unwrap().unwrap();
    assert_eq!(p.moved_from["Skrizhal"], old);
    assert!(p.started);

    // Back, then in again after changing the old file: the Fond copy hadn't changed, and its
    // version is in the history, so the old file's newer version is picked up.
    fond_backup::move_app_back(&fond, "Skrizhal").unwrap();
    std::fs::write(&old, "entries: [changed]").unwrap();
    let again = fond_backup::move_file_in(&fond, "Skrizhal", &old, &me()).unwrap();
    assert_eq!(
        again.picked_up.unwrap().updated,
        vec!["cv-elements.yaml".to_string()]
    );
    assert_eq!(read(&moved.dir, "cv-elements.yaml"), "entries: [changed]");
    assert_eq!(
        read(&docs, "Zerkalo/cv-elements.yaml"),
        "entries: [changed]"
    );
    assert!(history_has(
        &moved.root,
        "Skrizhal/cv-elements.yaml",
        "entries: []"
    ));

    // Back again, and both sides change: nothing is written.
    fond_backup::move_app_back(&fond, "Skrizhal").unwrap();
    std::fs::write(&old, "entries: [old side]").unwrap();
    std::fs::write(moved.dir.join("cv-elements.yaml"), "entries: [fond side]").unwrap();
    assert!(matches!(
        fond_backup::move_file_in(&fond, "Skrizhal", &old, &me()),
        Err(BackupError::ChangedInBoth(f)) if f == vec!["cv-elements.yaml".to_string()]
    ));
    assert_eq!(read(&moved.dir, "cv-elements.yaml"), "entries: [fond side]");
    assert_eq!(
        read(&docs, "Zerkalo/cv-elements.yaml"),
        "entries: [old side]"
    );
}

/// Whether any commit on `main` had `text` at `path`.
fn history_has(root: &Path, path: &str, text: &str) -> bool {
    let repo = git2::Repository::open(root).unwrap();
    let mut walk = repo.revwalk().unwrap();
    walk.push_head().unwrap();
    walk.any(|id| {
        let tree = repo.find_commit(id.unwrap()).unwrap().tree().unwrap();
        tree.get_path(Path::new(path))
            .ok()
            .and_then(|e| repo.find_blob(e.id()).ok())
            .is_some_and(|b| b.content() == text.as_bytes())
    })
}

/// Set up a profile and move Kartoteka in from `Documents/Kartoteka`, then back out.
fn moved_in_and_back(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let fond = tmp.path().join("fond");
    let docs = tmp.path().join("Documents");
    for (rel, text) in files {
        write(&docs, &format!("Kartoteka/{rel}"), text);
    }
    Profile::new("svoboda", docs.join("fond-svoboda"))
        .unwrap()
        .save(&fond)
        .unwrap();
    let old = docs.join("Kartoteka");
    let moved = fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()).unwrap();
    assert!(moved.picked_up.is_none());
    assert!(Profile::load(&fond)
        .unwrap()
        .unwrap()
        .moved_in_at
        .contains_key("Kartoteka"));
    fond_backup::move_app_back(&fond, "Kartoteka").unwrap();
    (tmp, fond, old, moved.dir)
}

/// Moving in again after "Use Old Folder Again" picks up the copy already in the Fond folder:
/// work done in the old folder since comes in, work done in the Fond copy stays, and nothing
/// in either folder is removed.
#[test]
fn moving_in_again_picks_up_the_earlier_copy() {
    let (_tmp, fond, old, dir) = moved_in_and_back(&[
        ("entries/a.yml", "title: A"),
        ("entries/b.yml", "title: B"),
        ("entries/c.yml", "title: C"),
        ("entries/gone.yml", "title: Gone"),
    ]);
    // In the old folder after moving back: a changed, d new, gone removed.
    write(&old, "entries/a.yml", "title: A, edited in the old folder");
    write(&old, "entries/d.yml", "title: D");
    std::fs::remove_file(old.join("entries/gone.yml")).unwrap();
    // In the Fond copy, before moving back: b changed, e new.
    write(&dir, "entries/b.yml", "title: B, edited in the Fond folder");
    write(&dir, "entries/e.yml", "title: E");
    let before_old = snapshot(&old);

    let fond_root = dir.parent().unwrap().to_path_buf();
    let moved = fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()).unwrap();
    let p = moved.picked_up.expect("picked up");
    assert_eq!(p.updated, vec!["entries/a.yml"]);
    assert_eq!(p.added, vec!["entries/d.yml"]);
    assert_eq!(p.kept_newer, vec!["entries/b.yml"]);
    assert_eq!(p.kept, vec!["entries/e.yml", "entries/gone.yml"]);
    assert_eq!(moved.files, 2);

    assert_eq!(
        read(&dir, "entries/a.yml"),
        "title: A, edited in the old folder"
    );
    assert_eq!(
        read(&dir, "entries/b.yml"),
        "title: B, edited in the Fond folder"
    );
    assert_eq!(read(&dir, "entries/c.yml"), "title: C");
    assert_eq!(read(&dir, "entries/d.yml"), "title: D");
    assert_eq!(read(&dir, "entries/e.yml"), "title: E");
    assert_eq!(read(&dir, "entries/gone.yml"), "title: Gone");
    // The old folder is only read.
    assert_eq!(snapshot(&old), before_old);
    // Everything is backed up, and the version of a that was replaced is in the history.
    let repo = git2::Repository::open(&fond_root).unwrap();
    let statuses = repo.statuses(None).unwrap();
    assert!(statuses.iter().all(|s| s.status() == git2::Status::CURRENT));
    assert!(history_has(
        &fond_root,
        "Kartoteka/entries/a.yml",
        "title: A"
    ));
    assert_eq!(
        Profile::load(&fond).unwrap().unwrap().moved_from["Kartoteka"],
        old
    );
}

/// A file changed on both sides since the move stops the move, names the file, and writes
/// nothing in either folder.
#[test]
fn moving_in_again_stops_when_a_file_changed_on_both_sides() {
    let (_tmp, fond, old, dir) =
        moved_in_and_back(&[("entries/a.yml", "title: A"), ("entries/b.yml", "title: B")]);
    write(&old, "entries/a.yml", "title: A, old side");
    write(&old, "entries/new.yml", "title: New");
    write(&dir, "entries/a.yml", "title: A, Fond side");
    let (before_old, before_dir) = (snapshot(&old), snapshot(&dir));
    match fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()) {
        Err(BackupError::ChangedInBoth(files)) => assert_eq!(files, vec!["entries/a.yml"]),
        other => panic!("expected ChangedInBoth, got {other:?}"),
    }
    assert_eq!(snapshot(&old), before_old);
    assert_eq!(snapshot(&dir), before_dir);
    assert!(!Profile::load(&fond)
        .unwrap()
        .unwrap()
        .moved_from
        .contains_key("Kartoteka"));
}

/// A file in the Fond copy that isn't in its history (left out by `.gitignore`, say) is never
/// replaced, even if the old folder changed it: that version would be gone for good.
#[test]
fn moving_in_again_never_replaces_a_file_the_history_lacks() {
    let (_tmp, fond, old, dir) = moved_in_and_back(&[
        (".gitignore", "attachments/\n"),
        ("attachments/paper.pdf", "pdf v1"),
        ("library.yml", "entries: []"),
    ]);
    write(&old, "attachments/paper.pdf", "pdf v2");
    assert!(matches!(
        fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()),
        Err(BackupError::ChangedInBoth(f)) if f == vec!["attachments/paper.pdf".to_string()]
    ));
    assert_eq!(read(&dir, "attachments/paper.pdf"), "pdf v1");

    // Unless the app says that folder only holds what it rebuilds by itself.
    write(&old, "attachments/paper.pdf", "pdf v1");
    write(&dir, ".kartoteka/index/seg", "index for the Fond copy");
    write(&old, ".kartoteka/index/seg", "index for the old folder");
    assert!(matches!(
        fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()),
        Err(BackupError::ChangedInBoth(f)) if f == vec![".kartoteka/index/seg".to_string()]
    ));
    let opts = fond_backup::MoveOptions {
        derived: vec![PathBuf::from(".kartoteka")],
        ..Default::default()
    };
    let moved = fond_backup::move_app_in_with(&fond, "Kartoteka", &old, &me(), &opts).unwrap();
    assert_eq!(
        moved.picked_up.unwrap().updated,
        vec![".kartoteka/index/seg"]
    );
    assert_eq!(
        read(&dir, ".kartoteka/index/seg"),
        "index for the old folder"
    );
}

/// A Fond copy with no record of the move (an app that moved in before the record existed,
/// or another computer's copy) uses the commit that brought the app's folder in as the base.
#[test]
fn moving_in_again_without_a_record_uses_the_commit_that_brought_the_app_in() {
    let (_tmp, fond, old, dir) =
        moved_in_and_back(&[("entries/a.yml", "title: A"), ("entries/b.yml", "title: B")]);
    let mut p = Profile::load(&fond).unwrap().unwrap();
    p.moved_in_at.clear();
    p.save(&fond).unwrap();
    write(&old, "entries/a.yml", "title: A2");
    write(&dir, "entries/b.yml", "title: B2");
    let moved = fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()).unwrap();
    let picked = moved.picked_up.unwrap();
    assert_eq!(picked.updated, vec!["entries/a.yml"]);
    assert_eq!(picked.kept_newer, vec!["entries/b.yml"]);
}

/// A folder in one copy where the other has a file is in doubt, and stops the move.
#[test]
fn moving_in_again_stops_on_a_file_where_a_folder_was() {
    let (_tmp, fond, old, dir) = moved_in_and_back(&[("notes.txt", "x")]);
    write(&old, "drafts/one.txt", "one");
    write(&dir, "drafts", "a file, not a folder");
    assert!(matches!(
        fond_backup::move_app_in(&fond, "Kartoteka", &old, &me()),
        Err(BackupError::ChangedInBoth(_))
    ));
    assert_eq!(read(&dir, "drafts"), "a file, not a folder");
}

/// A second computer that started its own Fond folder of the same name (before fetching
/// the first) joins the online one: each side's app folders come together, the shared
/// README and .gitignore are no disagreement, and a file that really differs still stops it.
#[test]
fn a_second_computer_that_started_its_own_folder_joins_the_first() {
    let w = world();
    write(&w.a_root, "Kartoteka/library.yml", "entries: []");
    w.a.commit_app("Kartoteka", &me(), &CommitOptions::default())
        .unwrap();
    w.a.sync(&w.remote, &me()).unwrap();

    let b_root = w._tmp.path().join("b/Documents/fond-svoboda");
    let b_lock = w._tmp.path().join("b/fond");
    let b = FondFolder::create(&b_root, &b_lock, "svoboda", &me()).unwrap();
    write(&b_root, "Sputnik/semester.yml", "name: Winter");
    b.commit_app("Sputnik", &me(), &CommitOptions::default())
        .unwrap();
    let out = b.sync(&w.remote, &me()).unwrap();
    assert!(out
        .brought_in
        .contains(&"Kartoteka/library.yml".to_string()));
    assert_eq!(read(&b_root, "Kartoteka/library.yml"), "entries: []");
    assert_eq!(
        head_files(&b_root),
        vec![
            ".gitignore",
            "Kartoteka/library.yml",
            "README.md",
            "Sputnik/semester.yml"
        ]
    );
    w.a.sync(&w.remote, &me()).unwrap();
    assert_eq!(read(&w.a_root, "Sputnik/semester.yml"), "name: Winter");

    // A third computer with its own folder and a different library.yml stops, untouched.
    let c_root = w._tmp.path().join("c/Documents/fond-svoboda");
    let c = FondFolder::create(&c_root, &w._tmp.path().join("c/fond"), "svoboda", &me()).unwrap();
    write(&c_root, "Kartoteka/library.yml", "entries: [other]");
    c.commit_app("Kartoteka", &me(), &CommitOptions::default())
        .unwrap();
    assert!(matches!(
        c.sync(&w.remote, &me()),
        Err(BackupError::BothChanged(files)) if files == vec!["Kartoteka/library.yml".to_string()]
    ));
    assert_eq!(read(&c_root, "Kartoteka/library.yml"), "entries: [other]");
}

/// Another app's file that only sits in the old folder (Skrizhal's CV elements in Zerkalo's
/// work folder) can stay out of the move, the first time and when picking up again; a copy
/// already in the Fond folder from an earlier move is left as it is.
#[test]
fn a_file_left_out_stays_out_of_the_move() {
    let tmp = tempfile::tempdir().unwrap();
    let fond = tmp.path().join("fond");
    let docs = tmp.path().join("Documents");
    write(&docs, "Zerkalo/sermon.typ", "= Advent");
    write(&docs, "Zerkalo/cv-elements.yaml", "entries: []");
    Profile::new("svoboda", docs.join("fond-svoboda"))
        .unwrap()
        .save(&fond)
        .unwrap();
    let old = docs.join("Zerkalo");
    let opts = fond_backup::MoveOptions {
        leave_out: vec![PathBuf::from("cv-elements.yaml")],
        ..Default::default()
    };
    let moved = fond_backup::move_app_in_with(&fond, "Zerkalo", &old, &me(), &opts).unwrap();
    assert_eq!(moved.files, 1);
    assert!(!moved.dir.join("cv-elements.yaml").exists());
    assert_eq!(
        head_files(&moved.root),
        vec![".gitignore", "README.md", "Zerkalo/sermon.typ"]
    );
    assert_eq!(read(&old, "cv-elements.yaml"), "entries: []");

    // Back, and in again with a stale copy from an older move sitting in the Fond folder.
    fond_backup::move_app_back(&fond, "Zerkalo").unwrap();
    write(&moved.dir, "cv-elements.yaml", "entries: [stale]");
    write(&old, "cv-elements.yaml", "entries: [newer]");
    let again = fond_backup::move_app_in_with(&fond, "Zerkalo", &old, &me(), &opts).unwrap();
    let picked = again.picked_up.unwrap();
    assert!(picked.updated.is_empty() && picked.kept.is_empty());
    assert_eq!(read(&moved.dir, "cv-elements.yaml"), "entries: [stale]");
    assert_eq!(read(&old, "cv-elements.yaml"), "entries: [newer]");
}
