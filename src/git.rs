//! Git integration.
//!
//! The engine only ever *reads* from git: the repository root and the
//! committed version of a file.  Most git errors degrade to "there is no
//! committed reference" — a missing git must never panic.  The exceptions are
//! the measurements whose empty result would lie: the date-window history
//! query ([`Git::commits_since_date`]) and the built-in counters' reads
//! ([`Git::tracked_files`], [`Git::commits_with_files`]).  There a failed read
//! must say so, because pretending the list were empty would turn a gate
//! green on a repository nobody looked at.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What the committed tree holds at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadEntry {
    /// The path is not in the committed tree.
    Missing,
    /// The path is a file; the blob is the object with this name.
    Blob(String),
    /// The path is a directory.
    Directory,
    /// The committed tree cannot be read.
    Unreadable,
}

/// Why a git measurement could not be read (the date-window history query,
/// or a built-in counter's tracked-file / commit-range read).
///
/// A failed query is never an empty result: the caller turns every variant
/// into an operational error, and only a successful query with no commits or
/// files in it may count as zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    /// The directory is not inside a git repository.
    NotARepository,
    /// The git executable could not be started; carries the OS error text.
    GitUnavailable(String),
    /// A git command ran and exited unsuccessfully.
    CommandFailed,
    /// The repository is shallow: its history may end before the window does.
    Shallow,
    /// The `since` value is not a calendar date in `YYYY-MM-DD` form.
    InvalidDate(String),
}

/// A git repository (or the absence of one).
#[derive(Debug, Default)]
pub struct Git {
    root: Option<PathBuf>,
    /// The directory discovery started from, kept so a measurement query can
    /// tell "git is not there" from "there is no repository here" when
    /// discovery found no root.
    cwd: Option<PathBuf>,
}

impl Git {
    /// Looks for the repository that contains `cwd`.
    pub fn discover(cwd: &Path) -> Self {
        let root = run(cwd, &["rev-parse", "--show-toplevel"])
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .map(PathBuf::from);
        Self {
            root,
            cwd: Some(cwd.to_path_buf()),
        }
    }

    /// The repository root, if there is one.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// True when `cwd` is inside a git repository.
    pub fn is_repo(&self) -> bool {
        self.root.is_some()
    }

    /// The committed content of `path` (relative to the repository root).
    ///
    /// Returns `None` when there is no repository, when the file is not
    /// committed, or when git fails.
    pub fn show_head(&self, path: &str) -> Option<String> {
        let root = self.root.as_ref()?;
        let spec = format!("HEAD:{path}");
        run(root, &["show", &spec])
    }

    /// The tree entry of `path` in the committed tree.
    ///
    /// The entry is resolved **without** the blob: a tree that names a file
    /// whose blob cannot be read still names the file, and the file cannot be
    /// read — a broken reference must not disable a gate (SPEC 8).  The
    /// distinction matters: "not in the tree" is a file that is not committed
    /// yet, "in the tree but unreadable" is an operational error.
    pub fn head_entry(&self, path: &str) -> HeadEntry {
        let Some(root) = self.root.as_ref() else {
            return HeadEntry::Missing;
        };
        match head_state(root) {
            // The repository has no commit: nothing is committed yet.
            HeadState::NoCommit => return HeadEntry::Missing,
            // The repository is damaged: its tree cannot be read, and reading
            // its files as "not committed yet" would turn a broken repository
            // into a green gate.
            HeadState::Damaged => return HeadEntry::Unreadable,
            HeadState::Ready => {}
        }
        let Some(output) = run(root, &["ls-tree", "HEAD", "--", path]) else {
            return HeadEntry::Unreadable;
        };

        let mut entries = output.lines().filter(|line| !line.trim().is_empty());
        let Some(first) = entries.next() else {
            return HeadEntry::Missing;
        };
        if entries.next().is_some() {
            // More than one entry: the path is a directory and its contents
            // are listed.
            return HeadEntry::Directory;
        }

        // The entry is "<mode> <type> <object>\t<path>".
        let mut fields = first.split_whitespace();
        let _mode = fields.next();
        match (fields.next(), fields.next()) {
            (Some("blob"), Some(object)) => HeadEntry::Blob(object.to_string()),
            (Some("tree"), _) => HeadEntry::Directory,
            _ => HeadEntry::Unreadable,
        }
    }

    /// The bytes of a committed object.
    ///
    /// The object is read by its name: the tree entry told us which blob the
    /// committed file is, and reading it by name keeps the two steps apart.
    pub fn show_object(&self, object: &str) -> Option<Vec<u8>> {
        let root = self.root.as_ref()?;
        run_bytes(root, &["cat-file", "blob", object])
    }

