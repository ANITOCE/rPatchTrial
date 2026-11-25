//! Unified-diff path parsing and `allowedPaths` scope checking.

use std::collections::HashSet;

use crate::error::{ErrorCode, Result, Stage, StageError};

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
/// - Recognizes `diff --git a/x b/y`, traditional `--- a/x` / `+++ b/y` file
///   headers, `rename from` / `rename to`, and `copy from` / `copy to` lines.
/// - Tracks each `@@ -l,s +l,s @@` hunk until both line counts are consumed, so
///   a traditional multi-file diff without `diff --git` headers is parsed in
///   full: the second file's `---`/`+++` header is not mistaken for hunk
///   content. A line such as `--- x` inside a hunk is content.
/// - Strips the `a/` and `b/` prefixes and maps `/dev/null` to no path.
/// - Returns each path once, in first-seen order.
pub fn parse_patch_paths(bytes: &[u8]) -> Result<Vec<String>> {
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

/// Splits the two paths of a `diff --git` line, honouring double quotes.
fn diff_paths(rest: &str) -> Vec<String> {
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
    let token = token.trim_matches('"');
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
