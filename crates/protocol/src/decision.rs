//! Decision question/outcome shapes (SystemOne-style `choice`, `score`, `noul`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionType {
    Choice,
    Score,
    Noul,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionQuestion {
    /// Template name, e.g. `turn_complete` (see [`templates`]).
    pub name: String,
    pub question: String,
    #[serde(rename = "type")]
    pub kind: DecisionType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
}

/// A logged decision outcome: probabilities/scores, model, threshold, branch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionOutcome {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: DecisionType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(default)]
    pub probabilities: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    pub branch: String,
    #[serde(default)]
    pub fallback: bool,
}

/// Stable decision template names.
pub mod templates {
    pub const TURN_COMPLETE: &str = "turn_complete";
    pub const ADDRESSED_TO_HUB: &str = "addressed_to_hub";
    pub const BARGE_IN: &str = "barge_in";
    pub const INTENT_ROUTE: &str = "intent_route";
    pub const NEEDS_CONFIRMATION: &str = "needs_confirmation";
    pub const SHOULD_ANNOUNCE: &str = "should_announce";
}
