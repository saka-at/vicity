//! PlayStation pads read straight from HID: the PS4's DualShock 4 (both
//! revisions and Sony's wireless adapter) and the PS5's DualSense and
//! DualSense Edge. They are not XInput devices, so without a remapper (Steam
//! Input, DS4Windows) XInput never lists them. Reports can be USB or
//! Bluetooth. A scan thread looks for new pads every [`SCAN`]; each pad has a
//! reader thread that keeps its latest state until the pad goes away, and
//! sends the pad the motor speeds the title last asked for. By default XInput
//! has priority over HID, since a remapper can present the same pad twice.
//!
//! The title's adaptive-trigger effects reach a DualSense's triggers, each
//! on its own side, while a PlayStation pad is connected (`VICITY_DS_TRIGGERS`:
//! unset or `auto` that way, `0` never, `1` always, `2` and `3` test
//! effects; `VICITY_DS_TRIGGER_STRENGTH` scales them). The title's effects and
//! its trigger rumble are read as its PS5 build sends them
//! ([`super::ps5_trigger`]), its single-strength rumble is split between the
//! motors as on the PS5 ([`super::ps5_rumble`]), and a pad that goes away or
//! a game that ends releases both triggers and stops the motors. The
//! auto-on switch, the per-side merge, the release and the effect decoding
//! are ported from LarpCity (`larp-hle` `gameinput/playstation.rs`),
//! GPL-3.0-or-later.
//!
//! The DualShock 4 reading and the rumble reports (both pads, with the CRC
//! that Bluetooth output reports carry) are ported from
//! FrancescoGelosoEterea/VIscosity, commit d8db7a0 (`gameinput/hid.rs`, by
//! marquezini), GPL-3.0 like this crate. Its report layouts are the ones
//! Linux's `hid-playstation` and `hid-sony` drivers read and write. This
//! reader opens Sony's pads only; other HID pads are [`super::generic`]'s.

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const SONY: u16 = 0x054C;
/// The DualShock 4 wireless adapter: a USB device that sends the USB
/// reports of the pad paired with it, and reports while no pad is.
const DONGLE: u16 = 0x0BA0;

/// The pads we read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    /// The pad with this vendor and product id, `None` for anything else.
    pub(super) fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            // Both revisions, and the wireless adapter.
            (SONY, 0x05C4 | 0x09CC | DONGLE) => Some(Sony::DualShock4),
            // DualSense and DualSense Edge.
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }

    /// The calibration feature report: asking for it switches a pad on
    /// Bluetooth from its short reports to the full ones.
    #[cfg(windows)]
    fn full_reports_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x02,
            Sony::DualSense => 0x05,
        }
    }

    /// The feature report with the pad's Bluetooth address at 1..7: the
    /// DualSense's on both transports, the DualShock 4's over USB only.
    #[cfg(windows)]
    fn pairing_feature(self) -> u8 {
        match self {
            Sony::DualShock4 => 0x12,
            Sony::DualSense => 0x09,
        }
    }

    #[cfg(any(windows, test))]
    fn name(self) -> &'static str {
        match self {
            Sony::DualShock4 => "DualShock 4",
            Sony::DualSense => "DualSense",
        }
    }
}

/// One DualSense adaptive-trigger effect: the eleven bytes Sony's output
/// report carries (mode, then ten parameters).
pub(super) type Trigger = [u8; 11];

/// The latest effect on each trigger. Zero mode means no active effect.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    pub left: Trigger,
    pub right: Trigger,
}

/// Real adaptive-trigger & lightbar presets as the title's PlayStation version sets them
/// (its control settings), for the 1.0.2.1 build.
pub(super) mod title_presets {
    use super::{Trigger, encode_multi_position};

    /// 10-zone `Strength` curves (`0` = disabled, `1..=8` = resistance level).
    pub const RIFLE_SHOTGUN_SNIPER: [u8; 10] = [1, 1, 1, 1, 1, 1, 1, 2, 2, 1];
    pub const VEH_BRAKE_HEAVY: [u8; 10] = [0, 0, 0, 2, 3, 5, 5, 3, 2, 2];

    /// Lightbar RGB colors from `<Category>lightEffects</Category>`.
    pub const LIGHTBAR_MAGENTA: [u8; 3] = [0xF3, 0x30, 0xD9];
    pub const LIGHTBAR_RED: [u8; 3] = [0xFF, 0x00, 0x00];
    pub const LIGHTBAR_AMBER: [u8; 3] = [0x94, 0x4F, 0x00];
    pub const LIGHTBAR_WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

    pub fn resistance(strengths: [u8; 10]) -> Trigger {
        encode_multi_position(0x21, strengths, 0)
    }
}

/// `VICITY_DS_TRIGGERS`, whitespace trimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerSetting {
    /// `0`: nothing of the title's effects reaches a pad, and the PS5
    /// rumble curve stays off.
    Off,
    /// Unset or `auto`: on while a PlayStation pad is connected.
    Auto,
    /// `1`: on.
    On,
    /// `2`: a fixed strong resistance on both triggers.
    Test,
    /// `3`: the title's own PS5 presets (left the brake curve, right the
    /// rifle's break).
    Demo,
}

fn parse_trigger_setting(raw: Option<&str>) -> TriggerSetting {
    let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return TriggerSetting::Auto;
    };
    let is = |word: &str| value.eq_ignore_ascii_case(word);
    match value {
        "0" => TriggerSetting::Off,
        "1" => TriggerSetting::On,
        "2" => TriggerSetting::Test,
        "3" => TriggerSetting::Demo,
        _ if is("off") || is("false") || is("no") => TriggerSetting::Off,
        _ if is("on") || is("true") || is("yes") => TriggerSetting::On,
        _ => TriggerSetting::Auto,
    }
}

fn trigger_setting() -> TriggerSetting {
    static SETTING: std::sync::LazyLock<TriggerSetting> = std::sync::LazyLock::new(|| {
        parse_trigger_setting(std::env::var("VICITY_DS_TRIGGERS").ok().as_deref())
    });
    *SETTING
}

/// Whether a PlayStation pad is open now: set from [`present`] when the
/// hooks go in, then by the scan and the readers as pads come and go.
static CONNECTED_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The process is ending: every open pad is sent a release of both triggers
/// and still motors, and nothing new is sent after it.
static RELEASING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the trigger hooks go in at all (active now or waiting for a
/// pad): not with `VICITY_DS_TRIGGERS=0`, nor in auto with `VICITY_DUALSENSE=0`.
pub(super) fn hooks_enabled() -> bool {
    match trigger_setting() {
        TriggerSetting::Off => false,
        TriggerSetting::On | TriggerSetting::Test | TriggerSetting::Demo => true,
        #[cfg(windows)]
        TriggerSetting::Auto => mode() != Mode::Off,
        #[cfg(not(windows))]
        TriggerSetting::Auto => false,
    }
}

/// Whether the title's effects go to the pads now: in auto, while a
/// PlayStation pad is connected.
pub(super) fn enabled() -> bool {
    match trigger_setting() {
        TriggerSetting::Off => false,
        TriggerSetting::On | TriggerSetting::Test | TriggerSetting::Demo => true,
        TriggerSetting::Auto => {
            hooks_enabled() && CONNECTED_NOW.load(std::sync::atomic::Ordering::Acquire)
        }
    }
}

/// Turns the PS5-only hooks on or off with [`enabled`].
fn sync_active_hooks() {
    #[cfg(windows)]
    super::ps5_rumble::set_active(enabled());
}

/// Forgets the title's effects and trigger levels.
fn clear_effects() {
    *HOOKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
    *LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Triggers::default();
}

/// `VICITY_DS_TRIGGER_STRENGTH`, read once.
fn trigger_intensity() -> super::ps5_trigger::Intensity {
    static INTENSITY: std::sync::LazyLock<super::ps5_trigger::Intensity> =
        std::sync::LazyLock::new(|| {
            super::ps5_trigger::Intensity::parse(
                std::env::var("VICITY_DS_TRIGGER_STRENGTH").ok().as_deref(),
            )
        });
    *INTENSITY
}

/// Optional DualSense lightbar override via `VICITY_DS_LIGHTBAR`
/// (`#RRGGBB`, `RRGGBB`, `red`, `amber`, `magenta`, `white`).
pub(super) fn configured_lightbar() -> Option<[u8; 3]> {
    static LIGHTBAR: std::sync::LazyLock<Option<[u8; 3]>> = std::sync::LazyLock::new(|| {
        let raw = std::env::var("VICITY_DS_LIGHTBAR").ok()?;
        parse_lightbar_color(&raw)
    });
    *LIGHTBAR
}

fn parse_lightbar_color(raw: &str) -> Option<[u8; 3]> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("red") {
        return Some(title_presets::LIGHTBAR_RED);
    }
    if s.eq_ignore_ascii_case("amber") || s.eq_ignore_ascii_case("orange") {
        return Some(title_presets::LIGHTBAR_AMBER);
    }
    if s.eq_ignore_ascii_case("magenta") || s.eq_ignore_ascii_case("pink") {
        return Some(title_presets::LIGHTBAR_MAGENTA);
    }
    if s.eq_ignore_ascii_case("white") {
        return Some(title_presets::LIGHTBAR_WHITE);
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// A strong vibration on both triggers: full force on every zone. It stays
/// until the process ends, so a pad that takes it is easy to tell from one
/// that does not.
fn test_effect() -> Triggers {
    Triggers {
        left: zone_effect(0x21, 7, 0),
        right: zone_effect(0x21, 7, 0),
    }
}

/// Sends real the title's own PlayStation presets (left = heavy brake curve, right = rifle break).
fn title_demo_effect() -> Triggers {
    Triggers {
        left: title_presets::resistance(title_presets::VEH_BRAKE_HEAVY),
        right: title_presets::resistance(title_presets::RIFLE_SHOTGUN_SNIPER),
    }
}

/// Cleanly disables an adaptive trigger motor (DualSense mode `0x05`).
pub(super) const fn effect_off() -> Trigger {
    [0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
}

/// Encodes a 10-zone `Strength` array (`0` = zone inactive, `1..=8` = force)
/// into DualSense's 11-byte multi-position payload (`0x21` Feedback,
/// `0x25` Weapon, or `0x26` Vibration with `frequency_hz` at byte 9).
pub(super) fn encode_multi_position(mode: u8, strengths: [u8; 10], frequency_hz: u8) -> Trigger {
    let mut effect = [0u8; 11];
    let mut mask = 0u16;
    let mut packed = 0u32;
    for (zone, &strength) in strengths.iter().enumerate() {
        if strength == 0 {
            continue;
        }
        mask |= 1u16 << zone;
        let force = u32::from(strength.min(8) - 1);
        packed |= force << (3 * zone);
    }
    if mask == 0 {
        return effect_off();
    }
    effect[0] = mode;
    effect[1] = (mask & 0xFF) as u8;
    effect[2] = ((mask >> 8) & 0x03) as u8;
    effect[3..7].copy_from_slice(&packed.to_le_bytes());
    effect[9] = frequency_hz;
    effect
}

/// Sony's uniform zone-bitmask form across all 10 zones (`force` in `0..=7`).
fn zone_effect(mode: u8, force: u8, frequency: u8) -> Trigger {
    let mut effect = [0u8; 11];
    effect[0] = mode;
    effect[1] = 0xFF; // zones 0..7
    effect[2] = 0x03; // zones 8..9
    let force = u32::from(force.min(7));
    let mut bits = 0u32;
    for zone in 0..10 {
        bits |= force << (3 * zone);
    }
    effect[3..7].copy_from_slice(&bits.to_le_bytes());
    effect[9] = frequency;
    effect
}

static HOOKED: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});
static LEVELS: std::sync::Mutex<Triggers> = std::sync::Mutex::new(Triggers {
    left: [0; 11],
    right: [0; 11],
});

fn lock_triggers(slot: &'static std::sync::Mutex<Triggers>) -> Triggers {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The effects to send: none while off or ending, the test effects of
/// `VICITY_DS_TRIGGERS=2` and `3`, else per trigger the title's own effect
/// (from the hook) or, without one, the trigger level `SetRumble` carries,
/// at `VICITY_DS_TRIGGER_STRENGTH`.
pub(super) fn triggers() -> Triggers {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire) || !enabled() {
        return Triggers::default();
    }
    match trigger_setting() {
        TriggerSetting::Test => return test_effect(),
        TriggerSetting::Demo => return title_demo_effect(),
        _ => {}
    }
    let intensity = trigger_intensity();
    let wanted = per_trigger(lock_triggers(&HOOKED), lock_triggers(&LEVELS));
    Triggers {
        left: super::ps5_trigger::scale_encoded(wanted.left, intensity),
        right: super::ps5_trigger::scale_encoded(wanted.right, intensity),
    }
}

/// Each trigger's effect: the title's own when it set one on that trigger,
/// else its level. The title keeps an effect until it changes or releases
/// it, so an effect on one trigger does not hide the other's level.
fn per_trigger(built: Triggers, levels: Triggers) -> Triggers {
    let pick = |own: Trigger, level: Trigger| if own[0] != 0 { own } else { level };
    Triggers {
        left: pick(built.left, levels.left),
        right: pick(built.right, levels.right),
    }
}

/// Resolves the hardware report triggers from the previous sent state and the
/// newly desired state: if a previously active trigger (`mode != 0 && mode != 0x05`)
/// drops to zero, emit `effect_off()` (`0x05`) so the hardware releases it.
pub(super) fn resolve_trigger_transition(sent: Triggers, wanted: Triggers) -> Triggers {
    let transition = |prev: Trigger, next: Trigger| -> Trigger {
        if next[0] != 0 {
            next
        } else if prev[0] != 0 && prev[0] != 0x05 {
            effect_off()
        } else {
            [0u8; 11]
        }
    };
    Triggers {
        left: transition(sent.left, wanted.left),
        right: transition(sent.right, wanted.right),
    }
}

/// The title's trigger levels from `SetRumble` (`params[2]`, `params[3]`).
pub(super) fn set_levels(left: f32, right: f32) {
    if RELEASING.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut levels = LEVELS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *levels = Triggers {
        left: vibration(left),
        right: vibration(right),
    };
}

/// `VICITY_DS_TRIGGER_RUMBLE=wall`, read once.
fn trigger_rumble_wall() -> bool {
    static WALL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("VICITY_DS_TRIGGER_RUMBLE").is_ok_and(|v| v.trim().eq_ignore_ascii_case("wall"))
    });
    *WALL
}

