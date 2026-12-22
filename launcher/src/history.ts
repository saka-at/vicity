// The Benchmark history's logic, apart from the window (main.ts): which runs may be set side by side, and where the
// title's frame intervals go in the chart. The shapes are the backend's (src-tauri/src/history.rs).

export interface HistRun {
  report: string; pass: string; made: string | null; version: string | null; engine: string | null;
  cpu: string | null; gpu: string | null; driver: string | null; scenario: string | null; playedWith: string | null;
  settings: Record<string, string>;
  fpsAverage: number | null; low1pct: number | null; msP99: number | null; estimated: boolean;
  state: "comparable" | "rejected" | "unverified" | "summary";
  issues: { code: string; text: string }[]; reasons: string[]; hasFrames: boolean;
}
export interface History { runs: HistRun[]; reports: number; shown: number; unreadable: number }
/** About a second of a segment (ms from its start). No `us`: the report keeps no frames of it. */
export interface HistRow { from: number; to: number; us: number[] | null }
export interface HistSegment { name: string; durationMs: number; rows: HistRow[] }

export const runId = (r: HistRun) => `${r.report}/${r.pass}`;

/** The runs `run` may be compared with: both comparable, of the same pass of the same scenario. */
export function rivals(run: HistRun, all: HistRun[]): HistRun[] {
  if (run.state !== "comparable" || !run.scenario) return [];
  return all.filter((r) => r.state === "comparable" && runId(r) !== runId(run) && r.pass === run.pass && r.scenario === run.scenario);
}

/** `a` less `b`, of the figures as they are shown (one decimal). Null when either has none. */
export function delta(a: number | null, b: number | null): number | null {
  if (a === null || b === null) return null;
  return (Math.round(a * 10) - Math.round(b * 10)) / 10;
}

/** What two runs differ in besides their figures: "build", "cpu", "gpu", "driver", then settings by name. */
export function differences(a: HistRun, b: HistRun): string[] {
  const out: string[] = [];
  if (a.engine !== b.engine || a.version !== b.version) out.push("build");
  for (const k of ["cpu", "gpu", "driver"] as const) if (a[k] !== b[k]) out.push(k);
  const keys = [...new Set([...Object.keys(a.settings), ...Object.keys(b.settings)])].sort();
  return out.concat(keys.filter((k) => a.settings[k] !== b.settings[k]));
}

/** A frame: when it ended (ms from the segment's start) and the time since the one before it. */
export interface Frame { t: number; ms: number }
export interface Plot { duration: number; max: number; lines: Frame[][] }

/** A segment's frames as unbroken lines. A row without frames, or time no row covers, ends a line: nothing is drawn
 *  or joined across it. */
export function plot(s: HistSegment): Plot {
  const lines: Frame[][] = [];
  let open: Frame[] | null = null;
  let end = NaN;
  let max = 0;
  for (const r of s.rows) {
    if (!r.us?.length) { open = null; continue; }
    if (!open || r.from !== end) lines.push((open = []));
    let t = r.from;
    for (const us of r.us) {
      t += us / 1000;
      const ms = us / 1000;
      if (ms > max) max = ms;
      open.push({ t, ms });
    }
    end = r.to;
  }
  return { duration: s.durationMs, max, lines };
}

/** Round steps from 0 to at or over `max`, four or five of them. */
export function ticks(max: number): number[] {
  if (!(max > 0)) return [0, 1];
  const base = 10 ** Math.floor(Math.log10(max / 4));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * base).find((s) => s * 5 >= max)!;
  const out = [0];
  while (out[out.length - 1] < max) out.push(Number((out.length * step).toPrecision(6)));
  return out;
}

/** The lines as an SVG path in a `w` by `h` box, 0 ms at its foot and `top` ms at its head. */
export function path(p: Plot, top: number, w: number, h: number): string {
  const at = (f: Frame) => `${((f.t / p.duration) * w).toFixed(1)} ${(h - (f.ms / top) * h).toFixed(1)}`;
  return p.lines.map((l) => (l.length === 1 ? `M${at(l[0])}h0` : `M${l.map(at).join("L")}`)).join("");
}

/** The frame nearest to `t` (ms), or null in a gap. */
export function frameAt(p: Plot, t: number): Frame | null {
  for (const l of p.lines) {
    const from = l[0].t - l[0].ms;
    const to = l[l.length - 1].t;
    if (t < from || t > to) continue;
    let lo = 0;
    let hi = l.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (l[mid].t < t) lo = mid + 1; else hi = mid;
    }
    return lo > 0 && t - l[lo - 1].t < l[lo].t - t ? l[lo - 1] : l[lo];
  }
  return null;
}

/** The frame `by` frames after (or before) the one at `t`, over the gaps too. */
export function step(p: Plot, t: number | null, by: number): Frame | null {
  const all = p.lines.flat();
  if (!all.length) return null;
  if (t === null) return by > 0 ? all[0] : all[all.length - 1];
  const next = all.findIndex((f) => f.t >= t);
  const i = next < 0 ? all.length - 1 : next;
  return all[Math.max(0, Math.min(all.length - 1, i + by))];
}
