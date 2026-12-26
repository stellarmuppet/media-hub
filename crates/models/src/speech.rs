//! Phrase chunking and the deterministic pre-TTS speakability gate.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateDecision {
    /// Safe to speak (sanitized text in `text`).
    Speak { text: String },
    /// Held; the hub speaks the short offer instead of the full reply.
    Offer {
        chars: usize,
        reason: String,
        offer: String,
        full_text: String,
    },
}

/// Detect non-speakable content (code, tables, URLs, ASCII art) or excessive
/// length; returns the hold reason if the reply should not be auto-spoken.
pub fn gate_reply(
    text: &str,
    max_auto_chars: usize,
    max_estimate_ms: u64,
    chars_per_second: f64,
) -> GateDecision {
    let trimmed = text.trim();
    let chars = trimmed.chars().count();
    let estimate_ms = if chars_per_second > 0.0 {
        (chars as f64 / chars_per_second * 1000.0).round() as u64
    } else {
        0
    };
    let non_speakable = non_speakable_reason(trimmed);
    let too_long = chars > max_auto_chars || estimate_ms > max_estimate_ms;
    if non_speakable.is_none() && !too_long {
        return GateDecision::Speak {
            text: sanitize_speakable(trimmed),
        };
    }
    let reason = non_speakable.unwrap_or_else(|| {
        format!("reply too long ({chars} chars, ~{estimate_ms} ms estimated speech)")
    });
    GateDecision::Offer {
        chars,
        reason,
        offer: format!(
            "The muppet has responded with {chars} characters of text. Do you want to hear it or ask for a summary?"
        ),
        full_text: trimmed.to_owned(),
    }
}

fn non_speakable_reason(text: &str) -> Option<String> {
    if text.contains("```") {
        return Some("reply contains a code block".to_owned());
    }
    if text.contains('`') {
        return Some("reply contains inline code".to_owned());
    }
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.matches('|').count() >= 2 {
            return Some("reply contains a table".to_owned());
        }
        if trimmed.starts_with("+--") || (trimmed.starts_with('+') && trimmed.contains("---")) {
            return Some("reply looks like ASCII art".to_owned());
        }
        if trimmed.contains("===")
            && trimmed
                .chars()
                .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
        {
            return Some("reply looks like ASCII art".to_owned());
        }
    }
    if text.contains("http://") || text.contains("https://") || text.contains("www.") {
        return Some("reply contains a URL".to_owned());
    }
    if text.chars().any(|c| ('\u{2500}'..='\u{257f}').contains(&c)) {
        return Some("reply contains box-drawing characters".to_owned());
    }
    None
}

/// Strip lightweight markdown markers so TTS reads clean prose.
pub fn sanitize_speakable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            out.push(' ');
            continue;
        }
        let mut line = line.trim_start_matches('#').trim_start();
        if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            line = rest.trim_start();
        }
        let cleaned: String = line
            .chars()
            .filter(|c| !matches!(c, '*' | '_' | '#'))
            .collect();
        out.push_str(&cleaned);
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split reply text into speakable phrases at sentence boundaries, then at
/// word boundaries for phrases longer than `max_chars`.
pub fn split_phrases(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(16);
    let sanitized = sanitize_speakable(text);
    let mut sentences = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = sanitized.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        current.push(ch);
        let is_boundary = matches!(ch, '.' | '!' | '?' | ';' | ':' | '\n');
        let next_is_space_or_end = index + 1 >= chars.len() || chars[index + 1].is_whitespace();
        if is_boundary && next_is_space_or_end {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_owned());
            }
            current.clear();
        }
        index += 1;
    }
    let tail = current.trim();
    if !tail.is_empty() {
        sentences.push(tail.to_owned());
    }
    let mut phrases = Vec::new();
    for sentence in sentences {
        push_wrapped(&mut phrases, &sentence, max_chars);
    }
    phrases
}

fn push_wrapped(phrases: &mut Vec<String>, sentence: &str, max_chars: usize) {
    let mut rest = sentence.trim();
    while rest.chars().count() > max_chars {
        let mut split_at = 0usize;
        let mut char_count = 0usize;
        for (byte_index, ch) in rest.char_indices() {
            if ch.is_whitespace() {
                split_at = byte_index;
            }
            char_count += 1;
            if char_count >= max_chars {
                break;
            }
        }
        if split_at == 0 {
            split_at = rest
                .char_indices()
                .nth(max_chars)
                .map(|(index, _)| index)
                .unwrap_or(rest.len());
        }
        let head = rest[..split_at].trim();
        if !head.is_empty() {
            phrases.push(head.to_owned());
        }
        rest = rest[split_at..].trim();
    }
    if !rest.is_empty() {
        phrases.push(rest.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_sentences_and_long_clauses() {
        let phrases = split_phrases(
            "Oh, absolutely. Because that plan never went wrong! Right?",
            64,
        );
        assert_eq!(
            phrases,
            vec![
                "Oh, absolutely.",
                "Because that plan never went wrong!",
                "Right?"
            ]
        );
        let long =
            "one two three four five six seven eight nine ten eleven twelve thirteen fourteen";
        let phrases = split_phrases(long, 20);
        assert!(phrases.len() > 1);
        assert!(phrases
            .iter()
            .all(|p| !p.is_empty() && p.chars().count() <= 20));
    }

    #[test]
    fn gate_holds_code_and_long_replies() {
        let decision = gate_reply("Sure: ```rust\nfn main() {}\n```", 600, 20_000, 15.0);
        match decision {
            GateDecision::Offer { offer, reason, .. } => {
                assert!(offer.contains("characters of text"));
                assert!(reason.contains("code block"), "{reason}");
            }
            other => panic!("expected offer, got {other:?}"),
        }
        let long = "word ".repeat(200);
        let decision = gate_reply(&long, 600, 20_000, 15.0);
        assert!(matches!(decision, GateDecision::Offer { .. }));
        let decision = gate_reply("**Nice try.** That was bold.", 600, 20_000, 15.0);
        match decision {
            GateDecision::Speak { text } => assert_eq!(text, "Nice try. That was bold."),
            other => panic!("expected speak, got {other:?}"),
        }
    }

    #[test]
    fn gate_rejects_urls_and_tables() {
        assert!(matches!(
            gate_reply("Check https://example.com for details.", 600, 20_000, 15.0),
            GateDecision::Offer { .. }
        ));
        let table = gate_reply("a | b | c\n---|---|---\n1 | 2 | 3", 600, 20_000, 15.0);
        assert!(
            matches!(table, GateDecision::Offer { .. }),
            "table decision: {table:?}"
        );
    }
}