/// Maps a scalar trigger rumble level (`0.0..=1.0`) to DualSense adaptive-trigger
/// vibration (`0x26`) with dynamic frequency (`28..=80` Hz), or `0x21` rigid wall
/// when `VICITY_DS_TRIGGER_RUMBLE=wall`.
fn vibration(level: f32) -> Trigger {
    vibration_for(level, trigger_rumble_wall())
}

fn vibration_for(level: f32, wall: bool) -> Trigger {
    if level.is_nan() || level <= 0.0 {
        return [0u8; 11];
    }
    let clamped = level.clamp(0.0, 1.0);
    let force = (clamped * 7.0).round() as u8;
    // A level that rounds to no force is no effect: every zone on at packed
    // force 0 is strength 1 to the pad, which it would hold.
    if force == 0 {
        return [0u8; 11];
    }
    if wall {
        zone_effect(0x21, force, 0)
    } else {
        let freq = (28.0 + clamped * 52.0).round() as u8;
        zone_effect(0x26, force, freq)
    }
}

/// Where the title's `pad` class apply lives in the 1.0.2.1 image, and the
/// vtable slot that holds it (also the base vtable's slot 22).
#[cfg(windows)]
const APPLY_RVA: usize = 0xc16250;
#[cfg(windows)]
const APPLY_SLOT_RVA: usize = 0x65f1cf0;
/// Upper bound on the mapped image, for validating pointers the title passes.
#[cfg(windows)]
const IMAGE_MAX: usize = 0xb06c200;

/// Points the title's pad apply at [`apply_hook`], which forwards the effects
/// it builds and then runs the original, and places the PS5 rumble curve.
/// Placed unless [`hooks_enabled`] says no, and only when the slot still
/// holds the expected function; while no PlayStation pad is connected (in
/// auto) both wait and change nothing.
#[cfg(windows)]
pub(super) fn install_hook() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    CONNECTED_NOW.store(present(), Ordering::Release);
    if !hooks_enabled() {
        tracing::debug!("adaptive triggers: off (VICITY_DS_TRIGGERS=0 or VICITY_DUALSENSE=0)");
        return;
    }
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    let size = crate::runtime::image_size(base);
    // SAFETY: `base` is the mapped title image of `size` bytes, and no
    // title code runs yet.
    unsafe { super::ps5_rumble::install(base, size, enabled()) };
    if APPLY_SLOT_RVA + std::mem::size_of::<usize>() > size {
        return;
    }
    let slot = (base + APPLY_SLOT_RVA) as *mut usize;
    let original = base + APPLY_RVA;
    // SAFETY: the slot is in the mapped image's read-only data.
    if unsafe { std::ptr::read_volatile(slot) } != original {
        tracing::debug!("adaptive triggers: the pad apply slot is not this build's");
        return;
    }
    let mut old = 0;
    // SAFETY: the slot is inside the mapped image.
    if unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old,
        )
    } == 0
    {
        tracing::warn!("adaptive triggers: could not make the pad apply slot writable");
        return;
    }
    // Before the slot points at the hook, so its first call finds it.
    ORIGINAL.store(original, Ordering::Release);
    // SAFETY: writable now.
    unsafe { std::ptr::write_volatile(slot, apply_hook as *const () as usize) };
    // SAFETY: restore the page's protection.
    unsafe {
        VirtualProtect(
            slot.cast(),
            std::mem::size_of::<usize>(),
            old,
            &mut old,
        )
    };
    if enabled() {
        tracing::info!("adaptive triggers: forwarding the title's DualSense effects");
    } else {
        tracing::info!(
            "adaptive triggers: waiting for a PlayStation pad (VICITY_DS_TRIGGERS=0 turns this off)"
        );
    }
}

#[cfg(windows)]
static ORIGINAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn apply_hook(
    pad: *mut std::ffi::c_void,
    list: *const std::ffi::c_void,
    c: usize,
    d: usize,
) -> u8 {
    use std::sync::atomic::Ordering;
    let original = ORIGINAL.load(Ordering::Acquire);
    if original == 0 {
        return 0;
    }
    // SAFETY: the slot held this function until [`install_hook`] replaced it.
    let original: unsafe extern "system" fn(
        *mut std::ffi::c_void,
        *const std::ffi::c_void,
        usize,
        usize,
    ) -> u8 = unsafe { std::mem::transmute(original) };
    // SAFETY: forwarded from the title's call, the other two register
    // arguments as they came.
    let result = unsafe { original(pad, list, c, d) };
    // Only while a PlayStation pad takes the effects: without one the
    // title's own apply runs alone, as before this hook.
    if enabled()
        && !RELEASING.load(Ordering::Acquire)
        && let Some(base) = crate::runtime::main_image()
    {
        // SAFETY: the list is the title's, and `capture` checks every pointer.
        unsafe { capture(base, list) };
    }
    result
}

/// What an effect object of the title is aimed at (its +8): the two rumble
/// motors (0, 1; they reach the pad as rumble already), the left and the
/// right trigger, the light bar (4).
#[cfg(windows)]
const TARGET_LEFT: u32 = 2;
#[cfg(windows)]
const TARGET_RIGHT: u32 = 3;

/// Reads the effect objects the title built and keeps the last one of each
/// trigger. The list is `{ pointer, count }` at `list`. The title sends an
/// effect when it changes, not every frame: a trigger keeps its effect
/// until the title sends another or releases it.
#[cfg(windows)]
unsafe fn capture(base: usize, list: *const std::ffi::c_void) {
    if list.is_null() {
        return;
    }
    // SAFETY: the title passes this layout.
    let objects =
        unsafe { std::ptr::read_unaligned(list.cast::<*const *const std::ffi::c_void>()) };
    let count = unsafe { std::ptr::read_unaligned((list as *const u8).add(8).cast::<u32>()) };
    if objects.is_null() || count == 0 || count > 64 {
        return;
    }
    let in_image = |address: usize, size: usize| {
        address >= base && address.saturating_add(size) <= base.saturating_add(IMAGE_MAX)
    };
    let mut found = lock_triggers(&HOOKED);
    for index in 0..count as usize {
        // SAFETY: checked pointer array.
        let object = unsafe { std::ptr::read_unaligned(objects.add(index)) };
        // The objects are heap allocations; only their vtable and getter
        // have to be in the title image.
        if object.is_null() {
            continue;
        }
        // SAFETY: the object starts with its vtable.
        let vtable = unsafe { std::ptr::read_unaligned(object.cast::<usize>()) };
        if !in_image(vtable, 16) {
            continue;
        }
        // SAFETY: the type getter is the object's second vtable method.
        let getter = unsafe { std::ptr::read_unaligned((vtable as *const usize).add(1)) };
        if !in_image(getter, 1) {
            continue;
        }
        let getter: unsafe extern "system" fn(*const std::ffi::c_void) -> i32 =
            unsafe { std::mem::transmute(getter) };
        // SAFETY: a method of this object's vtable.
        let kind = unsafe { getter(object) };
        // SAFETY: the object has its target at +8 and its values from +0x10.
        let target =
            unsafe { std::ptr::read_unaligned((object as *const u8).add(8).cast::<u32>()) };
        let values =
            unsafe { std::ptr::read_unaligned((object as *const u8).add(0x10).cast::<[u8; 16]>()) };
        let slot = match target {
            TARGET_LEFT => &mut found.left,
            TARGET_RIGHT => &mut found.right,
            _ => continue,
        };
        let Some(effect) = super::ps5_trigger::decode(kind, &values) else {
            continue;
        };
        // A release is no effect: the pad loop sends the pad its release.
        let bytes = super::ps5_trigger::encode(effect);
        *slot = if bytes[0] == 0x05 { [0; 11] } else { bytes };
    }
    *HOOKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = found;
}

