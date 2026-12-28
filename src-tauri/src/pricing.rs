//! Per-model cost tables and cost computations.
//!
//! All rates are USD per **1 million tokens**, taken from each provider's
//! public pricing page. Edit this file in one place when prices change —
//! the scanners delegate every cost calculation here.
//!
//! Pricing source-of-truth links (verify before bumping rates):
//! - Anthropic:  <https://www.anthropic.com/pricing>
//! - OpenAI:     <https://developers.openai.com/api/docs/pricing>
//! - Google AI:  <https://ai.google.dev/gemini-api/docs/pricing>
//!
//! Rates last reviewed: **2026-12-28**. Prices reflect the standard / ≤200K-context
//! tier; long-context surcharges are not tracked because we don't capture
//! context size from local logs.
//!
//! ### Conventions
//!
//! - Claude rate tuple: `(input, cache_read, cache_write, output)`
//! - Codex rate tuple:  `(input, cached_input, output)`
//! - Antigravity rate tuple: `(input, cached_input, output)`
//!
//! The Claude and Antigravity tables normalize `.` to `-` before matching, so
//! `opus-4.5` and `opus-4-5` resolve identically. The Codex table matches
//! OpenAI's dotted ids (`gpt-5.3`) as-is: dashing them would make dated
//! snapshots like `gpt-5-2025-08-07` collide with `gpt-5-2`.
//!
//! ### Adding a new model
//!
//! 1. Add a row to the matching table (Claude / Codex / Antigravity) and its id
//!    to the matching `*_LISTED` array. Ids missing from that array still get a
//!    family-tier guess where possible, but the UI marks them as estimated.
//! 2. Confirm `normalize_*_model` in `usage_scanners.rs` preserves enough of the
//!    id for the table to match it — those helpers strip vendor prefixes and
//!    snapshot dates but deliberately keep version digits.
//! 3. Update the model picker in any UI that shows per-model breakdowns.

use serde::{Deserialize, Serialize};

use crate::usage::models::ProviderId;

// ─────────────────────────────────────────────────────────────────────────────
// Anthropic — Claude
// ─────────────────────────────────────────────────────────────────────────────

/// Per-1M-token rates for Claude models, in USD.
///
/// Returned tuple: `(input, cache_read, cache_write, output)`.
///
/// Anthropic's convention is a 5-minute cache write at 1.25× input and a cache
/// read at 0.1× input. Newer models read cheaper: 0.05× on Opus / Sonnet 5.5+
/// and 0.025× on Fable / Mythos 5.1+. The tuple's cache-write rate is the
/// 5-minute one; [`claude_1h_write_surcharge_usd`] adds the rest for 1-hour writes.
///
/// Tiers (Dec 2026):
/// - Fable / Mythos 5.2              →  $8 / $40 (cache read $0.20)
/// - Fable / Mythos 5.1              →  $10 / $50 (cache read $0.25)
/// - Fable / Mythos 5                →  $10 / $50
/// - Opus 5.5 / 5.6                  →  $4 / $20 (cache read $0.20)
/// - Opus 4.5 / 4.6 / 4.7 / 4.8 / 5  →  $5 / $25
/// - Opus 4 / 4.1 / 3 (legacy)       →  $15 / $75
/// - Sonnet 5.5 / 5.6                →  $2 / $10 (cache read $0.10)
/// - Sonnet 5                        →  $2 / $10
/// - Sonnet 3.5 / 3.7 / 4 / 4.5 / 4.6 → $3 / $15
/// - Haiku 5.5              →  $0.10 / $0.50 (≤100K prompt tier)
/// - Haiku 4.5              →  $1    / $5
/// - Haiku 3.5              →  $0.80 / $4
/// - Haiku 3                →  $0.25 / $1.25
///
/// A version newer than this table gets its family's newest tier. Unrecognized
/// families return `None` so cost stays at $0 rather than being
/// silently attributed to the wrong tier.
pub fn claude_rates(model: &str) -> Option<(f64, f64, f64, f64)> {
    let m = model.to_ascii_lowercase().replace('.', "-");

    // Rate constants, named so the ordering below reads as policy rather than
    // as a wall of magic numbers.
    const FABLE_NEWEST: (f64, f64, f64, f64) = (8.00, 0.20, 10.00, 40.00);
    const FABLE_5_1: (f64, f64, f64, f64) = (10.00, 0.25, 12.50, 50.00);
    const FABLE: (f64, f64, f64, f64) = (10.00, 1.00, 12.50, 50.00);
    const OPUS_NEWEST: (f64, f64, f64, f64) = (4.00, 0.20, 5.00, 20.00);
    const OPUS_CURRENT: (f64, f64, f64, f64) = (5.00, 0.50, 6.25, 25.00);
    const OPUS_LEGACY: (f64, f64, f64, f64) = (15.00, 1.50, 18.75, 75.00);
    const SONNET_NEWEST: (f64, f64, f64, f64) = (2.00, 0.10, 2.50, 10.00);
    const SONNET_5: (f64, f64, f64, f64) = (2.00, 0.20, 2.50, 10.00);
    const SONNET_LEGACY: (f64, f64, f64, f64) = (3.00, 0.30, 3.75, 15.00);
    const HAIKU_5_5: (f64, f64, f64, f64) = (0.10, 0.01, 0.125, 0.50);
    const HAIKU_CURRENT: (f64, f64, f64, f64) = (1.00, 0.10, 1.25, 5.00);
    const HAIKU_3_5: (f64, f64, f64, f64) = (0.80, 0.08, 1.00, 4.00);
    const HAIKU_3: (f64, f64, f64, f64) = (0.25, 0.03, 0.30, 1.25);

    // Fable / Mythos share a tier and a price.
    if m.contains("fable") || m.contains("mythos") {
        if m.contains("5-1") {
            return Some(FABLE_5_1);
        }
        if m.ends_with("-5") || m.ends_with("preview") {
            return Some(FABLE);
        }
        return Some(FABLE_NEWEST);
    }

    // Claude 3.x used a `claude-3-<size>` / `claude-3-5-<size>` id shape, which
    // the 4.x-era branches below would misread. Handle that era first.
    if m.starts_with("claude-3") {
        if m.contains("opus") {
            return Some(OPUS_LEGACY);
        }
        if m.contains("sonnet") {
            return Some(SONNET_LEGACY);
        }
        if m.contains("3-5-haiku") {
            return Some(HAIKU_3_5);
        }
        if m.contains("haiku") {
            return Some(HAIKU_3);
        }
        return None;
    }

    if m.contains("opus") {
        // Opus 4.0 / 4.1 predate the November 2025 price cut and still bill at
        // $15/$75. 4.5 through 5 are $5/$25; 5.5 cut that to $4/$20.
        if m.contains("opus-4-0") || m.contains("opus-4-1") || m.ends_with("opus-4") {
            return Some(OPUS_LEGACY);
        }
        if m.contains("opus-4-") || m.ends_with("opus-5") {
            return Some(OPUS_CURRENT);
        }
        return Some(OPUS_NEWEST);
    }

    if m.contains("sonnet") {
        // Sonnet 5 dropped to $2/$10; every earlier Sonnet stayed at $3/$15.
        if m.contains("sonnet-4-0")
            || m.contains("sonnet-4-5")
            || m.contains("sonnet-4-6")
            || m.ends_with("sonnet-4")
        {
            return Some(SONNET_LEGACY);
        }
        if m.ends_with("sonnet-5") {
            return Some(SONNET_5);
        }
        return Some(SONNET_NEWEST);
    }

    if m.contains("haiku") {
        // Haiku 5.5 is $0.10/$0.50 for prompts ≤100K tokens (5× above that;
        // we can't see prompt size per request, so the short tier is used).
        if m.contains("haiku-5-5") {
            return Some(HAIKU_5_5);
        }
        // Most specific first: "haiku-3-5" also contains "haiku-3".
        if m.contains("haiku-3-5") {
            return Some(HAIKU_3_5);
        }
        if m.contains("haiku-3") {
            return Some(HAIKU_3);
        }
        return Some(HAIKU_CURRENT);
    }

    None
}

