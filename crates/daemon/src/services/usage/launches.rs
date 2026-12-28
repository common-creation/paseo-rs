//! The launches of the providers whose own command reports the usage. A launch carries the
//! environment of the provider, so an account only names it by a digest.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use super::builtin::Launch;
use crate::integrations::sha256_hex;

/// Upstream `MAX_CACHED_LAUNCHES`.
const MAX_LAUNCHES: usize = 256;

/// The most recently used one is last.
static LAUNCHES: Mutex<VecDeque<(String, Launch)>> = Mutex::new(VecDeque::new());

pub(super) fn remember(launch: Launch) -> String {
    let content = serde_json::to_string(&launch).unwrap_or_default();
    let digest = sha256_hex(content.as_bytes());
    let mut launches = LAUNCHES.lock().unwrap_or_else(PoisonError::into_inner);
    launches.retain(|(known, _)| *known != digest);
    launches.push_back((digest.clone(), launch));
    if launches.len() > MAX_LAUNCHES {
        launches.pop_front();
    }
    digest
}

pub(super) fn recall(digest: &str) -> Option<Launch> {
    let mut launches = LAUNCHES.lock().unwrap_or_else(PoisonError::into_inner);
    let at = launches.iter().position(|(known, _)| known == digest)?;
    let found = launches.remove(at)?;
    let launch = found.1.clone();
    launches.push_back(found);
    Some(launch)
}

/// Without the colors that the environment may ask for.
pub(super) fn plain_env(launch: &Launch) -> BTreeMap<String, String> {
    let mut env = launch.env.clone();
    env.insert("NO_COLOR".into(), "1".into());
    env
}
