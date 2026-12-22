//! The service tier a request asks its provider for, and its spelling in each API.

use serde::{Deserialize, Serialize};

use crate::ApiBackend;

/// Which of those speed settings a request follows.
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
            Self::Main => "request_speed",
            Self::Background => "background_request_speed",
        }
    }

    pub fn from_setting_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lane| lane.setting_key() == key)
    }
}

/// How fast, and at what price, the provider is asked to serve a request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestSpeed {
    /// The request names no tier.
    #[default]
    Auto,
    Flex,
    Standard,
    Priority,
    Ultrafast,
}

/// The body fields and the header that ask for one speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SpeedFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<&'static str>,
    /// The `anthropic-beta` value that some models need for `speed`.
    #[serde(skip)]
    pub anthropic_beta: Option<&'static str>,
}

impl RequestSpeed {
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

    /// The speeds to ask for, best first. The provider's own default follows the last one.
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
    pub fn wire_fields(self, backend: &ApiBackend) -> SpeedFields {
        let tier = |name| SpeedFields {
            service_tier: Some(name),
            ..Default::default()
        };
        let messages = *backend == ApiBackend::Messages;
        match self {
            Self::Auto => SpeedFields::default(),
            Self::Priority if messages => SpeedFields {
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

/// The speed the setting asked for, and the one the request carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentSpeed {
    pub asked: RequestSpeed,
    /// `Auto` after the provider refused every candidate.
    pub sent: RequestSpeed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_speed_round_trips_through_its_config_spelling() {
        for speed in RequestSpeed::ALL {
            assert_eq!(
                RequestSpeed::from_canonical(speed.as_canonical()),
                Some(speed)
            );
        }
        assert_eq!(RequestSpeed::from_canonical("turbo"), None);
    }

    #[test]
    fn each_api_gets_its_own_spelling() {
        let body = |speed: RequestSpeed, backend| {
            serde_json::to_value(speed.wire_fields(&backend)).unwrap()
        };
        for backend in [ApiBackend::ChatCompletions, ApiBackend::Responses] {
            assert_eq!(
                body(RequestSpeed::Auto, backend.clone()),
                serde_json::json!({})
            );
            for (speed, tier) in [
                (RequestSpeed::Flex, "flex"),
                (RequestSpeed::Standard, "default"),
                (RequestSpeed::Priority, "priority"),
                (RequestSpeed::Ultrafast, "ultrafast"),
            ] {
                assert_eq!(
                    body(speed, backend.clone()),
                    serde_json::json!({ "service_tier": tier })
                );
            }
        }
        assert_eq!(
            body(RequestSpeed::Priority, ApiBackend::Messages),
            serde_json::json!({ "speed": "fast" })
        );
        assert_eq!(
            body(RequestSpeed::Standard, ApiBackend::Messages),
            serde_json::json!({ "service_tier": "standard_only" })
        );
    }
}
