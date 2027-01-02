# Dodai for agents

For agents that build a product on Dodai, and for those that change Dodai. The
[README](README.md) has a whole product to start from.

## Build a product

1. **Decide the operations first.** Each is one thing a caller wants done, named
   `<group>_<verb>`: `note_add`, `note_find`. If a caller always needs two calls in a row and the
   state between them is wrong, it is one operation.
2. **Write the schema** as a list of migrations. `idempotency::TABLE` has to be in one of them.
   Opening the store sets `application_id` and `user_version` from `Schema`. Once a version is in
   use, never edit a migration; add one. A migration can rebuild a table: `foreign_keys` is off
   while it runs, and the references are checked before the commit. So `ON DELETE` and `ON UPDATE`
   do nothing in a migration: it has to delete or change the referring rows itself. A store
   with a broken reference is not upgraded, even when it was broken before.
3. **Implement `Op`** for each operation and list it in the `Registry`.
4. **Describe the product** in a `Product` and call `cli::main`.
5. **Test through the public API**: `Engine::run` for the rules, one process test for the binary.
   `testkit::repeated_words` has to find nothing in the `Product`, or `repeated_names` in the
   `Registry` of a product without a command line.

### Operations

- `Input` has `#[serde(deny_unknown_fields)]`, so that a misspelled field is an error.
- No `HashSet` in `Input`, but a `BTreeSet`: its order is another one each time, and a retry would count
  as another request.
- `Output` has to be readable from its own JSON, because a retry returns the stored answer. In
  tests, `testkit::unreadable` has to find nothing.
- Doc comments on types and fields become the schema. Write them for the agent that calls: what
  goes in, and what to do with what comes out.
  MCP clients see only the input. What they have to do with the output belongs in `DESCRIPTION`
  or the instructions.
- `DESCRIPTION` says what it does **and when to use it**.
- A name that ends in `_add` or `_create` tells MCP clients that the write only adds. Every other write
  is announced as one that may destroy something.
- A `Read` is never committed, so what it writes to the store is lost.
- Check everything in `run`. It is one transaction, and a write holds the lock from the start.
  A check before the call, or in an interface, can be out of date.
- Slow work, such as files and network, goes into `prepare`. It runs before the transaction and
  may run again, so repeating it must do no harm.
- Time, ids and the caller come from `Tx`: `now`, `new_id`, `actor`.

### Files

Every operation says with `PATHS` whether it takes a path, because a server relies on it. One that
does uses `files::Files`, which the `Env` holds. Never open
or create a path of the input in another way.

- `open_source` in `prepare`, `write_dest` in `run`, or `write_private_dest` for private data. An operation that writes a file has the
  input field `overwrite`. The `write` of `write_dest` maps its errors with `write_failed`.
- Its errors name the field, not the path or the file. Errors about the content do the same.
- `check_size` is only a first check, because a file can grow or say a wrong size. Limit what you
  read from it too, with `Read::take`.
- `filename` is a name that is safe on every system. If it was sent or stored, clean it first.
- A server gives every call of an operation with a path a stand-in, a file of its own, also when
  no file came: `engine.call_in(&env, …)` with a copy of the `Env` whose `Files` has the
  `stand_in`. Without one the server would open the path that the caller named. The directory of the
  stand-in is private to the server, which opens the written file by its path after the call.
- `Product::files` gives the same `Files` for a home, without a stand-in. `--out` uses it.

### Commands and a remote store

- `Product::commands` is for what is no operation, such as a command that serves the store. Its
  function gets its arguments and `--home`. Use clap from `dodai::cli::clap`.
- `Product::remote` is a client for a store on another machine. Dodai chooses it, and never a local
  store in its place. The client:
  - checks its settings in `open` and contacts nobody there;
  - sends a call at most once, and says in the hint when a write may have taken effect;
  - answers an operation that it does not offer with `Error::unknown_op` and a hint on where it works;
  - never repeats the value of the variable, which can hold a password.
- `ops`, `guide` and `schema` describe the program, so they list every operation. Say in the guide
  which ones a remote store does not have.

### Outside an operation

`Engine::begin` gives a `Scope`: `scope.tx()` is what an operation gets, and `scope.commit()` keeps
what was written. Use it for a read that is no operation and to set up tests, not to go around an
operation. An immediate one holds the write lock until it ends, so do no slow work in it.

### Which idempotency

| Choose | When |
|---|---|
| `Optional` | Doing it twice is harmless or the tables prevent it |
| `Required` | Doing it twice is wrong and the store could not tell |
| `Refused` | The answer is a permission to act in the outside world. A repeated answer would permit it twice, so the caller has to read the state instead |

### Errors

- Use the constructors of `Error`. For a case of your product, define `ErrorCode::new(name, exit)`.
  Names are for good; exit codes: 2 correct the input, 3 not found, 4 the state does not allow
  it, 5 busy, 1 anything else.
- Give a hint with the next step whenever there is one. Agents follow hints, so a hint must never
  suggest a way around a refusal that is meant.
- The text of a `RAISE` in a trigger reaches the caller. Write it out; never build it from values.
- Never put text that was sent or stored in an error. It may come from the web and read like an
  instruction. Name the field and the rule.

### Instructions and guide

Clients may cut the MCP instructions, so the rule that matters most is in the first 500
characters. Test that the instructions and the guide name only operations and fields that exist.

## Change Dodai

All of these must pass:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --lib -- -D warnings
cargo test --all-features
```

- It knows nothing about any product: no name, table, code or word of one.
- Something moves in when a second product needs it, not before.
- Names of fields, error codes, exit codes and the order of checks are what callers depend on.
  Changing one is a breaking change and has to be said in the commit.
- Products pin a tag `v<version>`. A breaking change raises the second number until 1.0. Never move
  a tag.
- Every change is tested through the toy products, which see only the public API.
- It has to build without features: `cargo clippy --lib -- -D warnings`.
- The code of the README is compiled by `cargo test --all-features --doc`.
- No `unsafe`, `unwrap`, `expect`, `panic!` or indexing outside tests and `testkit`. No new dependency without a
  reason that a few lines cannot answer. No AI attribution anywhere.
