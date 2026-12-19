// The preview a restore or an import shows before anything changes (saves::plan): which slots are added or
// replaced and which stay as they are (nothing is ever taken away), the two profile families, other files and the game's storage. Pure: main.ts draws it.

export interface PlanSlotInfo { slot: string; index: number; autosave: boolean; title: string; percent: number; saved: number }
export interface PlanPart { name: string; action: string; filesBefore: number; filesAfter: number; sizeBefore: number; sizeAfter: number; stays?: number }
export interface PlanSlot { slot: string; action: string; before: PlanSlotInfo | null; after: PlanSlotInfo | null; sizeBefore: number; sizeAfter: number }
export type SaveMode = "full" | "story" | "slot";
export interface SavePlan {
  token: string; mode: SaveMode; origin: string; checked: number; differ: number; extra: number; problems: string[];
  /** It cannot be confirmed complete: applying it takes a second, separate confirmation naming what is wrong. */
  ack: boolean; from: string;
  /** Its list of files cannot be read, or contradicts what it holds (then `problems` starts with the list). */
  listBad: boolean;
  slots: PlanSlot[]; profiles: PlanPart[]; other: PlanPart; storage: PlanPart; choices: PlanSlotInfo[];
  changes: number; backup: boolean; warnings: string[];
  /** Slots and parts there now that the source does not have: they stay as they are (nothing is taken away). */
  stays?: number;
}
/** What the second confirmation names: the list itself when it cannot be trusted, then every path missing or
 *  changed, then every path not on the list. All of them: the window shows each before anything is used. */
export function ackParts(p: SavePlan): { listBad: boolean; differ: string[]; extra: string[] } {
  const off = p.listBad ? 1 : 0;
  return { listBad: p.listBad, differ: p.problems.slice(off, off + p.differ), extra: p.problems.slice(off + p.differ) };
}

/** Where the saves come from: a backup here, a zip or folder, another install, a preset, or an Undo. */
export type PlanKind = "restore" | "import" | "other" | "preset" | "undo";

/** The modes a source offers, the default first. A zip or folder may be someone else's saves: its story only,
 *  unless asked. A backup or another install of one's own: everything in it. A preset and an Undo: as they are. */
export function modesFor(kind: PlanKind): SaveMode[] {
  switch (kind) {
    case "restore":
    case "other":
      return ["full", "story", "slot"];
    case "import":
      return ["story", "full", "slot"];
    default:
      return ["full"];
  }
}

export const changing = (action: string) => action === "add" || action === "replace";

export interface PlanRow { key: string; action: string; slot?: PlanSlot; part?: PlanPart }

/** What the preview lists: every story slot either side has, both profile families always, the other files and
 *  the storage when either side has some. */
export function planRows(p: SavePlan): PlanRow[] {
  const rows: PlanRow[] = p.slots.map((s) => ({ key: s.slot, action: s.action, slot: s }));
  for (const part of p.profiles) rows.push({ key: part.name, action: part.action, part });
  for (const part of [p.other, p.storage]) if (part.action !== "none") rows.push({ key: part.name, action: part.action, part });
  return rows;
}

/** Whether the confirm button applies anything. */
export const canApply = (p: SavePlan | null) => !!p && p.changes > 0;
