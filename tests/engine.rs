//! The engine through its public API, with two products.
#![cfg(test)]
#![cfg(feature = "testkit")]

#[path = "common/toys.rs"]
mod toys;

use std::collections::{BTreeMap, HashSet};
use std::sync::Barrier;
use std::thread;

use dodai::op::{Idempotency, Op, OpKind, Operation, Paths, Registry};
use dodai::testkit::{TestHome, repeated_names, unreadable};
use dodai::{CallMeta, Engine, ErrorCode, Result, Scope, Tx};
use rusqlite::TransactionBehavior;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use toys::{
    DiaryEnv, IdDraw, IdDrawInput, ItemAdd, ItemAddInput, ItemId, Kind, Left, NoteInput, NoteWrite,
    ShelfEnv, add_with_key, diary_registry, open_diary, open_shelf, shelf_registry,
};

fn keyed(key: &str) -> CallMeta {
    CallMeta {
        idempotency_key: Some(key.to_owned()),
        ..CallMeta::default()
    }
}

fn shelf() -> (TestHome, Engine<ShelfEnv>) {
    let home = TestHome::new();
    let engine = open_shelf(home.home()).unwrap();
    (home, engine)
}

fn call(engine: &Engine<ShelfEnv>, op: &str, input: Value) -> Result<Value> {
    engine.call(op, input, &CallMeta::default())
}

fn add(engine: &Engine<ShelfEnv>, name: &str, count: u32) -> String {
    let added = call(engine, "item_add", json!({"name": name, "count": count})).unwrap();
    added["item_id"].as_str().unwrap().to_owned()
}

fn item_count(engine: &Engine<ShelfEnv>) -> u64 {
    call(engine, "item_count", json!({})).unwrap()["items"]
        .as_u64()
        .unwrap()
}

fn on_hand(engine: &Engine<ShelfEnv>, id: &str) -> u64 {
    call(engine, "item_get", json!({"item_id": id})).unwrap()["count"]
        .as_u64()
        .unwrap()
}

#[test]
fn each_product_answers_from_its_own_registry() {
    let (_shelf_home, shelf) = shelf();
    let diary_home = TestHome::new();
    let diary = open_diary(diary_home.home()).unwrap();

    let note = diary
        .call("note_write", json!({"text": "dear"}), &CallMeta::default())
        .unwrap();
    assert_eq!(note["signed"], "yours truly");
    let typed = diary
        .run::<NoteWrite>(
            NoteInput {
                text: "again".to_owned(),
            },
            &CallMeta::default(),
        )
        .unwrap();
    assert_eq!(typed.output.signed, diary.env().signature);
    add(&shelf, "Saw", 1);

    let error = shelf
        .call("note_write", json!({"text": "x"}), &CallMeta::default())
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::UNKNOWN_OP);
    let error = diary
        .call("item_count", json!({}), &CallMeta::default())
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::UNKNOWN_OP);
    assert!(diary.registry().get("item_add").is_none());
    assert!(shelf.registry().get("note_write").is_none());
    assert_eq!(diary_registry().iter().count(), 1);
}

#[test]
fn a_store_of_one_product_is_foreign_to_the_other() {
    let home = TestHome::new();
    drop(open_shelf(home.home()).unwrap());
    std::fs::copy(home.path().join("shelf.db"), home.path().join("diary.db")).unwrap();
    let error = open_diary(home.home()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::STORE);
    assert_eq!(error.details()["reason"], "not_a_diary_store");
}

#[test]
fn what_is_written_is_read_again_after_reopening() {
    let (home, engine) = shelf();
    let meta = CallMeta {
        actor: "me".to_owned(),
        ..CallMeta::default()
    };
    let input = json!({"name": "Saw", "kind": "tool", "count": 2});
    let added = engine.call("item_add", input, &meta).unwrap();
    assert!(added.get("replayed").is_none());
    drop(engine);

    let engine = open_shelf(home.home()).unwrap();
    let item = call(&engine, "item_get", json!({"item_id": added["item_id"]})).unwrap();
    assert_eq!(item["name"], "Saw");
    assert_eq!(item["kind"], "tool");
    assert_eq!(item["added_by"], "me");
}

