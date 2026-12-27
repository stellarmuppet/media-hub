# Web surface design note — primary phone/desktop interface (epic `sw-0jb`)

Status: **implemented through `sw-0jb.8` (2026-12-27)** — shared voice
pipeline, hub web listener/WS subset, SPA/PWA shell, client audio engine/
waveforms/PTT/cancel, multimodal attachment pipeline (local upload store,
protocol metadata, SPA capture/upload/display), and the Tailscale Serve HTTPS
runbook/validation are live. Desktop headless Chrome full PTT over HTTPS/WSS
passed; the user validated the web surface out of the box on desktop and
mobile, direct and installed as a standalone PWA, over
`https://muppet1.tail6888d4.ts.net/` (phone/cellular-specific timings not
separately recorded). User-noted slight TTS mispronunciations are deferred as
TTS model/voice quality follow-up (`sw-tts-nlt.3`), not an app bug. `.6`
Opus-over-WS and `.7` deferred WebRTC spike remain. Runbook:
[runbook-web.md](runbook-web.md). Original plan/
task-out (2026-12-26), fast-follow after M2 voice POC. User
direction: the web app becomes the **primary interaction surface** going
forward (Android Chrome on the phone, desktop Chrome at the desk), not a
throwaway side quest; it must be planned around **multimodal expansion**
(pictures, short videos, short audio attachments). iOS Safari matters for
family later — do not box it out with Chrome-only choices.

## Decisions (2026-12-26, user)

- **Transport:** WebSocket + PCM16 via browser Web Audio for v0. WebRTC is a
  royal pain for little gain except codecs/network transparency; keep the
  plain setup good. A real codec over the same WebSocket (Opus, negotiated in
  `mh.surface.v1`) is planned before long for cellular bandwidth; full WebRTC
  only if WS+Opus is not enough.
- **Integration:** the web surface lives in the hub daemon (`media-hub serve`
  + new `[web]` config section + `crates/web`), owns its session state and
  reuses the shared voice pipeline; not a throwaway standalone server. It
  slots into M3/M4 later (real turn controller, wake word/hot mic UI).
- **Interaction:** toggle PTT to start; cancel/stop/back affordances from the
  start; hot-mic support is a later UI/controller step. Half-duplex for v0
  (PTT while speaking cancels and starts listening); browser requests AEC/NS/
  AGC; no idle mic capture.
- **Audio format v0:** 24 kHz mono PCM16LE both directions (~384 kbps);
  downsample native capture in the AudioWorklet; TTS is native 24 kHz.
- **Hosting/TLS:** bind `127.0.0.1:8787` and use `tailscale serve --bg
  --https=443 http://127.0.0.1:8787` so the phone opens
  `https://muppet1.<tailnet>.ts.net/`; TLS handled by Tailscale Serve, no
  cert code in Rust v0. Tailnet-only, no auth yet (dedicated infra).
- **Devices:** Android Chrome primary; desktop Chrome for interactive testing
  and desk use; standards-based JS + feature detection so iOS Safari works
  later (`setSinkId` hidden where missing, AudioWorklet supported, no
  WebCodecs requirement in v0).
- **UI scope:** PTT + waveforms (mic while you speak, playback while
  companion speaks) + chat transcript + basic mic/speaker/volume/echo
  controls + compact timings, plus multimodal-ready conversation data model
  and attachment affordances.

## Architecture

```
phone/desktop browser (SPA, static assets from hub)
   │  HTTPS GET / (page assets)   WSS /ws  (JSON events + binary audio frames)
   ▼
media-hub serve  ── web surface listener ([web] enabled/listen/surface_id)
   │  SurfaceSession (per connection): state machine, PTT buffer, generation/cancel,
   │  transcript/history, attachments metadata, event log/trace
   ▼
shared voice pipeline (sw-0jb.1): Granite ASR upload → OpenCode/OpenRouter chat
   → bounded-reply gate/phrase chunk → Qwen3-TTS streaming PCM
   ▼
Loom servers on loopback (single loom-serve: Granite + Qwen3-TTS)
```

