//! T009: unified-diff path parsing and `allowedPaths` scope checks.

use rpatchtrial::error::{ErrorCode, Stage};
use rpatchtrial::patch;

const APPLICABLE: &str = "diff --git a/src/shipping.py b/src/shipping.py\nindex 1111111..2222222 100644\n--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1,2 +1,2 @@\n-def shipping_fee_cents(total):\n+def shipping_fee_cents(total):  # touched\n";

const OUT_OF_SCOPE: &str = "diff --git a/tests/test_shipping.py b/tests/test_shipping.py\nindex 3333333..4444444 100644\n--- a/tests/test_shipping.py\n+++ b/tests/test_shipping.py\n@@ -1 +1 @@\n-assert 1 == 1\n+assert 2 == 2\n";

const MULTI_FILE: &str = "diff --git a/src/shipping.py b/src/shipping.py\n--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/src/new.py b/src/new.py\nnew file mode 100644\n--- /dev/null\n+++ b/src/new.py\n@@ -0,0 +1 @@\n+new\ndiff --git a/src/old.py b/src/old.py\ndeleted file mode 100644\n--- a/src/old.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n";

const RENAME: &str = "diff --git a/src/old_name.py b/src/new_name.py\nsimilarity index 100%\nrename from src/old_name.py\nrename to src/new_name.py\n";

/// Traditional multi-file unified diff without `diff --git` headers.
const TRADITIONAL_MULTI_FILE: &str = "--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1,2 +1,2 @@\n def shipping_fee_cents(total):\n-    return 800\n+    return 900\n--- a/tests/test_shipping.py\n+++ b/tests/test_shipping.py\n@@ -1,2 +1,2 @@\n def test_fee():\n-    assert fee(1) == 800\n+    assert fee(1) == 900\n";

/// Hunk content lines that start with `---` / `+++` are content, not headers.
const TRADITIONAL_DASH_CONTENT: &str = "--- a/src/shipping.py\n+++ b/src/shipping.py\n@@ -1,3 +1,3 @@\n def shipping_fee_cents(total):\n--- removed marking\n++++ added marking\n     return 800\n";

/// A legal path containing spaces. Git does not quote spaces, so the
/// `diff --git` header carries both paths unescaped.
const SPACED_PATH: &str = "diff --git a/dir with space/file.txt b/dir with space/file.txt\nindex 5555555..6666666 100644\n--- a/dir with space/file.txt\n+++ b/dir with space/file.txt\n@@ -1 +1 @@\n-old\n+new\n";

/// A rename whose old and new names contain spaces.
const SPACED_RENAME: &str = "diff --git a/dir with space/old.txt b/dir with space/new.txt\nsimilarity index 100%\nrename from dir with space/old.txt\nrename to dir with space/new.txt\n";

/// An out-of-scope path containing spaces.
const SPACED_OUT_OF_SCOPE: &str = "diff --git a/tests/data with space/x.txt b/tests/data with space/x.txt\n--- a/tests/data with space/x.txt\n+++ b/tests/data with space/x.txt\n@@ -1 +1 @@\n-a\n+b\n";