#[test]
fn a_replay_repeats_neither_prepare_nor_run() {
    let (_home, engine) = shelf();
    let input = json!({"name": "Saw"});
    let first = engine.call("item_add", input.clone(), &keyed("k")).unwrap();
    // The same request, with its defaults written out and its key in the input.
    let same = json!({"name": "Saw", "count": 0, "labels": {}, "idempotency_key": "k"});
    let second = call(&engine, "item_add", same).unwrap();
    assert_eq!(second["replayed"], true);
    assert_eq!(second["item_id"], first["item_id"]);
    assert_eq!(second["prepared"], 1);
    assert_eq!(engine.env().prepared.get(), 1);
    assert_eq!(engine.env().runs.get(), 1);
    assert_eq!(item_count(&engine), 1);

    // The typed call says it too.
    let input: ItemAddInput = serde_json::from_value(input).unwrap();
    assert!(engine.run::<ItemAdd>(input, &keyed("k")).unwrap().replayed);
}

#[test]
fn a_key_belongs_to_one_request_of_one_operation() {
    let (_home, engine) = shelf();
    add_with_key(&engine, "Saw", "k").unwrap();
    let error = add_with_key(&engine, "Axe", "k").unwrap_err();
    assert_eq!(error.code(), ErrorCode::IDEMPOTENCY_CONFLICT);
    // After an upgrade that adds a field this can be a retry, so the hint warns of a second effect.
    let hint = error.hint().unwrap();
    assert!(hint.contains("took effect"), "{hint}");
    assert!(hint.contains("read the current state"), "{hint}");
    assert_eq!(item_count(&engine), 1);
    // Another operation has its own keys.
    let id = add(&engine, "Nail", 5);
    let take = json!({"item_id": id, "count": 1});
    assert!(engine.call("item_take", take, &keyed("k")).is_ok());
}

/// Input with JSON of any form.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FormInput {
    name: String,
    kind: Option<Kind>,
    count: u32,
    labels: BTreeMap<String, u32>,
    extra: Value,
}

struct FormKeep;

impl Op<ShelfEnv> for FormKeep {
    const NAME: &'static str = "form_keep";
    const DESCRIPTION: &'static str = "";
    const KIND: OpKind = OpKind::Write {
        idempotency: Idempotency::Required,
    };
    const PATHS: Paths = Paths::None;
    type Input = FormInput;
    type Output = Left;
    type Prepared = ();

    fn run(_: &Tx<'_, ShelfEnv>, _: &FormInput, (): ()) -> Result<Left> {
        Ok(Left { left: 0 })
    }
}

/// Stores remember these hashes. Both were computed by the program that this engine was copied
/// from, in the last release with an engine of its own.
#[test]
fn a_key_of_an_older_store_is_replayed() {
    let (_home, engine) = shelf();
    let remember = |op: &str, hash: &str, response: Value| {
        let row = [op, hash, &response.to_string()];
        let insert = "INSERT INTO idempotency VALUES (?1, 'k', ?2, ?3, '')";
        engine.database().connection().execute(insert, row).unwrap();
    };
    remember(
        ItemAdd::NAME,
        "62192237c64fc0a1d90aeb055c855e8f284b4ed6033a13c393b75ff4c670ee2f",
        json!({
            "item_id": "0193f1c0-0000-7000-8000-000000000001",
            "name": "Saw Ω", "added_by": "", "prepared": 1,
        }),
    );
    let input = json!({"name": "Saw Ω", "kind": "tool", "count": 2, "labels": {"b": 2, "a": 1}});
    let reply = engine.call("item_add", input, &keyed("k")).unwrap();
    assert_eq!(reply["replayed"], true);

    remember(
        FormKeep::NAME,
        "4af1c91fb8dde5c44d045d6217096718c67a54470d133c423c454a41473bf36b",
        json!({"left": 7}),
    );
    let input = FormInput {
        name: "Saw".to_owned(),
        kind: None,
        count: 0,
        labels: BTreeMap::new(),
        extra: json!({"z": [{"y": 1, "x": 0.1}], "a": null}),
    };
    let reply = engine.run::<FormKeep>(input, &keyed("k")).unwrap();
    assert!(reply.replayed);
    assert_eq!(reply.output.left, 7);
}

