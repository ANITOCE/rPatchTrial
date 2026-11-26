//! Unified-diff path parsing and `allowedPaths` scope checking.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{ErrorCode, Result, Stage, StageError};

/// Empty directory used as git's working directory for path queries.
///
/// It is created outside the repository under the system temp directory and
/// removed on drop, so a query cannot inherit a repository prefix even when
/// the CLI runs inside a work tree.
struct IsolationDir {
    path: PathBuf,
}

impl IsolationDir {
    fn create() -> Option<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "rpatchtrial-paths-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).ok()?;
        Some(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolationDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Returns `true` when `bytes` is empty or contains only ASCII/Unicode
/// whitespace. Such a candidate is graded exactly like `--baseline`.
pub fn is_blank_patch(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim().is_empty(),
        Err(_) => false,
    }
}

/// Returns `true` when `path` is covered by `allowed`.
///
/// A path is covered when it equals an allowed entry or starts with
/// `<entry>/` (directory prefix at a path-segment boundary). Comparison uses
/// `/` separators; backslashes are normalized to `/` first.
pub fn path_allowed(path: &str, allowed: &[String]) -> bool {
    let path = normalize_path(path);
    allowed.iter().any(|entry| {
        let entry = normalize_path(entry);
        let entry = entry.trim_end_matches('/');
        !entry.is_empty() && (path == entry || path.starts_with(&format!("{entry}/")))
    })
}

/// Extracts the repository-relative paths touched by a unified diff.
///
/// `git apply --numstat -z` is the authority whenever it can parse the patch:
/// it resolves ambiguous `diff --git` splits, C-quoted names and non-ASCII
/// paths exactly as `git apply` does. The textual parser below is only the
/// fallback for bytes git refuses to read, which cannot be applied either.
///
/// The fallback recognizes `diff --git a/x b/y`, traditional `--- a/x` /
/// `+++ b/y` headers, `rename from` / `rename to` and `copy from` / `copy to`,
/// and tracks each `@@ -l,s +l,s @@` hunk so a later file header is not read as
/// content. Both paths strip the `a/`/`b/` prefixes, drop `/dev/null` and
/// return each path once in first-seen order.
pub fn parse_patch_paths(bytes: &[u8]) -> Result<Vec<String>> {
    if let Some(paths) = git_apply_paths(bytes) {
        return Ok(paths);
    }
    parse_patch_paths_textual(bytes)
}

/// Asks git for the paths a patch touches.
///
/// Git resolves a patch relative to its working directory and strips the
/// caller's repository prefix, so the query always runs in an empty directory
/// outside any repository. Without that isolation the same patch would report
/// different paths — and therefore a different stage — depending on where the
/// CLI was started.
///
/// Returns `None` when git is unavailable or rejects the patch so the caller
/// falls back to the textual parser.
fn git_apply_paths(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let isolation = IsolationDir::create()?;
    git_apply_paths_in(isolation.path(), bytes)
}

fn git_apply_paths_in(cwd: &Path, bytes: &[u8]) -> Option<Vec<String>> {
    let mut child = Command::new("git")
        .current_dir(cwd)
        .env("GIT_CEILING_DIRECTORIES", cwd)
        .args(["apply", "--numstat", "-z", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    {
        let mut stdin = child.stdin.take()?;
        stdin.write_all(bytes).ok()?;
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    // `--numstat` only names the destination of a rename or copy, so the
    // source names come first from the `rename from` / `copy from` headers.
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        if let Some(source) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("copy from "))
        {
            push_path(source, false, &mut paths, &mut seen);
        }
    }
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let record = String::from_utf8_lossy(record);
        let Some((_, path)) = record.split_once('\t') else {
            continue;
        };
        let Some((_, path)) = path.split_once('\t') else {
            continue;
        };
        push_path(path, false, &mut paths, &mut seen);
    }
    Some(paths)
}

fn parse_patch_paths_textual(bytes: &[u8]) -> Result<Vec<String>> {
    let text = std::str::from_utf8(bytes).map_err(|error| {
        StageError::new(
            Stage::Internal,
            ErrorCode::Internal,
            format!("patch is not valid UTF-8: {error}"),
        )
    })?;

    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut hunk: Option<HunkBody> = None;
    for line in text.lines() {
        if let Some(body) = hunk.as_mut() {
            if body.consume(line) {
                hunk = None;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            for token in diff_paths(rest).iter().take(2) {
                push_path(token, true, &mut paths, &mut seen);
            }
        } else if line.starts_with("@@") {
            hunk = HunkBody::parse(line).filter(|body| !body.finished());
        } else if line.starts_with("--- ") || line.starts_with("+++ ") {
            let value = line
                .strip_prefix("--- ")
                .or_else(|| line.strip_prefix("+++ "))
                .unwrap_or("")
                .split('\t')
                .next()
                .unwrap_or("");
            push_path(value, true, &mut paths, &mut seen);
        } else if let Some(value) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("rename to "))
            .or_else(|| line.strip_prefix("copy from "))
            .or_else(|| line.strip_prefix("copy to "))
        {
            push_path(value, false, &mut paths, &mut seen);
        }
    }
    Ok(paths)
}

/// Remaining old/new line counts of one unified-diff hunk.
struct HunkBody {
    old_remaining: usize,
    new_remaining: usize,
}

impl HunkBody {
    /// Parses `@@ -l,s +l,s @@`; an omitted count means one line.
    fn parse(header: &str) -> Option<Self> {
        let rest = header.strip_prefix("@@")?;
        let end = rest.find("@@")?;
        let mut old = None;
        let mut new = None;
        for token in rest[..end].split_whitespace() {
            if let Some(range) = token.strip_prefix('-') {
                old = Some(range_count(range)?);
            } else if let Some(range) = token.strip_prefix('+') {
                new = Some(range_count(range)?);
            }
        }
        Some(Self {
            old_remaining: old?,
            new_remaining: new?,
        })
    }