fn paths(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn blank_patches_are_detected() {
    for blank in [&b""[..], b"\n", b"   \t\r\n\n"] {
        assert!(patch::is_blank_patch(blank), "expected blank patch");
    }
    assert!(!patch::is_blank_patch(APPLICABLE.as_bytes()));
    assert!(!patch::is_blank_patch(OUT_OF_SCOPE.as_bytes()));
}

#[test]
fn parses_single_file_diff() {
    assert_eq!(
        patch::parse_patch_paths(APPLICABLE.as_bytes()).ok(),
        Some(paths(&["src/shipping.py"]))
    );
    assert_eq!(
        patch::parse_patch_paths(b"").ok(),
        Some(Vec::new()),
        "a blank patch touches no paths"
    );
}

#[test]
fn parses_multiple_files_and_dev_null() {
    assert_eq!(
        patch::parse_patch_paths(MULTI_FILE.as_bytes()).ok(),
        Some(paths(&["src/shipping.py", "src/new.py", "src/old.py"]))
    );
}

#[test]
fn parses_renames_once() {
    assert_eq!(
        patch::parse_patch_paths(RENAME.as_bytes()).ok(),
        Some(paths(&["src/old_name.py", "src/new_name.py"]))
    );
}

#[test]
fn parses_traditional_multi_file_diff() {
    assert_eq!(
        patch::parse_patch_paths(TRADITIONAL_MULTI_FILE.as_bytes()).ok(),
        Some(paths(&["src/shipping.py", "tests/test_shipping.py"])),
        "a second file without a diff --git header must still be seen"
    );
}

#[test]
fn dash_prefixed_hunk_content_is_not_a_file_header() {
    assert_eq!(
        patch::parse_patch_paths(TRADITIONAL_DASH_CONTENT.as_bytes()).ok(),
        Some(paths(&["src/shipping.py"]))
    );
}

#[test]
fn check_patch_scope_rejects_traditional_multi_file_patch() {
    let error = patch::check_patch_scope(TRADITIONAL_MULTI_FILE.as_bytes(), &paths(&["src"])).err();
    assert_eq!(
        error.as_ref().map(|error| (error.stage, error.code)),
        Some((Stage::PatchScope, Some(ErrorCode::PathNotAllowed))),
        "the out-of-scope second file must be rejected"
    );
    assert_eq!(
        error.map(|error| error.message.contains("tests/test_shipping.py")),
        Some(true),
        "the offending path must be named"
    );
    assert_eq!(
        patch::check_patch_scope(TRADITIONAL_MULTI_FILE.as_bytes(), &paths(&["src", "tests"])),
        Ok(())
    );
}

#[test]
fn parses_spaced_paths_from_diff_git_headers() {
    assert_eq!(
        patch::parse_patch_paths(SPACED_PATH.as_bytes()).ok(),
        Some(paths(&["dir with space/file.txt"])),
        "one spaced path must yield exactly one parsed path"
    );
    assert_eq!(
        patch::check_patch_scope(SPACED_PATH.as_bytes(), &paths(&["dir with space"])),
        Ok(()),
        "a spaced path inside allowedPaths must be accepted"
    );
    assert_eq!(
        patch::check_patch_scope(SPACED_PATH.as_bytes(), &paths(&["dir with space/file.txt"])),
        Ok(())
    );
}

#[test]
fn parses_spaced_rename_paths() {
    assert_eq!(
        patch::parse_patch_paths(SPACED_RENAME.as_bytes()).ok(),
        Some(paths(&["dir with space/old.txt", "dir with space/new.txt"])),
        "a spaced rename must yield both names and nothing else"
    );
    assert_eq!(
        patch::check_patch_scope(SPACED_RENAME.as_bytes(), &paths(&["dir with space"])),
        Ok(())
    );
}

#[test]
fn rejects_out_of_scope_spaced_paths() {
    let error = patch::check_patch_scope(SPACED_OUT_OF_SCOPE.as_bytes(), &paths(&["src"])).err();
    assert_eq!(
        error.as_ref().map(|error| (error.stage, error.code)),
        Some((Stage::PatchScope, Some(ErrorCode::PathNotAllowed)))
    );
    assert_eq!(
        error.map(|error| error.message.contains("tests/data with space/x.txt")),
        Some(true),
        "the whole spaced path must be named"
    );
    assert_eq!(
        patch::check_patch_scope(SPACED_OUT_OF_SCOPE.as_bytes(), &paths(&["tests"])),
        Ok(())
    );
}

#[test]
fn allowed_paths_match_exact_file_or_directory_prefix() {
    assert!(patch::path_allowed(
        "src/shipping.py",
        &paths(&["src/shipping.py"])
    ));
    assert!(!patch::path_allowed(
        "src/other.py",
        &paths(&["src/shipping.py"])
    ));

    let directory = paths(&["src"]);
    assert!(patch::path_allowed("src/shipping.py", &directory));
    assert!(patch::path_allowed("src/nested/deep.py", &directory));
    assert!(
        !patch::path_allowed("srcx/shipping.py", &directory),
        "prefixes must end on a path segment"
    );
    assert!(!patch::path_allowed("tests/test_shipping.py", &directory));

    assert!(patch::path_allowed("src/shipping.py", &paths(&["src/"])));
}

#[test]
fn validate_scope_rejects_first_disallowed_path() {
    assert_eq!(
        patch::validate_scope(&paths(&["src/shipping.py"]), &paths(&["src/shipping.py"])),
        Ok(())
    );

    let error = patch::validate_scope(
        &paths(&["src/shipping.py", "tests/test_shipping.py"]),
        &paths(&["src/shipping.py"]),
    )
    .err();
    assert_eq!(
        error.as_ref().map(|error| (error.stage, error.code)),
        Some((Stage::PatchScope, Some(ErrorCode::PathNotAllowed)))
    );
    assert_eq!(
        error.map(|error| error.message.contains("tests/test_shipping.py")),
        Some(true),
        "the offending path must be named"
    );
}

#[test]
fn check_patch_scope_accepts_applicable_patch() {
    assert_eq!(
        patch::check_patch_scope(APPLICABLE.as_bytes(), &paths(&["src/shipping.py"])),
        Ok(())
    );
    assert_eq!(
        patch::check_patch_scope(APPLICABLE.as_bytes(), &paths(&["src"])),
        Ok(())
    );
}

#[test]
fn check_patch_scope_rejects_out_of_scope_patch() {
    let error = patch::check_patch_scope(OUT_OF_SCOPE.as_bytes(), &paths(&["src"])).err();
    assert_eq!(
        error.as_ref().map(|error| (error.stage, error.code)),
        Some((Stage::PatchScope, Some(ErrorCode::PathNotAllowed)))
    );
    assert_eq!(
        patch::check_patch_scope(OUT_OF_SCOPE.as_bytes(), &paths(&["src", "tests"])),
        Ok(())
    );
}

#[test]
fn check_patch_scope_ignores_blank_patch() {
    assert_eq!(patch::check_patch_scope(b"", &paths(&[])), Ok(()));
    assert_eq!(patch::check_patch_scope(b" \n\t", &paths(&[])), Ok(()));
}

#[test]
fn git_resolves_ambiguous_spaced_rename_paths() {
    // Both sides contain " b/", so a naive split of the `diff --git` line
    // cannot tell the two names apart. Git can, and its answer is used.
    let patch = "diff --git a/one b/two.txt b/one b/two.txt\n\
similarity index 100%\n\
rename from one b/two.txt\n\
rename to one b/two.txt\n";
    assert_eq!(
        patch::parse_patch_paths(patch.as_bytes()),
        Ok(vec!["one b/two.txt".to_string()])
    );
}

#[test]
fn non_ascii_quoted_paths_are_decoded() {
    let patch = "diff --git \"a/\\346\\226\\207 \\346\\241\\243.txt\" \"b/\\346\\226\\207 \\346\\241\\243.txt\"\n\
new file mode 100644\n\
index 0000000..1111111\n\
--- /dev/null\n\
+++ \"b/\\346\\226\\207 \\346\\241\\243.txt\"\n\
@@ -0,0 +1 @@\n\
+x\n";
    let paths = patch::parse_patch_paths(patch.as_bytes()).expect("parse");
    assert_eq!(paths, vec!["文 档.txt".to_string()]);
    let allowed = vec!["文 档.txt".to_string()];
    assert_eq!(patch::check_patch_scope(patch.as_bytes(), &allowed), Ok(()));
}
