// Companion web surface SPA — vanilla ES module, no build step.
// UI shell + message model + mock/live transport plumbing + Web Audio engine
// (AudioWorklet capture -> 24 kHz PCM16 frames, scheduled playback with
// jitter lead, analyser waveforms, volume/mute/echo/sink controls).

const PROTOCOL = 'mh.surface.v1';
const SURFACE_ID = 'web';
const INPUT_GEOMETRY = { sample_rate: 24000, channels: 1, format: 'pcm16' };
const OUTPUT_GEOMETRY = { sample_rate: 24000, channels: 1, format: 'pcm16' };
const FRAME_HEADER_BYTES = 24;
const SETTINGS_KEY = 'media-hub.web.settings.v1';
const DEMO = new URLSearchParams(location.search).has('demo');
const ATTACHMENTS_ENABLED = true;
const MAX_PENDING_ATTACHMENTS = 4;

const $ = (selector) => document.querySelector(selector);
const els = {
  app: $('#app'),
  brandDot: $('#brand-dot'),
  companionName: $('#companion-name'),
  stateLabel: $('#state-label'),
  connectionPill: $('#connection-pill'),
  backBtn: $('#back-btn'),
  newChatBtn: $('#new-chat-btn'),
  settingsBtn: $('#settings-btn'),
  conversation: $('#conversation'),
  thread: $('#thread'),
  typing: $('#typing'),
  waveforms: $('#waveforms'),
  micWaveCard: $('#mic-wave-card'),
  playbackWaveCard: $('#playback-wave-card'),
  micWave: $('#mic-wave'),
  playbackWave: $('#playback-wave'),
  attachBtn: $('#attach-btn'),
  pttBtn: $('#ptt-btn'),
  pttLabel: $('#ptt-label'),
  cancelBtn: $('#cancel-btn'),
  typedForm: $('#typed-form'),
  typedInput: $('#typed-input'),
  sendBtn: $('#send-btn'),
  composerHint: $('#composer-hint'),
  settingsBackdrop: $('#settings-backdrop'),
  settingsSheet: $('#settings-sheet'),
  settingsClose: $('#settings-close'),
  micSelect: $('#mic-select'),
  speakerSelect: $('#speaker-select'),
  speakerNote: $('#speaker-note'),
  volumeRange: $('#volume-range'),
  volumeValue: $('#volume-value'),
  muteToggle: $('#mute-toggle'),
  echoToggle: $('#echo-toggle'),
  noiseToggle: $('#noise-toggle'),
  agcToggle: $('#agc-toggle'),
  pttModeSelect: $('#ptt-mode-select'),
  hotmicToggle: $('#hotmic-toggle'),
  attachmentBackdrop: $('#attachment-backdrop'),
  attachmentSheet: $('#attachment-sheet'),
  attachmentClose: $('#attachment-close'),
  lightbox: $('#lightbox'),
  lightboxImg: $('#lightbox-img'),
  lightboxClose: $('#lightbox-close'),
  toast: $('#toast'),
  pendingAttachments: $('#pending-attachments'),
  cameraInput: $('#camera-input'),
  photoInput: $('#photo-input'),
  videoInput: $('#video-input'),
  audioInput: $('#audio-input'),
};

let idCounter = 0;
let toastTimer = null;
let transport = null;
let audioEngine = null;

const defaultSettings = () => ({
  micDeviceId: '',
  speakerDeviceId: '',
  volume: 1,
  muted: false,
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
  pttMode: 'toggle',
});

function loadSettings() {
  const settings = defaultSettings();
  try {
    const raw = localStorage.getItem(SETTINGS_KEY);
    if (raw) {
      const saved = JSON.parse(raw);
      if (saved && typeof saved === 'object') {
        if (typeof saved.micDeviceId === 'string') settings.micDeviceId = saved.micDeviceId;
        if (typeof saved.speakerDeviceId === 'string') settings.speakerDeviceId = saved.speakerDeviceId;
        if (typeof saved.volume === 'number' && Number.isFinite(saved.volume)) {
          settings.volume = Math.min(1, Math.max(0, saved.volume));
        }
        if (typeof saved.muted === 'boolean') settings.muted = saved.muted;
        if (typeof saved.echoCancellation === 'boolean') settings.echoCancellation = saved.echoCancellation;
        if (typeof saved.noiseSuppression === 'boolean') settings.noiseSuppression = saved.noiseSuppression;
        if (typeof saved.autoGainControl === 'boolean') settings.autoGainControl = saved.autoGainControl;
        if (saved.pttMode === 'toggle') settings.pttMode = saved.pttMode;
      }
    }
  } catch (_err) {
    // localStorage may be unavailable (private mode); defaults are fine.
  }
  return settings;
}

function saveSettings() {
  try {
    localStorage.setItem(SETTINGS_KEY, JSON.stringify(state.settings));
  } catch (_err) {
    // ignore quota/private-mode errors
  }
}

const state = {
  demo: DEMO,
  connection: DEMO ? 'online' : 'connecting',
  status: 'idle',
  surfaceId: SURFACE_ID,
  sessionId: null,
  generation: 0,
  currentTurnId: null,
  messages: [],
  pendingAttachments: [],
  turnAttachments: new Map(),
  pendingTimings: new Map(),
  settings: loadSettings(),
  companionName: 'Companion',
  speakerSupported: audioContextSinkSupported(),
};

function nextId(prefix = 'id') {
  idCounter += 1;
  return `${prefix}-${Date.now().toString(36)}-${idCounter}`;
}

function nowMs() {
  return Date.now();
}

function makeMessage(role, blocks, extra = {}) {
  return {
    id: nextId(role),
    role,
    turnId: null,
    generation: null,
    timestamp: nowMs(),
    blocks,
    held: null,
    timings: null,
    ...extra,
  };
}

function isNearBottom() {
  const el = els.conversation;
  return el.scrollHeight - el.scrollTop - el.clientHeight < 150;
}

function scrollToBottom() {
  els.conversation.scrollTop = els.conversation.scrollHeight;
}

function isOnline() {
  return state.connection === 'online';
}

// ---------------------------------------------------------------------------
// Transport interface + demo / WebSocket implementations
// ---------------------------------------------------------------------------

class DemoTransport {
  constructor(handlers) {
    this.handlers = handlers;
    this.timer = null;
    this.turn = 0;
    this.generation = 0;
    this.phase = 'idle';
    this.turnId = null;
    this.replyIndex = 0;
    this.replies = [
      'Noted. I would have a dry joke ready, but the demo model is on a coffee break.',
      "Here's the thing:\n```python\nprint('not spoken aloud')\n```",
      'That tracks. Even your backup plan has a backup plan.',
    ];
  }

  connect() {
    // The app sends `hello` right after creating the transport.
  }

  send(message) {
    if (!message || typeof message.type !== 'string') return false;
    const type = message.type;
    if (type === 'hello') {
      setTimeout(() => {
        this.handlers.onEvent({
          type: 'welcome',
          protocol: PROTOCOL,
          surface_id: SURFACE_ID,
          session_id: 'demo-session',
          codec: 'pcm16',
          streams: { input: 1, output: 2 },
          input: INPUT_GEOMETRY,
          output: OUTPUT_GEOMETRY,
          companion: state.companionName,
        });
      }, 40);
      return true;
    }
    if (type === 'new') {
      this.cancelTimers();
      this.generation += 1;
      this.phase = 'idle';
      this.turnId = null;
      this.emitState('idle');
      return true;
    }
    if (type === 'ptt.down') {
      if (this.phase === 'listening') return true;
      if (this.phase === 'speaking') {
        this.handlers.onEvent({ type: 'output.cancel', generation: this.generation, fade_ms: 50 });
      }
      this.beginTurn();
      this.phase = 'listening';
      this.emitState('listening');
      return true;
    }
    if (type === 'ptt.up') {
      if (this.phase !== 'listening') return true;
      this.startThinking('Demo spoken utterance: tell me something dry.');
      return true;
    }
    if (type === 'text.send') {
      const text = String(message.text || '').trim();
      if (!text) return true;
      if (this.phase === 'speaking') {
        this.handlers.onEvent({ type: 'output.cancel', generation: this.generation, fade_ms: 50 });
      }
      this.beginTurn();
      this.handlers.onEvent({
        type: 'transcript',
        turn_id: this.turnId,
        text,
        final: true,
        source: 'text',
      });
      this.startThinking(text, true);
      return true;
    }
    if (type === 'interrupt') {
      const wasSpeaking = this.phase === 'speaking';
      this.cancelTimers();
      this.generation += 1;
      this.phase = 'idle';
      if (wasSpeaking) {
        this.handlers.onEvent({ type: 'output.cancel', generation: this.generation - 1, fade_ms: 50 });
      }
      this.emitState('idle');
      return true;
    }
    if (type === 'playback.done' || type === 'ping') {
      if (type === 'ping') this.handlers.onEvent({ type: 'pong' });
      return true;
    }
    return false;
  }

  sendBinary(_bytes) {
    return true;
  }

  beginTurn() {
    this.cancelTimers();
    this.generation += 1;
    this.turn += 1;
    this.turnId = this.turn;
  }

  cancelTimers() {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
  }

  emitState(status) {
    this.handlers.onEvent({
      type: 'state',
      state: status,
      generation: this.generation,
      turn_id: this.turnId,
    });
  }

  startThinking(_prompt, alreadyTranscribed = false) {
    this.phase = 'thinking';
    this.emitState('thinking');
    this.timer = setTimeout(() => {
      if (this.phase !== 'thinking' || this.turnId == null) return;
      if (!alreadyTranscribed) {
        this.handlers.onEvent({
          type: 'transcript',
          turn_id: this.turnId,
          text: _prompt,
          final: true,
          source: 'asr',
          asr_ms: 28,
        });
      }
      const reply = this.replies[this.replyIndex % this.replies.length];
      this.replyIndex += 1;
      const held = reply.includes('```');
      this.handlers.onEvent({
        type: 'response.text',
        turn_id: this.turnId,
        generation: this.generation,
        text: reply,
        final: true,
        held: held ? true : undefined,
        offer: held
          ? `The muppet has responded with ${reply.length} characters of text. Do you want to hear it or ask for a summary?`
          : undefined,
        reason: held ? 'reply contains a code block' : undefined,
      });
      this.handlers.onEvent({
        type: 'turn.timing',
        turn_id: this.turnId,
        generation: this.generation,
        record_ms: 1820,
        asr_ms: alreadyTranscribed ? 0 : 28,
        chat_ms: 640,
        tts_ttfa_ms: 210,
        end_to_first_audio_ms: 930,
        tts_total_ms: 870,
        playback_ms: 1260,
        cost_usd: 0.0002,
        gate: held ? 'offer (reply contains a code block)' : 'speak',
        phrases: held ? 2 : 1,
        final: true,
      });
      this.phase = 'speaking';
      this.emitState('speaking');
      this.timer = setTimeout(() => {
        if (this.phase !== 'speaking' || this.turnId == null) return;
        this.phase = 'idle';
        this.emitState('idle');
      }, 1450);
    }, 620);
  }
}

class WsTransport {
  constructor(handlers) {
    this.handlers = handlers;
    this.ws = null;
    this.retry = 0;
    this.reconnectTimer = null;
    this.stopped = false;
  }

  connect() {
    this.stopped = false;
    this.openSocket();
  }

