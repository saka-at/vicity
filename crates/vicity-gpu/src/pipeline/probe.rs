//! One pipeline of the lists of earlier runs (`super::created`) made alone, outside the game, for the
//! `psorepro` tool (feature `probe`). The pipeline is made as the game makes it: the same translation
//! of each stage (`super::translate`), the same root signature and graphics state
//! (`HostPipeline::new`). Only the rules that leave pipelines out (`make::left_out`, the quarantine)
//! are not asked, so the pipelines the game leaves out on AMD cards can be made here, where a fault of
//! the driver's compiler or of the card ends this process alone.
//!
//! A stage's translated DXIL can be replaced by a container of the caller's (a form under test); its
//! bindings stay the translation's, so the container must keep them.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use super::host::{GraphicsState, HostPipeline};
use super::Shader;

/// A pipeline of the lists, found by its key.
pub struct Listed {
    shaders: Vec<Arc<Shader>>,
    graphics: Option<Box<GraphicsState>>,
}

impl Listed {
    /// Its shaders, as the game's lines name them (`mesh 06a8af4c912176a2`).
    pub fn shaders(&self) -> Vec<String> {
        self.shaders.iter().map(|s| format!("{} {}", s.stage, s.hash)).collect()
    }

    /// Its graphics state as text (part of its key, `GraphicsState::describe`).
    pub fn state(&self) -> String {
        self.graphics.as_ref().map(|g| g.describe()).unwrap_or_default()
    }
}

/// The lists' pipelines that have a shader of hash `hash` (16 hex digits), each as its key and its
/// shaders. The lists are read from the folder given to `super::use_pipeline_cache`.
pub fn keys_with(hash: &str) -> Vec<(String, Vec<String>)> {
    super::created::list()
        .iter()
        .filter(|l| l.shaders.iter().any(|(_, h)| h.eq_ignore_ascii_case(hash)))
        .map(|l| (l.key(), l.shaders.iter().map(|(stage, h)| format!("{stage} {h}")).collect()))
        .collect()
}

/// The lists' pipeline whose key is `key` (`make::key_of`, 32 hex digits).
pub fn find(key: &str) -> Result<Listed, String> {
    let list = super::created::list();
    if list.is_empty() {
        return Err("no list of earlier runs' pipelines (created-pipelines.bin) in the folder".into());
    }
    let listed = list.iter().find(|l| l.key().eq_ignore_ascii_case(key)).ok_or_else(|| format!("no listed pipeline has the key {key}"))?;
    let bytes = super::created::container_bytes();
    let mut stored = super::created::ListedShaders::new(&bytes);
    let shaders = listed
        .shaders
        .iter()
        .map(|(stage, hash)| stored.resolve(stage, hash))
        .collect::<Option<Vec<_>>>()
        .ok_or("a shader of the pipeline is not in created-shaders.bin")?;
    Ok(Listed { shaders, graphics: listed.graphics() })
}

/// What [`make`] did.
pub enum Outcome {
    /// The host pipeline was made.
    Made,
    /// It was not: the reason is in the log (a refusal with its result, or the compiler guard's fault).
    NotMade,
}

/// Translates each stage of `p` (with `quad`, the pixel stage as its quad mask variant) and writes each
/// stage's DXIL into `save` if given (`<hash>.<stage>[.quad].dxil`).
pub fn translate_stages(p: &Listed, quad: bool, save: Option<&Path>) -> Result<(), String> {
    for s in &p.shaders {
        // The pixel stage of the quad mask variant runs its program's variant (`HostPipeline::build`).
        let variant = quad && s.stage == "pixel";
        let translated = if variant { s.quad_translated() } else { s.translated() };
        let t = translated.ok_or_else(|| format!("{} {} does not translate", s.stage, s.hash))?;
        tracing::info!(stage = s.stage, hash = %s.hash, variant, bytes = t.host.dxil.len(), "probe: translated");
        if let Some(dir) = save {
            let name = format!("{}.{}{}.dxil", s.hash, s.stage, if variant { ".quad" } else { "" });
            std::fs::write(dir.join(name), &t.host.dxil).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// [`translate_stages`], then puts the containers of `replaced` (by shader hash) in place of their stages'
/// translations, and makes the host pipeline.
pub fn make(p: &Listed, quad: bool, replaced: &[(String, Vec<u8>)], save: Option<&Path>) -> Result<Outcome, String> {
    translate_stages(p, quad, save)?;
    let mut shaders = Vec::with_capacity(p.shaders.len());
    for s in &p.shaders {
        let variant = quad && s.stage == "pixel";
        let Some((_, dxil)) = replaced.iter().find(|(h, _)| h.eq_ignore_ascii_case(&s.hash)) else {
            shaders.push(s.clone());
            continue;
        };
        // The same translation again, its DXIL the caller's: a shader of its own, so the shared one keeps
        // the translator's.
        let mut t = super::translate(&s.container, variant)?;
        t.host.dxil = dxil.clone();
        let cell = OnceLock::new();
        let _ = cell.set(Some(t));
        let (translated, quad_cell) = if variant { (OnceLock::new(), cell) } else { (cell, OnceLock::new()) };
        tracing::info!(stage = s.stage, hash = %s.hash, bytes = dxil.len(), "probe: the stage's DXIL replaced");
        shaders.push(Arc::new(Shader {
            stage: s.stage,
            hash: s.hash.clone(),
            container: s.container.clone(),
            translated,
            quad: quad_cell,
        }));
    }
    let began = std::time::Instant::now();
    tracing::info!(shaders = ?shaders, quad, "probe: making the host pipeline");
    let made = HostPipeline::new(&shaders, p.graphics.as_deref(), quad);
    tracing::info!(made = made.is_some(), ms = began.elapsed().as_millis() as u64, "probe: host pipeline");
    Ok(if made.is_some() { Outcome::Made } else { Outcome::NotMade })
}
