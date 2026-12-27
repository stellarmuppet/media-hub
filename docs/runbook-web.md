# Web surface runbook — Tailscale Serve, phone/desktop validation

Primary web surface for media-hub (epic `sw-0jb`): `media-hub serve` serves the
SPA/PWA and `/ws` (`mh.surface.v1` subset) on loopback; Tailscale Serve
terminates HTTPS for the tailnet-only phone/desktop URL. No cert code is in
Rust v0 and there is no token auth yet (tailnet-only + loopback, single user).
See [web-surface.md](design/web-surface.md) for the protocol and
[implementation-notes.md](implementation-notes.md) for `sw-0jb.1`–`.5`
implementation/validation details.

## 1. Prerequisites and GPU allocation

- Media models run on **GPU 0** (`amdgpu://0`, display/media card) via one
  `loom-serve` on `127.0.0.1:18084` (Granite Speech ASR + Qwen3-TTS
  CustomVoice). Manual/demo serving does **not** use `tools/gpu-lock`.
  **GPU 1** (`amdgpu://1`, primary compute) is dedicated to the primary LLM
  (Qwen4) and is not used by the web surface. 204 W per-card cap unchanged.
- Build the hub binary once:
  `cd sources/media-hub && CARGO_TARGET_DIR=/home/stella/media-hub-ws/build/media-hub cargo build`
  (or `./scripts/ci.sh` to check/test offline).
- Config: `examples/poc-voice.toml` enables `[web]` on `127.0.0.1:8787`
  (`surface_id = "web"`, role bindings for `chat`=OpenCode/OpenRouter,
  `asr`=Granite, `tts`=Qwen3-TTS `ryan` / "Dry and sarcastic." / seed 0).
- Hostname on `muppet1` (checked 2026-12-27):
  `tailscale status --json` reports `Self.DNSName =
  "muppet1.tail6888d4.ts.net."`, so the HTTPS origin is
  **https://muppet1.tail6888d4.ts.net/** (substitute your tailnet DNS name if
  it differs).

## 2. Start the local services

Easiest (manual helper; starts both model server + hub serve, waits for
`/healthz`, prints URLs, cleans up on Ctrl-C; never uses `gpu-lock`):

```sh
sources/media-hub/scripts/poc-voice-web.sh            # local HTTP only
sources/media-hub/scripts/poc-voice-web.sh --tailscale  # also runs tailscale serve (see §3)
sources/media-hub/scripts/poc-voice-web.sh --no-servers # just print URLs
```

Manual equivalent in two terminals:

```sh
# terminal 1 — GPU 0 media models, no gpu-lock
sources/media-hub/scripts/poc-voice-servers.sh
# terminal 2 — daemon + audio plane + web surface
build/media-hub/debug/media-hub --config sources/media-hub/examples/poc-voice.toml serve
```

Check locally: `curl -fsS http://127.0.0.1:8787/healthz` returns
`{ok:true, protocol:"mh.surface.v1", surface_id:"web", ...}`; open
`http://127.0.0.1:8787/` (or `/?demo=1` for a no-server mock UI preview with
sample photo/video/audio/held-reply messages). Logs from the helper:
`.tmp/poc-voice-web/{loom,hub}.log`.

## 3. Tailscale Serve HTTPS (enabled 2026-12-27)

Tailscale Serve only accepts tailnet traffic; MagicDNS + HTTPS certificates
must be enabled in the tailnet admin console (DNS → MagicDNS; HTTPS
Certificates). The tailnet Serve entitlement was enabled by the user on
2026-12-27.

On `muppet1`, plain `tailscale serve ...` as `stella` returned
`Access denied: serve config denied`; either run it with `sudo` or run
`sudo tailscale set --operator=$USER` once. The active configuration was
applied with:

```sh
sudo tailscale serve --bg --https=443 http://127.0.0.1:8787
```

`tailscale serve status` now shows:

```
https://muppet1.tail6888d4.ts.net (tailnet only)
|-- / proxy http://127.0.0.1:8787
```

Verify:

```sh
curl -4 -fsS -m 20 https://muppet1.tail6888d4.ts.net/healthz
# {"ok":true,"protocol":"mh.surface.v1","service":"media-hub","surface_id":"web","version":"0.1.0"}
curl -4 -fsSI https://muppet1.tail6888d4.ts.net/ | head
tailscale serve status
```

`scripts/poc-voice-web.sh --tailscale` tries plain `tailscale serve`, falls
back to `sudo -n tailscale serve` when available, and reports if Serve is not
active. The first HTTPS request after a cold Serve start can time out while
the certificate is provisioned; retry after a few seconds (subsequent curl and
Chrome requests worked).

