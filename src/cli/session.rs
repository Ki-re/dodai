//! Looking up operations, and the store of the process, which opens on the first call.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::Value;

use super::{Calls, Product, RemoteStore};
use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::home::Home;
use crate::op::{CallMeta, Operation};

/// How many operations a hint names.
const MAX_SUGGESTIONS: usize = 3;
/// The share of letter pairs two names have in common before one is suggested for the other.
const MIN_SIMILARITY: f64 = 0.5;

/// The operation with this name; the error names the closest ones.
pub fn operation<E>(product: &Product<E>, name: &str) -> Result<&'static Operation<E>> {
    let registry = (product.registry)();
    let program = product.name;
    registry.get(name).ok_or_else(|| {
        let closest = closest(name, registry.iter().map(|operation| operation.name));
        let hint = if closest.is_empty() {
            format!("Run `{program} ops` to list the operations.")
        } else {
            format!(
                "Did you mean `{}`? Run `{program} ops` to list the operations.",
                closest.join("` or `")
            )
        };
        Error::unknown_op().with_hint(hint)
    })
}

/// The most similar names, best first. Comparing letter pairs also finds a name whose words were swapped.
fn closest<'a>(name: &str, known: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let pairs =
        |text: &str| -> BTreeSet<(char, char)> { text.chars().zip(text.chars().skip(1)).collect() };
    let wanted = pairs(name);
    let mut scored: Vec<(f64, &str)> = known
        .map(|known| {
            let pairs = pairs(known);
            let shared = pairs.intersection(&wanted).count();
            let similarity = 2.0 * shared as f64 / (pairs.len() + wanted.len()).max(1) as f64;
            (similarity, known)
        })
        .filter(|(similarity, _)| *similarity >= MIN_SIMILARITY)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(MAX_SUGGESTIONS);
    scored.into_iter().map(|(_, name)| name).collect()
}

enum Store<E: 'static> {
    Local(Engine<E>),
    Remote(Box<dyn Calls<E>>),
}

/// The store of the process. It is opened, and a local one created, by the first call of a known
/// operation. While a remote one is chosen, no local one is opened.
// Without `Debug`, because the value of the variable can hold a password.
pub struct Session<E: 'static> {
    pub product: &'static Product<E>,
    /// The value of `--home`.
    home: Option<PathBuf>,
    /// The remote store, when it is chosen, and the value of its variable.
    remote: Option<(&'static RemoteStore<E>, String)>,
    open: Option<Store<E>>,
}

impl<E> Session<E> {
    /// A session on this directory, else on the store that the environment names.
    pub fn new(product: &'static Product<E>, home: Option<PathBuf>) -> Self {
        let remote = product.remote.as_ref().filter(|_| home.is_none());
        let remote = remote.and_then(|remote| {
            let value = std::env::var_os(remote.variable)?;
            (!value.is_empty()).then(|| (remote, value.to_string_lossy().into_owned()))
        });
        Self {
            product,
            home,
            remote,
            open: None,
        }
    }

    /// Whether the store is on another machine.
    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// Whether the store has this operation.
    pub fn offers(&self, operation: &Operation<E>) -> bool {
        let remote = self.remote.as_ref();
        remote.is_none_or(|(remote, _)| (remote.offers)(operation))
    }

    /// The directory of the local store, in use or not, which `--out` must not write into.
    pub fn home(&self) -> Result<Home> {
        Home::resolve(self.home.clone(), self.product.place)
    }

    /// Opens the store, unless it is open. For a remote one this only checks the settings.
    pub fn open(&mut self) -> Result<()> {
        self.store().map(drop)
    }

    /// Calls an operation. A store that failed to open is tried again by the next call.
    pub fn call(&mut self, name: &str, input: Value, meta: &CallMeta) -> Result<Value> {
        let operation = operation(self.product, name)?;
        match self.store()? {
            Store::Local(engine) => engine.call(operation.name, input, meta),
            Store::Remote(remote) => remote.call(operation, &input, meta),
        }
    }

    fn store(&mut self) -> Result<&Store<E>> {
        let store = match self.open.take() {
            Some(store) => store,
            None => match &self.remote {
                Some((remote, value)) => Store::Remote((remote.open)(value)?),
                None => Store::Local((self.product.open)(&self.home()?)?),
            },
        };
        Ok(self.open.insert(store))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 5] = [
        "part_get",
        "part_create",
        "stock_add",
        "stock_remove",
        "project_create",
    ];

    #[test]
    fn suggests_the_closest_names_first() {
        for (typed, best) in [
            ("part_craete", "part_create"),
            ("create_part", "part_create"),
            ("stock-add", "stock_add"),
            ("partget", "part_get"),
        ] {
            assert_eq!(
                closest(typed, NAMES.into_iter()).first(),
                Some(&best),
                "{typed}"
            );
        }
    }

    #[test]
    fn suggests_nothing_for_an_unrelated_name() {
        for typed in ["", "x", "bom", "zzzzzz"] {
            assert!(closest(typed, NAMES.into_iter()).is_empty(), "{typed}");
        }
    }
}
