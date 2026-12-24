// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 anarqz and contributors. Part of NobodyPlaysLonelyNow: https://github.com/InfinityMP/NobodyPlaysLonelyNow
// Free software under the GNU AGPL v3 or later (LICENSE), with the terms in ADDITIONAL-TERMS.md.
//! The database, for everything that keeps something in it. The accounts and the apps ask through [`Connection`], in SQL that
//! SQLite and PostgreSQL both read, and none of them knows which one answers: that is a [`Driver`]. There is one today,
//! [`sqlite`], and the tables are made there.
//!
//! Another database takes: a file like `sqlite.rs`, with its `Driver`, its tables and their triggers, and one line in [`open`].
//! In PostgreSQL a place is `$1` for `?1`, a column of numbers is a `bigint`, and `app_patches.facts` is `jsonb`, which the search
//! for equal files looks into. The test at the end keeps words out of the SQL that only one of them knows. It can't know the rest,
//! and none of this has met a real PostgreSQL yet. Expect to look at: a comparison or an `EXISTS` read as a number, `SUM` of a
//! `bigint` (a `numeric` there), the order of empty values, and a parameter whose type has to be named.
//!
//! There is one connection, and whoever asks waits for the answer: right for a file, and slow for a database on another machine.
//! With one, the accounts want a few connections.

pub(crate) mod sqlite;

use std::path::Path;

/// What a column holds, or a statement is given. Yes and no are 1 and 0.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Debug)]
pub enum Error {
    /// The one row that was asked for isn't there ([`OptionalExtension::optional`]).
    NoRow,
    /// It would break a rule of the tables: a second one of its kind, or a link to nothing.
    Constraint(String),
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoRow => f.write_str("no such row"),
            Error::Constraint(m) | Error::Other(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// One database that is open. Once a statement in a transaction has failed, nobody asks anything more of it but `ROLLBACK`:
/// PostgreSQL wouldn't answer.
pub trait Driver: Send {
    /// Runs a statement; how many rows it changed.
    fn execute(&self, sql: &str, with: &[Value]) -> Result<usize>;
    fn rows(&self, sql: &str, with: &[Value]) -> Result<Vec<Row>>;
    /// `BEGIN`, `COMMIT`, `ROLLBACK`.
    fn turn(&self, word: &str) -> Result<()>;
    /// In this transaction, links between tables are checked at its end.
    fn links_at_the_end(&self) -> Result<()>;
}

/// Opens the database at `path`, with every table in it; `None`: one in memory.
pub fn open(path: Option<&Path>) -> Result<Connection> {
    Ok(Connection(Box::new(sqlite::Sqlite::open(path)?)))
}

pub struct Connection(Box<dyn Driver>);

impl Connection {
    pub fn execute(&self, sql: &str, with: impl Params) -> Result<usize> {
        self.0.execute(sql, &with.values())
    }

    /// The first row, or [`Error::NoRow`].
    pub fn query_row<T>(&self, sql: &str, with: impl Params, read: impl FnOnce(&Row) -> Result<T>) -> Result<T> {
        read(self.0.rows(sql, &with.values())?.first().ok_or(Error::NoRow)?)
    }

    pub fn query<T>(&self, sql: &str, with: impl Params, read: impl FnMut(&Row) -> Result<T>) -> Result<Vec<T>> {
        self.0.rows(sql, &with.values())?.iter().map(read).collect()
    }

    /// All of it or nothing: what isn't committed is undone.
    pub fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.0.turn("BEGIN")?;
        Ok(Transaction { db: self, open: true })
    }
}

pub struct Transaction<'a> {
    db: &'a Connection,
    open: bool,
}

impl Transaction<'_> {
    pub fn commit(mut self) -> Result<()> {
        self.db.0.turn("COMMIT")?;
        self.open = false;
        Ok(())
    }

    pub fn links_at_the_end(&self) -> Result<()> {
        self.db.0.links_at_the_end()
    }
}

impl std::ops::Deref for Transaction<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.db
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.db.0.turn("ROLLBACK");
        }
    }
}

pub struct Row(Vec<Value>);

impl Row {
    pub fn new(columns: Vec<Value>) -> Self {
        Row(columns)
    }

    pub fn get<T: FromValue>(&self, column: usize) -> Result<T> {
        let v = self.0.get(column).ok_or_else(|| Error::Other(format!("there is no column {column}")))?;
        T::from_value(v).ok_or_else(|| Error::Other(format!("column {column} is of another type")))
    }
}

pub trait FromValue: Sized {
    fn from_value(v: &Value) -> Option<Self>;
}

impl FromValue for i64 {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Int(n) = v { Some(*n) } else { None }
    }
}

impl FromValue for bool {
    fn from_value(v: &Value) -> Option<Self> {
        i64::from_value(v).map(|n| n != 0)
    }
}

impl FromValue for String {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Text(s) = v { Some(s.clone()) } else { None }
    }
}

