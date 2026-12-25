//! Token pricing and per-session budget — pure logic, no I/O.

use super::TokenUsage;

/// USD per 1M tokens for one model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricing {
    pub input_usd_per_mtok: f64,
    pub cached_usd_per_mtok: f64,
    pub cache_write_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
}

/// List prices as (name, input, cached input, output), looked up in December
/// 2026. The first name found in a model id counts, so longer names go first.
const PRICES: &[(&str, f64, f64, f64)] = &[
    ("fable-5-2", 8.0, 0.2, 40.0),
    ("mythos-5-2", 8.0, 0.2, 40.0),
    ("fable-5-1", 10.0, 0.25, 50.0),
    ("mythos-5-1", 10.0, 0.25, 50.0),
    ("claude-fable", 10.0, 1.0, 50.0),
    ("claude-mythos", 10.0, 1.0, 50.0),
    ("opus-5-6", 4.0, 0.2, 20.0),
    ("opus-5-5", 4.0, 0.2, 20.0),
    ("opus-5", 5.0, 0.5, 25.0),
    ("opus-4-8", 5.0, 0.5, 25.0),
    ("opus-4-7", 5.0, 0.5, 25.0),
    ("opus-4-6", 5.0, 0.5, 25.0),
    ("opus-4-5", 5.0, 0.5, 25.0),
    ("claude-opus", 15.0, 1.5, 75.0),
    ("sonnet-5-6", 2.0, 0.1, 10.0),
    ("sonnet-5-5", 2.0, 0.1, 10.0),
    ("sonnet-5", 2.0, 0.2, 10.0),
    ("claude-sonnet", 3.0, 0.3, 15.0),
    ("haiku-5-5", 0.1, 0.01, 0.5),
    ("claude-haiku", 1.0, 0.1, 5.0),
    ("gpt-6-3-astra", 8.0, 0.4, 40.0),
    ("gpt-6-2-astra", 8.0, 0.4, 40.0),
    ("gpt-6-astra", 10.0, 1.0, 50.0),
    ("gpt-6-2-sol", 2.0, 0.1, 10.0),
    ("gpt-6-1-sol", 2.0, 0.1, 10.0),
    ("gpt-6-sol", 2.0, 0.2, 10.0),
    ("gpt-6-1-terra", 1.0, 0.05, 5.0),
    ("gpt-6-luna", 0.1, 0.01, 0.5),
    ("gpt-5-6-sol", 5.0, 0.5, 30.0),
    ("gpt-5-6-terra", 2.0, 0.2, 12.0),
    ("gpt-5-6-luna", 0.2, 0.02, 1.2),
    ("gpt-5-5-pro", 30.0, 30.0, 180.0),
    ("gpt-5-5", 5.0, 0.5, 30.0),
    ("gpt-5-4-mini", 0.75, 0.075, 4.5),
    ("gpt-5-4-nano", 0.2, 0.02, 1.25),
    ("gpt-5-4", 2.5, 0.25, 15.0),
    ("gpt-4o-mini", 0.15, 0.15, 0.6),
    ("gpt-4o", 2.5, 2.5, 10.0),
];

/// Prices for one request with a prompt of `input_tokens`.
pub fn model_pricing(model: &str, input_tokens: u64) -> ModelPricing {
    let name = model.to_lowercase().replace('.', "-");
    let known = PRICES.iter().find(|(known, ..)| name.contains(known));
    // Unknown models get a high price, so that a cap can only stop a chat
    // too early, never too late.
    let (known, mut input, mut cached, mut output) =
        known.copied().unwrap_or(("", 15.0, 15.0, 75.0));
    // Some models charge more for a request with a long prompt.
    if known == "haiku-5-5" && input_tokens > 100_000 {
        (input, cached, output) = (input * 5.0, cached * 5.0, output * 5.0);
    }
    let long = ["gpt-6", "gpt-5"]
        .iter()
        .any(|family| known.starts_with(family));
    if long && input_tokens > 272_000 {
        (input, cached, output) = (input * 2.0, cached * 2.0, output * 1.5);
    }
    // Only Anthropic charges for writing to the cache.
    let write = if known.starts_with("gpt") { 1.0 } else { 1.25 };
    ModelPricing {
        input_usd_per_mtok: input,
        cached_usd_per_mtok: cached,
        cache_write_usd_per_mtok: input * write,
        output_usd_per_mtok: output,
    }
}

