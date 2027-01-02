//! Opening and upgrading a store through the public API, with the schema of Shelf.
#![cfg(test)]
#![cfg(feature = "testkit")]

#[path = "common/toys.rs"]
mod toys;

use std::path::Path;

use dodai::ErrorCode;
use dodai::database::{Database, Schema};
use dodai::testkit::TestHome;

use toys::{SHELF_SCHEMA, add_with_key, open_shelf};

const CASCADE: &str = "\
CREATE TABLE marks (item_id TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE) STRICT;
INSERT INTO marks SELECT id FROM items;
";
const PLAIN: &str = "\
CREATE TABLE marks (item_id TEXT NOT NULL REFERENCES items (id)) STRICT;
INSERT INTO marks SELECT id FROM items;
";
/// The way to change a table that `ALTER TABLE` cannot change.
const REBUILD: &str = "\
CREATE TABLE new_items (id TEXT PRIMARY KEY, name TEXT NOT NULL) STRICT;
INSERT INTO new_items SELECT id, name FROM items;
DROP TABLE items;
ALTER TABLE new_items RENAME TO items;
";

const fn shelf_with(migrations: &'static [&'static str]) -> Schema {
    Schema {
        migrations,
        ..SHELF_SCHEMA
    }
}

const fn of_shelf(index: usize) -> &'static str {
    SHELF_SCHEMA.migrations[index]
}

fn number(database: &Database, query: &str) -> i64 {
    let connection = database.connection();
    connection.query_row(query, [], |row| row.get(0)).unwrap()
}

/// A store of Shelf with one item.
fn store() -> TestHome {
    let home = TestHome::new();
    add_with_key(&open_shelf(home.home()).unwrap(), "Saw", "k").unwrap();
    home
}

fn open(home: &Path, schema: &Schema) -> dodai::Result<Database> {
    Database::open(&home.join("shelf.db"), schema)
}

#[test]
fn a_migration_can_rebuild_a_table_that_others_refer_to() {
    const SCHEMAS: [[Schema; 2]; 2] = [
        [
            shelf_with(&[of_shelf(0), of_shelf(1), CASCADE]),
            shelf_with(&[of_shelf(0), of_shelf(1), CASCADE, REBUILD]),
        ],
        [
            shelf_with(&[of_shelf(0), of_shelf(1), PLAIN]),
            shelf_with(&[of_shelf(0), of_shelf(1), PLAIN, REBUILD]),
        ],
    ];
    for [before, after] in &SCHEMAS {
        let home = store();
        drop(open(home.path(), before).unwrap());
        let database = open(home.path(), after).unwrap();
        assert_eq!(number(&database, "SELECT count(*) FROM marks"), 1);
        assert_eq!(number(&database, "SELECT count(*) FROM items"), 1);
        assert_eq!(number(&database, "PRAGMA foreign_keys"), 1);
        database
            .connection()
            .execute("INSERT INTO marks VALUES ('nothing')", [])
            .unwrap_err();
    }
}

#[test]
fn a_migration_that_breaks_a_reference_changes_nothing() {
    const BEFORE: Schema = shelf_with(&[of_shelf(0), of_shelf(1), PLAIN]);
    const BROKEN: Schema = shelf_with(&[of_shelf(0), of_shelf(1), PLAIN, "DELETE FROM items"]);
    let home = store();
    drop(open(home.path(), &BEFORE).unwrap());
    let error = open(home.path(), &BROKEN).unwrap_err();
    assert_eq!(error.code(), ErrorCode::STORE);
    assert_eq!(error.details()["reason"], "broken_references");
    assert_eq!(error.details()["tables"], serde_json::json!(["marks"]));
    let database = open(home.path(), &BEFORE).unwrap();
    assert_eq!(number(&database, "SELECT count(*) FROM items"), 1);
}

#[test]
fn a_reference_that_was_broken_before_stops_an_upgrade_but_not_the_old_version() {
    const BEFORE: Schema = shelf_with(&[of_shelf(0), of_shelf(1), PLAIN]);
    const AFTER: Schema = shelf_with(&[
        of_shelf(0),
        of_shelf(1),
        PLAIN,
        "CREATE TABLE other (id TEXT) STRICT",
    ]);
    let home = store();
    let database = open(home.path(), &BEFORE).unwrap();
    database
        .connection()
        .execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO marks VALUES ('nothing')")
        .unwrap();
    drop(database);
    let error = open(home.path(), &AFTER).unwrap_err();
    assert_eq!(error.details()["reason"], "broken_references");
    assert!(error.message().contains("before the upgrade"), "{error}");
    let database = open(home.path(), &BEFORE).unwrap();
    assert_eq!(number(&database, "SELECT count(*) FROM marks"), 2);
}

#[test]
fn the_schema_alone_marks_the_file_as_one_of_the_product() {
    // The highest bit is part of the number, and a migration that sets another one does not count.
    const MARKED: Schema = Schema {
        application_id: i32::MIN,
        migrations: &["CREATE TABLE a (b TEXT) STRICT; PRAGMA application_id = 5;"],
        ..SHELF_SCHEMA
    };
    let home = TestHome::new();
    for _ in 0..2 {
        let database = open(home.path(), &MARKED).unwrap();
        assert_eq!(
            number(&database, "PRAGMA application_id"),
            i64::from(i32::MIN)
        );
    }
}

#[test]
fn an_empty_file_with_a_version_is_not_a_new_store() {
    for version in [1, -1, i32::MIN] {
        let home = TestHome::new();
        let path = home.path().join("shelf.db");
        let other = rusqlite::Connection::open(&path).unwrap();
        other.pragma_update(None, "user_version", version).unwrap();
        drop(other);
        let error = open(home.path(), &SHELF_SCHEMA).unwrap_err();
        assert_eq!(error.details()["reason"], "not_a_shelf_store", "{version}");
        let other = rusqlite::Connection::open(&path).unwrap();
        let tables: i64 = other
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(tables, 0);
    }
}

#[cfg(unix)]
#[test]
fn a_new_store_is_closed_to_other_users() {
    use std::os::unix::fs::PermissionsExt as _;

    for is_there in [false, true] {
        let home = TestHome::new();
        let path = home.path().join("shelf.db");
        if is_there {
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let _database = open(home.path(), &SHELF_SCHEMA).unwrap();
        for name in ["shelf.db", "shelf.db-wal", "shelf.db-shm"] {
            let file = std::fs::metadata(home.path().join(name)).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600, "{name}");
        }
    }
}
