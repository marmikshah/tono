import type { RenderedAudio } from "./wav";

// Start both buffers against one Web Audio clock. Switching only changes
// gain, so corresponding notes stay aligned while comparing arrangements.
export function createAudition() {
  let context: AudioContext | undefined;
  let voices: { source: AudioBufferSourceNode; gain: GainNode }[] = [];
  let start = 0;
  function stop() {
    for (const { source, gain } of voices) {
      source.stop();
      source.disconnect();
      gain.disconnect();
    }
    voices = [];
  }
  function mix(selected: number, level: number) {
    if (!context) return;
    const now = context.currentTime;
    voices.forEach(({ gain }, i) => {
      const param = gain.gain;
      const value = param.value;
      param.cancelScheduledValues(now);
      param.setValueAtTime(value, now);
      param.linearRampToValueAtTime(selected === i ? level : 0, now + 0.012);
    });
  }
  function play(pair: RenderedAudio[], selected: number, level: number) {
    stop();
    const ctx = (context ??= new AudioContext());
    const ready = ctx.resume();
    voices = pair.map((audio, index) => {
      const buffer = ctx.createBuffer(2, audio.left.length, audio.sampleRate);
      buffer.copyToChannel(audio.left, 0);
      buffer.copyToChannel(audio.right, 1);
      const source = ctx.createBufferSource();
      source.buffer = buffer;
      const gain = ctx.createGain();
      gain.gain.value = selected === index ? level : 0;
      source.connect(gain).connect(ctx.destination);
      return { source, gain };
    });
    start = ctx.currentTime + 0.015;
    for (const voice of voices) voice.source.start(start);
    return ready;
  }
  return {
    play,
    mix,
    stop,
    elapsed: () => Math.max(0, (context?.currentTime ?? 0) - start),
    dispose() {
      stop();
      void context?.close();
    },
  };
}
