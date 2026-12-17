//! What the translation cache key ([`crate::shader_cache`]'s `build`) takes for `shader_cache.rs` itself and for
//! the switches a translation reads, so that the rename to ViCity leaves the key as it was and a player's cache (ten
//! minutes and more to make again) stays good through it.
//!
//! - `shader_cache.rs`: its text as of 73b4b90, the last version before the rename (`key-sources/shader_cache.rs.txt`,
//!   bytes as they are), while the file is, byte for byte, the version checked here ([`OURS`], FNV-1a 64 of its
//!   text): the rename, stage-specific selection and best-effort publication keep the original encoding.
//!   The full key is still identical, and non-mesh stages use the existing key with mesh switches absent.
//!   See `shader_cache::stage_keys` for compatibility tests. Any other change
//!   to the file keys by its own text again, and `the_entry_matches_its_file` fails to say this can go.
//! - The switches' names (`vicity_shader::SWITCHES`): as they were before the rename, `JAXE_<NAME>` for
//!   `VICITY_<NAME>` (their values are read under the new names).
//!
//! The shader crate's own sources are taken with their old names by `vicity_shader`'s `key_sources`.

/// FNV-1a 64 of `shader_cache.rs` as checked.
const OURS: u64 = 0xe944_3e66_fb9a_6a53;
/// `shader_cache.rs` before the rename.
const BEFORE: &str = include_str!("../key-sources/shader_cache.rs.txt");
/// FNV-1a 64 of [`BEFORE`] (checked by the tests).
#[cfg_attr(not(test), allow(dead_code))]
const BEFORE_FNV: u64 = 0xc67b_eb03_56dd_13df;

/// The text the key takes for `shader_cache.rs`, whose text is `text`.
pub(crate) fn own_text(text: &'static str) -> &'static str {
    if fnv(text) == OURS { BEFORE } else { text }
}

/// The name the key takes for the switch `name`: its name before the rename.
pub(crate) fn switch_name(name: &str) -> std::borrow::Cow<'_, str> {
    match name.strip_prefix(vicity_core::switches::PREFIX) {
        Some(rest) => format!("{}{rest}", vicity_core::switches::OLD_PREFIX).into(),
        None => name.into(),
    }
}

/// FNV-1a, 64 bits.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file is the version checked, and the kept text is whole (a damaged copy would change the key).
    #[test]
    fn the_entry_matches_its_file() {
        assert_eq!(
            fnv(include_str!("shader_cache.rs")),
            OURS,
            "shader_cache.rs changed since it was checked: drop this entry (see the module's notes)"
        );
        assert_eq!(own_text(include_str!("shader_cache.rs")), BEFORE);
        assert_eq!(fnv(BEFORE), BEFORE_FNV);
        assert!(!BEFORE.contains('\r'), "line ends changed");
        assert_eq!(own_text("fn x() {}"), "fn x() {}");
    }

    #[test]
    fn switches_by_their_old_names() {
        assert_eq!(switch_name("VICITY_SHADER_OPT"), "JAXE_SHADER_OPT");
        assert_eq!(switch_name("OTHER"), "OTHER");
        for name in vicity_shader::SWITCHES {
            assert!(switch_name(name).starts_with("JAXE_"), "{name}");
        }
    }
}
