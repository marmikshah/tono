<script setup lang="ts">
import { withBase } from "vitepress";
import Logo from "./Logo.vue";
</script>
<template>
    <footer class="end">
        <div>
            <a :href="withBase('/')" aria-label="tono homepage"><Logo /></a>
            <nav aria-label="Footer">
                <a :href="withBase('/get-started/')">Documentation</a>
                <a :href="withBase('/showcase')">Examples</a>
                <a href="https://github.com/marmikshah/tono">GitHub</a>
                <a href="https://github.com/marmikshah/tono/blob/master/LICENSE">MIT License</a>
            </nav>
        </div>
    </footer>
</template>
<style scoped>
.end { border-top: 1px solid var(--line-soft); }
.end > div, .end nav { display: flex; align-items: center; gap: 24px; flex-wrap: wrap; }
.end > div { justify-content: space-between; width: min(88%, 1260px); margin-inline: auto; padding-block: 36px; }
.end :deep(.site-logo) { font-size: 23px; }
.end nav { gap: 12px 24px; color: var(--muted); font-size: 13px; }
.end nav a:hover { color: var(--ink); }
</style>