  openSocket() {
    if (this.stopped) return;
    if (this.ws && (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)) {
      return;
    }
    this.handlers.onConnection('connecting');
    const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const url = `${scheme}//${location.host}/ws`;
    let ws;
    try {
      ws = new WebSocket(url);
    } catch (err) {
      this.handlers.onConnection('offline');
      this.scheduleReconnect();
      return;
    }
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    ws.addEventListener('open', () => {
      if (this.ws !== ws) return;
      this.retry = 0;
      this.handlers.onConnection('online');
      this.send({
        type: 'hello',
        protocol: PROTOCOL,
        surface_id: SURFACE_ID,
        capabilities: {
          input: INPUT_GEOMETRY,
          output: OUTPUT_GEOMETRY,
          codecs: ['pcm16'],
          full_duplex: false,
        },
      });
    });
    ws.addEventListener('message', (event) => {
      if (this.ws !== ws) return;
      if (typeof event.data === 'string') {
        let msg;
        try {
          msg = JSON.parse(event.data);
        } catch (_err) {
          return;
        }
        this.handlers.onEvent(msg);
      } else if (event.data instanceof ArrayBuffer) {
        this.handlers.onBinary(new Uint8Array(event.data));
      } else if (event.data instanceof Blob) {
        event.data.arrayBuffer().then((buffer) => {
          if (this.ws === ws) this.handlers.onBinary(new Uint8Array(buffer));
        });
      }
    });
    ws.addEventListener('close', () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.handlers.onConnection('offline');
      this.scheduleReconnect();
    });
    ws.addEventListener('error', () => {
      // close fires afterwards and drives reconnect.
    });
  }

  scheduleReconnect() {
    if (this.stopped) return;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    const delay = Math.min(5000, 400 * 2 ** Math.min(this.retry, 4));
    this.retry += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.openSocket();
    }, delay);
  }

  send(message) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false;
    this.ws.send(JSON.stringify(message));
    return true;
  }

  sendBinary(bytes) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false;
    this.ws.send(bytes);
    return true;
  }

  close() {
    this.stopped = true;
    if (this.reconnectTimer) clearTimeout(this.reconnectTimer);
    if (this.ws) {
      try {
        this.ws.close();
      } catch (_err) {
        // ignore
      }
      this.ws = null;
    }
  }
}

function connectTransport() {
  if (transport) transport.close();
  const handlers = {
    onConnection(connection) {
      state.connection = connection;
      if (connection !== 'online') {
        state.status = 'idle';
        state.currentTurnId = null;
        if (audioEngine) audioEngine.cancelLocal();
      }
      renderChrome();
    },
    onEvent(msg) {
      handleServerEvent(msg);
    },
    onBinary(bytes) {
      handleBinaryFrame(bytes);
    },
  };
  transport = DEMO ? new DemoTransport(handlers) : new WsTransport(handlers);
  transport.connect();
  if (DEMO) {
    // DemoTransport answers hello with welcome.
    transport.send({
      type: 'hello',
      protocol: PROTOCOL,
      surface_id: SURFACE_ID,
      capabilities: {
        input: INPUT_GEOMETRY,
        output: OUTPUT_GEOMETRY,
        codecs: ['pcm16'],
        full_duplex: false,
      },
    });
  }
}

function sendClientEvent(message) {
  if (!isOnline() || !transport) {
    showToast('Not connected to the hub yet.', 'error');
    return false;
  }
  const sent = transport.send(message);
  if (!sent) showToast('Could not send to the hub.', 'error');
  return sent;
}

function handleBinaryFrame(bytes) {
  if (audioEngine) audioEngine.handleOutputFrame(bytes);
}

// ---------------------------------------------------------------------------
// Server event handling (shared by live WS and demo transport)
// ---------------------------------------------------------------------------

function handleServerEvent(msg) {
  if (!msg || typeof msg.type !== 'string') return;
  switch (msg.type) {
    case 'welcome': {
      state.connection = 'online';
      state.sessionId = msg.session_id || null;
      state.surfaceId = msg.surface_id || SURFACE_ID;
      if (typeof msg.companion === 'string' && msg.companion.trim()) {
        state.companionName = msg.companion;
      }
      renderChrome();
      break;
    }
    case 'state': {
      const next = msg.state;
      if (['idle', 'listening', 'thinking', 'speaking'].includes(next)) {
        state.status = next;
        if (typeof msg.generation === 'number') state.generation = msg.generation;
        const previousTurnId = state.currentTurnId;
        if (next === 'idle') {
          state.currentTurnId = null;
          if (previousTurnId != null) restoreTurnAttachmentsIfIncomplete(previousTurnId);
        } else if (msg.turn_id != null) {
          state.currentTurnId = msg.turn_id;
        }
        if (audioEngine && typeof audioEngine.onHubState === 'function') {
          audioEngine.onHubState(next, msg);
        }
      }
      renderChrome();
      break;
    }
    case 'attachment.added': {
      const turnId = msg.turn_id;
      const attachments = Array.isArray(msg.attachments) ? msg.attachments : [];
      if (turnId == null || attachments.length === 0) break;
      state.turnAttachments.set(turnId, attachments);
      let entry = state.messages.find((m) => m.role === 'user' && m.turnId === turnId);
      if (!entry) {
        entry = makeMessage('user', [], { turnId, source: 'pending' });
        state.messages.push(entry);
      }
      entry.attachments = attachments;
      const textBlock = (entry.blocks || []).find((block) => block.type === 'text');
      entry.blocks = [...(textBlock ? [textBlock] : []), ...attachmentBlocks(attachments)];
      state.currentTurnId = turnId;
      renderThread(true);
      renderChrome();
      break;
    }
    case 'transcript': {
      if (msg.generation != null && msg.generation < state.generation) break;
      const turnId = msg.turn_id;
      if (turnId == null) break;
      const attachments = Array.isArray(msg.attachments)
        ? msg.attachments
        : state.turnAttachments.get(turnId) || [];
      let entry = state.messages.find((m) => m.role === 'user' && m.turnId === turnId);
      if (!entry) {
        entry = makeMessage('user', [], {
          turnId,
          source: msg.source || 'asr',
        });
        state.messages.push(entry);
      }
      entry.source = msg.source || entry.source || 'asr';
      entry.attachments = attachments;
      entry.blocks = [
        { type: 'text', text: String(msg.text || '') },
        ...attachmentBlocks(attachments),
      ];
      state.turnAttachments.delete(turnId);
      state.currentTurnId = turnId;
      renderThread(true);
      renderChrome();
      break;
    }
    case 'response.text': {
      if (msg.generation != null && msg.generation < state.generation) break;
      const turnId = msg.turn_id;
      if (turnId == null) break;
      const text = String(msg.text || '');
      let entry = state.messages.find((m) => m.role === 'companion' && m.turnId === turnId);
      if (!entry) {
        entry = makeMessage('companion', [], {
          turnId,
          generation: msg.generation ?? null,
        });
        state.messages.push(entry);
      }
      const held = msg.held === true || typeof msg.held === 'string';
      if (held) {
        const fullText = typeof msg.held === 'string' ? msg.held : text;
        entry.blocks = [];
        entry.held = {
          fullText,
          offer: msg.offer || null,
          reason: msg.reason || null,
        };
      } else {
        entry.held = null;
        entry.blocks = [{ type: 'text', text }];
      }
      const pending = state.pendingTimings.get(turnId);
      if (pending) {
        entry.timings = { ...(entry.timings || {}), ...pending };
        state.pendingTimings.delete(turnId);
      }
      state.currentTurnId = turnId;
      renderThread(true);
      renderChrome();
      break;
    }
    case 'turn.timing': {
      const turnId = msg.turn_id;
      if (turnId == null) break;
      const patch = {};
      const keys = [
        'record_ms',
        'asr_ms',
        'chat_ms',
        'tts_ttfa_ms',
        'end_to_first_audio_ms',
        'tts_total_ms',
        'playback_ms',
        'cost_usd',
        'input_tokens',
        'output_tokens',
        'gate',
        'phrases',
        'session_id',
      ];
      for (const key of keys) {
        if (msg[key] !== undefined && msg[key] !== null) patch[key] = msg[key];
      }
      const entry = state.messages.find((m) => m.role === 'companion' && m.turnId === turnId);
      if (entry) {
        entry.timings = { ...(entry.timings || {}), ...patch };
      } else {
        state.pendingTimings.set(turnId, {
          ...(state.pendingTimings.get(turnId) || {}),
          ...patch,
        });
      }
      renderThread(false);
      if (msg.final === true && audioEngine) {
        const generation = msg.generation != null ? msg.generation : state.generation;
        const clip = audioEngine.finalizeTurnAudio(generation, turnId, patch.playback_ms);
        if (clip) {
          const companion = state.messages.find((m) => m.role === 'companion' && m.turnId === turnId);
          if (companion) {
            companion.blocks = [
              ...(companion.blocks || []).filter((block) => block.type !== 'audio'),
              { type: 'audio', src: clip.url, duration_ms: clip.durationMs },
            ];
            renderThread(true);
          }
        }
        audioEngine.markTtsComplete(generation);
      }
      break;
    }
    case 'output.cancel': {
      if (audioEngine && typeof audioEngine.cancelOutput === 'function') {
        audioEngine.cancelOutput(msg.generation, msg.fade_ms ?? 50);
      }
      break;
    }
    case 'error': {
      showToast(msg.message ? String(msg.message) : 'Hub error.', 'error');
      if (msg.turn_id != null) {
        const entry = state.messages.find((m) => m.role === 'user' && m.turnId === msg.turn_id);
        if (entry && !(entry.blocks || []).some((block) => block.type === 'text')) {
          const attachments = entry.attachments || state.turnAttachments.get(msg.turn_id) || [];
          state.messages = state.messages.filter((message) => message !== entry);
          state.turnAttachments.delete(msg.turn_id);
          if (attachments.length) restorePendingAttachmentInfos(attachments);
          renderThread(false);
          renderChrome();
        }
      }
      break;
    }
    case 'pong': {
      break;
    }
    default:
      break;
  }
}

// ---------------------------------------------------------------------------
// Framing / WAV helpers + Web Audio engine
// ---------------------------------------------------------------------------

function audioContextSinkSupported() {
  const Ctor = window.AudioContext || window.webkitAudioContext;
  return !!(Ctor && 'setSinkId' in Ctor.prototype);
}

function encodeFrameHeader({
  kind,
  format = 1,
  channels = 1,
  sampleRate = 24000,
  streamId,
  generation,
  startFrame = 0,
}) {
  const bytes = new Uint8Array(FRAME_HEADER_BYTES);
  const view = new DataView(bytes.buffer);
  view.setUint8(0, 1);
  view.setUint8(1, kind);
  view.setUint8(2, format);
  view.setUint8(3, channels);
  view.setUint32(4, sampleRate, true);
  view.setUint32(8, streamId, true);
  view.setUint32(12, generation >>> 0, true);
  const lo = startFrame >>> 0;
  const hi = Math.floor(startFrame / 0x100000000) >>> 0;
  view.setUint32(16, lo, true);
  view.setUint32(20, hi, true);
  return bytes;
}

function decodeFrameHeader(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, FRAME_HEADER_BYTES);
  const lo = view.getUint32(16, true);
  const hi = view.getUint32(20, true);
  return {
    version: view.getUint8(0),
    kind: view.getUint8(1),
    format: view.getUint8(2),
    channels: view.getUint8(3),
    sampleRate: view.getUint32(4, true),
    streamId: view.getUint32(8, true),
    generation: view.getUint32(12, true),
    startFrame: hi * 4294967296 + lo,
  };
}

function writeAscii(view, offset, text) {
  for (let i = 0; i < text.length; i += 1) view.setUint8(offset + i, text.charCodeAt(i));
}

function buildPcm16WavBlob(chunks, sampleRate = 24000) {
  let dataBytes = 0;
  for (const chunk of chunks) dataBytes += chunk.length;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);
  const bytes = new Uint8Array(buffer);
  writeAscii(view, 0, 'RIFF');
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(view, 8, 'WAVE');
  writeAscii(view, 12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeAscii(view, 36, 'data');
  view.setUint32(40, dataBytes, true);
  let offset = 44;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return new Blob([buffer], { type: 'audio/wav' });
}

function stopMediaStream(stream) {
  if (!stream || typeof stream.getTracks !== 'function') return;
  for (const track of stream.getTracks()) {
    try {
      track.stop();
    } catch (_err) {
      // ignore
    }
  }
}

function microphoneErrorMessage(err) {
  const name = err && err.name ? err.name : '';
  if (name === 'NotAllowedError' || name === 'SecurityError') {
    return 'Microphone permission was denied. Allow microphone access or type below.';
  }
  if (name === 'NotFoundError') return 'No microphone was found. Check your input device or type below.';
  if (name === 'OverconstrainedError') return 'The selected microphone is unavailable. Choose System default in Settings.';
  if (name === 'NotReadableError') return 'The microphone is busy or unavailable. Close other apps using it or type below.';
  if (name === 'NotSupportedError') return err.message || 'Microphone capture is not supported in this browser.';
  return (err && err.message) || 'Could not start microphone capture. Type below as a fallback.';
}

