// AudioWorklet runs independently of React and window painting.
class LivePcm extends AudioWorkletProcessor {
  buffer = new DataView(new ArrayBuffer(2400));
  offset = 0;
  process(inputs) {
    const samples = inputs[0]?.[0];
    if (!samples) return true;
    for (const sample of samples) {
      this.buffer.setInt16(this.offset, Math.round(Math.max(-1, Math.min(1, sample)) * 32767), true);
      this.offset += 2;
      if (this.offset === this.buffer.byteLength) {
        const bytes = this.buffer.buffer;
        this.port.postMessage(bytes, [bytes]);
        this.buffer = new DataView(new ArrayBuffer(2400));
        this.offset = 0;
      }
    }
    return true;
  }
}
registerProcessor("live-pcm", LivePcm);
