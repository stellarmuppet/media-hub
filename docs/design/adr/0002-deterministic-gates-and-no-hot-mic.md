# ADR-0002: Deterministic local preprocessing gates and fallbacks first; no hot-mic streaming to models

- Status: accepted (2026-12-25)
- Decision: D6 (amended), D15 (new)

## Context

Review question 3 asked whether v0 is model-driven decision-making with
deterministic fallbacks, or push-to-talk + silence timeout first. The
principle that the hub must not stream a hot mic to a model indefinitely also
needs to be explicit.

## Decision

- **Deterministic local preprocessing always runs** (AEC/HPF/denoise, VAD,
  pre-roll ring, wake/address gate, energy/timing heuristics) and is
  independent of any model. It segments audio into gated utterances.
- **Classic fallbacks are the baseline policy** (PTT release, VAD silence,
  timeout, energy) and may ship as the only implementation; learned decision
  models layer on top and may be absent. Fallbacks stay visible in traces.
- **No hot-mic streaming to models.** ASR, decision, chat, and any optional
  control-sensor model only receive gated, segmented utterances (or
  segmented utterances inside an explicitly opened conversation window).
  While idle, only local DSP + wake/VAD run.
- The transcript of record remains full-context decode at commit.

## Consequences

- M3 can work with zero learned decision models; M4 adds models behind the
  same decision templates.
- The input chain and turn controller have a hard gate in front of model
  calls; tests assert no model request carries audio outside a gated
  utterance/window.
