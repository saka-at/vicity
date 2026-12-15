// A wire landscape for each preset. Keep the contours in one path so updates
// to the profile picker don't have to reconcile hundreds of SVG elements.
function terrain(level: number) {
  const lines = [];
  for (let z = 0; z < 20; z++) {
    for (let i = 0; i <= 50; i++) {
      const x = i * 5 - 15;
      const ridge = (x - 130 + z * 2) / 42;
      const wave = Math.sin(x / 32 + level * 2 + z / 8);
      const y = 33 + z * 1.65 + wave * 10 - (13 + level * 5) * Math.exp(-ridge * ridge) * Math.cos(z / 10);
      lines.push(i ? "L" : "M", x, " ", y.toFixed(1));
    }
  }
  return `<svg class="terrain" aria-hidden="true" viewBox="0 0 220 70" preserveAspectRatio="none"><path d="${lines.join("")}"/></svg>`;
}

export const landscapes = Array.from({ length: 4 }, (_, i) => terrain(i));

// Folded planes and registration lines echo the diagonal cuts on the controls.
export function ribbon() {
  return `<div class="ribbon" aria-hidden="true"><svg viewBox="0 0 960 580">
    <path d="M200 580 550 0H830L480 580Z" fill="currentColor" opacity=".14"/>
    <path d="M100 580 450 0H510L160 580Z" fill="currentColor" opacity=".35"/>
    <path d="M0 580 350 0M182 580 532 0M530 580 880 0M540 580 890 0" fill="none" stroke="currentColor"/>
    <path d="M830 0 480 580 710 0Z" fill="currentColor" opacity=".25"/>
  </svg></div>`;
}

// The moving surface is confined to the tile. The surrounding controls and
// their hit targets stay anchored while the pointer moves between them.
export function bindDepth(main: HTMLElement) {
  const motion = matchMedia("(prefers-reduced-motion: no-preference)");
  const art = document.querySelector<SVGElement>(".ribbon svg")!;
  let frame = 0;
  main.addEventListener("pointermove", e => {
    if (!motion.matches || e.pointerType === "touch" || e.buttons ||
        main.dataset.tab === "play" || document.documentElement.classList.contains("idle")) return;
    const tile = (e.target as Element).closest<HTMLElement>(".pcard, .look, .tool");
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      art.style.transform = `translate3d(${(0.5 - e.clientX / innerWidth) * 32}px, ${(0.5 - e.clientY / innerHeight) * 22}px, 0)`;
      if (!tile || !tile.isConnected || !tile.matches(":hover")) return;
      const rect = tile.getBoundingClientRect();
      const x = (e.clientX - rect.left) / rect.width;
      const y = (e.clientY - rect.top) / rect.height;
      tile.style.setProperty("--pitch", `${(0.5 - y) * 9}deg`);
      tile.style.setProperty("--yaw", `${(x - 0.5) * 9}deg`);
      tile.style.setProperty("--light", `${x * 100}% ${y * 100}%`);
    });
  });
}