/// Compute Claude usage cost in USD given the four token streams.
pub fn claude_cost_usd(
    model: &str,
    input: u64,
    cache_read: u64,
    cache_create: u64,
    output: u64,
) -> f64 {
    let Some((in_per_m, read_per_m, create_per_m, out_per_m)) = claude_rates(model) else {
        return 0.0;
    };
    per_million(input, in_per_m)
        + per_million(cache_read, read_per_m)
        + per_million(cache_create, create_per_m)
        + per_million(output, out_per_m)
}

/// Extra cost of cache writes kept for an hour. They bill at 2× input, while
/// [`claude_cost_usd`] prices every write at the 5-minute rate.
pub fn claude_1h_write_surcharge_usd(model: &str, cache_create_1h: u64) -> f64 {
    claude_rates(model)
        .map(|(input, _, write, _)| per_million(cache_create_1h, 2.0 * input - write))
        .unwrap_or(0.0)
}

// ─────────────────────────────────────────────────────────────────────────────
// OpenAI — Codex / GPT-6 / GPT-5.x / GPT-4.1 / o-series
// ─────────────────────────────────────────────────────────────────────────────

/// Per-1M-token rates for OpenAI models, in USD.
///
/// Returned tuple: `(input, cached_input, output)`.
///
/// Tiers (Dec 2026, OpenAI public list, ≤272K-context tier):
/// - gpt-6.2 / 6.3-astra → $8.00 / $0.40 / $40.00
/// - gpt-6-astra    →  $10.00 / $1.00  / $50.00
/// - gpt-6.1 / 6.2-sol → $2.00 / $0.10 / $10.00
/// - gpt-6-sol      →  $2.00  / $0.20  / $10.00
/// - gpt-6.1-terra  →  $1.00  / $0.05  / $5.00
/// - gpt-6-luna     →  $0.10  / $0.01  / $0.50
/// - gpt-6.2-cyber  →  $40.00 / $2.00  / $200.00
/// - gpt-6-cyber    →  $20.00 / $2.00  / $100.00
/// - gpt-5.6-sol    →  $5.00  / $0.50  / $30.00
/// - gpt-5.5 / 5.6-cyber → $12.50 / $1.25 / $75.00
/// - gpt-5.6-terra  →  $2.00  / $0.20  / $12.00
/// - gpt-5.6-luna   →  $0.20  / $0.02  / $1.20
/// - gpt-5.5-pro    →  $30.00 / $3.00  / $180.00
/// - gpt-5.5        →  $5.00  / $0.50  / $30.00
/// - gpt-5.4-pro    →  $30.00 / $3.00  / $180.00
/// - gpt-5.4        →  $2.50  / $0.25  / $15.00
/// - gpt-5.4-mini   →  $0.75  / $0.075 / $4.50
/// - gpt-5.4-nano   →  $0.20  / $0.02  / $1.25
/// - gpt-5.3-codex  →  $1.75  / $0.175 / $14.00
/// - gpt-5.2-pro    →  $21.00 / $2.10  / $168.00
/// - gpt-5.2        →  $1.75  / $0.175 / $14.00
/// - gpt-5.1 / gpt-5 →  $1.25 / $0.125 / $10.00
/// - gpt-5-mini     →  $0.25  / $0.025 / $2.00
/// - gpt-5-nano     →  $0.05  / $0.005 / $0.40
/// - gpt-4.1        →  $2.00  / $0.50  / $8.00
/// - gpt-4.1-mini   →  $0.40  / $0.10  / $1.60
/// - gpt-4.1-nano   →  $0.10  / $0.025 / $0.40
/// - o3             →  $2.00  / $0.50  / $8.00
/// - o3-mini        →  $1.10  / $0.55  / $4.40
/// - o4-mini        →  $1.10  / $0.275 / $4.40
///
/// OpenAI publishes no cached-input rate for the `-pro` models; we assume the
/// house-standard 0.1× so a cached prompt isn't billed at full price.
pub fn codex_rates(model: &str) -> Option<(f64, f64, f64)> {
    let m = model.to_ascii_lowercase();

    // GPT-6.x variants are named; point releases newer than the first are cheaper.
    if m.contains("gpt-6") {
        let first = m.contains("gpt-6-");
        return Some(if m.contains("cyber") {
            if first {
                (20.00, 2.00, 100.00)
            } else {
                (40.00, 2.00, 200.00)
            }
        } else if m.contains("luna") {
            (0.10, 0.01, 0.50)
        } else if m.contains("terra") {
            (1.00, 0.05, 5.00)
        } else if m.contains("sol") {
            (2.00, if first { 0.20 } else { 0.10 }, 10.00)
        } else if first || m.ends_with("gpt-6") {
            (10.00, 1.00, 50.00)
        } else {
            (8.00, 0.40, 40.00)
        });
    }

    // GPT-5.4 has its own mini / nano prices, so match it before the generic ones.
    if m.contains("gpt-5.4") {
        return Some(if m.contains("nano") {
            (0.20, 0.02, 1.25)
        } else if m.contains("mini") {
            (0.75, 0.075, 4.50)
        } else if m.contains("pro") {
            (30.00, 3.00, 180.00)
        } else {
            (2.50, 0.25, 15.00)
        });
    }

    // Mini / nano variants of any GPT-5.x release (e.g. gpt-5.1-codex-mini)
    // bill at the small-model tiers. Check them before the per-release
    // branches below, or they'd be billed at the full model's rate.
    if m.contains("gpt-5") && m.contains("nano") {
        return Some((0.05, 0.005, 0.40));
    }
    if m.contains("gpt-5") && m.contains("mini") {
        return Some((0.25, 0.025, 2.00));
    }

    if (m.contains("gpt-5.5") || m.contains("gpt-5.6")) && m.contains("cyber") {
        return Some((12.50, 1.25, 75.00));
    }

    // GPT-5.6 variants are named, not sized — match the name.
    if m.contains("gpt-5.6") {
        if m.contains("sol") {
            return Some((5.00, 0.50, 30.00));
        }
        if m.contains("terra") {
            return Some((2.00, 0.20, 12.00));
        }
        if m.contains("luna") {
            return Some((0.20, 0.02, 1.20));
        }
    }

    if m.contains("gpt-5.5") {
        if m.contains("pro") {
            return Some((30.00, 3.00, 180.00));
        }
        return Some((5.00, 0.50, 30.00));
    }

    // gpt-5.3-codex is the current Codex CLI default.
    if m.contains("gpt-5.3") {
        return Some((1.75, 0.175, 14.00));
    }

    if m.contains("gpt-5.2") {
        if m.contains("pro") {
            return Some((21.00, 2.10, 168.00));
        }
        return Some((1.75, 0.175, 14.00));
    }

    if m.contains("gpt-5.1") {
        return Some((1.25, 0.125, 10.00));
    }

    // GPT-5 family (mini / nano handled above).
    if m.contains("gpt-5") {
        // Includes gpt-5-codex, which bills at plain GPT-5 rates.
        return Some((1.25, 0.125, 10.00));
    }

    // GPT-4.1 family.
    if m.contains("gpt-4.1") && m.contains("nano") {
        return Some((0.10, 0.025, 0.40));
    }
    if m.contains("gpt-4.1") && m.contains("mini") {
        return Some((0.40, 0.10, 1.60));
    }
    if m.contains("gpt-4.1") {
        return Some((2.00, 0.50, 8.00));
    }

    // Reasoning (o-series). Order matters — match "o4-mini" / "o3-mini"
    // before "o4" / "o3".
    if m.contains("o4-mini") {
        return Some((1.10, 0.275, 4.40));
    }
    if m.contains("o3-mini") {
        return Some((1.10, 0.55, 4.40));
    }
    if m.contains("o3") {
        return Some((2.00, 0.50, 8.00));
    }

    None
}

