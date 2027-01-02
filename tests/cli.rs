//! One call per process: input, output, exit codes and the built-in commands.
#![cfg(test)]
#![cfg(all(feature = "cli", feature = "testkit"))]

mod common;
#[path = "common/toys.rs"]
mod toys;

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;

use dodai::cli::{Product, ProductCommand, clap};
use dodai::op::Paths;
use dodai::testkit::process::{collect, finish};
use dodai::testkit::{TestHome, repeated_words};
use serde_json::{Value, json};

use common::{add, count, run, run_with_stdin, shelf};
use toys::{SHELF, WHERE, shelf_registry};

#[test]
fn describing_the_operations_opens_no_store() {
    let test = TestHome::new();
    let home = test.path().join("none");
    let registry = shelf_registry();

    let ops = run(&home, &["ops"]);
    assert_eq!(ops.exit, 0);
    for (operation, kind) in registry.iter().zip(["W", "R", "W!", "W-", "R", "R", "W"]) {
        let line = ops
            .stdout
            .lines()
            .find(|line| line.starts_with(operation.name))
            .unwrap();
        assert_eq!(line.split_whitespace().nth(1), Some(kind), "{line}");
        let has_paths = line.split_whitespace().nth(2) == Some("paths");
        assert_eq!(has_paths, operation.paths != Paths::None, "{line}");

        let schema = run(&home, &["schema", operation.name]);
        assert!(schema.stdout.is_ascii());
        let expected = json!({"input": operation.input_schema, "output": operation.output_schema});
        assert_eq!(schema.json(), expected);
        let help = run(&home, &[operation.name, "--help"]);
        assert_eq!((help.exit, help.stderr.as_str()), (0, ""));
        assert!(help.stdout.contains(operation.name));
    }
    let guide = run(&home, &["guide"]);
    assert!(guide.stdout.starts_with("Use item_add before item_take.\n"));
    assert!(guide.stdout.ends_with(&ops.stdout));
    let pretty = run(&home, &["schema", "item_get", "--pretty"]);
    assert!(pretty.stdout.starts_with("{\n  \"input\": {\n"));
    let help = run(&home, &["--help"]);
    assert_eq!((help.exit, help.stderr.as_str()), (0, ""));
    assert!(help.stdout.contains("Keeps what is on a shelf."));
    assert!(help.stdout.contains("SHELF_HOME"));
    assert_eq!(run(&home, &["--version"]).stdout, "shelf 1.2.3\n");
    assert!(!home.exists());
}

#[test]
fn a_command_of_the_product_gets_its_arguments_and_the_home() {
    let test = TestHome::new();
    let home = test.path();
    let other = TestHome::new();
    let path = other.path().to_str().unwrap();
    let plain = json!({"home": home, "port": 7, "actor": null});
    assert_eq!(run(home, &["where"]).json(), plain);
    let given = json!({"home": path, "port": 9, "actor": "b"});
    for arguments in [
        &["where", "--port", "9", "--actor", "b", "--home", path][..],
        &["--home", path, "--actor", "b", "where", "--port", "9"],
        &[
            "--actor", "a", "where", "--home", path, "--actor", "b", "--port=9",
        ],
    ] {
        assert_eq!(run(home, arguments).json(), given, "{arguments:?}");
    }
    // It opens no store unless it does so itself.
    assert_eq!(fs::read_dir(home).unwrap().count(), 0);

    let error = run(home, &["where", "--port", "many"]).error(2, "invalid_input");
    assert_eq!(error["details"]["field"], "arguments");
    let hint = error["hint"].as_str().unwrap();
    assert!(hint.contains("`shelf <command> --help`"), "{hint}");
    let none = home.join("none");
    run(&none, &["where"]).error(1, "io");

    assert!(
        run(home, &["--help"])
            .stdout
            .contains("Print where the store is")
    );
    let help = run(home, &["where", "--help"]);
    assert_eq!((help.exit, help.stderr.as_str()), (0, ""));
    for flag in ["--port <PORT>", "--home <DIR>", "--actor <NAME>"] {
        assert!(help.stdout.contains(flag), "{help:?}");
    }
    // `SHELF_STORE` is for operations; the command gets only `--home`.
    let default = "[default: SHELF_HOME, else ~/.shelf]";
    assert!(help.stdout.contains(default), "{help:?}");
}

