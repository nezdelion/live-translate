//! Cost estimates from audio counters and provider prices.

use serde::{Deserialize, Serialize};

use crate::api::Usage;
use crate::config::{Provider, Tier};

/// Estimated cost in USD; always an estimate, never a billing figure.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub estimate_usd: f64,
    pub tier: Tier,
    /// True if any audio in this direction was sent or received on a free-tier key.
    #[serde(default)]
    pub free_tier_used: bool,
}

impl Cost {
    pub fn note(&self) -> Option<&'static str> {
        if self.tier == Tier::Free || self.free_tier_used {
            Some(crate::config::FREE_TIER_NOTE)
        } else {
            None
        }
    }
}

/// Sent minutes x input price + received minutes x output price; $0 on free keys.
pub fn estimate(usage: Usage, provider: &Provider, tier: Tier) -> Cost {
    let estimate_usd = match tier {
        Tier::Paid => {
            usage.sent / 60.0 * provider.price_input_per_min
                + usage.received / 60.0 * provider.price_output_per_min
        }
        Tier::Free => 0.0,
    };
    let free_tier_used = tier == Tier::Free && (usage.sent > 0.0 || usage.received > 0.0);
    Cost {
        estimate_usd,
        tier,
        free_tier_used,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, FREE_TIER_NOTE};

    #[test]
    fn ten_minutes_in_eight_out() {
        let gemini = &Config::default().providers["gemini"];
        let usage = Usage {
            sent: 600.0,
            received: 480.0,
        };

        let paid = estimate(usage, gemini, Tier::Paid);
        assert!(
            (paid.estimate_usd - 0.305).abs() < 1e-9,
            "{}",
            paid.estimate_usd
        );
        assert_eq!(paid.note(), None);

        let free = estimate(usage, gemini, Tier::Free);
        assert_eq!(free.estimate_usd, 0.0);
        assert_eq!(free.note(), Some(FREE_TIER_NOTE));
    }
}
