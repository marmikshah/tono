// Original, deterministic cartridge art. Render at a fixed pixel resolution
// so the same landscape works as a cover or a thumbnail.
const palettes = [
  ["#100f42", "#5740cc", "#f16dcb", "#ffbf95", "#6c309b", "#351c73", "#170f42", "#090720"],
  ["#064653", "#1f9f9c", "#97e9bc", "#fff6b4", "#509c82", "#177076", "#0a4651", "#062437"],
  ["#682569", "#e75a64", "#ff9944", "#ffeca1", "#ca513b", "#892c43", "#461d3c", "#210f28"],
  ["#111345", "#194fb3", "#4690ee", "#baf6ff", "#3c5acf", "#293685", "#15194f", "#090a29"],
];

export function drawScene(ctx: CanvasRenderingContext2D, index: number) {
  const style = index % palettes.length;
  const colors = palettes[style];
  let state = index + 53;
  const random = () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 4294967296;
  };
  function block(x: number, y: number, w: number, h: number, ink: string) {
    ctx.fillStyle = ink;
    ctx.fillRect(Math.round(x), Math.round(y), Math.round(w), Math.round(h));
  }
  const sky = ctx.createLinearGradient(0, 0, 0, 130);
  colors.slice(0, 4).forEach((color, i) => sky.addColorStop(i / 3, color));
  ctx.fillStyle = sky;
  ctx.fillRect(0, 0, 320, 180);
  for (let i = 0; i < 136; i++) {
    const x = random() * 320,
      y = random() * 80;
    block(x, y, 1, 1, "#ffffffa8");
    if (i % 22 === 0) {
      block(x - 2, y, 5, 1, "#ffffffaa");
      block(x, y - 2, 1, 5, "#ffffffaa");
    }
  }
  const sun = [195, 111, 182, 208][style];
  const r = [37, 22, 47, 30][style];
  for (let dy = -r; dy <= r; dy++) {
    const dx = Math.floor(Math.sqrt(r * r - dy * dy));
    if (style === 0 && dy > 3 && dy % 5 === 0) continue;
    block(sun - dx, 67 + dy, dx * 2, 1, dy > 9 && style === 0 ? "#ff9487" : colors[3]);
  }
  for (let i = 0; i < 48; i++) {
    const x = random() * 320,
      y = random() * 71 + 25;
    block(x, y, random() * 45 + 8, 1 + random() * 3, "#fff5d32a");
  }
  for (let layer = 0; layer < 4; layer++) {
    const ink = colors[layer + 4];
    const skyline = style === 0;
    let noise = 0;
    for (let x = 0; x < 320; x++) {
      noise = noise * 0.92 + random() * 4 - 2;
      const ridge =
        102 +
        layer * 21 -
        0.2 * Math.abs(x - sun) +
        15 * Math.sin(x * 0.027 + layer * 4 + index) +
        5 * Math.sin(x * 0.068 + layer);
      const y = Math.round(ridge + (style === 2 ? 0 : noise));
      block(x, y, 1, 180 - y, ink);
      if (skyline && x % 8 === 0) {
        const top = y - Math.floor(random() * 44);
        block(x, top, 10, 55, ink);
        block(x + 2, top - 4, 5, 5, ink);
        if (random() > 0.7) block(x + 3, top - 19, 1, 18, ink);
        for (let j = top + 3; j < y; j += 4) {
          if (random() > 0.45) block(x + 1, j, 2 + 5 * random(), 1, random() > 0.5 ? "#ff8ec7" : "#998aff");
        }
      }
      if ((style === 1 || style === 3) && random() < 0.11 + layer / 20) {
        const h = Math.floor((layer + 1) * (3 + 10 * random()));
        for (let j = 1; j <= h; j++) {
          const size = Math.floor((1 - j / h) * h * 0.2 * (1 - (j % 5) / 12));
          block(x - size, y - j, 2 * size + 1, 1, ink);
        }
      }
    }
  }
}
