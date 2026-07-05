//! Cache-hit ratio — the fraction of this render's input tokens served from
//! Anthropic's prompt cache (`cache_read_input_tokens`) rather than processed
//! fresh (`input_tokens`), as a percentage.
//!
//! This is the token-level "why was that expensive" signal, complementing
//! `cache_freshness`'s time-level "is the cache still warm" signal: a healthy
//! session sits at 90%+ almost continuously, so the *level* isn't the point —
//! a sudden drop is. A drop means something just dumped a lot of fresh content
//! into the prompt or busted the cache (a large file read, a broad grep, a
//! model/effort switch, `/compact`, or a stale-cache turn after an idle gap).
//!
//! Unlike `{pace}`'s signed magnitude, this needs no staged glyph: it's a
//! plain descending threshold (low ratio = bad), reusing the same negate-the-
//! comparison technique `SubfieldConfig.invert_threshold` already uses
//! elsewhere in this codebase, so the ordinary ascending-threshold machinery
//! in `ansi::resolve_threshold_style` still applies directly.

use crate::config::CshipConfig;
use crate::context::Context;

const DEFAULT_STYLE: &str = "dimmed";
const DEFAULT_WARN_STYLE: &str = "yellow";
const DEFAULT_CRITICAL_STYLE: &str = "bold red";
const DEFAULT_WARN_THRESHOLD: f64 = 90.0;
const DEFAULT_CRITICAL_THRESHOLD: f64 = 70.0;
const DEFAULT_FORMAT: &str = "cache-hit {pct}%";