    /// The last release tag: the most recent tag that names a release.
    ///
    /// The tag of the release is the reference of the release step (SPEC
    /// §16) — never a version string somebody typed.  A tag that is not a
    /// release tag (the moving major tag of the action, a pre-release) is
    /// **not** a release and does not count: it is skipped, and the search
    /// continues with the tag below it.
    ///
    /// The search walks the history of `HEAD`, so a tag that is not an
    /// ancestor of `HEAD` is not a release of this branch.
    pub fn last_release_tag(&self, prefix: &str) -> Option<String> {
        let root = self.root.as_ref()?;
        // The commits that carry a tag, newest first.  Every tag of a commit
        // is on its line.
        let output = run(
            root,
            &[
                "log",
                "--tags",
                "--simplify-by-decoration",
                "--pretty=format:%D",
            ],
        )?;
        for line in output.lines() {
            for part in line.split(',') {
                let part = part.trim();
                let Some(name) = part.strip_prefix("tag: ") else {
                    continue;
                };
                if crate::version::parse_tag(name, prefix).is_ok() {
                    return Some(name.to_string());
                }
            }
        }
        None
    }

    /// True when `reference` resolves to a commit.
    pub fn rev_exists(&self, reference: &str) -> bool {
        let Some(root) = self.root.as_ref() else {
            return false;
        };
        run(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{reference}^{{commit}}"),
            ],
        )
        .is_some()
    }

    /// The tracked files, relative to the repository root.
    ///
    /// A repository that cannot be read — no repository, git unavailable or
    /// failing — is an `Err`, never an empty list.  Only a successful query
    /// in a repository with no tracked files returns an empty list.
    pub fn tracked_files(&self) -> Result<Vec<String>, HistoryError> {
        let root = self.query_root()?;
        let text = output_of("git", &root, &["ls-files"])?;
        Ok(text.lines().map(str::to_string).collect())
    }

    /// The commits of `range` and the files each one changed.
    ///
    /// The record separator keeps a commit apart from its file names; a file
    /// name is never interpolated into anything.
    ///
    /// A range that cannot be read is an `Err`, never an empty list.  Only a
    /// successful query over a range holding no commits returns an empty
    /// list.
    pub fn commits_with_files(
        &self,
        range: &str,
    ) -> Result<Vec<(String, Vec<String>)>, HistoryError> {
        let root = self.query_root()?;
        let output = output_of(
            "git",
            &root,
            &["log", "--format=%x1e%H", "--name-only", range],
        )?;
        let mut commits = Vec::new();
        for record in output.split('\u{1e}') {
            let mut lines = record.lines().filter(|line| !line.trim().is_empty());
            let Some(commit) = lines.next() else {
                continue;
            };
            let files = lines.map(str::to_string).collect();
            commits.push((commit.to_string(), files));
        }
        Ok(commits)
    }

    /// The commits since a tag, oldest first.
    ///
    /// Without a tag the whole history is returned.  The subject, the body
    /// and the date of every commit are read: the release step needs the
    /// type of the commit, its breaking marker and the date of the release.
    ///
    /// This is the release step's helper: `since` is a tag or another ref,
    /// never a date.  The date window of the `unverified-commits` counter is
    /// [`Self::commits_since_date`]; the two must not be confused, because a
    /// date passed here is a revision range that cannot resolve.
    pub fn commits_since(&self, since: Option<&str>) -> Option<Vec<Commit>> {
        let root = self.root.as_ref()?;
        let range = match since {
            Some(tag) => format!("{tag}..HEAD"),
            None => "HEAD".to_string(),
        };
        let output = run(root, &["log", "--reverse", LOG_FORMAT, &range])?;
        Some(parse_commits(&output))
    }

    /// The commits on or after the calendar date `since`, oldest first.
    ///
    /// `since` is a date (`YYYY-MM-DD`), not a ref.  The window is applied to
    /// the committer date of each commit — the `YYYY-MM-DD` this crate
    /// already carries as [`Commit::date`] — and a commit dated exactly on
    /// `since` counts.  Without a date the whole history is returned.
    ///
    /// The window is applied here, not by `git log --since=<date>`: git
    /// parses a date-only `--since` value as that date at the current local
    /// time of day, not as midnight, so the same tree would count differently
    /// depending on when and where the gate runs.  Filtering the fetched
    /// commits keeps the window the date the config names, on every machine.
    ///
    /// A history that cannot be read — no repository, git unavailable or
    /// failing, or a shallow repository whose history may be incomplete — is
    /// an `Err`, never an empty list.  Only a successful query that finds no
    /// commit in the window returns an empty list.
    pub fn commits_since_date(&self, since: Option<&str>) -> Result<Vec<Commit>, HistoryError> {
        if let Some(date) = since {
            if !is_calendar_date(date) {
                return Err(HistoryError::InvalidDate(date.to_string()));
            }
        }
        let root = self.query_root()?;
        // A shallow repository cannot say whether the window holds commits
        // it does not have: its history ends where the clone stopped, not
        // where the project's starts.  Counting what happens to be there
        // would undercount by an unknown amount, so refuse instead.
        let shallow = output_of("git", &root, &["rev-parse", "--is-shallow-repository"])?;
        match shallow.trim() {
            "true" => return Err(HistoryError::Shallow),
            "false" => {}
            _ => return Err(HistoryError::CommandFailed),
        }
        let output = output_of("git", &root, &["log", "--reverse", LOG_FORMAT, "HEAD"])?;
        let commits = parse_commits(&output);
        Ok(match since {
            None => commits,
            Some(date) => commits
                .into_iter()
                .filter(|commit| commit.date.as_str() >= date)
                .collect(),
        })
    }

    /// The root to read a measurement from, re-probing the discovery
    /// directory when discovery found none — so "git is not there" stays
    /// distinct from "there is no repository here" instead of becoming a
    /// guessed zero.
    fn query_root(&self) -> Result<PathBuf, HistoryError> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        let Some(cwd) = &self.cwd else {
            return Err(HistoryError::NotARepository);
        };
        // A command that ran and failed here means what it meant at
        // discovery: there is no repository containing this directory.
        let text = match output_of("git", cwd, &["rev-parse", "--show-toplevel"]) {
            Ok(text) => text,
            Err(HistoryError::CommandFailed) => return Err(HistoryError::NotARepository),
            Err(error) => return Err(error),
        };
        let text = text.trim();
        if text.is_empty() {
            return Err(HistoryError::NotARepository);
        }
        Ok(PathBuf::from(text))
    }
}