    fn finished(&self) -> bool {
        self.old_remaining == 0 && self.new_remaining == 0
    }

    /// Consumes one hunk line; returns `true` when the hunk is complete.
    ///
    /// `git apply` only accepts context (` ` or empty), removal (`-`) and
    /// addition (`+`) lines here, plus `\ No newline at end of file`.
    fn consume(&mut self, line: &str) -> bool {
        match line.as_bytes().first() {
            Some(b'-') => self.old_remaining = self.old_remaining.saturating_sub(1),
            Some(b'+') => self.new_remaining = self.new_remaining.saturating_sub(1),
            Some(b'\\') => {}
            _ => {
                self.old_remaining = self.old_remaining.saturating_sub(1);
                self.new_remaining = self.new_remaining.saturating_sub(1);
            }
        }
        self.finished()
    }
}

fn range_count(range: &str) -> Option<usize> {
    match range.split_once(',') {
        Some((_, count)) => count.parse().ok(),
        None => Some(1),
    }
}

/// Splits the two paths of a `diff --git` line.
///
/// Git does not quote spaces, so the split point is the boundary between the
/// `a/` and the `b/` half rather than the first whitespace. A boundary whose
/// halves name the same path wins (an ordinary modification); otherwise the
/// boundary whose halves share the longest prefix wins (a rename or copy).
/// Quoted tokens and lines without a usable pair fall back to the quote-aware
/// whitespace split.
fn diff_paths(rest: &str) -> Vec<String> {
    split_diff_path_pair(rest).unwrap_or_else(|| split_quoted_tokens(rest))
}

/// Finds the `a/<path>` / `b/<path>` split point in `rest`.
fn split_diff_path_pair(rest: &str) -> Option<Vec<String>> {
    let rest = rest.trim();
    let mut best: Option<(usize, &str, &str)> = None;
    for (index, character) in rest.char_indices() {
        if character != ' ' && character != '\t' {
            continue;
        }
        let (left, right) = (rest[..index].trim_end(), rest[index + 1..].trim_start());
        let (Some(left_path), Some(right_path)) = (
            strip_diff_prefix(left, "a/"),
            strip_diff_prefix(right, "b/"),
        ) else {
            continue;
        };
        if left_path == right_path {
            return Some(vec![left.to_string(), right.to_string()]);
        }
        let common = left_path
            .chars()
            .zip(right_path.chars())
            .take_while(|(left, right)| left == right)
            .count();
        if best.is_none_or(|(best_common, _, _)| common > best_common) {
            best = Some((common, left, right));
        }
    }
    best.map(|(_, left, right)| vec![left.to_string(), right.to_string()])
}

fn strip_diff_prefix<'a>(token: &'a str, prefix: &str) -> Option<&'a str> {
    token.trim_matches('"').strip_prefix(prefix)
}

/// Splits on whitespace outside double quotes.
fn split_quoted_tokens(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in rest.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                current.push(character);
            }
            ' ' | '\t' if !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Rejects paths outside `allowed`.
///
/// Failure is `patch-scope` / `path-not-allowed` and names the first
/// offending path in the message.
pub fn validate_scope(paths: &[String], allowed: &[String]) -> Result<()> {
    for path in paths {
        if !path_allowed(path, allowed) {
            return Err(StageError::new(
                Stage::PatchScope,
                ErrorCode::PathNotAllowed,
                format!("{path} is outside allowedPaths"),
            ));
        }
    }
    Ok(())
}

