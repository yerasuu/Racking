//! Spotting the subscription's usage or rate limit in the child's `result` events.
//!
//! The real text has not been seen yet (task #98 never reached the limit, note #102), so the
//! match is two small tables that are easy to extend, and it errs towards pausing: any error
//! result whose text has one of `MARKERS` as a word counts, and an unreadable reset time means
//! `DEFAULT_PAUSE`. A false match costs an hour without launches; a missed one would relaunch
//! into the limit again and again.

use serde_json::Value;

/// Words (case folded, split at anything that is not a letter or digit, so `rate_limit_error` has
/// `rate` and `limit`) that mark an error result as the usage or rate limit.
pub const MARKERS: &[&str] = &["limit", "limits", "usage", "rate", "ratelimit", "quota"];

/// Pause when the text names no reset time that can be read.
pub const DEFAULT_PAUSE: u64 = 3600;
/// A reset time is kept within these bounds from now, so a typo cannot stop launches for a year
/// nor make the daemon hammer the limit.
const MIN_PAUSE: u64 = 60;
const MAX_PAUSE: u64 = 24 * 3600;

/// Fields of the event whose number is a reset time in unix seconds, if Claude Code adds one.
const RESET_FIELDS: &[&str] = &["resets_at", "reset_at", "resetsAt", "resetAt", "rate_limit_reset"];

/// Whether `event` is a `result` that ended in the usage or rate limit.
#[must_use]
pub fn is_limit(event: &Value) -> bool {
    if event["type"] != "result" || event["is_error"] != true {
        return false;
    }
    let text = text(event).to_ascii_lowercase();
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| MARKERS.contains(&word))
}

/// When launches may start again after the limit in `event`, in unix seconds.
#[must_use]
pub fn reset_at(event: &Value, now: u64) -> u64 {
    let field = RESET_FIELDS.iter().find_map(|f| event[*f].as_u64());
    let text = text(event);
    let at = field
        .or_else(|| epoch_after_bar(&text))
        .or_else(|| in_duration(&text).map(|secs| now + secs));
    at.map_or(now + DEFAULT_PAUSE, |t| t.clamp(now + MIN_PAUSE, now + MAX_PAUSE))
}

/// Longest text of a turn's error kept in the journal and in the pause record.
pub const TEXT_MAX: usize = 500;

/// `text` with control characters as spaces, cut to `max` bytes on a char boundary.
#[must_use]
pub fn bounded(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

/// The `result` text of an error `result` event, bounded; `None` for anything else. Only the
/// `result` field, never an assistant message: the reply may quote a job.
#[must_use]
pub fn error_text(event: &Value) -> Option<String> {
    if event["type"] != "result" || event["is_error"] != true {
        return None;
    }
    Some(bounded(event["result"].as_str().unwrap_or(""), TEXT_MAX))
}

/// The journal line for a turn that ended in an error result: `child turn error: SUBTYPE TEXT`.
#[must_use]
pub fn error_line(event: &Value) -> Option<String> {
    let text = error_text(event)?;
    let subtype = bounded(event["subtype"].as_str().unwrap_or("unknown"), 64);
    Some(format!("child turn error: {subtype} {text}"))
}

/// The message of a limit result as the owner can copy it, bounded: its `result`, else whatever
/// `text` finds.
#[must_use]
pub fn limit_text(event: &Value) -> String {
    match event["result"].as_str() {
        Some(r) if !r.trim().is_empty() => bounded(r, TEXT_MAX),
        _ => bounded(&text(event), TEXT_MAX),
    }
}

/// Everything in the event that may carry the message.
fn text(event: &Value) -> String {
    let mut parts = Vec::new();
    for key in ["result", "subtype", "error", "message"] {
        match &event[key] {
            Value::String(s) => parts.push(s.clone()),
            Value::Null => {}
            other => parts.push(other.to_string()),
        }
    }
    if let Some(errors) = event["errors"].as_array() {
        parts.extend(
            errors
                .iter()
                .map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)),
        );
    }
    parts.join(" ")
}

/// `Claude AI usage limit reached|1760000000`: the form older Claude Code versions printed.
fn epoch_after_bar(text: &str) -> Option<u64> {
    let digits: String = text
        .split_once('|')?
        .1
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    (digits.len() == 10).then(|| digits.parse().ok()).flatten()
}

