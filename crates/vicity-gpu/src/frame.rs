//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

/// Opt-in skip of `std::thread::sleep(Duration::ZERO)` in [`wait`]
/// (`VICITY_FRAME_SKIP_ZERO_SLEEP=1`, off by default).
/// When the last frame began, for even pacing ([`even_pacing`]).
static LAST_BEGIN: Mutex<Option<Instant>> = Mutex::new(None);

/// `VICITY_EVEN_PACING=1`: frames begin at least one interval apart, never
/// sooner to catch up (see [`wait`]). Off unless set; the launcher sets it
/// with frame generation. Ported from a fork of this layer (GPL-3.0-or-later).
fn even_pacing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICITY_EVEN_PACING").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)");
        }
        on
    })
}

fn skip_zero_sleep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = matches!(
            std::env::var("VICITY_FRAME_SKIP_ZERO_SLEEP").ok().as_deref().map(str::trim),
            Some("1" | "on" | "ON" | "true" | "TRUE")
        );
        if on {
            tracing::info!("frame wait: skipping zero-duration sleeps (VICITY_FRAME_SKIP_ZERO_SLEEP)");
        }
        on
    })
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
    /// The interval asked for (the title's, under the player's cap): `interval` is it or frame generation's cap
    /// ([`follow`]).
    asked: Duration,
}

/// The clock's interval is frame generation's cap ([`crate::fgrate::cap`]), longer than the one asked for.
static HELD: AtomicBool = AtomicBool::new(false);

/// The title's frames are held to the display's refresh for frame generation now.
pub(crate) fn held_for_frame_generation() -> bool {
    HELD.load(Ordering::Relaxed)
}

/// The interval for `asked` under frame generation's cap `cap`: the cap where it is longer by more than a 500th
/// (a title's 33,333 us under 2/60 s, a cap of 30 under 59.94 Hz's 29.97 are not held: one picture in many seconds).
fn under_cap(asked: Duration, cap: Option<Duration>) -> Duration {
    match cap {
        Some(cap) if cap.as_nanos() * 500 > asked.as_nanos() * 501 => cap,
        _ => asked,
    }
}

/// The last tick handed out for any event kind: a clock started anew goes on after it.
fn last_tick() -> u64 {
    LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0)
}

/// A long shader preload can otherwise run the input-locked menu at several
/// hundred frames a second alongside the compiler workers. Leave startup alone
/// and release this limit as soon as the menu accepts input (after a warm start's
/// early end of the hold, `VICITY_WARM_NO_HOLD=1`, once the queue is empty:
/// `crate::pipeline::menu_limited`). Keep the requested
/// interval intact so an uncapped game goes back to it on the very next tick.
fn menu_interval(asked: Duration, loading: bool, frame: u64) -> Duration {
    if loading && frame >= 240 { asked.max(SIXTIETH) } else { asked }
}

/// When the compilation hold or display cap changes, start a new clock after
/// the last tick handed out, as at a new interval of the title's.
fn follow(c: &mut Clock) {
    let menu = menu_interval(c.asked, crate::pipeline::menu_limited(), current());
    let interval = under_cap(menu, crate::fgrate::cap());
    let held = interval > menu;
    if held != HELD.load(Ordering::Relaxed) {
        HELD.store(held, Ordering::Relaxed);
    }
    if interval == c.interval {
        return;
    }
    tracing::info!(
        asked = ?c.asked,
        ?interval,
        held,
        compiling = menu > c.asked,
        "frame interval: compilation menu or frame generation cap changed"
    );
    *c = Clock { start: Instant::now(), interval, first: last_tick(), asked: c.asked };
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let _phone = crate::phonetail::hook(crate::phonetail::Site::FrameSetInterval);
    let asked = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    // The title makes its interval a whole fraction of the display (60 / 40 rounds to 1: a 40 cap ran at 60, only
    // 30 worked). The cap asked for (VICITY_FRAME_RATE) is the frame's interval ([`under_player_cap`]).
    let capped = under_player_cap(asked, cap_interval());
    // Frame generation's cap for the display's refresh on top ([`follow`]).
    let menu = menu_interval(capped, crate::pipeline::menu_limited(), current());
    let interval = under_cap(menu, crate::fgrate::cap());
    HELD.store(interval > menu, Ordering::Relaxed);
    tracing::info!(?asked, ?interval, "frame interval: asked by the title");
    // A new interval starts from now, after the last tick handed out.
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first: last_tick(),
        asked: capped,
    });
    S_OK
}

/// The shortest frame interval when uncapped (1000 a second).
const UNCAPPED: Duration = Duration::from_millis(1);

/// The cap the player picked (`VICITY_FRAME_RATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cap {
    /// None set: the title's own interval.
    None,
    /// 0: no cap at all.
    Uncapped,
    /// 1 to 1000 a second: the frame's interval.
    Rate(Duration),
}

