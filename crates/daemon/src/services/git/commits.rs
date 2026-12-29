//! The commits of a checkout and what they changed (upstream `utils/checkout-git.ts`,
//! `listCheckoutCommits`, and `server/diff/index.ts`, `readCommitFile`).
use std::collections::{HashMap, HashSet};
use std::path::Path;

use paseo_protocol::{
    CheckoutCommit, CheckoutCommitFile, CheckoutCommitFileStatus, DiffFileStatus, ParsedDiffFile,
};

use super::diff::{self, read};
use super::diff_highlight;
use super::snapshot::{
    GitCli, GitFacts, branch_name_from_ref, default_branch_name, is_exact_commit_ref,
    is_qualified_branch_ref, resolve_commit_comparison_ref, resolve_tracked_base_ref,
};
use crate::services::workspace::worktree::RefSnapshot;

/// How much of the base's history follows the commits of the workspace.
const BASE_COMMITS: &str = "--max-count=10";
const PATCH_LIMIT: usize = 20 * 1024 * 1024;

/// The branch the commits are ahead of, as a ref and by its name.
struct Base {
    reference: String,
    name: String,
}

/// Upstream `resolveMostAheadBaseRef`.
fn most_ahead_base(git: &GitCli, base: &str) -> Result<Base, String> {
    let exact = |reference: String| Base {
        name: reference.clone(),
        reference,
    };
    let missing = || format!("Base ref not found: {base}");
    let commit = || {
        resolve_commit_comparison_ref(git, base)
            .map(exact)
            .ok_or_else(missing)
    };
    if is_exact_commit_ref(base) {
        return commit();
    }
    if is_qualified_branch_ref(base) {
        let found = git.ref_exists(base).then(|| exact(base.to_owned()));
        return found.ok_or_else(missing);
    }
    let name = branch_name_from_ref(base);
    let local = Base {
        reference: format!("refs/heads/{name}"),
        name: name.clone(),
    };
    let origin = Base {
        reference: format!("refs/remotes/origin/{name}"),
        name: format!("origin/{name}"),
    };
    // Origin keeps the choice below; another remote is the base the user tracks.
    if name == base.trim()
        && let Some(tracked) = resolve_tracked_base_ref(git, &name)
        && tracked != origin.reference
        && git.ref_exists(&tracked)
    {
        return Ok(exact(tracked));
    }
    match [&local, &origin].map(|side| git.ref_exists(&side.reference)) {
        [false, false] => return commit(),
        [true, false] => return Ok(local),
        [false, true] => return Ok(origin),
        [true, true] => {}
    }
    let range = format!("{}...{}", local.reference, origin.reference);
    let counts = read(git, &["rev-list", "--left-right", "--count", &range])?;
    let mut counts = counts
        .split_whitespace()
        .map(|count| count.parse::<u64>().unwrap_or(0));
    let ahead = counts.next().unwrap_or(0);
    let behind = counts.next().unwrap_or(0);
    Ok(if behind > ahead { origin } else { local })
}

/// Upstream `tryResolveCheckoutCommitsBaseRef`.
fn base_of(git: &GitCli, base: Option<&str>, current: &str) -> Result<Option<Base>, String> {
    let Some(base) = base else { return Ok(None) };
    let name = branch_name_from_ref(base);
    let qualified = is_qualified_branch_ref(base);
    if name.is_empty() || (!qualified && name == current) {
        return Ok(None);
    }
    match most_ahead_base(git, base) {
        Err(error) if qualified => Err(error),
        base => Ok(base.ok()),
    }
}

/// The commits of the workspace, the newest first, and some of the base before them.
pub(super) fn list(
    cwd: &str,
    facts: &GitFacts,
) -> Result<(Option<String>, Vec<CheckoutCommit>), String> {
    let git = GitCli::new(Path::new(cwd));
    let Some(current) = facts.current_branch.as_deref() else {
        return Ok((None, Vec::new()));
    };
    let resolved = facts.base_ref_exact.as_deref();
    let mut base = base_of(&git, resolved, current)?;
    let name = resolved.map(branch_name_from_ref);
    if base.is_none() && name.is_some_and(|name| !name.is_empty() && name != current) {
        // The base saved with a worktree can be renamed or deleted since.
        let refs = RefSnapshot::read(git.cwd()).ok();
        let default = facts.default_base_ref.as_deref();
        let default = default.map(|default| default_branch_name(refs.as_ref(), default));
        base = base_of(&git, default.as_deref(), current)?;
    }
    let mut commits = Vec::new();
    let mut shared = Some("HEAD".to_owned());
    if let Some(base) = &base {
        commits = log(&git, &[&format!("{}..HEAD", base.reference)], false)?;
        shared = git
            .stdout(&["merge-base", &base.reference, "HEAD"])
            .filter(|sha| !sha.is_empty());
    }
    if let Some(shared) = shared {
        let own: HashSet<_> = commits.iter().map(|commit| commit.sha.clone()).collect();
        let base = log(&git, &[&shared, BASE_COMMITS], true)?;
        commits.extend(base.into_iter().filter(|commit| !own.contains(&commit.sha)));
    }
    if !commits.is_empty() {
        let local = read(&git, &["rev-list", "HEAD", "--not", "--remotes"])?;
        let local: HashSet<_> = local.lines().collect();
        for commit in &mut commits {
            commit.is_on_remote = !local.contains(commit.sha.as_str());
        }
    }
    Ok((base.map(|base| base.name), commits))
}

