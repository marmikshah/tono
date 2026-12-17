<script setup lang="ts">
import { onMounted, ref, watch } from "vue";
import { drawScene } from "./scene";
const props = defineProps<{ index: number }>();
const canvas = ref<HTMLCanvasElement>();
function draw() {
    const ctx = canvas.value?.getContext("2d");
    if (ctx) drawScene(ctx, props.index);
}
onMounted(draw);
watch(() => props.index, draw);
</script>
<template>
    <canvas ref="canvas" width="320" height="180" class="scene" aria-hidden="true" />
</template>
<style scoped>
.scene {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
    image-rendering: pixelated;
}
</style>