#[test]
fn two_keys_for_one_call_and_bad_keys_are_refused() {
    let (_home, engine) = shelf();
    for key in [json!("other"), json!(5), json!(""), json!("x".repeat(129))] {
        let input = json!({"name": "Saw", "idempotency_key": key});
        let error = engine.call("item_add", input, &keyed("k")).unwrap_err();
        assert_eq!(error.code(), ErrorCode::INVALID_INPUT);
        assert_eq!(error.details()["field"], "idempotency_key");
    }
    assert_eq!(item_count(&engine), 0);
}

#[test]
fn an_error_rolls_back_the_effect_and_the_key() {
    let (_home, engine) = shelf();
    engine.env().fails.set(true);
    let error = add_with_key(&engine, "Saw", "k").unwrap_err();
    assert_eq!(error.code(), ErrorCode::IO);
    assert_eq!(item_count(&engine), 0);
    engine.env().fails.set(false);
    let reply = engine
        .call("item_add", json!({"name": "Saw"}), &keyed("k"))
        .unwrap();
    assert!(reply.get("replayed").is_none());
    assert_eq!(item_count(&engine), 1);
}

#[test]
fn a_failed_prepare_returns_the_answer_recorded_meanwhile() {
    let (_home, engine) = shelf();
    engine.env().overtaken.set(Some(&["Saw"]));
    let reply = engine
        .call("item_add", json!({"name": "Saw"}), &keyed("k"))
        .unwrap();
    assert_eq!(reply["replayed"], true);
    assert_eq!(engine.env().runs.get(), 0);
    assert_eq!(item_count(&engine), 1);
}

#[test]
fn a_failed_prepare_finds_the_key_used_for_another_input() {
    let (_home, engine) = shelf();
    engine.env().overtaken.set(Some(&["Axe"]));
    let error = add_with_key(&engine, "Saw", "k").unwrap_err();
    assert_eq!(error.code(), ErrorCode::IDEMPOTENCY_CONFLICT);
    assert_eq!(item_count(&engine), 1);
}

#[test]
fn a_failed_prepare_without_a_recorded_answer_is_its_error() {
    let (home, engine) = shelf();
    // With a key and nothing recorded. The lookup does not wait for another writer.
    let other = open_shelf(home.home()).unwrap();
    let writer = other
        .database()
        .begin(TransactionBehavior::Immediate)
        .unwrap();
    engine.env().overtaken.set(Some(&[]));
    let error = add_with_key(&engine, "Saw", "k").unwrap_err();
    assert_eq!(error.code(), ErrorCode::IO);
    assert_eq!(error.message(), "the file is gone");
    drop(writer);

    // Without a key, whatever is recorded.
    engine.env().overtaken.set(Some(&["Saw"]));
    let error = call(&engine, "item_add", json!({"name": "Saw"})).unwrap_err();
    assert_eq!(error.message(), "the file is gone");
    assert_eq!(item_count(&engine), 1);
}

#[test]
fn an_unreadable_remembered_response_says_that_the_call_took_effect() {
    let (_home, engine) = shelf();
    add_with_key(&engine, "Saw", "k").unwrap();
    engine
        .database()
        .connection()
        .execute("UPDATE idempotency SET response = '{}'", [])
        .unwrap();
    let error = add_with_key(&engine, "Saw", "k").unwrap_err();
    assert_eq!(error.code(), ErrorCode::INTERNAL);
    assert!(error.hint().unwrap().contains("did take effect"));
}

