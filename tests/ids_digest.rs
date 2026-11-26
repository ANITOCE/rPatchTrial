//! T006: RFC 3339 timestamps, record-id shape and the SHA-256 digest formula.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rpatchtrial::{digest, ids};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn hex_of(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn utc_seconds(value: &str) -> Option<u64> {
    ids::parse_rfc3339_utc(value)
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir).expect("read materials dir") {
        let path = entry.expect("materials entry").path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("relative path")
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((relative, fs::read(&path).expect("read materials file")));
        }
    }
}

/// Independent implementation of the documented materials digest formula.
fn expected_materials_digest(dir: &Path) -> String {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files);
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    for (relative, bytes) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        hasher.update(bytes.len().to_string().as_bytes());
        hasher.update([0u8]);
        hasher.update(hex_of(&bytes).as_bytes());
        hasher.update([b'\n']);
    }
    format!(
        "sha256:{}",
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, bytes).expect("write file");
    path
}

#[test]
fn format_utc_matches_known_instants() {
    assert_eq!(ids::format_utc(at(0)), "1970-01-01T00:00:00Z");
    assert_eq!(ids::format_utc(at(1_709_210_096)), "2024-02-29T12:34:56Z");
    assert_eq!(ids::format_utc(at(951_782_400)), "2000-02-29T00:00:00Z");
    assert_eq!(ids::format_utc(at(1_767_225_599)), "2025-12-31T23:59:59Z");
    assert_eq!(ids::format_utc(at(1_795_568_523)), "2026-11-25T01:02:03Z");
    assert_eq!(
        ids::format_record_timestamp(at(1_795_568_523)),
        "20261125T010203Z"
    );
}

#[test]
fn parse_rfc3339_utc_accepts_canonical_utc() {
    assert_eq!(utc_seconds("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(utc_seconds("2024-02-29T12:34:56Z"), Some(1_709_210_096));
    assert_eq!(utc_seconds("2025-12-31T23:59:59Z"), Some(1_767_225_599));
    assert!(ids::is_rfc3339_utc("2026-11-25T01:02:03Z"));
}

#[test]
fn parse_rfc3339_utc_rejects_non_canonical_forms() {
    for bogus in [
        "",
        "2026-11-25 01:02:03Z",
        "2026-11-25T01:02:03+00:00",
        "2026-11-25T01:02:03.123Z",
        "2026-11-25T01:02:03",
        "2024-02-30T00:00:00Z",
        "2023-02-29T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-11-25T24:00:00Z",
        "2026-11-25T01:60:00Z",
    ] {
        assert_eq!(ids::parse_rfc3339_utc(bogus), None, "accepted {bogus:?}");
        assert!(!ids::is_rfc3339_utc(bogus), "accepted {bogus:?}");
    }
}

#[test]
fn record_id_has_contract_shape() {
    let id = ids::format_record_id(at(1_795_568_523), "shipping-threshold", [0xa1, 0xb2, 0xc3]);
    assert_eq!(
        id.ok(),
        Some("20261125T010203Z-shipping-threshold-a1b2c3".to_string())
    );

    let parsed = ids::parse_record_id("20261125T010203Z-shipping-threshold-a1b2c3");
    assert_eq!(
        parsed,
        Some(ids::RecordIdParts {
            timestamp: "20261125T010203Z".to_string(),
            task_id: "shipping-threshold".to_string(),
            suffix: "a1b2c3".to_string(),
        })
    );
}

#[test]
fn record_id_rejects_malformed_input() {
    for bogus in [
        "",
        "20261125T010203Zshipping-threshold-a1b2c3",
        "20261125T010203Z-shipping-threshold",
        "20261125T010203Z--a1b2c3",
        "20261125T010203Z-shipping-threshold-a1b2c",
        "20261125T010203Z-shipping-threshold-a1b2c3d",
        "20261125T010203Z-shipping-threshold-A1B2C3",
        "20261325T010203Z-shipping-threshold-a1b2c3",
        "20261125T246000Z-shipping-threshold-a1b2c3",
        "2026112T010203Z-shipping-threshold-a1b2c3",
        "x20261125T010203Z-shipping-threshold-a1b2c3",
    ] {
        assert_eq!(ids::parse_record_id(bogus), None, "accepted {bogus:?}");
    }

    assert!(
        ids::format_record_id(at(0), "", [0, 0, 0]).is_err(),
        "empty task id must be rejected"
    );
    assert!(
        ids::format_record_id(at(0), "bad/id", [0, 0, 0]).is_err(),
        "task id must not contain path separators"
    );
}

#[test]
fn sha256_known_vectors() {
    assert_eq!(
        digest::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        digest::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        digest::sha256_digest(b"abc"),
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn digest_validation_requires_prefix_and_lowercase_hex() {
    let valid = digest::sha256_digest(b"abc");
    assert!(digest::is_digest(&valid));
    assert!(!digest::is_digest(
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    ));
    assert!(!digest::is_digest(&valid.to_uppercase()));
    assert!(!digest::is_digest(&format!("sha256:{}", "a".repeat(63))));
    assert!(!digest::is_digest(&format!("sha256:{}", "a".repeat(65))));
    assert!(!digest::is_digest(&format!("sha256:{}", "A".repeat(64))));
    assert!(!digest::is_digest(""));
}

#[test]
fn file_digest_reads_raw_bytes() {
    let temp = TempDir::new().expect("tempdir");
    let file = write_file(temp.path(), "task.json", b"abc");
    assert_eq!(
        digest::file_digest(&file).ok(),
        Some(digest::sha256_digest(b"abc"))
    );
    assert!(digest::file_digest(&temp.path().join("missing.json")).is_err());
}

#[test]
fn materials_digest_follows_sorted_formula() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("grading");
    fs::create_dir_all(&root).expect("create materials");
    write_file(&root, "sub/c.txt", b"gamma");
    write_file(&root, "b.txt", b"beta");
    write_file(&root, "a.txt", b"alpha\n");

    let expected = expected_materials_digest(&root);
    assert_eq!(digest::materials_digest(&root).ok(), Some(expected));
    assert_eq!(
        digest::materials_digest(&root).ok(),
        digest::materials_digest(&root).ok(),
        "digest must be stable"
    );
}

#[test]
fn materials_digest_of_empty_directory_is_sha256_of_no_input() {
    let temp = TempDir::new().expect("tempdir");
    assert_eq!(
        digest::materials_digest(temp.path()).ok(),
        Some("sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string())
    );
}

#[test]
fn materials_digest_changes_with_file_content() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("grading");
    fs::create_dir_all(&root).expect("create materials");
    write_file(&root, "run_checks.py", b"print('first')\n");
    let first = digest::materials_digest(&root).ok();
    write_file(&root, "run_checks.py", b"print('second')\n");
    let second = digest::materials_digest(&root).ok();
    assert_ne!(first, second, "content change must change the digest");
    assert!(first.is_some(), "digest must be computed");
}
