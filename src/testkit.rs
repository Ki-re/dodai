//! Support for tests: temporary directories and checks of the operations of a product.

use std::collections::HashSet;
use std::hash::Hash;
use std::path::Path;

use schemars::JsonSchema;
use schemars::generate::Contract;
use serde_json::Value;
use tempfile::TempDir;

use crate::home::{Home, Place};
use crate::op::{Registry, schema_of};

pub mod process;

/// A directory for a store, removed on drop.
#[derive(Debug)]
pub struct TestHome {
    home: Home,
    _dir: TempDir,
}

impl TestHome {
    /// An empty directory.
    #[allow(
        clippy::new_without_default,
        reason = "creating a directory is no default"
    )]
    pub fn new() -> Self {
        let dir = TempDir::new().expect("a temporary directory");
        let unused = Place {
            variable: "DODAI_UNUSED",
            directory: "unused",
        };
        let home = Home::resolve(Some(dir.path().to_owned()), unused).expect("a home");
        Self { home, _dir: dir }
    }

    /// The directory as a home.
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        self.home.root()
    }
}

/// The fields of an output type that may be left out when it is written but not when a remembered
/// response is read back.
pub fn unreadable<T: JsonSchema>() -> Vec<String> {
    let mut problems = Vec::new();
    compare(
        &schema_of::<T>(Contract::Deserialize),
        &schema_of::<T>(Contract::Serialize),
        "",
        &mut problems,
    );
    problems
}

/// The names that more than one operation has. Only the first of them can be called.
pub fn repeated_names<E>(registry: &Registry<E>) -> Vec<&'static str> {
    repeated(registry.iter().map(|operation| operation.name))
}

/// The words of the command line that stand for more than one thing: a built-in command, a command
/// of the product or an operation. Only one of them can be used. Also `--home` or `--actor`, when a
/// command of the product has an argument with that id or flag.
#[cfg(feature = "cli")]
pub fn repeated_words<E>(product: &crate::cli::Product<E>) -> Vec<String> {
    repeated(crate::cli::args::words(product).into_iter())
}

fn repeated<T: Clone + Eq + Hash>(names: impl Iterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    names.filter(|name| !seen.insert(name.clone())).collect()
}

/// Everything `read` requires, `written` must require at the same place.
fn compare(read: &Value, written: &Value, at: &str, problems: &mut Vec<String>) {
    match read {
        Value::Object(fields) => {
            for (name, value) in fields {
                let at = format!("{at}/{name}");
                match value.as_array().filter(|_| name == "required") {
                    Some(required) => {
                        let always = written.get(name).and_then(Value::as_array);
                        for field in required {
                            if !always.is_some_and(|always| always.contains(field)) {
                                problems.push(format!("{at}: {field}"));
                            }
                        }
                    }
                    None => compare(
                        value,
                        written.get(name).unwrap_or(&Value::Null),
                        &at,
                        problems,
                    ),
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let written = written.get(index).unwrap_or(&Value::Null);
                compare(item, written, &format!("{at}/{index}"), problems);
            }
        }
        _ => {}
    }
}
