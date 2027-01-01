//! CloudEvents v1.0 & Event Mesh contracts shared across CAP async messaging,
//! SAP Business AI Platform Simulator, and Virtual Platform Mesh real-time grounding.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudEvent {
    pub specversion: String,
    pub id: String,
    pub source: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub topic: String,
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datacontenttype: Option<String>,
    pub data: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, Value>,
}

impl CloudEvent {
    pub fn new(
        id: impl Into<String>,
        source: impl Into<String>,
        event_type: impl Into<String>,
        topic: impl Into<String>,
        data: Value,
    ) -> Self {
        Self {
            specversion: "1.0".to_owned(),
            id: id.into(),
            source: source.into(),
            event_type: event_type.into(),
            topic: topic.into(),
            time: "2027-01-01T12:00:00Z".to_owned(),
            datacontenttype: Some("application/json".to_owned()),
            data,
            extensions: BTreeMap::new(),
        }
    }
}

/// Match an Advanced Event Mesh hierarchical topic against a wildcard subscription pattern:
/// - `*` matches any single level (`sap/s4/order/*` matches `sap/s4/order/created`)
/// - `>` matches one or more remaining levels (`sap/s4/>` matches `sap/s4/order/created/v1`)
pub fn topic_matches(pattern: &str, topic: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let top: Vec<&str> = topic.split('/').filter(|s| !s.is_empty()).collect();
    let mut pi = 0;
    let mut ti = 0;
    while pi < pat.len() {
        if pat[pi] == ">" {
            return ti < top.len();
        }
        if ti >= top.len() {
            return false;
        }
        if pat[pi] != "*" && pat[pi] != top[ti] {
            return false;
        }
        pi += 1;
        ti += 1;
    }
    ti == top.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_topic_matching_works() {
        assert!(topic_matches("sap/s4/order/*", "sap/s4/order/created"));
        assert!(!topic_matches("sap/s4/order/*", "sap/s4/order/created/v1"));
        assert!(topic_matches("sap/s4/>", "sap/s4/order/created/v1"));
        assert!(!topic_matches("sap/s4/>", "sap/s4"));
    }
}
