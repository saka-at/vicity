//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`vicity-engine run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target. The launch may name a lower
//! one, as a share of the budget (`VICITY_VRAM_TARGET_PCT`; the launchers
//! give 88 on cards under 12 GB).
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`vicity-engine run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
    /// The share of the budget the launch names as the most the target is
    /// ([`target_pct`]); `None`: none. Carried here, not read by
    /// [`Figures::target`], so that what goes by it reads no variable.
    pub(crate) target_pct: Option<u64>,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`]; at most [`Figures::target_pct`] of
    /// the budget where the launch names one.
    pub(crate) fn target(&self) -> u64 {
        target_by(self.budget, self.target_pct)
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// [`Figures::target`] of `budget`, at most `pct` of it.
fn target_by(budget: u64, pct: Option<u64>) -> u64 {
    let target = budget.saturating_sub((budget / 16).max(MARGIN_LEAST));
    // `VICITY_VRAM_TARGET_PCT=<50..95>`: a lower target, as a share of the budget. The launchers give 88 on cards
    // under 12 GB (upstream Jaxe v2026.12.15.3, 78f5631, from victory-bogdy V1.8: on 8 GB cards 94% ran close enough
    // to the edge to hang the device and drop textures in bulk).
    match pct {
        Some(pct) => target.min(budget / 100 * pct),
        None => target,
    }
}

/// `VICITY_VRAM_TARGET_PCT` (50 to 95), read once: [`Figures::target`] at
/// most that share of the budget ([`Figures::target_pct`], set by [`look`]).
fn target_pct() -> Option<u64> {
    static PCT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PCT.get_or_init(|| {
        let pct = pct_of(&std::env::var("VICITY_VRAM_TARGET_PCT").ok()?)?;
        tracing::info!(pct, "card memory: target {pct}% of the budget at most (VICITY_VRAM_TARGET_PCT)");
        Some(pct)
    })
}

/// The share `VICITY_VRAM_TARGET_PCT` names: a whole number, held to 50 to
/// 95; `None` for anything else.
fn pct_of(value: &str) -> Option<u64> {
    Some(value.trim().parse::<u64>().ok()?.clamp(50, 95))
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 512 << 20;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0 });
/// The card's room under the target at the last look, with the count of
/// looks it is from, in one word ([`room`]): the count in the high 32 bits,
/// the room in the low 32 in [`ROOM_UNIT`]s, [`NO_FIGURES`] where the system
/// reports none. One word, so a reader never pairs one look's count with
/// another look's room: two words, however ordered, let a reader take the
/// count of one look and the room of the next. Before a look: count 0, no
/// figures.
static ROOM_LOOK: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
/// The room's unit in [`ROOM_LOOK`]: the pager's own (it counts its use in
/// 64 KiB). A room is rounded down to it, never up past what the look gave.
const ROOM_UNIT: u64 = 64 << 10;
const NO_FIGURES: u32 = u32::MAX;

/// A look that gave `room` (`None`: no figures), published in `word` in one
/// store with the next count of looks (wrapping at 32 bits; a count is only
/// compared with another for change).
fn publish_room(word: &AtomicU64, room: Option<u64>) {
    let units = room.map_or(NO_FIGURES, |r| (r / ROOM_UNIT).min(u64::from(NO_FIGURES - 1)) as u32);
    let _ = word.fetch_update(std::sync::atomic::Ordering::Release, Relaxed, |w| {
        Some(((w >> 32).wrapping_add(1) & 0xFFFF_FFFF) << 32 | u64::from(units))
    });
}

/// The count of looks and the room (`None`: no figures) in `word`, both of
/// one look ([`publish_room`]).
fn read_room(word: &AtomicU64) -> (u64, Option<u64>) {
    let w = word.load(std::sync::atomic::Ordering::Acquire);
    let units = w as u32;
    (w >> 32, (units != NO_FIGURES).then(|| u64::from(units) * ROOM_UNIT))
}

/// The card's room under the target as of the last look ([`ROOM_LOOK`]),
/// `None` where the system reports no figures, with the count of looks it
/// is from: without a look, for a caller under a lock of the title's, which
/// a look (this module's lock, the system's figures, the heaps' count)
/// must not be taken under (`crate::pager`'s loan). The room is the card's
/// free memory under the target past everything on it now, whoever's.
pub(crate) fn room() -> (u64, Option<u64>) {
    read_room(&ROOM_LOOK)
}

