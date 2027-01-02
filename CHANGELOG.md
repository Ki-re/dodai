# Changelog

Products pin a tag. Until 1.0 a breaking change raises the second number; what a product has
to change is marked **Breaking**.

## 0.2.2

Added:

- `--field-file key=file` gives a text field the exact content of a file.

Fixed:

- The error for a field of an input without fields says "the input takes no fields", not
  "`*` takes no fields". `details.field` is still `*`.
- On Windows the store's database is recognised through a hard link, and when the home has a share
  name and the path a drive letter: `open_source` refuses it, and so does a write over such a hard
  link. This adds the dependency `same-file`, on Windows only.

## 0.2.1

Added:

- `Files::write_private_dest` writes a file that on Unix only the user can read from the moment it is
  created, such as a copy of the store.

## 0.2.0

A store written with 0.1.0 opens unchanged, and the calls with a key that it remembers are
still answered from it.

What a product has to change:

- **Breaking**: `Op::PATHS` has no default. An operation without a path says `Paths::None`.
- **Breaking**: `Product` has three more fields: `files`, the rules for files beside the store;
  `commands`, `&[]` without any; `remote`, `None` without one.
- **Breaking**: `Schema.application_id` is an `i32`, and opening a store sets it. Migrations need
  no `PRAGMA application_id`.
- **Breaking**: the transaction of a `Read` operation is rolled back. An operation that writes has
  to be a `Write`.
- **Breaking**: migrations run with `foreign_keys` off, so `ON DELETE` and `ON UPDATE` do nothing
  in them. A migration deletes or changes the referring rows itself, or it is refused with
  `broken_references`.
- **Breaking**: a store with a broken reference is not upgraded, even when it was broken before.
  The error names the tables, and the version that wrote the store still opens it.

Added:

- `--out <FILE>` writes the output of an operation to a file, and `--force` lets it replace one.
- `dodai::files`: a reader and an atomic writer for files at the paths of callers. They protect the
  home and the database, also behind links. For a server, a stand-in takes the place of the path.
- A product can add commands of its own, with the clap that `dodai::cli::clap` exports.
- A product can bring a client for a store on another machine. The command line, batch mode and MCP
  use it while its environment variable is set and `--home` is not given.
- `Engine::begin` and `Scope`, a transaction outside an operation; `Engine::call_in` and `run_in`,
  one call with another environment; `Timestamp::UNIX_EPOCH`.
- `testkit::repeated_names` and `testkit::repeated_words` find names that are used twice.
- `ops` and `guide` mark the operations that read or write a file with `paths`, after the kind.
- Hints for `help <operation>` and for an empty name.

Fixed:

- A migration can rebuild a table that others refer to. Before, the rows of `ON DELETE CASCADE`
  children were deleted, or the store did not open.
- A store whose migrations set no application id, or another one, could not be opened again.
- An empty file with a `user_version` other than 0 is no longer taken for a new store.
- The hint of a key conflict no longer leads to a second effect after an upgrade.
- A write whose output cannot be written, or with a key cannot be read back by a retry, fails
  before the commit.
- The hint for a lost result of a write with a key says how to get it again.
- The request hash no longer depends on the feature `preserve_order` of `serde_json`.
- MCP: `idempotentHint` is true only for reads and for writes that require a key.
- Errors of the database and of a replay no longer repeat stored or sent text.
- `batch` and `mcp` accept a byte order mark.
- `ids!` and `string_serde!` work beside a `Result` alias of the product.
- On Unix, an empty database file that is already there is closed to other users where possible.

The repository: `main` changes through pull requests with a green check, and release tags do not
move.

## 0.1.0

The first version in a repository of its own.
