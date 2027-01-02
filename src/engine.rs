//! An open store with the operations of one product.

use rusqlite::{Transaction, TransactionBehavior};
use serde_json::Value;

use crate::database::Database;
use crate::error::{Error, Result};
use crate::op::{CallMeta, Op, Registry, Reply, Tx, invoke, to_json};
use crate::validate;

/// An open store. Open one per thread.
#[derive(Debug)]
pub struct Engine<E: 'static> {
    database: Database,
    env: E,
    registry: &'static Registry<E>,
}

impl<E> Engine<E> {
    /// Joins an open database, what the operations need besides it, and the operations.
    pub fn new(database: Database, env: E, registry: &'static Registry<E>) -> Self {
        Self {
            database,
            env,
            registry,
        }
    }

    /// Every operation, with its schemas.
    pub fn registry(&self) -> &'static Registry<E> {
        self.registry
    }

    /// Calls the operation named `op` with a JSON input.
    pub fn call(&self, op: &str, input: Value, meta: &CallMeta) -> Result<Value> {
        self.call_in(&self.env, op, input, meta)
    }

    /// Like `call`, with `env` in place of that of the engine for this one call. A repeated call
    /// with the same key is the same request in any environment.
    pub fn call_in(&self, env: &E, op: &str, input: Value, meta: &CallMeta) -> Result<Value> {
        self.registry
            .get(op)
            .ok_or_else(Error::unknown_op)?
            .call(self, env, input, meta)
    }

    /// Calls the operation `O` with a typed input. The same rules apply as in `call`.
    pub fn run<O: Op<E>>(&self, input: O::Input, meta: &CallMeta) -> Result<Reply<O::Output>> {
        self.run_in::<O>(&self.env, input, meta)
    }

    /// Like `run`, with `env` in place of that of the engine for this one call.
    pub fn run_in<O: Op<E>>(
        &self,
        env: &E,
        input: O::Input,
        meta: &CallMeta,
    ) -> Result<Reply<O::Output>> {
        invoke::<E, O>(self, env, to_json(&input)?, meta)
    }

    /// Begins a transaction outside an operation: deferred for a read, immediate for a write. An
    /// operation has one already, so this is for other code, such as a `prepare` that reads
    /// through an engine of its own, and for tests.
    ///
    /// An immediate one holds the write lock of the store until it ends. Do no slow work in it and
    /// write through no other engine of the same store, which would wait and then be `busy`.
    pub fn begin<'a>(
        &'a self,
        behavior: TransactionBehavior,
        actor: &'a str,
    ) -> Result<Scope<'a, E>> {
        validate::line("actor", actor)?;
        let transaction = self.database.begin(behavior)?;
        Ok(Scope {
            tx: Tx::new(self.database.connection(), &self.env, actor),
            transaction,
        })
    }

    /// The database, for what is not an operation.
    pub fn database(&self) -> &Database {
        &self.database
    }

    /// What the operations need besides the database.
    pub fn env(&self) -> &E {
        &self.env
    }
}

/// A transaction outside an operation. Dropped without `commit`, it rolls everything back.
#[derive(Debug)]
pub struct Scope<'a, E> {
    tx: Tx<'a, E>,
    transaction: Transaction<'a>,
}

impl<'a, E> Scope<'a, E> {
    /// What an operation gets. All of the transaction has one time, and its ids rise.
    pub fn tx(&self) -> &Tx<'a, E> {
        &self.tx
    }

    /// Keeps what was written.
    pub fn commit(self) -> Result<()> {
        Ok(self.transaction.commit()?)
    }
}