/// A look at the card that gave `room` (`None`: no figures), for tests.
#[cfg(test)]
pub(crate) fn set_room(room: Option<u64>) {
    publish_room(&ROOM_LOOK, room);
}

/// The last look at the card as `crate::spareheap` goes by it ([`stamp`]),
/// set with spares on: when it asked the system (`crate::host::now_ms`,
/// taken before asking, so never later than the figures), the room under
/// the target it gave (`None`: no figures), and, taken before asking too,
/// `crate::spareheap::card_heaps` and the streamed textures' heaps' bytes,
/// so that what grows after is counted as grown since the look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) asked_ms: u64,
    pub(crate) room: Option<u64>,
    pub(crate) heaps: u64,
    pub(crate) textures: u64,
}

/// [`Stamp`] in atomics, under a count that is odd while it is written
/// (0: never): a reader takes the fields only where the count was even and
/// the same before and after, so never fields of two looks. Written under
/// [`LOOK`]'s lock, so by one look at a time.
struct Stamps {
    seq: AtomicU64,
    fields: [AtomicU64; 4],
}

static STAMP: Stamps = Stamps { seq: AtomicU64::new(0), fields: [const { AtomicU64::new(0) }; 4] };

/// [`Stamp::room`] where there are no figures.
const NO_ROOM: u64 = u64::MAX;

fn write_stamp(stamps: &Stamps, s: Stamp) {
    let seq = stamps.seq.load(Relaxed);
    stamps.seq.store(seq.wrapping_add(1) | 1, Relaxed);
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    for (field, value) in stamps.fields.iter().zip([s.asked_ms, s.room.unwrap_or(NO_ROOM), s.heaps, s.textures]) {
        field.store(value, Relaxed);
    }
    stamps.seq.store((seq | 1).wrapping_add(1), std::sync::atomic::Ordering::Release);
}

fn read_stamp(stamps: &Stamps) -> Option<Stamp> {
    for _ in 0..4 {
        let seq = stamps.seq.load(std::sync::atomic::Ordering::Acquire);
        if seq == 0 {
            return None;
        }
        if seq & 1 == 1 {
            std::hint::spin_loop();
            continue;
        }
        let [asked_ms, room, heaps, textures] = std::array::from_fn(|i| stamps.fields[i].load(Relaxed));
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        if stamps.seq.load(Relaxed) == seq {
            return Some(Stamp { asked_ms, room: (room != NO_ROOM).then_some(room), heaps, textures });
        }
    }
    None
}

/// The last look at the card with spares on ([`Stamp`]), read with no
/// lock; `None` before one, or where it is being written at every try.
pub(crate) fn stamp() -> Option<Stamp> {
    read_stamp(&STAMP)
}


/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> (Option<Figures>, u64) {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    // With spares on (`crate::spareheap`): the time and what had grown, taken before the system is asked.
    let before = crate::spareheap::on().then(|| {
        (crate::host::now_ms(), crate::spareheap::card_heaps(), crate::texheap::bytes().map_or(0, |[heaps, _]| heaps))
    });
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, ..]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
        target_pct: target_pct(),
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    let room = l.figures.map(|f| f.target().saturating_sub(f.used));
    publish_room(&ROOM_LOOK, room);
    if let Some((asked_ms, heaps, textures)) = before {
        write_stamp(&STAMP, Stamp { asked_ms, room, heaps, textures });
    }
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`vicity_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/vicity` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        vicity_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under nine tenths of the budget (four fifths under [`SMALL_BUDGET`]).
/// Copies are made as the world loads, before its textures and targets are
/// on the card: the rest is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
/// For [`RESET_GRACE`] after a frame reset that changed the upscaler or its
/// render scale ([`frame_reset`]) it may also by the use at the reset
/// ([`place`]).
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    place(f, after_reset(), &PLACED_SINCE, &PLACED_SINCE_RESET, bytes)
}

