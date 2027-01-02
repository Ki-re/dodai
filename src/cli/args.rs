//! The flags of the command line. Operations have none of their own: they come from the registry.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use super::{Product, ProductCommand};
use crate::error::{Error, Result};
use crate::op::Operation;

/// Flags accepted before and after the command.
#[derive(Debug, Default, Args)]
pub struct Global {
    /// Directory of the store
    #[arg(long, value_name = "DIR", global = true)]
    pub home: Option<PathBuf>,
    /// Who makes the calls, for the records
    #[arg(long, value_name = "NAME", global = true)]
    actor: Option<String>,
}

impl Global {
    /// These flags, with those of `outer` where one is not given.
    pub fn or(self, outer: Self) -> Self {
        Self {
            home: self.home.or(outer.home),
            actor: self.actor.or(outer.actor),
        }
    }

    /// The flag, else the environment. An empty name counts as not given.
    pub fn actor(&self, variable: &str) -> Option<String> {
        let variable = || Some(std::env::var_os(variable)?.to_string_lossy().into());
        let given = |name: &String| !name.is_empty();
        self.actor
            .clone()
            .filter(given)
            .or_else(variable)
            .filter(given)
    }
}

/// The whole command line. Its name and texts come from the product.
#[derive(Debug, Parser)]
#[command(arg_required_else_help = false)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

/// The built-in commands; any other word is an operation.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// List the operations
    Ops,
    /// Print the input and output JSON Schema of an operation
    Schema {
        /// The operation
        op: String,
        /// Indent the JSON
        #[arg(long)]
        pretty: bool,
    },
    /// Read calls as JSON Lines from stdin and write their results as JSON Lines
    Batch,
    /// Serve the operations as MCP tools on stdin and stdout
    Mcp,
    /// Print how an agent should use this program
    Guide,
    #[command(external_subcommand)]
    Op(Vec<OsString>),
}

/// The flags of one operation call.
#[derive(Debug, Parser)]
#[command(no_binary_name = true)]
pub struct OpArgs {
    #[command(flatten)]
    pub global: Global,
    /// Input fields; each wins over the same field of the JSON input
    #[arg(value_name = "KEY=VALUE")]
    pub fields: Vec<String>,
    /// A text field whose value is the content of this file; repeatable
    #[arg(long, value_name = "KEY=FILE")]
    pub field_file: Vec<String>,
    /// The input as a JSON object; `-` reads it from stdin
    #[arg(long, value_name = "TEXT", conflicts_with = "json_file")]
    pub json: Option<String>,
    /// A file with the input as a JSON object
    #[arg(long, value_name = "FILE")]
    pub json_file: Option<PathBuf>,
    /// Identifies this request, so that a retry with the same key has no second effect
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<String>,
    /// Print this text field of the result instead of JSON
    #[arg(long, value_name = "FIELD")]
    pub raw: Option<String>,
    /// Write the output to this file instead of stdout
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    /// Let --out replace an existing file
    #[arg(long, requires = "out")]
    pub force: bool,
    /// Indent the JSON
    #[arg(long)]
    pub pretty: bool,
}

/// The parser of the whole command line.
pub fn command<E>(product: &Product<E>) -> clap::Command {
    let name = product.name;
    with_defaults(Cli::command(), product)
        .subcommands(product_commands(product).map(|(command, _)| command))
        .name(name)
        .bin_name(name)
        .version(product.version)
        .about(product.about)
        .override_usage(format!(
            "{name} [OPTIONS] <OPERATION> [KEY=VALUE]...\n       {name} [OPTIONS] <COMMAND>"
        ))
        .after_help(format!(
            "`{name} ops` lists the operations, `{name} <operation> --help` shows how to call one."
        ))
}

/// The commands of the product. One with the name of a built-in command is left out, because clap
/// panics on it in a debug build and would otherwise hand it the arguments of the other.
pub fn product_commands<E>(
    product: &Product<E>,
) -> impl Iterator<Item = (clap::Command, &'static ProductCommand)> {
    let built_in = built_in_names();
    let commands = product.commands.iter();
    commands
        .map(|further| ((further.command)(), further))
        .filter(move |(command, _)| !built_in.iter().any(|name| name == command.get_name()))
}

fn built_in_names() -> Vec<String> {
    let built_in = Cli::command();
    let names = built_in.get_subcommands().map(|command| command.get_name());
    // Clap adds `help` itself.
    names.chain(["help"]).map(str::to_owned).collect()
}

