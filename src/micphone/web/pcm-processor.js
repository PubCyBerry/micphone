/**
 * AudioWorkletProcessor that captures microphone mono audio, applies gain,
 * resamples cleanly to the target sample rate (e.g. 48000 Hz), and packs
 * 10ms frames into MP01 binary Int16 packets.
 */
class PcmCaptureProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const opts = (options && options.processorOptions) || {};
    this.targetRate = opts.targetSampleRate || 48000;
    this.frameSamples = opts.frameSamples || 480; // 10ms @ 48kHz
    this.gain = 1.0;
    this.muted = false;
    this.seq = 0;

    this._ratio = sampleRate / this.targetRate;
    this._phase = 0;
    this._prevSample = 0;
    this._hasPrev = false;

    this._ring = new Float32Array(this.frameSamples * 8);
    this._ringLen = 0;
    this._levelCounter = 0;
    this._peak = 0;

    this.port.onmessage = (event) => {
      const msg = event.data || {};
      if (typeof msg.gain === "number") {
        this.gain = msg.gain;
      }
      if (typeof msg.muted === "boolean") {
        this.muted = msg.muted;
      }
      if (typeof msg.targetSampleRate === "number" && msg.targetSampleRate > 0) {
        this.targetRate = msg.targetSampleRate;
        this._ratio = sampleRate / this.targetRate;
      }
    };
  }

  _pushResampledSample(value) {
    const scaled = this.muted ? 0 : value * this.gain;
    const absVal = Math.abs(scaled);
    if (absVal > this._peak) {
      this._peak = absVal;
    }

    if (this._ringLen < this._ring.length) {
      this._ring[this._ringLen++] = scaled;
    }

    if (this._ringLen >= this.frameSamples) {
      const outBuf = new ArrayBuffer(12 + this.frameSamples * 2);
      const view = new DataView(outBuf);
      // Magic "MP01"
      view.setUint8(0, 0x4d);
      view.setUint8(1, 0x50);
      view.setUint8(2, 0x30);
      view.setUint8(3, 0x31);
      view.setUint32(4, this.seq >>> 0, true);
      view.setUint32(8, Math.floor(currentTime * 1000) >>> 0, true);
      this.seq = (this.seq + 1) >>> 0;

      for (let i = 0; i < this.frameSamples; i++) {
        const clamped = Math.max(-1, Math.min(1, this._ring[i]));
        view.setInt16(12 + i * 2, Math.round(clamped * 32767), true);
      }

      // Shift remaining samples
      const rem = this._ringLen - this.frameSamples;
      if (rem > 0) {
        this._ring.copyWithin(0, this.frameSamples, this._ringLen);
      }
      this._ringLen = rem;

      this.port.postMessage({ type: "pcm", buffer: outBuf }, [outBuf]);
    }
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0 || !input[0]) {
      return true;
    }
    const channel = input[0];

    if (Math.abs(this._ratio - 1.0) < 1e-6) {
      for (let i = 0; i < channel.length; i++) {
        this._pushResampledSample(channel[i]);
      }
    } else {
      const len = channel.length;
      if (!this._hasPrev && len > 0) {
        this._prevSample = channel[0];
        this._hasPrev = true;
      }

      let pos = this._phase;
      while (pos < len - 1) {
        const idx = Math.floor(pos);
        const frac = pos - idx;
        const s0 = idx < 0 ? this._prevSample : channel[idx];
        const s1 = channel[idx + 1];
        const sample = s0 + (s1 - s0) * frac;
        this._pushResampledSample(sample);
        pos += this._ratio;
      }
      this._phase = pos - len;
      if (len > 0) {
        this._prevSample = channel[len - 1];
      }
    }

    this._levelCounter += channel.length;
    if (this._levelCounter >= 1024) {
      this.port.postMessage({ type: "level", peak: Math.min(1, this._peak) });
      this._peak = 0;
      this._levelCounter = 0;
    }

    return true;
  }
}

registerProcessor("pcm-capture-processor", PcmCaptureProcessor);
