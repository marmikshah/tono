<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { withBase } from "vitepress";
import { useAudioPlayer } from "../composables/useAudio";
import { backgroundMusic } from "../data/bgm";
import { librarySounds } from "../data/library";
import { sampleId } from "../data/catalog";
import Icon from "../components/Icon.vue";
import Waveform from "../components/Waveform.vue";
import SceneCover from "../components/SceneCover.vue";
import Signal from "../components/home/Signal.vue";
import QuickStart from "../components/home/QuickStart.vue";

const player = useAudioPlayer();
const { state } = player;
const themes = ["neon-sprint", "sunlit-garden", "lantern-trail", "starfall-hollow"].map(
    (id) => backgroundMusic.find((t) => t.id === id)!,
);
const sounds = ["coin-pickup", "power-up", "glass-chord", "teleport-in", "rainfall", "kick-tight"].map(
    (id) => librarySounds.find((t) => t.id === id)!,
);
const selected = ref(0);
const track = computed(() => themes[selected.value]);
const sample = computed(() => track.value.variants[0]);
const current = computed(() => state.activeId === sampleId(sample.value));
const progress = computed(() => (current.value ? state.progress : 0));
function play(i: number) {
    selected.value = i;
    void player.toggleSample(themes[i].variants[0]);
}
function playing(i: number) {
    return state.activeId === sampleId(themes[i].variants[0]) && state.playing;
}
function cycle(step: number) {
    const next = (selected.value + step + themes.length) % themes.length;
    if (current.value && state.playing) play(next);
    else {
        player.stop();
        selected.value = next;
    }
}
onMounted(() => {
    // Preserve legacy bookmarks from when the library was the homepage.
    const params = new URLSearchParams(location.search);
    if (["q", "kind", "category", "saved"].some((key) => params.has(key))) {
        const target = params.get("kind") === "bgm" ? "/bgm" : "/sounds";
        params.delete("kind");
        location.replace(withBase(target) + (params.size ? "?" + params.toString() : ""));
    }
});
</script>
<template>
    <main id="main-content" tabindex="-1" class="home">
        <section class="intro wrap">
            <div class="pitch">
                <p class="eyebrow">Open-source audio engine</p>
                <h1>
                    Game audio,
                    <br />
                    <em>made with code.</em>
                </h1>
                <p class="summary">
                    Build sound effects and adaptive music with a deterministic audio engine. Try it in your
                    browser or use Rust, Python, and the CLI.
                </p>
                <div class="actions">
                    <a class="button button-primary" :href="withBase('/create')">
                        Open Studio
                        <Icon name="arrow" :size="18" />
                    </a>
                    <a class="button button-outline" :href="withBase('/get-started/')">
                        <Icon name="book" :size="18" />
                        Get started
                    </a>
                </div>
            </div>
            <div class="instrument" aria-label="Music preview">
                <div class="plot">
                    <Signal :progress="progress" :profile="selected" />
                </div>
                <div class="deck">
                    <button
                        class="listen"
                        :aria-label="(playing(selected) ? 'Pause ' : 'Play ') + track.title"
                        @click="play(selected)"
                    >
                        <Icon :name="playing(selected) ? 'pause' : 'play'" :size="22" />
                    </button>
                    <div class="now" aria-live="polite">
                        <strong>{{ track.title }}</strong>
                        <span>
                            {{
                                state.loadingId === sampleId(sample)
                                    ? "Rendering…"
                                    : track.bpm + " BPM · " + track.key
                            }}
                        </span>
                    </div>
                    <Waveform :values="sample.waveform" :progress="progress" />
                    <button class="icon-button prev" aria-label="Previous theme" @click="cycle(-1)">
                        <Icon name="chevron-right" />
                    </button>
                    <button class="icon-button" aria-label="Next theme" @click="cycle(1)">
                        <Icon name="chevron-right" />
                    </button>
                </div>
            </div>
        </section>
        <p v-if="state.error" class="wrap audio-error" role="alert">{{ state.error }}</p>
        <div class="shelf">
            <section class="wrap">
                <header>
                    <h2>Featured music</h2>
                    <a :href="withBase('/bgm')">
                        Browse music
                        <Icon name="arrow" :size="16" />
                    </a>
                </header>
                <div class="albums">
                    <article v-for="(theme, index) of themes" :key="theme.id">
                        <button
                            :aria-label="(playing(index) ? 'Pause ' : 'Play ') + theme.title + ' preview'"
                            :class="{ on: playing(index) }"
                            @click="play(index)"
                        >
                            <SceneCover :index="index" />
                            <span><Icon :name="playing(index) ? 'pause' : 'play'" :size="17" /></span>
                        </button>
                        <a :href="withBase('/bgm?q=' + encodeURIComponent(theme.title))">{{ theme.title }}</a>
                        <p>{{ theme.bpm }} BPM · {{ theme.key }}</p>
                    </article>
                </div>
            </section>
            <section class="wrap fx">
                <header>
                    <h2>Sound effects</h2>
                    <a :href="withBase('/sounds')">
                        Browse effects
                        <Icon name="arrow" :size="16" />
                    </a>
                </header>
                <div class="auditions">
                    <button
                        v-for="sound in sounds"
                        :key="sound.id"
                        :aria-label="
                            (state.playing && state.activeId === sampleId(sound.variants[0])
                                ? 'Pause '
                                : 'Play ') + sound.title
                        "
                        :aria-busy="state.loadingId === sampleId(sound.variants[0])"
                        @click="player.toggleSample(sound.variants[0])"
                    >
                        <Icon
                            :name="
                                state.playing && state.activeId === sampleId(sound.variants[0])
                                    ? 'pause'
                                    : 'play'
                            "
                            :size="17"
                        />
                        {{ sound.title }}
                        <Waveform
                            :values="sound.variants[0].waveform"
                            compact
                            :progress="state.activeId === sampleId(sound.variants[0]) ? state.progress : 0"
                        />
                    </button>
                </div>
            </section>
        </div>
        <QuickStart class="wrap" />
    </main>
