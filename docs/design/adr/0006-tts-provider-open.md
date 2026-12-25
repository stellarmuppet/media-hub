# ADR-0006: TTS provider selection is open (treated like ASR)

- Status: accepted (2026-12-25)
- Decision: D19 (new)

## Context

Review question 6: Pocket TTS is available in Loom but "not thrilling"; the
TTS provider is not closed. ASR was handled with a quality-first survey and
a porting ladder (D12, epic `sw-gra`).

## Decision

- **Do not lock Pocket TTS as the v0 voice engine.** It is the current
  bring-up package for `/v1/audio/speech` integration.
- **TTS provider selection is open and treated like ASR**: a quality-first
  survey + porting ladder (candidates include Qwen3-TTS, Kokoro, Supertonic,
  others; licenses/languages/fit to be evaluated), with a candidate port/eval
  in M6 (D19).
- Voice/persona choice and custom voice come later; the hub keeps TTS behind
  the `tts` role and `/v1/audio/speech` + voices API so swapping is config.

## Consequences

- Design/survey wording updated: Pocket TTS = bring-up; voice engine TBD.
- M6 includes a TTS provider selection/port-ladder evaluation, or a recorded
  deferral with notes.
