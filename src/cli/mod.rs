//! The command line, batch mode and MCP server over the operations of a product.

pub(crate) mod args;
mod batch;
mod input;
mod mcp;
mod output;
mod session;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

pub use clap;
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::files::Files;
use crate::home::{Home, Place};
use crate::op::{CallMeta, Idempotency, KEY_FIELD, OpKind, Operation, Paths, Registry};

use args::{Cli, Command, Global, OpArgs};
use output::{ascii_json, write_error, write_line};
use session::Session;

/// What the interfaces need to know about a product.
#[derive(Debug)]
pub struct Product<E: 'static> {
    /// The name of the command and of the MCP server.
    pub name: &'static str,
    /// Its version.
    pub version: &'static str,
    /// One sentence for `--help`.
    pub about: &'static str,
    /// Where the store is unless told otherwise.
    pub place: Place,
    /// The environment variable that says who makes the calls.
    pub actor_variable: &'static str,
    /// The MCP instructions. Clients may cut them, so the first paragraph says what matters most.
    pub instructions: &'static str,
    /// How an agent should use the product; the list of operations is added.
    pub guide: &'static str,
    /// Every operation. Opens nothing.
    pub registry: fn() -> &'static Registry<E>,
    /// Opens the store in a directory and creates it when there is none.
    pub open: fn(&Home) -> Result<Engine<E>>,
    /// The rules for the file of `--out` beside the store in a directory. Opens nothing.
    pub files: fn(Home) -> Files,
    /// Commands that are no operations, such as one that serves the store.
    pub commands: &'static [ProductCommand],
    /// A store that is not on this machine, when the product has a client for one.
    pub remote: Option<RemoteStore<E>>,
}

/// How a product reaches a store that is not on this machine.
///
/// Operations, batch mode and MCP use it when `--home` is not given and the variable is not empty.
/// They then neither open nor create a local store, also when the remote one fails.
#[derive(Debug)]
pub struct RemoteStore<E: 'static> {
    /// The environment variable that names the store, such as `EXAMPLE_URL`.
    pub variable: &'static str,
    /// Whether the remote store has this operation. MCP lists no other.
    pub offers: fn(&Operation<E>) -> bool,
    /// Makes the client from the value of the variable. It checks the settings and contacts nobody
    /// yet, because a call can still be refused on this machine. The value can hold a password, so
    /// no error repeats it or a part of it.
    pub open: fn(&str) -> Result<Box<dyn Calls<E>>>,
}

/// The client of a remote store.
pub trait Calls<E> {
    /// Calls an operation there, at most once, with the output and the errors of a local call.
    ///
    /// It also gets operations that `offers` refuses. It answers these with `Error::unknown_op` and
    /// a hint that says where they work, and sends nothing. When an answer to a write is lost, the
    /// hint says that it may have taken effect.
    fn call(&self, operation: &Operation<E>, input: &Value, meta: &CallMeta) -> Result<Value>;
}

/// A command that a product adds to the built-in ones.
///
/// Its name has to be a new word: a built-in command of the same name wins, and the command wins
/// over an operation. `testkit::repeated_words` finds such a name, and an argument of its own that
/// takes the place of `--home` or `--actor`.
#[derive(Debug)]
pub struct ProductCommand {
    /// Its name, help and arguments. `--home` and `--actor` are added, so none of its
    /// own arguments has `home` or `actor` as its id or flag.
    pub command: fn() -> clap::Command,
    /// Runs it with its arguments and the value of `--home`, which is for `Home::resolve`. An error
    /// is printed like that of an operation.
    pub run: fn(&clap::ArgMatches, Option<PathBuf>) -> Result<()>,
}

/// Runs the command line of the product with the arguments of this process.
pub fn main<E>(product: &'static Product<E>) -> ExitCode {
    match run(product) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // There is nowhere left to report a stderr that cannot be written.
            let _ = write_line(&mut io::stderr().lock(), &error);
            ExitCode::from(error.code().exit_code())
        }
    }
}

