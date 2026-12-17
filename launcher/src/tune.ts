/** Fields used by the progress and result views (src-tauri/src/tune.rs). */
export interface TuneRun {
  step: number;
  fps: number | null;
  world: boolean;
  end: "completed" | "endedEarly" | "stopped" | "worldTimedOut" | "samplingTimedOut";
  close: "notRunning" | "clean" | "failed" | "timedOut";
  secs: number;
}

export interface TuneReport {
  target: number; steps: number; runs: TuneRun[];
  outcome: { kept: number | null; fps: number | null; reached: boolean; restoreFailed: boolean };
  picks: [string, string][];
  stopped: boolean; failed: string | null; restoreProblems: string[]; file: string;
  /** The save preset the runs played on (null for the player's own save). */
  save: string | null;
}

/** Only complete readings get a bar or affect its scale. Closing happens after measurement. */
export function tuneRow(run: TuneRun, target: number) {
  const fps = run.end === "completed" ? run.fps : null;
  const warning = run.close === "timedOut" ? "ui.tune.close_slow" : run.close === "failed" ? "ui.tune.close_error" : null;
  let label: string;
  switch (run.end) {
    case "stopped": label = "ui.tune.run_stopped"; break;
    case "worldTimedOut": label = "ui.tune.run_loading_timeout"; break;
    case "samplingTimedOut": label = "ui.tune.run_measure_timeout"; break;
    case "endedEarly": label = run.world ? "ui.tune.run_ended" : "ui.tune.run_no_world"; break;
    case "completed":
      if (fps === null) label = run.world ? "ui.tune.run_few" : "ui.tune.run_no_world";
      else label = fps >= target ? "ui.tune.run_reached" : "ui.tune.run_fps";
      break;
  }
  return { fps, label, warning };
}

/** The backend lists Stop before a launch failure when both happen. */
export function noPickHeading(r: TuneReport) {
  return r.stopped ? "ui.tune.head_stopped" : r.failed ? "ui.tune.head_failed" : "ui.tune.head_none";
}

/** A below-target step can still be recommended. Only explain a missing pick. */
export function noPickReason(r: TuneReport) {
  if (r.outcome.kept !== null) return null;
  if (r.restoreProblems.length) return "ui.tune.why_restore";
  // Restore reported no problems, but this Tune's journal was still present after cleanup.
  if (r.outcome.restoreFailed) return "ui.tune.why_recovery";
  if (r.stopped) return "ui.tune.why_stopped";
  if (r.failed) return "ui.tune.why_failed";
  const completed = r.runs.filter((run) => run.end === "completed");
  if (!completed.length) return "ui.tune.why_none";
  // why_target is defensive: decide picks the best completed reading even below target.
  return completed.some((run) => run.fps !== null) ? "ui.tune.why_target" : "ui.tune.why_few";
}
