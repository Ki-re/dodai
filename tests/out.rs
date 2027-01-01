//! `--out`: the output of a call in a file.
#![cfg(test)]
#![cfg(all(feature = "cli", feature = "testkit"))]

mod common;

use std::fs;
use std::path::Path;

use dodai::testkit::TestHome;
use dodai::testkit::process::finish;
use serde_json::Value;

use common::{add, count, run, shelf};

/// The names in a directory.
fn names(directory: &Path) -> Vec<String> {
    let entries = fs::read_dir(directory).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn a_file_gets_the_output_and_is_replaced_only_with_force() {
    let test = TestHome::new();
    let home = test.path();
    let files = TestHome::new();
    let file = files.path().join("result.json");
    let out = text(&file);
    let read = || fs::read_to_string(&file).unwrap();

    let written = run(home, &["item_add", "name=A Ω", "--out", out]);
    assert_eq!((written.exit, written.stdout.as_str()), (0, ""));
    let first = read();
    assert!(first.is_ascii() && first.ends_with("}\n"), "{first}");
    let result: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(result["name"], "A Ω");

    let error = run(home, &["item_add", "name=B", "--out", out]).error(4, "conflict");
    assert_eq!(error["details"]["reason"], "file_exists");
    assert!(error["hint"].as_str().unwrap().contains("--force"));
    assert_eq!((read(), count(home)), (first, 1));

    // The longer old content is gone completely.
    fs::write(&file, "old".repeat(1000)).unwrap();
    let id = format!("item_id={}", result["item_id"].as_str().unwrap());
    let raw = [
        "item_get", &id, "--raw", "name", "--out", out, "--force", "--pretty",
    ];
    assert_eq!(run(home, &raw).exit, 0);
    assert_eq!(read(), "A Ω");
    assert_eq!(names(files.path()), ["result.json"]);
}

#[test]
fn a_failed_operation_leaves_no_file_and_an_old_one_as_it_is() {
    let test = TestHome::new();
    let home = test.path();
    add(home, "A", 1);
    let files = TestHome::new();
    let (old, new) = (files.path().join("old"), files.path().join("new"));
    fs::write(&old, "old").unwrap();
    for arguments in [
        &["item_add", "name=A", "--out", text(&new)][..],
        &["item_add", "name=A", "--out", text(&old), "--force"],
    ] {
        let error = run(home, arguments).error(4, "conflict");
        assert_eq!(error["details"]["reason"], "name_taken");
        assert_eq!(error.get("hint"), None, "{error}");
    }
    assert_eq!(fs::read(&old).unwrap(), b"old");
    assert_eq!(names(files.path()), ["old"]);
}

#[test]
fn a_write_without_a_place_for_its_result_has_no_effect() {
    let test = TestHome::new();
    let home = test.path();
    let files = TestHome::new();
    let folder = files.path();
    fs::create_dir(folder.join("sub")).unwrap();
    for name in ["missing/x.json", "missing/", "sub", "sub/"] {
        let path = folder.join(name);
        let arguments = ["item_add", "name=A", "--force", "--out", text(&path)];
        let error = run(home, &arguments).error(1, "io");
        assert!(!error.to_string().contains("missing"), "{error}");
    }
    for name in ["x.json", "shelf.db", "missing/x.json", ""] {
        let path = home.join(name);
        let arguments = ["item_add", "name=A", "--force", "--out", text(&path)];
        let error = run(home, &arguments).error(2, "invalid_input");
        assert_eq!(error["details"]["field"], "out");
    }
    assert_eq!(count(home), 0);
    assert_eq!(names(folder), ["sub"]);
    assert!(!home.join("x.json").exists());
}

#[test]
fn a_store_that_does_not_open_is_reported_before_the_file() {
    let foreign = TestHome::new();
    fs::write(foreign.path().join("shelf.db"), "no database").unwrap();
    let inside = foreign.path().join("x.json");
    run(foreign.path(), &["item_count", "--out", text(&inside)]).error(1, "store");
}

#[test]
fn a_relative_path_belongs_to_the_working_directory() {
    let test = TestHome::new();
    let files = TestHome::new();
    let sub = files.path().join("sub");
    fs::create_dir(&sub).unwrap();
    // The first call creates the store as well.
    let home = test.path().join("new");
    for path in ["a.json", "../b.json"] {
        let mut command = shelf(&home);
        command.args(["item_count", "--out", path]);
        assert_eq!(finish(command.current_dir(&sub)).exit, 0);
    }
    assert_eq!(names(&sub), ["a.json"]);
    assert_eq!(names(files.path()), ["b.json", "sub"]);
}

#[test]
fn a_result_without_its_file_says_that_the_write_took_effect() {
    let test = TestHome::new();
    let home = test.path();
    let files = TestHome::new();
    let id = format!("item_id={}", add(home, "Nail", 9));
    let keyed = ["--idempotency-key", "k"];
    for (name, key, hinted) in [
        ("a", &keyed[..], "same idempotency_key"),
        ("b", &[], "do not repeat it"),
    ] {
        // The operation itself takes the name while it runs.
        let file = files.path().join(name);
        let dest = format!("dest={}", file.display());
        let call = [&["item_pack", &id, &dest][..], key].concat();
        let error = run(home, &[&call[..], &["--out", text(&file)]].concat()).error(4, "conflict");
        assert_eq!(error["details"]["reason"], "file_exists");
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains("did take effect"), "{hint}");
        assert!(hint.contains(hinted), "{hint}");
        assert_eq!(fs::read(&file).unwrap(), b"label");
        if !key.is_empty() {
            let again = run(home, &call).json();
            assert_eq!(
                (&again["replayed"], &again["left"]),
                (&true.into(), &8.into())
            );
        }
    }
    assert_eq!(names(files.path()), ["a", "b"]);
    assert_eq!(run(home, &["item_get", &id]).json()["count"], 7);
}