/// The interval for the title's `asked` under the player's `cap`, before frame generation's ([`under_cap`]). The
/// display reported to the title is 60 Hz (`dxgi::display_hz`), so the title's fastest is a sixtieth (its own cap of
/// 120 rounded to the display): a faster cap (75, 90, 120) gives it way (taking the longer of the two held them all
/// at 60), while a slower interval the title asks for itself (30) stays. Uncapped: frames may begin a millisecond
/// apart, as fast as the PC runs (the title's 1/60 would still hold them to 60). Ported from Jaxe v2026.12.10.1; unlike
/// there, Uncapped also keeps a slower interval the title asks for itself, as a cap does: its menus and videos ask
/// for a flat 33.3 ms (`vicity_loader::frame_rate`), which a millisecond would spin through.
fn under_player_cap(asked: Duration, cap: Cap) -> Duration {
    match cap {
        Cap::None => asked,
        Cap::Uncapped if asked <= SIXTIETH => UNCAPPED,
        Cap::Uncapped => asked,
        Cap::Rate(cap) if asked <= SIXTIETH => cap,
        Cap::Rate(cap) => asked.max(cap),
    }
}

/// The cap the player picked (`VICITY_FRAME_RATE`: 1 to 1000 a second, 0 uncapped).
fn cap_interval() -> Cap {
    static CAP: OnceLock<Cap> = OnceLock::new();
    *CAP.get_or_init(|| cap_from(std::env::var("VICITY_FRAME_RATE").ok().as_deref()))
}

fn cap_from(v: Option<&str>) -> Cap {
    match v.and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(0) => Cap::Uncapped,
        Some(r @ 1..=1000) => Cap::Rate(Duration::from_secs_f64(1.0 / f64::from(r))),
        _ => Cap::None,
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;

    #[test]
    fn only_the_locked_menu_is_limited_after_startup() {
        assert_eq!(menu_interval(UNCAPPED, true, 239), UNCAPPED);
        assert_eq!(menu_interval(UNCAPPED, true, 240), SIXTIETH);
        assert_eq!(menu_interval(UNCAPPED, false, 241), UNCAPPED);
        let slow = Duration::from_millis(40);
        assert_eq!(menu_interval(slow, true, 500), slow);
        let fg = crate::fgrate::cap_for(60_000, 2);
        assert_eq!(under_cap(menu_interval(UNCAPPED, true, 500), fg), fg.unwrap());
    }

    #[test]
    fn cap_is_the_shortest_frame() {
        assert_eq!(cap_from(None), Cap::None);
        assert_eq!(cap_from(Some("0")), Cap::Uncapped);
        assert_eq!(cap_from(Some(" 0 ")), Cap::Uncapped);
        assert_eq!(cap_from(Some("x")), Cap::None);
        assert_eq!(cap_from(Some("1001")), Cap::None);
        assert_eq!(cap_from(Some("-1")), Cap::None);
        let Cap::Rate(forty) = cap_from(Some("40")) else { panic!() };
        assert_eq!(forty, Duration::from_millis(25));
        // 40 over the title's 60 interval: 25 ms; 30 keeps the title's 33.3 ms.
        assert_eq!(under_player_cap(SIXTIETH, Cap::Rate(forty)), forty);
        let Cap::Rate(thirty) = cap_from(Some("30")) else { panic!() };
        assert!(thirty.as_micros() == 33_333 && under_player_cap(Duration::from_micros(33_333), Cap::Rate(thirty)) == thirty);
    }

    /// The interval a cap gives with the title at its fastest (a sixtieth, or 0: none set) and at its own 30, and
    /// what frame generation's cap for the display's refresh makes of it.
    #[test]
    fn caps_above_sixty_and_uncapped_pass_the_titles_sixtieth() {
        let rate = |v: &str| under_player_cap(SIXTIETH, cap_from(Some(v)));
        let us = |d: Duration| d.as_micros();
        // No cap: the title's own.
        assert_eq!(under_player_cap(SIXTIETH, Cap::None), SIXTIETH);
        assert_eq!(us(rate("30")), 33_333);
        assert_eq!(rate("60"), Duration::from_secs_f64(1.0 / 60.0));
        assert_eq!(us(rate("75")), 13_333);
        assert_eq!(us(rate("120")), 8_333);
        assert_eq!(rate("0"), UNCAPPED);
        // An interval the title asks for itself that is slower than a sixtieth (its 30) is kept under a faster cap,
        // and lengthened by a slower one.
        let thirtieth = Duration::from_micros(33_333);
        assert_eq!(under_player_cap(thirtieth, cap_from(Some("120"))), thirtieth);
        assert_eq!(under_player_cap(thirtieth, cap_from(Some("20"))), Duration::from_millis(50));
        assert_eq!(under_player_cap(thirtieth, Cap::None), thirtieth);
        // Uncapped keeps the title's own slower interval too (its menus' and videos' 33.3 ms), as 120 does.
        assert_eq!(under_player_cap(thirtieth, Cap::Uncapped), thirtieth);
        assert_eq!(under_player_cap(Duration::ZERO, Cap::Uncapped), UNCAPPED);

        // Frame generation 2x on a 60 Hz display: every cap faster than 30 is held to 30, uncapped too; 30 is not
        // held (it already fits).
        let fg60 = crate::fgrate::cap_for(60_000, 2);
        for v in ["60", "75", "120", "0"] {
            assert_eq!(under_cap(rate(v), fg60), fg60.unwrap(), "cap {v} under 2x at 60 Hz");
        }
        assert_eq!(under_cap(rate("30"), fg60), rate("30"));
        // 2x on 144 Hz (72): 60 is not held, 75, 120 and uncapped are held to 72; 3x on 240 Hz (80): 120 held to 80.
        let fg144 = crate::fgrate::cap_for(144_000, 2);
        assert_eq!(under_cap(rate("60"), fg144), rate("60"));
        for v in ["75", "120", "0"] {
            assert_eq!(under_cap(rate(v), fg144), fg144.unwrap(), "cap {v} under 2x at 144 Hz");
        }
        let fg240 = crate::fgrate::cap_for(240_000, 3);
        assert_eq!(under_cap(rate("120"), fg240), fg240.unwrap());
        assert_eq!(us(fg240.unwrap()), 12_500);
        // Without frame generation's cap (off, nothing generated, refresh not known) each cap stands as it is.
        for v in ["30", "60", "75", "120", "0"] {
            assert_eq!(under_cap(rate(v), None), rate(v));
        }
    }

    #[test]
    fn frame_generation_cap_only_lengthens() {
        let sixtieth = Duration::from_micros(16_667);
        // 2x on 60 Hz: the title's 60 is held to 30.
        let cap = crate::fgrate::cap_for(60_000, 2);
        assert_eq!(under_cap(sixtieth, cap), cap.unwrap());
        // A player's cap of 20 is longer than the display needs: kept.
        let twentieth = Duration::from_millis(50);
        assert_eq!(under_cap(twentieth, cap), twentieth);
        // No cap (off, nothing generated, refresh not known): the interval asked for.
        assert_eq!(under_cap(sixtieth, None), sixtieth);
        // 2x on 144 Hz: 72, so a title at 60 is not held.
        assert_eq!(under_cap(sixtieth, crate::fgrate::cap_for(144_000, 2)), sixtieth);
        // A thirtieth under 2x at 60 Hz or 59.94 Hz: not held for a difference of a microsecond or a 1000th.
        let thirtieth = Duration::from_micros(33_333);
        assert_eq!(under_cap(thirtieth, crate::fgrate::cap_for(60_000, 2)), thirtieth);
        assert_eq!(under_cap(thirtieth, crate::fgrate::cap_for(59_941, 2)), thirtieth);
    }
}