/// [`may_place`]'s rule by the look's figures `f`, the use at the frame
/// reset whose grace it is in (`at_reset`; `None`: none), and the bytes
/// allowed since the look (`since_look`) and since that reset
/// (`since_reset`).
fn place(f: Figures, at_reset: Option<u64>, since_look: &AtomicU64, since_reset: &AtomicU64, bytes: u64) -> bool {
    // For [`RESET_GRACE`] after a frame reset that changed the upscaler or its render scale (an F10 change in the
    // world) the use is the lower of the use and the use at the reset: the title makes its render-size set again while
    // the old one is still released, so the use is past the budget for seconds and every copy went to PC memory for
    // the rest of the run (upstream measured 31-33 fps before such a change, 19 after). The line is the target, but
    // under [`SMALL_BUDGET`] it stays [`place_limit`]'s ([`grace_limit`]). Ported from upstream Jaxe v2026.12.15.3
    // (78f5631; there from larp 1.3.2-rc.4); `VICITY_PLACE_AT_RESET=0` turns it off.
    let Some(at_reset) = at_reset else { return reserve_placement(since_look, f.used, place_limit(f), bytes) };
    if place_in_grace(since_reset, f, at_reset, bytes) {
        since_look.fetch_add(bytes, Relaxed);
        return true;
    }
    // Else the rule out of the grace, so that the grace is never the stricter: what was placed since the reset is
    // counted there for the whole grace and in the use too once the copies are made, so with the use fallen under the
    // use at the reset those copies count twice. Either count takes what either rule allowed.
    // Here and above, each count is taken in one step ([`reserve_placement`]) and the other one added after it: a copy
    // placed on another thread in between is tested against that count without this copy, so a line can be passed by
    // at most one copy in flight per placing thread. Known and not locked (re-review of 60792c5).
    if reserve_placement(since_look, f.used, place_limit(f), bytes) {
        since_reset.fetch_add(bytes, Relaxed);
        return true;
    }
    false
}

fn place_limit(f: Figures) -> u64 {
    let tenths = if f.budget < SMALL_BUDGET { 8 } else { 9 };
    f.target().min(f.budget / 10 * tenths)
}

/// How long after a frame reset that changed the upscaler or its render
/// scale copies may be placed by the use at it ([`frame_reset`],
/// [`may_place`]).
const RESET_GRACE: Duration = Duration::from_secs(20);
/// The time of the last frame reset that began a grace, and the use then.
static GRACE: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
/// The bytes [`may_place`] allowed since that reset.
static PLACED_SINCE_RESET: AtomicU64 = AtomicU64::new(0);

/// The title's frame reset (`crate::dlss::resetting`); `changed`: it takes
/// another upscaler or render scale than the reset or question before it
/// took (`crate::dlss` `changes_taken`), so the render-size set it makes is
/// made for another one while the old is still being released. Where
/// [`grace_at`] says so, copies of title memory may be placed by the use at
/// it for [`RESET_GRACE`] ([`may_place`]). `VICITY_PLACE_AT_RESET=0` turns
/// it off.
pub(crate) fn frame_reset(changed: bool) {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var("VICITY_PLACE_AT_RESET").is_ok_and(|v| v.trim() == "0"));
    let world = crate::capture::first_world_frame().is_some();
    if !grace_at(changed, world, *OFF) {
        if changed && !world {
            tracing::debug!("card memory: a frame reset changed the upscaler or its render scale before the world: no grace");
        }
        return;
    }
    let Some(f) = figures() else { return };
    PLACED_SINCE_RESET.store(0, Relaxed);
    *GRACE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Instant::now(), f.used));
    tracing::info!(
        "card memory: a frame reset changed the upscaler or its render scale at a use of {} MB of a target of {} MB: for \
         {} s copies of title memory may be placed on the card by the use then, up to {} MB",
        f.used >> 20,
        f.target() >> 20,
        RESET_GRACE.as_secs(),
        grace_limit(f) >> 20
    );
}

/// Whether a frame reset begins a grace: only one that `changed` the
/// upscaler or its render scale, in the `world` (from its first frame,
/// `crate::capture::first_world_frame`), and not with the switch `off`.
/// Not the reset after a load (`apps/vicity` `hooks.rs` `after_load_reset`,
/// 12 GB cards and up by the launchers): it toggles taa and keeps the
/// upscaler and render scale, and it comes while the world still streams
/// in, whose growth the use at the reset would hide past the budget. Not the
/// run's first take (nothing was taken before it), nor a change in the menus
/// before the world, which a load may follow within the grace. Known and
/// rare (re-review of 60792c5): the first world frame is not forgotten, so a
/// change of the upscaler in a pause or the main menu after it, then a save
/// loaded within [`RESET_GRACE`], still has a grace over the load; it takes
/// the player's own change.
fn grace_at(changed: bool, world: bool, off: bool) -> bool {
    changed && world && !off
}

