<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef } from "vue";
import { binHz, db, measure } from "../audio/measure";
import type { RenderedAudio } from "../audio/wav";
import { createRenderer } from "../audio/renderClient";
import { sampleUrl } from "../data/catalog";
import { librarySounds } from "../data/library";
import { backgroundMusic } from "../data/bgm";
import Waveform from "./Waveform.vue";

const props = defineProps<{ side: string; selected: boolean; initial: string; elapsed: number }>();
const emit = defineEmits<{ select: []; audio: [result?: { pcm: RenderedAudio; rms: number }] }>();
const renderer = createRenderer();
const groups = [...backgroundMusic, ...librarySounds];
const source = ref(props.initial);
const error = ref("");
const label = ref("");
const metrics = shallowRef<ReturnType<typeof measure>>();
const duration = ref(0);
const rate = ref(0);
const chart = computed(() => {
    const bins = metrics.value?.spectrum ?? [];
    const points: string[] = [];
    for (let i = 1; i < bins.length; i++) {
        const x = Math.log10(binHz(i, rate.value) / 20) / 3;
        if (x < 0 || x > 1) continue;
        const y = Math.max(0, Math.min(100, -db(bins[i]) * 1.25));
        points.push((400 * x).toFixed(2) + "," + y.toFixed(2));
    }
    return points.join(" ");
});
let request = 0;
async function load(file?: File) {
    const id = ++request;
    metrics.value = undefined;
    emit("audio");
    error.value = "";
    try {
        if (file && file.size > 1024 * 1024) throw new Error("Use a SoundDoc up to 1 MiB.");
        const pcm = file
            ? await renderer.renderDocument(await file.text())
            : await renderer.render(sampleUrl(source.value));
        if (id !== request) return;
        duration.value = pcm.left.length / pcm.sampleRate;
        rate.value = pcm.sampleRate;
        metrics.value = measure(pcm);
        emit("audio", { pcm, rms: metrics.value.rms });
    } catch (e) {
        if (id === request) error.value = e instanceof Error ? e.message : String(e);
    }
}
function importFile(event: Event) {
    const input = event.target as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    label.value = file.name;
    source.value = "";
    input.value = "";
    void load(file);
}
onMounted(() => load());
onBeforeUnmount(() => {
    request++;
    renderer.dispose();
});
</script>
<template>
    <section :class="{ selected }">
        <div class="choice">
            <button :aria-pressed="selected" :aria-label="'Listen to ' + side" @click="emit('select')">
                {{ side }}
            </button>
            <select v-model="source" :aria-label="'Recipe ' + side" @change="load()">
                <option v-if="!source" value="" disabled>{{ label }}</option>
                <optgroup v-for="group in groups" :key="group.id" :label="group.title">
                    <option v-for="take in group.variants" :key="take.source" :value="take.source">
                        {{ group.title }} · {{ take.label }}
                    </option>
                </optgroup>
            </select>
        </div>
        <template v-if="metrics">
            <div class="line">
                <span>Waveform</span>
                <span>{{ duration.toFixed(2) }} s</span>
            </div>
            <div class="display">
                <Waveform :values="metrics.envelope" :progress="Math.min(1, elapsed / duration)" />
            </div>
            <div class="line">
                <span>Frequency spectrum</span>
                <span>0 to −80 dB</span>
            </div>
            <svg
                class="display"
                role="img"
                :aria-label="'Average spectrum of ' + side"
                viewBox="0 0 400 100"
                preserveAspectRatio="none"
            >
                <polyline
                    :points="chart"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.5"
                    vector-effect="non-scaling-stroke"
                />
            </svg>
            <div class="line axis">
                <span>20 Hz</span>
                <span>200</span>
                <span>2k</span>
                <span>20k</span>
            </div>
            <div class="line stats">
                <span>Peak {{ db(metrics.peak).toFixed(1) }} dBFS</span>
                <span>RMS {{ db(metrics.rms).toFixed(1) }} dBFS</span>
                <span>{{ rate / 1000 }} kHz</span>
            </div>
        </template>
        <p v-else-if="error" role="alert">{{ error }}</p>
        <p v-else role="status">Rendering {{ side }}…</p>
        <label class="import">
            Load local SoundDoc
            <input
                type="file"
                accept=".json,application/json"
                :aria-label="'Load local SoundDoc ' + side"
                @change="importFile"
            />
        </label>
    </section>
</template>
<style scoped>
section {
    padding: clamp(16px, 2vw, 28px);
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 16px;
    --color: var(--accent);
    min-width: 0;
}
section:nth-child(2) {
    --color: #ffac80;
}
.selected {
    border-color: var(--color);
}
.choice,
.line {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
}
.choice button {
    width: 44px;
    height: 44px;
    flex-shrink: 0;
    color: var(--color);
    background: var(--surface-raised);
    border-radius: 9px;
    font-size: 20px;
    font-weight: 590;
}
.selected button {
    color: var(--paper);
    background: var(--color);
}
select {
    flex: 1;
    min-width: 0;
    height: 44px;
    padding: 0 12px;
    border-radius: 8px;
    border: 1px solid var(--line);
    color: var(--ink);
    background: var(--paper);
    font: inherit;
}
.line {
    margin-block: 22px 10px;
    font-size: 13px;
    color: var(--muted-strong);
}
.line span + span {
    color: var(--muted);
}
.display {
    width: 100%;
    height: 120px;
    display: block;
    color: var(--color);
    background:
        linear-gradient(#ffffff09 1px, transparent 1px) 0 0/100% 25%,
        linear-gradient(90deg, #ffffff0c 1px, transparent 1px) 0 0/16.66% 100%,
        var(--paper);
    border-radius: 6px;
    overflow: hidden;
}
.axis {
    margin-top: 4px;
    font-size: 11px;
}
.stats {
    flex-wrap: wrap;
    border-block: 1px solid var(--line);
    padding-block: 12px;
}
.stats span {
    color: var(--muted-strong);
    font-variant-numeric: tabular-nums;
}
.import {
    display: inline-flex;
    position: relative;
    color: var(--color);
    font-size: 13px;
    padding-block: 8px;
    overflow: hidden;
}
.import:focus-within {
    outline: 2px solid var(--focus);
}
input {
    position: absolute;
    inset: 0;
    opacity: 0;
    width: 100%;
    cursor: pointer;
}
p {
    padding-block: 26px;
    color: var(--muted);
    overflow-wrap: anywhere;
}
</style>