class AudioEngine {
  constructor(callbacks = {}) {
    this.onPlaybackDone = callbacks.onPlaybackDone || null;
    this.onCaptureError = callbacks.onCaptureError || null;
    this.onNotice = callbacks.onNotice || null;
    this.onDevicesChanged = callbacks.onDevicesChanged || null;
    this.settings = { ...state.settings };

    this.ctx = null;
    this.playbackGain = null;
    this.playbackAnalyser = null;
    this.captureSink = null;
    this.appliedSinkId = null;
    this.workletReady = false;
    this.workletLoading = null;

    this.capturing = false;
    this.captureGeneration = 0;
    this.captureTurnId = null;
    this.captureToken = 0;
    this.micRequest = null;
    this.micStream = null;
    this.micSource = null;
    this.micCaptureNode = null;
    this.micAnalyser = null;
    this.inputStartFrame = 0;
    this.pendingFlushResolve = null;

    this.playbackGeneration = null;
    this.ttsCompleteGeneration = null;
    this.reportedPlaybackGeneration = null;
    this.activeSources = new Set();
    this.nextPlaybackTime = null;
    this.outputPcmChunks = [];
    this.outputFramesReceived = 0;
    this.expectedNextStartFrame = null;
    this.reducedMotion = !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
    this.waveRaf = null;
    this._waveData = null;
  }

  notify(message) {
    if (this.onNotice) this.onNotice(message);
  }

  applySettings(settings) {
    this.settings = { ...settings };
    if (this.ctx && this.playbackGain) {
      const target = this.settings.muted ? 0 : this.settings.volume;
      const now = this.ctx.currentTime;
      try {
        this.playbackGain.gain.cancelScheduledValues(now);
        this.playbackGain.gain.setTargetAtTime(target, now, 0.015);
      } catch (_err) {
        this.playbackGain.gain.value = target;
      }
    }
    this.applySinkId();
  }

  unlock() {
    try {
      const ctx = this.ensureContext();
      if (ctx.state === 'suspended') ctx.resume().catch(() => {});
    } catch (_err) {
      // ensureContext reports a clear error when capture/playback needs it.
    }
  }

  ensureContext() {
    if (this.ctx) return this.ctx;
    const Ctor = window.AudioContext || window.webkitAudioContext;
    if (!Ctor) throw new Error('Web Audio is not supported in this browser.');
    this.ctx = new Ctor({ latencyHint: 'interactive' });
    this.playbackGain = this.ctx.createGain();
    const target = this.settings.muted ? 0 : this.settings.volume;
    this.playbackGain.gain.value = target;
    this.playbackAnalyser = this.ctx.createAnalyser();
    this.playbackAnalyser.fftSize = 512;
    this.playbackAnalyser.smoothingTimeConstant = 0.65;
    this.playbackGain.connect(this.playbackAnalyser);
    this.playbackAnalyser.connect(this.ctx.destination);
    // Silent sink keeps capture worklet/analyser processing without letting
    // the microphone reach the speakers (no acoustic feedback).
    this.captureSink = this.ctx.createGain();
    this.captureSink.gain.value = 0;
    this.captureSink.connect(this.ctx.destination);
    this.applySinkId();
    return this.ctx;
  }

  applySinkId() {
    if (!this.ctx || typeof this.ctx.setSinkId !== 'function') return;
    const desired = this.settings.speakerDeviceId || '';
    if (this.appliedSinkId === desired) return;
    this.appliedSinkId = desired;
    this.ctx.setSinkId(desired).catch((err) => {
      this.appliedSinkId = null;
      this.notify(`Could not switch speaker: ${(err && err.message) || 'unsupported device'}`);
    });
  }

  prepareForSpeech() {
    try {
      const ctx = this.ensureContext();
      if (ctx.state === 'suspended') ctx.resume().catch(() => {});
    } catch (_err) {
      return;
    }
    // Warm the microphone permission/stream inside the user gesture (Safari
    // requires activation); capture actually starts when the hub confirms
    // the listening turn.
    this.prewarmMic();
  }

  prewarmMic() {
    if (this.capturing || this.micRequest) return;
    const req = { cancelled: false, promise: null, stream: null };
    req.promise = this.acquireMicStream().then((stream) => {
      req.stream = stream;
      if (req.cancelled) stopMediaStream(stream);
      return stream;
    });
    req.promise.catch(() => {});
    this.micRequest = req;
  }

