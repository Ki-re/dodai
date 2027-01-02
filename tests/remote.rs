//! A store on another machine: when it is used, what is missing and what is never done instead.
//! The one of the toy is a directory, and its variable holds a password.
#![cfg(test)]
#![cfg(all(feature = "cli", feature = "testkit"))]

mod common;
#[path = "common/toys.rs"]
mod toys;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use dodai::op::Paths;
use dodai::testkit::TestHome;
use dodai::testkit::process::{Conversation, Outcome, finish};
use serde_json::{Value, json};

use common::{add, count, run, shelf};
use toys::{PASSWORD, shelf_registry};

/// A remote store, and a place where the client has no local one.
struct Setup {
    remote: TestHome,
    local: TestHome,
}

impl Setup {
    fn new() -> Self {
        Self {
            remote: TestHome::new(),
            local: TestHome::new(),
        }
    }

    /// The directory of a local store that does not exist.
    fn none(&self) -> PathBuf {
        self.local.path().join("none")
    }

    fn value(&self) -> String {
        format!("{PASSWORD}@{}", self.remote.path().display())
    }

    fn run(&self, arguments: &[&str]) -> Outcome {
        finish(client(&self.none(), &self.value()).args(arguments))
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(!self.none().exists(), "a local store was created");
        }
    }
}

/// The program with this local store and this value of the variable.
fn client(home: &Path, value: &str) -> Command {
    let mut command = shelf(home);
    command.env("SHELF_STORE", value);
    command
}

fn modern(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
}

