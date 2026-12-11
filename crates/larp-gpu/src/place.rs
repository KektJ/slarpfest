//! The Atlas's shared place service (ported from the Atlas Package, C12):
//! where the player is, in which cell, whether in a vehicle, and the point
//! ahead a vehicle will be at. One source for every part that works by
//! place: the pipeline chunk loader (`pipeline::chunks`), the mid-layer's
//! texture budget (`crate::texplaces`), the texture links
//! (`crate::texlinks`) and the texture atlas (`crate::texatlas`).
//!
//! The position comes from the title's own script natives (the app's
//! per-frame script tick, `apps/larp` `coop_natives`), handed here with
//! [`set_player`] once a frame. The place thread (`pipeline::chunks`) takes
//! it about four times a second and [`publish`]es it: this module keeps the
//! smoothed velocity, the point ahead ([`lead_of`]), the cell and a
//! **generation** that changes whenever the player's cell, the vehicle flag
//! or the lead's cell changes: users that cache work by place (the budget's
//! drop order) redo it only then.
//!
//! Cells are the chunks' cells: 25 m x 25 m horizontally, 8 m high.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A cell's horizontal side, m.
pub(crate) const CELL_XY: f32 = 25.0;
/// A cell's height, m.
pub(crate) const CELL_Z: f32 = 8.0;

/// A cell of the world: x, y (25 m), z (8 m).
pub(crate) type Cell = (i32, i32, i32);

/// The cell `p` lies in.
pub(crate) fn cell_of(p: [f32; 3]) -> Cell {
    (
        (p[0] / CELL_XY).floor() as i32,
        (p[1] / CELL_XY).floor() as i32,
        (p[2] / CELL_Z).floor() as i32,
    )
}

/// The horizontal cell (x, y) `p` lies in.
#[cfg(test)]
pub(crate) fn cell_xy(p: [f32; 3]) -> (i32, i32) {
    (
        (p[0] / CELL_XY).floor() as i32,
        (p[1] / CELL_XY).floor() as i32,
    )
}

/// Horizontal distance from the middle of cell (x, y) to `p`, m.
pub(crate) fn to_cell(c: (i32, i32), p: [f32; 2]) -> f32 {
    let mx = c.0 as f32 * CELL_XY + CELL_XY / 2.0;
    let my = c.1 as f32 * CELL_XY + CELL_XY / 2.0;
    (mx - p[0]).hypot(my - p[1])
}

/// The keep range, m: what is within it is "here" for every part (the
/// chunks' drop range, the textures' near ring).
pub(crate) fn keep_m(car: bool) -> f32 {
    if car { 400.0 } else { 300.0 }
}

/// Seconds of travel the point ahead looks.
const LEAD_S: f32 = 6.0;
/// The farthest the point ahead goes, m.
const LEAD_MAX: f32 = 250.0;
/// A position the script tick has not renewed for this long is no position
/// (the title paused its scripts, or left its world).
const STALE: Duration = Duration::from_secs(3);

/// Where the player is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Now {
    pub pos: [f32; 3],
    pub car: bool,
    /// The point ahead, from the player (m), none on foot or slow.
    pub lead: Option<[f32; 2]>,
    pub cell: Cell,
    pub lead_cell: Option<Cell>,
}

impl Now {
    /// The point ahead in world coordinates.
    pub fn ahead(&self) -> Option<[f32; 2]> {
        self.lead.map(|l| [self.pos[0] + l[0], self.pos[1] + l[1]])
    }
}

struct State {
    now: Option<Now>,
    vel: [f32; 2],
    vel_at: Option<([f32; 3], Instant)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    now: None,
    vel: [0.0; 2],
    vel_at: None,
});
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Lock-free cache of the current horizontal cell `(x, y)` packed into 64
/// bits; `u64::MAX` = none (C30).
static CELL_XY_PACKED: AtomicU64 = AtomicU64::new(u64::MAX);