HTTPS is required for browser microphone capture (`getUserMedia`) and
AudioWorklet on the phone (plain HTTP is only usable on loopback/localhost).
Tailscale Serve provisions/renews the TLS certificate automatically; if Serve
cannot be used, local `http://127.0.0.1:8787/` still works for desktop testing,
while `tailscale cert` + rustls termination in the hub is not implemented in
v0 (follow-up).

## 4. Phone / desktop validation matrix

Capture turn metrics from the SPA timing footer (`ASR`, `Chat`, `TTS`,
`First audio`, `Synth`, `Play`, `Cost`) or from the hub event log
(`media-hub --config ... events recent --json`; `web.turn.timing` carries
`asr_ms`, `chat_ms`, `tts_ttfa_ms`, `end_to_first_audio_ms`, `tts_total_ms`,
`playback_ms`, `cost_usd`). Record the device, network (Wi-Fi vs cellular),
and whether audio/UI glitches occurred.

| Scenario | Desktop Chrome (Linux, headless fake-media automated) | Android Chrome phone |
| --- | --- | --- |
| HTTPS /healthz, SPA load, PWA manifest/icons | Pass over `https://muppet1.tail6888d4.ts.net/` (curl + headless Chrome) | Pass — user, 2026-12-27 (mobile direct + installed PWA) |
| Mic permission flow, toggle PTT start/stop, Discard | Pass | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| Mic + playback waveforms animate | Pass | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| Transcript bubble, companion reply, timings footer | Pass | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| Held-reply offer card + full text | Pass (demo seed and live OpenCode reply with inline code) | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| Streamed TTS playback, audio clip chip, no static/noise | Pass structurally (aligned PCM, contiguous scheduling, 80 ms lead, WAV clip); human listening check recommended | Pass playback/use — user, 2026-12-27; slight TTS mispronunciations noted by user (accepted as model/voice quality follow-up, not app bug) |
| Interrupt/Stop while speaking; PTT while speaking → listening | Pass | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| New chat session reset | Pass (server/pipeline tests + `new` flow; UI reset in demo) | Pass — user, 2026-12-27 (mobile direct + installed PWA) | Pending human |
| Volume/mute, echo/NS/AGC, mic/speaker pickers | Pass (speaker picker enabled where `AudioContext.setSinkId` exists) | Pass overall — user, 2026-12-27; speaker picker hidden/disabled where API missing (iOS Safari manual) |
| Space/Esc/Enter desktop shortcuts | Bound; manual smoke pending | n/a |
| Reconnect after server/network blip | Pass (kill/restart `serve` → Offline → Online, no reload) | Not separately reported; overall mobile direct + PWA use passed user validation |
| Photo/video/audio picker, preview, upload, thread blocks, attachment ids | Pass (fake file inputs via CDP + live typed/PTT turns) | Pass overall — user, 2026-12-27 (mobile direct + installed PWA; per-feature phone capture not individually logged) |
| Cellular Wi-Fi vs LTE end-of-speech → first audio | n/a | Not separately measured; mobile direct + installed PWA use confirmed by user over tailnet |

### Desktop evidence already recorded (2026-12-27)

- PTT roundtrip in headless Chrome (390×844, fake mic from
  `scratch/audio/asr_en.wav`): transcript "Mm-hmm. Oh, yeah, yeah.";
  companion reply; timings ASR 15 ms, Chat 1.43 s, TTS 269 ms, First audio
  1.71 s, Synth 2.57 s, Play 5.20 s, Cost $0.0003; 5.2 s playable audio clip;
  0 browser exceptions.
- Raw WS client PTT turn (15 s speech clip, live Granite+OpenCode+Qwen3-TTS
  on GPU 0): ASR 334.6 ms, Chat 1704.7 ms, TTS TTFA 274.2 ms, end-to-first-
  audio 2314.8 ms, 332,160 output frames (13.84 s), TTS total 7.01 s,
  cost $0.00029.
- Attachment turn: photo 640×480 + 2.0 s webm + 2.0 s wav uploaded
  (21,039 B / 22,070 B / 96,078 B), user bubble showed image/video/audio,
  companion reply Chat 3.74 s / First audio 4.01 s / Synth 3.90 s / Play
  7.76 s; a subsequent PTT turn with the photo attached succeeded; event log
  recorded `attachment.added` + `attachment_ids`.
- **HTTPS/Tailscale Serve desktop pass (2026-12-27, after Serve enable):**
  headless Chrome loaded `https://muppet1.tail6888d4.ts.net/` with fake
  microphone and completed a full PTT turn over WSS through Tailscale Serve:
  transcript "Mm-hmm. Oh, yeah, yeah. He was."; companion reply; timings
  ASR 86 ms, Chat 1.75 s, TTS 279 ms, First audio 2.12 s, Synth 4.20 s,
  Play 8.16 s, Cost $0.0001; 8.16 s audio clip; mic/playback waveforms
  animated; typed cancel -> idle; 0 browser errors. `curl -4` `/healthz` over
  HTTPS returned the expected JSON.
