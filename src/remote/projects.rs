//! A remote's Web API with its project list, which is expensive to fetch (up to
//! ten requests) and reused for key lookups and hints.
use super::keys::MAX_PROJECTS;
use crate::sonar::Client;
use crate::sonar::api::ProjectRef;
use anyhow::Result;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a project list is reused.
const PROJECTS_TTL: Duration = Duration::from_secs(5 * 60);

/// A remote server asked with one token.
pub struct Api {
    pub client: Client,
    /// Another token may see other projects. It lives only in this process's memory.
    list: String,
}

#[derive(Clone)]
pub(super) struct Listing {
    at: Instant,
    pub refs: Arc<[ProjectRef]>,
    pub truncated: bool,
}

type Slot = Arc<Mutex<Option<Listing>>>;

static LISTS: Mutex<BTreeMap<String, Slot>> = Mutex::new(BTreeMap::new());

impl Api {
    pub fn new(url: &str, token: &str) -> Self {
        Self::within(url, token, Duration::from_secs(30))
    }

    /// An API whose requests take at most `limit`.
    pub fn within(url: &str, token: &str, limit: Duration) -> Self {
        Self {
            client: Client::within(url, token, "", limit),
            list: format!("{url}\0{token}"),
        }
    }

    fn slot(&self) -> Slot {
        let mut lists = LISTS.lock().unwrap_or_else(PoisonError::into_inner);
        lists.entry(self.list.clone()).or_default().clone()
    }

    /// The remote's projects. The slot stays locked while they are listed, so
    /// concurrent callers share one listing; a failed one is not kept.
    pub(super) fn projects(&self) -> Result<Listing> {
        let slot = self.slot();
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(l) = slot.as_ref().filter(|l| l.at.elapsed() < PROJECTS_TTL) {
            return Ok(l.clone());
        }
        let (refs, truncated) = self.client.projects(MAX_PROJECTS)?;
        let fresh = Listing {
            at: Instant::now(),
            refs: refs.into(),
            truncated,
        };
        *slot = Some(fresh.clone());
        Ok(fresh)
    }

    /// Drops the cached project list, so the next lookup lists it again (e.g.
    /// after a key it named is gone).
    pub fn forget_projects(&self) {
        *self.slot().lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    #[cfg(test)]
    pub(super) fn age_projects(&self, by: Duration) {
        if let Some(l) = self.slot().lock().unwrap().as_mut() {
            l.at = l.at.checked_sub(by).expect("the machine has been up for longer");
        }
    }
}