/// Cost in USD of one request: what the provider charged if it says so, or
/// else at list prices.
pub fn usage_cost(model: &str, usage: &TokenUsage) -> f64 {
    if let Some(billed) = usage.billed_nano_usd {
        return billed as f64 / 1e9;
    }
    let price = model_pricing(model, usage.input_tokens);
    let handled = usage.cached_tokens + usage.cache_write_tokens;
    let plain = usage.input_tokens.saturating_sub(handled);
    (plain as f64 * price.input_usd_per_mtok
        + usage.cached_tokens as f64 * price.cached_usd_per_mtok
        + usage.cache_write_tokens as f64 * price.cache_write_usd_per_mtok
        + usage.output_tokens as f64 * price.output_usd_per_mtok)
        / 1e6
}

/// Optional spending/usage caps for a session or a single turn.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenBudget {
    pub max_cost_usd: Option<f64>,
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BudgetVerdict {
    Ok,
    /// Past 80% of a cap.
    Warn(String),
    /// A cap is spent: the loop must stop.
    Exceeded(String),
}

/// Judge `cost_usd`/`total_tokens` against `budget`. Exceeding any cap wins
/// over warning on another.
pub fn check_budget(cost_usd: f64, total_tokens: u64, budget: &TokenBudget) -> BudgetVerdict {
    let mut warn: Option<String> = None;
    if let Some(cap) = budget.max_cost_usd {
        if cost_usd >= cap {
            return BudgetVerdict::Exceeded(format!("cost ${cost_usd:.4} ≥ cap ${cap:.2}"));
        }
        if cost_usd >= cap * 0.8 {
            warn = Some(format!("cost ${cost_usd:.4} ≥ 80% of cap ${cap:.2}"));
        }
    }
    if let Some(cap) = budget.max_tokens {
        if total_tokens >= cap {
            return BudgetVerdict::Exceeded(format!("tokens {total_tokens} ≥ cap {cap}"));
        }
        if total_tokens.saturating_mul(10) >= cap.saturating_mul(8) && warn.is_none() {
            warn = Some(format!("tokens {total_tokens} ≥ 80% of cap {cap}"));
        }
    }
    match warn {
        Some(w) => BudgetVerdict::Warn(w),
        None => BudgetVerdict::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_priced_by_model_direction_and_cache() {
        let cost = |model, usage| usage_cost(model, &usage);
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} is not {b}");
        near(
            cost("claude-sonnet-4-5", TokenUsage::new(1_000, 1_000)),
            0.018,
        );
        near(cost("claude-opus-5.6", TokenUsage::new(1_000_000, 0)), 4.0);
        near(
            cost("anthropic/claude-opus-5", TokenUsage::new(1_000_000, 0)),
            5.0,
        );
        // 100 plain, 800 read and 100 written, out of 1,000.
        let cached = TokenUsage::new(1_000, 0).with_cache(800, 100);
        near(
            cost("claude-opus-5-6", cached),
            (100.0 * 4.0 + 800.0 * 0.2 + 100.0 * 5.0) / 1e6,
        );
        // A long prompt costs more per token with some models.
        near(cost("claude-haiku-5-5", TokenUsage::new(100_000, 0)), 0.01);
        near(cost("claude-haiku-5-5", TokenUsage::new(200_000, 0)), 0.1);
        near(cost("gpt-6.2-sol", TokenUsage::new(300_000, 0)), 1.2);
        assert!(cost("mystery-llm", TokenUsage::new(1_000_000, 0)) >= 15.0);
    }

    #[test]
    fn budget_ok_warn_exceeded_ladder() {
        let b = TokenBudget {
            max_cost_usd: Some(1.0),
            max_tokens: None,
        };
        assert_eq!(check_budget(0.5, 0, &b), BudgetVerdict::Ok);
        assert!(matches!(check_budget(0.85, 0, &b), BudgetVerdict::Warn(_)));
        assert!(matches!(
            check_budget(1.0, 0, &b),
            BudgetVerdict::Exceeded(_)
        ));
    }

    #[test]
    fn token_cap_checked_independently() {
        let b = TokenBudget {
            max_cost_usd: None,
            max_tokens: Some(1_000),
        };
        assert!(matches!(check_budget(0.0, 800, &b), BudgetVerdict::Warn(_)));
        assert!(matches!(
            check_budget(0.0, 1_000, &b),
            BudgetVerdict::Exceeded(_)
        ));
    }

    #[test]
    fn no_caps_means_always_ok() {
        assert_eq!(
            check_budget(999.0, u64::MAX, &TokenBudget::default()),
            BudgetVerdict::Ok
        );
    }

    #[test]
    fn what_the_provider_charged_wins_over_list_prices() {
        let usage = TokenUsage::new(1_000_000, 0);
        assert_eq!(usage_cost("some-new-model", &usage), 15.0);
        let billed = usage.with_billed_usd(Some(0.0123));
        assert!((usage_cost("some-new-model", &billed) - 0.0123).abs() < 1e-9);
        assert_eq!(usage_cost("free", &usage.with_billed_usd(Some(0.0))), 0.0);
    }
}