/// Compute Codex/OpenAI cost in USD. `cached_input` is subtracted from
/// `input` so the rate-discounted portion is billed correctly.
pub fn codex_cost_usd(model: &str, input: u64, cached_input: u64, output: u64) -> f64 {
    let Some((in_per_m, cached_per_m, out_per_m)) = codex_rates(model) else {
        return 0.0;
    };
    let non_cached = input.saturating_sub(cached_input);
    per_million(non_cached, in_per_m)
        + per_million(cached_input, cached_per_m)
        + per_million(output, out_per_m)
}

// ─────────────────────────────────────────────────────────────────────────────
// Google — Antigravity
// ─────────────────────────────────────────────────────────────────────────────

/// Per-1M-token rates for Antigravity models, in USD.
///
/// Returned tuple: `(input, cached_input, output)`. `day` is the usage date
/// (`YYYY-MM-DD`), because some rates change on a published date.
///
/// Tiers (Dec 2026, ≤200K-context tier):
/// - 4 Carbon               →  $4.00  / $0.20   / $20.00
/// - 4 Argon (retired → Carbon) → $4.00 / $0.20 / $20.00 ($2.00 / $0.10 / $10.00 before 2026-12-01)
/// - 4 Neon                 →  $3.00  / $0.15   / $15.00
/// - 4 Hydrogen / Helium    →  $1.50  / $0.075  / $7.50
/// - 3.6 / 3.7 / 3.8 Flash  →  $0.75  / $0.075  / $3.75, doubling 2027-01-01
/// - 3 Flash                →  $0.50  / $0.05   / $3.00
/// - 3.5 Flash              →  $1.50  / $0.15   / $9.00
/// - 3.5 Flash-Lite         →  $0.30  / $0.03   / $2.50
/// - 3.1 Pro                →  $2.00  / $0.20   / $12.00
/// - 3.1 Flash-Lite         →  $0.25  / $0.025  / $1.50
/// - 2.5 Pro                →  $1.25  / $0.125  / $10.00
/// - 2.5 Flash              →  $0.30  / $0.03   / $2.50
/// - 2.5 Flash-Lite         →  $0.10  / $0.01   / $0.40
/// - 2.0 Flash              →  $0.10  / $0.01   / $0.40
/// - 2.0 Flash-Lite         →  $0.075 / $0.0075 / $0.30
/// - 1.5 Pro                →  $1.25  / $0.125  / $5.00
/// - 1.5 Flash              →  $0.075 / $0.0075 / $0.30
///
/// Unknown models fall back to the current Flash tier so we don't silently
/// undercount usage for newly-released models.
pub fn antigravity_rates(model: &str, day: &str) -> (f64, f64, f64) {
    let m = model.to_ascii_lowercase().replace('.', "-");

    // Google doubles the 3.6–3.8 Flash rates on 2027-01-01.
    let flash_current = if day >= "2027-01-01" {
        (1.50, 0.15, 7.50)
    } else {
        (0.75, 0.075, 3.75)
    };
    const PRO_CURRENT: (f64, f64, f64) = (2.00, 0.20, 12.00);

    // 4.x family: named, not sized.
    if m.contains("carbon") {
        return (4.00, 0.20, 20.00);
    }
    // 4 Argon moved from its $2/$10 intro rate to Carbon's $4/$20 on 2026-12-01
    // (and retired onto Carbon on 2026-12-15). Match "4-argon" specifically so
    // hypothetical future generations like "5-argon" stay estimated.
    if m.contains("4-argon") {
        return if day >= "2026-12-01" {
            (4.00, 0.20, 20.00)
        } else {
            (2.00, 0.10, 10.00)
        };
    }
    if m.contains("neon") {
        return (3.00, 0.15, 15.00);
    }
    if m.contains("hydrogen") || m.contains("helium") {
        return (1.50, 0.075, 7.50);
    }

    // 3.x family (Antigravity era). Versioned rows first, then the generic
    // Pro/Flash catch-alls so an unreleased 3.9 still lands on the right tier.
    if m.contains("3-8") && m.contains("flash") {
        return flash_current;
    }
    if m.contains("3-7") && m.contains("flash") {
        return flash_current;
    }
    if m.contains("3-6") && m.contains("flash") {
        return flash_current;
    }
    // "flash-lite" must precede "flash" — it contains it.
    if m.contains("3-5") && m.contains("flash-lite") {
        return (0.30, 0.03, 2.50);
    }
    if m.contains("3-5") && m.contains("flash") {
        return (1.50, 0.15, 9.00);
    }
    if m.contains("3-1") && m.contains("flash-lite") {
        return (0.25, 0.025, 1.50);
    }
    if m.contains("3-1") && m.contains("pro") {
        return PRO_CURRENT;
    }
    if m.contains("3-flash") && !m.contains("lite") {
        return (0.50, 0.05, 3.00);
    }
    if m.contains("pro") && m.contains("-3") {
        return PRO_CURRENT;
    }
    if m.contains("flash") && m.contains("-3") {
        return flash_current;
    }

    // 2.5 family.
    if m.contains("2-5") && m.contains("pro") {
        return (1.25, 0.125, 10.00);
    }
    if m.contains("2-5") && m.contains("flash-lite") {
        return (0.10, 0.01, 0.40);
    }
    if m.contains("2-5") && m.contains("flash") {
        return (0.30, 0.03, 2.50);
    }

    // 2.0 family.
    if m.contains("2-0") && m.contains("flash-lite") {
        return (0.075, 0.0075, 0.30);
    }
    if m.contains("2-0") && m.contains("flash") {
        return (0.10, 0.01, 0.40);
    }

    // 1.5 family.
    if m.contains("1-5") && m.contains("pro") {
        return (1.25, 0.125, 5.00);
    }
    if m.contains("1-5") && m.contains("flash") {
        return (0.075, 0.0075, 0.30);
    }

    // Unknown / unspecified — use the current Flash tier rather than $0 so cost
    // estimates remain non-zero for novel model strings.
    flash_current
}

