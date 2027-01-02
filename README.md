<p align="center">
  <img src="assets/logo.svg" width="112" alt="Dodai logo">
</p>

<h1 align="center">Dodai</h1>

<p align="center">
  <b>土台</b> (<i>dodai</i>, "foundation") — the engine for small local tools that AI agents share.
</p>

---

## Why

A tool that several agents use at once has the same hard parts every time: two
writers at the same moment, a call repeated after a lost answer, an error that the
agent can act on, and the same behaviour on the command line and over MCP.

Dodai has those parts. You write the tables and the operations; the command line,
the batch mode, the MCP server and the schemas follow from them.
[Rireki](https://github.com/Ki-re/rireki), a job application tracker, is built on it.

## What it does

- **One definition, every interface.** An operation is a Rust type with an input and
  an output. It is a command, a batch line and an MCP tool with the same name, input
  and errors. `schema` prints both JSON Schemas; MCP lists only that of the input.
- **One transaction for each call.** A write holds the lock from its first read, so
  what it checked still holds when it writes. Nothing stays behind when it fails.
- **Safe retries.** A repeated call with the same idempotency key gets the first
  answer and changes nothing. An operation can take a key, require one or refuse one.
- **Errors to act on.** A stable code, a message, a hint with the next step, whether to
  retry, and an exit code. Input errors name the field and never repeat what was sent.
- **Files at the caller's paths.** `dodai::files` reads and writes them: absolute paths on a
  local disk only, never into the store, complete or not at all, and nothing replaced unasked.
  `--out` puts the result of any call in a file by the same rules.
- **Room for the product.** It can add commands of its own, and a client for a store on another
  machine that every interface then uses.
- **A store that looks after itself.** SQLite in WAL mode, migrations on opening, and
  a clear refusal of a file that belongs to another product or a newer version.

## A whole product

It keeps notes. This is everything in `src/main.rs`:

```rust,no_run
use std::{process::ExitCode, sync::LazyLock};

use dodai::cli::{self, Product};
use dodai::database::{Database, Schema};
use dodai::files::Files;
use dodai::home::{Home, Place};
use dodai::op::{Idempotency, Op, OpKind, Operation, Paths, Registry};
use dodai::{Engine, Result, Tx, idempotency, ids, validate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

ids! {
    /// Identifies a note.
    NoteId = "note_id";
}

const PLACE: Place = Place { variable: "JOT_HOME", directory: ".jot" };
const SCHEMA: Schema = Schema {
    product: "Jot",
    foreign_reason: "not_a_jot_store",
    application_id: 0x4a4f_5421,
    migrations: &[
        "CREATE TABLE notes (id TEXT PRIMARY KEY, text TEXT NOT NULL, actor TEXT NOT NULL) STRICT;",
        idempotency::TABLE,
    ],
};

/// What operations need besides the database: here nothing.
struct Env;

/// What to keep.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoteAddInput {
    /// One line of text.
    text: String,
}

/// The note.
#[derive(Serialize, Deserialize, JsonSchema)]
struct NoteAddOutput {
    /// The new note.
    note_id: NoteId,
}

struct NoteAdd;

impl Op<Env> for NoteAdd {
    const NAME: &'static str = "note_add";
    const DESCRIPTION: &'static str = "Keep a note for later sessions.";
    const KIND: OpKind = OpKind::Write { idempotency: Idempotency::Optional };
    const PATHS: Paths = Paths::None;
    type Input = NoteAddInput;
    type Output = NoteAddOutput;
    type Prepared = ();

    fn run(tx: &Tx<'_, Env>, input: &NoteAddInput, (): ()) -> Result<NoteAddOutput> {
        validate::line("text", &input.text)?;
        let note_id: NoteId = tx.new_id();
        tx.conn().execute(
            "INSERT INTO notes (id, text, actor) VALUES (?1, ?2, ?3)",
            (note_id, &input.text, tx.actor()),
        )?;
        Ok(NoteAddOutput { note_id })
    }
}

fn registry() -> &'static Registry<Env> {
    static REGISTRY: LazyLock<Registry<Env>> =
        LazyLock::new(|| Registry::new(vec![Operation::of::<NoteAdd>()]));
    &REGISTRY
}

fn open(home: &Home) -> Result<Engine<Env>> {
    home.create()?;
    let database = Database::open(&home.root().join("jot.db"), &SCHEMA)?;
    Ok(Engine::new(database, Env, registry()))
}

/// The rules for a file of `--out`: not in the store, and how an unfinished one is named.
fn files(home: Home) -> Files {
    Files { home, database: "jot.db", temporary: ".jot-", stand_in: None }
}

static PRODUCT: Product<Env> = Product {
    name: "jot",
    version: "0.1.0",
    about: "Notes that agents share.",
    place: PLACE,
    actor_variable: "JOT_ACTOR",
    instructions: "Keep what the next session has to know with `note_add`.",
    guide: "Keep what the next session has to know with note_add.\n",
    registry,
    open,
    files,
    commands: &[],
    remote: None,
};

fn main() -> ExitCode {
    cli::main(&PRODUCT)
}
```

The program then has all of this:

```sh
jot ops                                        # the operations
jot schema note_add                            # input and output of one
jot note_add text="Ask about the lamp"         # one call, JSON on stdout
jot note_add --json -                          # the input object from stdin
jot note_add --field-file text=note.txt        # a field from a file, byte for byte
jot note_add text="Dust it" --out note.json    # the result to a file
jot batch                                      # one call per line of stdin
jot mcp                                        # an MCP server on stdin and stdout
jot guide                                      # how agents should use it
```

## Use it

Dodai is not on crates.io, and its API may still change, so name a version by its tag:

```toml
[dependencies]
dodai = { git = "https://github.com/Ki-re/dodai", tag = "v0.2.2", features = ["cli"] }
rusqlite = { version = "0.44", features = ["bundled"] }
schemars = "1.2"
serde = { version = "1", features = ["derive"] }
uuid = { version = "1.30", features = ["v7"] }   # for `ids!`
```

It needs the Rust version in `Cargo.toml` or later, and a C compiler for SQLite. `rusqlite`
has to be the version that Dodai uses, because its types are part of the API.

| Feature | Adds |
|---|---|
| none | The store, the operations and `Engine::call`, for a server or a library |
| `cli` | The command line, batch mode and MCP server |
| `testkit` | Temporary stores and running processes, for your tests |

If an agent writes the product, give it [`AGENTS.md`](AGENTS.md): the rules for operations,
errors, keys and tests. The two toy products in [`tests/common/toys.rs`](tests/common/toys.rs)
show the rest of the API.

## What it does not do

- No network, no accounts and no encryption. The store is a file of its user. A client for a store
  on another machine comes from the product (`Product::remote`).
- No HTTP interface. `Operation::paths` and `Operation::network` tell a server which operations
  it must not offer, or only with a stand-in for the file (`Files::stand_in`).
- One machine. SQLite in WAL mode does not work on a network drive.

## Origin and license

It started as a copy of the engine in [Buhin](https://github.com/Ki-re/buhin) at `7d710e3` and grew
up in the repository of [Rireki](https://github.com/Ki-re/rireki).
[MIT](LICENSE).
