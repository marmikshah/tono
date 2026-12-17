<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowReactive, watch } from "vue";
import { matchedGain } from "../audio/measure";
import { createAudition } from "../audio/audition";
import type { RenderedAudio } from "../audio/wav";
import ComparisonPanel from "../components/ComparisonPanel.vue";
import Icon from "../components/Icon.vue";
import { backgroundMusic } from "../data/bgm";
import { librarySounds } from "../data/library";

const demo = backgroundMusic.find((t) => t.id === "neon-sprint")!;
const initial = ref(demo.variants.slice(0, 2).map((t) => t.source));
onMounted(() => {
    // A URL may only choose entries in the local catalog.
    const source = new URLSearchParams(location.search).get("source");
    const group = [...librarySounds, ...backgroundMusic].find((g) =>
        g.variants.some((t) => t.source === source),
    );
    if (group && source) {
        const next = group.variants.find((t) => t.source !== source);
        if (next) initial.value = [source, next.source];
    }
});
const tracks = shallowReactive<Array<{ pcm: RenderedAudio; rms: number } | undefined>>([undefined, undefined]);
const selected = ref(0);
const match = ref(true);
const playing = ref(false);
const elapsed = ref(0);
const message = ref("");
const gain = computed(() =>
    match.value ? matchedGain(tracks[selected.value]?.rms ?? 0, tracks[1 - selected.value]?.rms ?? 0) : 1,
);
let frame = 0;
const playback = createAudition();
let attempt = 0;
function stop() {
    attempt++;
    playback.stop();
    playing.value = false;
    elapsed.value = 0;
    cancelAnimationFrame(frame);
}
function update() {
    elapsed.value = playback.elapsed();
    const pcm = tracks[selected.value]?.pcm;
    if (!pcm || elapsed.value >= pcm.left.length / pcm.sampleRate) stop();
    else frame = requestAnimationFrame(update);
}
watch([selected, gain], () => {
    if (playing.value) playback.mix(selected.value, gain.value);
});
async function play() {
    if (playing.value) return stop();
    if (!tracks[0] || !tracks[1]) return;
    message.value = "";
    const id = ++attempt;
    playing.value = true;
    try {
        await playback.play([tracks[0].pcm, tracks[1].pcm], selected.value, gain.value);
        if (id === attempt) update();
    } catch {
        if (id !== attempt) return;
        stop();
        message.value = "Audio could not start. Check your playback device and try again.";
    }
}
onBeforeUnmount(() => {
    stop();
    playback.dispose();
});
</script>
<template>
    <main id="main-content" class="compare" tabindex="-1">
        <h1>Compare sounds</h1>
        <p>Pick two recipes or open local JSON files. Switch sides while they play on the same clock.</p>
        <div class="controls">
            <button class="button button-primary" :disabled="!tracks[0] || !tracks[1]" @click="play">
                <Icon :name="playing ? 'stop' : 'play'" :size="17" />
                {{ playing ? "Stop" : "Play" }}
            </button>
            <div class="switch" role="group" aria-label="Audible side">
                <button
                    v-for="(side, index) in ['A', 'B']"
                    :key="side"
                    :aria-pressed="selected === index"
                    @click="selected = index"
                >
                    {{ side }}
                </button>
            </div>
            <label>
                <input v-model="match" type="checkbox" />
                Match RMS
            </label>
        </div>
        <p v-if="message" role="alert">{{ message }}</p>
        <div class="pair">
            <ComparisonPanel
                v-for="(side, index) in ['A', 'B']"
                :key="initial[index]"
                :side="side"
                :initial="initial[index]"
                :selected="selected === index"
                :elapsed="elapsed"
                @select="selected = index"
                @audio="
                    stop();
                    tracks[index] = $event;
                "
            />
        </div>
        <p class="note">
            RMS matching turns down the louder side during playback. Charts show original levels. Your files
            stay on this device.
        </p>
    </main>
</template>
<style scoped>
.compare {
    width: min(88%, 1180px);
    margin: 52px auto 70px;
}
h1 {
    font-size: clamp(34px, 4vw, 55px);
    line-height: 1.1;
    font-weight: 600;
    letter-spacing: -0.055em;
}
.compare p {
    color: var(--muted);
    font-size: 16px;
    margin-top: 12px;
}
.compare .note {
    font-size: 13px;
    margin-top: 22px;
}
.pair {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 22px;
}
.controls,
label,
.switch {
    display: flex;
    align-items: center;
}
.controls {
    gap: 16px;
    margin: 30px 0 20px;
    position: sticky;
    top: var(--site-header-height);
    z-index: 4;
    padding-block: 8px;
    background: var(--paper);
    flex-wrap: wrap;
}
.controls .button {
    min-width: 110px;
    font-weight: 560;
}
.controls button:disabled {
    opacity: 0.5;
    cursor: wait;
}
.switch {
    padding: 3px;
    background: var(--surface);
    border-radius: 9px;
}
.switch button {
    min-width: 50px;
    min-height: 40px;
    color: var(--muted);
    border-radius: 6px;
}
.switch button[aria-pressed="true"] {
    background: var(--surface-hover);
    color: var(--accent-ink);
}
.switch button + button[aria-pressed="true"] {
    color: #ffac80;
}
label {
    gap: 8px;
    margin-left: auto;
}
input {
    width: 16px;
    height: 16px;
    accent-color: var(--accent);
}
@media (max-width: 760px) {
    .pair {
        grid-template-columns: minmax(0, 1fr);
    }
    .controls {
        gap: 8px;
    }
    .controls .button {
        min-width: 0;
        padding-inline: 12px;
    }
    .switch button {
        min-width: 40px;
    }
    label {
        font-size: 13px;
    }
}
</style>