/// Compute Antigravity cost in USD, billing the cached portion at the model's
/// published cached-input rate.
pub fn antigravity_cost_usd(model: &str, day: &str, input: u64, cached: u64, output: u64) -> f64 {
    let (in_per_m, cached_per_m, out_per_m) = antigravity_rates(model, day);
    let non_cached = input.saturating_sub(cached);
    per_million(non_cached, in_per_m)
        + per_million(cached, cached_per_m)
        + per_million(output, out_per_m)
}

// ─────────────────────────────────────────────────────────────────────────────
// New-model detection
// ─────────────────────────────────────────────────────────────────────────────

const CLAUDE_LISTED: &[&str] = &[
    "fable-5",
    "fable-5-1",
    "fable-5-2",
    "mythos-5",
    "mythos-5-1",
    "mythos-5-2",
    "opus-4",
    "opus-4-0",
    "opus-4-1",
    "opus-4-5",
    "opus-4-6",
    "opus-4-7",
    "opus-4-8",
    "opus-5",
    "opus-5-5",
    "opus-5-6",
    "sonnet-4",
    "sonnet-4-0",
    "sonnet-4-5",
    "sonnet-4-6",
    "sonnet-5",
    "sonnet-5-5",
    "sonnet-5-6",
    "haiku-4-5",
    "haiku-5-5",
    "3-opus",
    "3-sonnet",
    "3-5-sonnet",
    "3-7-sonnet",
    "3-haiku",
    "3-5-haiku",
];

