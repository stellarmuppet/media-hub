# ADR-0005: Bounded spoken replies — model-free speakability/length gate with gist-or-whole offer

- Status: accepted (2026-12-25)
- Decision: D17 (new)

## Context

The biggest failure mode for a voice-only agent front end is runaway TTS:
an agent replies with ASCII art, a code block, a table, or an essay. Prompts
help but cannot be trusted alone. Initial affordances should be crude but
real, e.g. "The muppet has responded with NNNN characters of text. Do you
want to hear it or ask for a summary?"

## Decision

Three layers, all logged in the trace:

1. **Prompt**: companion/agent system prompt requires speak-friendly replies
   (short plain speech; no code/lists/ASCII art/markdown; offer summaries).
2. **Model-free gate before TTS**: check speakability (code fences, ASCII
   art/box drawing, tables, URLs, markdown, long digit runs) and estimated
   spoken duration (~15 chars/s). Hold non-speakable or long replies
   (initial default > ~600 chars or > ~20 s estimated) and speak a short
   model-free offer instead ("The muppet has responded with NNNN characters
   of text. Do you want to hear it or ask for a summary?"); the next user
   turn chooses read/summarize/ignore. Speakable text is sanitized.
3. **Spoken-time cap**: pause at an initial default of ~90 s of speech with
   "shall I go on?"; TTS phrase chunks are length-capped.

All thresholds live in config (`[speech]`) and are expected to be tuned by
feel.

## Consequences

- M3 includes the gate and tests for ASCII art/code/tables/URLs/overlong
  replies.
- M5 routes OpenCode agent output through the same gate.