- `crates/web` (new workspace crate): HTTP static responder + PWA assets
  embedded in the binary, `tokio-tungstenite` WebSocket server, protocol
  framing/session; started by `media-hub serve` when `[web].enabled = true`.
  Static SPA lives in `crates/web/assets/` (vanilla HTML/CSS/ES modules, no
  npm build step).
- Shared voice pipeline (extracted from `crates/cli/src/talk.rs`):
  `VoicePipeline` + per-connection conversation state; CLI `talk` continues
  to use it. Later M3 replaces the POC pipeline internals with the full turn
  controller/session state while keeping the web protocol/UI.
- Event log gets web turn/transcript/timing events (trace/replay later).
- No local PipeWire/headset needed for web turns; daemon audio plane remains
  for local surfaces.

### WebSocket subset of `mh.surface.v1`

Text frames are JSON with `type`; binary frames use the 24-byte header from
§3.3 of the high-level design:

```
u8 version=1 · u8 kind (1=input, 2=output) · u8 format (1=PCM16LE, 2=Opus reserved)
u8 channels · u32 sample_rate · u32 stream_id · u32 generation
u64 start_frame (cumulative frames at 48 kHz timeline) · payload
```

- client→hub: `hello {protocol, surface_id, capabilities{input/output geometry,
  codecs:["pcm16"]}}`, `ptt.down`, `ptt.up`, `interrupt`, `playback.done`,
  `ping`, `new` (reset conversation); binary input frames while recording
  (24 kHz mono PCM16LE, `generation` current turn).
- hub→client: `welcome {session_id, streams, input/output geometry, codec}`,
  `state {idle|listening|thinking|speaking}`, `transcript {turn_id, text,
  final:true}`, `response.text {turn_id, generation, text, final, held?}`,
  `turn.timing {turn_id, asr_ms, chat_ms, tts_ttfa_ms, end_to_first_audio_ms,
  tts_total_ms, playback_ms, cost_usd?}`, binary output frames (TTS PCM
  chunks; generation/start_frame), `output.cancel {generation, fade_ms}`,
  `error`, `pong`.
- Client buffers/ignores binary output whose `generation` is stale; on
  `output.cancel`/local interrupt fades/stops queued playback; half-duplex:
  `ptt.down` while speaking bumps generation/cancels TTS and becomes listening.
- Attachments (multimodal extension, `sw-0jb.5`): `POST /api/attachments`
  upload returns `{id, kind, mime, size, sha256, url, thumbnail_url?}`;
  message/turn events carry `attachments: [...]`; UI renders text/audio/image/
  video content blocks. Storage is local content-addressed under
  `state_dir/attachments/` with size/mime limits and retention policy. Model
  consumption (vision/agent forwarding) is a follow-up contract.
- Codec negotiation (`sw-0jb.6`): `hello`/`welcome` advertise codecs; default
  PCM16; when both sides support `opus`, switch binary `format=2` (20 ms Opus
  frames) on the same WS; PCM16 fallback always works. WS remains TCP:
  Opus cuts bandwidth/CPU; if cellular packet loss still hurts, consider
  WebTransport (Chromium) or the deferred WebRTC spike (`sw-0jb.7`).

## SPA UX plan (multimodal-ready)

- Mobile-first full-viewport (`100dvh`, safe-area insets), desktop centered
  conversation column (~720–820px).
- Header: companion name, connection/state pill, New chat/Back, settings.
- Conversation thread: rich message blocks — text bubbles, audio clip chip
  (play + duration), image thumbnails (tap expands), short video thumbnail
  (inline player), pending/thinking indicator, held-reply offer card with
  full text, per-turn compact timing/cost footer; auto-scroll; session state
  in page.
- Composer dock: large toggle PTT button (tap start / tap stop); contextual
  Cancel/Stop/Back; optional type-to-chat input (fallback/debug/desktop
  Enter-to-send); attachment button/drawer hooks (Camera/Gallery, Short
  video, Audio/File) scaffolded now and wired in `sw-0jb.5`.