/// The use at the last frame reset, while within [`RESET_GRACE`] of it.
fn after_reset() -> Option<u64> {
    let g = GRACE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    g.and_then(|(at, used)| (at.elapsed() < RESET_GRACE).then_some(used))
}

/// The line copies are placed up to in a frame reset's grace: the target.
/// Under [`SMALL_BUDGET`] [`place_limit`]'s, four fifths of the budget, as
/// out of it: upstream raises the line to the target on every card, but
/// there placing past four fifths stalls the card for seconds. What the
/// grace gives those cards is the use at the reset.
fn grace_limit(f: Figures) -> u64 {
    if f.budget < SMALL_BUDGET { place_limit(f) } else { f.target() }
}

/// Takes `bytes` for a copy in a frame reset's grace (`placed`: what was
/// taken since the reset), by the lower of the use and `at_reset`, the use
/// at the reset, under [`grace_limit`].
fn place_in_grace(placed: &AtomicU64, f: Figures, at_reset: u64, bytes: u64) -> bool {
    reserve_placement(placed, f.used.min(at_reset), grace_limit(f), bytes)
}

/// Under this budget (8 GB cards) placing past four fifths stalls the card
/// for seconds. Over it, four fifths left a 16 GB card with desktop apps
/// open (11.6 GB budget) pushing live copies into PC memory while driving.
const SMALL_BUDGET: u64 = 9 << 30;

/// Takes `bytes` of the room under `limit` past `used` and what `placed`
/// holds, in one step: two threads that test and add apart can both take the
/// last of it.
fn reserve_placement(placed: &AtomicU64, used: u64, limit: u64, bytes: u64) -> bool {
    placed
        .fetch_update(Relaxed, Relaxed, |current| {
            let next = current.checked_add(bytes)?;
            (next <= limit.checked_sub(used)?).then_some(next)
        })
        .is_ok()
}

