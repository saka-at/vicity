// Discover's per-card status, each from its own source and never one standing in for another (see discover.rs):
// the bundled reference, the release seen upstream (PortWatch when asked, else the one noted in compat.json with
// its date), the copy in the install, and whether anyone tested it with this ViCity. A tag, a file or a checksum
// says nothing about compatibility. Pure: main.ts draws it.

export interface Releases { answered: boolean; checked: number; versions: Record<string, string> }
export interface Installed { found: boolean; folder: string; enabled: boolean; version: string }
export interface TestRecord { id: string; version: string; vicity: string; loader: string; result: "works" | "fails"; date: string }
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
export type InstallState = "unread" | "missing" | "unknown" | "known" | "matches" | "differs";
export function installState(inst: Installed | undefined, upstream: Upstream): InstallState {
  if (!inst) return "unread";
  if (!inst.found) return "missing";
  if (!inst.version) return "unknown";
  if (!upstream) return "known";
  return sameVersion(inst.version, upstream.version) ? "matches" : "differs";
}

/** The mod version a test record must name: the installed copy's when there is one (an installed copy of unknown
 *  version is never tested, whatever upstream says), upstream's release when the install surely has none (what
 *  installing it gives), and none while the install is not read (or could not be): nothing is known then. */
export function testVersion(inst: Installed | undefined, upstream: Upstream): string {
  if (!inst) return "";
  if (inst.found) return inst.version;
  return upstream?.version ?? "";
}

/** The test record for exactly this mod version, ViCity build and loader; none means not tested. */
export function testedWith(id: string, modVersion: string, vicity: string, loader: string, records: TestRecord[]): TestRecord | null {
  if (!modVersion || !vicity) return null;
  return records.find((r) => r.id === id && sameVersion(r.version, modVersion) && r.vicity === vicity && r.loader === loader) ?? null;
}

/** The last refresh: never asked, no answer, an answer naming only some cards, or all of them. */
export type RefreshState = "none" | "offline" | "partial" | "full";
export function refreshState(r: Releases | null, cards: number): RefreshState {
  if (!r) return "none";
  if (!r.answered) return "offline";
  return Object.keys(r.versions).length < cards ? "partial" : "full";
}
