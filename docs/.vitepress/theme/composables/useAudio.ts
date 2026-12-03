import { onBeforeUnmount, onMounted, reactive } from "vue";
import { sampleId, sampleUrl, type SoundSample } from "../data/catalog";
import { createRenderer } from "../audio/renderClient";
import { createAudioPlayer, createPlayerState } from "../audio/player";

export function useAudioPlayer() {
  const { mount, dispose, toggleRecipe, downloadRecipe, ...player } = createAudioPlayer(
    reactive(createPlayerState()),
    {
      createMedia: () => new Audio(),
      createContext: () => new AudioContext(),
      createRenderer,
      requestFrame: (callback) => requestAnimationFrame(callback),
      cancelFrame: (id) => cancelAnimationFrame(id),
    },
  );
  onMounted(mount);
  onBeforeUnmount(dispose);

  function toggleSample(sample: SoundSample) {
    return toggleRecipe(sampleId(sample), sampleUrl(sample.source));
  }

  function downloadSample(sample: SoundSample) {
    return downloadRecipe(sampleId(sample), sampleUrl(sample.source), sample.source.replace(/\.json$/, ".wav"));
  }

  return { ...player, toggleSample, downloadSample };
}

export type AudioPlayer = ReturnType<typeof useAudioPlayer>;
