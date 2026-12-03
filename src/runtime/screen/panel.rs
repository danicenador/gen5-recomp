//! The bottom screen raised over the top one in single-screen mode, and
//! the stylus the right stick moves on it.

use crate::nds::gpu2d::{HEIGHT, WIDTH};
use std::time::{Duration, Instant};

/// How long the bottom screen takes to rise, or to drop when moved manually.
const PANEL_TIME: Duration = Duration::from_millis(180);
/// Smart mode dismisses the screen three times as fast.
const SMART_DROP_TIME: Duration = Duration::from_millis(60);

/// The bottom screen in single-screen mode: down out of sight, or raised
/// over the top screen, and how far along it is in between.
#[derive(Clone, Copy, Debug)]
pub(super) struct Panel {
    /// Where it is heading: up or down.
    pub(super) up: bool,
    /// How far up it is, from 0 (out of sight) to 1 (raised), in time:
    /// it moves by `duration` per unit.
    travel: f32,
    /// Time for a full traversal in the current direction.
    duration: Duration,
    /// When `travel` was last brought up to date.
    at: Instant,
}

impl Panel {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            up: false,
            travel: 0.0,
            duration: PANEL_TIME,
            at: now,
        }
    }

    /// Move it on to `now`.
    pub(super) fn advance(&mut self, now: Instant) {
        let step =
            now.saturating_duration_since(self.at).as_secs_f32() / self.duration.as_secs_f32();
        self.at = now;
        self.travel = if self.up {
            (self.travel + step).min(1.0)
        } else {
            (self.travel - step).max(0.0)
        };
    }

    /// Send it the other way, from wherever it is.
    pub(super) fn toggle(&mut self, now: Instant) {
        self.advance(now);
        self.up = !self.up;
        self.duration = PANEL_TIME;
    }

    pub(super) fn follow_scene(&mut self, up: bool, now: Instant) {
        self.advance(now);
        self.up = up;
        self.duration = if up { PANEL_TIME } else { SMART_DROP_TIME };
    }

    /// How much of it shows, from 0 to 1. It eases out as it rises and in as
    /// it drops, and turning back midway carries on from where it is.
    pub(super) fn raised(&self) -> f32 {
        1.0 - (1.0 - self.travel).powi(3)
    }

    /// The stylus only reaches it once it has fully risen.
    pub(super) fn touchable(&self) -> bool {
        self.up && self.travel >= 1.0
    }
}

/// How fast the stick moves the stylus at full lean, in DS pixels a second.
const CURSOR_SPEED: f32 = 320.0;
/// How far the stick must lean before the stylus moves.
const CURSOR_DEAD_ZONE: f32 = 0.2;
/// How long the stylus stays in sight after the stick last moved it.
const CURSOR_LINGER: Duration = Duration::from_secs(3);

/// The stylus the right stick moves over the raised bottom screen and
/// touches with when pressed in.
#[derive(Clone, Copy, Debug)]
pub(super) struct PadCursor {
    pub(super) sensitivity: f32,
    /// Where it points, in DS pixels.
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) touching: bool,
    /// Until when it is in sight.
    shown_until: Option<Instant>,
    /// When it was last moved on.
    at: Instant,
}

