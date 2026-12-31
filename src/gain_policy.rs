use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub devices: BTreeSet<String>,
    /// Exact desktop playback bus and speaker strip. Never commandeer a new default.
    pub desktop: Option<(String, String)>,
}