/// Every word that stands for a command or an operation, as often as it is given.
#[cfg(feature = "testkit")]
pub(crate) fn words<E>(product: &Product<E>) -> Vec<String> {
    let mut words = built_in_names();
    let root = Cli::command();
    let added: Vec<_> = root
        .get_arguments()
        .map(|arg| arg.get_id().as_str())
        .collect();
    words.extend(added.iter().map(|name| format!("--{name}")));
    for further in product.commands {
        let command = (further.command)();
        words.push(command.get_name().to_owned());
        words.extend(command.get_all_aliases().map(str::to_owned));
        // The flags are added to its own subcommands too.
        let mut rest = vec![&command];
        while let Some(command) = rest.pop() {
            for arg in command.get_arguments() {
                let flags = arg.get_long_and_visible_aliases().unwrap_or_default();
                let is_taken = |name: &&&str| arg.get_id() == **name || flags.contains(*name);
                words.extend(
                    added
                        .iter()
                        .filter(is_taken)
                        .map(|name| format!("--{name}")),
                );
            }
            rest.extend(command.get_subcommands());
        }
    }
    let operations = (product.registry)().iter();
    words.extend(operations.map(|operation| operation.name.to_owned()));
    words
}

/// The parser of a call of `operation`.
pub fn op_command<E>(product: &Product<E>, operation: &Operation<E>) -> clap::Command {
    let (program, name) = (product.name, operation.name);
    with_defaults(OpArgs::command(), product)
        .bin_name(format!("{program} {name}"))
        .about(operation.description)
        .after_help(format!(
            "`{program} schema {name}` prints the input fields."
        ))
}

fn with_defaults<E>(command: clap::Command, product: &Product<E>) -> clap::Command {
    let place = product.place;
    let (what, remote) = match &product.remote {
        Some(remote) => (
            "a local store",
            format!(
                "; without it, operations use the store of {} when that is set",
                remote.variable
            ),
        ),
        None => ("the store", String::new()),
    };
    command
        .mut_arg("home", |home| {
            home.help(format!(
                "Directory of {what} [default: {}, else ~/{}]{remote}",
                place.variable, place.directory
            ))
        })
        .mut_arg("actor", |actor| {
            actor.help(format!(
                "Who makes the calls, for the records [default: {}]",
                product.actor_variable
            ))
        })
}

/// The arguments that the parser of `T` accepted.
pub fn read<T: FromArgMatches>(matches: &ArgMatches) -> Result<T> {
    T::from_arg_matches(matches)
        .map_err(|_| Error::internal("the accepted arguments cannot be read"))
}

/// Parses the arguments. `None` means that help or the version was asked for and printed.
pub fn parse(
    mut command: clap::Command,
    argv: impl IntoIterator<Item = OsString>,
) -> Result<Option<ArgMatches>> {
    let error = match command.try_get_matches_from_mut(argv) {
        Ok(matches) => return Ok(Some(matches)),
        Err(error) => error,
    };
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        return error
            .print()
            .map(|()| None)
            .map_err(|error| Error::io(format!("cannot write to stdout: {error}")));
    }
    // Clap repeats what was typed, which may be text from elsewhere; its kind says enough.
    let message = error
        .kind()
        .as_str()
        .unwrap_or("the arguments are not valid");
    let program = command.get_bin_name().unwrap_or_default();
    let hint = match error.kind() {
        // The operand of `help`, or a word after a command of the product that has subcommands. Any
        // other word is taken for an operation.
        ErrorKind::InvalidSubcommand => format!(
            "Run `{program} <operation> --help` for an operation, `{program} ops` for their names, \
             `{program} <command> --help` for a command."
        ),
        // The whole command line; the parser of an operation has no commands.
        _ if command.has_subcommands() => format!(
            "Run `{program} --help` for the accepted arguments, `{program} <command> --help` for \
             those of a command."
        ),
        _ => format!("Run `{program} --help` for the accepted arguments."),
    };
    Err(Error::invalid_input("arguments", message).with_hint(hint))
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;
    use crate::files::Files;
    use crate::home::Place;
    use crate::op::Registry;

    #[test]
    fn a_built_in_command_wins_over_one_of_the_product() {
        const fn named(command: fn() -> clap::Command) -> ProductCommand {
            ProductCommand {
                command,
                run: |_, _| Err(Error::busy()),
            }
        }
        static EMPTY: LazyLock<Registry<()>> = LazyLock::new(|| Registry::new(Vec::new()));
        static COMMANDS: [ProductCommand; 3] = [
            named(|| clap::Command::new("ops")),
            named(|| clap::Command::new("help")),
            named(|| clap::Command::new("own")),
        ];
        let product = Product {
            name: "toy",
            version: "1",
            about: "",
            place: Place {
                variable: "TOY_HOME",
                directory: ".toy",
            },
            actor_variable: "TOY_ACTOR",
            instructions: "",
            guide: "",
            registry: || &EMPTY,
            open: |_| Err(Error::busy()),
            files: |home| Files {
                home,
                database: "toy.db",
                temporary: ".toy-",
                stand_in: None,
            },
            commands: &COMMANDS,
            remote: None,
        };
        let names: Vec<_> = product_commands(&product)
            .map(|(command, _)| command.get_name().to_owned())
            .collect();
        assert_eq!(names, ["own"]);
        // In a debug build clap panics on a name that is there twice.
        command(&product).build();
    }
}