- Detailed notes/screenshots refs: `docs/implementation-notes.md` sections
  `sw-0jb.1`–`.5`; screenshots under untracked `.tmp/poc-voice-web/`.

### Android Chrome phone validation (user-validated 2026-12-27)

The user confirmed the web surface works out of the box on both desktop and
mobile, both **direct in the browser and installed as a standalone app**
(PWA). Phone/cellular-specific timings were not separately recorded, and the
phone was offline in `tailscale status` during the earlier automated pass
(the user validated on the live `https://muppet1.tail6888d4.ts.net/` URL).
The user noted occasional glitchy TTS / slight mispronunciations; this is
tracked as a TTS model/voice quality follow-up (not an app transport/UI
issue) — existing voice audition work is `sw-tts-nlt.3`. iOS Safari remains
a manual smoke check (standards-based / feature-detected, not blocked by
Chrome-only APIs).

First-use/repeat checklist for the phone:

1. Open `https://muppet1.tail6888d4.ts.net/` in Android Chrome; accept the
   microphone permission prompt. Chrome installs it as a standalone PWA via
   **Add to Home screen** (manifest `display: standalone`).
2. Tap PTT → speak → tap stop: verify Listening waveform, transcript bubble,
   Thinking indicator, companion reply, Speaking waveform + audible TTS with
   no static/clicks, timing footer. Tap Stop/Cancel mid-speech; tap PTT while
   speaking (should interrupt and start listening); start a New chat.
3. Attach a camera/gallery photo, a short video, and an audio clip; confirm
   pending chips upload (`ready`), then send with a typed/PTT turn and verify
   thumbnail/lightbox, inline video, audio chip in the thread. Confirm
   `attachment.added`/`attachment_ids` in the event log.
4. Repeat end-of-speech → first-audio on tailnet Wi-Fi and cellular (phone on
   LTE/VPN or tailnet cellular). Record stage timings, glitches, reconnects;
   if audio jitter is bad, tune the 80 ms lead / buffer constants in
   `crates/web/assets/app.js` or move to `.6` Opus-over-WS.
5. iOS Safari (family later): open over HTTPS; feature-detect AudioWorklet,
   hide speaker picker when `AudioContext.setSinkId` is missing, verify typed
   fallback and PTT; record results.

## 5. Troubleshooting

- **Serve not enabled** — see §3; run `tailscale serve status` (should show
  proxy) and `tailscale status` (phone online, MagicDNS name).
- **Hub fails to bind web port** — another listener on 8787; stop it
  (`media-hub --config ... system shutdown` or `ss -ltnp | grep 8787`) or
  change `[web] listen`. Loopback only is enforced by config validation.
- **Daemon not reachable** — `media-hub --config examples/poc-voice.toml
  doctor`, `system status`; ensure `media-hub serve` is running and socket
  path matches.
- **Loom/models not ready** — `media-hub --config examples/poc-voice.toml
  models status`; check `.tmp/poc-voice/serve.log`; one `loom-serve` with two
  deployments on `:18084` should report two `registration: ready`.
- **Mic permission denied / no mic** — must be HTTPS (Tailscale Serve) or
  `localhost`; grant browser permission; check Settings → Microphone; typed
  text remains available as fallback. AudioWorklet unsupported browsers get a
  clear toast and fallback to typed text.
- **No audio / echo** — check mute/volume, settings speaker picker (unsupported
  browsers hide it), headset/speaker output; companion mic capture uses
  echoCancellation/NS/AGC constraints plus browser AEC; close other apps
  holding the mic.
- **Attachments failing** — 413 means over 25 MiB per file, 415 unsupported
  MIME (allow-list JPEG/PNG/WebP/HEIC/HEIF, MP4/WebM/MOV, WAV/MPEG/MP4/OGG/
  Opus/WebM), 411 missing Content-Length (non-browser clients). Stored files:
  `~/.local/state/media-hub/attachments/<sha256>/`; no cloud upload.
- **Reset Serve** — `tailscale serve reset` (host admin action).
- **Security:** never enable Tailscale Funnel/public exposure for this
  no-auth v0 surface; tailnet-only + loopback is the intended exposure. Token
  auth is deferred (see `web-surface.md`).

## 6. Known limitations / follow-ups

- Phone and cellular validation plus physical iOS Safari check remain open;
  enable Tailscale Serve HTTPS first.
- `.6` Opus-over-WS (WebCodecs on Chrome, WASM libopus fallback for Safari)
  is the next codec step; `.7` WebRTC/Opus spike stays deferred.
- Attachment bytes are stored and referenced by id, but chat/vision models do
  not consume them yet (follow-up once a vision/LLM path is chosen).
- Jitter lead is fixed at 80 ms; no adaptive jitter buffer or server-side
  media transcoding in v0.