/// Upstream `getCheckoutCommitRecords`.
fn log(git: &GitCli, revision: &[&str], on_base: bool) -> Result<Vec<CheckoutCommit>, String> {
    let mut args = vec!["log"];
    args.extend(revision);
    args.extend([
        "--root",
        "--diff-merges=first-parent",
        // What Git says about signatures would come before the header of a commit.
        "--no-show-signature",
        "--no-relative",
        "-z",
        "--format=%x1e%H%x00%h%x00%an%x00%aI%x00%s",
        "--raw",
        "--numstat",
        "-M",
    ]);
    Ok(parse_log(&read(git, &args)?, on_base))
}

/// Upstream `parseCheckoutCommitRecords`: the header of a commit, the status of each file, and
/// then its counts. A path is read with its record, so that its text is not taken for another.
fn parse_log(output: &str, on_base: bool) -> Vec<CheckoutCommit> {
    use CheckoutCommitFileStatus::{Added, Deleted, Modified, Renamed};
    let mut commits: Vec<CheckoutCommit> = Vec::new();
    let mut statuses = HashMap::new();
    let mut fields = output.split('\0');
    while let Some(field) = fields.next() {
        if let Some(sha) = field.strip_prefix('\x1e') {
            let mut next = || fields.next().unwrap_or_default().to_owned();
            statuses.clear();
            commits.push(CheckoutCommit {
                sha: sha.to_owned(),
                short_sha: next(),
                author_name: next(),
                author_date: next(),
                subject: next(),
                is_on_remote: false,
                is_on_base: Some(on_base),
                files: Vec::new(),
            });
            continue;
        }
        let Some(commit) = commits.last_mut() else {
            continue;
        };
        // Git puts a line break before the first of these.
        if field.starts_with(':') || field.starts_with("\n:") {
            let status = field.rsplit(' ').next().unwrap_or_default();
            let status = status.as_bytes().first();
            if matches!(status, Some(b'R' | b'C')) {
                fields.next();
            }
            let status = match status {
                Some(b'A' | b'C') => Added,
                Some(b'M' | b'T') => Modified,
                Some(b'D') => Deleted,
                Some(b'R') => Renamed,
                _ => continue,
            };
            if let Some(path) = fields.next() {
                statuses.insert(path, status);
            }
            continue;
        }
        let mut columns = field.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            fields.next();
            fields.next().unwrap_or_default()
        } else {
            path
        };
        // A binary file has no counts.
        let count = |count: &str| match count {
            "-" => Some(0.),
            count => count.trim_start().parse::<f64>().ok(),
        };
        if !path.is_empty()
            && let (Some(additions), Some(deletions)) = (count(added), count(removed))
        {
            commit.files.push(CheckoutCommitFile {
                path: path.to_owned(),
                additions,
                deletions,
                status: statuses.get(path).copied(),
            });
        }
    }
    commits
}

/// What the commit `sha` changed in the file at `path`, against its first parent. `None` when it
/// left the file alone, or when the file has no text.
pub(super) fn file(cwd: &str, sha: &str, path: &str) -> Result<Option<ParsedDiffFile>, String> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "._/-".contains(c);
    if sha.is_empty() || !sha.chars().all(safe) || sha.contains("..") {
        return Err(format!("Invalid commit: {sha}"));
    }
    if path.is_empty()
        || Path::new(path).is_absolute()
        || path.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(format!("Invalid path: {path}"));
    }
    let root = read(
        &GitCli::new(Path::new(cwd)),
        &["rev-parse", "--show-toplevel"],
    )?;
    let git = GitCli::new(Path::new(root.trim_end_matches('\n')));
    let revisions = read(
        &git,
        &[
            "rev-list",
            "--parents",
            "--max-count=1",
            "--end-of-options",
            sha,
        ],
    )?;
    let mut revisions = revisions.split_whitespace();
    let head = revisions
        .next()
        .ok_or_else(|| format!("Revision not found: {sha}"))?;
    let base = match revisions.next() {
        Some(parent) => parent.to_owned(),
        None => diff::empty_tree(&git)?,
    };
    // Git pairs a renamed file only when it sees both paths.
    let renames = read(
        &git,
        &[
            "diff",
            "--name-status",
            "-z",
            "-M",
            "--diff-filter=R",
            &base,
            head,
            "--",
        ],
    )?;
    let renames: Vec<_> = renames.split('\0').collect();
    let old = renames
        .as_chunks::<3>()
        .0
        .iter()
        .find(|[_, _, new]| *new == path)
        .map(|[_, old, _]| *old);
    let mut args = vec!["--literal-pathspecs"];
    args.extend(diff::PATCH);
    args.extend(["--src-prefix=a/", "--dst-prefix=b/", &base, head, "--"]);
    args.extend(old);
    args.push(path);
    let output = read(&git, &args)?;
    let entries = diff::parse(&output)?;
    let entry = entries.into_iter().find(|(file, _)| file.path == path);
    let Some((mut file, Some(patch))) = entry else {
        return Ok(None);
    };
    if file.status == Some(DiffFileStatus::Binary) {
        return Ok(None);
    }
    if patch.len() > PATCH_LIMIT {
        file.status = Some(DiffFileStatus::TooLarge);
        return Ok(Some(file));
    }
    file.status = Some(DiffFileStatus::Ok);
    file.hunks = diff::hunks(patch);
    let mut files = [file];
    diff_highlight::highlight(&git, &mut files, &base, Some(head));
    if !diff::fits_response(&files)? {
        // The colors can take more room than the text.
        diff_highlight::strip(&mut files);
    }
    let fits = diff::fits_response(&files)?;
    let [mut file] = files;
    if !fits {
        file.hunks.clear();
        file.status = Some(DiffFileStatus::TooLarge);
    }
    Ok(Some(file))
}
