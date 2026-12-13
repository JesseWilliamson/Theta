use std::collections::VecDeque;
use std::time::Duration;

pub const DEFAULT_INERTIA: f64 = 0.75;
const SAMPLE_MS: u32 = 110;
const PAUSE_MS: u32 = 80;
const GRACE_MS: u32 = 50;
const MIN_DRAG: f64 = 3.;

// Button and pointer timestamps can arrive a few ticks out of order. A
// negative interval is simultaneous motion, not a 49-day pause.
fn elapsed(now: u32, then: u32) -> u32 {
    (now.wrapping_sub(then) as i32).max(0) as u32
}

// Integrate timestamped SDL deltas, including events delivered in the same frame.
// Wrapping differences also handle SDL's 32-bit millisecond counter rolling over.
#[derive(Default)]
pub struct Momentum {
    samples: VecDeque<(u32, f64, f64)>,
    redraw_delay: u32,
    speed: [f64; 2],
    pub rotating: bool,
    duration: f64,
    elapsed: f64,
}
impl Momentum {
    pub fn stop(&mut self) {
        self.samples.clear();
        self.redraw_delay = 0;
        self.duration = 0.;
    }
    pub fn active(&self) -> bool {
        self.elapsed < self.duration
    }
    pub fn begin(&mut self, ms: u32) {
        self.stop();
        self.samples.push_back((ms, 0., 0.));
    }
    // Some backends timestamp button-up when pumping events. Allow for
    // one slow redraw, but never discount time waiting for input.
    pub fn after_redraw(&mut self, blocked: Duration) {
        self.redraw_delay = (blocked.as_millis().min(250) as u32).saturating_sub(GRACE_MS);
    }
    pub fn record(&mut self, mut ms: u32, dx: f64, dy: f64) {
        if dx == 0. && dy == 0. {
            return;
        }
        if let Some(&(last, _, _)) = self.samples.back() {
            let gap = elapsed(ms, last);
            if gap > SAMPLE_MS {
                self.samples.clear();
            } else {
                ms = last.wrapping_add(gap);
            }
        }
        // The first movement after a hold can be the entire flick. Retain
        // its starting point and use the full window as a conservative time.
        if self.samples.is_empty() {
            self.samples.push_back((ms.wrapping_sub(SAMPLE_MS), 0., 0.));
        }
        self.redraw_delay = 0;
        let p = self.samples.back().unwrap();
        self.samples.push_back((ms, p.1 + dx, p.2 + dy));
        // Keep the segment straddling the window boundary. Otherwise a
        // one-pixel tail can discard the start of a whole coalesced flick.
        while self.samples.len() > 2 && elapsed(ms, self.samples[1].0) >= SAMPLE_MS {
            self.samples.pop_front();
        }
    }
    pub fn release_pan(&mut self, ms: u32, dx: f64, dy: f64, amount: f64) {
        // A tiny correction in the button-up position shouldn't replace
        // the flick, nor restart motion after a deliberate hold.
        if dx.hypot(dy) >= MIN_DRAG {
            self.record(ms, dx, dy);
        }
        self.release(ms, false, amount);
    }
    pub fn release(&mut self, ms: u32, rotating: bool, amount: f64) {
        let Some(&(last, x, y)) = self.samples.back() else {
            return;
        };
        let idle = elapsed(ms, last).saturating_sub(self.redraw_delay);
        if idle >= PAUSE_MS || amount == 0. {
            self.stop();
            return;
        }
        let (start, mut a, mut b) = self.samples[0];
        let span = elapsed(last, start);
        if span > SAMPLE_MS {
            let (next, u, v) = self.samples[1];
            let f = (span - SAMPLE_MS) as f64 / elapsed(next, start) as f64;
            a += (u - a) * f;
            b += (v - b) * f;
        }
        self.samples.clear();
        let (dx, dy) = (x - a, y - b);
        let dist = dx.hypot(dy);
        let speed = dist * 1000. / span.clamp(16, SAMPLE_MS) as f64;
        if dist < MIN_DRAG || speed < 65. {
            return;
        }
        // Button-up can arrive a frame later than the final motion. Only
        // taper near a deliberate pause.
        let strength = ((PAUSE_MS - idle) as f64 / (PAUSE_MS - GRACE_MS) as f64).min(1.);
        let v = speed.min(if rotating { 460. } else { 2900. }) * strength;
        self.rotating = rotating;
        self.speed = [dx / dist * v, dy / dist * v];
        self.elapsed = 0.;
        self.duration = amount
            * if rotating {
                (v / 1250.).min(0.35)
            } else {
                // Keep ordinary slower pans visible for several frames.
                (v / 1650.).clamp(0.18, 0.92)
            };
    }
    /// Scale release speed and stopping time for a world overview. Even a
    /// fast flick should travel at most half the visible sphere radius.
    pub fn damp_globe_pan(&mut self, radius: f64, curvature: f64) {
        if !self.active() {
            return;
        }
        let speed = self.speed[0].hypot(self.speed[1]);
        // With 0.3 linearity and 2500 px/s² deceleration the integrated
        // distance is 0.3 * speed² / (2 * 2500). Cap speed before easing.
        let limited = speed.min((radius * 2500. / 0.3).sqrt());
        let duration = limited / 2500.;
        let gain = 0.3 * limited / speed;
        let blend = |flat, globe| (1. - curvature) * flat + curvature * globe;
        self.speed = self.speed.map(|v| v * blend(1., gain));
        self.duration = blend(self.duration, duration);
    }