/// The clock's interval now (a sixtieth before the title set one), frame generation's cap followed.
fn clock_interval() -> Duration {
    let mut clock = clock();
    match clock.as_mut() {
        Some(c) => {
            follow(c);
            c.interval
        }
        None => SIXTIETH,
    }
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    let _phone = crate::phonetail::hook(crate::phonetail::Site::FrameSchedule);
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: SIXTIETH,
        first: 0,
        asked: SIXTIETH,
    });
    follow(c);
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let _phone = crate::phonetail::hook(crate::phonetail::Site::FrameWait);
    vicity_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < clock_interval() {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    let even = origin && even_pacing() && limit >= clock_interval();
    if even {
        // Even pacing: a frame begins one interval after the last one began,
        // or at once if it is late, but never sooner. On the grid a late frame
        // is followed by one begun at once to catch up, which frame
        // generation shows as a judder.
        let begun = *LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        wait = begun.map_or(Duration::ZERO, |b| (b + clock_interval()).saturating_duration_since(now));
    } else if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    // Opt-in skip of `Sleep(0)` yields when a wait duration is already zero
    // (late frames and zero-timeout origin polls).
    let skip_zero = skip_zero_sleep();
    let hr = if wait > limit {
        if !skip_zero || !limit.is_zero() {
            std::thread::sleep(limit);
        }
        TIMEOUT
    } else {
        if !skip_zero || !wait.is_zero() {
            std::thread::sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if even {
            // Kept on the even schedule when on time, moved to now when late.
            let now = Instant::now();
            let mut begun = LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
            let target = begun.map_or(now, |b| b + clock_interval());
            *begun = Some(if now.saturating_duration_since(target) < Duration::from_millis(2) { target } else { now });
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        vicity_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    let _phone = crate::phonetail::hook(crate::phonetail::Site::FrameStatistics);
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}
