//! Cache-freshness indicator — approximates whether Anthropic's ephemeral prompt
//! cache is still warm, using time since the transcript file was last written as
//! a proxy for "time since the last API turn."
//!
//! This is a heuristic, not a certainty: it doesn't account for subagent turns
//! (always a 5-minute TTL even inside a 1-hour-TTL session) or hard cache-busting
//! events (model/effort switch, MCP connect/disconnect, `/compact`, denying a
//! whole tool, CLI upgrade) — those bust the cache regardless of elapsed time,
//! and this module has no way to detect them.

use crate::config::CshipConfig;
use crate::context::Context;

const DEFAULT_FRESH_SYMBOL: &str = "\u{25cf}"; // ●
const DEFAULT_AGING_SYMBOL: &str = "\u{25d1}"; // ◐
const DEFAULT_COLD_SYMBOL: &str = "\u{25cb}"; // ○
const DEFAULT_FORMAT: &str = "{symbol}{elapsed}";

/// Render `$cship.cache_freshness`.
pub fn render(ctx: &Context, cfg: &CshipConfig) -> Option<String> {
    let cf_cfg = cfg.cache_freshness.as_ref();

    // Disabled → silent None
    if cf_cfg.and_then(|c| c.disabled) == Some(true) {
        return None;
    }

    let Some(transcript_path) = ctx.transcript_path.as_deref() else {
        tracing::warn!(
            "cship.cache_freshness: transcript_path absent from stdin; cannot determine freshness"
        );
        return None;
    };

    let modified = match std::fs::metadata(transcript_path).and_then(|m| m.modified()) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("cship.cache_freshness: could not read transcript mtime: {e}");
            return None;
        }
    };
    // A future mtime (clock skew, or a filesystem with coarse/odd timestamps)
    // would make `duration_since` fail; treat that as "just written" (0 elapsed)
    // rather than erroring.
    let elapsed_secs = std::time::SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default()
        .as_secs();

    let critical_threshold = cf_cfg
        .and_then(|c| c.critical_threshold)
        .unwrap_or_else(|| default_cold_threshold_secs(ctx));
    let warn_threshold = cf_cfg
        .and_then(|c| c.warn_threshold)
        .unwrap_or(critical_threshold * 0.8);

    let elapsed_f = elapsed_secs as f64;
    let style = crate::ansi::resolve_threshold_style(
        Some(elapsed_f),
        cf_cfg.and_then(|c| c.style.as_deref()).or(Some("green")),
        Some(warn_threshold),
        cf_cfg
            .and_then(|c| c.warn_style.as_deref())
            .or(Some("yellow")),
        Some(critical_threshold),
        cf_cfg
            .and_then(|c| c.critical_style.as_deref())
            .or(Some("dimmed")),
    );

    let symbol = if elapsed_f >= critical_threshold {
        cf_cfg
            .and_then(|c| c.cold_symbol.as_deref())
            .unwrap_or(DEFAULT_COLD_SYMBOL)
    } else if elapsed_f >= warn_threshold {
        cf_cfg
            .and_then(|c| c.aging_symbol.as_deref())
            .unwrap_or(DEFAULT_AGING_SYMBOL)
    } else {
        cf_cfg
            .and_then(|c| c.fresh_symbol.as_deref())
            .unwrap_or(DEFAULT_FRESH_SYMBOL)
    };

    let elapsed_str = crate::format::format_duration_ms(elapsed_secs.saturating_mul(1000));
    let fmt = cf_cfg
        .and_then(|c| c.format.as_deref())
        .unwrap_or(DEFAULT_FORMAT);
    let content = fmt
        .replace("{symbol}", symbol)
        .replace("{elapsed}", &elapsed_str);

    Some(crate::ansi::apply_style(&content, style))
}