/// Parses `patch` and validates its paths against `allowed`.
pub fn check_patch_scope(patch: &[u8], allowed: &[String]) -> Result<()> {
    if is_blank_patch(patch) {
        return Ok(());
    }
    let paths = parse_patch_paths(patch)?;
    validate_scope(&paths, allowed)
}

fn push_path(token: &str, diff_prefix: bool, paths: &mut Vec<String>, seen: &mut HashSet<String>) {
    let decoded = decode_quoted(token);
    let token = decoded.as_str();
    if token == "/dev/null" {
        return;
    }
    let stripped = if diff_prefix {
        token
            .strip_prefix("a/")
            .or_else(|| token.strip_prefix("b/"))
            .unwrap_or(token)
    } else {
        token
    };
    if stripped.is_empty() {
        return;
    }
    if seen.insert(stripped.to_string()) {
        paths.push(stripped.to_string());
    }
}

fn normalize_path(value: &str) -> String {
    value.replace('\\', "/")
}

/// Decodes a Git C-quoted path (`"a/\346\226\207.txt"`).
///
/// Unquoted tokens are returned unchanged. `\t`, `\n`, `\r`, `\"`, `\\` and
/// three-digit octal escapes are decoded; anything else is kept verbatim so a
/// malformed token still fails closed through the allow list.
fn decode_quoted(token: &str) -> String {
    let Some(inner) = token
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return token.to_string();
    };
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 1 < bytes.len() {
            match bytes[index + 1] {
                b't' => {
                    out.push(b'\t');
                    index += 2;
                    continue;
                }
                b'n' => {
                    out.push(b'\n');
                    index += 2;
                    continue;
                }
                b'r' => {
                    out.push(b'\r');
                    index += 2;
                    continue;
                }
                b'"' => {
                    out.push(b'"');
                    index += 2;
                    continue;
                }
                b'\\' => {
                    out.push(b'\\');
                    index += 2;
                    continue;
                }
                b'0'..=b'7' if index + 3 < bytes.len() => {
                    let digits = &bytes[index + 1..index + 4];
                    let octal = digits.iter().try_fold(0u32, |value, digit| {
                        (b'0'..=b'7')
                            .contains(digit)
                            .then(|| value * 8 + u32::from(digit - b'0'))
                    });
                    if let Some(value) = octal.filter(|value| *value <= 0xff) {
                        out.push(value as u8);
                        index += 4;
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::Mutex;

    const QUOTED_PATCH: &str = "diff --git \"a/\\346\\226\\207 \\346\\241\\243.txt\" \"b/\\346\\226\\207 \\346\\241\\243.txt\"\n\
new file mode 100644\n\
--- /dev/null\n\
+++ \"b/\\346\\226\\207 \\346\\241\\243.txt\"\n\
@@ -0,0 +1 @@\n\
+x\n";

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "rpatchtrial")
            .env("GIT_AUTHOR_EMAIL", "rpatchtrial@example.com")
            .env("GIT_COMMITTER_NAME", "rpatchtrial")
            .env("GIT_COMMITTER_EMAIL", "rpatchtrial@example.com")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .expect("spawn git");
        assert!(output.status.success(), "git {args:?} failed");
    }

    fn temp_repo() -> PathBuf {
        let temp = std::env::temp_dir().join(format!(
            "rpatchtrial-cwd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(temp.join("src")).expect("temp repo");
        git(&temp, &["init", "-q"]);
        std::fs::write(temp.join("src/shipping.py"), "x = 1\n").expect("write");
        git(&temp, &["add", "--all"]);
        git(&temp, &["commit", "-q", "-m", "baseline"]);
        temp
    }

    /// Restores the process working directory when the test ends or panics.
    struct CwdGuard(PathBuf);

    impl CwdGuard {
        fn enter(dir: &Path) -> Self {
            let original = std::env::current_dir().expect("current dir");
            std::env::set_current_dir(dir).expect("enter dir");
            Self(original)
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    /// The process working directory is global, so only this test changes it.
    static CWD_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn path_queries_do_not_depend_on_the_calling_directory() {
        let _lock = CWD_LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
        let repo = temp_repo();
        let expected = Some(vec!["文 档.txt".to_string()]);

        let from_root = {
            let _guard = CwdGuard::enter(&repo);
            parse_patch_paths(QUOTED_PATCH.as_bytes()).ok()
        };
        let from_subdir = {
            let _guard = CwdGuard::enter(&repo.join("src"));
            parse_patch_paths(QUOTED_PATCH.as_bytes()).ok()
        };

        assert_eq!(from_root, expected, "repository root");
        assert_eq!(
            from_subdir, expected,
            "a subdirectory of a repository must not change the path set"
        );

        let _ = std::fs::remove_dir_all(&repo);
    }
}
