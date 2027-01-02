# Changelog

Products pin a tag. Until 1.0 a breaking change raises the second number; what a product has
to change is marked **Breaking**.

## Unreleased

- `main` changes through pull requests with a green check, and release tags do not move.
- **Breaking**: `Product` has three more fields: `files`, the rules for files beside the store;
  `commands`, `&[]` without any; `remote`, `None` without one.
- **Breaking**: `Op::PATHS` has no default. An operation without a path says `Paths::None`.
- `--out <FILE>` writes the output of an operation to a file, and `--force` lets it replace one.
- A product can add commands of its own, with the clap that `dodai::cli::clap` exports.
  `testkit::repeated_words` finds a name that is used twice.
- A product can bring a client for a store on another machine. The command line, batch mode and MCP
  use it while its environment variable is set and `--home` is not given.
- `ops` and `guide` mark the operations that read or write a file with `paths`, after the kind.

## 0.1.0

The first version in a repository of its own.