/// The D-pad hat (low nibble of the first button byte): 0 up, clockwise in
/// eighths, 8 and above centred.
fn hat(value: u8) -> u32 {
    match value & 0xF {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

/// Face buttons in the first button byte, the rest in the second and third
/// (the PS button and the mute button have no console pad button). Both pads
/// lay the three bytes out alike; the DualShock 4's Share is the
/// DualSense's Create.
const BUTTONS: [(usize, u8, u32); 11] = [
    (0, 0x10, X), // square
    (0, 0x20, A), // cross
    (0, 0x40, B), // circle
    (0, 0x80, Y), // triangle
    (1, 0x01, LEFT_SHOULDER),
    (1, 0x02, RIGHT_SHOULDER),
    (1, 0x10, VIEW), // create
    (1, 0x20, MENU), // options
    (1, 0x40, LEFT_STICK),
    (1, 0x80, RIGHT_STICK),
    (2, 0x02, VIEW), // touchpad click
];

/// The pad in one input report, `None` for a report of another kind.
/// `bluetooth`: the pad is connected over Bluetooth, where the DualSense's
/// full report is 0x31 (one byte further in) and 0x01 is the short report
/// the pad sends before it was asked for the full one. The DualShock 4's
/// 0x01 is the same report over USB and Bluetooth (buttons before the
/// triggers, as in the DualSense's short one), and its full Bluetooth report
/// 0x11 is that two bytes further in; 0x11 is never a USB report, so it
/// needs no transport.
pub(super) fn parse(pad: Sony, report: &[u8], bluetooth: bool) -> Option<PadState> {
    // Offsets of the sticks (LX LY RX RY), the triggers (L2 R2) and the
    // three button bytes.
    let (sticks, triggers, buttons) = match (pad, report.first()?, bluetooth) {
        (Sony::DualSense, 0x01, false) => (1, 5, 8),
        (Sony::DualSense, 0x31, true) => (2, 6, 9),
        (Sony::DualSense, 0x01, true) => (1, 8, 5),
        (Sony::DualShock4, 0x01, _) => (1, 8, 5),
        (Sony::DualShock4, 0x11, _) => (3, 10, 7),
        _ => return None,
    };
    if report.len() < sticks + 4 || report.len() < triggers + 2 || report.len() < buttons + 3 {
        return None;
    }
    let bytes = &report[buttons..buttons + 3];
    // 0 to 255 with 128 centred; down is positive on the pad, up here.
    let axis = |v: u8| ((f32::from(v) - 127.5) / 127.5).clamp(-1.0, 1.0);
    Some(PadState {
        buttons: BUTTONS
            .iter()
            .filter(|&&(byte, mask, _)| bytes[byte] & mask != 0)
            .fold(hat(bytes[0]), |all, &(_, _, bit)| all | bit),
        left_trigger: f32::from(report[triggers]) / 255.0,
        right_trigger: f32::from(report[triggers + 1]) / 255.0,
        left_x: axis(report[sticks]),
        left_y: -axis(report[sticks + 1]),
        right_x: axis(report[sticks + 2]),
        right_y: -axis(report[sticks + 3]),
    })
}

/// The Bluetooth address in a pairing feature report (0x09, the address at
/// 1..7 on both transports), `None` when it is too short or all zeros.
fn mac(pairing: &[u8]) -> Option<[u8; 6]> {
    let mac: [u8; 6] = pairing.get(1..7)?.try_into().ok()?;
    (mac != [0; 6]).then_some(mac)
}

/// The Bluetooth address in the serial number Windows gives a Bluetooth HID
/// device (twelve hex digits, the first byte first as the address is
/// written; separators allowed), in the pairing report's order (last byte
/// first), `None` for anything else. A DualShock 4 on Bluetooth has no
/// pairing report to ask, and without the address its USB twin is not
/// recognised: only that is lost when this reads nothing.
fn serial_mac(serial: &str) -> Option<[u8; 6]> {
    let digits: Vec<u8> = serial
        .bytes()
        .filter(|c| !matches!(c, b':' | b'-'))
        .map(|c| char::from(c).to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    if digits.len() != 12 {
        return None;
    }
    let mut mac = [0u8; 6];
    // Last byte first.
    for (byte, pair) in mac.iter_mut().rev().zip(digits.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    (mac != [0; 6]).then_some(mac)
}

/// The DualShock 4 adapter's report while no pad is paired with it: bit 2
/// of byte 31 of its 64-byte USB report, which a pad (wired or through the
/// adapter) leaves clear (as Linux's `hid-sony` reads it).
fn dongle_empty(report: &[u8]) -> bool {
    report.len() >= 64 && report[0] == 0x01 && report[31] & 0x04 != 0
}

/// CRC-32 (IEEE) as Sony's Bluetooth output reports carry it.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// The output report that sets the motors (`low` the left, heavy one;
/// `high` the right, light one) and, on a DualSense, the adaptive-trigger
/// effects in `triggers`. Over Bluetooth the report is 78 bytes ending in
/// its CRC (seeded with 0xA2, the HID output header). Windows takes a write
/// as long as the device's longest output report (`length`, 547 bytes for
/// these pads over Bluetooth), so the report is padded with zeros to that
/// after the CRC, which stays at 74.
#[cfg(test)]
pub(super) fn rumble_report(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
) -> Vec<u8> {
    rumble_report_with_lightbar(pad, bluetooth, length, low, high, triggers, None, false)
}

/// [`rumble_report`] with the light bar, when set. `haptics`: the pad's
/// audio haptics are playing ([`super::haptics`]); a DualSense's motor bits
/// then go out only while a motor runs, since they switch the pad from its
/// audio haptics to rumble emulation, and a report without them gives the
/// haptics back (as SDL's PS5 driver does it).
#[allow(clippy::too_many_arguments)]
pub(super) fn rumble_report_with_lightbar(
    pad: Sony,
    bluetooth: bool,
    length: usize,
    low: u16,
    high: u16,
    triggers: Triggers,
    lightbar: Option<[u8; 3]>,
    haptics: bool,
) -> Vec<u8> {
    let (low, high) = ((low >> 8) as u8, (high >> 8) as u8);
    let min_usb = if pad == Sony::DualSense && lightbar.is_some() {
        48
    } else if pad == Sony::DualSense && triggers.left[0] != 0 {
        33 // the left trigger, including explicit OFF, occupies bytes 22..33
    } else {
        32
    };
    let mut r = vec![0u8; if bluetooth { 78 } else { length.max(min_usb) }];
    // Where the part both transports share (flags, then the motors) starts.
    let common = match (pad, bluetooth) {
        (Sony::DualSense, false) => {
            r[0] = 0x02;
            1
        }
        (Sony::DualSense, true) => {
            r[0] = 0x31;
            r[1] = 0x00; // sequence 0
            r[2] = 0x10; // the tag Sony's driver sends
            3
        }
        (Sony::DualShock4, false) => {
            r[0] = 0x05;
            1
        }
        (Sony::DualShock4, true) => {
            r[0] = 0x11;
            r[1] = 0xC0; // a HID report, with a CRC
            3
        }
    };
    // DualSense: compatible vibration and haptics select (rumble
    // emulation), plus the triggers that carry an effect. DualShock 4: the
    // motors only (not the light bar).
    r[common] = match pad {
        Sony::DualSense if haptics && low == 0 && high == 0 => 0x00,
        Sony::DualSense => 0x03,
        Sony::DualShock4 => 0x01,
    };
    let motors = match pad {
        Sony::DualSense => common + 2,
        Sony::DualShock4 => common + 3,
    };
    r[motors] = high;
    r[motors + 1] = low;
    if pad == Sony::DualSense {
        if triggers.right[0] != 0 {
            r[common] |= 0x04;
            r[common + 10..common + 21].copy_from_slice(&triggers.right);
        }
        if triggers.left[0] != 0 {
            r[common] |= 0x08;
            r[common + 21..common + 32].copy_from_slice(&triggers.left);
        }
        if let Some([red, green, blue]) = lightbar
            && r.len() > common + 46
        {
            // DS_OUTPUT_VALID_FLAG1_LIGHTBAR_CONTROL_ENABLE (0x04)
            r[common + 1] |= 0x04;
            r[common + 38] |= 0x02; // lightbar setup enable
            r[common + 41] = 0x02; // enable LEDs immediately
            r[common + 44] = red;
            r[common + 45] = green;
            r[common + 46] = blue;
        }
    }
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..].copy_from_slice(&crc.to_le_bytes());
        r.resize(length.max(78), 0);
    }
    r
}

#[cfg(windows)]
pub(super) use host::{hid_paths, pads, rumble, stop_rumble};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Auto,
    Both,
}

/// `VICITY_DUALSENSE`, named before the DualShock 4 was read and kept for
/// both: 0 reads no PlayStation pad, 1 reads them beside XInput's pads, and
/// anything else only while XInput lists none.
#[cfg(windows)]
pub(super) fn mode() -> Mode {
    static MODE: std::sync::LazyLock<Mode> =
        std::sync::LazyLock::new(|| match std::env::var("VICITY_DUALSENSE").as_deref() {
            Ok("0") => Mode::Off,
            Ok("1") => Mode::Both,
            _ => Mode::Auto,
        });
    *MODE
}

/// Whether a PlayStation pad (DualSense, DualSense Edge or DualShock 4) is
/// connected, read from the HID device paths alone, without opening one:
/// the runner draws PlayStation prompts at the start when it is (unless
/// `VICITY_PROMPTS=xbox`).
/// None with `VICITY_DUALSENSE=0`, which reads no PlayStation pad.
#[cfg(windows)]
pub(super) fn present() -> bool {
    mode() != Mode::Off && hid_paths().iter().any(|path| in_path(&String::from_utf16_lossy(path)).is_some())
}

/// Whether a DualSense (or DualSense Edge) is connected, read as
/// [`present`] reads any PlayStation pad.
#[cfg(windows)]
pub(super) fn dualsense_present() -> bool {
    mode() != Mode::Off
        && hid_paths()
            .iter()
            .any(|path| in_path(&String::from_utf16_lossy(path)) == Some(Sony::DualSense))
}

/// The PlayStation pad a HID device path names by its vendor and product
/// id: `vid_054c&pid_0ce6` on USB, `vid&0002054c_pid&0ce6` on Bluetooth.
pub(super) fn in_path(path: &str) -> Option<Sony> {
    let path = path.to_ascii_lowercase();
    let hex = |key: &str| -> Option<u16> {
        let at = path.find(key)? + key.len();
        u16::from_str_radix(path.get(at..at + 4)?, 16).ok()
    };
    let vendor = hex("vid_").or_else(|| hex("vid&0002"))?;
    let product = hex("pid_").or_else(|| hex("pid&"))?;
    Sony::of(vendor, product)
}

/// XInput does not identify the corresponding physical HID device. Prefer
/// it in automatic mode. If both sources are requested, retain the slot of
/// every connected HID pad unless that slot has been claimed by XInput.
#[allow(dead_code)] // not wired up yet
pub(super) fn slots(
    mode: Mode,
    mut xinput: [Option<PadState>; super::PADS],
    assigned: &mut [Option<u64>; super::PADS],
    hid: impl FnOnce() -> Vec<(u64, PadState)>,
) -> [Option<PadState>; super::PADS] {
    if mode == Mode::Off || mode == Mode::Auto && xinput.iter().any(Option::is_some) {
        assigned.fill(None);
        return xinput;
    }
    let pads = hid();
    for (slot, owner) in xinput.iter_mut().zip(assigned.iter_mut()) {
        if slot.is_none()
            && let Some((_, state)) = pads.iter().find(|(id, _)| Some(*id) == *owner)
        {
            *slot = Some(*state);
        } else {
            *owner = None;
        }
    }
    for (id, state) in pads {
        if assigned.contains(&Some(id)) {
            continue;
        }
        let Some(slot) = xinput.iter().position(Option::is_none) else {
            break;
        };
        xinput[slot] = Some(state);
        assigned[slot] = Some(id);
    }
    xinput
}

/// Owned by one reader for the lifetime of one connection. The clock and
/// report sink are supplied by the reader (or a hardware-free test).
#[cfg(any(windows, test))]
mod output {
    use std::time::{Duration, Instant};

    use super::{Sony, Triggers, effect_off, resolve_trigger_transition, rumble_report_with_lightbar};

    const WRITE_MS: u32 = 100;
    const RETRY_WRITE_MS: u32 = 20;
    const RETRY_MS: [u32; 4] = [20, 40, 80, 160];
    const SLOW_RETRY_MS: u32 = 1_000;
    const SAMPLE_MS: u32 = 20;

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    pub(super) struct Effects {
        pub motors: (u16, u16),
        pub triggers: Triggers,
        pub lightbar: Option<[u8; 3]>,
        pub haptics: bool,
    }

    impl Effects {
        fn motors_active(self) -> bool {
            (self.motors.0 | self.motors.1) >> 8 != 0
        }

        fn active_channels(self) -> u8 {
            u8::from(self.motors.0 >> 8 != 0)
                + u8::from(self.motors.1 >> 8 != 0)
                + u8::from(!matches!(self.triggers.left[0], 0 | 0x05))
                + u8::from(!matches!(self.triggers.right[0], 0 | 0x05))
        }
    }

    #[derive(Clone, Copy)]
    pub(super) enum Completion {
        Bytes(usize),
        Failed,
        Timeout,
        Disconnected,
    }

    #[derive(Default)]
    struct Counters {
        attempts: u64,
        failures: u64,
        short: u64,
        retries: u64,
        superseded: u64,
        uncertain_off_sent: u64,
        last_log: Option<Instant>,
    }

    impl Counters {
        fn log(&mut self, now: Instant) {
            if self.failures == 0
                || self.last_log.is_some_and(|last| now.duration_since(last) < Duration::from_secs(10))
            {
                return;
            }
            self.last_log = Some(now);
            tracing::info!(
                attempts = self.attempts,
                failures = self.failures,
                short = self.short,
                retries = self.retries,
                superseded = self.superseded,
                uncertain_off_sent = self.uncertain_off_sent,
                "PlayStation HID output"
            );
        }
    }

    #[derive(Clone, Copy)]
    enum State {
        Fresh,
        Acknowledged(Effects),
        Uncertain { retry_at: Instant, motors_may_run: bool, attempted_channels: u8 },
        Disconnected,
    }

    pub(super) struct Output {
        pad: Sony,
        bluetooth: bool,
        length: usize,
        manage_triggers: bool,
        desired: Effects,
        state: State,
        failures: usize,
        tried_release: bool,
        counters: Counters,
    }

    impl Output {
        pub(super) fn new(pad: Sony, bluetooth: bool, length: usize, hooks: bool) -> Self {
            Self {
                pad,
                bluetooth,
                length,
                manage_triggers: pad == Sony::DualSense && hooks,
                desired: Effects::default(),
                state: State::Fresh,
                failures: 0,
                tried_release: false,
                counters: Counters::default(),
            }
        }

        /// Sample even during slow retries, so a quiet pad can still
        /// receive a new request. Keep the input liveness deadline separate.
        pub(super) fn wait_ms(&self, now: Instant) -> u32 {
            if let State::Uncertain { retry_at, .. } = self.state {
                let ms = retry_at.saturating_duration_since(now).as_millis() as u32;
                return ms.clamp(1, SAMPLE_MS);
            }
            SAMPLE_MS
        }

        fn attempt(
            &mut self,
            releasing: bool,
            timeout_ms: u32,
            now: impl Fn() -> Instant,
            sink: impl FnOnce(&[u8], u32) -> Completion,
        ) -> bool {
            let mut wanted = self.desired;
            let motors_may_run = match self.state {
                State::Acknowledged(sent) => sent.motors_active(),
                State::Uncertain { motors_may_run, .. } => motors_may_run,
                _ => false,
            };
            // Audio mode omits the motor-valid bits. If an uncertain
            // write could have left a motor running, first explicitly
            // clear it. Acknowledge only that clear and sample the latest
            // audio request again on the next reader wake.
            if matches!(self.state, State::Uncertain { .. })
                && motors_may_run
                && !wanted.motors_active()
            {
                wanted.haptics = false;
            }
            let mut triggers = wanted.triggers;
            if self.manage_triggers {
                if let State::Acknowledged(sent) = self.state
                    && !releasing
                {
                    triggers = resolve_trigger_transition(sent.triggers, triggers);
                } else {
                    // A zero mode omits the trigger from the report. An
                    // unconfirmed ON may have reached either side.
                    for side in [&mut triggers.left, &mut triggers.right] {
                        if side[0] == 0 {
                            *side = effect_off();
                        }
                    }
                }
            }
            let report = rumble_report_with_lightbar(
                self.pad,
                self.bluetooth,
                self.length,
                wanted.motors.0,
                wanted.motors.1,
                triggers,
                wanted.lightbar,
                wanted.haptics,
            );
            self.counters.attempts += 1;
            match sink(&report, timeout_ms) {
                Completion::Bytes(n) if n == report.len() => {
                    if matches!(self.state, State::Uncertain { .. })
                        && wanted.active_channels() == 0
                        && !wanted.haptics
                    {
                        self.counters.uncertain_off_sent += 1;
                    }
                    self.state = State::Acknowledged(wanted);
                    self.failures = 0;
                    self.tried_release = false;
                    return true;
                }
                Completion::Bytes(_) => self.counters.short += 1,
                Completion::Disconnected => self.state = State::Disconnected,
                Completion::Failed | Completion::Timeout => {}
            }
            if !matches!(self.state, State::Disconnected) {
                // Even a mixed report can be releasing one motor or trigger.
                // Keep sampling and retrying the latest state until confirmed.
                let delay = RETRY_MS.get(self.failures).copied().unwrap_or(SLOW_RETRY_MS);
                self.state = State::Uncertain {
                    retry_at: now() + Duration::from_millis(delay.into()),
                    motors_may_run: motors_may_run || wanted.motors_active(),
                    attempted_channels: wanted.active_channels(),
                };
                // Counts 1 through 4 select the four fast retries.
                // Cap at 5 to keep all later retries in the slow phase.
                self.failures = (self.failures + 1).min(RETRY_MS.len() + 1);
            }
            if self.counters.failures == 0
                && !super::RELEASING.load(std::sync::atomic::Ordering::Acquire)
            {
                tracing::info!(
                    pad = self.pad.name(),
                    bluetooth = self.bluetooth,
                    "a PlayStation pad rumble report did not go out"
                );
            }
            self.counters.failures += 1;
            false
        }

        /// False ends this connection. A changed request replaces the only
        /// pending value. Keep the cooldown under changing load, except when
        /// a motor or trigger needs releasing.
        pub(super) fn service(
            &mut self,
            wanted: Effects,
            now: impl Fn() -> Instant,
            sink: impl FnOnce(&[u8], u32) -> Completion,
        ) -> bool {
            if wanted != self.desired {
                if matches!(self.state, State::Uncertain { .. }) {
                    self.counters.superseded += 1;
                }
                self.desired = wanted;
            }
            // A new connection starts with still motors. With trigger
            // hooks, clear any effects left by an earlier run at startup.
            let timeout = match self.state {
                State::Disconnected => return false,
                State::Fresh if !self.manage_triggers && wanted == Effects::default() => return true,
                State::Acknowledged(sent) if sent == wanted => return true,
                State::Uncertain { retry_at, attempted_channels, .. } => {
                    // A release can spend a fast retry early, never restart
                    // the sequence. The first all-off transition of the
                    // streak gets a full write and bypasses the wait in
                    // either phase. Only success rearms that bypass.
                    let fast = self.failures <= RETRY_MS.len();
                    let active = wanted.active_channels();
                    let release = active == 0 && attempted_channels != 0;
                    let first_release = release && !self.tried_release;
                    let urgent = (fast && active < attempted_channels) || first_release;
                    if !urgent && now() < retry_at {
                        return true;
                    }
                    self.tried_release |= release;
                    self.counters.retries += 1;
                    // A slow Bluetooth link may never finish in 20 ms.
                    if fast && !first_release { RETRY_WRITE_MS } else { WRITE_MS }
                }
                _ => WRITE_MS,
            };
            self.attempt(false, timeout, &now, sink);
            self.counters.log(now());
            !matches!(self.state, State::Disconnected)
        }

        /// Consume the pending state. One best-effort release on loss of
        /// input, up to three on shutdown sharing one write's time budget.
        pub(super) fn finish(
            mut self,
            shutdown: bool,
            now: impl Fn() -> Instant,
            sleep: impl Fn(Duration),
            mut sink: impl FnMut(&[u8], u32) -> Completion,
        ) {
            let deadline = now() + Duration::from_millis(WRITE_MS.into());
            self.desired = Effects::default();
            for delay in [0, 10, 20] {
                if matches!(self.state, State::Disconnected) || (delay != 0 && !shutdown) {
                    break;
                }
                if delay != 0 {
                    let pause = Duration::from_millis(delay);
                    if now() + pause >= deadline {
                        break;
                    }
                    sleep(pause);
                }
                let left = deadline.saturating_duration_since(now()).as_millis() as u32;
                if left == 0 {
                    break;
                }
                if delay != 0 {
                    self.counters.retries += 1;
                }
                if self.attempt(true, left, &now, &mut sink) {
                    break;
                }
            }
            self.counters.log(now());
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;

        fn connection() -> Output {
            Output::new(Sony::DualSense, false, 48, true)
        }

        fn on(low: u16) -> Effects {
            Effects {
                motors: (low, 0),
                triggers: Triggers { left: [0x21; 11], right: [0x26; 11] },
                lightbar: Some([10, 20, 30]),
                haptics: true,
            }
        }

        fn assert_off(report: &[u8]) {
            assert_eq!(&report[..5], &[2, 0x0F, 0, 0, 0]);
            assert_eq!((report[11], report[22]), (0x05, 0x05));
        }

        #[test]
        fn explicit_release_fits_a_short_usb_buffer() {
            let mut out = Output::new(Sony::DualSense, false, 32, true);
            out.service(Effects::default(), Instant::now, |report, _| {
                assert_off(report);
                assert_eq!(&report[22..33], &effect_off());
                Completion::Bytes(32)
            });
            assert_eq!(out.counters.short, 1);
        }

        #[test]
        fn quiet_retry_requires_a_full_write() {
            for failure in [Completion::Failed, Completion::Bytes(47), Completion::Timeout] {
                let mut out = connection();
                let wanted = on(0x8000);
                let mut now = Instant::now();
                let mut reports = Vec::new();
                out.service(wanted, || now, |report, _| {
                    reports.push(report.to_vec());
                    failure
                });
                assert!(matches!(out.state, State::Uncertain { .. }));
                // Only the read wait expires. No input or new request.
                now += Duration::from_millis(out.wait_ms(now).into());
                out.service(wanted, || now, |report, _| {
                    reports.push(report.to_vec());
                    Completion::Bytes(report.len())
                });
                assert_eq!(reports.len(), 2);
                assert_eq!(reports[0], reports[1]);
                assert_eq!(&reports[1][45..48], &[10, 20, 30]);
                assert!(matches!(out.state, State::Acknowledged(sent) if sent == wanted));
                assert_eq!(out.counters.short, u64::from(matches!(failure, Completion::Bytes(_))));
                out.service(wanted, || now, |_, _| panic!("already acknowledged"));
            }
        }

        #[test]
        fn latest_request_supersedes_pending_output() {
            let mut out = connection();
            let now = Instant::now();
            out.service(on(0x1000), || now, |_, _| Completion::Failed);
            out.service(on(0x2000), || now, |_, _| panic!("backoff"));
            let due = now + Duration::from_millis(20);
            out.service(on(0x3000), || due, |report, _| {
                assert_eq!(report[4], 0x30);
                Completion::Bytes(report.len())
            });
            assert_eq!((out.counters.attempts, out.counters.superseded), (2, 2));
        }

        #[test]
        fn uncertain_on_forces_immediate_off_and_retries_it() {
            let mut out = connection();
            let now = Instant::now();
            let off = Effects::default();
            out.service(off, || now, |report, _| Completion::Bytes(report.len()));
            out.service(on(0x8000), || now, |_, _| Completion::Timeout);
            // Same as the last acknowledgement, before the ON retry is due.
            out.service(off, || now, |report, _| {
                assert_off(report);
                Completion::Bytes(0)
            });
            let due = now + Duration::from_millis(40);
            out.service(off, || due, |report, _| {
                assert_off(report);
                Completion::Bytes(report.len())
            });
            assert_eq!(out.counters.attempts, 4);
            assert_eq!(out.counters.uncertain_off_sent, 1);
        }

        #[test]
        fn uncertain_motor_off_precedes_audio_restore() {
            let mut out = connection();
            let now = Instant::now();
            let audio = Effects { haptics: true, ..Effects::default() };
            out.service(on(0x8000), || now, |_, _| Completion::Timeout);
            out.service(audio, || now, |report, _| {
                assert_off(report);
                Completion::Bytes(report.len())
            });
            out.service(audio, || now, |report, _| {
                assert_eq!(report[1] & 3, 0);
                Completion::Failed
            });
            let later = now + Duration::from_millis(20);
            out.service(audio, || later, |report, _| {
                assert_eq!(report[1] & 3, 0);
                Completion::Bytes(report.len())
            });
            assert!(matches!(out.state, State::Acknowledged(sent) if sent == audio));
            assert_eq!(out.counters.attempts, 4);
        }

        #[test]
        fn retries_back_off_from_completion_and_release_bypasses_slow_wait() {
            let mut out = connection();
            let start = Instant::now();
            let clock = Cell::new(start);
            let mut writes = Vec::new();
            for _ in 0..100 {
                out.service(on(0x8000), || clock.get(), |_, timeout| {
                    writes.push(clock.get().duration_since(start).as_millis());
                    clock.set(clock.get() + Duration::from_millis(timeout.into()));
                    Completion::Timeout
                });
                let wait = out.wait_ms(clock.get());
                assert!(wait > 0);
                clock.set(clock.get() + Duration::from_millis(wait.into()));
            }
            assert_eq!(writes, [0, 120, 180, 280, 460, 1480]);
            assert_eq!(out.counters.retries, 5);
            out.service(Effects::default(), || clock.get(), |report, timeout| {
                assert_off(report);
                assert_eq!(timeout, 100);
                Completion::Timeout
            });
            let due = clock.get() + Duration::from_millis(1000);
            out.service(Effects::default(), || due, |report, timeout| {
                assert_off(report);
                assert_eq!(timeout, 100);
                Completion::Bytes(report.len())
            });
            assert_eq!(out.counters.attempts, 8);
            assert_eq!(out.counters.uncertain_off_sent, 1);
        }

        #[test]
        fn uncertain_off_retries_slowly_until_full_write_or_disconnect() {
            for disconnect in [false, true] {
                let mut out = connection();
                let start = Instant::now();
                let at = |ms| start + Duration::from_millis(ms);
                let off = Effects::default();
                out.service(on(0x8000), || start, |_, _| Completion::Timeout);
                for ms in [0, 40, 120, 280, 1280, 2280] {
                    if ms > 0 {
                        assert_eq!(out.wait_ms(at(ms - 1)), 1);
                        out.service(off, || at(ms - 1), |_, _| panic!("early retry"));
                    }
                    let connected = out.service(off, || at(ms), |report, timeout| {
                        assert_off(report);
                        assert_eq!(timeout, if (1..1000).contains(&ms) { 20 } else { 100 });
                        match ms {
                            1280 => Completion::Bytes(report.len() - 1),
                            2280 if disconnect => Completion::Disconnected,
                            2280 => Completion::Bytes(report.len()),
                            _ => Completion::Failed,
                        }
                    });
                    assert_eq!(connected, ms != 2280 || !disconnect);
                }
                assert_eq!(out.counters.attempts, 7);
                assert_eq!(out.counters.uncertain_off_sent, u64::from(!disconnect));
                assert_eq!(out.service(off, || at(4300), |_, _| panic!("finished")), !disconnect);
            }
        }

        #[test]
        fn changing_on_keeps_backoff_and_gets_a_full_slow_attempt() {
            let mut out = connection();
            let start = Instant::now();
            let mut writes = Vec::new();
            for frame in 0..=130 {
                let ms = frame * 10;
                let wanted = on((frame as u16 + 1) << 8);
                out.service(wanted, || start + Duration::from_millis(ms), |report, timeout| {
                    writes.push((ms, timeout));
                    assert_eq!(report[4], frame as u8 + 1);
                    if ms == 1300 {
                        Completion::Bytes(report.len())
                    } else {
                        Completion::Failed
                    }
                });
            }
            assert_eq!(writes, [(0, 100), (20, 20), (60, 20), (140, 20), (300, 20), (1300, 100)]);
            out.service(on(0x9000), || start + Duration::from_secs(2), |report, timeout| {
                assert_eq!(timeout, 100);
                Completion::Bytes(report.len())
            });
            assert_eq!(out.counters.attempts, 7);
        }

        #[test]
        fn late_off_bypasses_slow_cooldown_once_per_failure_streak() {
            let mut out = connection();
            let start = Instant::now();
            let off = Effects::default();
            for base in [0_u64, 5000] {
                let at = |ms: u64| start + Duration::from_millis(base + ms);
                for ms in [0, 20, 60, 140, 300] {
                    out.service(on(0x8000), || at(ms), |_, _| Completion::Failed);
                }
                // A first OFF immediately after a slow timeout can cost
                // two full writes in one second. Repeated flips cannot.
                let clock = Cell::new(at(1300));
                for wanted in [on(0x8000), off] {
                    out.service(wanted, || clock.get(), |_, timeout| {
                        assert_eq!(timeout, 100);
                        clock.set(clock.get() + Duration::from_millis(timeout.into()));
                        Completion::Timeout
                    });
                }
                assert_eq!(clock.get(), at(1500));
                out.service(on(0x8000), || at(2500), |_, timeout| {
                    assert_eq!(timeout, 100);
                    Completion::Failed
                });
                out.service(off, || at(2501), |_, _| panic!("second bypass"));
                out.service(off, || at(3500), |report, timeout| {
                    assert_off(report);
                    assert_eq!(timeout, 100);
                    Completion::Bytes(report.len())
                });
                assert!(matches!(out.state, State::Acknowledged(sent) if sent == off));
            }
            assert_eq!(out.counters.attempts, 18);
        }

        #[test]
        fn fast_off_spends_the_bypass_but_slow_off_still_goes_out() {
            let mut out = connection();
            let start = Instant::now();
            let clock = Cell::new(start);
            let off = Effects::default();
            let active = on(0x8000);
            for (ms, wanted) in [(0, active), (100, off), (240, active), (340, active), (520, active)] {
                clock.set(start + Duration::from_millis(ms));
                out.service(wanted, || clock.get(), |_, timeout| {
                    clock.set(clock.get() + Duration::from_millis(timeout.into()));
                    Completion::Timeout
                });
            }
            assert_eq!(out.counters.attempts, 5);
            let requested = clock.get();
            assert_eq!(requested, start + Duration::from_millis(540));
            out.service(off, || requested, |_, _| panic!("second bypass"));
            clock.set(requested + Duration::from_secs(1));
            out.service(off, || clock.get(), |report, timeout| {
                assert_off(report);
                assert_eq!(timeout, 100);
                clock.set(clock.get() + Duration::from_millis(timeout.into()));
                Completion::Bytes(report.len())
            });
            assert!(matches!(out.state, State::Acknowledged(sent) if sent == off));
            assert_eq!(clock.get(), requested + Duration::from_millis(1100));
        }

        fn check_pulse_bound(wanted_at: impl Fn(u64) -> Effects, first_second: u32) -> Vec<(u64, u32)> {
            let mut out = connection();
            let start = Instant::now();
            let clock = Cell::new(start);
            let mut writes = Vec::new();
            for frame in 0..500 {
                let ms = frame * 16;
                let wanted = wanted_at(frame);
                let tick = start + Duration::from_millis(ms);
                if tick < clock.get() {
                    continue; // reader still blocked, sample the latest frame on return
                }
                clock.set(tick);
                out.service(wanted, || clock.get(), |report, timeout| {
                    if wanted.active_channels() == 0 {
                        assert_off(report);
                    }
                    writes.push((ms, timeout));
                    clock.set(tick + Duration::from_millis(timeout.into()));
                    Completion::Timeout
                });
            }
            assert!(writes.len() >= 11);
            // Count the entire timeout at its start, in rolling one-second windows.
            for &(from, _) in &writes {
                let blocked: u32 = writes.iter()
                    .filter(|&&(ms, _)| (from..from + 1000).contains(&ms))
                    .map(|&(_, timeout)| timeout)
                    .sum();
                if from == 0 {
                    assert_eq!(blocked, first_second);
                }
                assert!(blocked <= if from < 1000 { first_second } else { 100 }, "{from}: {blocked}");
            }
            writes
        }

        #[test]
        fn pulsing_every_frame_cannot_restart_fast_retries() {
            let writes = check_pulse_bound(|frame| {
                if frame % 2 == 0 { on(0x8000) } else { Effects::default() }
            }, 260);
            assert_eq!(&writes[..2], &[(0, 100), (112, 100)]);
        }

        #[test]
        fn trigger_pulses_and_channel_cycles_allow_only_one_extra_off() {
            let one = Effects { motors: (0x8000, 0), ..Effects::default() };
            let mut two = one;
            two.triggers.left = [0x21; 11];
            let three = on(0x8000);
            let four = Effects { motors: (0x8000, 0x8000), ..three };
            for cycle in [[three, one, three, one], [four, three, two, one]] {
                let writes = check_pulse_bound(|frame| {
                    // Save the first all-off for the slow phase.
                    if frame >= 32 && frame % 4 == 0 {
                        Effects::default()
                    } else {
                        cycle[frame as usize % 4]
                    }
                }, 280);
                assert_eq!(writes[5], (512, 100));
            }
        }

        #[test]
        fn dead_sink_keeps_getting_off_for_ten_seconds() {
            let mut out = connection();
            let start = Instant::now();
            let clock = Cell::new(start);
            out.service(on(0x8000), || start, |_, ms| {
                clock.set(start + Duration::from_millis(ms.into()));
                Completion::Timeout
            });
            let mut full = Vec::new();
            while clock.get() < start + Duration::from_secs(10) {
                out.service(Effects::default(), || clock.get(), |report, timeout| {
                    assert_off(report);
                    if timeout == 100 {
                        full.push(clock.get().duration_since(start).as_millis());
                    }
                    clock.set(clock.get() + Duration::from_millis(timeout.into()));
                    Completion::Timeout
                });
                clock.set(clock.get() + Duration::from_millis(out.wait_ms(clock.get()).into()));
            }
            assert_eq!(full, [100, 1540, 2640, 3740, 4840, 5940, 7040, 8140, 9240]);
        }

        #[test]
        fn slow_bluetooth_delivers_off_during_fast_retries() {
            let mut out = Output::new(Sony::DualSense, true, 547, true);
            let start = Instant::now();
            let clock = Cell::new(start);
            let mut sink = |report: &[u8], timeout: u32| {
                let latency = if report[6] != 0 { 120 } else { 60 };
                clock.set(clock.get() + Duration::from_millis(timeout.min(latency).into()));
                if latency > timeout {
                    return Completion::Timeout;
                }
                assert_eq!(&report[3..7], &[0x0F, 0, 0, 0]);
                assert_eq!((report[13], report[24]), (0x05, 0x05));
                Completion::Bytes(report.len())
            };
            out.service(on(0x8000), || clock.get(), &mut sink);
            assert!(matches!(out.state, State::Uncertain { .. }));
            let requested = clock.get();
            assert_eq!(requested, start + Duration::from_millis(100));
            let off = Effects::default();
            out.service(off, || clock.get(), &mut sink);
            assert!(matches!(out.state, State::Acknowledged(sent) if sent == off));
            assert_eq!(clock.get(), requested + Duration::from_millis(60));
        }

        #[test]
        fn slow_bluetooth_recovers_after_one_long_write() {
            let mut out = Output::new(Sony::DualSense, true, 547, true);
            let clock = Cell::new(Instant::now());
            let mut delivered = Vec::new();
            let mut budgets = Vec::new();
            let mut sink = |report: &[u8], timeout: u32| {
                let latency = if budgets.len() == 1 { 120 } else { 60 };
                budgets.push(timeout);
                clock.set(clock.get() + Duration::from_millis(timeout.min(latency).into()));
                if latency > timeout {
                    return Completion::Timeout;
                }
                assert_eq!(report.len(), 547);
                delivered.push(report[6]);
                Completion::Bytes(report.len())
            };
            out.service(on(0x1000), || clock.get(), &mut sink);
            out.service(on(0x2000), || clock.get(), &mut sink);
            for _ in 0..5 {
                let State::Uncertain { retry_at, .. } = out.state else { panic!("expected retry") };
                clock.set(retry_at);
                out.service(on(0x2000), || clock.get(), &mut sink);
            }
            assert!(matches!(out.state, State::Acknowledged(sent) if sent == on(0x2000)));
            out.service(on(0x3000), || clock.get(), &mut sink);
            assert_eq!(budgets, [100, 100, 20, 20, 20, 20, 100, 100]);
            assert_eq!(delivered, [0x10, 0x20, 0x30]);
        }

        #[test]
        fn healthy_connection_writes_only_changes_and_initial_trigger_clear() {
            let off = Effects::default();
            let low = Effects { motors: (0x1000, 0), ..off };
            let high = Effects { motors: (0x8000, 0), ..off };
            for hooks in [false, true] {
                let mut out = Output::new(Sony::DualSense, false, 48, hooks);
                let mut writes = Vec::new();
                for wanted in [off, off, low, low, high, high, off, off] {
                    out.service(wanted, Instant::now, |report, timeout| {
                        assert_eq!(timeout, 100);
                        if hooks && writes.is_empty() {
                            assert_off(report);
                        }
                        writes.push(report[4]);
                        Completion::Bytes(report.len())
                    });
                }
                assert_eq!(writes, &[0, 0x10, 0x80, 0][usize::from(!hooks)..]);
            }
        }

        #[test]
        fn swapping_motors_and_unsent_on_do_not_rearm_release_bypass() {
            let mut out = connection();
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let low = Effects { motors: (0x8000, 0), ..Effects::default() };
            let high = Effects { motors: (0, 0x8000), ..Effects::default() };
            let off = Effects::default();
            out.service(low, || start, |_, _| Completion::Failed);
            for ms in 1..20 {
                let wanted = if ms % 2 == 0 { low } else { high };
                out.service(wanted, || at(ms), |_, _| panic!("motor swap"));
            }
            out.service(high, || at(20), |report, _| {
                assert_eq!(&report[3..5], &[0x80, 0]);
                Completion::Failed
            });
            out.service(off, || at(21), |report, _| {
                assert_off(report);
                Completion::Failed
            });
            out.service(low, || at(22), |_, _| panic!("backoff"));
            out.service(off, || at(23), |_, _| panic!("unsent ON"));
            out.service(off, || at(101), |report, _| {
                assert_off(report);
                Completion::Bytes(report.len())
            });
            assert_eq!(out.counters.attempts, 4);
        }

        #[test]
        fn releasing_one_trigger_bypasses_backoff_but_is_not_all_off() {
            let mut out = connection();
            let now = Instant::now();
            let mut wanted = on(0x8000);
            out.service(wanted, || now, |_, _| Completion::Timeout);
            wanted.triggers.left = [0; 11];
            out.service(wanted, || now, |report, timeout| {
                assert_eq!((report[4], report[11], report[22]), (0x80, 0x26, 0x05));
                assert_eq!(timeout, 20);
                Completion::Bytes(report.len())
            });
            assert_eq!(out.counters.attempts, 2);
            assert_eq!(out.counters.uncertain_off_sent, 0);
        }

        #[test]
        fn disconnect_stops_retries_and_reconnect_starts_fresh() {
            let mut out = connection();
            let now = Instant::now();
            out.service(on(0x8000), || now, |_, _| Completion::Failed);
            let later = || now + Duration::from_secs(1);
            assert!(!out.service(on(0x8000), later, |_, _| Completion::Disconnected));
            assert!(!out.service(on(0x8000), later, |_, _| panic!("disconnected")));
            out.finish(false, later, |_| panic!(), |_, _| panic!("disconnected"));

            let mut next = connection();
            next.service(Effects::default(), later, |report, _| {
                assert_off(report);
                Completion::Bytes(report.len())
            });
            assert_eq!((next.counters.attempts, next.counters.retries), (1, 0));
        }

        #[test]
        fn shutdown_release_shares_one_deadline() {
            for (shutdown, spent, expected) in [
                (true, 0, vec![100, 90, 70]),
                (true, 80, vec![100, 10]),
                (true, 100, vec![100]),
                (false, 0, vec![100]),
            ] {
                let mut out = connection();
                out.service(on(0x8000), Instant::now, |_, _| Completion::Failed);
                let clock = Cell::new(Instant::now());
                let advance = |delay| clock.set(clock.get() + delay);
                let mut budgets = Vec::new();
                out.finish(shutdown, || clock.get(), advance, |report, ms| {
                    assert_off(report);
                    budgets.push(ms);
                    advance(Duration::from_millis(ms.min(spent).into()));
                    Completion::Failed
                });
                assert_eq!(budgets, expected);
            }
        }
    }
}

#[cfg(windows)]
mod host {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData,
        HidD_GetSerialNumberString, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_DEVICE_NOT_CONNECTED, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::output::{Completion, Effects, Output};
    use super::{
        CONNECTED_NOW, DONGLE, PadState, RELEASING, SONY, Sony, Triggers, clear_effects,
        configured_lightbar, dongle_empty, enabled, hooks_enabled, mac, parse, serial_mac,
        sync_active_hooks, triggers,
    };

    /// How often to look for newly connected pads.
    const SCAN: Duration = Duration::from_secs(2);

    /// A pad in full-report mode sends reports all the time (hundreds a
    /// second); this long without one and we ask it whether it is still
    /// there. Over Bluetooth Windows can keep the device after the pad is
    /// switched off or out of range, and a read then waits for ever.
    const QUIET_MS: u32 = 500;

    /// The longest the end of the game waits for the readers to release
    /// their pads.
    const RELEASE_WAIT: Duration = Duration::from_millis(250);

    struct Pad {
        /// This connection's: a pad that reconnects gets a new one.
        id: u64,
        /// The open HID handle (as `usize`), valid while the pad is listed:
        /// its reader closes it after taking the pad off the list.
        handle: usize,
        path: Vec<u16>,
        /// The pad's Bluetooth address, the same over USB and Bluetooth:
        /// one pad seen through both is opened once.
        mac: Option<[u8; 6]>,
        /// `None` until the first report, and while the pad is silent.
        state: Option<PadState>,
        /// The motor speeds (low, high) the title asked for last; the
        /// reader sends them when they change.
        rumble: (u16, u16),
        /// Set by the reader as it sends its last report (the release), so
        /// [`stop_rumble`] does not cancel that write.
        releasing: bool,
    }

    /// The open pads, in the order they were found.
    static PADS: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
    /// Told whenever a reader takes its pad off [`PADS`].
    static RELEASED: Condvar = Condvar::new();

    fn lock() -> std::sync::MutexGuard<'static, Vec<Pad>> {
        PADS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Paths found to be a pad already open over its other transport, with
    /// its address: not opened again on every scan (two feature reports
    /// and a log line each time) while that pad stays open.
    static TWINS: Mutex<Vec<(Vec<u16>, [u8; 6])>> = Mutex::new(Vec::new());

    /// The open pads' latest states with their connection ids, oldest
    /// connection first, without the pads that are silent or yet to report;
    /// the first call starts looking for them.
    pub(in super::super) fn pads() -> Vec<(u64, PadState)> {
        static STARTED: LazyLock<()> = LazyLock::new(|| {
            std::thread::spawn(|| {
                while !RELEASING.load(Ordering::Acquire) {
                    scan();
                    std::thread::sleep(SCAN);
                }
            });
        });
        LazyLock::force(&STARTED);
        lock()
            .iter()
            .filter_map(|pad| Some((pad.id, pad.state?)))
            .collect()
    }

    /// Asks pad `id` (a connection id from [`pads`]) to run its motors at
    /// these speeds; its reader samples them on input or a timer. A pad that
    /// went away is ignored.
    pub(in super::super) fn rumble(id: u64, low: u16, high: u16) {
        if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
            pad.rumble = (low, high);
        }
    }

    /// The game is ending: every open pad is sent still motors and both
    /// triggers released (a pad keeps the last effect it was sent until it
    /// is switched off), and no other report after that. Each reader sends
    /// it: its pending read is cancelled so it does at once. Waits at most
    /// [`RELEASE_WAIT`] for them; `false` when no pad was open. Safe to call
    /// more than once, and before any pad was looked for.
    pub(in super::super) fn stop_rumble() -> bool {
        RELEASING.store(true, Ordering::Release);
        CONNECTED_NOW.store(false, Ordering::Release);
        sync_active_hooks();
        clear_effects();
        let deadline = Instant::now() + RELEASE_WAIT;
        let mut pads = lock();
        if pads.is_empty() {
            return false;
        }
        let cancel = |pads: &mut Vec<Pad>| {
            for pad in pads.iter_mut() {
                pad.rumble = (0, 0);
                if !pad.releasing {
                    // SAFETY: the handle stays open while the pad is listed,
                    // and the list is locked. Cancels the reader's pending
                    // read (or rumble write), not its release.
                    unsafe { CancelIoEx(pad.handle as HANDLE, std::ptr::null()) };
                }
            }
        };
        cancel(&mut pads);
        while !pads.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, waited) = RELEASED
                .wait_timeout(pads, left.min(Duration::from_millis(50)))
                .unwrap_or_else(PoisonError::into_inner);
            pads = guard;
            if waited.timed_out() && !pads.is_empty() {
                // A reader that started a read just after the first cancel.
                cancel(&mut pads);
            }
        }
        true
    }

    /// Takes pad `id` off the list; with none left, the PS5-only hooks
    /// wait again.
    fn forget(id: u64) {
        let mut pads = lock();
        pads.retain(|pad| pad.id != id);
        CONNECTED_NOW.store(
            !pads.is_empty() && !RELEASING.load(Ordering::Acquire),
            Ordering::Release,
        );
        RELEASED.notify_all();
        drop(pads);
        sync_active_hooks();
        // The last pad gone: what the title last set is not sent to the
        // next one (effects are only read while a pad takes them).
        if !enabled() {
            clear_effects();
        }
    }

    /// Windows sizes each report buffer for its top-level HID collection.
    /// The calibration and pairing reports use the same feature buffer; an
    /// output report is written as long as `output`, 0 when the pad
    /// declares none (then it does not rumble).
    struct Reports {
        input: Vec<u8>,
        feature: Vec<u8>,
        output: usize,
    }

    impl Reports {
        fn for_device(handle: HANDLE) -> Option<Self> {
            let mut data = 0;
            // SAFETY: the device is open and the output is writable.
            if !unsafe { HidD_GetPreparsedData(handle, &mut data) } {
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            // SAFETY: `data` was obtained above and is released after its last use.
            let status = unsafe { HidP_GetCaps(data, &mut caps) };
            unsafe { HidD_FreePreparsedData(data) };
            if status != HIDP_STATUS_SUCCESS
                || caps.InputReportByteLength == 0
                || caps.FeatureReportByteLength == 0
            {
                return None;
            }
            Some(Self {
                input: vec![0; usize::from(caps.InputReportByteLength)],
                feature: vec![0; usize::from(caps.FeatureReportByteLength)],
                output: usize::from(caps.OutputReportByteLength),
            })
        }
    }

    /// Feature report `id` into `buffer` (its first byte), `false` when the
    /// pad did not answer. A round trip to the pad, so over Bluetooth it also
    /// tells whether the pad is still there.
    fn feature(handle: HANDLE, id: u8, buffer: &mut [u8]) -> bool {
        buffer.fill(0);
        buffer[0] = id;
        // SAFETY: the buffer is as long as we say.
        unsafe { HidD_GetFeature(handle, buffer.as_mut_ptr().cast(), buffer.len() as u32) }
    }

    /// Asks for the calibration report: it switches a pad on Bluetooth to
    /// full reports (DualSense 0x31, DualShock 4 0x11), again after it
    /// reconnected; over USB it changes nothing. `false` when the pad did
    /// not answer.
    fn full_reports(handle: HANDLE, pad: Sony, buffer: &mut [u8]) -> bool {
        feature(handle, pad.full_reports_feature(), buffer)
    }

    /// The pad's Bluetooth address, `None` when it does not tell: from its
    /// pairing report, or for a DualShock 4 on Bluetooth (no pairing report
    /// there) from the serial number Windows gives the device.
    fn address(handle: HANDLE, pad: Sony, bluetooth: bool, buffer: &mut [u8]) -> Option<[u8; 6]> {
        if pad == Sony::DualShock4 && bluetooth {
            let mut serial = [0u16; 128];
            // SAFETY: the buffer is as long as we say, in bytes.
            let ok = unsafe {
                HidD_GetSerialNumberString(
                    handle,
                    serial.as_mut_ptr().cast(),
                    size_of_val(&serial) as u32,
                )
            };
            let end = serial.iter().position(|&c| c == 0).unwrap_or(serial.len());
            return ok
                .then(|| serial_mac(&String::from_utf16_lossy(&serial[..end])))
                .flatten();
        }
        feature(handle, pad.pairing_feature(), buffer)
            .then(|| mac(buffer))
            .flatten()
    }

    fn write(handle: HANDLE, event: HANDLE, report: &[u8], timeout_ms: u32) -> Completion {
        let failed = |error| match error {
            ERROR_DEVICE_NOT_CONNECTED => Completion::Disconnected,
            WAIT_TIMEOUT => Completion::Timeout,
            _ => Completion::Failed,
        };
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = event;
        let operation = &raw mut overlapped;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way
        // out below waits for it to end first.
        let started = unsafe {
            WriteFile(
                handle,
                report.as_ptr(),
                report.len() as u32,
                std::ptr::null_mut(),
                operation,
            )
        };
        // SAFETY: plain query.
        if started == 0 {
            let error = unsafe { GetLastError() };
            if error != ERROR_IO_PENDING {
                return failed(error);
            }
        }
        // SAFETY: the write started above.
        if unsafe { GetOverlappedResultEx(handle, operation, &mut put, timeout_ms, 0) } != 0 {
            return Completion::Bytes(put as usize);
        }
        // SAFETY: capture the completion error before cancellation.
        let error = unsafe { GetLastError() };
        // SAFETY: cancel the write and wait for it to end, so nothing reads
        // the report once we return.
        unsafe {
            CancelIoEx(handle, operation);
            GetOverlappedResult(handle, operation, &mut put, 1);
        }
        failed(error)
    }

    /// Opens the pads not open yet, each with a reader thread.
    fn scan() {
        if RELEASING.load(Ordering::Acquire) {
            return;
        }
        let paths = hid_paths();
        {
            let pads = lock();
            // A twin whose pad went away is opened again: over USB, say,
            // after the Bluetooth link dropped with the cable still in.
            TWINS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(path, mac)| {
                    paths.contains(path) && pads.iter().any(|pad| pad.mac == Some(*mac))
                });
        }
        for path in paths {
            // Cheap filter before opening anything: Sony's vendor id is in
            // the path, as `vid_054c` (USB) or `vid&0002054c` (Bluetooth).
            let lower = String::from_utf16_lossy(&path).to_ascii_lowercase();
            if !lower.contains("054c") {
                continue;
            }
            if lock().iter().any(|pad| pad.path == path)
                || TWINS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|(twin, _)| *twin == path)
            {
                continue;
            }
            let Some((handle, mut reports, pad, dongle)) = open(&path) else {
                continue;
            };
            // The Bluetooth HID service in the path; reports longer than USB's
            // 64 bytes are Bluetooth's too.
            let bluetooth = lower.contains("{00001124-") || reports.input.len() > 64;
            let link = Link {
                pad,
                dongle,
                bluetooth,
            };
            let name = pad.name();
            // A paired pad that is switched off can still be listed over
            // Bluetooth, and the DualShock 4 adapter without a pad: it does
            // not answer.
            if !full_reports(handle, pad, &mut reports.feature) {
                tracing::debug!(path = %lower, pad = name, "PlayStation pad listed but not answering");
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            }
            let mac = address(handle, pad, bluetooth, &mut reports.feature);
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = {
                let mut pads = lock();
                let twin = mac.is_some() && pads.iter().any(|pad| pad.mac == mac);
                (!twin && !RELEASING.load(Ordering::Acquire)).then(|| {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    pads.push(Pad {
                        id,
                        handle: handle as usize,
                        path: path.clone(),
                        mac,
                        state: None,
                        rumble: (0, 0),
                        releasing: false,
                    });
                    CONNECTED_NOW.store(true, Ordering::Release);
                    id
                })
            };
            let Some(id) = id else {
                if RELEASING.load(Ordering::Acquire) {
                    // SAFETY: just opened, nothing else has it.
                    unsafe { CloseHandle(handle) };
                    return;
                }
                tracing::info!(path = %lower, pad = name, bluetooth, "PlayStation pad already open over the other transport");
                if let Some(mac) = mac {
                    TWINS
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((path, mac));
                }
                // SAFETY: just opened, nothing else has it.
                unsafe { CloseHandle(handle) };
                continue;
            };
            tracing::info!(path = %lower, pad = name, bluetooth, triggers = enabled(), "PlayStation pad connected");
            sync_active_hooks();
            if pad == Sony::DualSense {
                super::super::haptics::on_playstation_connected();
            }
            let raw = handle as usize;
            if let Err(error) = std::thread::Builder::new()
                .name("PlayStation pad reader".into())
                .spawn(move || read(raw as HANDLE, id, link, reports))
            {
                forget(id);
                // SAFETY: just opened, and no reader has it.
                unsafe { CloseHandle(handle) };
                tracing::warn!(%error, "could not start a PlayStation pad reader");
            }
        }
        // A pad listed at the start but asleep (paired over Bluetooth and
        // switched off) never opens: connected means open.
        // Under the list's lock, as [`forget`] stores it.
        let changed = {
            let pads = lock();
            let open = !pads.is_empty() && !RELEASING.load(Ordering::Acquire);
            CONNECTED_NOW.swap(open, Ordering::AcqRel) != open
        };
        if changed {
            sync_active_hooks();
        }
    }

    /// What a reader needs to know about its pad.
    #[derive(Clone, Copy)]
    struct Link {
        pad: Sony,
        /// The DualShock 4 adapter, which reports while no pad is paired.
        dongle: bool,
        bluetooth: bool,
    }

    /// A retry can now run with a read outstanding. Drain that read on
    /// every early exit, including a disconnect reported by the write.
    struct PendingRead {
        handle: HANDLE,
        overlapped: *mut OVERLAPPED,
        done: bool,
    }

    impl Drop for PendingRead {
        fn drop(&mut self) {
            if !self.done {
                let mut got = 0;
                // SAFETY: the guard drops before the stack OVERLAPPED,
                // input buffer, event or handle can be reused or freed.
                unsafe {
                    CancelIoEx(self.handle, self.overlapped);
                    GetOverlappedResult(self.handle, self.overlapped, &mut got, 1);
                }
            }
        }
    }

    /// All HID waits and output retries stay on this connection's reader.
    fn read(handle: HANDLE, id: u64, link: Link, mut reports: Reports) {
        let Link {
            pad: kind,
            dongle,
            bluetooth,
        } = link;
        // Publish input and sample the latest motors under one short lock.
        // On an output timer wake, leave the input state alone.
        let sample = |state: Option<Option<PadState>>| {
            let mut pads = lock();
            let pad = pads.iter_mut().find(|pad| pad.id == id)?;
            if let Some(state) = state {
                pad.state = state;
            }
            Some(pad.rumble)
        };
        // SAFETY: unnamed manual-reset events; no security attributes.
        let (event, wrote) = unsafe {
            (
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
            )
        };
        let can_write = reports.output > 0 && !wrote.is_null();
        let connect = || Output::new(kind, bluetooth, reports.output, hooks_enabled());
        let mut output = (can_write && !dongle).then(connect);
        let lightbar = configured_lightbar();
        let exiting = || RELEASING.load(Ordering::Acquire);
        let sink = |report: &[u8], ms| write(handle, wrote, report, ms);
        let service = |output: &mut Output, motors| {
            let wanted = Effects {
                motors,
                triggers: if kind == Sony::DualSense {
                    triggers()
                } else {
                    Triggers::default()
                },
                lightbar,
                haptics: kind == Sony::DualSense && super::super::haptics::playing(),
            };
            exiting() || output.service(wanted, Instant::now, sink)
        };
        let mut motors = (0, 0);
        let why = 'pad: loop {
            if event.is_null() {
                break 'pad "no event";
            }
            if let Some(out) = &mut output
                && !service(out, motors)
            {
                break 'pad "device disconnected";
            }
            if exiting() {
                break 'pad "exiting";
            }
            // SAFETY: plain data; only the event is set.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event;
            let operation = &raw mut overlapped;
            let mut got = 0;
            // SAFETY: the buffer and `overlapped` outlive the read: every way
            // out below waits for it to end first.
            let started = unsafe {
                ReadFile(
                    handle,
                    reports.input.as_mut_ptr(),
                    reports.input.len() as u32,
                    std::ptr::null_mut(),
                    operation,
                )
            };
            // SAFETY: plain query.
            if started == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break 'pad if exiting() { "exiting" } else { "read failed" };
            }
            let mut pending = PendingRead { handle, overlapped: operation, done: false };
            let quiet = Duration::from_millis(QUIET_MS.into());
            let mut probe = Instant::now() + quiet;
            loop {
                let now = Instant::now();
                let mut wait = probe.saturating_duration_since(now).as_millis().max(1) as u32;
                if let Some(out) = &output {
                    wait = wait.min(out.wait_ms(now));
                }
                // SAFETY: the read started above and the guard drains it on exit.
                let done = unsafe { GetOverlappedResultEx(handle, operation, &mut got, wait, 0) };
                if done != 0 {
                    pending.done = true;
                    if got == 0 {
                        break 'pad "read nothing";
                    }
                    break;
                }
                // SAFETY: plain query.
                if unsafe { GetLastError() } != WAIT_TIMEOUT {
                    break 'pad if exiting() { "exiting" } else { "read failed" };
                }
                if exiting() {
                    break 'pad "exiting";
                }
                if Instant::now() >= probe {
                    // Silent: whatever was held is no longer held. A pad
                    // can disappear without the pending read failing.
                    sample(Some(None));
                    if !full_reports(handle, kind, &mut reports.feature) {
                        break 'pad "not answering";
                    }
                    probe = Instant::now() + quiet;
                }
                if let Some(out) = &mut output {
                    let Some(latest) = sample(None) else {
                        break 'pad "removed";
                    };
                    if !service(out, latest) {
                        break 'pad "device disconnected";
                    }
                }
            }
            let report = &reports.input[..got as usize];
            if dongle && dongle_empty(report) {
                // The adapter survives the physical pad. Discard its
                // pending writes and motor mailbox across that boundary.
                output = None;
                if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
                    pad.state = None;
                    pad.rumble = (0, 0);
                }
                motors = (0, 0);
            } else {
                let state = parse(kind, report, bluetooth);
                if dongle && state.is_some() && can_write && output.is_none() {
                    output = Some(connect());
                    // A late request for the previous pad may have arrived
                    // while the adapter was empty. Publish and reset together.
                    if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
                        pad.rumble = (0, 0);
                        pad.state = state;
                    }
                    motors = (0, 0);
                } else {
                    let Some(latest) = sample(state.map(Some)) else {
                        break 'pad "removed";
                    };
                    motors = latest;
                }
            }
        };
        tracing::info!(
            why,
            pad = kind.name(),
            bluetooth,
            "PlayStation pad disconnected"
        );
        // Still motors and released triggers, for a pad that is still there
        // (the game is ending, or the pad stopped answering but is not
        // gone): it would keep rumbling, or its triggers stiff, until it is
        // switched off. A pad that is gone fails the write at once.
        // Nothing held from here on: the release write can take a while.
        if let Some(pad) = lock().iter_mut().find(|pad| pad.id == id) {
            pad.releasing = true;
            pad.state = None;
        }
        if let Some(output) = output {
            output.finish(exiting(), Instant::now, std::thread::sleep, sink);
        }
        forget(id);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            for event in [event, wrote] {
                if !event.is_null() {
                    CloseHandle(event);
                }
            }
            CloseHandle(handle);
        }
    }

    /// The pad at `path` opened for reading and writing, which pad it is and
    /// whether it is the DualShock 4 adapter; `None` when it is something
    /// else or cannot be opened.
    fn open(path: &[u16]) -> Option<(HANDLE, Reports, Sony, bool)> {
        let mut name = path.to_vec();
        name.push(0);
        // SAFETY: a terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>() as u32,
            ..Default::default()
        };
        // SAFETY: an open device and room for its attributes.
        let ours = unsafe { HidD_GetAttributes(handle, &mut attributes) }
            .then(|| Sony::of(attributes.VendorID, attributes.ProductID))
            .flatten();
        if let Some(pad) = ours
            && let Some(reports) = Reports::for_device(handle)
        {
            let dongle = attributes.VendorID == SONY && attributes.ProductID == DONGLE;
            return Some((handle, reports, pad, dongle));
        }
        // SAFETY: just opened.
        unsafe { CloseHandle(handle) };
        None
    }

    /// The device paths of the HID devices present, without terminators
    /// (also [`super::super::generic`]'s scan).
    pub(in super::super) fn hid_paths() -> Vec<Vec<u16>> {
        let mut paths = Vec::new();
        // SAFETY: plain queries into buffers we own; the list is destroyed
        // before returning.
        unsafe {
            let mut guid = std::mem::zeroed();
            HidD_GetHidGuid(&mut guid);
            let set = SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if set == INVALID_HANDLE_VALUE as isize {
                return paths;
            }
            for index in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..std::mem::zeroed()
                };
                if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface)
                    == 0
                {
                    break;
                }
                let mut size = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    std::ptr::null_mut(),
                    0,
                    &mut size,
                    std::ptr::null_mut(),
                );
                if size == 0 {
                    continue;
                }
                // u64s keep the detail's alignment.
                let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
                let detail = buffer
                    .as_mut_ptr()
                    .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &interface,
                    detail,
                    size,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    continue;
                }
                let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
                let room = (size as usize
                    - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath))
                    / 2;
                let wide = std::slice::from_raw_parts(start, room);
                let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
                paths.push(wide[..end].to_vec());
            }
            SetupDiDestroyDeviceInfoList(set);
        }
        paths
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_playstation_pad_is_found_by_its_device_path() {
        use super::{Sony, in_path};
        let usb = r"\\?\HID#VID_054C&PID_0CE6&MI_03#8&1a2b3c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let bluetooth = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&2b3c4d&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let edge = r"\\?\HID#VID_054C&PID_0DF2#7&aa&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let ds4 = r"\\?\HID#VID_054C&PID_09CC#7&bb&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let xbox = r"\\?\HID#VID_045E&PID_0B13&IG_00#7&cc&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let sony_other = r"\\?\HID#VID_054C&PID_1234#7&dd&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(usb), Some(Sony::DualSense));
        assert_eq!(in_path(bluetooth), Some(Sony::DualSense));
        assert_eq!(in_path(edge), Some(Sony::DualSense));
        assert_eq!(in_path(ds4), Some(Sony::DualShock4));
        assert_eq!(in_path(xbox), None);
        assert_eq!(in_path(sony_other), None);
        // Sony headphones share the vendor id: not a pad.
        let headphones = r"\\?\hid#{0000111e-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0d58#a&2&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        assert_eq!(in_path(headphones), None);
        assert_eq!(in_path("no ids here"), None);
    }

    use super::*;

    #[test]
    fn automatic_input_prefers_the_remapper_in_any_slot_and_falls_back_to_hid() {
        let physical = PadState {
            buttons: A,
            ..PadState::default()
        };
        let remapped = PadState {
            buttons: Y,
            ..PadState::default()
        };
        let mut assigned = [None; super::super::PADS];
        let none = [None; super::super::PADS];
        let xinput = [None, None, Some(remapped), None];

        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(1, physical)])[0],
            Some(physical)
        );
        assert_eq!(
            slots(Mode::Auto, xinput, &mut assigned, || panic!(
                "HID not needed"
            )),
            xinput
        );
        assert_eq!(
            slots(Mode::Off, none, &mut assigned, || panic!("HID disabled")),
            none
        );
        assert_eq!(
            slots(Mode::Auto, none, &mut assigned, || vec![(2, physical)])[0],
            Some(physical)
        );
    }

    #[test]
    fn a_surviving_hid_pad_keeps_its_slot_through_disconnect_and_reconnect() {
        let a = PadState {
            buttons: A,
            ..PadState::default()
        };
        let b = PadState {
            buttons: B,
            ..PadState::default()
        };
        let x = PadState {
            buttons: X,
            ..PadState::default()
        };
        let xinput = [None, Some(x), None, None];
        let mut assigned = [None; super::super::PADS];
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(7, a), (8, b)]),
            [Some(a), Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b)]),
            [None, Some(x), Some(b), None]
        );
        assert_eq!(
            slots(Mode::Both, xinput, &mut assigned, || vec![(8, b), (9, a)]),
            [Some(a), Some(x), Some(b), None]
        );
    }

    #[test]
    fn the_pairing_report_holds_the_address() {
        let mut pairing = [0u8; 20];
        pairing[0] = 0x09;
        pairing[1..7].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(mac(&pairing), Some([1, 2, 3, 4, 5, 6]));
        // a pad that answered with nothing cannot be told apart
        assert_eq!(mac(&[0x09; 1]), None);
        assert_eq!(mac(&[0x09, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn a_usb_report_reads_as_a_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[0, 255, 128, 128]); // left stick: left, down
        report[5] = 255; // L2
        report[8] = 0x20 | 2; // cross, D-pad right
        report[9] = 0x20 | 0x01; // options, L1
        let pad = parse(Sony::DualSense, &report, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT | MENU | LEFT_SHOULDER);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.left_trigger),
            (-1.0, -1.0, 1.0)
        );
        assert!(pad.right_x.abs() < 0.01 && pad.right_y.abs() < 0.01);
    }

    #[test]
    fn bluetooth_reports_read_one_byte_further_in() {
        let mut report = [0u8; 78];
        report[0] = 0x31;
        report[2..6].copy_from_slice(&[128, 0, 255, 128]); // left up, right right
        report[7] = 255; // R2
        report[9] = 0x80 | 8; // triangle, D-pad centred
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, Y);
        assert_eq!(
            (pad.left_y, pad.right_x, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        // the same bytes over USB are not a pad report
        assert_eq!(parse(Sony::DualSense, &report, false), None);
    }

    #[test]
    fn the_short_bluetooth_report_reads_too() {
        let mut report = [0u8; 78];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128; 4]);
        report[5] = 0x40 | 4; // circle, D-pad down
        report[7] = 0x02; // touchpad click
        report[8] = 128; // L2 halfway
        let pad = parse(Sony::DualSense, &report, true).unwrap();
        assert_eq!(pad.buttons, B | DOWN | VIEW);
        assert!((pad.left_trigger - 0.5).abs() < 0.01);
    }

    // Ported from VIscosity's hid.rs tests (commit d8db7a0), adapted to
    // this reader: sticks centre at 127.5 here, so 128 reads as nearly 0.

    /// A DualSense USB report: sticks, triggers, counter, three button
    /// bytes, the rest zero.
    fn dualsense_usb(sticks: [u8; 4], triggers: [u8; 2], buttons: [u8; 3]) -> Vec<u8> {
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1..5].copy_from_slice(&sticks);
        r[5..7].copy_from_slice(&triggers);
        r[8..11].copy_from_slice(&buttons);
        r
    }

    fn at_rest(v: f32) -> bool {
        v.abs() < 0.01
    }

    #[test]
    fn a_dualsense_on_usb_reads_as_a_console_pad() {
        // Cross, R1, Options, D-pad down-left; left stick fully up and
        // left, right stick at rest, L2 full.
        let r = dualsense_usb([0, 0, 128, 128], [255, 0], [0x20 | 5, 0x02 | 0x20, 0]);
        let pad = parse(Sony::DualSense, &r, false).unwrap();
        assert_eq!(pad.buttons, A | RIGHT_SHOULDER | MENU | DOWN | LEFT);
        assert_eq!((pad.left_x, pad.left_y), (-1.0, 1.0));
        assert!(at_rest(pad.right_x) && at_rest(pad.right_y));
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn a_dualsense_on_bluetooth_reads_in_both_report_forms() {
        // The full report: the USB layout one byte later.
        let usb = dualsense_usb([255, 255, 0, 255], [0, 128], [0x80 | 8, 0x40, 0x02]);
        let mut full = vec![0x31, 0x00];
        full.extend(&usb[1..]);
        full.resize(78, 0);
        let pad = parse(Sony::DualSense, &full, true).unwrap();
        assert_eq!(pad, parse(Sony::DualSense, &usb, false).unwrap());
        assert_eq!(pad.buttons, Y | LEFT_STICK | VIEW);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.right_x, pad.right_y),
            (1.0, -1.0, -1.0, -1.0)
        );
        // The short report before the full ones are asked for: buttons
        // before triggers.
        let short = [0x01, 128, 128, 128, 128, 0x10, 0x01, 0, 0, 255];
        let pad = parse(Sony::DualSense, &short, true).unwrap();
        assert_eq!(pad.buttons, X | UP | LEFT_SHOULDER);
        assert_eq!(pad.right_trigger, 1.0);
    }

    #[test]
    fn a_dualshock_4_reads_on_usb_and_bluetooth() {
        let mut usb = vec![0u8; 64];
        usb[0] = 0x01;
        usb[1..5].copy_from_slice(&[128, 128, 255, 0]);
        usb[5] = 0x40 | 2; // circle, D-pad right
        usb[6] = 0x10 | 0x80; // share, R3
        usb[7] = 0x02; // touchpad click
        usb[8] = 0;
        usb[9] = 255;
        let pad = parse(Sony::DualShock4, &usb, false).unwrap();
        assert_eq!(pad.buttons, B | RIGHT | VIEW | RIGHT_STICK);
        assert_eq!(
            (pad.right_x, pad.right_y, pad.right_trigger),
            (1.0, 1.0, 1.0)
        );
        assert!(at_rest(pad.left_x) && at_rest(pad.left_y) && pad.left_trigger == 0.0);
        // The same 0x01 report on Bluetooth, before the full ones: the 10
        // bytes the pad sends then.
        assert_eq!(parse(Sony::DualShock4, &usb[..10], true), Some(pad));
        // The full Bluetooth report: two bytes further in.
        let mut bt = vec![0x11, 0xC0, 0x00];
        bt.extend(&usb[1..]);
        bt.resize(547, 0);
        assert_eq!(parse(Sony::DualShock4, &bt, true), Some(pad));
        // Reports that are not input state, or too short.
        assert_eq!(parse(Sony::DualShock4, &[0x05, 0, 0], false), None);
        assert_eq!(parse(Sony::DualShock4, &usb[..9], false), None);
        assert_eq!(parse(Sony::DualSense, &[], false), None);
        // A DualShock 4 report is not a DualSense's, nor the other way.
        assert_eq!(parse(Sony::DualSense, &bt, true), None);
        assert_eq!(parse(Sony::DualShock4, &[0x31; 78], true), None);
    }

    #[test]
    fn the_adapter_without_a_pad_reads_as_no_pad() {
        let mut report = [0u8; 64];
        report[0] = 0x01;
        assert!(!dongle_empty(&report));
        report[31] = 0x04;
        assert!(dongle_empty(&report));
        // only the 64-byte USB report says so
        assert!(!dongle_empty(&report[..32]));
    }

    #[test]
    fn a_bluetooth_serial_number_holds_the_address_last_byte_first() {
        let pairing = Some([0x56, 0x34, 0x12, 0xEF, 0xCD, 0xAB]);
        assert_eq!(serial_mac("abcdef123456"), pairing);
        assert_eq!(serial_mac("AB:CD:EF:12:34:56"), pairing);
        assert_eq!(serial_mac("ab-cd-ef-12-34-56"), pairing);
        assert_eq!(serial_mac("000000000000"), None);
        assert_eq!(serial_mac("abcdef12345"), None);
        assert_eq!(serial_mac("abcdef1234567"), None);
        assert_eq!(serial_mac("Wireless Controller"), None);
        assert_eq!(serial_mac(""), None);
    }

    #[test]
    fn the_crc_is_ieee_crc_32() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
    }

    #[test]
    fn rumble_reports_put_the_motors_where_sony_reads_them() {
        let r = rumble_report(Sony::DualSense, false, 48, 0xFF00, 0x8000, Triggers::default());
        assert_eq!(r.len(), 48);
        assert_eq!(&r[..5], &[0x02, 0x03, 0x00, 0x80, 0xFF]);
        let r = rumble_report(Sony::DualShock4, false, 32, 0x1000, 0x2000, Triggers::default());
        assert_eq!(r.len(), 32);
        assert_eq!(&r[..6], &[0x05, 0x01, 0x00, 0x00, 0x20, 0x10]);
        // Over Bluetooth the CRC ends the 78-byte report however long the
        // write is.
        for pad in [Sony::DualSense, Sony::DualShock4] {
            for length in [78, 547] {
                let r = rumble_report(pad, true, length, 0xFFFF, 0, Triggers::default());
                assert_eq!(r.len(), length);
                let crc = crc32(&[&[0xA2], &r[..74]]);
                assert_eq!(&r[74..78], &crc.to_le_bytes());
                assert!(r[78..].iter().all(|&b| b == 0));
            }
        }
        let r = rumble_report(Sony::DualSense, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..7], &[0x31, 0x00, 0x10, 0x03, 0x00, 0x00, 0xFF]);
        let r = rumble_report(Sony::DualShock4, true, 547, 0xFFFF, 0, Triggers::default());
        assert_eq!(&r[..8], &[0x11, 0xC0, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF]);
    }

    #[test]
    fn dualsense_reports_carry_trigger_effects() {
        let triggers = Triggers {
            right: [0x06, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
            left: [0x03, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
        };
        let r = rumble_report(Sony::DualSense, false, 48, 0, 0, triggers);
        assert_eq!(r[1], 0x03 | 0x04 | 0x08);
        assert_eq!(&r[11..22], &triggers.right);
        assert_eq!(&r[22..33], &triggers.left);

        // Bluetooth moves the shared part three bytes in, so the effects do
        // too.
        let r = rumble_report(Sony::DualSense, true, 547, 0, 0, triggers);
        assert_eq!(r[3], 0x03 | 0x04 | 0x08);
        assert_eq!(&r[13..24], &triggers.right);
        assert_eq!(&r[24..35], &triggers.left);

        // The DualShock 4 has no adaptive triggers; only the motors.
        let r = rumble_report(Sony::DualShock4, false, 32, 0, 0, triggers);
        assert_eq!(r[1], 0x01);
        assert!(r[2..].iter().all(|&b| b == 0));
    }

    /// The effects of the next test: the reference's weapon (2 to 6, full)
    /// and vibration (from zone 4, full, 30 Hz) bytes.
    fn sample_triggers() -> Triggers {
        Triggers {
            right: super::super::ps5_trigger::encode(
                super::super::ps5_trigger::Effect::Vibration {
                    position: 4,
                    amplitude: 8,
                    frequency: 30,
                },
            ),
            left: super::super::ps5_trigger::encode(super::super::ps5_trigger::Effect::Weapon {
                start: 2,
                end: 6,
                strength: 8,
            }),
        }
    }

    /// Whole reports, byte for byte, as Linux's `hid-playstation` lays
    /// them out and the reference writes them; the Bluetooth CRC computed
    /// apart from this code (zlib's CRC-32 over 0xA2 and bytes 0 to 73).
    #[test]
    fn whole_reports_over_usb_and_bluetooth() {
        let vibration = [0x26, 0xF0, 0x03, 0x00, 0xF0, 0xFF, 0x3F, 0, 0, 30, 0];
        let weapon = [0x25, 0x44, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(sample_triggers().right, vibration);
        assert_eq!(sample_triggers().left, weapon);

        // USB: report 0x02, 48 bytes (the pad's output report length).
        let usb = rumble_report(
            Sony::DualSense,
            false,
            48,
            0xFF00,
            0x8000,
            sample_triggers(),
        );
        let mut want = [0u8; 48];
        want[..5].copy_from_slice(&[0x02, 0x0F, 0x00, 0x80, 0xFF]);
        want[11..22].copy_from_slice(&vibration);
        want[22..33].copy_from_slice(&weapon);
        assert_eq!(usb, want);

        // Bluetooth: report 0x31, sequence 0, tag 0x10, the same part three
        // bytes in, CRC-32 at 74..78; padded to Windows' 547-byte write.
        let bt = rumble_report(
            Sony::DualSense,
            true,
            547,
            0xFF00,
            0x8000,
            sample_triggers(),
        );
        let mut want = [0u8; 78];
        want[..7].copy_from_slice(&[0x31, 0x00, 0x10, 0x0F, 0x00, 0x80, 0xFF]);
        want[13..24].copy_from_slice(&vibration);
        want[24..35].copy_from_slice(&weapon);
        want[74..78].copy_from_slice(&0x212B_F676u32.to_le_bytes());
        assert_eq!(bt.len(), 547);
        assert_eq!(bt[..78], want);
        assert!(bt[78..].iter().all(|&b| b == 0));

        // A DualShock 4 over Bluetooth: report 0x11, its motors only.
        let ds4 = rumble_report(
            Sony::DualShock4,
            true,
            78,
            0x1000,
            0x2000,
            sample_triggers(),
        );
        let mut want = [0u8; 78];
        want[..8].copy_from_slice(&[0x11, 0xC0, 0x00, 0x01, 0x00, 0x00, 0x20, 0x10]);
        want[74..78].copy_from_slice(&0x48A6_A1CBu32.to_le_bytes());
        assert_eq!(ds4, want);
    }

    /// What the pad is sent as the game ends or a pad goes: still motors
    /// and both triggers off (mode 0x05).
    #[test]
    fn the_release_stops_the_motors_and_frees_both_triggers() {
        let off = Triggers {
            left: effect_off(),
            right: effect_off(),
        };
        let usb = rumble_report(Sony::DualSense, false, 48, 0, 0, off);
        assert_eq!(&usb[..5], &[0x02, 0x0F, 0x00, 0x00, 0x00]);
        assert_eq!(usb[11], 0x05);
        assert_eq!(usb[22], 0x05);
        let bt = rumble_report(Sony::DualSense, true, 78, 0, 0, off);
        assert_eq!((bt[3], bt[13], bt[24]), (0x0F, 0x05, 0x05));
        let crc = crc32(&[&[0xA2], &bt[..74]]);
        assert_eq!(&bt[74..78], &crc.to_le_bytes());
    }

    /// With the pad's audio haptics playing, the motor bits (rumble
    /// emulation, which turns them off) go out only while a motor runs.
    #[test]
    fn motor_bits_leave_audio_haptics_alone_while_the_motors_are_still() {
        let off = Triggers {
            left: effect_off(),
            right: effect_off(),
        };
        let still = rumble_report_with_lightbar(Sony::DualSense, false, 48, 0, 0, off, None, true);
        assert_eq!(&still[..5], &[0x02, 0x0C, 0x00, 0x00, 0x00]);
        let running =
            rumble_report_with_lightbar(Sony::DualSense, false, 48, 0, 0x8000, off, None, true);
        assert_eq!(&running[..5], &[0x02, 0x0F, 0x00, 0x80, 0x00]);
        let bt = rumble_report_with_lightbar(Sony::DualSense, true, 78, 0, 0, off, None, true);
        assert_eq!(bt[3], 0x0C);
        assert_eq!(&bt[74..78], &crc32(&[&[0xA2], &bt[..74]]).to_le_bytes());
        // A DualShock 4 has no audio haptics: its motor bit stays.
        let ds4 = rumble_report_with_lightbar(Sony::DualShock4, false, 32, 0, 0, off, None, true);
        assert_eq!(ds4[1], 0x01);
    }

    #[test]
    fn an_effect_on_one_trigger_leaves_the_other_to_its_level() {
        let level = vibration_for(0.5, false);
        let effect = sample_triggers().left;
        let merged = per_trigger(
            Triggers {
                left: effect,
                right: [0; 11],
            },
            Triggers {
                left: level,
                right: level,
            },
        );
        assert_eq!(merged.left, effect);
        assert_eq!(merged.right, level);
    }

    #[test]
    fn the_trigger_switch_reads_as_documented() {
        assert_eq!(parse_trigger_setting(None), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some(" ")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("auto")), TriggerSetting::Auto);
        assert_eq!(parse_trigger_setting(Some("0 ")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("OFF")), TriggerSetting::Off);
        assert_eq!(parse_trigger_setting(Some("1")), TriggerSetting::On);
        assert_eq!(parse_trigger_setting(Some("2")), TriggerSetting::Test);
        assert_eq!(parse_trigger_setting(Some("3")), TriggerSetting::Demo);
    }

    #[test]
    fn a_trigger_level_too_small_for_any_force_is_no_effect() {
        // 0.05 rounds to force 0: every zone on at force 0 would be held
        // as strength 1, so nothing is sent instead.
        assert_eq!(vibration_for(0.05, false), [0; 11]);
        assert_eq!(vibration_for(0.05, true), [0; 11]);
        assert_eq!(vibration_for(f32::NAN, false), [0; 11]);
        assert_eq!(vibration_for(1.0, true)[0], 0x21);
    }

    #[test]
    fn trigger_levels_use_the_vibration_form_and_release_cleanly() {
        let eff = vibration(1.0);
        assert_eq!(eff[0], 0x26);
        assert_eq!(&eff[1..3], &[0xFF, 0x03]);
        assert_eq!(&eff[3..7], &[0xFF, 0xFF, 0xFF, 0x3F]);
        assert_eq!(eff[9], 80);
        assert_eq!(vibration(0.0), [0u8; 11]);

        let active = Triggers {
            left: eff,
            right: [0u8; 11],
        };
        let released = resolve_trigger_transition(active, Triggers::default());
        assert_eq!(released.left, effect_off());
        assert_eq!(released.right, [0u8; 11]);
    }

    #[test]
    fn title_presets_encode_multi_position_and_lightbar() {
        let pistol = title_presets::resistance([1, 1, 1, 1, 1, 1, 1, 1, 2, 1]);
        assert_eq!(pistol[0], 0x21);
        assert_eq!(&pistol[1..3], &[0xFF, 0x03]);
        // Zone 8 has strength 2 (encoded 1), others have strength 1 (encoded 0).
        let packed = u32::from_le_bytes(pistol[3..7].try_into().unwrap());
        assert_eq!((packed >> (3 * 8)) & 0x7, 1);
        assert_eq!((packed >> (3 * 7)) & 0x7, 0);

        let brake = title_presets::resistance(title_presets::VEH_BRAKE_HEAVY);
        assert_eq!(brake[0], 0x21);
        // Zones 0..=2 disabled (0), zones 3..=9 enabled -> 0b11_1111_1000 = 0x03F8.
        assert_eq!(&brake[1..3], &[0xF8, 0x03]);

        let usb = rumble_report_with_lightbar(
            Sony::DualSense,
            false,
            48,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_MAGENTA),
            false,
        );
        assert_eq!(usb[2] & 0x04, 0x04);
        assert_eq!(&usb[45..48], &[0xF3, 0x30, 0xD9]);

        let bt = rumble_report_with_lightbar(
            Sony::DualSense,
            true,
            547,
            0,
            0,
            Triggers::default(),
            Some(title_presets::LIGHTBAR_RED),
            false,
        );
        assert_eq!(bt[4] & 0x04, 0x04);
        assert_eq!(&bt[47..50], &[0xFF, 0x00, 0x00]);
    }

    #[test]
    fn sony_pads_are_known_by_vendor_and_product() {
        assert_eq!(Sony::of(0x054C, 0x0CE6), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x0DF2), Some(Sony::DualSense));
        assert_eq!(Sony::of(0x054C, 0x05C4), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x09CC), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0BA0), Some(Sony::DualShock4));
        assert_eq!(Sony::of(0x054C, 0x0268), None); // DualShock 3
        assert_eq!(Sony::of(0x045E, 0x0B12), None);
    }

    /// With a pad connected: sends the fixed test effect (feedback on the
    /// right trigger, a weapon stop on the left) for a few seconds. A pad that
    /// takes it is easy to tell from one that does not.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p vicity-hle connected_playstation_triggers -- --ignored --nocapture"]
    fn connected_playstation_triggers() {
        use std::time::{Duration, Instant};
        // `test_mode` is read once, and nothing else has asked yet.
        // SAFETY: this test runs by itself; no other thread reads the environment.
        unsafe { std::env::set_var("VICITY_DS_TRIGGERS", "2") };
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        eprintln!("sending the fixed trigger effect for 8 seconds");
        std::thread::sleep(Duration::from_secs(8));
    }

    /// With a pad connected: rumbles each PlayStation pad for a second, then
    /// prints every change of state for `VICITY_PAD_SECONDS` (default 20).
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a pad: cargo test -p vicity-hle connected_playstation_pads -- --ignored --nocapture"]
    fn connected_playstation_pads() {
        use std::time::{Duration, Instant};
        let found = Instant::now();
        while pads().is_empty() && found.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let ids: Vec<u64> = pads().iter().map(|&(id, _)| id).collect();
        eprintln!("PlayStation pads: {ids:?}");
        for &id in &ids {
            rumble(id, 0xFFFF, 0x8000);
        }
        std::thread::sleep(Duration::from_secs(1));
        for &id in &ids {
            rumble(id, 0, 0);
        }
        let seconds = std::env::var("VICITY_PAD_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(20);
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut last = Vec::new();
        while Instant::now() < end {
            let now = pads();
            if now != last {
                for (id, pad) in &now {
                    eprintln!(
                        "pad {id}: buttons {:#06x} lt {:.2} rt {:.2} left ({:.2}, {:.2}) right ({:.2}, {:.2})",
                        pad.buttons,
                        pad.left_trigger,
                        pad.right_trigger,
                        pad.left_x,
                        pad.left_y,
                        pad.right_x,
                        pad.right_y
                    );
                }
                last = now;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
