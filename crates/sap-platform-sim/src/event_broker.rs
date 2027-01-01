//! Active **SAP Integration Suite, advanced event mesh** (`aem`) broker emulator
//! supporting CloudEvents v1.0, hierarchical `*` / `>` wildcard topic subscriptions
//! (via `sap_playground_core::topic_matches`), and deterministic delivery tracking.

use crate::topology::PlatformTopology;
use sap_playground_core::{CloudEvent, topic_matches};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSubscription {
    pub queue: String,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventDelivery {
    pub event_id: String,
    pub topic: String,
    pub queue: String,
    pub matched_pattern: String,
    pub delivered_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventBroker {
    #[serde(default)]
    pub subscriptions: Vec<EventSubscription>,
    #[serde(default)]
    pub published_events: Vec<CloudEvent>,
    #[serde(default)]
    pub deliveries: Vec<EventDelivery>,
}

impl Default for EventBroker {
    fn default() -> Self {
        default_event_broker()
    }
}

/// Returns the pre-seeded Advanced Event Mesh broker with educational queues.
pub fn default_event_broker() -> EventBroker {
    EventBroker {
        subscriptions: vec![
            EventSubscription {
                queue: "orders-q".to_owned(),
                pattern: "sap/s4/order/*".to_owned(),
            },
            EventSubscription {
                queue: "ai-grounding-q".to_owned(),
                pattern: "sap/s4/>".to_owned(),
            },
        ],
        published_events: Vec::new(),
        deliveries: Vec::new(),
    }
}

impl EventBroker {
    /// Adds a queue subscription to a wildcard topic pattern (`*` single level, `>` multi-level).
    pub fn subscribe(&mut self, queue: &str, pattern: &str) -> bool {
        if self
            .subscriptions
            .iter()
            .any(|s| s.queue == queue && s.pattern == pattern)
        {
            return false;
        }
        self.subscriptions.push(EventSubscription {
            queue: queue.to_owned(),
            pattern: pattern.to_owned(),
        });
        true
    }

    /// Publishes a CloudEvent v1.0 to `topic` and delivers it to every matching queue subscription.
    pub fn publish(
        &mut self,
        topic: &str,
        data: Value,
        source: Option<&str>,
    ) -> (CloudEvent, Vec<EventDelivery>) {
        let seq = self.published_events.len() + 1;
        let event_id = format!("evt-{seq:04}");
        let mins = (seq / 60) % 60;
        let secs = seq % 60;
        let timestamp = format!("2027-01-01T12:{mins:02}:{secs:02}Z");
        let event_type = format!("com.sap.{}", topic.replace('/', "."));

        let mut event = CloudEvent::new(
            event_id.clone(),
            source.unwrap_or("sap.platform.sandbox/aem"),
            event_type,
            topic,
            data,
        );
        event.time = timestamp.clone();

        let mut matched_deliveries = Vec::new();
        for sub in &self.subscriptions {
            if topic_matches(&sub.pattern, topic) {
                let delivery = EventDelivery {
                    event_id: event_id.clone(),
                    topic: topic.to_owned(),
                    queue: sub.queue.clone(),
                    matched_pattern: sub.pattern.clone(),
                    delivered_at: timestamp.clone(),
                };
                self.deliveries.push(delivery.clone());
                matched_deliveries.push(delivery);
            }
        }

        self.published_events.push(event.clone());
        (event, matched_deliveries)
    }

    /// Returns distinct queues and their subscribed topic patterns + delivered message counts.
    pub fn queue_summaries(&self) -> Vec<(String, Vec<String>, usize)> {
        let mut names: Vec<String> = Vec::new();
        for sub in &self.subscriptions {
            if !names.contains(&sub.queue) {
                names.push(sub.queue.clone());
            }
        }
        names
            .into_iter()
            .map(|q| {
                let patterns: Vec<String> = self
                    .subscriptions
                    .iter()
                    .filter(|s| s.queue == q)
                    .map(|s| s.pattern.clone())
                    .collect();
                let count = self.deliveries.iter().filter(|d| d.queue == q).count();
                (q, patterns, count)
            })
            .collect()
    }
}

/// Executes an `aem` CLI command against `EventBroker` and syncs topic stats into `PlatformTopology`.
/// Returns `(exit_code, output_lines, is_json)`.
pub fn exec_aem_cli(
    args: &[String],
    broker: &mut EventBroker,
    topology: &mut PlatformTopology,
) -> (i32, Vec<String>, bool) {
    let want_json = args.iter().any(|a| a == "--json" || a == "--format=json")
        || args
            .windows(2)
            .any(|w| (w[0] == "--format" || w[0] == "-f" || w[0] == "-o") && w[1] == "json");

    let filtered: Vec<&str> = {
        let mut out = Vec::new();
        let mut skip = false;
        for a in args {
            if skip {
                skip = false;
                continue;
            }
            if a == "--format" || a == "-f" || a == "-o" {
                skip = true;
                continue;
            }
            if a == "--json" || a.starts_with("--format=") {
                continue;
            }
            out.push(a.as_str());
        }
        out
    };

    if filtered.is_empty()
        || filtered[0] == "--help"
        || filtered[0] == "-h"
        || filtered[0] == "help"
    {
        return (
            0,
            vec![
                "SAP Integration Suite, advanced event mesh CLI (`aem`) — SAP Business AI Platform Sandbox".to_owned(),
                "Supported commands:".to_owned(),
                "  aem queues [--format json]".to_owned(),
                "  aem subscribe <queue> <topic-pattern>   (wildcards: * single level, > remaining levels)".to_owned(),
                "  aem publish <topic> '<json-data>' [--format json]".to_owned(),
                "  aem events [--format json]".to_owned(),
            ],
            false,
        );
    }

    let actor = topology.target.user.clone();
    match filtered[0] {
        "queues" | "list" => {
            let summaries = broker.queue_summaries();
            if want_json {
                let doc = json!({
                    "queues": summaries.iter().map(|(q, pats, count)| json!({
                        "queue": q,
                        "subscriptions": pats,
                        "deliveredCount": count
                    })).collect::<Vec<_>>()
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "{:<22} {:<10} {}",
                "QUEUE", "DELIVERED", "TOPIC SUBSCRIPTIONS"
            )];
            for (q, pats, count) in summaries {
                lines.push(format!("{:<22} {:<10} {}", q, count, pats.join(", ")));
            }
            (0, lines, false)
        }
        "subscribe" | "sub" => {
            if filtered.len() < 3 {
                return (
                    1,
                    vec!["Usage: aem subscribe <queue> <topic-pattern>".to_owned()],
                    false,
                );
            }
            let queue = filtered[1];
            let pattern = filtered[2];
            let added = broker.subscribe(queue, pattern);
            topology.record_audit(
                actor,
                "aem.subscribe",
                format!("{queue}:{pattern}"),
                "SUCCESS",
                format!("Subscribed queue '{queue}' to topic pattern '{pattern}'"),
            );
            if want_json {
                let doc = json!({
                    "queue": queue,
                    "pattern": pattern,
                    "created": added
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let status = if added {
                format!("Subscribed queue '{queue}' to topic pattern '{pattern}'.")
            } else {
                format!("Queue '{queue}' is already subscribed to '{pattern}'.")
            };
            (0, vec![status], false)
        }
        "publish" | "pub" => {
            if filtered.len() < 3 {
                return (
                    1,
                    vec!["Usage: aem publish <topic> '<json-data>'".to_owned()],
                    false,
                );
            }
            let topic = filtered[1];
            let raw_payload = filtered[2..].join(" ");
            let data: Value = match serde_json::from_str(&raw_payload) {
                Ok(v) => v,
                Err(err) => {
                    return (
                        1,
                        vec![format!(
                            "Invalid JSON payload for 'aem publish {topic}': {err}"
                        )],
                        false,
                    );
                }
            };
            let (event, deliveries) = broker.publish(topic, data, None);
            let ns = topic.split('/').take(2).collect::<Vec<_>>().join("/");
            topology.publish_event(
                topic,
                &ns,
                format!(
                    "CloudEvent {} delivered to {} queue(s)",
                    event.id,
                    deliveries.len()
                ),
            );
            topology.record_audit(
                actor,
                "aem.publish",
                topic,
                "SUCCESS",
                format!(
                    "Published CloudEvent {} to '{}' ({} delivery/deliveries)",
                    event.id,
                    topic,
                    deliveries.len()
                ),
            );
            if want_json {
                let doc = json!({
                    "event": event,
                    "deliveries": deliveries
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "Published CloudEvent v1.0 '{}' to topic '{}' (type: {}).",
                event.id, event.topic, event.event_type
            )];
            if deliveries.is_empty() {
                lines.push("  Delivered to 0 queues (no matching topic subscriptions).".to_owned());
            } else {
                lines.push(format!("  Delivered to {} queue(s):", deliveries.len()));
                for d in &deliveries {
                    lines.push(format!(
                        "    -> queue '{}' (matched pattern '{}')",
                        d.queue, d.matched_pattern
                    ));
                }
            }
            (0, lines, false)
        }
        "events" | "deliveries" => {
            if want_json {
                let doc = json!({
                    "events": broker.published_events,
                    "deliveries": broker.deliveries
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "Published CloudEvents: {}  |  Total deliveries: {}",
                broker.published_events.len(),
                broker.deliveries.len()
            )];
            for ev in &broker.published_events {
                lines.push(format!(
                    "  {}  {:<30} {}",
                    ev.id,
                    ev.topic,
                    serde_json::to_string(&ev.data).unwrap_or_default()
                ));
            }
            (0, lines, false)
        }
        other => (
            1,
            vec![format!(
                "Unsupported 'aem' subcommand '{other}'. Supported: queues, subscribe, publish, events."
            )],
            false,
        ),
    }
}