#[test]
fn a_required_key_has_to_be_given() {
    let (_home, engine) = shelf();
    let id = add(&engine, "Nail", 5);
    let take = json!({"item_id": id, "count": 2});
    let error = call(&engine, "item_take", take.clone()).unwrap_err();
    assert_eq!(error.code(), ErrorCode::IDEMPOTENCY_KEY_REQUIRED);
    assert_eq!(on_hand(&engine, &id), 5);
    for _ in 0..2 {
        let left = engine.call("item_take", take.clone(), &keyed("t")).unwrap();
        assert_eq!(left["left"], 3);
    }
    assert_eq!(on_hand(&engine, &id), 3);
    let schema = &engine.registry().get("item_take").unwrap().input_schema;
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("idempotency_key"))
    );
}

#[test]
fn a_refused_key_changes_nothing() {
    let (_home, engine) = shelf();
    let id = add(&engine, "Nail", 5);
    for (input, meta) in [
        (
            json!({"item_id": id, "idempotency_key": "k"}),
            CallMeta::default(),
        ),
        (json!({"item_id": id}), keyed("k")),
    ] {
        let error = engine.call("item_lend", input, &meta).unwrap_err();
        assert_eq!(error.code(), ErrorCode::IDEMPOTENCY_KEY_REFUSED);
    }
    assert_eq!(on_hand(&engine, &id), 5);
    let lend = engine.registry().get("item_lend").unwrap();
    assert!(
        lend.input_schema["properties"]
            .get("idempotency_key")
            .is_none()
    );
    assert!(lend.output_schema["properties"].get("replayed").is_none());
    let add = engine.registry().get("item_add").unwrap();
    assert!(
        add.input_schema["properties"]
            .get("idempotency_key")
            .is_some()
    );
    assert!(add.output_schema["properties"].get("replayed").is_some());
    assert_eq!(
        lend.kind,
        OpKind::Write {
            idempotency: Idempotency::Refused
        }
    );
    assert_eq!(
        call(&engine, "item_lend", json!({"item_id": id})).unwrap()["left"],
        4
    );
}

#[test]
fn ids_rise_within_a_transaction() {
    let (_home, engine) = shelf();
    let mut all = HashSet::new();
    for _ in 0..2 {
        let input = IdDrawInput { count: 10_000 };
        let ids = engine
            .run::<IdDraw>(input, &CallMeta::default())
            .unwrap()
            .output
            .ids;
        assert!(ids.is_sorted_by(|a, b| a < b && a.to_string() < b.to_string()));
        all.extend(ids);
    }
    assert_eq!(all.len(), 20_000);
}

/// The macros have to work beside names of the product that hide those of the standard library.
mod with_names_of_its_own {
    pub type Result<T> = std::result::Result<T, String>;

    dodai::ids! {
        /// Identifies a box.
        BoxId = "box_id";
    }
    dodai::text_enum! {
        /// What a box is of.
        Material { Wood = "wood" }
    }

    pub fn read(id: &str, material: &str) -> Result<(BoxId, Material)> {
        let id = id
            .parse()
            .map_err(|error: dodai::Error| error.to_string())?;
        let material = Material::from_name(material).ok_or("unknown")?;
        Ok((id, material))
    }
}

#[test]
fn macros_do_not_depend_on_names_of_the_product() {
    let text = "0193f1c0-0000-7000-8000-000000000001";
    let (id, material) = with_names_of_its_own::read(text, "wood").unwrap();
    assert_eq!(json!([id, material]), json!([text, "wood"]));
}