#[test]
fn a_word_for_two_things_is_found() {
    const fn named(command: fn() -> clap::Command) -> ProductCommand {
        ProductCommand { command, ..WHERE }
    }
    assert!(repeated_words(&SHELF).is_empty());
    static COMMANDS: [ProductCommand; 6] = [
        WHERE,
        named(|| clap::Command::new("ops")),
        named(|| clap::Command::new("help")),
        named(|| clap::Command::new("item_add")),
        named(|| clap::Command::new("new").alias("batch")),
        WHERE,
    ];
    let product = Product {
        commands: &COMMANDS,
        remote: None,
        ..SHELF
    };
    let mut repeated = repeated_words(&product);
    repeated.sort();
    assert_eq!(repeated, ["batch", "help", "item_add", "ops", "where"]);

    // An argument in the place of one that is added to every command, by its id and by its flag.
    static ARGUMENTS: [ProductCommand; 2] = [
        named(|| clap::Command::new("a").arg(clap::Arg::new("home").long("place"))),
        named(|| {
            let actor = clap::Arg::new("name").long("actor");
            clap::Command::new("b").subcommand(clap::Command::new("c").arg(actor))
        }),
    ];
    let product = Product {
        commands: &ARGUMENTS,
        remote: None,
        ..SHELF
    };
    assert_eq!(repeated_words(&product), ["--home", "--actor"]);
}

#[test]
fn values_are_text_where_the_schema_accepts_text() {
    let test = TestHome::new();
    let home = test.path();
    let added = run(
        home,
        &["item_add", "name=7805=a", "count=5", "labels={\"a\": 1}"],
    )
    .json();
    assert_eq!(added["name"], "7805=a");
    let id = format!("item_id={}", added["item_id"].as_str().unwrap());
    assert_eq!(run(home, &["item_get", &id]).json()["count"], 5);
}

#[test]
fn bad_arguments_name_the_field() {
    let test = TestHome::new();
    let home = test.path().join("none");
    for (arguments, field) in [
        (&["item_add", "name=a", "count=many"][..], "count"),
        (&["item_add", "name=a", "name=b"], "name"),
        (&["item_add", "name"], "arguments"),
        (&["item_add", "--colour"], "arguments"),
        (&["item_add", "name=a", "--force"], "arguments"),
        (
            &["item_add", "--json", "{}", "--json-file", "x"],
            "arguments",
        ),
        (&["item_add", "--field-file", "name"], "arguments"),
        (&["item_add", "name=a", "--field-file", "name=x"], "name"),
        (&["item_add", "--json", "{name: a}"], "json"),
        (&["item_add", "--json", "[1]"], "json"),
        (&[], "arguments"),
        (&["schema"], "arguments"),
        (&["ops", "--colour"], "arguments"),
    ] {
        let error = run(&home, arguments).error(2, "invalid_input");
        assert_eq!(error["details"]["field"], field, "{error}");
    }
    assert!(!home.exists());
    let error = run(test.path(), &["item_add", "name=a", "colour=red"]).error(2, "invalid_input");
    assert_eq!(error["details"]["field"], "*");
}

