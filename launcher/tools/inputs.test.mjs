import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createServer } from "vite";
import { searchIndex } from "../src/search.ts";
import guides from "../src/guides.json" with { type: "json" };

// Load the same lazy language tables as the webview, without a listening port.
const vite = await createServer({ server: { middlewareMode: true, hmr: false, watch: null } });
after(() => vite.close());
const { LANGUAGES, setLanguage, t } = await vite.ssrLoadModule("/src/i18n.ts");
const { binding, mouseNames, shortcuts, settingHelp } = await vite.ssrLoadModule("/src/inputs.ts");

test("guide glyphs keep localized names, search terms and surrounding words", async () => {
  globalThis.document = { documentElement: {} };
  try {
    for (const { name, code } of LANGUAGES) {
      await setLanguage(name);
      assert.equal(document.documentElement.lang, code);
      const rows = guides.controls.flatMap(({ id, rows }) =>
        Array.from({ length: rows }, (_, i) => ["key", "does"].map(field => t(`controls.${id}.${i + 1}.${field}`))).flat());
      const text = rows.join(" ");
      assert.doesNotMatch(text, /[a-zA-Z]\{padB\}|\{padB\}[a-zA-Z]/);
      const html = binding(text) + settingHelp("Multiplayer", t("help.Multiplayer"));
      assert.doesNotMatch(html, /\{\w+\}|aria-label="(?:input\.|")/);
      assert.match(html, /class="pad-button face"/);
      for (const dir of ["dpadDown", "dpadRight", "dpadLeft"]) {
        const glyph = binding(`{${dir}}`);
        assert.match(glyph, /class="pad-direction"/);
        assert.ok(glyph.includes(`<span aria-hidden="true">${t(`input.${dir}`)}</span>`));
      }
      assert.match(binding("{dpadLeft}"), /rotate\(270 /);
      assert.ok(html.includes(`aria-label="${t("input.left")}"`));
      const keywords = [binding(text, true), ...mouseNames()].join(" ");
      const find = searchIndex([{ key: "controls-guide", label: t("ui.tools.controls.title"), path: "", keywords }]);
      for (const term of ["LMB", "RMB", "MMB", "F5", ...mouseNames()]) assert.deepEqual(find(term), [0], term);
    }
  } finally {
    delete globalThis.document;
  }
});

test("plain prose, adjacent CJK, shortcuts and untrusted release text", () => {
  assert.equal(shortcuts("LMB RMB MMB MouseWheel Mouse 4 Mouse5").match(/class="mouse-input"/g).length, 6);
  assert.equal(shortcuts("Ctrl+Enter Alt + Enter").match(/<kbd /g).length, 4);
  assert.equal(shortcuts("Enter vehicle"), "Enter vehicle");
  assert.equal(shortcuts("Alt+Enter F8은").match(/<kbd /g).length, 3);
  assert.doesNotMatch(shortcuts('<script>alert("F3")</script>'), /<script/);
});