/// The `git log` format both history queries read: subject, committer date,
/// author, parents and body.  The fields are separated by a unit separator,
/// the records by a record separator: a commit message may hold anything else.
const LOG_FORMAT: &str = "--format=%s%x1f%cs%x1f%an%x1f%P%x1f%b%x1e";

/// A commit of the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// The subject of the commit.
    pub subject: String,
    /// The date of the commit (`YYYY-MM-DD`, the date of the commit itself).
    pub date: String,
    /// The body of the commit.
    pub body: String,
    /// The author name (`%an`).
    pub author: String,
    /// The number of parents: more than one means a merge commit.
    pub parents: usize,
}

/// Parses the commits of the output of `git log`.
fn parse_commits(output: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for record in output.split('\u{1e}') {
        let record = record.trim_start_matches('\n');
        if record.trim().is_empty() {
            continue;
        }
        let mut fields = record.split('\u{1f}');
        let subject = fields.next().unwrap_or_default().to_string();
        let date = fields.next().unwrap_or_default().to_string();
        let author = fields.next().unwrap_or_default().to_string();
        let parents = fields.next().unwrap_or_default().split_whitespace().count();
        let body = fields.next().unwrap_or_default().to_string();
        commits.push(Commit {
            subject,
            date,
            author,
            parents,
            body,
        });
    }
    commits
}

