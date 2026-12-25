# ADR-0003: Wake word "muppet", segmented hub-side wake, PTT first then conversation windows

- Status: accepted (2026-12-25)
- Decision: D16 (new)

## Context

Review question 4 asked for the wake word phrase and hub- vs device-side
placement. The desired interaction: externally segmented wake, with room to
make the wake model smarter and to linger once the mic is "hot". Start with
push-to-talk, end with conversation windows.

## Decision

- **Wake phrase: "muppet"** (configurable), **hub-side** with a local CPU
  Loom analyzer (openWakeWord-style port/training) in M4. Device-side wake
  remains a protocol capability for later.
- **Wake is externally segmented**: the local detector decides — no model
  hears the open mic. Detection opens a window; VAD segments utterances
  inside it.
- **Push-to-talk first** (M3). **Conversation windows** (a wake/PTT-opened
  lingering window with VAD-segmented utterances, idle timeout or "stop"
  closes it) are the intended long-term experience; timing/thresholds are
  dealer's choice and tuned by feel.
- Phrase feasibility is verified early in M4; if "muppet" cannot be made
  reliable/collision-free with the chosen model, record the evidence and
  fall back to a tested phrase.

## Consequences

- M3 acceptance uses PTT; M4 acceptance adds wake "muppet" + window linger.
- §2.8 config has `[activation]` (`wake_phrase`, `window_linger`, `pre_roll`).