impl FromValue for Vec<u8> {
    fn from_value(v: &Value) -> Option<Self> {
        if let Value::Bytes(b) = v { Some(b.clone()) } else { None }
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(v: &Value) -> Option<Self> {
        if *v == Value::Null { Some(None) } else { T::from_value(v).map(Some) }
    }
}

pub trait ToValue {
    fn to_value(&self) -> Value;
}

impl ToValue for i64 {
    fn to_value(&self) -> Value {
        Value::Int(*self)
    }
}

impl ToValue for bool {
    fn to_value(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToValue for str {
    fn to_value(&self) -> Value {
        Value::Text(self.into())
    }
}

impl ToValue for String {
    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }
}

impl ToValue for [u8] {
    fn to_value(&self) -> Value {
        Value::Bytes(self.into())
    }
}

impl ToValue for Vec<u8> {
    fn to_value(&self) -> Value {
        Value::Bytes(self.clone())
    }
}

impl<T: ToValue> ToValue for Option<T> {
    fn to_value(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_value)
    }
}

impl<T: ToValue + ?Sized> ToValue for &T {
    fn to_value(&self) -> Value {
        (**self).to_value()
    }
}

/// What the places `?1`, `?2`... of a statement get: `()`, `[a, b]` of one type, or `params![a, b]`.
pub trait Params {
    fn values(self) -> Vec<Value>;
}

impl Params for () {
    fn values(self) -> Vec<Value> {
        Vec::new()
    }
}

impl Params for Vec<Value> {
    fn values(self) -> Vec<Value> {
        self
    }
}

impl<T: ToValue, const N: usize> Params for [T; N] {
    fn values(self) -> Vec<Value> {
        self.iter().map(T::to_value).collect()
    }
}

macro_rules! params {
    ($($v:expr),* $(,)?) => { vec![$($crate::db::ToValue::to_value(&$v)),*] };
}
pub(crate) use params;

pub trait OptionalExtension<T> {
    /// `None` when there is no such row.
    fn optional(self) -> Result<Option<T>>;
}

impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Err(Error::NoRow) => Ok(None),
            r => r.map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Connection {
        let c = open(None).unwrap();
        c.execute("INSERT INTO bans (kind, value, name, reason, detail, created) VALUES ('name', 'ann', 'Ann', '', '', 7)", ()).unwrap();
        c
    }

    fn names(c: &Connection) -> Vec<String> {
        c.query("SELECT value FROM bans ORDER BY value", (), |r| r.get(0)).unwrap()
    }

    #[test]
    fn what_goes_in_comes_out() {
        let c = some();
        let read = c.query_row("SELECT id, name, discord_id, created = ?1 FROM bans WHERE value = ?2", params![7i64, "ann"], |r| {
            Ok((r.get::<i64>(0)?, r.get::<String>(1)?, r.get::<Option<String>>(2)?, r.get::<bool>(3)?))
        });
        assert_eq!(read.unwrap(), (1, "Ann".into(), None, true));
        assert!(matches!(c.query_row("SELECT name FROM bans", (), |r| r.get::<i64>(0)), Err(Error::Other(_))), "a name is no number");
        assert_eq!(c.query_row("SELECT id FROM bans WHERE value = ?1", ["bob"], |r| r.get::<i64>(0)).optional().unwrap(), None);
        assert_eq!(c.query_row("SELECT ?1", [vec![0u8, 255]], |r| r.get::<Vec<u8>>(0)).unwrap(), [0, 255]);
    }

    #[test]
    fn a_transaction_counts_once_it_is_committed() {
        let mut c = some();
        let add = |c: &Connection, name: &str| c.execute("INSERT INTO bans (kind, value, name, reason, detail, created) VALUES ('name', ?1, ?1, '', '', 7)", [name]);
        let tx = c.transaction().unwrap();
        add(&tx, "bob").unwrap();
        drop(tx);
        assert_eq!(names(&c), ["ann"]);
        let tx = c.transaction().unwrap();
        add(&tx, "bob").unwrap();
        assert!(matches!(add(&tx, "bob"), Err(Error::Constraint(_))));
        drop(tx);
        assert_eq!(names(&c), ["ann"], "one that failed takes the others with it");
        let tx = c.transaction().unwrap();
        add(&tx, "bob").unwrap();
        tx.commit().unwrap();
        assert_eq!(names(&c), ["ann", "bob"]);
    }

    /// The SQL outside of a driver is read by PostgreSQL too.
    #[test]
    fn no_word_that_only_one_database_knows() {
        for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap().map(|f| f.unwrap().path()) {
            if file.is_dir() || file.ends_with("db.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            for word in ["rusqlite", "INSERT OR", "PRAGMA", "CREATE T", "randomblob", "last_insert_rowid", "group_concat", "json_object", "LIMIT -1", " IS NOT ?", " IS ?"] {
                assert!(!code.contains(word), "{}: {word}", file.display());
            }
        }
    }
}