/// Whether `text` is a real calendar date in `YYYY-MM-DD` form.
///
/// The config checks the shape; the calendar check keeps a value like
/// `2026-02-30` from becoming a window nobody chose.
fn is_calendar_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i32> {
        let mut value = 0i32;
        for &byte in &bytes[range] {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i32::from(byte - b'0');
        }
        Some(value)
    };
    let (Some(year), Some(month), Some(day)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    if !(1..=12).contains(&month) {
        return false;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    (1..=month_days[(month - 1) as usize]).contains(&day)
}

/// The state of the committed tree of a repository.
enum HeadState {
    /// The repository has no commit: nothing is committed yet.
    NoCommit,
    /// The repository is damaged: the commit it points at cannot be read.
    Damaged,
    /// The committed tree can be read.
    Ready,
}

/// The state of the committed tree.
///
/// The decision is made on **the ref that `HEAD` points to**, not on the set
/// of all refs:
///
/// * a `HEAD` that names a ref which does not exist is an **unborn** `HEAD`
///   — a fresh branch — and nothing is committed on it;
/// * a `HEAD` that names a ref which exists but whose commit object cannot
///   be read is **damaged**;
/// * a **detached** `HEAD` points at a commit: the repository has one even
///   when it has no ref at all, and a detached `HEAD` that cannot be resolved
///   is damaged.
fn head_state(root: &Path) -> HeadState {
    if let Some(reference) = run(root, &["symbolic-ref", "-q", "HEAD"]) {
        let reference = reference.trim();
        // The ref decides: a ref that does not exist is an unborn HEAD.
        if !succeeds(root, &["rev-parse", "--verify", "--quiet", reference]) {
            return HeadState::NoCommit;
        }
        // The ref exists: its commit object has to be readable.
        let commit = format!("{reference}^{{commit}}");
        if !succeeds(root, &["rev-parse", "--verify", "--quiet", &commit]) {
            return HeadState::Damaged;
        }
        return HeadState::Ready;
    }

    // A detached HEAD points at a commit.
    if !succeeds(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
        return HeadState::Damaged;
    }
    HeadState::Ready
}

/// Runs a git command and reports whether it succeeded.
fn succeeds(cwd: &Path, arguments: &[&str]) -> bool {
    Command::new("git")
        .args(arguments)
        .current_dir(cwd)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Runs a program and returns its stdout, telling "could not start it" apart
/// from "it ran and failed" — the history query reports the two differently.
fn output_of(program: &str, cwd: &Path, arguments: &[&str]) -> Result<String, HistoryError> {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(cwd)
        .output()
        .map_err(|error| HistoryError::GitUnavailable(error.to_string()))?;
    if !output.status.success() {
        return Err(HistoryError::CommandFailed);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Runs a git command and returns its stdout.
fn run(cwd: &Path, arguments: &[&str]) -> Option<String> {
    let output = run_bytes(cwd, arguments)?;
    Some(String::from_utf8_lossy(&output).into_owned())
}

/// Runs a git command and returns its stdout as bytes.
fn run_bytes(cwd: &Path, arguments: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tempdir::TempDir;

    fn git(dir: &TempDir, arguments: &[&str]) {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(dir.path())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {arguments:?} failed");
    }

    fn git_output_text(dir: &TempDir, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(dir.path())
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {arguments:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// One empty commit with the given subject at the given author and
    /// committer date.
    fn commit(dir: &TempDir, subject: &str, date: &str) {
        let status = Command::new("git")
            .args(["commit", "-q", "--allow-empty", "-m", subject])
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "ratchet test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "ratchet test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .status()
            .expect("git runs");
        assert!(status.success(), "git commit {subject} failed");
    }

    /// Three commits either side of 2026-10-30, with the tag `v0.1.0` on the
    /// first — and no tag named like the date.
    fn history_repo() -> TempDir {
        let dir = TempDir::new().expect("a temporary directory");
        git(&dir, &["init", "-q"]);
        commit(&dir, "before", "2026-10-29T12:00:00 +0000");
        git(&dir, &["tag", "v0.1.0"]);
        // Exactly midnight UTC on the since date: the boundary commit.
        commit(&dir, "boundary", "2026-10-30T00:00:00 +0000");
        commit(&dir, "after", "2026-10-31T12:00:00 +0000");
        dir
    }

    fn subjects(commits: &[Commit]) -> Vec<&str> {
        commits
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect()
    }

    #[test]
    fn the_date_window_keeps_the_commits_on_and_after_the_since_date() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        let commits = git
            .commits_since_date(Some("2026-10-30"))
            .expect("the history reads");
        // The boundary commit sits exactly on the since date and counts;
        // the commit before the window does not.
        assert_eq!(subjects(&commits), vec!["boundary", "after"]);
        assert_eq!(commits[0].date, "2026-10-30");
    }

    #[test]
    fn a_since_date_before_every_commit_counts_the_whole_history() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        let windowed = git
            .commits_since_date(Some("2026-01-01"))
            .expect("the history reads");
        assert_eq!(subjects(&windowed), vec!["before", "boundary", "after"]);
        let whole = git.commits_since_date(None).expect("the history reads");
        assert_eq!(subjects(&whole), vec!["before", "boundary", "after"]);
    }

    #[test]
    fn a_window_after_every_commit_is_a_successful_empty_history() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        let commits = git
            .commits_since_date(Some("2027-01-01"))
            .expect("a valid query with no commit in the window succeeds");
        assert!(commits.is_empty());
    }

    #[test]
    fn the_release_tag_path_still_returns_the_commits_after_the_tag() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        let since_tag = git.commits_since(Some("v0.1.0")).expect("the tag resolves");
        assert_eq!(subjects(&since_tag), vec!["boundary", "after"]);
        let whole = git.commits_since(None).expect("the history reads");
        assert_eq!(subjects(&whole), vec!["before", "boundary", "after"]);
    }

    #[test]
    fn a_history_outside_a_repository_is_an_error_not_an_empty_list() {
        let dir = TempDir::new().expect("a temporary directory");
        let git = Git::discover(dir.path());
        assert_eq!(
            git.commits_since_date(Some("2026-10-30")),
            Err(HistoryError::NotARepository)
        );
        assert_eq!(
            Git::default().commits_since_date(None),
            Err(HistoryError::NotARepository)
        );
    }

    #[test]
    fn a_repository_without_commits_is_an_error_not_an_empty_history() {
        let dir = TempDir::new().expect("a temporary directory");
        git(&dir, &["init", "-q"]);
        let git = Git::discover(dir.path());
        assert_eq!(
            git.commits_since_date(Some("2026-01-01")),
            Err(HistoryError::CommandFailed)
        );
    }

    #[test]
    fn a_shallow_history_is_an_error_not_a_short_count() {
        let dir = history_repo();
        // A shallow clone's history ends at a boundary commit git records in
        // `.git/shallow`; `rev-parse --is-shallow-repository` reads exactly
        // that file, so writing it pins the same state a `--depth` clone has.
        let git_dir = git_output_text(&dir, &["rev-parse", "--absolute-git-dir"]);
        let head = git_output_text(&dir, &["rev-parse", "HEAD"]);
        std::fs::write(Path::new(&git_dir).join("shallow"), format!("{head}\n"))
            .expect("the shallow file is written");
        let git = Git::discover(dir.path());
        assert_eq!(
            git.commits_since_date(Some("2026-01-01")),
            Err(HistoryError::Shallow)
        );
    }

    #[test]
    fn an_impossible_since_date_is_an_error() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        assert_eq!(
            git.commits_since_date(Some("2026-02-30")),
            Err(HistoryError::InvalidDate("2026-02-30".to_string()))
        );
    }

    #[test]
    fn tracked_files_in_an_empty_repository_is_a_successful_empty_list() {
        let dir = TempDir::new().expect("a temporary directory");
        git(&dir, &["init", "-q"]);
        let repo = Git::discover(dir.path());
        assert_eq!(repo.tracked_files(), Ok(Vec::new()));
        // The same query lists a staged file once there is one.
        std::fs::write(dir.path().join("a.txt"), "a\n").expect("a tracked candidate");
        git(&dir, &["add", "a.txt"]);
        assert_eq!(repo.tracked_files(), Ok(vec!["a.txt".to_string()]));
    }

    #[test]
    fn a_tracked_files_query_outside_a_repository_is_an_error() {
        let dir = TempDir::new().expect("a temporary directory");
        let git = Git::discover(dir.path());
        assert_eq!(git.tracked_files(), Err(HistoryError::NotARepository));
    }

    #[test]
    fn commits_with_files_separates_a_failed_range_from_an_empty_one() {
        let dir = history_repo();
        let git = Git::discover(dir.path());
        // A range whose read fails is an error, never an empty list.
        assert_eq!(
            git.commits_with_files("no-such-ref..HEAD"),
            Err(HistoryError::CommandFailed)
        );
        // A range holding no commits is a successful empty list.
        assert_eq!(git.commits_with_files("HEAD..HEAD"), Ok(Vec::new()));
    }

    #[test]
    fn calendar_dates_are_real_dates() {
        assert!(is_calendar_date("2026-10-30"));
        assert!(is_calendar_date("2024-02-29"));
        assert!(!is_calendar_date("2026-02-29"));
        assert!(!is_calendar_date("2026-04-31"));
        assert!(!is_calendar_date("2026-13-01"));
        assert!(!is_calendar_date("2026-00-10"));
        assert!(!is_calendar_date("2026-10-00"));
        assert!(!is_calendar_date("30.10.2026"));
        assert!(!is_calendar_date("2026-10-3"));
    }

    #[test]
    fn a_program_that_cannot_start_is_unavailable_not_failed() {
        let dir = TempDir::new().expect("a temporary directory");
        let missing =
            output_of("ratchet-no-such-program", dir.path(), &[]).expect_err("cannot start");
        assert!(
            matches!(missing, HistoryError::GitUnavailable(_)),
            "{missing:?}"
        );
        // The same helper, run outside a repository, is a command that ran
        // and failed — the two failures stay distinct.
        assert_eq!(
            output_of("git", dir.path(), &["rev-parse", "--show-toplevel"]),
            Err(HistoryError::CommandFailed)
        );
    }
}