  acquireMicStream() {
    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
      return Promise.reject(
        Object.assign(
          new Error('Microphone capture is not available in this browser (HTTPS required).'),
          { name: 'NotSupportedError' },
        ),
      );
    }
    const settings = this.settings;
    const audio = {
      echoCancellation: !!settings.echoCancellation,
      noiseSuppression: !!settings.noiseSuppression,
      autoGainControl: !!settings.autoGainControl,
      channelCount: 1,
    };
    if (settings.micDeviceId) audio.deviceId = { exact: settings.micDeviceId };
    return navigator.mediaDevices.getUserMedia({ audio, video: false });
  }

  cancelPendingMic() {
    this.captureToken += 1;
    const req = this.micRequest;
    this.micRequest = null;
    if (req) {
      req.cancelled = true;
      if (req.stream) stopMediaStream(req.stream);
      else if (req.promise) req.promise.then(stopMediaStream).catch(() => {});
    }
  }

  async ensureWorklet() {
    if (this.workletReady) return;
    if (!this.ctx || !this.ctx.audioWorklet || typeof this.ctx.audioWorklet.addModule !== 'function') {
      throw Object.assign(
        new Error('AudioWorklet is not supported in this browser. Use typed text or a newer browser.'),
        { name: 'NotSupportedError' },
      );
    }
    if (!this.workletLoading) {
      this.workletLoading = this.ctx.audioWorklet
        .addModule('/audio-worklet.js')
        .then(() => {
          this.workletReady = true;
        })
        .finally(() => {
          this.workletLoading = null;
        });
    }
    await this.workletLoading;
  }

  async startCapture(generation, turnId) {
    this.ensureContext();
    if (this.ctx.state === 'suspended') {
      try {
        await this.ctx.resume();
      } catch (_err) {
        // Playback/capture will surface an error if the context stays locked.
      }
    }
    const req = this.micRequest;
    this.micRequest = null;
    const token = ++this.captureToken;
    let stream = null;
    try {
      stream = req ? await req.promise : await this.acquireMicStream();
      if (req && req.cancelled) {
        if (token === this.captureToken) this.captureToken += 1;
        stopMediaStream(stream);
        return;
      }
      if (token !== this.captureToken) {
        stopMediaStream(stream);
        return;
      }
      await this.ensureWorklet();
      if (token !== this.captureToken) {
        stopMediaStream(stream);
        return;
      }
      const ctx = this.ctx;
      const source = ctx.createMediaStreamSource(stream);
      const node = new AudioWorkletNode(ctx, 'capture-processor', {
        numberOfInputs: 1,
        numberOfOutputs: 1,
        channelCount: 1,
        channelCountMode: 'explicit',
      });
      const micAnalyser = ctx.createAnalyser();
      micAnalyser.fftSize = 512;
      micAnalyser.smoothingTimeConstant = 0.65;
      source.connect(node);
      source.connect(micAnalyser);
      node.connect(this.captureSink);
      micAnalyser.connect(this.captureSink);
      node.port.onmessage = (event) => this.handleWorkletMessage(event.data, token, generation);
      this.micStream = stream;
      this.micSource = source;
      this.micCaptureNode = node;
      this.micAnalyser = micAnalyser;
      this.capturing = true;
      this.captureGeneration = generation;
      this.captureTurnId = turnId;
      this.inputStartFrame = 0;
      this.pendingFlushResolve = null;
      node.port.postMessage({ type: 'start' });
      this.ensureWaveLoop();
      if (this.onDevicesChanged) this.onDevicesChanged();
    } catch (err) {
      stopMediaStream(stream);
      if (token === this.captureToken) {
        this.cleanupCapture();
        const message = microphoneErrorMessage(err);
        if (this.onCaptureError) this.onCaptureError(message);
      }
    }
  }

  handleWorkletMessage(message, token, generation) {
    if (!message || token !== this.captureToken) return;
    if (message.type === 'pcm') {
      if (!this.capturing || generation !== this.captureGeneration) return;
      let pcm;
      if (message.pcm instanceof Int16Array) pcm = message.pcm;
      else if (message.pcm instanceof ArrayBuffer) pcm = new Int16Array(message.pcm);
      else if (ArrayBuffer.isView(message.pcm)) {
        pcm = new Int16Array(message.pcm.buffer, message.pcm.byteOffset, Math.floor(message.pcm.byteLength / 2));
      } else {
        return;
      }
      if (pcm.length === 0) return;
      const bytes = new Uint8Array(pcm.buffer, pcm.byteOffset, pcm.byteLength);
      const header = encodeFrameHeader({
        kind: 1,
        streamId: 1,
        generation,
        startFrame: this.inputStartFrame,
      });
      const frame = new Uint8Array(FRAME_HEADER_BYTES + bytes.length);
      frame.set(header, 0);
      frame.set(bytes, FRAME_HEADER_BYTES);
      if (transport && typeof transport.sendBinary === 'function') transport.sendBinary(frame);
      this.inputStartFrame += pcm.length * 2;
    } else if (message.type === 'flushed') {
      const resolve = this.pendingFlushResolve;
      this.pendingFlushResolve = null;
      if (resolve) resolve();
    }
  }

  stopCapture() {
    if (!this.capturing) {
      this.cancelPendingMic();
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      if (this.pendingFlushResolve) {
        resolve();
        return;
      }
      let finished = false;
      const finish = () => {
        if (finished) return;
        finished = true;
        this.pendingFlushResolve = null;
        this.cleanupCapture();
        resolve();
      };
      this.pendingFlushResolve = finish;
      try {
        this.micCaptureNode.port.postMessage({ type: 'flush' });
      } catch (_err) {
        finish();
        return;
      }
      setTimeout(finish, 250);
    });
  }

  cleanupCapture() {
    this.capturing = false;
    this.captureToken += 1;
    this.pendingFlushResolve = null;
    const node = this.micCaptureNode;
    const source = this.micSource;
    const analyser = this.micAnalyser;
    const stream = this.micStream;
    this.micCaptureNode = null;
    this.micSource = null;
    this.micAnalyser = null;
    this.micStream = null;
    this.captureTurnId = null;
    if (node) {
      try {
        node.port.onmessage = null;
      } catch (_err) {
        // ignore
      }
      try {
        node.disconnect();
      } catch (_err) {
        // ignore
      }
    }
    if (source) {
      try {
        source.disconnect();
      } catch (_err) {
        // ignore
      }
    }
    if (analyser) {
      try {
        analyser.disconnect();
      } catch (_err) {
        // ignore
      }
    }
    stopMediaStream(stream);
    this.maybeStopWaveLoop();
  }

  cancelLocal() {
    this.cancelPendingMic();
    if (this.capturing) {
      try {
        this.micCaptureNode.port.postMessage({ type: 'stop' });
      } catch (_err) {
        // ignore
      }
      this.cleanupCapture();
    }
    this.stopPlayback(50);
  }

  onHubState(status, msg) {
    if (status === 'listening') {
      if (!this.capturing) {
        const generation = typeof msg.generation === 'number' ? msg.generation : state.generation;
        const turnId = msg.turn_id != null ? msg.turn_id : state.currentTurnId;
        this.startCapture(generation, turnId);
      }
      return;
    }
    if (this.capturing) {
      // Hub left listening without our ptt.up flush (interrupt/error/new).
      this.cancelLocal();
      return;
    }
    if (this.micRequest) this.cancelPendingMic();
    if (status === 'idle') this.resetAfterIdle();
  }

  resetAfterIdle() {
    this.playbackGeneration = null;
    this.ttsCompleteGeneration = null;
    this.reportedPlaybackGeneration = null;
    this.outputPcmChunks = [];
    this.outputFramesReceived = 0;
    this.nextPlaybackTime = null;
    this.expectedNextStartFrame = null;
    this.maybeStopWaveLoop();
  }

  handleOutputFrame(bytes) {
    if (!bytes || bytes.length < FRAME_HEADER_BYTES) return;
    const header = decodeFrameHeader(bytes);
    if (
      header.version !== 1 ||
      header.kind !== 2 ||
      header.format !== 1 ||
      header.channels !== 1 ||
      header.sampleRate !== 24000
    ) {
      return;
    }
    if (header.generation < state.generation) return; // stale output frame
    if (this.playbackGeneration !== null && header.generation !== this.playbackGeneration) {
      if (header.generation < this.playbackGeneration) return;
      this.stopPlayback(0);
    }
    if (this.playbackGeneration === null) {
      this.playbackGeneration = header.generation;
      this.ttsCompleteGeneration = null;
      this.reportedPlaybackGeneration = null;
      this.outputPcmChunks = [];
      this.outputFramesReceived = 0;
      this.expectedNextStartFrame = null;
      this.nextPlaybackTime = null;
    }
    const payload = bytes.subarray(FRAME_HEADER_BYTES);
    const evenLen = payload.length - (payload.length % 2);
    if (evenLen <= 0) return;
    const frames24 = evenLen / 2;
    let ctx;
    try {
      ctx = this.ensureContext();
    } catch (err) {
      this.notify((err && err.message) || 'Web Audio unavailable.');
      return;
    }
    if (ctx.state === 'suspended') ctx.resume().catch(() => {});
    const pcmBytes = payload.slice(0, evenLen);
    this.outputPcmChunks.push(pcmBytes);
    if (this.expectedNextStartFrame != null && header.startFrame > this.expectedNextStartFrame) {
      const gapFrames48 = header.startFrame - this.expectedNextStartFrame;
      if (gapFrames48 < 48000 * 30 && this.nextPlaybackTime != null) {
        this.nextPlaybackTime += gapFrames48 / 48000;
      }
    }
    this.expectedNextStartFrame = header.startFrame + frames24 * 2;
    const buffer = ctx.createBuffer(1, frames24, 24000);
    const channel = buffer.getChannelData(0);
    const view = new DataView(pcmBytes.buffer, pcmBytes.byteOffset, evenLen);
    for (let i = 0; i < frames24; i += 1) {
      const sample = view.getInt16(i * 2, true);
      channel[i] = sample < 0 ? sample / 32768 : sample / 32767;
    }
    const now = ctx.currentTime;
    const lead = 0.08;
    if (this.nextPlaybackTime == null || this.nextPlaybackTime < now + 0.02) {
      this.nextPlaybackTime = now + lead;
    }
    const sourceGain = ctx.createGain();
    sourceGain.gain.value = 1;
    const source = ctx.createBufferSource();
    source.buffer = buffer;
    source.connect(sourceGain);
    sourceGain.connect(this.playbackGain);
    const startAt = Math.max(this.nextPlaybackTime, now + 0.015);
    const entry = { source, gain: sourceGain, duration: buffer.duration, generation: header.generation };
    this.activeSources.add(entry);
    source.onended = () => {
      this.activeSources.delete(entry);
      try {
        source.disconnect();
      } catch (_err) {
        // ignore
      }
      try {
        sourceGain.disconnect();
      } catch (_err) {
        // ignore
      }
      this.maybeReportPlaybackDone();
      this.maybeStopWaveLoop();
    };
    try {
      source.start(startAt);
    } catch (_err) {
      this.activeSources.delete(entry);
      this.notify('Playback failed to start.');
      return;
    }
    this.nextPlaybackTime = startAt + buffer.duration;
    this.outputFramesReceived += frames24;
    this.ensureWaveLoop();
  }

  stopPlayback(fadeMs = 50) {
    const ctx = this.ctx;
    const now = ctx ? ctx.currentTime : 0;
    const fadeSeconds = Math.max(0, Number(fadeMs) || 0) / 1000;
    for (const entry of Array.from(this.activeSources)) {
      try {
        if (fadeSeconds > 0 && entry.gain) {
          const param = entry.gain.gain;
          param.cancelScheduledValues(now);
          param.setValueAtTime(param.value, now);
          param.linearRampToValueAtTime(0, now + fadeSeconds);
        }
        entry.source.stop(fadeSeconds > 0 ? now + fadeSeconds : now);
      } catch (_err) {
        try {
          entry.source.stop();
        } catch (_stopErr) {
          // ignore
        }
      }
      if (fadeSeconds <= 0) this.activeSources.delete(entry);
    }
    this.playbackGeneration = null;
    this.ttsCompleteGeneration = null;
    this.reportedPlaybackGeneration = null;
    this.nextPlaybackTime = null;
    this.outputPcmChunks = [];
    this.outputFramesReceived = 0;
    this.expectedNextStartFrame = null;
    this.maybeStopWaveLoop();
  }

  cancelOutput(generation, fadeMs = 50) {
    if (generation != null && this.playbackGeneration != null && generation !== this.playbackGeneration) {
      return;
    }
    if (this.playbackGeneration != null || this.activeSources.size > 0) {
      this.stopPlayback(fadeMs);
    }
  }

  finalizeTurnAudio(generation, turnId, playbackMs) {
    if (generation != null && this.playbackGeneration !== null && generation !== this.playbackGeneration) {
      return null;
    }
    if (this.outputPcmChunks.length === 0) return null;
    const blob = buildPcm16WavBlob(this.outputPcmChunks, 24000);
    const url = URL.createObjectURL(blob);
    const numericPlayback = Number(playbackMs);
    const durationMs =
      playbackMs != null && Number.isFinite(numericPlayback)
        ? numericPlayback
        : this.outputFramesReceived / 24;
    this.outputPcmChunks = [];
    return { url, durationMs, turnId };
  }

  markTtsComplete(generation) {
    if (this.playbackGeneration === generation) {
      this.ttsCompleteGeneration = generation;
      this.maybeReportPlaybackDone();
    }
  }

  maybeReportPlaybackDone() {
    const generation = this.playbackGeneration;
    if (generation == null || this.ttsCompleteGeneration !== generation) return;
    if (this.reportedPlaybackGeneration === generation) return;
    if (this.activeSources.size > 0) return;
    this.reportedPlaybackGeneration = generation;
    const framesPlayed = this.outputFramesReceived * 2;
    if (this.onPlaybackDone) this.onPlaybackDone(generation, framesPlayed);
  }

  isWaveActive() {
    return this.capturing || this.activeSources.size > 0;
  }

  ensureWaveLoop() {
    if (this.reducedMotion) {
      this.drawWaves();
      return;
    }
    if (this.waveRaf != null) return;
    const tick = () => {
      this.waveRaf = null;
      if (!this.isWaveActive()) {
        this.drawIdleWaves();
        return;
      }
      this.drawWaves();
      this.waveRaf = requestAnimationFrame(tick);
    };
    this.waveRaf = requestAnimationFrame(tick);
  }

  maybeStopWaveLoop() {
    if (this.isWaveActive()) return;
    if (this.waveRaf != null) {
      cancelAnimationFrame(this.waveRaf);
      this.waveRaf = null;
    }
    this.drawIdleWaves();
  }

  drawIdleWaves() {
    if (els.micWave) drawWavePlaceholder(els.micWave, '#5d6a82', false);
    if (els.playbackWave) drawWavePlaceholder(els.playbackWave, '#5d6a82', false);
  }

  drawWaves() {
    if (this.capturing && this.micAnalyser) {
      this.drawAnalyserWave(els.micWave, this.micAnalyser, '#ff8b95');
    } else if (els.micWave) {
      drawWavePlaceholder(els.micWave, '#5d6a82', false);
    }
    if (this.activeSources.size > 0 && this.playbackAnalyser) {
      this.drawAnalyserWave(els.playbackWave, this.playbackAnalyser, '#8da2ff');
    } else if (els.playbackWave) {
      drawWavePlaceholder(els.playbackWave, '#5d6a82', false);
    }
  }

  sizeCanvas(canvas) {
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const rect = canvas.getBoundingClientRect();
    const width = Math.max(1, Math.round((rect.width || 240) * dpr));
    const height = Math.max(1, Math.round((rect.height || 28) * dpr));
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    return { ctx: canvas.getContext('2d'), width, height, dpr };
  }

  drawAnalyserWave(canvas, analyser, color) {
    if (!canvas || !analyser) return;
    const { ctx, width, height, dpr } = this.sizeCanvas(canvas);
    if (!ctx) return;
    if (!this._waveData || this._waveData.length !== analyser.fftSize) {
      this._waveData = new Uint8Array(analyser.fftSize);
    }
    analyser.getByteTimeDomainData(this._waveData);
    ctx.clearRect(0, 0, width, height);
    const bars = Math.max(18, Math.floor(width / (6 * dpr)));
    const bucket = Math.max(1, Math.floor(this._waveData.length / bars));
    const gap = width / bars;
    const barWidth = Math.max(1.5 * dpr, gap * 0.42);
    ctx.fillStyle = color;
    ctx.globalAlpha = 0.92;
    for (let b = 0; b < bars; b += 1) {
      let peak = 0;
      for (let i = 0; i < bucket; i += 1) {
        const idx = b * bucket + i;
        if (idx >= this._waveData.length) break;
        const dev = Math.abs(this._waveData[idx] - 128) / 128;
        if (dev > peak) peak = dev;
      }
      const level = Math.max(0.08, Math.min(1, peak * 1.6));
      const barHeight = Math.max(1.5 * dpr, height * level);
      const x = b * gap + (gap - barWidth) / 2;
      const y = (height - barHeight) / 2;
      if (typeof ctx.roundRect === 'function') {
        ctx.beginPath();
        ctx.roundRect(x, y, barWidth, barHeight, barWidth / 2);
        ctx.fill();
      } else {
        ctx.fillRect(x, y, barWidth, barHeight);
      }
    }
  }
}

// ---------------------------------------------------------------------------
// UI actions
// ---------------------------------------------------------------------------

function busyStatus() {
  return state.status === 'listening' || state.status === 'thinking' || state.status === 'speaking';
}

function pttToggle() {
  if (!isOnline()) {
    showToast('Not connected to the hub yet.', 'error');
    return;
  }
  if (state.status === 'listening') {
    const maybePromise = audioEngine && typeof audioEngine.stopCapture === 'function'
      ? audioEngine.stopCapture()
      : null;
    if (maybePromise && typeof maybePromise.then === 'function') {
      maybePromise.then(() => {
        sendClientEvent({ type: 'ptt.up' });
      }).catch(() => {
        sendClientEvent({ type: 'ptt.up' });
      });
    } else {
      sendClientEvent({ type: 'ptt.up' });
    }
    return;
  }
  if (state.status === 'thinking') return;
  if (state.status === 'speaking') {
    const attachments = takePendingAttachmentsForSend();
    if (attachments === null) return;
    if (audioEngine) {
      audioEngine.cancelOutput(null, 50);
      if (typeof audioEngine.prepareForSpeech === 'function') audioEngine.prepareForSpeech();
    }
    const message = { type: 'ptt.down' };
    if (attachments.length) message.attachments = attachments;
    sendClientEvent(message);
    return;
  }
  const attachments = takePendingAttachmentsForSend();
  if (attachments === null) return;
  if (audioEngine && typeof audioEngine.prepareForSpeech === 'function') {
    audioEngine.prepareForSpeech();
  }
  const message = { type: 'ptt.down' };
  if (attachments.length) message.attachments = attachments;
  sendClientEvent(message);
}

function cancelCurrent() {
  if (!busyStatus()) return;
  if (audioEngine && typeof audioEngine.cancelLocal === 'function') {
    audioEngine.cancelLocal();
  }
  sendClientEvent({ type: 'interrupt' });
}

