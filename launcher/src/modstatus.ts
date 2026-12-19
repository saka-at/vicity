// Discover's per-card status, each from its own source and never one standing in for another (see discover.rs):
// the bundled reference, the release seen upstream (PortWatch when asked, else the one noted in compat.json with
// its date), the copy in the install, and whether anyone tested it with this ViCity. A tag, a file or a checksum
// says nothing about compatibility. Pure: main.ts draws it.

export interface Releases { answered: boolean; checked: number; versions: Record<string, string> }
/** A card's copy in the install. `error` (left out when none): `folder` exists but could not be read before the file
 *  was found, so which copy the loader takes is unknown; `found` is false then, yet it is never "not found". */
export interface Installed { found: boolean; folder: string; enabled: boolean; version: string; error?: string }
/** A test with ViCity. It names everything a result depends on: the mod's version, the ViCity build, the game build,
 *  the loader and its revision, and the platform. A record that leaves any of them out matches nothing. */
export interface TestRecord { id: string; version: string; vicity: string; game: string; loader: string; loaderRev: string; platform: string; result: "works" | "fails"; date: string }
/** What the page runs with. A field it cannot know is "" and then no record matches. The page knows no game build
 *  or loader revision today, so no record can match yet; compat.json ships none. */
export interface TestEnv { vicity: string; game: string; loaderRev: string; platform: string }
export interface QueueItem { id: string; name: string; repo: string; version: string; loader: string; policy: string; checks: string[] }
export interface Compat { noted: string; upstream: Record<string, string>; tested: TestRecord[]; queue: QueueItem[] }

export type Upstream = { version: string; source: "portwatch"; checked: number } | { version: string; source: "noted"; noted: string } | null;

/** The release seen upstream: PortWatch's when it answered for this card, else the one noted by hand, else none. */
export function upstreamOf(id: string, releases: Releases | null, compat: Compat): Upstream {
  const live = releases?.answered ? releases.versions[id] : undefined;
  if (live) return { version: live, source: "portwatch", checked: releases!.checked };
  const noted = compat.upstream[id];
  return noted ? { version: noted, source: "noted", noted: compat.noted } : null;
}

/** "v1.2.0", "1.2" and "1.2.0.0" are the same version (a tag and a version resource write them differently). */
export function sameVersion(a: string, b: string): boolean {
  const norm = (v: string) => v.trim().toLowerCase().replace(/^v/, "").replace(/(\.0)+$/, "");
  return !!a.trim() && !!b.trim() && norm(a) === norm(b);
}

/** What the install's copy is, next to the release seen upstream. */
export type InstallState = "unread" | "unreadable" | "missing" | "unknown" | "known" | "matches" | "differs";
export function installState(inst: Installed | undefined, upstream: Upstream): InstallState {
  if (!inst) return "unread";
  if (inst.error) return "unreadable";
  if (!inst.found) return "missing";
  if (!inst.version) return "unknown";
  if (!upstream) return "known";
  return sameVersion(inst.version, upstream.version) ? "matches" : "differs";
}

/** The mod version a test record must name: the installed copy's when there is one (an installed copy of unknown
 *  version is never tested, whatever upstream says), upstream's release when the install surely has none (what
 *  installing it gives), and none while the install is not read, or a folder of it could not be: nothing is known
 *  then. */
export function testVersion(inst: Installed | undefined, upstream: Upstream): string {
  if (!inst || inst.error) return "";
  if (inst.found) return inst.version;
  return upstream?.version ?? "";
}

/** The locale key of the Installed fact (`ui.discover.cannot_read` takes the folder and the error). */
export function installKey(state: InstallState, readFailed: boolean): string {
  switch (state) {
    case "unread": return readFailed ? "ui.discover.read_failed" : "ui.discover.reading";
    case "unreadable": return "ui.discover.cannot_read";
    case "missing": return "ui.discover.not_found";
    case "unknown": return "ui.discover.version_unknown";
    case "matches": return "ui.discover.inst_matches";
    case "differs": return "ui.discover.inst_differs";
    default: return "ui.discover.inst_known";
  }
}

/** The locale key of the Tested fact: while the install is not read, or a folder of it could not be, the same as the
 *  Installed fact (no record is attributed then); else the record's result, or not tested. */
export function testKey(state: InstallState, readFailed: boolean, rec: TestRecord | null): string {
  if (state === "unread" || state === "unreadable") return installKey(state, readFailed);
  if (!rec) return "ui.discover.not_tested";
  return rec.result === "works" ? "ui.discover.tested_works" : "ui.discover.tested_fails";
}

/** The test record for exactly this mod version, ViCity build, game build, loader, loader revision and platform;
 *  none means not tested. A record or a page that leaves any of them empty matches nothing. */
export function testedWith(id: string, modVersion: string, env: TestEnv, loader: string, records: TestRecord[]): TestRecord | null {
  const same = (a: unknown, b: string) => typeof a === "string" && !!a.trim() && !!b.trim() && a === b;
  if (!modVersion || !loader) return null;
  return records.find((r) => r.id === id && sameVersion(r.version, modVersion) && same(r.vicity, env.vicity) && same(r.game, env.game)
    && same(r.loader, loader) && same(r.loaderRev, env.loaderRev) && same(r.platform, env.platform)) ?? null;
}

/** The last refresh: never asked, no answer, an answer naming only some cards, or all of them. */
export type RefreshState = "none" | "offline" | "partial" | "full";
export function refreshState(r: Releases | null, cards: number): RefreshState {
  if (!r) return "none";
  if (!r.answered) return "offline";
  return Object.keys(r.versions).length < cards ? "partial" : "full";
}

/** The install's mods as Discover last read them. Every change to the mods, a new visit of the tab and Check releases
 *  call `invalidate`, so a read from before a change is never shown after it. Each read belongs to the generation it
 *  started in: a read that ends after a newer `invalidate` (an older, slower scan) is dropped, and a newer read
 *  decides. A failed read leaves `data` empty with `failed` set, which the page shows as unknown, never "Not found". */
export class Inventory {
  /** null: not read since the last change (the page says it is looking). */
  data: Record<string, Installed> | null = null;
  failed = false;
  private gen = 0;
  /** The generation whose read is running, or -1. */
  private busy = -1;

  invalidate(): void {
    this.gen++;
    this.data = null;
    this.failed = false;
  }

  /** No read of the current generation yet and none running. */
  needsRead(): boolean {
    return this.data === null && this.busy !== this.gen;
  }

  /** Reads with `read` unless a read of this generation already runs; whether this read's result was kept. */
  async read(read: () => Promise<Record<string, Installed>>): Promise<boolean> {
    if (this.busy === this.gen) return false;
    const mine = this.gen;
    this.busy = mine;
    let got: Record<string, Installed> | null = null;
    try { got = await read(); } catch { got = null; }
    if (this.busy === mine) this.busy = -1;
    if (mine !== this.gen) return false;
    this.data = got ?? {};
    this.failed = got === null;
    return true;
  }
}