const CODEX_LISTED: &[&str] = &[
    "gpt-6-astra",
    "gpt-6.2-astra",
    "gpt-6.3-astra",
    "gpt-6-sol",
    "gpt-6.1-sol",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
    "gpt-6-luna",
    "gpt-6-cyber",
    "gpt-6.2-cyber",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.6-cyber",
    "gpt-5.5",
    "gpt-5.5-pro",
    "gpt-5.4",
    "gpt-5.4-pro",
    "gpt-5.4-mini",
    "gpt-5.4-nano",
    "gpt-5.3-codex",
    "gpt-5.2",
    "gpt-5.2-codex",
    "gpt-5.2-pro",
    "gpt-5.1",
    "gpt-5.1-codex",
    "gpt-5.1-codex-mini",
    "gpt-5",
    "gpt-5-codex",
    "gpt-5-mini",
    "gpt-5-nano",
    "gpt-4.1",
    "gpt-4.1-mini",
    "gpt-4.1-nano",
    "o3",
    "o3-mini",
    "o4-mini",
];

const ANTIGRAVITY_LISTED: &[&str] = &[
    "4-carbon",
    "4-argon",
    "4-neon",
    "4-hydrogen",
    "helium",
    "3-8-flash",
    "3-7-flash",
    "3-6-flash",
    "3-5-flash",
    "3-5-flash-lite",
    "3-1-pro",
    "3-1-flash-lite",
    "3-flash",
    "2-5-pro",
    "2-5-flash",
    "2-5-flash-lite",
    "2-0-flash",
    "2-0-flash-lite",
    "1-5-pro",
    "1-5-flash",
];

/// How a model's cost was arrived at, so the UI can flag models newer than the
/// tables instead of showing a guess as fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceStatus {
    /// The exact model id is in the rate tables.
    #[default]
    Listed,
    /// Not in the tables; priced at its family's nearest tier.
    Estimated,
    /// No rate at all; its cost shows as $0.
    Unpriced,
}