- Audio engine: AudioWorklet capture (getUserMedia constraints
  echoCancellation/noiseSuppression/autoGainControl, mic device select; 48k
  native → 24k mono PCM16 worklet output), WS binary frames; playback via Web
  Audio scheduled AudioBufferSourceNodes with ~60–120 ms jitter lead and
  GainNode volume/mute/fades; AnalyserNode-driven `<canvas>` waveforms for
  "You" (mic) and "Companion" (playback); reconnect with backoff; AudioContext
  unlocked on the PTT gesture.
- Controls: mic device picker, speaker device picker via `setSinkId` where
  supported (hidden on iOS Safari), volume/mute, echo/NS/AGC toggles, PTT
  mode toggle (hold option later), desktop keyboard shortcuts (Space toggles
  PTT when not typing, Esc cancels).
- PWA: manifest (`display: standalone`, theme colors, icons), add-to-home-
  screen; no service worker v0. iOS-safe standards + feature detection.

## Tailscale Serve runbook (first use)

1. Hub binds loopback (`[web] listen = "127.0.0.1:8787"`).
2. On `muppet1`: `tailscale serve --bg --https=443 http://127.0.0.1:8787`.
3. Phone on the tailnet opens `https://muppet1.<tailnet>.ts.net/`.
4. If Serve/MagicDNS HTTPS is not enabled in the tailnet admin console, walk
   through enabling HTTPS/cert issuance then; fallback is `tailscale cert` +
   rustls in the hub or a trusted local cert (more friction).
5. Media model serving runs on GPU 0 (`amdgpu://0`, display/media card) and
   does not use `tools/gpu-lock`; the primary LLM (Qwen4) is dedicated to
   GPU 1 (`amdgpu://1`) under `gpu-lock`.

## Task map (`sw-0jb`)

| Bead | Task | Priority | Notes |
| --- | --- | --- | --- |
| `sw-0jb.1` | Shared voice pipeline module (web + CLI talk) | P1 | prerequisite for web server |
| `sw-0jb.2` | Hub daemon web listener: static/PWA assets + WS `mh.surface.v1` subset | P1 | blocked by `.1` |
| `sw-0jb.3` | SPA shell + multimodal conversation UI (PWA) | P1 | parallel with `.1/.2` |
| `sw-0jb.4` | SPA audio engine, waveforms, controls, PTT/cancel interaction | P1 | blocked by `.2`, `.3` |
| `sw-0jb.5` | Multimodal attachment pipeline foundation (photos/short video/audio) | P2 | blocked by `.2`, `.3` |
| `sw-0jb.6` | Opus-over-WebSocket codec upgrade (no WebRTC) | P2 | blocked by `.4` |
| `sw-0jb.7` | Deferred WebRTC/Opus transport spike | P3 | blocked by `.6`; only if WS+Opus insufficient |
| `sw-0jb.8` | Tailscale runbook + phone/desktop validation + metrics | P2 | blocked by `.2`, `.4` |

## Implementation notes added 2026-12-27 (as built in `.1`–`.4`)

- **Client→hub extension:** `text.send {text}` runs a typed-text turn without
  ASR (hub emits `transcript` with `source:"text"`, `asr_ms:0`, then the same
  chat/gate/TTS flow); `new` resets OpenCode session/history and turn ids;
  `ping {ts?}` echoes `pong {ts?}`. `ptt.down` starts listening with a fresh
  generation/turn id; `ptt.up` commits the buffered 24 kHz mono PCM16 input
  (WAV assembled on the hub) when ≥20 ms and above the −50 dBFS silence floor.
