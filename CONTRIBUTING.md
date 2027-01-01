# Contributing to Dodai

Thank you for helping. Bug reports and documentation are as welcome as code.

Dodai has only what more than one product needs. Before you work on a feature, open an issue
that names the products that would use it.

## Set up

Install Rust with [rustup](https://rustup.rs); the version is pinned in `rust-toolchain.toml`.
You also need a C compiler, because SQLite is built from source.

```sh
git clone https://github.com/Ki-re/dodai
cd dodai
cargo test --all-features
```

## Send a change

1. Fork the repository and branch from `main`.
2. Make one logical change, with a test that fails without it.
3. Run the checks listed in [AGENTS.md](AGENTS.md#change-dodai). It also has the rules for
   the code, for people and agents.
4. Add a line to [CHANGELOG.md](CHANGELOG.md) under `Unreleased`, and say there if a product
   has to change something.
5. Open a pull request into `main`.

`main` changes only through a pull request whose `ci` check is green. It runs the checks on
Linux and Windows. For a contributor from outside the project it starts after a maintainer
approved the run.

You may use coding agents. You are responsible for what you send: read it, run it, and be
able to explain it in the review.

Report a vulnerability as [SECURITY.md](SECURITY.md) says, never in a public issue.
Contributions are licensed under the [MIT license](LICENSE) of the project.
