//! A machine of its own for the tests of the built-in usage sources, so that a developer's login
//! never takes part.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::builtin::BuiltinSource;
use crate::integrations::{
    ClaudeHttpResponse, UsageCommand, UsageCommandOutput, UsageHost, UsageRequest,
};

/// Seconds since the epoch.
pub(super) const NOW: i64 = 1_800_000_000;

type Request = (String, BTreeMap<String, String>);
type Answer = Box<dyn Fn(&str) -> Result<(u16, Value), String> + Send + Sync>;
type Run = Box<dyn Fn(&UsageCommand) -> io::Result<UsageCommandOutput> + Send + Sync>;

pub(super) struct Machine {
    pub(super) home: tempfile::TempDir,
    pub(super) variables: BTreeMap<String, String>,
    pub(super) keyring: BTreeMap<(&'static str, &'static str), String>,
    pub(super) os: &'static str,
    pub(super) answer: Answer,
    pub(super) run: Run,
    requests: Mutex<Vec<Request>>,
}

impl Machine {
    pub(super) fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            variables: BTreeMap::new(),
            keyring: BTreeMap::new(),
            os: "macos",
            answer: Box::new(|_| Err("offline".into())),
            run: Box::new(|_| Err(io::ErrorKind::NotFound.into())),
            requests: Mutex::default(),
        }
    }

    pub(super) fn set(&mut self, name: &str, value: &str) -> &mut Self {
        self.variables.insert(name.into(), value.into());
        self
    }

    /// The path of a name with slashes, as a source joins it.
    pub(super) fn path(&self, name: &str) -> String {
        let mut path = self.home.path().to_path_buf();
        path.extend(name.split('/'));
        path.to_str().unwrap().to_owned()
    }

    /// Writes a file below the home directory.
    pub(super) fn write(&self, name: &str, content: &str) {
        let path = self.home.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub(super) fn answers(&mut self, status: u16, body: Value) -> &mut Self {
        self.answer = Box::new(move |_| Ok((status, body.clone())));
        self
    }

    pub(super) fn prints(&mut self, code: i32, stdout: &str) -> &mut Self {
        let stdout = stdout.to_owned();
        self.run = Box::new(move |_| {
            Ok(UsageCommandOutput {
                code: Some(code),
                stdout: stdout.clone(),
                stderr: String::new(),
            })
        });
        self
    }

    /// The accounts of the host itself.
    pub(super) fn accounts(&self, source: BuiltinSource) -> Vec<Value> {
        self.accounts_of(source, json!({"kind": "global"}))
    }

    /// The accounts of an agent that has the variables of the host.
    pub(super) fn session(&self, source: BuiltinSource, provider: &str, model: &str) -> Vec<Value> {
        let mut env = self.variables.clone();
        env.entry("HOME".into()).or_insert_with(|| self.path(""));
        let scope = json!({"kind": "session", "provider": provider, "model": model, "env": env});
        self.accounts_of(source, scope)
    }

    pub(super) fn accounts_of(&self, source: BuiltinSource, scope: Value) -> Vec<Value> {
        let accounts = source.discover_on(self, &scope).unwrap();
        accounts.as_array().unwrap().clone()
    }

    /// The report of the host's first account.
    pub(super) fn usage(&self, source: BuiltinSource) -> Result<Value, String> {
        let accounts = self.accounts(source);
        source.fetch_on(self, accounts[0]["input"].clone())
    }

    pub(super) fn requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }
}

impl UsageHost for Machine {
    fn variables(&self) -> BTreeMap<String, String> {
        self.variables.clone()
    }

    fn home_dir(&self) -> Option<PathBuf> {
        Some(self.home.path().to_path_buf())
    }

    fn os(&self) -> &str {
        self.os
    }

    fn now_ms(&self) -> i64 {
        NOW * 1000
    }

    fn read_keyring(&self, service: &str, account: &str) -> Option<String> {
        let mut entries = self.keyring.iter();
        entries
            .find(|((s, a), _)| (*s, *a) == (service, account))
            .map(|(_, secret)| secret.clone())
    }

    fn send(&self, request: &UsageRequest) -> Result<ClaudeHttpResponse, String> {
        let headers = request.headers.iter();
        let headers = headers.map(|(k, v)| ((*k).into(), (*v).into()));
        let seen = (request.url.to_owned(), headers.collect());
        self.requests.lock().unwrap().push(seen);
        (self.answer)(request.url).map(|(status, body)| ClaudeHttpResponse {
            status,
            retry_after: None,
            body: body.to_string(),
        })
    }

    fn run(&self, command: &UsageCommand) -> io::Result<UsageCommandOutput> {
        (self.run)(command)
    }
}