function newChat() {
  if (audioEngine && typeof audioEngine.cancelLocal === 'function') {
    audioEngine.cancelLocal();
  }
  if (isOnline()) transport.send({ type: 'new' });
  for (const entry of state.pendingAttachments) {
    if (entry.abort) entry.abort.abort();
    if (entry.previewUrl && entry.previewUrl.startsWith('blob:')) URL.revokeObjectURL(entry.previewUrl);
  }
  state.pendingAttachments = [];
  state.turnAttachments.clear();
  renderPendingAttachments();
  state.messages = [];
  state.pendingTimings.clear();
  state.currentTurnId = null;
  state.status = 'idle';
  renderThread(true);
  renderChrome();
}

function submitTyped(event) {
  if (event) event.preventDefault();
  const text = els.typedInput.value.trim();
  if (!text) return;
  if (state.status === 'listening' || state.status === 'thinking') {
    showToast('Finish or cancel the current turn first.', 'error');
    return;
  }
  if (!isOnline()) {
    showToast('Not connected to the hub yet.', 'error');
    return;
  }
  const attachments = takePendingAttachmentsForSend();
  if (attachments === null) return;
  if (state.status === 'speaking') {
    if (audioEngine && typeof audioEngine.cancelLocal === 'function') audioEngine.cancelLocal();
  }
  if (audioEngine && typeof audioEngine.unlock === 'function') audioEngine.unlock();
  els.typedInput.value = '';
  updateSendButton();
  const message = { type: 'text.send', text };
  if (attachments.length) message.attachments = attachments;
  sendClientEvent(message);
}

function showToast(message, kind = 'info') {
  els.toast.textContent = message;
  els.toast.classList.remove('hidden', 'toast-error');
  if (kind === 'error') els.toast.classList.add('toast-error');
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    els.toast.classList.add('hidden');
  }, 3600);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

function renderChrome() {
  const status = isOnline() ? state.status : state.connection === 'connecting' ? 'connecting' : 'offline';
  els.companionName.textContent = state.companionName;

  let pillText = 'Connecting';
  let pillClass = 'pill pill-connecting';
  if (state.demo && state.connection === 'online') {
    pillText = 'Demo';
    pillClass = 'pill pill-demo';
  } else if (state.connection === 'online') {
    pillText = 'Online';
    pillClass = 'pill pill-online';
  } else if (state.connection === 'offline') {
    pillText = 'Offline';
    pillClass = 'pill pill-offline';
  }
  els.connectionPill.textContent = pillText;
  els.connectionPill.className = pillClass;

  const stateNames = {
    idle: 'Idle',
    listening: 'Listening',
    thinking: 'Thinking',
    speaking: 'Speaking',
    connecting: 'Connecting',
    offline: 'Offline',
  };
  const labelState = status === 'connecting' || status === 'offline' ? status : state.status;
  els.stateLabel.textContent = stateNames[labelState] || 'Idle';
  els.brandDot.className = `brand-dot state-${labelState}`;

  // Header back / new chat / settings
  const busy = busyStatus();
  const attachmentsUploading = state.pendingAttachments.some((entry) => entry.status === 'uploading');
  const attachmentsFailed = state.pendingAttachments.some((entry) => entry.status === 'error');
  const attachmentBlocked = attachmentsUploading || attachmentsFailed;
  els.backBtn.disabled = !isOnline();
  if (busy) {
    els.backBtn.textContent = state.status === 'speaking' ? 'Stop' : 'Cancel';
    els.backBtn.setAttribute('aria-label', state.status === 'speaking' ? 'Stop companion playback' : 'Cancel current turn');
  } else {
    els.backBtn.textContent = 'Back';
    els.backBtn.setAttribute('aria-label', 'Start a new conversation');
  }
  els.newChatBtn.disabled = !isOnline() && state.messages.length === 0;

  // PTT button
  els.pttBtn.classList.remove('recording', 'speaking', 'thinking');
  if (!isOnline()) {
    els.pttBtn.disabled = true;
    els.pttLabel.textContent = state.connection === 'connecting' ? 'Connecting…' : 'Offline';
    els.pttBtn.setAttribute('aria-pressed', 'false');
    els.pttBtn.setAttribute('aria-label', 'Disconnected');
  } else if (state.status === 'listening') {
    els.pttBtn.disabled = false;
    els.pttBtn.classList.add('recording');
    els.pttLabel.textContent = 'Tap to stop';
    els.pttBtn.setAttribute('aria-pressed', 'true');
    els.pttBtn.setAttribute('aria-label', 'Stop recording');
  } else if (state.status === 'thinking') {
    els.pttBtn.disabled = true;
    els.pttBtn.classList.add('thinking');
    els.pttLabel.textContent = 'Thinking…';
    els.pttBtn.setAttribute('aria-pressed', 'false');
    els.pttBtn.setAttribute('aria-label', 'Companion is thinking');
  } else if (state.status === 'speaking') {
    els.pttBtn.disabled = false;
    els.pttBtn.classList.add('speaking');
    els.pttLabel.textContent = 'Tap to talk';
    els.pttBtn.setAttribute('aria-pressed', 'false');
    els.pttBtn.setAttribute('aria-label', 'Interrupt companion and start talking');
  } else {
    els.pttBtn.disabled = false;
    els.pttLabel.textContent = 'Tap to talk';
    els.pttBtn.setAttribute('aria-pressed', 'false');
    els.pttBtn.setAttribute('aria-label', 'Tap to talk');
  }

  if (attachmentBlocked && isOnline() && state.status !== 'listening' && state.status !== 'thinking') {
    els.pttBtn.disabled = true;
    els.pttLabel.textContent = attachmentsUploading ? 'Uploading…' : 'Tap to talk';
  }
  els.attachBtn.disabled = !isOnline() || state.status === 'listening' || state.status === 'thinking';

  // Cancel button in composer dock
  if (busy) {
    els.cancelBtn.classList.remove('hidden');
    els.cancelBtn.textContent = state.status === 'listening' ? 'Discard' : state.status === 'speaking' ? 'Stop' : 'Cancel';
    els.cancelBtn.setAttribute('aria-label', els.cancelBtn.textContent);
  } else {
    els.cancelBtn.classList.add('hidden');
  }

  // Typed input disabled while listening or thinking
  const typedDisabled = !isOnline() || state.status === 'listening' || state.status === 'thinking';
  els.typedInput.disabled = typedDisabled;
  els.sendBtn.disabled =
    typedDisabled || attachmentBlocked || els.typedInput.value.trim().length === 0;
  updateSendButton();

  // Typing / pending indicator
  els.typing.classList.toggle('hidden', state.status !== 'thinking');

  // Composer contextual hint
  const hints = {
    idle: 'Tap the button to talk. No microphone access while idle.',
    listening: 'Recording… tap the button to stop, or Discard to throw it away.',
    thinking: 'Transcribing and thinking… Cancel stops this turn.',
    speaking: 'Companion is speaking. Tap the button to interrupt and talk.',
  };
  if (attachmentBlocked) {
    els.composerHint.textContent = attachmentsUploading
      ? 'Uploading attachments…'
      : 'Remove failed attachments to continue.';
  } else if (state.connection === 'connecting') {
    els.composerHint.textContent = 'Connecting to the media hub…';
  } else if (state.connection === 'offline') {
    els.composerHint.textContent = 'Offline — reconnecting with backoff…';
  } else {
    els.composerHint.textContent = hints[state.status] || hints.idle;
  }

  // Waveforms highlight + idle placeholder drawing
  els.micWaveCard.classList.toggle('active', isOnline() && state.status === 'listening');
  els.playbackWaveCard.classList.toggle('active', isOnline() && state.status === 'speaking');
  if (!audioEngine) {
    drawWavePlaceholder(els.micWave, state.status === 'listening' ? '#ff8b95' : '#5d6a82', state.status === 'listening');
    drawWavePlaceholder(els.playbackWave, state.status === 'speaking' ? '#8da2ff' : '#5d6a82', state.status === 'speaking');
  } else if (!audioEngine.isWaveActive()) {
    audioEngine.drawIdleWaves();
  }

  // Back button in idle acts as new chat
  els.backBtn.dataset.action = busy ? 'cancel' : 'new-chat';
}

function updateSendButton() {
  const typedDisabled = !isOnline() || state.status === 'listening' || state.status === 'thinking';
  const attachmentBlocked = state.pendingAttachments.some(
    (entry) => entry.status === 'uploading' || entry.status === 'error',
  );
  els.sendBtn.disabled =
    typedDisabled || attachmentBlocked || els.typedInput.value.trim().length === 0;
}

let forceThreadScroll = false;

function renderThread(forceScroll = false) {
  if (forceScroll) forceThreadScroll = true;
  const stick = forceThreadScroll || isNearBottom();
  forceThreadScroll = false;
  const fragment = document.createDocumentFragment();
  if (state.messages.length === 0) {
    const empty = document.createElement('div');
    empty.className = 'empty-state';
    const orb = document.createElement('div');
    orb.className = 'empty-orb';
    orb.setAttribute('aria-hidden', 'true');
    const title = document.createElement('h2');
    title.textContent = 'Tap to talk';
    const text = document.createElement('p');
    text.textContent = 'Press the big button and say something, or type below. The microphone is only opened while push-to-talk is active.';
    empty.append(orb, title, text);
    fragment.appendChild(empty);
  } else {
    for (const message of state.messages) {
      fragment.appendChild(renderMessage(message));
    }
  }
  els.thread.replaceChildren(fragment);
  updateTimingFooters();
  if (stick) {
    requestAnimationFrame(() => scrollToBottom());
  }
}

function renderMessage(message) {
  const article = document.createElement('article');
  article.className = `message message-${message.role}`;
  article.dataset.messageId = message.id;
  if (message.turnId != null) article.dataset.turnId = String(message.turnId);

  if (message.role === 'system') {
    if (message.text) {
      const bubble = document.createElement('div');
      bubble.className = 'bubble';
      const p = document.createElement('p');
      p.className = 'text-block';
      p.textContent = message.text;
      bubble.appendChild(p);
      article.appendChild(bubble);
    }
    return article;
  }

  const hasContent = (message.blocks && message.blocks.length > 0) || message.held;
  if (hasContent) {
    const bubble = document.createElement('div');
    bubble.className = 'bubble';
    for (const block of message.blocks || []) {
      bubble.appendChild(renderBlock(block));
    }
    if (message.held) {
      bubble.appendChild(renderHeldCard(message.held));
    }
    article.appendChild(bubble);
  }

  if (message.timings) {
    article.appendChild(renderTimingFooter(message));
  }

  const meta = document.createElement('div');
  meta.className = 'msg-meta';
  const role = document.createElement('span');
  role.className = 'msg-role';
  role.textContent = message.role === 'user' ? 'You' : state.companionName;
  const time = document.createElement('span');
  time.textContent = formatClock(message.timestamp);
  meta.append(role, time);
  article.appendChild(meta);
  return article;
}

function renderBlock(block) {
  if (!block || typeof block.type !== 'string') {
    const fallback = document.createElement('p');
    fallback.className = 'text-block';
    return fallback;
  }
  switch (block.type) {
    case 'text': {
      const p = document.createElement('p');
      p.className = 'text-block';
      p.textContent = String(block.text || '');
      return p;
    }
    case 'audio':
      return renderAudioBlock(block);
    case 'image':
      return renderImageBlock(block);
    case 'video':
      return renderVideoBlock(block);
    default: {
      const p = document.createElement('p');
      p.className = 'text-block';
      p.textContent = String(block.text || `[${block.type}]`);
      return p;
    }
  }
}

