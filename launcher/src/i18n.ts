/// <reference types="vite/client" />
// The launcher's texts in the classic launcher's eleven languages, picked by the Language setting both launchers
// share (vicity.ini). The texts are in src/locales/<code>.json, one flat table per language; the backend reads the same
// files (src-tauri/src/i18n.rs), so a text has one key wherever it is made. English is the source and the fallback: a
// key a language lacks (or has empty) shows the English text.
//
// Placeholders are named, in braces: t("mods.removed", { name }) for "{name} is in the recycle bin.". A text that
// depends on a number has one key per plural form (`.one`, `.other`, and `.few` / `.many` where the language has
// them): tn("mods.count", n) picks the form and passes {n}. Translations are plain text, never HTML: th() escapes the
// text and puts in its placeholders as given, for markup around a value (escape what goes in).

import en from "./locales/en.json";

type Table = Record<string, string>;

// English is in the bundle; another language's table is its own chunk, loaded when it is picked.
const LOADERS = import.meta.glob<Table>(["./locales/*.json", "!./locales/en.json"], { import: "default" });
const loaded: Record<string, Table> = { en };

/** The languages in the classic launcher's order: what vicity.ini stores (`name`), the file, and the picker's label. */
export const LANGUAGES: { name: string; code: string; english: string }[] = [
  { name: "English", code: "en", english: "English" },
  { name: "Español", code: "es", english: "Spanish" },
  { name: "Português", code: "pt", english: "Portuguese" },
  { name: "Français", code: "fr", english: "French" },
  { name: "Русский", code: "ru", english: "Russian" },
  { name: "Deutsch", code: "de", english: "German" },
  { name: "Türkçe", code: "tr", english: "Turkish" },
  { name: "简体中文", code: "zh-Hans", english: "Chinese Simplified" },
  { name: "繁體中文", code: "zh-Hant", english: "Chinese Traditional" },
  { name: "한국어", code: "ko", english: "Korean" },
  { name: "日本語", code: "ja", english: "Japanese" },
];

/** The picker's label, as the classic launcher shows it: "Español (Spanish)". */
export const languageLabel = (name: string) => {
  const l = LANGUAGES.find((x) => x.name === languageName(name));
  return !l || l.code === "en" ? languageName(name) : `${l.name} (${l.english})`;
};

/** A saved value as vicity.ps1 reads it: a " (Spanish)" left by an older classic launcher is dropped. */
export const languageName = (v: string) => (v ?? "").trim().replace(/\s*\([^)]+\)$/, "").trim();

const EN = LANGUAGES[0];
let cur = EN;
let table: Table = en;
let picks = 0;

/** Picks the language by its saved name (vicity.ini's `Language`); an unknown one is English, as in vicity.ps1. A table that
 * cannot be loaded leaves English. False when a later pick came first (this one then changes nothing). */
export async function setLanguage(name: string): Promise<boolean> {
  const l = LANGUAGES.find((x) => x.name === languageName(name)) ?? EN;
  const pick = ++picks;
  if (!loaded[l.code]) {
    try {
      loaded[l.code] = await LOADERS[`./locales/${l.code}.json`]();
    } catch {
      loaded[l.code] = {};
    }
  }
  // A later pick that loaded first stays.
  if (pick !== picks) return false;
  cur = l;
  table = loaded[l.code];
  document.documentElement.lang = l.code;
  return true;
}

/** The language picked now (its code, as in `lang`). */
export const languageCode = () => cur.code;

function look(key: string): string {
  const v = table[key];
  if (v) return v;
  const e = (en as Table)[key];
  // English has every key the code asks for (the backend's i18n tests check it); the key itself is the last resort.
  return e || key;
}

const fill = (text: string, params: Record<string, string | number> | undefined, put: (v: string) => string) =>
  params ? text.replace(/\{(\w+)\}/g, (m, k: string) => (k in params ? put(String(params[k])) : m)) : text;

/** The text of `key` in the picked language, its placeholders filled in. */
export function t(key: string, params?: Record<string, string | number>): string {
  return fill(look(key), params, (v) => v);
}

/** The plural form of a language for `n` (the CLDR categories the eleven languages use). The backend has the same. */
export function plural(code: string, n: number): "one" | "few" | "many" | "other" {
  const i = Math.abs(Math.trunc(n));
  const whole = Number.isInteger(n);
  switch (code) {
    case "en": case "de": case "es": case "tr":
      return whole && i === 1 ? "one" : "other";
    case "fr": case "pt":
      return i === 0 || i === 1 ? "one" : "other";
    case "ru": {
      if (!whole) return "other";
      const d = i % 10;
      const h = i % 100;
      if (d === 1 && h !== 11) return "one";
      if (d >= 2 && d <= 4 && (h < 12 || h > 14)) return "few";
      return "many";
    }
    default:
      return "other";
  }
}

/** The text of `key` for the number `n` (passed as {n}): `key.one`, `key.few`, `key.many` or `key.other`. */
export function tn(key: string, n: number, params?: Record<string, string | number>): string {
  const p = { n, ...params };
  const own = table[`${key}.${plural(cur.code, n)}`] || table[`${key}.other`];
  const text = own || (en as Table)[`${key}.${plural("en", n)}`] || (en as Table)[`${key}.other`] || key;
  return fill(text, p, (v) => v);
}

export const escape = (s: string) => s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);

/** As t(), as HTML: the text escaped, its placeholders put in as given (markup allowed: escape the values first). */
export function th(key: string, params?: Record<string, string | number>): string {
  const text = look(key);
  if (!params) return escape(text);
  let out = "";
  let last = 0;
  for (const m of text.matchAll(/\{(\w+)\}/g)) {
    out += escape(text.slice(last, m.index));
    out += m[1] in params ? String(params[m[1]]) : escape(m[0]);
    last = m.index! + m[0].length;
  }
  return out + escape(text.slice(last));
}