/// The latest position the script tick read, and when ([`set_player`]).
static LATEST: Mutex<Option<([f32; 3], bool, Instant)>> = Mutex::new(None);

/// A switch that is on unless set to `0`, `off` or `false`.
pub(crate) fn default_on(v: Option<&str>) -> bool {
    !matches!(v.map(str::trim), Some("0" | "off" | "false"))
}

/// `LARP_CHUNKS_ATLAS`: whether the Atlas tables are used, and whether
/// alone (without the learned library). Unset or `only`: alone; `1`: with
/// the library; `0`, `off` or `false`: not used.
pub(crate) fn atlas_mode(v: Option<&str>) -> (bool, bool) {
    match v.map(str::trim) {
        Some("0" | "off" | "false") => (false, false),
        Some("1" | "on" | "true") => (true, false),
        _ => (true, true),
    }
}

/// Whether a part that works by place is on: the app then reads the
/// player's position for it each frame ([`set_player`]) and starts the
/// place thread (`crate::pipeline::chunks_start`).
pub fn wanted() -> bool {
    crate::pipeline::chunks_wanted()
        || crate::texplaces::on()
        || crate::texlinks::on()
        || crate::texatlas::on()
}

/// A position the title could hold: finite, inside the map's bounds, and
/// not the origin (a world not loaded yet).
fn sane(p: [f32; 3]) -> bool {
    p.iter().all(|v| v.is_finite() && v.abs() < 50_000.0) && p.iter().any(|v| *v != 0.0)
}

/// The player's position and whether they are in a vehicle, as the title's
/// scripts see it this frame; none where there is no player (the menu, a
/// load). Called by the app's script tick, once a frame.
pub fn set_player(got: Option<([f32; 3], bool)>) {
    let sane = got.filter(|(p, _)| sane(*p));
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) =
        sane.map(|(p, car)| (p, car, Instant::now()));
}

/// The camera's position in the world, read by the app from the title's
/// frame record ([`set_camera_source`]): where the player's position comes
/// from when the script tick gives none.
static CAMERA: OnceLock<fn() -> Option<[f32; 3]>> = OnceLock::new();

/// Gives the place service the camera's position, the fallback for when
/// the script tick ([`set_player`]) hands over no position. Call before
/// the title runs.
pub fn set_camera_source(source: fn() -> Option<[f32; 3]>) {
    let _ = CAMERA.set(source);
}

/// Speeds (m/s, horizontal, over at least [`CAR_WINDOW`]) at which the
/// camera fallback takes the player to be in a vehicle, and back on foot.
/// The camera orbits a few metres from the player, so a quick turn of it is
/// below the first; a sprint on foot is about 7 m/s.
const CAR_FROM: f32 = 10.0;
const FOOT_BELOW: f32 = 4.0;
const CAR_WINDOW: Duration = Duration::from_secs(1);

/// The camera fallback's state: the sample its speed is measured from and
/// whether it takes the player to be in a vehicle.
struct CameraGuess {
    from: Option<([f32; 3], Instant)>,
    car: bool,
}

static CAMERA_GUESS: Mutex<CameraGuess> = Mutex::new(CameraGuess { from: None, car: false });

/// Where the latest position came from, for the place thread's report:
/// positions taken from the script tick and from the camera.
static FROM_TICK: AtomicU64 = AtomicU64::new(0);
static FROM_CAMERA: AtomicU64 = AtomicU64::new(0);

/// The vehicle flag for a camera at `p` at `t`, moving on from `g`.
fn guess_car(g: &mut CameraGuess, p: [f32; 3], t: Instant) -> bool {
    match g.from {
        Some((q, at)) if t.duration_since(at) >= CAR_WINDOW => {
            let dt = t.duration_since(at).as_secs_f32();
            let speed = (p[0] - q[0]).hypot(p[1] - q[1]) / dt;
            // A jump (a load, a cut): no speed from it.
            if speed <= 120.0 {
                if speed >= CAR_FROM {
                    g.car = true;
                } else if speed < FOOT_BELOW {
                    g.car = false;
                }
            }
            g.from = Some((p, t));
        }
        None => g.from = Some((p, t)),
        _ => {}
    }
    g.car
}

