// Original ViCity glyphs. The text tables name the inputs and place them in
// sentences. Only these renderers supply markup, never the translated text.
import { escape as esc, t } from "./i18n";

const legends: Record<string, string> = {
  Up: "↑", Down: "↓", Left: "←", Right: "→", Backspace: "⌫",
  Command: "⌘",
};

function keyName(key: string) {
  return ["Up", "Down", "Left", "Right", "Space", "Backspace", "CapsLock"].includes(key)
    ? t(`input.${key}`) : key;
}

function attributes(name: string) {
  const label = esc(name);
  return `role="img" aria-label="${label}" title="${label}"`;
}

export function keycap(key: string) {
  const name = keyName(key);
  const title = t("input.key", { key: name });
  return `<kbd class="cap" ${attributes(title)}>${esc(legends[key] ?? name)}</kbd>`;
}

const mouseParts = ["left", "right", "middle", "wheel", "side4", "side5"];
function mouseName(part: string) {
  return part.startsWith("side") ? t("input.side", { n: part.slice(-1) }) : t(`input.${part}`);
}

export function mouse(part: string) {
  const left = "M6 11V9a7 7 0 0 1 7-7v9Z";
  const side = part.startsWith("side");
  const wheel = part === "wheel";
  return `<svg class="mouse-input" ${attributes(mouseName(part))} viewBox="0 0 26 26" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" stroke-linecap="round">
    <rect x="6" y="2" width="14" height="22" rx="7"/>
    <path d="M6 11h14M13 2v9"/>
    ${part === "left" || part === "right" ? `<path class="pressed" d="${left}" ${part === "right" ? 'transform="translate(26 0) scale(-1 1)"' : ""}/>` : ""}
    ${part === "middle" || wheel ? '<rect class="pressed" x="11" y="4" width="4" height="6" rx="2"/>' : ""}
    ${wheel ? '<path d="M23 5v10m-2-8 2-2 2 2m-4 6 2 2 2-2"/>' : ""}
    ${side ? `<rect class="pressed" x="2" y="${part === "side4" ? 15 : 9}" width="3" height="5" rx="1"/>
      <text x="13" y="21" fill="currentColor" stroke="none" text-anchor="middle" font-size="10" font-weight="750">${esc(part.slice(-1))}</text>` : ""}
  </svg>`;
}

export const mouseNames = () => mouseParts.map(mouseName);

export function mouseLegend() {
  return `<div class="mouse-legend">${mouseParts.map(part =>
    `<span>${mouse(part)} <span aria-hidden="true">${esc(mouseName(part))}</span></span>`).join("")}</div>`;
}

// Xbox button names, drawn with simple shapes and readable without colour.
const buttons = ["padA", "padB", "padX", "padY", "LB", "RB", "LT", "RT", "LS", "RS"];
function gamepad(id: string) {
  if (id.startsWith("dpad")) {
    const rotation = id === "dpadRight" ? 90 : id === "dpadDown" ? 180 : id === "dpadLeft" ? 270 : 0;
    return `<svg class="pad-direction" ${attributes(t(`input.${id}`))} viewBox="0 0 24 24">
      <path d="M8 2h8v6h6v8h-6v6H8v-6H2V8h6Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/>
      <path class="pressed" transform="rotate(${rotation} 12 12)" d="M8 2h8v6l-4 3-4-3Z"/>
    </svg>`;
  }
  const key = id.replace(/^pad/, "");
  const shape = key.length === 1 ? "face" : key.endsWith("S") ? "stick" : "shoulder";
  return `<span class="pad-button ${shape}" ${attributes(t("input.pad", { key }))}>${esc(key)}</span>`;
}

// In the guide and multiplayer help, named placeholders distinguish keys
// from ordinary words like "Enter vehicle" and controller B from keyboard B.
export function binding(text: string, plain = false) {
  return text.split(/(\{\w+\})/).map(piece => {
    if (!piece.startsWith("{")) return plain ? piece : esc(piece);
    const id = piece.slice(1, -1);
    if (id === "mouse" || mouseParts.includes(id)) return plain ? mouseName(id) : mouse(id);
    if (id.startsWith("dpad") || buttons.includes(id)) {
      const name = id.startsWith("dpad") ? t(`input.${id}`) : id.replace(/^pad/, "");
      if (plain) return name;
      // A standalone direction is the whole action in the guide. Keep chords compact.
      return id.startsWith("dpad") && piece === text
        ? `${gamepad(id)} <span aria-hidden="true">${esc(name)}</span>`
        : gamepad(id);
    }
    return plain ? keyName(id) : keycap(id);
  }).join("");
}

// Shortcuts in plain prose, including the shipped notes. Match Latin key
// boundaries so adjacent CJK text works too. Escape before inserting glyphs.
const mouseAliases: Record<string, string> = {
  LMB: "left", RMB: "right", MMB: "middle", Mouse4: "side4", Mouse5: "side5", MouseWheel: "wheel",
};
export function shortcuts(text: string) {
  return esc(text).replace(/\b(F(?:1[0-2]|[1-9])|Alt|Tab|(?<=(?:Alt|Ctrl|Strg)\s*\+\s*)Enter|Ctrl|Strg|Backspace|Insert|Inser|Einfg|[LRM]MB|Mouse ?[45]|MouseWheel)\b/g,
    key => {
      const part = mouseAliases[key.replace(" ", "")];
      return part ? mouse(part) : keycap(key);
    });
}

export function settingHelp(id: string, text: string) {
  return id === "Multiplayer" || id === "FirstPerson" ? binding(text) : shortcuts(text);
}
