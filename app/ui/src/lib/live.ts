import { api } from "./api";

// Capture is scoped to a single explicit Live task. A late permission grant
// or a slow IPC call must never feed a subsequent session.
export async function microphone(signal: AbortSignal, fail: (error: unknown) => void, level: (rms: number) => void) {
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true },
  });
  let context: AudioContext | undefined;
  const close = () => {
    stream.getTracks().forEach((track) => track.stop());
    void context?.close();
  };
  if (signal.aborted) {
    close();
    throw new Error("Live stopped");
  }
  signal.addEventListener("abort", close, { once: true });
  stream.getAudioTracks()[0].onended = () => fail(new Error("Microphone disconnected"));
  context = new AudioContext({ sampleRate: 24000 });
  await context.audioWorklet.addModule("/live-pcm.js");
  await context.resume();
  const source = context.createMediaStreamSource(stream);
  const node = new AudioWorkletNode(context, "live-pcm", { numberOfOutputs: 0 });
  node.onprocessorerror = () => fail(new Error("Microphone processing failed"));
  const id = crypto.randomUUID();
  let pending = 0;
  let queue = Promise.resolve();
  node.port.onmessage = ({ data }: MessageEvent<ArrayBuffer>) => {
    if (signal.aborted) return;
    // Reuse the 50 ms PCM packet without opening a second audio stream.
    const samples = new Int16Array(data);
    let energy = 0;
    for (const sample of samples) energy += sample * sample;
    level(Math.sqrt(energy / samples.length) / 32768);
    if (++pending > 10) return fail(new Error("Microphone stream stalled"));
    queue = queue.then(async () => {
      if (!signal.aborted) await api.liveAudio(id, Array.from(new Uint8Array(data)));
    }).catch(fail).finally(() => { pending--; });
  };
  return { id, start: () => { if (!signal.aborted) source.connect(node); } };
}