/// Default "cold" cutoff: 1 hour if `rate_limits` was present on stdin (implies a
/// Pro/Max subscription session, which Claude Code auto-requests a 1-hour prompt-
/// cache TTL for), else 5 minutes (metered/API-billing and subagent default).
fn default_cold_threshold_secs(ctx: &Context) -> f64 {
    if ctx.rate_limits.is_some() {
        3600.0
    } else {
        300.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CacheFreshnessConfig;
    use crate::context::{RateLimitPeriod, RateLimits};
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn touch_transcript(dir: &std::path::Path, age: Duration) -> String {
        let path = dir.join("transcript.jsonl");
        fs::write(&path, "{}").unwrap();
        let stale_time = SystemTime::now() - age;
        let file = fs::File::open(&path).unwrap();
        file.set_modified(stale_time).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn sample_rate_limits() -> RateLimits {
        RateLimits {
            five_hour: Some(RateLimitPeriod {
                used_percentage: Some(10.0),
                resets_at: Some(9_999_999_999),
            }),
            seven_day: None,
        }
    }

    #[test]
    fn test_disabled_returns_none() {
        let cfg = CshipConfig {
            cache_freshness: Some(CacheFreshnessConfig {
                disabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let ctx = Context::default();
        assert_eq!(render(&ctx, &cfg), None);
    }

    #[test]
    fn test_missing_transcript_path_returns_none() {
        let ctx = Context {
            transcript_path: None,
            ..Default::default()
        };
        assert_eq!(render(&ctx, &CshipConfig::default()), None);
    }

    #[test]
    fn test_nonexistent_transcript_file_returns_none() {
        let ctx = Context {
            transcript_path: Some("/nonexistent/path/transcript.jsonl".to_string()),
            ..Default::default()
        };
        assert_eq!(render(&ctx, &CshipConfig::default()), None);
    }

    #[test]
    fn test_fresh_transcript_uses_fresh_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let path = touch_transcript(dir.path(), Duration::from_secs(5));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains(DEFAULT_FRESH_SYMBOL),
            "expected fresh glyph: {result:?}"
        );
    }

    #[test]
    fn test_aging_transcript_uses_aging_symbol() {
        let dir = tempfile::tempdir().unwrap();
        // rate_limits present → default cold cutoff 3600s, aging starts at 2880s (80%)
        let path = touch_transcript(dir.path(), Duration::from_secs(3000));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains(DEFAULT_AGING_SYMBOL),
            "expected aging glyph: {result:?}"
        );
    }

    #[test]
    fn test_cold_transcript_uses_cold_symbol() {
        let dir = tempfile::tempdir().unwrap();
        let path = touch_transcript(dir.path(), Duration::from_secs(4000));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains(DEFAULT_COLD_SYMBOL),
            "expected cold glyph: {result:?}"
        );
    }

    #[test]
    fn test_no_rate_limits_uses_five_minute_default_threshold() {
        let dir = tempfile::tempdir().unwrap();
        // 6 minutes elapsed, no rate_limits → default cold cutoff is 300s (5min) → cold
        let path = touch_transcript(dir.path(), Duration::from_secs(360));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: None,
            ..Default::default()
        };
        let result = render(&ctx, &CshipConfig::default()).unwrap();
        assert!(
            result.contains(DEFAULT_COLD_SYMBOL),
            "expected cold glyph under the 5-minute metered-billing default: {result:?}"
        );
    }

    #[test]
    fn test_custom_critical_threshold_overrides_heuristic() {
        let dir = tempfile::tempdir().unwrap();
        // 10 minutes elapsed, rate_limits present (would default to 1h fresh window),
        // but an explicit 60s critical_threshold should still classify this as cold.
        let path = touch_transcript(dir.path(), Duration::from_secs(600));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        let cfg = CshipConfig {
            cache_freshness: Some(CacheFreshnessConfig {
                critical_threshold: Some(60.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let result = render(&ctx, &cfg).unwrap();
        assert!(
            result.contains(DEFAULT_COLD_SYMBOL),
            "expected explicit critical_threshold to override the heuristic: {result:?}"
        );
    }

    #[test]
    fn test_custom_symbols_and_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = touch_transcript(dir.path(), Duration::from_secs(5));
        let ctx = Context {
            transcript_path: Some(path),
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        let cfg = CshipConfig {
            cache_freshness: Some(CacheFreshnessConfig {
                fresh_symbol: Some("warm".to_string()),
                format: Some("cache: {symbol} ({elapsed})".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let result = render(&ctx, &cfg).unwrap();
        assert!(
            result.contains("cache: warm ("),
            "expected custom format: {result:?}"
        );
    }

    #[test]
    fn test_default_cold_threshold_secs_with_rate_limits() {
        let ctx = Context {
            rate_limits: Some(sample_rate_limits()),
            ..Default::default()
        };
        assert_eq!(default_cold_threshold_secs(&ctx), 3600.0);
    }

    #[test]
    fn test_default_cold_threshold_secs_without_rate_limits() {
        let ctx = Context::default();
        assert_eq!(default_cold_threshold_secs(&ctx), 300.0);
    }
}