impl PadCursor {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            sensitivity: 1.0,
            x: WIDTH as f32 / 2.0,
            y: HEIGHT as f32 / 2.0,
            touching: false,
            shown_until: None,
            at: now,
        }
    }

    /// Move it on to `now` with the stick (x right, y up) and stick button
    /// as they are. It only moves and touches on a raised bottom screen
    /// (`active`).
    pub(super) fn update(&mut self, now: Instant, stick: (f32, f32), pressed: bool, active: bool) {
        let elapsed = now
            .saturating_duration_since(self.at)
            .as_secs_f32()
            .min(0.1);
        self.at = now;
        if !active {
            self.touching = false;
            self.shown_until = None;
            return;
        }
        let lean = stick.0.hypot(stick.1);
        if lean > CURSOR_DEAD_ZONE {
            // Gentle near the middle for aiming, fast at the edge.
            let speed = CURSOR_SPEED
                * self.sensitivity
                * ((lean - CURSOR_DEAD_ZONE) / (1.0 - CURSOR_DEAD_ZONE))
                    .min(1.0)
                    .powi(2);
            let step = speed * elapsed / lean;
            self.x = (self.x + stick.0 * step).clamp(0.0, WIDTH as f32 - 0.01);
            self.y = (self.y - stick.1 * step).clamp(0.0, HEIGHT as f32 - 0.01);
        }
        self.touching = pressed;
        if lean > CURSOR_DEAD_ZONE || pressed {
            self.shown_until = Some(now + CURSOR_LINGER);
        }
    }

    pub(super) fn shown(&self, now: Instant) -> bool {
        self.shown_until.is_some_and(|until| now < until)
    }

    /// The DS touch-screen point it is on.
    pub(super) fn point(&self) -> (u8, u8) {
        (self.x as u8, self.y as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_screen_rises_eases_and_turns_back() {
        let start = Instant::now();
        let mut panel = Panel::new(start);
        panel.advance(start + PANEL_TIME);
        assert_eq!(panel.raised(), 0.0);
        panel.toggle(start + PANEL_TIME);
        // Halfway through in time, it has risen most of the way.
        panel.advance(start + PANEL_TIME + PANEL_TIME / 2);
        assert!((panel.raised() - 0.875).abs() < 1e-4, "{}", panel.raised());
        assert!(!panel.touchable());
        // Turning back carries on from where it is, without a jump.
        let before = panel.raised();
        panel.toggle(start + PANEL_TIME + PANEL_TIME / 2);
        assert_eq!(panel.raised(), before);
        panel.advance(start + 3 * PANEL_TIME);
        assert_eq!(panel.raised(), 0.0);
        // All the way up, and only then, the stylus reaches it.
        panel.toggle(start + 3 * PANEL_TIME);
        panel.advance(start + 5 * PANEL_TIME);
        assert_eq!(panel.raised(), 1.0);
        assert!(panel.touchable());
        // Dropping lets go at once.
        panel.toggle(start + 5 * PANEL_TIME);
        assert!(!panel.touchable());
    }

    #[test]
    fn smart_bottom_screen_drops_three_times_faster_and_reverses_smoothly() {
        let start = Instant::now();
        let mut panel = Panel::new(start);
        panel.follow_scene(true, start);
        panel.advance(start + PANEL_TIME);
        assert!(panel.touchable());

        let drop = start + PANEL_TIME;
        panel.follow_scene(false, drop);
        assert!(!panel.touchable());
        panel.advance(drop + SMART_DROP_TIME / 2);
        assert!((panel.travel - 0.5).abs() < 1e-4);
        let before = panel.raised();
        panel.toggle(drop + SMART_DROP_TIME / 2);
        assert_eq!(panel.raised(), before);
        panel.advance(drop + SMART_DROP_TIME / 2 + PANEL_TIME / 2);
        assert!(panel.touchable());

        let drop = drop + PANEL_TIME;
        panel.follow_scene(false, drop);
        panel.advance(drop + PANEL_TIME / 3);
        assert_eq!(panel.raised(), 0.0);
        // Manual dismissal still uses the normal duration.
        panel.toggle(drop + PANEL_TIME);
        panel.advance(drop + 2 * PANEL_TIME);
        panel.toggle(drop + 2 * PANEL_TIME);
        panel.advance(drop + 2 * PANEL_TIME + SMART_DROP_TIME);
        assert!(panel.raised() > 0.0);
    }

    #[test]
    fn stick_moves_and_touches_with_the_stylus() {
        let start = Instant::now();
        let mut cursor = PadCursor::new(start);
        assert_eq!(cursor.point(), (128, 96));
        assert!(!cursor.shown(start));
        // Inside the dead zone it stays put and out of sight.
        cursor.update(start + Duration::from_millis(50), (0.1, 0.1), false, true);
        assert_eq!(cursor.point(), (128, 96));
        assert!(!cursor.shown(start + Duration::from_millis(50)));
        // Full lean right moves it at full speed; up is up on screen.
        let t = start + Duration::from_millis(100);
        cursor.update(t, (1.0, 0.0), false, true);
        assert_eq!(cursor.point(), (144, 96));
        assert!(cursor.shown(t));
        cursor.update(t + Duration::from_millis(50), (0.0, 1.0), false, true);
        assert_eq!(cursor.point(), (144, 80));
        // It stops at the edges.
        for step in 1..=20 {
            cursor.update(
                t + Duration::from_millis(50 + 100 * step),
                (-1.0, -1.0),
                false,
                true,
            );
        }
        assert_eq!(cursor.point(), (0, 191));
        // Pressing the stick touches, and keeps it in sight.
        let t = t + Duration::from_secs(10);
        cursor.update(t, (0.0, 0.0), true, true);
        assert!(cursor.touching && cursor.shown(t));
        assert!(!cursor.shown(t + CURSOR_LINGER));
        // With the bottom screen down it lets go and hides.
        cursor.update(t, (1.0, 0.0), true, false);
        assert!(!cursor.touching && !cursor.shown(t));
        assert_eq!(cursor.point(), (0, 191));
    }
}