fn run<E>(product: &'static Product<E>) -> Result<()> {
    let Some(matches) = args::parse(args::command(product), std::env::args_os())? else {
        return Ok(());
    };
    // Before `Cli` reads them, which takes every word it does not know for an operation.
    if let Some((name, arguments)) = matches.subcommand()
        && let Some((_, further)) =
            args::product_commands(product).find(|(command, _)| command.get_name() == name)
    {
        return (further.run)(arguments, args::read::<Global>(&matches)?.home);
    }
    let Cli { global, command } = args::read(&matches)?;
    let done = match command {
        Command::Op(argv) => return call(product, global, argv),
        Command::Ops => print(&operation_list((product.registry)())),
        Command::Guide => print(&format!(
            "{}\n{}",
            product.guide,
            operation_list((product.registry)())
        )),
        Command::Schema { op, pretty } => {
            let operation = session::operation(product, &op)?;
            let schemas = json!({
                "input": operation.input_schema,
                "output": operation.output_schema,
            });
            print(&(ascii_json(&schemas, pretty)? + "\n"))
        }
        Command::Batch => {
            let actor = global.actor(product.actor_variable).unwrap_or_default();
            let session = Session::new(product, global.home);
            batch::run(io::stdin().lock(), io::stdout().lock(), session, &actor)
        }
        Command::Mcp => {
            let actor = global.actor(product.actor_variable);
            let session = Session::new(product, global.home);
            mcp::serve(io::stdin().lock(), io::stdout().lock(), session, actor)
        }
    };
    done.map_err(|error| Error::io(format!("cannot use stdin or stdout: {error}")))
}

/// Calls one operation. The input, `--raw` and the place of `--out` are checked before the
/// operation runs, so that a write does not commit with nowhere to put its result.
fn call<E>(product: &'static Product<E>, outer: Global, argv: Vec<OsString>) -> Result<()> {
    let mut argv = argv.into_iter();
    let name = argv.next().unwrap_or_default();
    let operation = session::operation(product, &name.to_string_lossy())?;
    let command = args::op_command(product, operation);
    let Some(matches) = args::parse(command, argv)? else {
        return Ok(());
    };
    let args: OpArgs = args::read(&matches)?;
    if let Some(field) = &args.raw {
        output::check_raw(&operation.output_schema, field)?;
    }
    let input = input::read(&args, product.name, operation)?;
    // A relative path belongs to the working directory.
    let out = args.out.as_ref().map(std::path::absolute).transpose();
    let out = out.map_err(|error| {
        Error::io(format!(
            "cannot find the working directory for --out: {error}"
        ))
    })?;

    let global = args.global.or(outer);
    let meta = CallMeta {
        actor: global.actor(product.actor_variable).unwrap_or_default(),
        idempotency_key: args.idempotency_key,
    };
    let has_key = meta.idempotency_key.is_some() || input.get(KEY_FIELD).is_some();
    let mut session = Session::new(product, global.home);
    session.open()?;
    let files = match &out {
        Some(_) => Some((product.files)(session.home()?)),
        None => None,
    };

    let mut is_done = false;
    let produce = || {
        let result = session.call(operation.name, input, &meta)?;
        is_done = true;
        match &args.raw {
            Some(field) => output::raw(&result, field),
            None => Ok(ascii_json(&result, args.pretty)? + "\n"),
        }
    };
    let delivered = match files.as_ref().zip(out.as_deref()) {
        Some((files, path)) => files.write_out(path, args.force, |file| {
            file.write_all(produce()?.as_bytes())
                .map_err(|error| files.write_failed("--out", &error))
        }),
        None => produce().and_then(|text| print(&text).map_err(|error| write_error(&error))),
    };
    delivered.map_err(|error| {
        if !is_done || operation.kind == OpKind::Read {
            return error;
        }
        error.with_hint(if has_key {
            "The operation did take effect. Send the same call with the same idempotency_key again \
             to get its result."
        } else {
            "The operation did take effect. Read the current state; do not repeat it."
        })
    })
}

fn print(text: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(text.as_bytes())?;
    stdout.flush()
}

/// One line per operation: name, kind, whether it takes a path, and the first sentence of its
/// description.
fn operation_list<E>(registry: &Registry<E>) -> String {
    let mut text = String::from(
        "Operations\n\n\
         R reads, W writes, W! requires an idempotency key, W- takes none; paths: it reads or \
         writes a file at a path of its input.\n\n",
    );
    let width = registry.iter().map(|op| op.name.len()).max().unwrap_or(0);
    for operation in registry.iter() {
        let kind = match operation.kind {
            OpKind::Read => "R",
            OpKind::Write { idempotency } => match idempotency {
                Idempotency::Optional => "W",
                Idempotency::Required => "W!",
                Idempotency::Refused => "W-",
            },
        };
        let paths = match operation.paths {
            Paths::None => "",
            Paths::Reads | Paths::Writes => "paths",
        };
        let (summary, _) = operation
            .description
            .split_once(". ")
            .unwrap_or((operation.description.trim_end_matches('.'), ""));
        text += &format!(
            "{:width$}  {kind:2}  {paths:5}  {summary}.\n",
            operation.name
        );
    }
    text
}