function renderAudioBlock(block) {
  const chip = document.createElement('div');
  chip.className = 'audio-chip';
  chip.dataset.playing = 'false';
  if (block.src) chip.dataset.src = block.src;

  const playBtn = document.createElement('button');
  playBtn.type = 'button';
  playBtn.className = 'audio-play';
  playBtn.setAttribute('aria-label', 'Play audio clip');
  const playIcon = document.createElement('span');
  playIcon.className = 'icon-play';
  const pauseIcon = document.createElement('span');
  pauseIcon.className = 'icon-pause';
  playBtn.append(playIcon, pauseIcon);

  const waves = document.createElement('span');
  waves.className = 'audio-waves';
  waves.setAttribute('aria-hidden', 'true');
  for (let i = 0; i < 20; i += 1) waves.appendChild(document.createElement('i'));

  const duration = document.createElement('span');
  duration.className = 'audio-duration';
  duration.textContent = formatDuration(block.duration_ms || 0);

  let audioEl = null;
  const setPlaying = (playing) => {
    chip.dataset.playing = String(playing);
    playBtn.setAttribute('aria-label', playing ? 'Pause audio clip' : 'Play audio clip');
  };
  playBtn.addEventListener('click', () => {
    if (block.src) {
      if (!audioEl) {
        audioEl = new Audio(block.src);
        audioEl.addEventListener('ended', () => setPlaying(false));
        audioEl.addEventListener('pause', () => setPlaying(false));
        audioEl.addEventListener('play', () => setPlaying(true));
        if (!block.duration_ms) {
          audioEl.addEventListener(
            'loadedmetadata',
            () => {
              if (Number.isFinite(audioEl.duration)) {
                duration.textContent = formatDuration(audioEl.duration * 1000);
              }
            },
            { once: true },
          );
        }
      }
      audioEl.volume = Math.max(0, Math.min(1, Number(state.settings.volume) || 0));
      audioEl.muted = !!state.settings.muted;
      if (state.settings.speakerDeviceId && typeof audioEl.setSinkId === 'function') {
        audioEl.setSinkId(state.settings.speakerDeviceId).catch(() => {});
      }
      if (audioEl.paused) {
        audioEl.play().catch(() => showToast('Could not play audio clip.', 'error'));
      } else {
        audioEl.pause();
      }
    } else {
      // Demo/placeholder clip: toggle the visual playing state.
      setPlaying(chip.dataset.playing !== 'true');
    }
  });

  chip.append(playBtn, waves, duration);
  return chip;
}

function renderImageBlock(block) {
  const figure = document.createElement('figure');
  figure.className = 'media-block';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'image-thumb';
  button.setAttribute('aria-label', block.alt ? `Expand image: ${block.alt}` : 'Expand image');
  const img = document.createElement('img');
  img.src = block.src || '';
  img.alt = block.alt || 'Image attachment';
  img.loading = 'lazy';
  img.decoding = 'async';
  button.appendChild(img);
  button.addEventListener('click', () => openLightbox(block.src || '', block.alt || 'Image attachment'));
  figure.appendChild(button);
  if (block.caption) {
    const caption = document.createElement('figcaption');
    caption.className = 'media-caption';
    caption.textContent = block.caption;
    figure.appendChild(caption);
  }
  return figure;
}

function renderVideoBlock(block) {
  const figure = document.createElement('figure');
  figure.className = 'media-block';
  const wrap = document.createElement('div');
  wrap.className = 'video-wrap';
  const video = document.createElement('video');
  video.controls = true;
  video.playsInline = true;
  video.preload = 'metadata';
  if (block.poster) video.poster = block.poster;
  if (block.src) {
    video.src = block.src;
  }
  video.setAttribute('aria-label', block.alt || 'Video attachment');
  wrap.appendChild(video);
  figure.appendChild(wrap);
  if (block.caption) {
    const caption = document.createElement('figcaption');
    caption.className = 'media-caption';
    caption.textContent = block.caption;
    figure.appendChild(caption);
  }
  return figure;
}

function renderHeldCard(held) {
  const card = document.createElement('div');
  card.className = 'held-card';
  const head = document.createElement('div');
  head.className = 'held-head';
  head.textContent = 'Held reply';
  const badge = document.createElement('span');
  badge.textContent = 'not auto-spoken';
  head.appendChild(badge);
  card.appendChild(head);

  if (held.offer) {
    const offer = document.createElement('p');
    offer.className = 'held-offer';
    offer.textContent = `Spoken offer: ${held.offer}`;
    card.appendChild(offer);
  }
  const full = document.createElement('pre');
  full.className = 'held-full';
  full.textContent = held.fullText || '';
  card.appendChild(full);
  if (held.reason) {
    const reason = document.createElement('div');
    reason.className = 'held-reason';
    reason.textContent = `Reason: ${held.reason}`;
    card.appendChild(reason);
  }
  return card;
}

function renderTimingFooter(message) {
  const footer = document.createElement('div');
  footer.className = 'timing-footer';
  footer.dataset.timingTurn = String(message.turnId ?? '');
  if (message.timingNodes) message.timingNodes = null;
  return footer;
}

function updateTimingFooters() {
  for (const message of state.messages) {
    if (!message.timings) continue;
    const selector = message.id
      ? `.timing-footer[data-message-id="${cssEscape(message.id)}"]`
      : null;
    let footer = selector ? els.thread.querySelector(selector) : null;
    if (!footer) {
      // Find article by data-message-id and attach a footer if missing.
      const article = els.thread.querySelector(`[data-message-id="${cssEscape(message.id)}"]`);
      if (!article) continue;
      footer = article.querySelector('.timing-footer');
      if (!footer) {
        footer = document.createElement('div');
        footer.className = 'timing-footer';
        const meta = article.querySelector('.msg-meta');
        if (meta) article.insertBefore(footer, meta);
        else article.appendChild(footer);
      }
    }
    footer.dataset.messageId = message.id;
    footer.replaceChildren(...timingParts(message.timings).map(([label, value, title]) => {
      const span = document.createElement('span');
      const strong = document.createElement('span');
      strong.className = 'timing-label';
      strong.textContent = `${label} `;
      span.appendChild(strong);
      span.append(document.createTextNode(value));
      if (title) span.title = title;
      return span;
    }));
  }
}

function timingParts(t) {
  const parts = [];
  if (t.asr_ms != null) parts.push(['ASR', formatMs(t.asr_ms), 'Speech recognition time']);
  if (t.chat_ms != null) parts.push(['Chat', formatMs(t.chat_ms), 'Companion chat time']);
  if (t.tts_ttfa_ms != null) parts.push(['TTS', formatMs(t.tts_ttfa_ms), 'Time to first synthesized audio']);
  if (t.end_to_first_audio_ms != null) parts.push(['First audio', formatMs(t.end_to_first_audio_ms), 'End of speech to first audio']);
  if (t.tts_total_ms != null) parts.push(['Synth', formatMs(t.tts_total_ms), 'Total synthesis time']);
  if (t.playback_ms != null) parts.push(['Play', formatMs(t.playback_ms), 'Playback duration']);
  if (t.cost_usd != null) parts.push(['Cost', `$${Number(t.cost_usd).toFixed(4)}`, 'Chat cost']);
  return parts;
}

function formatMs(ms) {
  const value = Number(ms);
  if (!Number.isFinite(value)) return '—';
  if (value < 1000) return `${Math.round(value)} ms`;
  return `${(value / 1000).toFixed(2)} s`;
}

function formatDuration(ms) {
  const value = Math.max(0, Number(ms) || 0);
  if (value < 60000) return `${(value / 1000).toFixed(1)} s`;
  const minutes = Math.floor(value / 60000);
  const seconds = Math.round((value % 60000) / 1000);
  return `${minutes}:${String(seconds).padStart(2, '0')}`;
}

function formatClock(timestamp) {
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
}

function cssEscape(value) {
  if (window.CSS && typeof window.CSS.escape === 'function') return window.CSS.escape(value);
  return String(value).replace(/["\\]/g, '\\$&');
}

// ---------------------------------------------------------------------------
// Canvas waveform placeholders (replaced by live analysers in audio step)
// ---------------------------------------------------------------------------

function drawWavePlaceholder(canvas, color, active = false) {
  if (!canvas) return;
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const rect = canvas.getBoundingClientRect();
  const width = Math.max(1, Math.round((rect.width || 240) * dpr));
  const height = Math.max(1, Math.round((rect.height || 28) * dpr));
  if (canvas.width !== width) canvas.width = width;
  if (canvas.height !== height) canvas.height = height;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.clearRect(0, 0, width, height);
  const bars = Math.max(16, Math.floor(width / (6 * dpr)));
  const gap = width / bars;
  const barWidth = Math.max(1.5 * dpr, gap * 0.42);
  ctx.fillStyle = color;
  ctx.globalAlpha = active ? 0.9 : 0.65;
  for (let i = 0; i < bars; i += 1) {
    const phase = i * 0.72 + (active ? performance.now() / 180 : 0);
    const proportion = active
      ? 0.25 + 0.6 * Math.abs(Math.sin(phase) * Math.cos(phase * 0.37))
      : 0.16 + 0.18 * Math.abs(Math.sin(i * 0.45));
    const barHeight = Math.max(1.5 * dpr, height * proportion);
    const x = i * gap + (gap - barWidth) / 2;
    const y = (height - barHeight) / 2;
    if (typeof ctx.roundRect === 'function') {
      ctx.beginPath();
      ctx.roundRect(x, y, barWidth, barHeight, barWidth / 2);
      ctx.fill();
    } else {
      ctx.fillRect(x, y, barWidth, barHeight);
    }
  }
}

// ---------------------------------------------------------------------------
// Multimodal attachments (local upload, client previews, pending chips)
// ---------------------------------------------------------------------------

function attachmentKindFromFile(file) {
  const mime = String(file && file.type ? file.type : '').toLowerCase();
  if (mime.startsWith('image/')) return 'image';
  if (mime.startsWith('video/')) return 'video';
  if (mime.startsWith('audio/')) return 'audio';
  const name = String(file && file.name ? file.name : '');
  const ext = name.includes('.') ? name.split('.').pop().toLowerCase() : '';
  if (['jpg', 'jpeg', 'png', 'webp', 'heic', 'heif'].includes(ext)) return 'image';
  if (['mp4', 'webm', 'mov'].includes(ext)) return 'video';
  if (['wav', 'mp3', 'm4a', 'ogg', 'opus'].includes(ext)) return 'audio';
  return null;
}

function formatBytes(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  return `${(value / (1024 * 1024)).toFixed(1)} MB`;
}

function attachmentBlock(info) {
  if (!info) return null;
  if (info.kind === 'image') {
    return {
      type: 'image',
      src: info.url,
      alt: info.filename || 'Image attachment',
      caption: info.filename || 'image attachment',
    };
  }
  if (info.kind === 'video') {
    return {
      type: 'video',
      src: info.url,
      poster: info.thumbnail_url || undefined,
      alt: info.filename || 'Video attachment',
      caption: info.filename || 'video attachment',
    };
  }
  if (info.kind === 'audio') {
    return { type: 'audio', src: info.url, duration_ms: info.duration_ms || 0 };
  }
  return { type: 'text', text: `[attachment ${info.filename || info.id}]` };
}

function attachmentBlocks(attachments) {
  const blocks = [];
  for (const info of attachments || []) {
    const block = attachmentBlock(info);
    if (block) blocks.push(block);
  }
  return blocks;
}

function makeImageMetadata(file) {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(file);
    const img = new Image();
    let done = false;
    const finish = (result) => {
      if (done) return;
      done = true;
      URL.revokeObjectURL(url);
      resolve(result);
    };
    img.onload = () => {
      const width = img.naturalWidth || null;
      const height = img.naturalHeight || null;
      try {
        if (!width || !height) {
          finish({ blob: null, width, height });
          return;
        }
        const max = 320;
        const scale = Math.min(1, max / Math.max(width, height));
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(width * scale));
        canvas.height = Math.max(1, Math.round(height * scale));
        const ctx = canvas.getContext('2d');
        if (!ctx) {
          finish({ blob: null, width, height });
          return;
        }
        ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
        canvas.toBlob((blob) => finish({ blob: blob && blob.type ? blob : null, width, height }), 'image/jpeg', 0.82);
      } catch (_err) {
        finish({ blob: null, width, height });
      }
    };
    img.onerror = () => finish({ blob: null, width: null, height: null });
    img.src = url;
  });
}