    // Analytic integral of a velocity that eases to zero at a finite time.
    pub fn advance(&mut self, dt: f64) -> [f64; 2] {
        if !self.active() {
            return [0.; 2];
        }
        let start = self.elapsed;
        self.elapsed = (start + dt).min(self.duration);
        let delta = (self.elapsed - start) * (1. - (self.elapsed + start) / (2. * self.duration));
        self.speed.map(|v| v * delta)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn flick(hz: u32, frames: f64, wait: u32, rotation: bool) -> f64 {
        let mut g = Momentum::default();
        let t = u32::MAX - 30;
        g.begin(t);
        for i in 1..=hz {
            g.record(t.wrapping_add(100 * i / hz), 100. / hz as f64, 0.);
        }
        g.release(t.wrapping_add(100 + wait), rotation, DEFAULT_INERTIA);
        let mut sum = 0.;
        while g.active() {
            sum += g.advance(1. / frames)[0];
        }
        sum
    }
    #[test]
    fn overview_flick_is_bounded_by_the_size_of_the_globe() {
        for (pixels, expected) in [(100., 60.), (300., 80.)] {
            let mut m = Momentum::default();
            m.begin(0);
            m.record(100, pixels, 0.);
            m.release_pan(100, 0., 0., DEFAULT_INERTIA);
            m.damp_globe_pan(160., 1.);
            assert!((m.advance(2.)[0] - expected).abs() < 1e-6);
            assert!(!m.active());
        }
    }

    #[test]
    fn release_is_frame_and_event_rate_independent() {
        let d = flick(10, 30., 0, false);
        assert!((225. ..230.).contains(&d));
        assert!((flick(100, 165., 0, false) - d).abs() < 1e-6);
        assert!(flick(10, 60., 0, true) < 115.);
    }
    #[test]
    fn release_tolerates_a_frame_between_motion_and_button_up() {
        let instant = flick(10, 60., 0, false);
        assert_eq!(flick(10, 60., 42, false), instant);
        assert!(flick(10, 60., 55, false) > instant * 0.5);
        assert_eq!(flick(10, 60., 80, false), 0.);
    }
    #[test]
    fn one_motion_after_a_hold_still_launches_a_glide() {
        let mut g = Momentum::default();
        g.begin(100);
        g.record(110, -100., 0.);
        g.record(510, 65., 0.);
        g.release(515, false, DEFAULT_INERTIA);
        let [dx, dy] = g.advance(5.);
        assert!(dx > 70. && dx < 90.);
        assert_eq!(dy, 0.);
    }
    #[test]
    fn tiny_tail_after_a_coalesced_flick_keeps_the_flick() {
        for tail in [510, 515] {
            let mut g = Momentum::default();
            g.begin(100);
            g.record(510, 65., 0.);
            g.record(tail, 1., 0.);
            g.release(tail, false, DEFAULT_INERTIA);
            assert!((69. ..86.).contains(&g.advance(2.)[0]));
        }
    }
    #[test]
    fn high_frequency_one_pixel_events_launch_after_a_hold() {
        let mut g = Momentum::default();
        g.begin(0);
        for t in 500..610 {
            g.record(t, 1., 0.);
        }
        g.release_pan(610, 0., 0., DEFAULT_INERTIA);
        assert!(g.advance(1.)[0] > 215.);
    }
    #[test]
    fn only_slow_rendering_can_extend_the_release_window() {
        for (release, blocked, glides) in
            [(230, 130, true), (230, 16, false), (320, 130, false), (900, 800, false)]
        {
            let mut g = Momentum::default();
            g.begin(0);
            g.record(100, 100., 0.);
            g.after_redraw(Duration::from_millis(blocked));
            g.release_pan(release, 1., 0., DEFAULT_INERTIA);
            assert_eq!(g.active(), glides);
        }
    }
    #[test]
    fn out_of_order_timestamps_preserve_release_velocity() {
        let mut g = Momentum::default();
        g.begin(500);
        g.record(600, 99., 0.);
        g.record(599, 1., 0.);
        g.release(598, false, DEFAULT_INERTIA);
        assert!((225. ..230.).contains(&g.advance(2.)[0]));
    }
    #[test]
    fn slower_pan_continues_across_several_frames() {
        let mut g = Momentum::default();
        g.begin(0);
        for i in 1..=12 {
            g.record(i * 20, 3., 0.);
        }
        g.release(240, false, DEFAULT_INERTIA);
        assert!(g.advance(0.06)[0] > 6.);
        assert!(g.advance(1.)[0] > 2.);
    }
    #[test]
    fn a_stationary_pointer_does_not_refresh_velocity() {
        let mut g = Momentum::default();
        g.begin(100);
        g.record(140, 40., 0.);
        g.record(225, 0., 0.);
        g.release(226, false, DEFAULT_INERTIA);
        assert!(!g.active());
    }
    #[test]
    fn pause_or_grab_cancels_momentum() {
        assert_eq!(flick(10, 60., 85, false), 0.);
        let mut g = Momentum::default();
        g.begin(0);
        g.record(45, 75., 12.);
        g.release(46, false, 1.);
        assert!(g.active());
        g.begin(47);
        assert_eq!(g.advance(0.01), [0.; 2]);
    }
}