/// The latest position [`set_player`] handed over, unless it is stale;
/// failing that, the camera's ([`set_camera_source`]), with the vehicle
/// flag guessed from its speed.
pub(crate) fn latest() -> Option<([f32; 3], bool)> {
    let latest = *LATEST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, car, _)) = latest.filter(|&(_, _, at)| at.elapsed() < STALE) {
        FROM_TICK.fetch_add(1, Relaxed);
        return Some((p, car));
    }
    let p = CAMERA.get().and_then(|read| read()).filter(|p| sane(*p));
    let mut g = CAMERA_GUESS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(p) = p else {
        g.from = None;
        return None;
    };
    let car = guess_car(&mut g, p, Instant::now());
    if FROM_CAMERA.fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            x = format_args!("{:.1}", p[0]),
            y = format_args!("{:.1}", p[1]),
            z = format_args!("{:.1}", p[2]),
            "place: the player's position from the camera (the script tick gave none)"
        );
    }
    Some((p, car))
}

/// How many positions came from the script tick and from the camera.
pub(crate) fn sources() -> (u64, u64) {
    (FROM_TICK.load(Relaxed), FROM_CAMERA.load(Relaxed))
}

/// Whether the point ahead is on (`LARP_CHUNKS_LEAD=0` turns it off).
fn lead_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_CHUNKS_LEAD").map_or(true, |v| v.trim() != "0"))
}

/// Where a vehicle will be in [`LEAD_S`] seconds at `vel` (m/s), from the
/// player. None on foot, below 5 m/s, and with `LARP_CHUNKS_LEAD=0`.
fn lead_of(car: bool, vel: [f32; 2]) -> Option<[f32; 2]> {
    lead_with(lead_on(), car, vel)
}

fn lead_with(on: bool, car: bool, vel: [f32; 2]) -> Option<[f32; 2]> {
    let speed = vel[0].hypot(vel[1]);
    if !on || !car || speed < 5.0 {
        return None;
    }
    let len = (speed * LEAD_S).min(LEAD_MAX);
    Some([vel[0] / speed * len, vel[1] / speed * len])
}

/// The position just taken (none: not readable, menu, loading), on the
/// place thread.
pub(crate) fn publish(got: Option<([f32; 3], bool)>) {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((p, car)) = got else {
        if s.now.take().is_some() {
            GENERATION.fetch_add(1, Relaxed);
        }
        CELL_XY_PACKED.store(u64::MAX, Relaxed);
        s.vel_at = None;
        return;
    };
    let t = Instant::now();
    match s.vel_at {
        Some((q, at)) if t.duration_since(at).as_millis() >= 500 => {
            let dt = t.duration_since(at).as_secs_f32();
            let v = [(p[0] - q[0]) / dt, (p[1] - q[1]) / dt];
            // A jump (a load, a teleport): no heading from it.
            s.vel = if v[0].hypot(v[1]) > 120.0 {
                [0.0; 2]
            } else {
                [s.vel[0] * 0.5 + v[0] * 0.5, s.vel[1] * 0.5 + v[1] * 0.5]
            };
            s.vel_at = Some((p, t));
        }
        None => s.vel_at = Some((p, t)),
        _ => {}
    }
    let lead = lead_of(car, s.vel);
    let now = Now {
        pos: p,
        car,
        lead,
        cell: cell_of(p),
        lead_cell: lead.map(|l| cell_of([p[0] + l[0], p[1] + l[1], p[2]])),
    };
    let moved = s
        .now
        .is_none_or(|o| o.cell != now.cell || o.car != now.car || o.lead_cell != now.lead_cell);
    CELL_XY_PACKED.store(
        ((now.cell.0 as u32 as u64) << 32) | (now.cell.1 as u32 as u64),
        Relaxed,
    );
    s.now = Some(now);
    if moved {
        GENERATION.fetch_add(1, Relaxed);
    }
}