/// The error object in the answer to `tools/call`.
#[track_caller]
fn tool_error(answer: &Value) -> Value {
    let result = &answer["result"];
    assert_eq!(result["isError"], true, "{answer}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn every_interface_uses_the_remote_store() {
    let setup = Setup::new();
    let arguments = ["item_add", "name=Nail", "--idempotency-key", "k"];
    let added = setup.run(&[&["--actor", "robot"], &arguments[..]].concat());
    assert_eq!(added.json()["added_by"], "robot");
    assert_eq!(setup.run(&arguments).json()["replayed"], true);
    setup.run(&["item_add", "name=Nail"]).error(4, "conflict");

    let mut batch = Conversation::start(client(&setup.none(), &setup.value()).arg("batch"));
    let answer = batch.ask(&json!({"op": "item_add", "input": {"name": "Saw"}}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(batch.close().success());

    let mut mcp = Conversation::start(client(&setup.none(), &setup.value()).arg("mcp"));
    let call = json!({"name": "item_add", "arguments": {"name": "Axe"}});
    let answer = mcp.ask(&modern("tools/call", call));
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert!(mcp.close().success());
    assert_eq!(count(setup.remote.path()), 3);
}

#[test]
fn the_flag_wins_over_the_variable_and_an_empty_variable_is_none() {
    let setup = Setup::new();
    add(setup.remote.path(), "Nail", 1);
    let local = TestHome::new();
    let path = local.path().to_str().unwrap();
    let items = |command: &mut Command| finish(command).json()["items"].take();
    assert_eq!(
        items(client(local.path(), &setup.value()).arg("item_count")),
        1
    );
    assert!(!local.path().join("shelf.db").exists());

    for arguments in [
        ["--home", path, "item_count"],
        ["item_count", "--home", path],
    ] {
        assert_eq!(
            items(client(&setup.none(), &setup.value()).args(arguments)),
            0
        );
    }
    assert_eq!(items(client(local.path(), "").arg("item_count")), 0);

    let help = setup.run(&["--help"]).stdout;
    assert!(
        help.contains("SHELF_STORE") && help.contains("SHELF_HOME"),
        "{help}"
    );
}

#[test]
fn a_remote_store_that_fails_is_an_error_without_a_fallback_or_its_password() {
    let setup = Setup::new();
    let missing = setup.remote.path().join("missing");
    let unavailable = format!("{PASSWORD}@{}", missing.display());
    for (value, exit, code) in [
        ("hunter2@example", 2, "invalid_input"),
        (&*unavailable, 5, "unavailable"),
    ] {
        let assert_clean = |text: &str| {
            assert!(
                !text.contains("hunter2") && !text.contains(PASSWORD),
                "{text}"
            );
        };
        for arguments in [&["item_count"][..], &["item_add", "name=Nail"]] {
            let outcome = finish(client(&setup.none(), value).args(arguments));
            assert_clean(&outcome.error(exit, code).to_string());
        }

        let mut batch = Conversation::start(client(&setup.none(), value).arg("batch"));
        for _ in 0..2 {
            let answer = batch.ask(&json!({"op": "item_count"}));
            assert_eq!(answer["error"]["code"], code, "{answer}");
            assert_clean(&answer.to_string());
        }
        assert!(batch.close().success());

        // The list of tools needs no store.
        let mut mcp = Conversation::start(client(&setup.none(), value).arg("mcp"));
        let list = mcp.ask(&modern("tools/list", json!({})));
        assert!(list["result"]["tools"].is_array(), "{list}");
        let answer = mcp.ask(&modern("tools/call", json!({"name": "item_count"})));
        assert_eq!(tool_error(&answer)["code"], code);
        assert_clean(&answer.to_string());
        assert!(mcp.close().success());
    }
}

#[test]
fn a_variable_that_is_not_unicode_is_no_reason_for_a_local_store() {
    #[cfg(windows)]
    let end: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
    #[cfg(unix)]
    let end: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    let mut value = std::ffi::OsString::from("hunter2");
    value.push(end);
    let setup = Setup::new();
    let store = |argument: &str| {
        let mut command = client(&setup.none(), "");
        command.env("SHELF_STORE", &value).arg(argument);
        command
    };
    let error = finish(&mut store("item_count")).error(2, "invalid_input");
    assert!(!error.to_string().contains("hunter2"), "{error}");

    let mut batch = Conversation::start(&mut store("batch"));
    let answer = batch.ask(&json!({"op": "item_count"}));
    assert_eq!(answer["error"], error);
    assert!(batch.close().success());

    let mut mcp = Conversation::start(&mut store("mcp"));
    let answer = mcp.ask(&modern("tools/call", json!({"name": "item_count"})));
    assert_eq!(tool_error(&answer), error);
    assert!(mcp.close().success());
}

#[test]
fn what_the_remote_store_does_not_offer_is_an_unknown_operation() {
    let setup = Setup::new();
    let id = add(setup.remote.path(), "Nail", 1);
    let dest = setup.local.path().join("label.txt");
    let input = json!({"item_id": id, "dest": dest});
    let error = setup.run(&["item_pack", "--json", &input.to_string()]);
    let refused = error.error(2, "unknown_op");
    assert_eq!(refused["hint"], "Run it where the store is.");

    let mut batch = Conversation::start(client(&setup.none(), &setup.value()).arg("batch"));
    let answer = batch.ask(&json!({"op": "item_pack", "input": input}));
    assert_eq!(answer["error"], refused);
    assert!(batch.close().success());

    let mut mcp = Conversation::start(client(&setup.none(), &setup.value()).arg("mcp"));
    let call = json!({"name": "item_pack", "arguments": input});
    assert_eq!(tool_error(&mcp.ask(&modern("tools/call", call))), refused);
    assert!(mcp.close().success());
    assert!(!dest.exists());

    // What describes the operations is about the program, not about the store.
    for arguments in [&["ops"][..], &["guide"], &["schema", "item_pack"]] {
        let outcome = setup.run(arguments);
        assert_eq!(outcome.stdout, run(&setup.none(), arguments).stdout);
    }
}

#[test]
fn mcp_lists_only_what_the_remote_store_offers() {
    let setup = Setup::new();
    let registry = shelf_registry();
    let offered = registry.iter().filter(|op| op.paths == Paths::None);
    let offered: Vec<_> = offered.map(|op| op.name).collect();
    let all: Vec<_> = registry.iter().map(|op| op.name).collect();
    assert!(offered.len() < all.len());
    for (value, scope, expected) in [
        (setup.value(), "private", offered),
        ("".into(), "public", all),
    ] {
        let mut mcp = Conversation::start(client(&setup.none(), &value).arg("mcp"));
        let names = |answer: &Value| -> Vec<String> {
            let tools = answer["result"]["tools"].as_array().unwrap().iter();
            tools
                .map(|tool| tool["name"].as_str().unwrap().to_owned())
                .collect()
        };
        let list = mcp.ask(&modern("tools/list", json!({})));
        assert_eq!(names(&list), expected);
        assert_eq!(list["result"]["cacheScope"], scope);
        let discover = mcp.ask(&modern("server/discover", json!({})));
        assert_eq!(discover["result"]["cacheScope"], "public");

        let mut ask = |method: &str| {
            mcp.ask(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}}))
        };
        ask("initialize");
        assert_eq!(names(&ask("tools/list")), expected);
        assert!(mcp.close().success());
    }
}

#[test]
fn the_file_of_out_is_judged_against_the_local_home() {
    let setup = Setup::new();
    let out = setup.local.path().join("out.json");
    let path = out.to_str().unwrap();
    let written = setup.run(&["item_add", "name=Nail", "--out", path]);
    assert_eq!((written.exit, written.stdout.as_str()), (0, ""));
    let result: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    assert_eq!(result["name"], "Nail");

    // The place of a local store stays free, and one that is there is not written into.
    let local = TestHome::new();
    add(local.path(), "Local", 1);
    let before = fs::read(local.path().join("shelf.db")).unwrap();
    let inside = local.path().join("x.json");
    for (home, path) in [(&*setup.none(), &setup.none()), (local.path(), &inside)] {
        let arguments = ["item_add", "name=Saw", "--out", path.to_str().unwrap()];
        let error = finish(client(home, &setup.value()).args(arguments)).error(2, "invalid_input");
        assert_eq!(error["details"]["field"], "out");
        assert!(!path.exists());
        // First the settings, then the path, then the call.
        for (value, field) in [("hunter2", "SHELF_STORE"), ("open-sesame@missing", "out")] {
            let error = finish(client(home, value).args(arguments)).error(2, "invalid_input");
            assert_eq!(error["details"]["field"], field);
        }
    }
    assert_eq!(fs::read(local.path().join("shelf.db")).unwrap(), before);
    assert_eq!(count(setup.remote.path()), 1);
}
