<script setup lang="ts">
import { withBase } from "vitepress";
import { ref } from "vue";
import Icon from "../Icon.vue";

const examples = {
    CLI: "cargo install tono\ntono generate coin --seed 42 --count 4 -o coins",
    Rust: "use tono_core::generate::{generate_sfx, SfxSpec, SfxTemplate};\n\nlet spec = SfxSpec::new(SfxTemplate::Coin, 42);\nlet sound = generate_sfx(&spec).unwrap();\nlet samples = tono_core::render::render(&sound);",
    Python: 'from pathlib import Path\nimport tono\n\nrecipe = Path("coins/coin_v0.json").read_text()\nsamples = tono.render(recipe)',
};
const hints = {
    CLI: "Open coins/index.html to audition four pickups.",
    Rust: "Add tono-core with Cargo, then run inside main().",
    Python: "Install tono-py and generate the recipes with the CLI first.",
};
const language = ref<keyof typeof examples>("CLI");
const message = ref("");
async function copy() {
    try {
        await navigator.clipboard.writeText(examples[language.value]);
        message.value = "Copied";
    } catch {
        message.value = "Select the text to copy";
    }
}
</script>
<template>
    <section class="start">
        <div>
            <h2>Keep the recipe.</h2>
            <p>
                Every sound starts as editable JSON. Save the recipe, engine version, and seed to reproduce the
                same samples across supported platforms.
            </p>
            <a :href="withBase('/get-started/quickstart')">
                Make your first sound
                <Icon name="arrow" :size="17" />
            </a>
        </div>
        <div class="terminal">
            <nav aria-label="Code examples">
                <button
                    v-for="(_, tab) in examples"
                    :key="tab"
                    :aria-pressed="language === tab"
                    @click="
                        language = tab;
                        message = '';
                    "
                >
                    {{ tab }}
                </button>
                <button aria-label="Copy code" @click="copy">
                    <span role="status">{{ message }}</span>
                    <Icon name="copy" :size="16" />
                </button>
            </nav>
            <pre tabindex="0"><code>{{ examples[language] }}</code></pre>
            <p>{{ hints[language] }}</p>
        </div>
    </section>
</template>
<style scoped>
.start {
    display: grid;
    grid-template-columns: 0.9fr 1.15fr;
    align-items: center;
    gap: 8%;
    padding-block: 90px;
}
.start h2 {
    font-size: clamp(30px, 3.3vw, 48px);
    font-weight: 590;
    letter-spacing: -0.055em;
    line-height: 1.15;
}
.start p {
    margin-block: 15px 20px;
    font-size: 16px;
    color: var(--muted);
    max-width: 430px;
}
.start a,
nav button {
    display: inline-flex;
    gap: 10px;
    align-items: center;
    color: var(--accent-ink);
    font-weight: 540;
}
.terminal {
    min-width: 0;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 14px;
}
nav {
    display: flex;
    border-bottom: 1px solid var(--line);
    padding-inline: 12px;
}
nav button {
    padding: 12px;
    font-size: 13px;
    color: var(--muted);
    border-bottom: 2px solid transparent;
}
nav button:last-child {
    margin-left: auto;
}
nav button[aria-pressed="true"] {
    border-color: var(--accent);
    color: var(--ink);
}
.terminal pre {
    overflow: auto;
    padding: 24px;
    color: #c9c0ff;
    font-size: 14px;
    line-height: 1.9;
}
.terminal p {
    margin: 0 24px 20px;
    font-size: 13px;
}
@media (max-width: 760px) {
    .start {
        grid-template-columns: minmax(0, 1fr);
        gap: 28px;
        padding-block: 55px;
    }
    .terminal pre {
        white-space: pre-wrap;
        overflow-wrap: anywhere;
        padding: 16px;
        font-size: 12px;
    }
    .terminal p {
        margin-inline: 16px;
    }
}
</style>
