<script setup lang="ts">
import { onMounted, onBeforeUnmount, ref, watch } from "vue";

const props = defineProps<{ progress: number; profile: number }>();
const surface = ref<HTMLCanvasElement>();
let motion: MediaQueryList | undefined;
let lastPaint = 0;
const points = Array.from({ length: 401 }, (_, i) => {
    const u = i / 400;
    return { u, amp: Math.sin(Math.PI * u) ** 1.4 };
});

// A family of phase-shifted curves forms the ribbon. Draw only on changes
// from the player, with no animation loop running while audio is stopped.
function paint() {
    const ctx = surface.value?.getContext("2d");
    if (!ctx) return;
    lastPaint = performance.now();
    const width = 800,
        height = 408;
    ctx.setTransform(2, 0, 0, 2, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const time = motion?.matches ? 0 : props.progress * Math.PI * 2;
    const shift = props.profile * 1.25 + time;
    const ink = ctx.createLinearGradient(0, 0, width, 0);
    const colors = ["#625fff00", "#8178ff", "#9581ff", "#d1acff", "#ff92c9", "#ff9568", "#ffaf7100"];
    colors.forEach((c, i) => ink.addColorStop(i / (colors.length - 1), c));
    ctx.strokeStyle = ink;
    ctx.globalCompositeOperation = "lighter";
    for (let j = 0; j <= 90; j++) {
        const v = j / 90;
        const phase = v * 3.7 + shift;
        ctx.beginPath();
        ctx.lineWidth = j % 6 === 0 ? 1.16 : 0.76;
        ctx.globalAlpha = 0.32 + 0.27 * Math.cos(phase * 2.5) ** 2;
        for (const { u, amp } of points) {
            const x = u * width;
            const carrier = 15 * u + phase * 0.96 + 0.45 * Math.sin(7 * u - phase);
            const y =
                209 +
                amp *
                    (107 * Math.sin(carrier) +
                        58 * Math.cos(10 * u - v * 3.2 + shift) +
                        24 * Math.cos(28 * u + v * 5.5 + time));
            ctx.lineTo(x, y);
        }
        ctx.stroke();
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = "source-over";
}
onMounted(() => {
    motion = matchMedia("(prefers-reduced-motion: reduce)");
    motion.addEventListener("change", paint);
    paint();
});
onBeforeUnmount(() => motion?.removeEventListener("change", paint));
watch(() => props.profile, paint);
watch(
    () => props.progress,
    (progress) => {
        // The playback clock can tick at the display refresh rate. Keep canvas
        // work bounded on high-refresh displays and leave reduced motion static.
        if (!motion?.matches && (!progress || performance.now() - lastPaint >= 1000 / 30)) paint();
    },
);
</script>
<template>
    <canvas ref="surface" width="1600" height="816" aria-hidden="true" />
</template>
<style scoped>
canvas {
    width: 100%;
    background:
        radial-gradient(ellipse at 45% 52%, #7662ef20, transparent 60%),
        radial-gradient(ellipse at 70% 50%, #ff78610f, transparent 46%);
}
</style>
