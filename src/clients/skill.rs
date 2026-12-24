//! STUB: ported by its slice.

/// What a sync did to one skill copy.
#[derive(Clone, Debug)]
pub struct SyncResult {
    /// updated, kept, ...
    pub action: String,
    pub path: String,
    pub version: String,
}

/// Brings the installed agent skill copies to this version when a sync is due; returns what it did per copy.
pub fn refresh_skills() -> Vec<SyncResult> {
    vec![]
}