pub fn price_status(provider: ProviderId, model: &str) -> PriceStatus {
    let m = model.to_ascii_lowercase();
    let (listed, priced) = match provider {
        ProviderId::Claude => {
            let id = m.replace('.', "-");
            let id = id.strip_prefix("claude-").unwrap_or(&id);
            (CLAUDE_LISTED.contains(&id), claude_rates(model).is_some())
        }
        ProviderId::Codex => (
            // Dated snapshots (`gpt-5-2025-08-07`) bill like their base id.
            CODEX_LISTED.iter().any(|id| {
                m.strip_prefix(id)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with("-20"))
            }),
            codex_rates(model).is_some(),
        ),
        ProviderId::Antigravity => {
            let id = m.replace('.', "-");
            let id = id
                .strip_prefix("antigravity-")
                .or_else(|| id.strip_prefix("gemini-"))
                .unwrap_or(&id);
            let id = id.strip_suffix("-customtools").unwrap_or(id);
            let id = id.strip_suffix("-preview").unwrap_or(id);
            // `agy models` appends reasoning-effort tiers (`gemini-helium-high`,
            // `gemini-4-hydrogen-xhigh`, etc.) to the base model id.
            let id = ["-xhigh", "-high", "-medium", "-low", "-max"]
                .iter()
                .find_map(|suffix| id.strip_suffix(suffix))
                .unwrap_or(id);
            (ANTIGRAVITY_LISTED.contains(&id), true)
        }
    };
    match (listed, priced) {
        (true, _) => PriceStatus::Listed,
        (false, true) => PriceStatus::Estimated,
        (false, false) => PriceStatus::Unpriced,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// What prompt caching saved: `cache_read_tokens` billed at the full input
/// rate minus what they actually cost at the cache-read rate. 0 for models
/// with no known rates.
pub fn cache_savings_usd(
    provider: ProviderId,
    model: &str,
    day: &str,
    cache_read_tokens: u64,
) -> f64 {
    cache_rates(provider, model, day)
        .map(|(input, read, _)| per_million(cache_read_tokens, (input - read).max(0.0)))
        .unwrap_or(0.0)
}

/// `(input, cache_read, cache_write)` per 1M tokens. Only Claude charges a
/// premium to write the cache; Codex and Antigravity bill a miss at the plain
/// input rate, so their write rate is the input rate. `None` for unknown ids.
pub fn cache_rates(provider: ProviderId, model: &str, day: &str) -> Option<(f64, f64, f64)> {
    match provider {
        ProviderId::Claude => {
            claude_rates(model).map(|(input, read, write, _)| (input, read, write))
        }
        ProviderId::Codex => codex_rates(model).map(|(input, cached, _)| (input, cached, input)),
        ProviderId::Antigravity => {
            let (input, cached, _) = antigravity_rates(model, day);
            Some((input, cached, input))
        }
    }
}

/// Lowest cache hit rate at which caching is cheaper than not caching, taking
/// every miss as a cache write: `input ≥ h·read + (1−h)·write`. 0 when writes
/// carry no premium (caching always wins).
pub fn cache_break_even_ratio(input: f64, read: f64, write: f64) -> f64 {
    if write <= input || write <= read {
        return 0.0;
    }
    ((write - input) / (write - read)).clamp(0.0, 1.0)
}

/// Convert a token count + per-million rate into a USD amount.
///
/// Centralizing this keeps the unit conversion (and any future numerical
/// guards) in exactly one spot.
#[inline]
fn per_million(tokens: u64, usd_per_1m: f64) -> f64 {
    (tokens as f64 / 1_000_000.0) * usd_per_1m
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = 1_000_000;
    const DAY: &str = "2026-12-26";

    #[test]
    fn claude_current_opus_uses_reduced_rates() {
        // Opus 4.5+ dropped to $5/$25 — the old $15/$75 table overcharged 3×.
        let cost = claude_cost_usd("claude-opus-4-7", M, 0, 0, M);
        assert!((cost - 30.0).abs() < 0.0001);
    }

    #[test]
    fn claude_5_5_models_use_their_own_rates() {
        assert_eq!(
            claude_rates("claude-opus-5-5"),
            Some((4.00, 0.20, 5.00, 20.00))
        );
        assert_eq!(
            claude_rates("claude-haiku-5-5"),
            Some((0.10, 0.01, 0.125, 0.50))
        );
        assert_eq!(
            claude_rates("claude-opus-5"),
            Some((5.00, 0.50, 6.25, 25.00))
        );
    }

    #[test]
    fn claude_december_2026_rates() {
        assert_eq!(
            claude_rates("claude-opus-5-6"),
            Some((4.00, 0.20, 5.00, 20.00))
        );
        assert_eq!(
            claude_rates("claude-fable-5-2"),
            Some((8.00, 0.20, 10.00, 40.00))
        );
        assert_eq!(
            claude_rates("claude-sonnet-5-6"),
            Some((2.00, 0.10, 2.50, 10.00))
        );
        assert_eq!(
            claude_rates("claude-sonnet-5"),
            Some((2.00, 0.20, 2.50, 10.00))
        );
        assert_eq!(
            claude_rates("claude-opus-4-8"),
            Some((5.00, 0.50, 6.25, 25.00))
        );
    }

    #[test]
    fn codex_december_2026_rates() {
        assert_eq!(codex_rates("gpt-6.3-astra"), Some((8.00, 0.40, 40.00)));
        assert_eq!(codex_rates("gpt-6.2-sol"), Some((2.00, 0.10, 10.00)));
        assert_eq!(codex_rates("gpt-6.1-terra"), Some((1.00, 0.05, 5.00)));
        assert_eq!(codex_rates("gpt-5.6-sol"), Some((5.00, 0.50, 30.00)));
        assert_eq!(codex_rates("gpt-5.4"), Some((2.50, 0.25, 15.00)));
        assert_eq!(codex_rates("gpt-5.4-mini"), Some((0.75, 0.075, 4.50)));
    }

    #[test]
    fn antigravity_flash_price_follows_usage_date() {
        let rate = |day| antigravity_rates("antigravity-3.8-flash", day);
        assert_eq!(rate("2026-12-31"), (0.75, 0.075, 3.75));
        assert_eq!(rate("2027-01-01"), (1.50, 0.15, 7.50));
        assert_eq!(
            antigravity_rates("antigravity-3-flash-preview", "2027-01-01"),
            (0.50, 0.05, 3.00)
        );
        assert_eq!(
            antigravity_rates("antigravity-4-neon", DAY),
            (3.00, 0.15, 15.00)
        );
        assert_eq!(
            antigravity_rates("gemini-4-argon", "2026-11-30"),
            (2.00, 0.10, 10.00)
        );
        assert_eq!(
            antigravity_rates("gemini-4-argon", "2026-12-01"),
            (4.00, 0.20, 20.00)
        );
        assert_eq!(
            antigravity_rates("gemini-helium-high", DAY),
            (1.50, 0.075, 7.50)
        );
        assert_eq!(
            antigravity_rates("gemini-4-hydrogen-xhigh", DAY),
            (1.50, 0.075, 7.50)
        );
    }

    #[test]
    fn one_hour_cache_writes_bill_at_twice_input() {
        // Opus 5.5: $4 input, $5 for a 5-minute write, $8 for a 1-hour write.
        let cost = claude_cost_usd("claude-opus-5-5", 0, 0, M, 0)
            + claude_1h_write_surcharge_usd("claude-opus-5-5", M);
        assert!((cost - 8.0).abs() < 1e-9);
        assert_eq!(claude_1h_write_surcharge_usd("unknown-model", M), 0.0);
    }

    #[test]
    fn new_models_are_flagged() {
        use PriceStatus::*;
        for (provider, model, want) in [
            (ProviderId::Claude, "claude-opus-5-6", Listed),
            (ProviderId::Claude, "claude-3-5-haiku", Listed),
            (ProviderId::Claude, "claude-opus-6", Estimated),
            (ProviderId::Claude, "claude-brandnew-1", Unpriced),
            (ProviderId::Codex, "gpt-6.1-sol", Listed),
            (ProviderId::Codex, "gpt-5-2025-08-07", Listed),
            (ProviderId::Codex, "gpt-6.4-sol", Estimated),
            (ProviderId::Codex, "gpt-7", Unpriced),
            (
                ProviderId::Antigravity,
                "antigravity-3.1-pro-preview",
                Listed,
            ),
            (ProviderId::Antigravity, "antigravity-3.7-flash", Listed),
            (ProviderId::Antigravity, "antigravity-4-argon", Listed),
            (ProviderId::Antigravity, "gemini-helium-high", Listed),
            (
                ProviderId::Antigravity,
                "antigravity-4-hydrogen-xhigh",
                Listed,
            ),
            (ProviderId::Antigravity, "antigravity-5-argon", Estimated),
        ] {
            assert_eq!(price_status(provider, model), want, "{model}");
        }
    }

    #[test]
    fn every_listed_model_has_a_rate() {
        for id in CLAUDE_LISTED {
            assert!(claude_rates(&format!("claude-{id}")).is_some(), "{id}");
        }
        for id in CODEX_LISTED {
            assert!(codex_rates(id).is_some(), "{id}");
        }
    }

    #[test]
    fn codex_gpt6_tiers_are_distinct() {
        assert_eq!(codex_rates("gpt-6.1-sol"), Some((2.00, 0.10, 10.00)));
        assert_eq!(codex_rates("gpt-6-sol"), Some((2.00, 0.20, 10.00)));
        assert_eq!(codex_rates("gpt-6-luna"), Some((0.10, 0.01, 0.50)));
        assert_eq!(codex_rates("gpt-6-astra"), Some((10.00, 1.00, 50.00)));
    }

    #[test]
    fn claude_legacy_opus_keeps_premium_rates() {
        // Opus 4.0 / 4.1 predate the price cut.
        let cost = claude_cost_usd("claude-opus-4-1", M, 0, 0, M);
        assert!((cost - 90.0).abs() < 0.0001);
        let bare_four = claude_cost_usd("claude-opus-4", M, 0, 0, M);
        assert!((bare_four - 90.0).abs() < 0.0001);
    }

    #[test]
    fn claude_sonnet_tiers_split_at_five() {
        // Sonnet 5 is $2/$10; Sonnet 4.6 and earlier stayed at $3/$15.
        let five = claude_cost_usd("claude-sonnet-5", M, 0, 0, M);
        assert!((five - 12.0).abs() < 0.0001);
        let four_six = claude_cost_usd("claude-sonnet-4-6", M, 0, 0, M);
        assert!((four_six - 18.0).abs() < 0.0001);
    }

    #[test]
    fn claude_fable_cache_read_is_discounted() {
        // Fable 5.1 reads cache at $0.25/MTok, a quarter of Fable 5's $1.00.
        let (_, read_5_1, _, _) = claude_rates("claude-fable-5-1").unwrap();
        let (_, read_5, _, _) = claude_rates("claude-fable-5").unwrap();
        assert_eq!(read_5_1, 0.25);
        assert_eq!(read_5, 1.00);
    }

    #[test]
    fn claude_three_era_ids_price_correctly() {
        // The `claude-3-5-sonnet` id shape must not fall through the 4.x branches.
        assert_eq!(
            claude_rates("claude-3-5-sonnet"),
            Some((3.00, 0.30, 3.75, 15.00))
        );
        assert_eq!(
            claude_rates("claude-3-haiku"),
            Some((0.25, 0.03, 0.30, 1.25))
        );
        assert_eq!(
            claude_rates("claude-3-5-haiku"),
            Some((0.80, 0.08, 1.00, 4.00))
        );
    }

    #[test]
    fn claude_dotted_and_dashed_versions_agree() {
        assert_eq!(
            claude_rates("claude-opus-4.5"),
            claude_rates("claude-opus-4-5")
        );
    }

    #[test]
    fn claude_unknown_model_costs_nothing() {
        assert!(claude_rates("unknown-model").is_none());
        assert_eq!(claude_cost_usd("unknown-model", 1000, 0, 0, 500), 0.0);
    }

    #[test]
    fn codex_point_release_mini_uses_mini_tier() {
        assert_eq!(codex_rates("gpt-5.1-codex-mini"), Some((0.25, 0.025, 2.00)));
        assert_eq!(codex_rates("gpt-5.2-mini"), Some((0.25, 0.025, 2.00)));
        assert_eq!(codex_rates("gpt-5.1-codex"), Some((1.25, 0.125, 10.00)));
    }

    #[test]
    fn codex_gpt5_nano_picks_nano_first() {
        // Order-sensitive: "gpt-5-nano" must NOT match the generic "gpt-5"
        // branch, which would give 25× the price.
        let (i, _, o) = codex_rates("gpt-5-nano").unwrap();
        assert_eq!(i, 0.05);
        assert_eq!(o, 0.40);
    }

    #[test]
    fn codex_gpt52_and_codex_variant_share_a_tier() {
        assert_eq!(codex_rates("gpt-5.2"), Some((1.75, 0.175, 14.00)));
        assert_eq!(codex_rates("gpt-5.3-codex"), Some((1.75, 0.175, 14.00)));
    }

    #[test]
    fn codex_pro_variants_beat_their_base_tier() {
        assert_eq!(codex_rates("gpt-5.5-pro"), Some((30.00, 3.00, 180.00)));
        assert_eq!(codex_rates("gpt-5.5"), Some((5.00, 0.50, 30.00)));
    }

    #[test]
    fn codex_caching_discount_applied() {
        // 1M input, half cached, no output. Cost should be:
        // 500k @ $1.25/M + 500k @ $0.125/M = $0.625 + $0.0625 = $0.6875
        let cost = codex_cost_usd("gpt-5", M, 500_000, 0);
        assert!((cost - 0.6875).abs() < 0.0001);
    }

    #[test]
    fn antigravity_unknown_falls_back_to_current_flash() {
        assert_eq!(
            antigravity_rates("antigravity-9000-mystery", DAY),
            (0.75, 0.075, 3.75)
        );
    }

    #[test]
    fn antigravity_flash_lite_beats_generic_flash_match() {
        // "flash-lite" must take precedence over the generic "flash" branch.
        assert_eq!(
            antigravity_rates("antigravity-2.5-flash-lite", DAY),
            (0.10, 0.01, 0.40)
        );
        assert_eq!(
            antigravity_rates("antigravity-3.5-flash-lite", DAY),
            (0.30, 0.03, 2.50)
        );
    }

    #[test]
    fn antigravity_cost_uses_table_cached_rate() {
        // 1M fully-cached input on 3.5 Flash bills at $0.15/M, not $0.15 of the
        // input rate derived some other way.
        let cost = antigravity_cost_usd("antigravity-3.5-flash", DAY, M, M, 0);
        assert!((cost - 0.15).abs() < 0.0001);
    }

    #[test]
    fn cache_savings_use_input_minus_read_rate() {
        // Haiku 4.5: $1.00 input, $0.10 cache read per 1M.
        let saved = cache_savings_usd(ProviderId::Claude, "claude-haiku-4-5", DAY, 1_000_000);
        assert!((saved - 0.9).abs() < 1e-9, "saved {saved}");
        assert_eq!(
            cache_savings_usd(ProviderId::Codex, "unknown-model-xyz", DAY, 1_000_000),
            0.0
        );
    }

    #[test]
    fn cache_break_even_follows_write_premium() {
        // Claude: write 1.25x, read 0.1x -> caching wins above 0.25 / 1.15.
        let (i, r, w) = cache_rates(ProviderId::Claude, "claude-haiku-4-5", DAY).unwrap();
        let h = cache_break_even_ratio(i, r, w);
        assert!((h - 0.25 / 1.15).abs() < 1e-9, "break-even {h}");
        // No write premium: caching always wins.
        let (i, r, w) = cache_rates(ProviderId::Antigravity, "gemini-3-flash", DAY).unwrap();
        assert_eq!(w, i);
        assert_eq!(cache_break_even_ratio(i, r, w), 0.0);
    }
}