#[cfg(test)]
mod placement_budget_tests {
    use super::*;

    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        let placed = AtomicU64::new(0);
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        reserve_placement(&placed, 16, 24, 8)
                    })
                })
                .collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert_eq!(placed.load(Relaxed), 8);
        assert!(!reserve_placement(&placed, 25, 24, 0));
        assert!(!reserve_placement(&placed, 0, u64::MAX, u64::MAX));
    }
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `VICITY_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("VICITY_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// Whether the small host copies are packed into heaps they share
/// (`crate::copyheaps`): on an AMD card whose budget is under
/// [`SHARE_UNDER`] ([`packs_on`]), where a committed buffer of 64 KiB takes
/// 256 KiB. Packing saves memory and nothing else, so other cards make each
/// copy committed. `VICITY_PACK_COPIES=1` or `0` says it for the run, whatever
/// the card. Ported from a fork of this layer (GPL-3.0-or-later).
pub(crate) fn pack_copies() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("VICITY_PACK_COPIES").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_CARD.get() {
        Some(&pack) => pack,
        None => figures().is_some_and(|f| {
            *BY_CARD.get_or_init(|| packs_on(crate::host::host().is_some_and(|h| h.is_amd()), f.budget))
        }),
    })
}

/// [`pack_copies`]' rule by the card: an AMD card's, with a budget under
/// [`SHARE_UNDER`].
fn packs_on(amd: bool, budget: u64) -> bool {
    amd && budget < SHARE_UNDER
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.) Up to 16 GB cards: on an RX 9070 XT sharing held 650 MB less on the card and
/// 760 MB less in RAM at the same frame rate (37.6 -> 38.4 fps, no fault).
const SHARE_UNDER: u64 = 17 << 30;

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = match (crate::texheap::blocks(), crate::texheap::layout()) {
        (Some([blocks, pooled, all]), Some((block, pools))) => format!(
            "; the streamed textures' heaps: {blocks} of up to {} MB in {pools} pools ({} MB), {} MB in heaps of one \
             texture",
            mb(block),
            mb(pooled),
            mb(all.saturating_sub(pooled))
        ),
        _ => String::new(),
    };
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn copies_are_packed_only_on_an_amd_card_under_the_share_line() {
        let gb = |n: u64| n << 30;
        assert!(packs_on(true, gb(6) + (512 << 20)));
        assert!(packs_on(true, SHARE_UNDER - 1));
        assert!(!packs_on(true, SHARE_UNDER));
        assert!(!packs_on(false, gb(6)));
    }

    #[test]
    fn small_cards_place_to_80_percent_large_to_90() {
        const GIB: u64 = 1 << 30;
        let f8 = Figures { budget: 7 * GIB, system: 7 * GIB, used: 0, target_pct: None };
        assert_eq!(f8.reserve(), (7 * GIB) / 16);
        assert_eq!(place_limit(f8), (7 * GIB) / 10 * 8);

        let f16 = Figures { budget: 15 * GIB, system: 15 * GIB, used: 0, target_pct: None };
        assert_eq!(f16.reserve(), RESERVE_MOST);
        assert_eq!(place_limit(f16), (15 * GIB) / 10 * 9);
        // 16 GB card with ~4 GB taken by desktop apps.
        let busy16 = Figures { budget: 11_600 << 20, system: 15 * GIB, used: 0, target_pct: None };
        assert_eq!(place_limit(busy16), (11_600u64 << 20) / 10 * 9);
        const _: () = {
            assert!(16 * GIB < SHARE_UNDER);
            assert!(17 * GIB >= SHARE_UNDER);
        };
    }

    #[test]
    fn a_target_share_lowers_the_target_and_never_raises_it() {
        const GIB: u64 = 1 << 30;
        // Without one: the budget less a sixteenth, at least 256 MB.
        assert_eq!(target_by(7 * GIB, None), 7 * GIB - 7 * GIB / 16);
        assert_eq!(target_by(2 * GIB, None), 2 * GIB - MARGIN_LEAST);
        // 88 (the launchers' on cards under 12 GB): 88% of an 8 GB card's budget, under its 93.75%.
        assert_eq!(target_by(7 * GIB, Some(88)), 7 * GIB / 100 * 88);
        // 95, past the sixteenth's margin: the margin holds.
        assert_eq!(target_by(15 * GIB, Some(95)), 15 * GIB - 15 * GIB / 16);
        assert_eq!(target_by(0, Some(88)), 0);
        // The variable: a whole number, held to 50..95.
        assert_eq!(pct_of("88"), Some(88));
        assert_eq!(pct_of(" 90 "), Some(90));
        assert_eq!(pct_of("10"), Some(50));
        assert_eq!(pct_of("100"), Some(95));
        assert_eq!(pct_of(""), None);
        assert_eq!(pct_of("88%"), None);
        assert_eq!(pct_of("-5"), None);
        assert_eq!(pct_of("0.9"), None);
        // Figures carry the share: a budget of 9.5 GiB (over the small line) at 88, the launchers' under 12 GB, places
        // up to 88%, in a reset's grace too; without a share, to nine tenths, and to the target in a grace.
        let f10 = Figures { budget: 9 * GIB + GIB / 2, system: 9 * GIB + GIB / 2, used: 0, target_pct: Some(88) };
        assert_eq!(f10.target(), f10.budget / 100 * 88);
        assert_eq!(place_limit(f10), f10.target());
        assert_eq!(grace_limit(f10), f10.target());
        let own = Figures { target_pct: None, ..f10 };
        assert_eq!(own.target(), own.budget - own.budget / 16);
        assert_eq!(place_limit(own), own.budget / 10 * 9);
        assert_eq!(grace_limit(own), own.target());
    }

    /// Review of 0858338: a grace only at a frame reset that changed the
    /// upscaler or its render scale (`crate::dlss` `changes_taken`), in the
    /// world.
    #[test]
    fn a_grace_begins_only_at_a_change_of_upscaler_or_scale_in_the_world() {
        assert!(grace_at(true, true, false));
        // The reset after a load (taa toggled) and the run's first take change nothing taken.
        assert!(!grace_at(false, true, false));
        // A change before the world (the menus), which a load may follow within the grace.
        assert!(!grace_at(true, false, false));
        assert!(!grace_at(false, false, false));
        // VICITY_PLACE_AT_RESET=0.
        assert!(!grace_at(true, true, true));
    }

    /// Upstream 78f5631's case: the use past the budget while the old
    /// render-size set is still released. In the grace a copy is placed by
    /// the use at the reset, up to the target; on a small card up to four
    /// fifths of the budget, as out of it.
    #[test]
    fn in_a_reset_grace_copies_go_by_the_use_at_the_reset() {
        const GIB: u64 = 1 << 30;
        // A 16 GB card: the target (15 GiB less a sixteenth), past the nine tenths out of the grace.
        let f16 = Figures { budget: 15 * GIB, system: 15 * GIB, used: 15 * GIB + GIB / 2, target_pct: None };
        assert_eq!(grace_limit(f16), f16.target());
        assert!(grace_limit(f16) > place_limit(f16));
        assert!(!reserve_placement(&AtomicU64::new(0), f16.used, place_limit(f16), 1));
        let placed = AtomicU64::new(0);
        let room = f16.target() - 12 * GIB;
        assert!(place_in_grace(&placed, f16, 12 * GIB, room - GIB));
        assert!(place_in_grace(&placed, f16, 12 * GIB, GIB));
        assert!(!place_in_grace(&placed, f16, 12 * GIB, 1), "the room since the reset is taken");
        // The use fallen under the use at the reset: the lower holds.
        let fallen = Figures { used: 10 * GIB, ..f16 };
        assert!(place_in_grace(&AtomicU64::new(0), fallen, 12 * GIB, f16.target() - 10 * GIB));
        // A 16 GB card with desktop apps open, a budget over the small line: the target too.
        let busy16 = Figures { budget: 11_600 << 20, system: 15 * GIB, used: 0, target_pct: None };
        assert_eq!(grace_limit(busy16), busy16.target());

        // An 8 GB card (a budget of 7 GiB): four fifths, as out of the grace, by the use at the reset.
        let f8 = Figures { budget: 7 * GIB, system: 7 * GIB, used: 6 * GIB + GIB / 2, target_pct: None };
        assert_eq!(grace_limit(f8), place_limit(f8));
        assert_eq!(grace_limit(f8), (7 * GIB) / 10 * 8);
        assert!(grace_limit(f8) < f8.target());
        let placed = AtomicU64::new(0);
        let room = (7 * GIB) / 10 * 8 - 5 * GIB;
        assert!(!place_in_grace(&placed, f8, 5 * GIB, room + 1));
        assert!(place_in_grace(&placed, f8, 5 * GIB, room));
        assert!(!place_in_grace(&placed, f8, 5 * GIB, 1));

        // Through the whole rule: what the grace allows is counted since the look too.
        let (look, reset) = (AtomicU64::new(0), AtomicU64::new(0));
        assert!(place(f16, Some(12 * GIB), &look, &reset, GIB));
        assert_eq!((look.load(Relaxed), reset.load(Relaxed)), (GIB, GIB));
        // Out of a grace, the use past nine tenths: none.
        assert!(!place(f16, None, &AtomicU64::new(0), &AtomicU64::new(0), 1));
    }

    /// Review of 0858338: the grace is never stricter than the rule out of
    /// it. A 7 GiB budget (a line of 5.6 GiB), a use of 5.0 at the reset,
    /// 0.4 placed since and the use fallen to 4.8 with them: the grace's own
    /// count leaves 0.4, the rule 0.8, and the rule's answer holds, counted
    /// in both.
    #[test]
    fn a_grace_is_never_stricter_than_the_rule_out_of_it() {
        const GIB: u64 = 1 << 30;
        let tenth = GIB / 10;
        let f = Figures { budget: 7 * GIB, system: 7 * GIB, used: 48 * tenth, target_pct: None };
        assert_eq!(place_limit(f), (7 * GIB) / 10 * 8);
        let at_reset = 50 * tenth;
        // The grace's own count: 0.4 left, not 0.8.
        assert!(place_in_grace(&AtomicU64::new(4 * tenth), f, at_reset, 4 * tenth));
        assert!(!place_in_grace(&AtomicU64::new(4 * tenth), f, at_reset, 8 * tenth));
        // The rule out of it: 0.8 (the look's count starts at 0).
        assert!(reserve_placement(&AtomicU64::new(0), f.used, place_limit(f), 8 * tenth));
        // In the grace, the rule's answer.
        let (look, reset) = (AtomicU64::new(0), AtomicU64::new(4 * tenth));
        assert!(place(f, Some(at_reset), &look, &reset, 8 * tenth));
        assert_eq!((look.load(Relaxed), reset.load(Relaxed)), (8 * tenth, 12 * tenth));
        // Room left by neither: none, and neither count moves.
        assert!(!place(f, Some(at_reset), &look, &reset, tenth));
        assert_eq!((look.load(Relaxed), reset.load(Relaxed)), (8 * tenth, 12 * tenth));
    }

    #[test]
    fn a_look_is_read_with_its_own_room() {
        let word = AtomicU64::new(NO_FIGURES as u64);
        assert_eq!(read_room(&word), (0, None));
        publish_room(&word, Some(300 << 20));
        assert_eq!(read_room(&word), (1, Some(300 << 20)));
        // Rounded down to the pager's 64 KiB, never up past what was seen.
        publish_room(&word, Some((1 << 20) + 1));
        assert_eq!(read_room(&word), (2, Some(1 << 20)));
        publish_room(&word, None);
        assert_eq!(read_room(&word), (3, None));
        // More room than the word holds: the most it holds, still a room.
        publish_room(&word, Some(u64::MAX));
        assert_eq!(read_room(&word), (4, Some(u64::from(NO_FIGURES - 1) * ROOM_UNIT)));
        // The count wraps at 32 bits.
        word.store((0xFFFF_FFFF << 32) | u64::from(NO_FIGURES), Relaxed);
        publish_room(&word, Some(ROOM_UNIT));
        assert_eq!(read_room(&word), (0, Some(ROOM_UNIT)));
    }

    /// The room of the look with `count`, for the race test: a function of
    /// the count, so a read that pairs one look's count with another's room
    /// shows.
    fn room_of(count: u64) -> u64 {
        (count % 4093 + 1) * ROOM_UNIT
    }

    /// Review on #2203: a reader must never take one look's count with
    /// another look's room. A writer publishes looks whose room is a
    /// function of their count while readers on other threads check every
    /// read against it; one word leaves no state between a look's room and
    /// its count for a reader to fall into.
    #[test]
    fn a_reader_never_pairs_one_looks_count_with_anothers_room() {
        static WORD: AtomicU64 = AtomicU64::new(NO_FIGURES as u64);
        static DONE: AtomicBool = AtomicBool::new(false);
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(|| {
                    let (mut reads, mut last) = (0u64, 0u64);
                    while !DONE.load(Relaxed) {
                        let (count, room) = read_room(&WORD);
                        if count == 0 {
                            assert_eq!(room, None, "before the first look");
                        } else {
                            assert_eq!(room, Some(room_of(count)), "look {count} read with another look's room");
                        }
                        assert!(count >= last, "a look read before one already read");
                        last = count;
                        reads += 1;
                    }
                    reads
                })
            })
            .collect();
        for count in 1..=200_000 {
            publish_room(&WORD, Some(room_of(count)));
        }
        DONE.store(true, Relaxed);
        let reads: u64 = readers.into_iter().map(|r| r.join().expect("a reader held")).sum();
        assert!(reads > 0);
        assert_eq!(read_room(&WORD), (200_000, Some(room_of(200_000))));
    }

    /// The spare heaps' stamp (re-review of the spare heap r2, finding 2):
    /// none before a look, no figures kept as none, and a reader never takes
    /// fields of two looks while one writer stamps looks whose fields are
    /// functions of one number.
    #[test]
    fn a_stamp_is_read_whole_or_not_at_all() {
        static STAMPS: Stamps = Stamps { seq: AtomicU64::new(0), fields: [const { AtomicU64::new(0) }; 4] };
        static DONE: AtomicBool = AtomicBool::new(false);
        assert_eq!(read_stamp(&STAMPS), None, "no look yet");
        let of = |n: u64| Stamp { asked_ms: n, room: (n % 7 != 0).then_some(n * 3), heaps: n * 5, textures: n * 11 };
        write_stamp(&STAMPS, of(7));
        assert_eq!(read_stamp(&STAMPS), Some(of(7)));
        assert_eq!(read_stamp(&STAMPS).unwrap().room, None, "no figures");
        let readers: Vec<_> = (0..3)
            .map(|_| {
                std::thread::spawn(move || {
                    let (mut reads, mut last) = (0u64, 0u64);
                    while !DONE.load(Relaxed) {
                        if let Some(s) = read_stamp(&STAMPS) {
                            assert_eq!(s, of(s.asked_ms), "fields of two looks");
                            assert!(s.asked_ms >= last, "a look read before one already read");
                            last = s.asked_ms;
                            reads += 1;
                        }
                    }
                    reads
                })
            })
            .collect();
        for n in 8..=200_000 {
            write_stamp(&STAMPS, of(n));
        }
        DONE.store(true, Relaxed);
        let reads: u64 = readers.into_iter().map(|r| r.join().expect("a reader held")).sum();
        assert!(reads > 0);
        assert_eq!(read_stamp(&STAMPS), Some(of(200_000)));
    }
}