/// `in 2 hours`, `in 45 minutes`, `in 3h`, `in 30m`.
fn in_duration(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    words.windows(3).chain(words.windows(2)).find_map(|w| {
        if w[0] != "in" {
            return None;
        }
        let (number, unit) = match w {
            [_, n, u] if n.chars().all(|c| c.is_ascii_digit()) => (*n, *u),
            [_, nu] | [_, nu, _] => {
                let split = nu.find(|c: char| !c.is_ascii_digit())?;
                nu.split_at(split)
            }
            _ => return None,
        };
        let n: u64 = number.parse().ok()?;
        let unit = unit.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
        let scale = match unit {
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            _ => return None,
        };
        n.checked_mul(scale)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: u64 = 1_900_000_000;

    #[test]
    fn error_results_that_name_a_limit_match_and_nothing_else_does() {
        let error = |text: &str| json!({"type": "result", "subtype": "success", "is_error": true, "result": text});
        for text in [
            "Claude AI usage limit reached|1900003600",
            "5-hour limit reached ∙ resets 3pm",
            "You've hit your limit · resets 3pm (Europe/Madrid)",
            "API Error: 429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\"}}",
            "Usage quota exceeded",
        ] {
            assert!(is_limit(&error(text)), "{text}");
        }
        assert!(
            !is_limit(&error("Failed to generate a reply")),
            "`generate` is no `rate`"
        );
        assert!(!is_limit(&error("API Error: 500 internal")));
        let ok = json!({"type": "result", "is_error": false, "result": "I checked the usage limit docs"});
        assert!(!is_limit(&ok), "a normal answer never counts");
        let other = json!({"type": "assistant", "is_error": true, "result": "usage limit"});
        assert!(!is_limit(&other), "only result events");
        let subtype = json!({"type": "result", "is_error": true, "subtype": "error_rate_limit"});
        assert!(is_limit(&subtype));
    }

    #[test]
    fn error_text_is_bounded_clean_and_only_for_error_results() {
        let ev =
            |err: bool, text: &str| json!({"type": "result", "subtype": "error_x", "is_error": err, "result": text});
        assert_eq!(error_line(&ev(false, "fine")), None);
        assert_eq!(
            error_line(&json!({"type": "assistant", "is_error": true, "result": "x"})),
            None
        );
        assert_eq!(
            error_line(&ev(true, "a\u{1b}[31m\nb\tc j7")).as_deref(),
            Some("child turn error: error_x a [31m b c j7")
        );
        let long = "é".repeat(400);
        let line = error_line(&ev(true, &long)).expect("line");
        let text = line.strip_prefix("child turn error: error_x ").expect("prefix");
        assert_eq!(text.len(), 500, "250 chars of 2 bytes, cut on a boundary");
        assert!(bounded("aé", 2) == "a");
        assert_eq!(limit_text(&ev(true, "hit\u{7}limit")), "hit limit");
        assert_eq!(
            limit_text(&json!({"type": "result", "is_error": true, "error": "rate"})),
            "rate"
        );
    }

    #[test]
    fn the_reset_time_is_read_where_it_can_be_and_kept_in_bounds() {
        let at = |v: Value| reset_at(&v, NOW);
        let result = |text: &str| json!({"type": "result", "is_error": true, "result": text});
        assert_eq!(at(result("Claude AI usage limit reached|1900007200")), NOW + 7200);
        assert_eq!(at(result("limit reached, try again in 2 hours")), NOW + 7200);
        assert_eq!(at(result("rate limit: retry in 45 minutes.")), NOW + 2700);
        assert_eq!(at(result("rate limit, resets in 3h")), NOW + 3 * 3600);
        assert_eq!(at(json!({"is_error": true, "resets_at": NOW + 600})), NOW + 600);
        assert_eq!(
            at(result("limit reached ∙ resets 3pm")),
            NOW + DEFAULT_PAUSE,
            "no zone: unreadable"
        );
        assert_eq!(at(result("limit|1800000000")), NOW + MIN_PAUSE, "in the past");
        assert_eq!(at(result("limit, try again in 900 hours")), NOW + MAX_PAUSE);
    }
}