- **Hub→client details:** `welcome` carries `protocol`, `surface_id`,
  `session_id`, `codec:"pcm16"`, `streams {input:1, output:2}`, input/output
  geometry, `companion`, and `limits.max_input_bytes`. `state` includes
  `generation` and optional `turn_id`. `response.text` has `held: true` plus
  `offer`/`reason` for gate-held replies (`text` is always the full reply).
  `turn.timing` is sent twice: `final:false` after chat (record/asr/chat/cost/
  gate/phrases/session) and `final:true` after TTS (adds TTS TTFA,
  end-to-first-audio, TTS total, and playback duration estimate); clients merge
  updates by `turn_id`. Output binary frames use stream id 2, 24 kHz mono
  PCM16LE, generation, and `start_frame` on the 48 kHz hub timeline (24 kHz
  frame count × 2); input frames likewise advance `start_frame` by frames × 2.
  `output.cancel {generation, fade_ms}` carries the cancelled generation
  (server bumps to a new generation for the next state); `playback.done
  {generation, frames_played}` returns speaking → idle (with a playback
  duration + 1.5 s fallback timer if the client disappears).
- **Assets/routes:** `/` `/index.html` `/app.js` `/audio-worklet.js`
  `/style.css` `/manifest.webmanifest` `/icon.svg` `/icon-192.png`
  `/icon-512.png` `/demo.webm`; `GET /healthz`; `POST /api/attachments` →
  `501 not_implemented` (reserved for `.5`). `?demo=1` runs the UI against an
  in-page demo transport (no mic/WS) with sample multimodal content.
- **Audio engine:** vanilla JS `AudioEngine` (Web Audio + AudioWorklet) with
  80 ms jitter lead contiguous scheduling, fade-on-cancel, WAV clip attachment
  per completed turn, analyser waveforms (reduced-motion aware), volume/mute/
  echo-NS-AGC/mic/speaker controls (speaker via `AudioContext.setSinkId` where
  available), reconnect backoff, half-duplex PTT interrupt-and-listen.
- **Event log:** `web.started`/`web.stopped` plus per-session `web.session.open`,
  `web.turn`, `web.transcript`, `web.response`, `web.turn.timing`,
  `web.output.cancel`, `web.playback.done`, `web.playback.timeout`,
  `web.conversation.reset`, `web.error`, `web.session.close` (constants in
  `media_hub_protocol::event`).
- **Validation evidence and limitations:** see
  `docs/implementation-notes.md` sections for `sw-0jb.1`–`.4` (desktop headless
  Chrome fake-media PTT/cancel/reconnect metrics; live WS PTT turn metrics;
  phone/Tailscale validation still `sw-0jb.8`).

## Attachments implemented 2026-12-27 (`sw-0jb.5`)

- `POST /api/attachments` accepts multipart (`file`, optional `thumbnail`,
  `source`/`width`/`height`/`duration_ms`) or raw MIME + `X-Filename`;
  requires `Content-Length`; allow-lists image (jpeg/png/webp/heic/heif),
  video (mp4/webm/quicktime), and audio (wav/mpeg/mp4/ogg/opus/webm);
  rejects with 413/415/400/411; returns metadata `{id (sha256),
  kind, mime, size, sha256, filename, source, created_at_ms, width?, height?,
  duration_ms?, url, thumbnail_url?}`. Originals, optional client thumbnails,
  and `metadata.json` live under `<state_dir>/attachments/<id>/`; GET original
  `/api/attachments/<id>`, metadata `/metadata`, thumbnail `/thumbnail`; no
  server transcoding and no cloud upload; optional `attachment_retention_days`
  purge.
- `ptt.down` and `text.send` accept `attachments: [id | {id}]` (bounded by
  `max_attachments_per_turn` default 4 and `max_attachment_turn_bytes` default
  50 MiB). Hub emits `attachment.added {turn_id, generation, attachments}`,
  includes `attachments` on `transcript`, and logs `attachment.added` plus
  `attachment_ids` in `web.turn`/`web.transcript`; errors
  `attachment_not_found`/`too_many_attachments`/`attachments_too_large`/
  `bad_attachments` are returned before starting a turn.
- SPA attachment drawer (Camera photo, Gallery/Photo, Short video, Audio
  clip/File), client-side image/video thumbnails + dimensions/duration,
  pending upload chips (uploading/error/ready/remove), chat blocks with
  lightbox image, inline video, audio clip chip; pending attachments ride the
  next PTT/typed turn and return to the tray if a turn ends before transcript.
  Chat/vision model consumption of attachment bytes is still a follow-up.

