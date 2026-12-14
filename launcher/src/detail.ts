/** The boot payload uses the same keys as the launcher INI, including the D_ prefix. */
export type Presets = Record<string, Record<string, string>>;

const clean = (s?: string) => s?.replace(/^★\s*/, "").trim() ?? "";

/** DetailPreset supersedes the profile. A manual setting supersedes both. */
export function detailState(values: Record<string, string>, profile: string, presets: Presets) {
  const name = clean(values.DetailPreset).toLowerCase();
  const explicit = Object.keys(presets).find((key) => key.toLowerCase() === name);
  const base = profile === "Ultra" ? "Ultra" : profile === "Low end" ? "Low" : "High"; // i18n-ignore: INI values
  const tier = explicit ?? base;
  const manual = (key: string) => {
    const value = clean(values[key]);
    return value && value.toLowerCase() !== "profile" ? value : "";
  };
  const effective = (key: string) => manual(key) || presets[tier]?.[key];
  const overrides = Object.keys(presets.Ultra).filter(manual);
  const patch: Record<string, string> = {};
  if (values.Profile !== "Ultra") patch.Profile = "Ultra";
  if (values.DetailPreset !== "Ultra") patch.DetailPreset = "Ultra";
  for (const key of overrides) patch[key] = "Profile";
  return { base, tier, effective, overrides, patch, different: !!explicit && tier !== base };
}