function makeVideoMetadata(file) {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(file);
    const video = document.createElement('video');
    video.preload = 'metadata';
    video.muted = true;
    video.playsInline = true;
    let done = false;
    const finish = (result) => {
      if (done) return;
      done = true;
      try {
        video.removeAttribute('src');
        video.load();
      } catch (_err) {
        // ignore
      }
      URL.revokeObjectURL(url);
      resolve(result);
    };
    const capture = () => {
      try {
        const width = video.videoWidth || null;
        const height = video.videoHeight || null;
        const durationMs = Number.isFinite(video.duration) ? Math.round(video.duration * 1000) : null;
        if (!width || !height) {
          finish({ blob: null, width, height, durationMs });
          return;
        }
        const max = 320;
        const scale = Math.min(1, max / Math.max(width, height));
        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(width * scale));
        canvas.height = Math.max(1, Math.round(height * scale));
        const ctx = canvas.getContext('2d');
        if (!ctx) {
          finish({ blob: null, width, height, durationMs });
          return;
        }
        ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
        canvas.toBlob(
          (blob) => finish({ blob: blob && blob.type ? blob : null, width, height, durationMs }),
          'image/jpeg',
          0.8,
        );
      } catch (_err) {
        finish({ blob: null, width: null, height: null, durationMs: null });
      }
    };
    video.onloadedmetadata = () => {
      try {
        const duration = Number.isFinite(video.duration) ? video.duration : 0;
        video.currentTime = Math.min(0.1, Math.max(0, duration / 2));
      } catch (_err) {
        capture();
      }
    };
    video.onseeked = () => capture();
    video.onerror = () => finish({ blob: null, width: null, height: null, durationMs: null });
    setTimeout(() => capture(), 1200);
    video.src = url;
  });
}

function readAudioDurationMs(file) {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(file);
    const audio = new Audio();
    audio.preload = 'metadata';
    let done = false;
    const finish = (value) => {
      if (done) return;
      done = true;
      try {
        audio.removeAttribute('src');
        audio.load();
      } catch (_err) {
        // ignore
      }
      URL.revokeObjectURL(url);
      resolve(value);
    };
    audio.onloadedmetadata = () => {
      finish(Number.isFinite(audio.duration) ? Math.round(audio.duration * 1000) : null);
    };
    audio.onerror = () => finish(null);
    setTimeout(() => finish(null), 1500);
    audio.src = url;
  });
}

function removePendingAttachment(localId) {
  const index = state.pendingAttachments.findIndex((entry) => entry.localId === localId);
  if (index < 0) return;
  const [entry] = state.pendingAttachments.splice(index, 1);
  if (entry.abort) {
    try {
      entry.abort.abort();
    } catch (_err) {
      // ignore
    }
  }
  if (entry.previewUrl && entry.previewUrl.startsWith('blob:')) {
    URL.revokeObjectURL(entry.previewUrl);
  }
  renderPendingAttachments();
  renderChrome();
}

function takePendingAttachmentsForSend() {
  if (state.pendingAttachments.some((entry) => entry.status === 'uploading')) {
    showToast('Wait for attachments to finish uploading.', 'error');
    return null;
  }
  if (state.pendingAttachments.some((entry) => entry.status === 'error')) {
    showToast('Remove failed attachments before sending.', 'error');
    return null;
  }
  const infos = state.pendingAttachments
    .filter((entry) => entry.status === 'ready' && entry.info)
    .map((entry) => entry.info);
  for (const entry of state.pendingAttachments) {
    if (entry.previewUrl && entry.previewUrl.startsWith('blob:')) {
      URL.revokeObjectURL(entry.previewUrl);
    }
  }
  state.pendingAttachments = [];
  renderPendingAttachments();
  return infos;
}

function restorePendingAttachmentInfos(infos) {
  if (!Array.isArray(infos) || infos.length === 0) return;
  for (const info of infos) {
    if (!info || !info.id) continue;
    if (state.pendingAttachments.some((entry) => entry.info && entry.info.id === info.id)) continue;
    if (state.pendingAttachments.length >= MAX_PENDING_ATTACHMENTS) break;
    state.pendingAttachments.push({
      localId: nextId('att'),
      kind: info.kind || 'audio',
      fileName: info.filename || 'attachment',
      size: info.size || 0,
      previewUrl: info.thumbnail_url || (info.kind === 'image' ? info.url : null),
      status: 'ready',
      info,
      error: null,
      abort: null,
      source: info.source || 'web',
    });
  }
  renderPendingAttachments();
  renderChrome();
}

function restoreTurnAttachmentsIfIncomplete(turnId) {
  const entry = state.messages.find((m) => m.role === 'user' && m.turnId === turnId);
  if (!entry || (entry.blocks || []).some((block) => block.type === 'text')) return;
  const attachments = entry.attachments || state.turnAttachments.get(turnId) || [];
  state.messages = state.messages.filter((message) => message !== entry);
  state.turnAttachments.delete(turnId);
  if (attachments.length) restorePendingAttachmentInfos(attachments);
  renderThread(false);
}

function renderPendingAttachments() {
  const container = els.pendingAttachments;
  if (!container) return;
  const items = state.pendingAttachments;
  if (items.length === 0) {
    container.replaceChildren();
    container.classList.add('hidden');
    return;
  }
  container.classList.remove('hidden');
  const fragment = document.createDocumentFragment();
  for (const entry of items) {
    const chip = document.createElement('div');
    chip.className = 'pending-chip';
    chip.dataset.status = entry.status;
    chip.dataset.kind = entry.kind;
    chip.dataset.localId = entry.localId;

    const thumbSrc = entry.info && entry.info.thumbnail_url
      ? entry.info.thumbnail_url
      : entry.kind === 'image'
        ? entry.previewUrl
        : null;
    let thumb;
    if (thumbSrc) {
      thumb = document.createElement('img');
      thumb.className = 'pending-thumb';
      thumb.src = thumbSrc;
      thumb.alt = '';
    } else if (entry.kind === 'video' && entry.previewUrl) {
      thumb = document.createElement('video');
      thumb.className = 'pending-thumb';
      thumb.src = entry.previewUrl;
      thumb.muted = true;
      thumb.playsInline = true;
      thumb.preload = 'metadata';
    } else {
      thumb = document.createElement('span');
      thumb.className = 'pending-thumb';
      thumb.textContent = entry.kind === 'audio' ? 'AUDIO' : entry.kind === 'video' ? 'VIDEO' : 'IMAGE';
    }

    const info = document.createElement('div');
    info.className = 'pending-info';
    const name = document.createElement('span');
    name.className = 'pending-name';
    name.textContent = entry.fileName;
    name.title = entry.fileName;
    const meta = document.createElement('span');
    meta.className = 'pending-meta';
    let metaText = `${formatBytes(entry.size)} · ${entry.kind}`;
    if (entry.status === 'uploading') metaText = 'Uploading…';
    else if (entry.status === 'error') metaText = entry.error || 'Upload failed';
    else if (entry.info && entry.info.duration_ms) metaText += ` · ${formatDuration(entry.info.duration_ms)}`;
    meta.textContent = metaText;
    meta.title = metaText;
    info.append(name, meta);

    const remove = document.createElement('button');
    remove.type = 'button';
    remove.className = 'pending-remove';
    remove.textContent = '×';
    remove.setAttribute('aria-label', `Remove ${entry.fileName}`);
    remove.addEventListener('click', () => removePendingAttachment(entry.localId));

    chip.append(thumb, info, remove);
    if (entry.status === 'uploading') {
      const progress = document.createElement('span');
      progress.className = 'pending-progress';
      progress.setAttribute('aria-hidden', 'true');
      chip.appendChild(progress);
    }
    fragment.appendChild(chip);
  }
  container.replaceChildren(fragment);
}

async function uploadPendingAttachment(entry, file) {
  const controller = new AbortController();
  entry.abort = controller;
  try {
    let thumbnailBlob = null;
    let width = null;
    let height = null;
    let durationMs = null;
    if (entry.kind === 'image') {
      const meta = await makeImageMetadata(file);
      thumbnailBlob = meta.blob;
      width = meta.width;
      height = meta.height;
    } else if (entry.kind === 'video') {
      const meta = await makeVideoMetadata(file);
      thumbnailBlob = meta.blob;
      width = meta.width;
      height = meta.height;
      durationMs = meta.durationMs;
    } else if (entry.kind === 'audio') {
      durationMs = await readAudioDurationMs(file);
    }
    if (!state.pendingAttachments.includes(entry)) return;
    const form = new FormData();
    form.append('file', file, entry.fileName);
    if (thumbnailBlob) form.append('thumbnail', thumbnailBlob, 'thumbnail.jpg');
    form.append('source', entry.source || 'web');
    if (width) form.append('width', String(width));
    if (height) form.append('height', String(height));
    if (durationMs != null) form.append('duration_ms', String(durationMs));
    const response = await fetch('/api/attachments', {
      method: 'POST',
      body: form,
      signal: controller.signal,
    });
    let data = null;
    try {
      data = await response.json();
    } catch (_err) {
      data = null;
    }
    if (!response.ok) {
      throw new Error((data && data.message) || `Upload failed (HTTP ${response.status})`);
    }
    if (!data || !data.id) throw new Error('Upload response is missing an attachment id.');
    if (!state.pendingAttachments.includes(entry)) return;
    entry.info = data;
    entry.status = 'ready';
    entry.error = null;
    entry.abort = null;
    renderPendingAttachments();
    renderChrome();
  } catch (err) {
    if (err && err.name === 'AbortError') return;
    if (!state.pendingAttachments.includes(entry)) return;
    entry.status = 'error';
    entry.error = (err && err.message) || 'Upload failed';
    entry.abort = null;
    renderPendingAttachments();
    renderChrome();
    showToast(entry.error, 'error');
  } finally {
    if (entry.abort === controller) entry.abort = null;
  }
}

function addAttachmentFiles(fileList, sourceHint = 'web') {
  const files = Array.from(fileList || []);
  if (files.length === 0) return;
  if (!isOnline()) {
    showToast('Not connected to the hub yet.', 'error');
    return;
  }
  closeSheet(els.attachmentSheet, els.attachmentBackdrop);
  for (const file of files) {
    if (state.pendingAttachments.length >= MAX_PENDING_ATTACHMENTS) {
      showToast(`At most ${MAX_PENDING_ATTACHMENTS} attachments per turn.`, 'error');
      break;
    }
    const kind = attachmentKindFromFile(file);
    if (!kind) {
      showToast(`Unsupported attachment type: ${file.name || 'file'}`, 'error');
      continue;
    }
    if (!file.size) {
      showToast('Cannot attach an empty file.', 'error');
      continue;
    }
    const entry = {
      localId: nextId('att'),
      kind,
      fileName: file.name || 'attachment',
      size: file.size,
      previewUrl: kind === 'image' || kind === 'video' || kind === 'audio' ? URL.createObjectURL(file) : null,
      status: 'uploading',
      info: null,
      error: null,
      abort: null,
      source: sourceHint || 'web',
    };
    state.pendingAttachments.push(entry);
    renderPendingAttachments();
    renderChrome();
    uploadPendingAttachment(entry, file);
  }
}

// ---------------------------------------------------------------------------
// Sheets, lightbox, devices, demo data
// ---------------------------------------------------------------------------

function openSheet(sheet, backdrop) {
  sheet.classList.remove('hidden');
  backdrop.classList.remove('hidden');
  const first = sheet.querySelector('button, select, input');
  if (first) first.focus({ preventScroll: true });
  if (sheet === els.settingsSheet) refreshDevices();
}

function closeSheet(sheet, backdrop) {
  sheet.classList.add('hidden');
  backdrop.classList.add('hidden');
}

function openLightbox(src, alt) {
  if (!src) return;
  els.lightboxImg.src = src;
  els.lightboxImg.alt = alt || 'Image attachment';
  els.lightbox.classList.remove('hidden');
  els.lightboxClose.focus({ preventScroll: true });
}

function closeLightbox() {
  els.lightbox.classList.add('hidden');
  els.lightboxImg.removeAttribute('src');
}

function populateSelect(select, devices, selectedId, defaultLabel) {
  select.replaceChildren();
  const def = document.createElement('option');
  def.value = '';
  def.textContent = defaultLabel;
  select.appendChild(def);
  devices.forEach((device, index) => {
    const option = document.createElement('option');
    option.value = device.deviceId || '';
    option.textContent = device.label || `${defaultLabel.replace('System default', 'Device')} ${index + 1}`;
    select.appendChild(option);
  });
  const hasSelected = selectedId && Array.from(select.options).some((opt) => opt.value === selectedId);
  select.value = hasSelected ? selectedId : '';
  if (!hasSelected) {
    if (select === els.micSelect) state.settings.micDeviceId = '';
    if (select === els.speakerSelect) state.settings.speakerDeviceId = '';
  }
}

