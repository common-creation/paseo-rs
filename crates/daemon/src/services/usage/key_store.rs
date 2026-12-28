//! Where the vendors' own CLIs keep a token: a variable of the host or a file. The sources of
//! upstream that look there all name the one login `default`.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};

/// Names a token without carrying it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct KeyStore {
    pub(super) store: String,
    pub(super) locator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base_url: Option<String>,
}

impl KeyStore {
    pub(super) fn env(name: &str) -> Self {
        Self {
            store: "env".into(),
            locator: name.into(),
            base_url: None,
        }
    }

    /// `store` tells the files of a vendor apart, when they differ in shape.
    pub(super) fn file(store: &str, path: &Path) -> Self {
        Self {
            store: store.into(),
            locator: path.to_string_lossy().into_owned(),
            base_url: None,
        }
    }

    pub(super) fn parse(input: Value) -> Result<Self, String> {
        serde_json::from_value(input).map_err(|error| error.to_string())
    }

    /// The token in the variable, or what `read` finds in the text of the file.
    pub(super) fn token(
        &self,
        host: &dyn UsageHost,
        read: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let token = match self.store.as_str() {
            "env" => host.variables().remove(&self.locator),
            _ => read(&std::fs::read_to_string(&self.locator).ok()?),
        };
        token.filter(|token| !token.is_empty())
    }

    pub(super) fn account(&self) -> Value {
        json!({"key": "default", "input": self})
    }
}

/// Of `names`, the variables that the scope has from the host. Others cannot be read again.
pub(super) fn host_keys(host: &dyn UsageHost, scope: &LoginScope, names: &[&str]) -> Vec<KeyStore> {
    let own = host.variables();
    names
        .iter()
        .filter(|name| {
            let value = scope
                .variables
                .get(**name)
                .filter(|value| !value.is_empty());
            value.is_some() && value == own.get(**name)
        })
        .map(|name| KeyStore::env(name))
        .collect()
}

/// Opens another program's database, which it may be using, only to read it.
pub(super) fn open_database(path: &Path) -> Option<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags).ok()
}

/// The first of `stores` that has a token, as the only account.
pub(super) fn first_account(
    host: &dyn UsageHost,
    stores: Vec<KeyStore>,
    read: impl Fn(&str) -> Option<String>,
) -> Value {
    let found = stores
        .iter()
        .find(|store| store.token(host, &read).is_some());
    found.map(KeyStore::account).into_iter().collect()
}
