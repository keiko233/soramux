//! Secret redaction for probe errors and logs
//! (docs/architecture/agent-capability-discovery.md §7.4).
//!
//! Redaction removes exact profile environment values and common credential token shapes before
//! truncating an error message. This keeps diagnostics useful without leaking credentials.

/// Maximum retained bytes for a redacted probe error message.
pub const MAX_MESSAGE_BYTES: usize = 512;

const REDACTED: &str = "[REDACTED]";

/// Redacts profile environment values and common credential token patterns.
///
/// Exact values shorter than four characters are ignored because replacing them would corrupt
/// normal diagnostics. Token patterns include `sk-…`, `Bearer <token>`, `ghp_…`, `AIza…`, and
/// JWTs beginning with `eyJ`. The result is truncated to [`MAX_MESSAGE_BYTES`] on a UTF-8
/// character boundary.
#[must_use]
pub fn redact_secrets(input: &str, extra_env_values: &[&str]) -> String {
    let mut values = extra_env_values
        .iter()
        .copied()
        .filter(|value| value.chars().count() >= 4)
        .collect::<Vec<_>>();
    values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    values.dedup();

    let mut redacted = input.to_owned();
    for value in values {
        redacted = redacted.replace(value, REDACTED);
    }
    let redacted = redact_patterns(&redacted);
    truncate_utf8(&redacted, MAX_MESSAGE_BYTES).to_owned()
}

/// Truncates `input` to at most `max_bytes`, stopping at a UTF-8 character boundary.
#[must_use]
pub fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn redact_patterns(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if let Some(end) = pattern_end(input, index) {
            out.push_str(REDACTED);
            index = end;
            continue;
        }
        let Some(ch) = input[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn pattern_end(input: &str, start: usize) -> Option<usize> {
    if !has_boundary(input, start) {
        return None;
    }
    let rest = input.get(start..)?;

    if rest
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Bearer"))
    {
        let after_bearer = start + 6;
        if input
            .as_bytes()
            .get(after_bearer)
            .is_some_and(u8::is_ascii_whitespace)
        {
            let token_start = skip_ascii_whitespace(input, after_bearer);
            let token_end = consume_key(input, token_start, is_bearer_token_char);
            if token_end > token_start {
                return Some(token_end);
            }
        }
    }

    if rest.starts_with("sk-") {
        let body = start + 3;
        return consumed_body(input, body, is_key_char);
    }
    if rest.starts_with("ghp_") {
        let body = start + 4;
        return consumed_body(input, body, is_key_char);
    }
    if rest.starts_with("AIza") {
        let body = start + 4;
        return consumed_body(input, body, is_key_char);
    }
    if rest.starts_with("eyJ") {
        let first_end = consume_key(input, start, is_jwt_char);
        if first_end > start
            && input.as_bytes().get(first_end) == Some(&b'.')
            && let second_end = consume_key(input, first_end + 1, is_jwt_char)
            && second_end > first_end + 1
            && input.as_bytes().get(second_end) == Some(&b'.')
        {
            let third_end = consume_key(input, second_end + 1, is_jwt_char);
            if third_end > second_end + 1 {
                return Some(third_end);
            }
        }
    }
    None
}

fn consumed_body(input: &str, body_start: usize, predicate: impl Fn(u8) -> bool) -> Option<usize> {
    let end = consume_key(input, body_start, predicate);
    (end > body_start).then_some(end)
}

fn consume_key(input: &str, mut index: usize, predicate: impl Fn(u8) -> bool) -> usize {
    let bytes = input.as_bytes();
    while bytes.get(index).is_some_and(|&byte| predicate(byte)) {
        index += 1;
    }
    index
}

fn skip_ascii_whitespace(input: &str, mut index: usize) -> usize {
    let bytes = input.as_bytes();
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }
    index
}

fn has_boundary(input: &str, index: usize) -> bool {
    input[..index]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_key_char_for_boundary(ch))
}

fn is_key_char_for_boundary(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')
}

fn is_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn is_bearer_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~' | b'+' | b'/' | b'=')
}

fn is_jwt_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_env_values_are_redacted_only_when_long_enough() {
        let input = "token=fixture-secret-value and short=abc";
        assert_eq!(
            redact_secrets(input, &["fixture-secret-value", "abc"]),
            "token=[REDACTED] and short=abc"
        );
    }

    #[test]
    fn overlapping_env_values_are_redacted_longest_first() {
        assert_eq!(
            redact_secrets("prefix TOP-VALUE suffix", &["TOP-VALUE", "VALUE"]),
            "prefix [REDACTED] suffix"
        );
    }

    #[test]
    fn common_token_shapes_are_redacted() {
        let jwt = ["eyJhbGciOiJ", "fixture", "signature"].join(".");
        let google_key = ["AIza", "FixtureKey123"].concat();
        let cases = [
            "failed with sk-proj-fixture_123",
            "authorization: Bearer fixture.token-123",
            "github rejected ghp_fixture123456",
            &google_key,
            &jwt,
            "lowercase bearer fixture.token-123",
        ];
        for input in cases {
            let output = redact_secrets(input, &[]);
            assert!(output.contains(REDACTED), "{output}");
        }
        assert_eq!(
            redact_secrets("scope sk-proj-fixture_123", &[]),
            "scope [REDACTED]"
        );
        assert_eq!(
            redact_secrets("authorization: Bearer fixture.token-123", &[]),
            "authorization: [REDACTED]"
        );
        assert_eq!(
            redact_secrets("github rejected ghp_fixture123456", &[]),
            "github rejected [REDACTED]"
        );
        assert_eq!(
            redact_secrets(&format!("google key {google_key}"), &[]),
            "google key [REDACTED]"
        );
        assert_eq!(redact_secrets(&jwt, &[]), "[REDACTED]");
    }

    #[test]
    fn token_like_substrings_without_boundaries_are_preserved() {
        let input = "task-manager risk-aware NotBearer token";
        assert_eq!(redact_secrets(input, &[]), input);
    }

    #[test]
    fn truncation_keeps_utf8_boundaries() {
        assert_eq!(truncate_utf8("aébc", 2), "a");
        assert_eq!(truncate_utf8("aébc", 3), "aé");
        assert_eq!(truncate_utf8("abc", 10), "abc");
        let edge = format!("{}é", "a".repeat(MAX_MESSAGE_BYTES - 1));
        assert_eq!(truncate_utf8(&edge, MAX_MESSAGE_BYTES).len(), 511);
    }

    #[test]
    fn redaction_happens_before_truncation() {
        let secret = "sk-live-fixture-secret";
        let input = format!("{} {secret}", "a".repeat(500));
        let output = redact_secrets(&input, &[]);
        assert_eq!(output.len(), 511);
        assert!(!output.contains(secret));
    }
}