#[test]
fn json_input_comes_from_an_argument_stdin_or_a_file() {
    let test = TestHome::new();
    let home = test.path();
    let file = home.join("input.json");
    let file_name = file.to_str().unwrap();

    let inline = run(
        home,
        &["item_add", "--json", r#"{"name": "no"}"#, "name=Inline"],
    );
    assert_eq!(inline.json()["name"], "Inline");
    let stdin = r#"{"name": "Stdin Ω"}"#.as_bytes();
    let piped = run_with_stdin(home, &["item_add", "--json", "-"], stdin);
    assert_eq!(piped.json()["name"], "Stdin Ω");
    for text in [r#"{"name": "File"}"#, "\u{feff}{\"name\": \"Marked\"}"] {
        fs::write(&file, text).unwrap();
        run(home, &["item_add", "--json-file", file_name]).json();
    }
    assert_eq!(count(home), 4);
    run(home, &["item_add", "--json-file", "no-such-file.json"]).error(1, "io");
}

#[test]
fn a_field_takes_the_exact_text_of_a_file() {
    let test = TestHome::new();
    let home = test.path();
    let file = home.join("name.txt");
    let argument = |key: &str| format!("{key}={}", file.to_str().unwrap());
    let (name, count_field) = (argument("name"), argument("count"));

    // No type is guessed from the content, and `=` in it means nothing.
    fs::write(&file, "1=@Ω").unwrap();
    let added = run(home, &["item_add", "count=2", "--field-file", &name]).json();
    assert_eq!(added["name"], "1=@Ω");
    // It wins over the same field of the JSON input, as `key=value` does.
    fs::write(&file, "File").unwrap();
    let arguments = [
        "item_add",
        "--json",
        r#"{"name": "no"}"#,
        "--field-file",
        &name,
    ];
    assert_eq!(run(home, &arguments).json()["name"], "File");

    fs::write(&file, "2").unwrap();
    let arguments = ["item_add", "name=a", "--field-file", &count_field];
    let error = run(home, &arguments).error(2, "invalid_input");
    assert_eq!(error["details"]["field"], "count");
    fs::write(&file, b"\xff").unwrap();
    run(home, &["item_add", "--field-file", &name]).error(1, "io");
    run(home, &["item_add", "--field-file", "name=no-such-file"]).error(1, "io");
    assert_eq!(count(home), 2);
}

#[test]
fn every_class_of_error_has_its_exit_code() {
    let test = TestHome::new();
    let home = test.path();
    let id = format!("item_id={}", add(home, "Nail", 1));
    run(home, &["item_get", "item_id=1"]).error(2, "invalid_input");
    run(home, &["item_got", &id]).error(2, "unknown_op");
    run(home, &["item_take", &id, "count=1"]).error(2, "idempotency_key_required");
    run(home, &["item_lend", &id, "--idempotency-key", "k"]).error(2, "idempotency_key_refused");
    let unknown = "item_id=01940000-0000-7000-8000-000000000000";
    run(home, &["item_get", unknown]).error(3, "not_found");
    run(home, &["item_add", "name=Nail"]).error(4, "conflict");
    run(home, &["item_add", "name=a", "--idempotency-key", "k"]).json();
    run(home, &["item_add", "name=b", "--idempotency-key", "k"]).error(4, "idempotency_conflict");
    assert_eq!(count(home), 2);

    let foreign = TestHome::new();
    let text = "this is no database, but a text of some length";
    fs::write(foreign.path().join("shelf.db"), text).unwrap();
    run(foreign.path(), &["item_count"]).error(1, "store");
}

#[test]
fn a_repeated_call_with_the_same_key_is_replayed() {
    let test = TestHome::new();
    let home = test.path();
    let arguments = ["item_add", "name=a", "--idempotency-key", "k"];
    let first = run(home, &arguments).json();
    assert_eq!(first["replayed"], Value::Null);
    let second = run(home, &arguments).json();
    assert_eq!(second["replayed"], true);
    assert_eq!(second["item_id"], first["item_id"]);
    assert_eq!(count(home), 1);
}

/// The error of a call that reads its input from stdin and whose stdout nobody reads.
fn lose_result(home: &Path, arguments: &[&str]) -> Value {
    let mut child = shelf(home)
        .args(arguments)
        .args(["--json", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It waits for its input, so nobody reads its stdout any more when it writes.
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    collect(child).error(1, "io")
}

#[test]
fn a_lost_result_of_a_read_has_no_effect_to_report() {
    let test = TestHome::new();
    let error = lose_result(test.path(), &["item_count"]);
    assert_eq!(error.get("hint"), None, "{error}");
}

#[test]
fn a_lost_result_is_got_again_with_the_key_only() {
    let test = TestHome::new();
    let home = test.path();
    let flag = ["--idempotency-key", "a"];
    let field = ["idempotency_key=b"];
    for (name, key, hinted) in [
        ("name=flag", &flag[..], "same idempotency_key"),
        ("name=field", &field[..], "same idempotency_key"),
        ("name=none", &[], "do not repeat it"),
    ] {
        let error = lose_result(home, &[&["item_add", name], key].concat());
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains("did take effect"), "{hint}");
        assert!(hint.contains(hinted), "{hint}");
        if !key.is_empty() {
            let mut arguments = vec!["item_add", name];
            arguments.extend(key);
            assert_eq!(run(home, &arguments).json()["replayed"], true);
        }
    }
    assert_eq!(count(home), 3);
}

#[test]
fn output_is_ascii_and_can_be_indented_or_raw() {
    let test = TestHome::new();
    let home = test.path();
    let created = run(home, &["item_add", "name=4.7 kΩ 10 µF"]);
    assert!(created.stdout.is_ascii());
    assert!(created.stdout.contains("4.7 k\\u03a9 10 \\u00b5F"));
    assert_eq!(created.stdout.lines().count(), 1);
    let id = format!("item_id={}", created.json()["item_id"].as_str().unwrap());

    let pretty = run(home, &["item_get", &id, "--pretty"]);
    assert!(pretty.stdout.starts_with("{\n  \""), "{pretty:?}");
    assert!(pretty.stdout.is_ascii());
    assert_eq!(pretty.json()["name"], "4.7 kΩ 10 µF");

    let raw = run(home, &["item_get", &id, "--raw", "name"]);
    assert_eq!((raw.exit, raw.stdout.as_str()), (0, "4.7 kΩ 10 µF"));

    // A field that cannot be printed is refused before anything is written.
    for field in ["prepared", "replayed", "nothing"] {
        let error = run(home, &["item_add", "name=b", "--raw", field]).error(2, "invalid_input");
        assert_eq!(error["details"]["field"], "raw");
    }
    assert_eq!(count(home), 1);
}

#[test]
fn an_unknown_operation_suggests_the_closest_one() {
    let test = TestHome::new();
    let home = test.path().join("none");
    for arguments in [&["item_ad", "name=a"][..], &["schema", "add_item"]] {
        let error = run(&home, arguments).error(2, "unknown_op");
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains("`item_add`"), "{hint}");
    }
    assert!(!home.exists());
}

#[test]
fn help_for_an_operation_and_an_empty_name_have_hints() {
    let test = TestHome::new();
    for (arguments, hinted) in [
        (&["help", "item_add"][..], "`shelf <operation> --help`"),
        (&["help", "nothing"], "`shelf <command> --help`"),
        (&["item_add", "name= "], "Send the name"),
    ] {
        let error = run(test.path(), arguments).error(2, "invalid_input");
        let hint = error["hint"].as_str().unwrap();
        assert!(hint.contains(hinted), "{hint}");
    }
}

#[test]
fn flags_win_over_the_environment_and_the_later_flag_over_the_earlier() {
    let test = TestHome::new();
    let home = test.path();
    let mut names = 0;
    let mut actor = |before: &[&str], after: &[&str], variable: Option<&str>| {
        names += 1;
        let name = format!("name={names}");
        let mut command = shelf(home);
        command.args(before).args(["item_add", &name]).args(after);
        if let Some(variable) = variable {
            command.env("SHELF_ACTOR", variable);
        }
        finish(&mut command).json()["added_by"].take()
    };
    let (a, b) = (&["--actor", "a"][..], &["--actor", "b"][..]);
    assert_eq!(actor(&[], &[], Some("env")), "env");
    assert_eq!(actor(a, &[], Some("env")), "a");
    assert_eq!(actor(&[], b, Some("env")), "b");
    assert_eq!(actor(a, b, None), "b");
    assert_eq!(actor(&["--actor", ""], &[], Some("env")), "env");
    assert_eq!(actor(&[], &[], None), "");

    // `--home` wins over the variable of the product.
    let other = home.join("other");
    let other = other.to_str().unwrap();
    assert_eq!(
        run(home, &["--home", other, "item_count"]).json()["items"],
        0
    );
    assert_eq!(
        run(home, &["item_count", "--home", other]).json()["items"],
        0
    );
    assert_eq!(count(home), 6);
}