/// Where the player is now (none before a position was read, or at the menu).
pub(crate) fn now() -> Option<Now> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).now
}

/// The player's position and whether in a vehicle.
pub(crate) fn player() -> Option<([f32; 3], bool)> {
    now().map(|n| (n.pos, n.car))
}

/// Changes whenever the player's cell, the vehicle flag or the lead's cell does.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Relaxed)
}

/// Current horizontal cell `(x, y)` without taking a lock (`None` at the
/// menu or unknown; C30).
pub(crate) fn cell_xy_fast() -> Option<(i32, i32)> {
    let packed = CELL_XY_PACKED.load(Relaxed);
    (packed != u64::MAX).then_some((
        (packed >> 32) as u32 as i32,
        (packed & 0xFFFF_FFFF) as u32 as i32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_and_distances() {
        assert_eq!(cell_of([-1.0, 26.0, 9.0]), (-1, 1, 1));
        assert_eq!(cell_xy([-1.0, 26.0, 9.0]), (-1, 1));
        assert!((to_cell((0, 0), [12.5, 12.5])).abs() < 1e-4);
        let n = Now {
            pos: [0.0, 0.0, 0.0],
            car: true,
            lead: Some([1000.0, 0.0]),
            cell: (0, 0, 0),
            lead_cell: None,
        };
        // The point ahead lies in the cell 40 to the east.
        assert!(to_cell((40, 0), n.ahead().unwrap()) < 20.0);
    }

    #[test]
    fn camera_guesses_a_vehicle_by_speed() {
        let t0 = Instant::now();
        let at = |s: f32| t0 + Duration::from_secs_f32(s);
        let mut g = CameraGuess { from: None, car: false };
        assert!(!guess_car(&mut g, [0.0, 0.0, 0.0], at(0.0)));
        // A quick orbit of the camera: 6 m in a second, still on foot.
        assert!(!guess_car(&mut g, [6.0, 0.0, 0.0], at(1.0)));
        // Under the window: no new measurement.
        assert!(!guess_car(&mut g, [60.0, 0.0, 0.0], at(1.5)));
        // 20 m/s over the window: a vehicle.
        assert!(guess_car(&mut g, [26.0, 0.0, 0.0], at(2.0)));
        // Slowing to 6 m/s keeps it (between the two thresholds).
        assert!(guess_car(&mut g, [32.0, 0.0, 0.0], at(3.0)));
        // A jump of a kilometre (a load) is no speed: unchanged.
        assert!(guess_car(&mut g, [1032.0, 0.0, 0.0], at(4.0)));
        // Standing: on foot again.
        assert!(!guess_car(&mut g, [1033.0, 0.0, 0.0], at(5.0)));
    }

    #[test]
    fn switches_default_on() {
        assert!(default_on(None));
        assert!(default_on(Some("1")));
        assert!(!default_on(Some(" 0 ")));
        assert!(!default_on(Some("off")));
        assert_eq!(atlas_mode(None), (true, true));
        assert_eq!(atlas_mode(Some("only")), (true, true));
        assert_eq!(atlas_mode(Some("1")), (true, false));
        assert_eq!(atlas_mode(Some("0")), (false, false));
    }

    #[test]
    fn sane_positions() {
        assert!(sane([10.0, -20.0, 3.0]));
        assert!(!sane([0.0, 0.0, 0.0]));
        assert!(!sane([f32::NAN, 1.0, 1.0]));
        assert!(!sane([60_000.0, 1.0, 1.0]));
    }

    #[test]
    fn lead_needs_a_vehicle_and_speed() {
        assert!(lead_with(true, false, [20.0, 0.0]).is_none());
        assert!(lead_with(true, true, [2.0, 0.0]).is_none());
        assert!(lead_with(false, true, [100.0, 0.0]).is_none());
        let l = lead_with(true, true, [100.0, 0.0]).unwrap();
        assert!((l[0] - LEAD_MAX).abs() < 1e-3);
    }
}
