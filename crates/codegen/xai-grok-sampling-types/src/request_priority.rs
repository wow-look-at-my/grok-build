//! The service tier a request asks its provider for, and its spelling in each API.

use serde::{Deserialize, Serialize};

use crate::ApiBackend;

/// Which of those priority settings a request follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestLane {
    /// The user's own session, and each call that its turn waits for.
    Main,
    /// A subagent, and each side call that no turn waits for.
    Background,
}

impl RequestLane {
    pub const ALL: [Self; 2] = [Self::Main, Self::Background];

    /// The key of this lane's setting in the `ui` section.
    pub fn setting_key(self) -> &'static str {
        match self {
            Self::Main => "request_priority",
            Self::Background => "background_request_priority",
        }
    }

    pub fn from_setting_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lane| lane.setting_key() == key)
    }
}

/// The place in the queue, and so the price, that a request asks for. It is no guarantee of speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPriority {
    /// The request names no tier.
    #[default]
    Auto,
    Flex,
    Standard,
    Priority,
    Ultrafast,
}

/// The body fields and the header that ask for one priority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PriorityFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<&'static str>,
    /// The `anthropic-beta` value that some models need for `speed`.
    #[serde(skip)]
    pub anthropic_beta: Option<&'static str>,
}

impl RequestPriority {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Flex,
        Self::Standard,
        Self::Priority,
        Self::Ultrafast,
    ];

    pub fn as_canonical(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Flex => "flex",
            Self::Standard => "standard",
            Self::Priority => "priority",
            Self::Ultrafast => "ultrafast",
        }
    }

    pub fn from_canonical(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_canonical() == value)
    }

    /// The priorities to ask for, best first. The provider's own default follows the last one.
    pub fn candidates(self) -> &'static [Self] {
        match self {
            Self::Auto => &[],
            Self::Flex => &[Self::Flex],
            Self::Standard => &[Self::Standard],
            Self::Priority => &[Self::Priority],
            Self::Ultrafast => &[Self::Ultrafast, Self::Priority],
        }
    }

    /// Messages has its own names.
    pub fn wire_fields(self, backend: &ApiBackend) -> PriorityFields {
        let tier = |name| PriorityFields {
            service_tier: Some(name),
            ..Default::default()
        };
        let messages = *backend == ApiBackend::Messages;
        match self {
            Self::Auto => PriorityFields::default(),
            Self::Priority if messages => PriorityFields {
                speed: Some("fast"),
                anthropic_beta: Some("fast-mode-2026-02-01"),
                ..Default::default()
            },
            Self::Standard if messages => tier("standard_only"),
            Self::Standard => tier("default"),
            Self::Flex | Self::Priority | Self::Ultrafast => tier(self.as_canonical()),
        }
    }
}

/// The priority the setting asked for, and the one the request carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentPriority {
    pub asked: RequestPriority,
    /// `Auto` after the provider refused every candidate.
    pub sent: RequestPriority,
}

/// The tier a response says it was served at, in this client's words. `None` when it names none.
/// The fields are plain JSON, so a value of another shape never fails the response.
pub fn served_tier(
    service_tier: Option<&serde_json::Value>,
    speed: Option<&serde_json::Value>,
) -> Option<String> {
    let word = |value: Option<&serde_json::Value>| {
        let word = value?.as_str()?.trim().to_ascii_lowercase();
        match word.as_str() {
            "" | "auto" => None,
            "default" => Some("standard".to_owned()),
            "fast" => Some("priority".to_owned()),
            _ => Some(word),
        }
    };
    let (tier, speed) = (word(service_tier), word(speed));
    // Claude reports fast mode in `speed` and leaves `service_tier` at `standard`.
    match tier {
        Some(tier) if tier != "standard" => Some(tier),
        standard => speed.or(standard),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_served_tier_reads_each_api_s_spelling() {
        let read = |tier: serde_json::Value, speed: serde_json::Value| {
            served_tier(Some(&tier), Some(&speed))
        };
        use serde_json::{Value::Null, json};
        for (tier, speed, served) in [
            (json!("default"), Null, Some("standard")),
            (json!("fast"), Null, Some("priority")),
            (json!("ultrafast"), json!("fast"), Some("ultrafast")),
            (json!("standard"), json!("fast"), Some("priority")),
            (json!("standard"), json!("standard"), Some("standard")),
            (Null, Null, None),
            (json!("auto"), Null, None),
            (json!({ "name": "flex" }), Null, None),
        ] {
            assert_eq!(read(tier.clone(), speed).as_deref(), served, "{tier}");
        }
    }

    #[test]
    fn every_priority_round_trips_through_its_config_spelling() {
        for priority in RequestPriority::ALL {
            assert_eq!(
                RequestPriority::from_canonical(priority.as_canonical()),
                Some(priority)
            );
        }
        assert_eq!(RequestPriority::from_canonical("turbo"), None);
    }

    #[test]
    fn each_api_gets_its_own_spelling() {
        let body = |priority: RequestPriority, backend| {
            serde_json::to_value(priority.wire_fields(&backend)).unwrap()
        };
        for backend in [ApiBackend::ChatCompletions, ApiBackend::Responses] {
            assert_eq!(
                body(RequestPriority::Auto, backend.clone()),
                serde_json::json!({})
            );
            for (priority, tier) in [
                (RequestPriority::Flex, "flex"),
                (RequestPriority::Standard, "default"),
                (RequestPriority::Priority, "priority"),
                (RequestPriority::Ultrafast, "ultrafast"),
            ] {
                assert_eq!(
                    body(priority, backend.clone()),
                    serde_json::json!({ "service_tier": tier })
                );
            }
        }
        assert_eq!(
            body(RequestPriority::Priority, ApiBackend::Messages),
            serde_json::json!({ "speed": "fast" })
        );
        assert_eq!(
            body(RequestPriority::Standard, ApiBackend::Messages),
            serde_json::json!({ "service_tier": "standard_only" })
        );
    }
}