</template>
<style scoped>
.home {
    overflow: clip;
}
.wrap {
    width: min(1260px, 88%);
    margin-inline: auto;
}
.intro {
    display: grid;
    grid-template-columns: 1.03fr 1fr;
    gap: 2vw;
    align-items: center;
    padding-block: clamp(60px, 7vw, 112px);
}
.pitch {
    position: relative;
    z-index: 1;
}
.eyebrow {
    display: flex;
    align-items: center;
    gap: 12px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.13em;
    text-transform: uppercase;
    color: var(--accent-ink);
}
.eyebrow::before {
    content: "";
    width: 23px;
    height: 2px;
    background: var(--accent);
}
.pitch h1 {
    margin-block: 21px 23px;
    font-size: clamp(43px, 5.68vw, 82px);
    line-height: 1.035;
    letter-spacing: -0.061em;
    font-weight: 620;
}
.pitch h1 em {
    color: #b8a4ff;
}
.pitch .summary {
    max-width: 465px;
    color: var(--muted-strong);
    line-height: 1.6;
    font-size: clamp(16px, 1.28vw, 19px);
    letter-spacing: -0.012em;
}
.actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 12px;
    margin-top: 32px;
}
.actions .button {
    border-radius: 9px;
    font-weight: 570;
    min-height: 49px;
    padding-inline: 23px;
    font-size: 15px;
}
.instrument {
    min-width: 0;
    position: relative;
}
.plot {
    position: relative;
    margin: -9% -15% 0;
}
.plot::before {
    content: "";
    position: absolute;
    inset: 0;
    background: radial-gradient(#aaa4ef40 0.7px, transparent 0.95px) center / 20px 20px;
    mask-image: radial-gradient(ellipse, black 40%, transparent 72%);
}
.plot canvas {
    position: relative;
    display: block;
}
.deck {
    display: flex;
    align-items: center;
    position: relative;
    gap: 16px;
    width: min(100%, 455px);
    margin: -2% auto 0;
    padding: 11px 15px;
    border-radius: 16px;
    background: #191820dc;
    border: 1px solid #ffffff19;
    box-shadow: 0 20px 50px #0004;
}
.listen {
    display: grid;
    place-items: center;
    width: 44px;
    height: 44px;
    border-radius: 50%;
    background: var(--ink);
    color: var(--paper);
}
.listen:hover,
.albums button:hover span {
    background: var(--accent);
}
.now {
    display: grid;
    gap: 1px;
    white-space: nowrap;
}
.now strong {
    font-size: 14px;
    font-weight: 600;
    letter-spacing: -0.02em;
}
.now span,
.albums p {
    font-size: 12px;
    color: var(--muted);
}
.deck .waveform {
    flex: 1;
    min-width: 0;
    height: 30px;
    margin-inline: 6px;
}
.deck .icon-button {
    width: 28px;
}
.prev {
    transform: rotate(180deg);
    margin-right: -12px;
}
.shelf {
    border-block: 1px solid var(--line-soft);
    background: #0e0e14;
    padding-block: 45px 60px;
}
.shelf header,
.shelf header a {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
}
.shelf header {
    margin-bottom: 21px;
}
.shelf h2 {
    font-size: clamp(23px, 2.1vw, 32px);
    font-weight: 570;
    line-height: 1.3;
    letter-spacing: -0.045em;
}
.shelf header a {
    color: var(--accent-ink);
    font-weight: 520;
    font-size: 14px;
}
.albums {
    display: grid;
    gap: 20px;
    grid-template-columns: repeat(4, 1fr);
}
.albums button {
    position: relative;
    width: 100%;
    aspect-ratio: 16/9;
    overflow: hidden;
    border-radius: 12px;
    display: block;
}
.albums button span {
    position: absolute;
    left: 13px;
    bottom: 13px;
    width: 37px;
    height: 37px;
    border-radius: 50%;
    background: #fffffff0;
    color: #100d18;
    display: grid;
    place-items: center;
    transition: transform 0.16s;
}
.albums .on span {
    background: var(--accent);
}
.albums button:hover span {
    transform: scale(1.1);
}
.albums a {
    display: inline-block;
    margin-top: 12px;
    font-size: 16px;
    font-weight: 560;
    letter-spacing: -0.018em;
}
.shelf a:hover {
    color: var(--accent-hover);
    text-decoration: underline;
    text-underline-offset: 4px;
}
.fx {
    margin-top: 52px;
}
.auditions {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 12px;
}
.auditions button {
    display: flex;
    align-items: center;
    gap: 14px;
    background: var(--surface);
    min-height: 60px;
    padding: 10px 18px;
    border-radius: 9px;
    font-weight: 530;
}
.auditions button:hover {
    background: var(--surface-raised);
}
.auditions svg:first-child {
    color: var(--accent);
}
.auditions .waveform {
    width: 30%;
    margin-left: auto;
    height: 30px;
}
@media (max-width: 980px) {
    .intro {
        grid-template-columns: 1fr 1fr;
        gap: 4%;
    }
    .pitch h1 {
        font-size: 5.5vw;
    }
    .deck {
        gap: 11px;
    }
    .albums {
        gap: 14px;
    }
    .auditions {
        grid-template-columns: 1fr 1fr;
    }
}
@media (max-width: 760px) {
    .intro {
        display: block;
        padding-block: 46px 39px;
    }
    .pitch h1 {
        font-size: min(11.6vw, 65px);
        margin-block: 16px;
    }
    .actions {
        margin-top: 23px;
        gap: 10px;
    }
    .actions .button {
        font-size: 14px;
        padding-inline: 15px;
    }
    .instrument {
        max-width: 440px;
        margin: 24px auto 0;
    }
    .plot {
        margin: 0 -10% -3%;
    }
    .deck {
        padding: 9px 11px;
    }
    .deck .icon-button {
        width: 34px;
    }
    .deck .waveform {
        margin: 0;
    }
    .albums {
        grid-template-columns: repeat(2, 1fr);
        gap: 22px 13px;
    }
    .albums a {
        font-size: 14px;
        margin-top: 9px;
    }
    .albums button span {
        left: 7px;
        bottom: 7px;
        width: 31px;
        height: 31px;
    }
    .shelf {
        padding-block: 34px;
    }
    .shelf header a {
        font-size: 13px;
    }
    .auditions {
        grid-template-columns: 1fr;
    }
}
</style>
