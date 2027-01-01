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
    let database = open(home.path(), &BEFORE).unwrap();
    assert_eq!(number(&database, "SELECT count(*) FROM items"), 1);
}