#[test]
fn the_output_types_of_the_toys_can_be_read_back() {
    for operation in shelf_registry().iter() {
        assert_eq!(operation.unreadable_outputs, [""; 0], "{}", operation.name);
    }
    for operation in diary_registry().iter() {
        assert_eq!(operation.unreadable_outputs, [""; 0], "{}", operation.name);
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct BadItem {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    good: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    bad: Vec<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct BadOutput {
    items: Vec<BadItem>,
}

struct Bad;

impl Op<ShelfEnv> for Bad {
    const NAME: &'static str = "bad_get";
    const DESCRIPTION: &'static str = "";
    const KIND: OpKind = OpKind::Read;
    const PATHS: Paths = Paths::None;
    type Input = IdDrawInput;
    type Output = BadOutput;
    type Prepared = ();

    fn run(_: &Tx<'_, ShelfEnv>, _: &IdDrawInput, (): ()) -> Result<BadOutput> {
        Ok(BadOutput { items: Vec::new() })
    }
}

#[test]
fn a_skipped_field_without_a_default_is_found() {
    let expected = ["/properties/items/items/required: \"bad\""];
    assert_eq!(unreadable::<BadOutput>(), expected);
    assert_eq!(Operation::of::<Bad>().unreadable_outputs, expected);
}

/// An output with an amount that JSON may not have.
#[derive(Serialize, Deserialize, JsonSchema)]
struct Odd {
    amount: f64,
    by_kind: BTreeMap<Option<u32>, u32>,
}

/// What is odd about the output.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OddInput {
    has_bad_key: bool,
}

fn add_odd(tx: &Tx<'_, ShelfEnv>, input: &OddInput) -> Result<Odd> {
    tx.conn()
        .execute("INSERT INTO items VALUES ('odd', 'odd', 'book', 0, '')", [])?;
    let by_kind = input.has_bad_key.then_some((None, 1));
    Ok(Odd {
        amount: f64::NAN,
        by_kind: by_kind.into_iter().collect(),
    })
}

struct OddAdd;

impl Op<ShelfEnv> for OddAdd {
    const NAME: &'static str = "odd_add";
    const DESCRIPTION: &'static str = "";
    const KIND: OpKind = OpKind::Write {
        idempotency: Idempotency::Optional,
    };
    const PATHS: Paths = Paths::None;
    type Input = OddInput;
    type Output = Odd;
    type Prepared = ();

    fn run(tx: &Tx<'_, ShelfEnv>, input: &OddInput, (): ()) -> Result<Odd> {
        add_odd(tx, input)
    }
}

struct OddGet;

impl Op<ShelfEnv> for OddGet {
    const NAME: &'static str = "odd_get";
    const DESCRIPTION: &'static str = "";
    const KIND: OpKind = OpKind::Read;
    const PATHS: Paths = Paths::None;
    type Input = OddInput;
    type Output = Odd;
    type Prepared = ();

    fn run(tx: &Tx<'_, ShelfEnv>, input: &OddInput, (): ()) -> Result<Odd> {
        add_odd(tx, input)
    }
}

#[test]
fn an_output_that_cannot_be_written_or_remembered_changes_nothing() {
    let (_home, engine) = shelf();
    for (has_bad_key, meta) in [
        (true, CallMeta::default()),
        (true, keyed("k")),
        // JSON has no such number, so a retry would find null.
        (false, keyed("k")),
    ] {
        let error = engine
            .run::<OddAdd>(OddInput { has_bad_key }, &meta)
            .map(drop)
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::INTERNAL);
        assert_eq!(item_count(&engine), 0);
    }
}

/// Adds an item and returns what it got one level deeper in an item of a list.
struct DeepAdd;

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Deep {
    extra: Value,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct DeepList {
    items: Vec<Deep>,
}

impl Op<ShelfEnv> for DeepAdd {
    const NAME: &'static str = "deep_add";
    const DESCRIPTION: &'static str = "";
    const KIND: OpKind = OpKind::Write {
        idempotency: Idempotency::Required,
    };
    const PATHS: Paths = Paths::None;
    type Input = Deep;
    type Output = DeepList;
    type Prepared = ();

    fn run(tx: &Tx<'_, ShelfEnv>, input: &Deep, (): ()) -> Result<DeepList> {
        tx.conn().execute(
            "INSERT INTO items VALUES ('deep', 'deep', 'book', 0, '')",
            [],
        )?;
        let extra = input.extra.clone();
        Ok(DeepList {
            items: vec![Deep { extra }],
        })
    }
}

#[test]
fn a_result_too_deep_for_a_retry_changes_nothing() {
    let (_home, engine) = shelf();
    let add = |levels: usize| {
        let extra = (0..levels).fold(json!(1), |inner, _| json!([inner]));
        // The input itself can be read from text.
        let text = json!({"extra": extra}).to_string();
        let input = serde_json::from_str(&text).unwrap();
        engine.run::<DeepAdd>(input, &keyed("k"))
    };
    let error = add(125).map(drop).unwrap_err();
    assert_eq!(error.code(), ErrorCode::INVALID_INPUT, "{error}");
    assert_eq!(error.details()["field"], "input");
    assert!(error.hint().unwrap().contains("stored data"), "{error}");
    assert_eq!(item_count(&engine), 0);
    // The key is free again, and the deepest result that fits can be got twice.
    assert!(!add(124).unwrap().replayed);
    assert!(add(124).unwrap().replayed);
}

#[test]
fn a_read_changes_nothing() {
    let (_home, engine) = shelf();
    let input = OddInput { has_bad_key: false };
    let reply = engine.run::<OddGet>(input, &CallMeta::default()).unwrap();
    assert!(reply.output.amount.is_nan());
    assert_eq!(item_count(&engine), 0);
}

#[test]
fn two_operations_with_one_name_are_found() {
    assert_eq!(repeated_names(shelf_registry()), [""; 0]);
    let twice = vec![
        Operation::of::<ItemAdd>(),
        Operation::of::<Bad>(),
        Operation::of::<ItemAdd>(),
    ];
    assert_eq!(repeated_names(&Registry::new(twice)), ["item_add"]);
}

/// Runs `work` on four handles that start at the same moment.
fn race<T: Send>(home: &TestHome, work: impl Fn(&Engine<ShelfEnv>, usize) -> T + Sync) -> Vec<T> {
    let handles: Vec<_> = (0..4).map(|_| open_shelf(home.home()).unwrap()).collect();
    let barrier = Barrier::new(handles.len());
    thread::scope(|scope| {
        let workers: Vec<_> = handles
            .into_iter()
            .enumerate()
            .map(|(index, engine)| {
                let (barrier, work) = (&barrier, &work);
                scope.spawn(move || {
                    barrier.wait();
                    work(&engine, index)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect()
    })
}

#[test]
fn one_key_from_many_threads_has_one_effect() {
    let (home, engine) = shelf();
    let id = add(&engine, "Nail", 100);
    let take = json!({"item_id": id, "count": 1});
    let mut answers = race(&home, |engine, _| {
        engine.call("item_take", take.clone(), &keyed("k")).unwrap()
    });
    let replayed = answers
        .iter_mut()
        .filter_map(|answer| answer.as_object_mut().unwrap().remove("replayed"))
        .count();
    assert_eq!(replayed, 3);
    assert!(answers.iter().all(|answer| answer["left"] == 99));
    assert_eq!(on_hand(&engine, &id), 99);
}

#[test]
fn one_key_with_different_inputs_from_many_threads_has_one_effect() {
    let (home, engine) = shelf();
    let id = add(&engine, "Nail", 100);
    let answers = race(&home, |engine, index| {
        let take = json!({"item_id": id, "count": index + 1});
        engine.call("item_take", take, &keyed("k"))
    });
    assert_eq!(answers.iter().filter(|answer| answer.is_ok()).count(), 1);
    for error in answers.iter().filter_map(|answer| answer.as_ref().err()) {
        assert_eq!(error.code(), ErrorCode::IDEMPOTENCY_CONFLICT);
    }
    let winner = answers.iter().position(|answer| answer.is_ok()).unwrap();
    assert_eq!(on_hand(&engine, &id), 99 - winner as u64);
}

#[test]
fn many_threads_never_take_more_than_there_is() {
    let (home, engine) = shelf();
    let id = add(&engine, "Nail", 7);
    let answers = race(&home, |engine, index| {
        let take = json!({"item_id": id, "count": 3});
        engine.call("item_take", take, &keyed(&index.to_string()))
    });
    assert_eq!(answers.iter().filter(|answer| answer.is_ok()).count(), 2);
    for error in answers.iter().filter_map(|answer| answer.as_ref().err()) {
        assert_eq!(error.code(), ErrorCode::CONFLICT);
    }
    assert_eq!(on_hand(&engine, &id), 1);
}

#[test]
fn one_call_can_have_another_environment() {
    let home = TestHome::new();
    let diary = open_diary(home.home()).unwrap();
    let other = DiaryEnv {
        signature: "somebody else",
    };
    let input = json!({"text": "dear"});
    let write_in = |env| diary.call_in(env, "note_write", input.clone(), &keyed("k"));
    let first = write_in(&other).unwrap();
    assert_eq!(first["signed"], "somebody else");
    // The environment is no part of the request.
    let again = diary
        .call("note_write", input.clone(), &keyed("k"))
        .unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["note_id"], first["note_id"]);

    let note = || NoteInput {
        text: "again".to_owned(),
    };
    let meta = CallMeta::default();
    let signed = |reply: dodai::Reply<toys::Note>| reply.output.signed;
    let typed = diary.run_in::<NoteWrite>(&other, note(), &meta).unwrap();
    assert_eq!(signed(typed), "somebody else");
    let typed = diary.run::<NoteWrite>(note(), &meta).unwrap();
    assert_eq!(signed(typed), "yours truly");
}

#[test]
fn preparing_a_call_sees_its_environment() {
    let (home, engine) = shelf();
    let other = open_shelf(home.home()).unwrap();
    let input = json!({"name": "Saw"});
    let meta = CallMeta::default();
    let added = engine.call_in(other.env(), "item_add", input, &meta);
    assert_eq!(added.unwrap()["prepared"], 1);
    for (env, times) in [(engine.env(), 0), (other.env(), 1)] {
        assert_eq!((env.prepared.get(), env.runs.get()), (times, times));
    }
}

/// Adds an item and returns its id, in a transaction that the caller ends.
fn insert(scope: &Scope<'_, ShelfEnv>, name: &str) -> ItemId {
    let input = ItemAddInput {
        name: name.to_owned(),
        kind: None,
        count: 1,
        labels: Default::default(),
    };
    ItemAdd::run(scope.tx(), &input, 0).unwrap().item_id
}

#[test]
fn a_transaction_outside_an_operation_is_kept_only_when_committed() {
    let (_home, engine) = shelf();
    let begin = || engine.begin(TransactionBehavior::Immediate, "tester");
    let scope = begin().unwrap();
    insert(&scope, "Saw");
    drop(scope);
    assert_eq!(item_count(&engine), 0);

    let scope = begin().unwrap();
    let id = insert(&scope, "Saw");
    scope.commit().unwrap();
    let item = call(&engine, "item_get", json!({"item_id": id})).unwrap();
    assert_eq!(item["added_by"], "tester");

    let scope = engine.begin(TransactionBehavior::Deferred, "");
    let error = scope.unwrap().tx().conn().execute("BEGIN", []);
    assert!(error.is_err(), "it runs in a transaction");
    for actor in ["a\nb", &"a".repeat(201)] {
        let error = engine.begin(TransactionBehavior::Deferred, actor);
        assert_eq!(error.unwrap_err().details()["field"], "actor");
    }
}

#[test]
fn a_transaction_outside_an_operation_has_one_time_and_rising_ids() {
    let (_home, engine) = shelf();
    let scope = engine.begin(TransactionBehavior::Deferred, "").unwrap();
    let now = scope.tx().now();
    let ids: Vec<ItemId> = (0..500).map(|_| scope.tx().new_id()).collect();
    thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(scope.tx().now(), now);
    assert!(ids.is_sorted());
    assert!(ids.last().unwrap() < &scope.tx().new_id());
}

#[test]
fn each_transaction_starts_its_ids_at_random() {
    let (_home, engine) = shelf();
    // The 12 bits after the version, where the counter of an id starts. Two transactions of one
    // millisecond that start it alike would draw ids in the same order of the same range.
    let starts: HashSet<String> = (0..64)
        .map(|_| {
            let scope = engine.begin(TransactionBehavior::Deferred, "").unwrap();
            let id: ItemId = scope.tx().new_id();
            id.to_string()[15..18].to_owned()
        })
        .collect();
    // 64 draws of 11 random bits have far more than 32 values.
    assert!(starts.len() > 32, "{starts:?}");
}

#[test]
fn an_engine_can_move_to_another_thread() {
    fn is_send<T: Send>() {}
    is_send::<Engine<ShelfEnv>>();
}
