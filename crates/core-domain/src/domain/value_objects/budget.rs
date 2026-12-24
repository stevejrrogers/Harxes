//! Token pricing and per-session budget — pure logic, no I/O.

/// USD per 1M tokens for one model, split by direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricing {
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
}

/// Published list prices (USD / 1M tokens). Unknown models get a cheap
/// conservative default so costs never read as zero.
pub fn model_pricing(model: &str) -> ModelPricing {
    let m = model.to_lowercase();
    let (input, output) = if m.contains("claude-opus") {
        (15.0, 75.0)
    } else if m.contains("claude-sonnet") {
        (3.0, 15.0)
    } else if m.contains("claude-haiku") {
        (0.8, 4.0)
    } else if m.contains("gpt-4o-mini") {
        (0.15, 0.6)
    } else if m.contains("gpt-4o") {
        (2.5, 10.0)
    } else if m.contains("gpt-5")
        || m.split(['-', '/', ':']).any(|seg| seg == "o3" || seg == "o1")
    {
        (2.0, 8.0)
    } else {
        // Unknown model: price like the highest known tier so a budget cap
        // can only fire early, never late.
        (15.0, 75.0)
    };
    ModelPricing {
        input_usd_per_mtok: input,
        output_usd_per_mtok: output,
    }
}

/// Cost in USD of one usage report under `pricing`.
pub fn usage_cost(pricing: ModelPricing, input_tokens: u64, output_tokens: u64) -> f64 {
    (input_tokens as f64) / 1e6 * pricing.input_usd_per_mtok
        + (output_tokens as f64) / 1e6 * pricing.output_usd_per_mtok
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
    fn pricing_distinguishes_directions() {
        let p = model_pricing("claude-sonnet-4-5");
        assert_eq!(p.input_usd_per_mtok, 3.0);
        assert_eq!(p.output_usd_per_mtok, 15.0);
        // 1000 in + 1000 out
        let cost = usage_cost(p, 1_000, 1_000);
        assert!((cost - 0.018).abs() < 1e-9);
    }

    #[test]
    fn unknown_model_still_costs_something() {
        let p = model_pricing("mystery-llm");
        assert!(usage_cost(p, 1_000_000, 0) > 0.0);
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
        assert!(matches!(
            check_budget(0.0, 800, &b),
            BudgetVerdict::Warn(_)
        ));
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
}