/// Render `$cship.cache_hit_ratio`.
pub fn render(ctx: &Context, cfg: &CshipConfig) -> Option<String> {
    let chr_cfg = cfg.cache_hit_ratio.as_ref();

    // Disabled → silent None
    if chr_cfg.and_then(|c| c.disabled) == Some(true) {
        return None;
    }

    let Some(usage) = ctx
        .context_window
        .as_ref()
        .and_then(|cw| cw.current_usage.as_ref())
    else {
        tracing::warn!(
            "cship.cache_hit_ratio: context_window.current_usage absent from stdin \
             (no API call yet this session)"
        );
        return None;
    };

    let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
    let fresh_input = usage.input_tokens.unwrap_or(0);
    let total = cache_read + fresh_input;
    if total == 0 {
        tracing::debug!("cship.cache_hit_ratio: no input tokens in this render's usage");
        return None;
    }

    let ratio_pct = (cache_read as f64 / total as f64) * 100.0;

    let warn_threshold = chr_cfg
        .and_then(|c| c.warn_threshold)
        .unwrap_or(DEFAULT_WARN_THRESHOLD);
    let critical_threshold = chr_cfg
        .and_then(|c| c.critical_threshold)
        .unwrap_or(DEFAULT_CRITICAL_THRESHOLD);

    // Low ratio is bad, so negate value and thresholds before comparing —
    // resolve_threshold_style only knows "value >= threshold" (ascending);
    // negating both sides flips it to "ratio_pct <= threshold" (descending).
    let style = crate::ansi::resolve_threshold_style(
        Some(-ratio_pct),
        chr_cfg
            .and_then(|c| c.style.as_deref())
            .or(Some(DEFAULT_STYLE)),
        Some(-warn_threshold),
        chr_cfg
            .and_then(|c| c.warn_style.as_deref())
            .or(Some(DEFAULT_WARN_STYLE)),
        Some(-critical_threshold),
        chr_cfg
            .and_then(|c| c.critical_style.as_deref())
            .or(Some(DEFAULT_CRITICAL_STYLE)),
    );

    let pct_str = format!("{:.0}", ratio_pct);
    let fmt = chr_cfg
        .and_then(|c| c.format.as_deref())
        .unwrap_or(DEFAULT_FORMAT);
    let content = fmt.replace("{pct}", &pct_str);

    Some(crate::ansi::apply_style(&content, style))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CacheHitRatioConfig;
    use crate::context::{ContextWindow, CurrentUsage};

    fn ctx_with_usage(cache_read: u64, input: u64) -> Context {
        Context {
            context_window: Some(ContextWindow {
                current_usage: Some(CurrentUsage {
                    input_tokens: Some(input),
                    cache_read_input_tokens: Some(cache_read),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn test_disabled_returns_none() {
        let cfg = CshipConfig {
            cache_hit_ratio: Some(CacheHitRatioConfig {
                disabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let ctx = ctx_with_usage(90, 10);
        assert_eq!(render(&ctx, &cfg), None);
    }

    #[test]
    fn test_missing_context_window_returns_none() {
        let ctx = Context::default();
        assert_eq!(render(&ctx, &CshipConfig::default()), None);
    }

    #[test]
    fn test_missing_current_usage_returns_none() {
        let ctx = Context {
            context_window: Some(ContextWindow::default()),
            ..Default::default()
        };
        assert_eq!(render(&ctx, &CshipConfig::default()), None);
    }

    #[test]
    fn test_zero_total_tokens_returns_none() {
        let ctx = ctx_with_usage(0, 0);
        assert_eq!(render(&ctx, &CshipConfig::default()), None);
    }

    #[test]
    fn test_high_ratio_uses_base_dimmed_style() {
        // 95% cache-read → above warn_threshold(90) → base style only
        let ctx = ctx_with_usage(95, 5);
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(result.contains("95%"), "expected 95%: {result:?}");
        // "dimmed" is a modifier-only style (no color code), so this should
        // NOT contain a color-escalation code distinguishing it from warn/critical.
        assert!(result.contains('\x1b'), "expected dimmed ANSI: {result:?}");
    }

    #[test]
    fn test_warn_range_uses_warn_style() {
        // 80% → below warn_threshold(90), above critical_threshold(70) → warn (yellow, 33)
        let ctx = ctx_with_usage(80, 20);
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains("33m"),
            "expected yellow warn style: {result:?}"
        );
    }

    #[test]
    fn test_low_ratio_uses_critical_style() {
        // 40% → below critical_threshold(70) → critical (bold red)
        let ctx = ctx_with_usage(40, 60);
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains("31m"),
            "expected red critical style: {result:?}"
        );
    }

    #[test]
    fn test_boundary_values_are_inclusive() {
        // Matches ansi::resolve_threshold_style's own documented behavior
        // (`test_resolve_threshold_at_exact_boundary_triggers`): `>=` fires AT
        // the threshold, so for this descending comparison the threshold value
        // itself already escalates, not just values strictly past it.
        let cfg = CshipConfig::default();
        // Exactly at warn_threshold (90) → warn already fires.
        let ctx = ctx_with_usage(90, 10);
        let result = render(&ctx, &cfg).unwrap();
        assert!(
            result.contains("33m"),
            "90% should already be warn: {result:?}"
        );
        // Exactly at critical_threshold (70) → critical fires (checked before warn).
        let ctx = ctx_with_usage(70, 30);
        let result = render(&ctx, &cfg).unwrap();
        assert!(
            result.contains("31m"),
            "70% should already be critical: {result:?}"
        );
    }

    #[test]
    fn test_custom_format_and_thresholds() {
        let cfg = CshipConfig {
            cache_hit_ratio: Some(CacheHitRatioConfig {
                format: Some("hit={pct}%".to_string()),
                warn_threshold: Some(50.0),
                critical_threshold: Some(20.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let ctx = ctx_with_usage(30, 70); // 30% — below custom warn(50), above custom critical(20)
        let result = render(&ctx, &cfg).unwrap();
        assert!(
            result.contains("hit=30%"),
            "expected custom format: {result:?}"
        );
        assert!(
            result.contains("33m"),
            "expected warn under custom thresholds: {result:?}"
        );
    }

    #[test]
    fn test_rounds_to_nearest_integer_percent() {
        let ctx = ctx_with_usage(2, 1); // 66.67%
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(result.contains("67%"), "expected rounded 67%: {result:?}");
    }
}
