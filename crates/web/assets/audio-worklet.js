// AudioWorklet capture processor for the Companion web surface.
// Captures native-context mono (channel-average) frames, downsamples to
// 24 kHz with a streaming box filter, converts to PCM16LE, and posts
// sample-aligned chunks to the main thread. It runs only while PTT is active;
// the main thread disconnects/stops the mic stream on stop/cancel.

const TARGET_RATE = 24000;
const CHUNK_FRAMES = 1200; // 50 ms at 24 kHz

class StreamingDownsampler {
  constructor(step) {
    this.step = Math.max(1, step);
    this.bucketPos = 0;
    this.acc = 0;
    this.weight = 0;
  }

  reset() {
    this.bucketPos = 0;
    this.acc = 0;
    this.weight = 0;
  }

  push(sample, emit) {
    let remaining = 1;
    let value = sample;
    while (remaining > 0) {
      const room = this.step - this.bucketPos;
      const take = Math.min(room, remaining);
      this.acc += value * take;
      this.weight += take;
      this.bucketPos += take;
      remaining -= take;
      if (this.bucketPos >= this.step - 1e-9) {
        emit(this.weight > 0 ? this.acc / this.weight : 0);
        this.acc = 0;
        this.weight = 0;
        this.bucketPos = 0;
      }
    }
  }
}

class CaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.active = false;
    this.downsampler = new StreamingDownsampler(sampleRate / TARGET_RATE);
    this.pending = [];
    this.port.onmessage = (event) => {
      const message = event.data || {};
      if (message.type === 'start') {
        this.pending = [];
        this.downsampler.reset();
        this.active = true;
        this.port.postMessage({ type: 'started' });
      } else if (message.type === 'stop') {
        this.active = false;
        this.flush();
        this.port.postMessage({ type: 'stopped' });
      } else if (message.type === 'flush') {
        this.active = false;
        this.flush();
        this.port.postMessage({ type: 'flushed' });
      }
    };
  }

  flush() {
    if (this.pending.length === 0) return;
    const pcm = Int16Array.from(this.pending, (value) => {
      const clamped = Math.max(-1, Math.min(1, value));
      return clamped < 0 ? Math.round(clamped * 32768) : Math.round(clamped * 32767);
    });
    this.pending = [];
    this.port.postMessage({ type: 'pcm', sampleRate: TARGET_RATE, pcm }, [pcm.buffer]);
  }

  process(inputs) {
    if (!this.active) return true;
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const channels = input.length;
    const frames = input[0].length;
    for (let i = 0; i < frames; i += 1) {
      let mono = 0;
      for (let c = 0; c < channels; c += 1) {
        const channel = input[c];
        if (channel) mono += channel[i] || 0;
      }
      mono /= channels;
      this.downsampler.push(mono, (sample) => {
        this.pending.push(sample);
      });
    }
    if (this.pending.length >= CHUNK_FRAMES) {
      this.flush();
    }
    return true;
  }
}

registerProcessor('capture-processor', CaptureProcessor);