async function refreshDevices() {
  els.speakerSelect.disabled = !state.speakerSupported;
  els.speakerNote.classList.toggle('hidden', state.speakerSupported);
  if (!navigator.mediaDevices || typeof navigator.mediaDevices.enumerateDevices !== 'function') {
    els.micSelect.disabled = true;
    els.speakerSelect.disabled = true;
    els.speakerNote.textContent = 'Device selection is not available in this browser.';
    els.speakerNote.classList.remove('hidden');
    return;
  }
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    const mics = devices.filter((d) => d.kind === 'audioinput');
    const speakers = devices.filter((d) => d.kind === 'audiooutput');
    populateSelect(els.micSelect, mics, state.settings.micDeviceId, 'System default');
    if (state.speakerSupported) {
      populateSelect(els.speakerSelect, speakers, state.settings.speakerDeviceId, 'System default');
    }
  } catch (_err) {
    // Permission or API failure: leave system defaults.
  }
}

function syncSettingsUi() {
  const s = state.settings;
  els.volumeRange.value = String(Math.round(s.volume * 100));
  els.volumeValue.textContent = `${Math.round(s.volume * 100)}%`;
  els.muteToggle.checked = s.muted;
  els.echoToggle.checked = s.echoCancellation;
  els.noiseToggle.checked = s.noiseSuppression;
  els.agcToggle.checked = s.autoGainControl;
  els.pttModeSelect.value = s.pttMode;
  els.speakerSelect.disabled = !state.speakerSupported;
  els.speakerNote.classList.toggle('hidden', state.speakerSupported);
}

function onSettingsChanged() {
  saveSettings();
  if (audioEngine && typeof audioEngine.applySettings === 'function') {
    audioEngine.applySettings(state.settings);
  }
  renderChrome();
}

function demoImageDataUri() {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="420" viewBox="0 0 640 420">
    <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#1b2a45"/><stop offset="1" stop-color="#0e1420"/></linearGradient></defs>
    <rect width="640" height="420" fill="url(#g)"/>
    <circle cx="495" cy="108" r="54" fill="#6ee7d8" opacity="0.75"/>
    <path d="M0 330 L150 210 L270 300 L390 170 L540 290 L640 220 L640 420 L0 420 Z" fill="#8da2ff" opacity="0.55"/>
    <path d="M0 365 L140 295 L300 350 L450 265 L640 340 L640 420 L0 420 Z" fill="#0b1019" opacity="0.88"/>
    <text x="32" y="54" fill="#edf1f8" font-family="sans-serif" font-size="26" font-weight="700">demo image attachment</text>
    <text x="32" y="86" fill="#a4adc0" font-family="sans-serif" font-size="16">tap thumbnail to expand</text>
  </svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function demoVideoPosterDataUri() {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="360" viewBox="0 0 640 360">
    <defs><linearGradient id="v" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#25213e"/><stop offset="1" stop-color="#0c1018"/></linearGradient></defs>
    <rect width="640" height="360" fill="url(#v)"/>
    <circle cx="320" cy="170" r="42" fill="#0f1115" opacity="0.8"/>
    <path d="M308 148 L348 170 L308 192 Z" fill="#6ee7d8"/>
    <text x="28" y="326" fill="#edf1f8" font-family="sans-serif" font-size="20" font-weight="700">demo short video attachment</text>
  </svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function seedDemoConversation() {
  state.messages = [
    makeMessage('system', [], { text: 'Demo preview — sample messages exercise text, audio, image, video, held-reply, and timing card shapes.' }),
    makeMessage('user', [{ type: 'text', text: 'Give me one dry, sarcastic line about Mondays.' }]),
    makeMessage('companion', [
      { type: 'text', text: 'Mondays are just proof that the weekend was a limited-time offer.' },
      { type: 'audio', duration_ms: 2460, src: null },
    ], {
      turnId: 1,
      timings: {
        asr_ms: 31,
        chat_ms: 1104,
        tts_ttfa_ms: 288,
        end_to_first_audio_ms: 1410,
        tts_total_ms: 890,
        playback_ms: 2460,
        cost_usd: 0.0004,
      },
    }),
    makeMessage('user', [
      { type: 'text', text: 'What do you think of this demo image?' },
      { type: 'image', src: demoImageDataUri(), alt: 'Demo landscape image attachment', caption: 'photo attachment · tap to expand' },
    ]),
    makeMessage('companion', [
      { type: 'text', text: 'It looks like a landscape that gave up halfway through. Respectable.' },
      { type: 'audio', duration_ms: 1880, src: null },
    ], {
      turnId: 2,
      timings: {
        asr_ms: 42,
        chat_ms: 920,
        tts_ttfa_ms: 274,
        end_to_first_audio_ms: 1236,
        tts_total_ms: 760,
        playback_ms: 1880,
        cost_usd: 0.0003,
      },
    }),
    makeMessage('user', [
      { type: 'text', text: 'And this clip?' },
      {
        type: 'video',
        src: '/demo.webm',
        poster: demoVideoPosterDataUri(),
        alt: 'Demo short video attachment',
        caption: 'short video attachment · inline player',
      },
    ]),
    makeMessage('companion', [], {
      turnId: 3,
      held: {
        offer: 'The muppet has responded with 70 characters of text. Do you want to hear it or ask for a summary?',
        fullText: "Here's the code:\n```python\nprint('held replies are not auto-spoken')\n```",
        reason: 'reply contains a code block',
      },
      timings: {
        asr_ms: 37,
        chat_ms: 1320,
        tts_ttfa_ms: 291,
        end_to_first_audio_ms: 1648,
        tts_total_ms: 1010,
        playback_ms: 3020,
        cost_usd: 0.0005,
      },
    }),
  ];
  renderThread(true);
}

// ---------------------------------------------------------------------------
// Event bindings + init
// ---------------------------------------------------------------------------

function bindEvents() {
  els.pttBtn.addEventListener('click', () => pttToggle());
  els.cancelBtn.addEventListener('click', () => cancelCurrent());
  els.backBtn.addEventListener('click', () => {
    if (busyStatus()) cancelCurrent();
    else newChat();
  });
  els.newChatBtn.addEventListener('click', () => newChat());
  els.attachBtn.addEventListener('click', () => {
    if (!ATTACHMENTS_ENABLED) {
      showToast('Attachments are not enabled in this build.');
      return;
    }
    openSheet(els.attachmentSheet, els.attachmentBackdrop);
  });
  els.typedForm.addEventListener('submit', submitTyped);
  els.typedInput.addEventListener('input', updateSendButton);

  els.settingsBtn.addEventListener('click', () => openSheet(els.settingsSheet, els.settingsBackdrop));
  els.settingsClose.addEventListener('click', () => closeSheet(els.settingsSheet, els.settingsBackdrop));
  els.settingsBackdrop.addEventListener('click', () => closeSheet(els.settingsSheet, els.settingsBackdrop));
  els.attachmentClose.addEventListener('click', () => closeSheet(els.attachmentSheet, els.attachmentBackdrop));
  els.attachmentBackdrop.addEventListener('click', () => closeSheet(els.attachmentSheet, els.attachmentBackdrop));
  els.lightboxClose.addEventListener('click', closeLightbox);
  els.lightbox.addEventListener('click', (event) => {
    if (event.target === els.lightbox) closeLightbox();
  });

  for (const choice of document.querySelectorAll('[data-attachment-target]')) {
    choice.addEventListener('click', () => {
      if (!ATTACHMENTS_ENABLED) {
        showToast('Attachments are not enabled in this build.');
        return;
      }
      const target = document.getElementById(choice.dataset.attachmentTarget || '');
      closeSheet(els.attachmentSheet, els.attachmentBackdrop);
      if (target) target.click();
    });
  }
  const bindFileInput = (input, source) => {
    if (!input) return;
    input.addEventListener('change', () => {
      const files = Array.from(input.files || []);
      input.value = '';
      addAttachmentFiles(files, source);
    });
  };
  bindFileInput(els.cameraInput, 'camera');
  bindFileInput(els.photoInput, 'gallery');
  bindFileInput(els.videoInput, 'gallery');
  bindFileInput(els.audioInput, 'file');

  els.micSelect.addEventListener('change', () => {
    state.settings.micDeviceId = els.micSelect.value;
    onSettingsChanged();
  });
  els.speakerSelect.addEventListener('change', () => {
    state.settings.speakerDeviceId = els.speakerSelect.value;
    onSettingsChanged();
  });
  els.volumeRange.addEventListener('input', () => {
    state.settings.volume = Math.min(1, Math.max(0, Number(els.volumeRange.value) / 100));
    els.volumeValue.textContent = `${Math.round(state.settings.volume * 100)}%`;
    onSettingsChanged();
  });
  els.muteToggle.addEventListener('change', () => {
    state.settings.muted = els.muteToggle.checked;
    onSettingsChanged();
  });
  els.echoToggle.addEventListener('change', () => {
    state.settings.echoCancellation = els.echoToggle.checked;
    onSettingsChanged();
  });
  els.noiseToggle.addEventListener('change', () => {
    state.settings.noiseSuppression = els.noiseToggle.checked;
    onSettingsChanged();
  });
  els.agcToggle.addEventListener('change', () => {
    state.settings.autoGainControl = els.agcToggle.checked;
    onSettingsChanged();
  });
  els.pttModeSelect.addEventListener('change', () => {
    state.settings.pttMode = els.pttModeSelect.value;
    onSettingsChanged();
  });

  window.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      if (!els.lightbox.classList.contains('hidden')) {
        closeLightbox();
        return;
      }
      if (!els.settingsSheet.classList.contains('hidden')) {
        closeSheet(els.settingsSheet, els.settingsBackdrop);
        return;
      }
      if (!els.attachmentSheet.classList.contains('hidden')) {
        closeSheet(els.attachmentSheet, els.attachmentBackdrop);
        return;
      }
      if (busyStatus()) {
        event.preventDefault();
        cancelCurrent();
      }
      return;
    }
    const target = event.target;
    const tag = target && target.tagName ? target.tagName.toLowerCase() : '';
    const editing = tag === 'input' || tag === 'textarea' || tag === 'select' || (target && target.isContentEditable);
    if (event.code === 'Space' && !editing && tag !== 'button' && tag !== 'a') {
      event.preventDefault();
      pttToggle();
    }
  });

  const unlockAudio = () => {
    if (audioEngine && typeof audioEngine.unlock === 'function') audioEngine.unlock();
  };
  window.addEventListener('pointerdown', unlockAudio, { passive: true, once: true });
  window.addEventListener('keydown', unlockAudio, { once: true });

  window.addEventListener('resize', () => {
    if (!audioEngine) {
      drawWavePlaceholder(els.micWave, state.status === 'listening' ? '#ff8b95' : '#5d6a82', false);
      drawWavePlaceholder(els.playbackWave, state.status === 'speaking' ? '#8da2ff' : '#5d6a82', false);
    } else if (audioEngine.isWaveActive()) {
      audioEngine.drawWaves();
    } else {
      audioEngine.drawIdleWaves();
    }
  });
}

function init() {
  if (!DEMO) {
    audioEngine = new AudioEngine({
      onPlaybackDone: (generation, framesPlayed) => {
        sendClientEvent({ type: 'playback.done', generation, frames_played: framesPlayed });
      },
      onCaptureError: (message) => {
        showToast(message, 'error');
        if (state.status === 'listening') sendClientEvent({ type: 'interrupt' });
      },
      onNotice: (message) => showToast(message, 'error'),
      onDevicesChanged: () => {
        if (!els.settingsSheet.classList.contains('hidden')) refreshDevices();
      },
    });
    audioEngine.applySettings(state.settings);
  }
  syncSettingsUi();
  bindEvents();
  renderChrome();
  renderThread(true);
  connectTransport();
  if (DEMO) {
    seedDemoConversation();
  }
}

init();
