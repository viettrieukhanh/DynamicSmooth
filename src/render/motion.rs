//! Interruptible analytical springs and motion tokens for glass & tactile feedback.

use std::time::Instant;

use crate::config::MotionStyle;

/// A mass-1 spring defined by angular frequency `omega` (rad/s) and damping ratio `zeta`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub omega: f32,
    pub zeta: f32,
}

impl Spring {
    pub const fn new(omega: f32, zeta: f32) -> Self {
        Self { omega, zeta }
    }

    /// Windows Composition `Spring*Animation::Period` is `1 / omega` (measured).
    pub fn period_100ns(&self) -> i64 {
        ((1.0 / self.omega.max(0.1)) * 10_000_000.0).round() as i64
    }

    /// Analytical position and velocity `t` seconds after starting at `(x0, v0)`.
    pub fn sample(&self, x0: f32, v0: f32, target: f32, t: f32) -> (f32, f32) {
        let (w, z, d) = (self.omega, self.zeta, x0 - target);
        if t <= 0.0 {
            return (x0, v0);
        }
        if (z - 1.0).abs() < 1e-3 {
            let c = v0 + w * d;
            let e = (-w * t).exp();
            return (target + (d + c * t) * e, (c - w * (d + c * t)) * e);
        }
        if z < 1.0 {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * t).exp();
            let b = (v0 + z * w * d) / wd;
            let (s, c) = (wd * t).sin_cos();
            let x = e * (d * c + b * s);
            let v = -z * w * x + e * wd * (b * c - d * s);
            return (target + x, v);
        }
        let q = w * (z * z - 1.0).sqrt();
        let (r1, r2) = (-z * w + q, -z * w - q);
        let c2 = (v0 - r1 * d) / (r2 - r1);
        let c1 = d - c2;
        let (e1, e2) = ((r1 * t).exp(), (r2 * t).exp());
        (target + c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
    }

    /// Seconds until the envelope is within `eps` of the travelled distance.
    pub fn settle(&self, eps: f32) -> f32 {
        let decay = if self.zeta <= 1.0 {
            self.zeta * self.omega
        } else {
            self.omega * (self.zeta - (self.zeta * self.zeta - 1.0).sqrt())
        };
        -eps.ln() / decay.max(0.01)
    }

    /// Fractional overshoot (0 for critically/overdamped springs).
    pub fn overshoot(&self) -> f32 {
        if self.zeta >= 1.0 {
            0.0
        } else {
            (-self.zeta * std::f32::consts::PI / (1.0 - self.zeta * self.zeta).sqrt()).exp()
        }
    }
}

/// Mirrors a compositor-driven spring so interruptions preserve position & velocity.
#[derive(Clone, Copy, Debug)]
pub struct Animated {
    pub spring: Spring,
    from: f32,
    velocity: f32,
    target: f32,
    start: Instant,
    instant: bool,
}

impl Animated {
    pub fn new(value: f32) -> Self {
        Self {
            spring: Spring::new(15.0, 1.0),
            from: value,
            velocity: 0.0,
            target: value,
            start: Instant::now(),
            instant: true,
        }
    }

    pub fn at(&self, now: Instant) -> (f32, f32) {
        if self.instant {
            return (self.target, 0.0);
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32();
        if t > self.spring.settle(0.0005) {
            return (self.target, 0.0);
        }
        self.spring.sample(self.from, self.velocity, self.target, t)
    }

    pub fn set(&mut self, value: f32) {
        *self = Self {
            target: value,
            from: value,
            velocity: 0.0,
            instant: true,
            ..*self
        };
    }

    /// Advances toward `target`, returning the current velocity at `now`.
    pub fn go(&mut self, now: Instant, target: f32, spring: Option<Spring>) -> f32 {
        let Some(spring) = spring else {
            self.set(target);
            return 0.0;
        };
        let (x, v) = self.at(now);
        *self = Self {
            spring,
            from: x,
            velocity: v,
            target,
            start: now,
            instant: (x - target).abs() < 1e-4 && v.abs() < 1e-3,
        };
        v
    }
}

/// Motion tokens scaled by user `MotionStyle` and `pace` (duration multiplier).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub style: MotionStyle,
    pub pace: f32,
}

impl Default for Motion {
    fn default() -> Self {
        Self { style: MotionStyle::Springy, pace: 1.0 }
    }
}

impl Motion {
    fn speed_k(&self) -> f32 {
        1.0 / self.pace.clamp(0.25, 4.0)
    }

    fn spring(&self, omega: f32, zeta: f32) -> Spring {
        let zeta = if self.style == MotionStyle::Calm { zeta.max(1.0) } else { zeta };
        Spring::new(omega * self.speed_k(), zeta)
    }

    /// Opening or expanding a pill/panel: crisp and settled in one smooth beat.
    pub fn panel(&self) -> Spring {
        self.spring(16.0, 0.96)
    }

    /// Dock rising from a screen edge: fast, silky, zero overshoot clipping.
    pub fn dock_in(&self) -> Spring {
        self.spring(24.0, 1.0)
    }

    /// Dock tucking back into a screen edge: matches reveal speed, zero overshoot.
    pub fn dock_out(&self) -> Spring {
        self.spring(24.0, 1.0)
    }

    /// Closing or shrinking: critically damped so it never overshoots.
    pub fn retreat(&self) -> Spring {
        self.spring(19.0, 1.0)
    }

    /// Hover highlights and subtle lift.
    pub fn follow(&self) -> Spring {
        self.spring(22.0, 0.82)
    }

    /// Press squash feedback.
    pub fn feedback(&self) -> Spring {
        self.spring(32.0, 1.0)
    }

    /// Release / pop bounce.
    pub fn bounce(&self) -> Spring {
        self.spring(25.0, 0.52)
    }

    /// Duration for click bloom ripple (ms).
    pub fn bloom_ms(&self) -> i64 {
        (400.0 * self.pace.clamp(0.25, 4.0)).round() as i64
    }

    /// Duration for one dock icon launch hop (ms); 0 in Calm mode.
    pub fn hop_ms(&self) -> u64 {
        if self.style == MotionStyle::Calm {
            0
        } else {
            (520.0 * self.pace.clamp(0.25, 4.0)).round() as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn overshoot_matches_formula() {
        let s = Spring::new(15.0, 0.7);
        let peak = (0..2000).map(|i| s.sample(0.0, 0.0, 1.0, i as f32 / 1000.0).0).fold(0.0, f32::max);
        assert!((peak - 1.0 - s.overshoot()).abs() < 1e-3);
        assert!((s.sample(0.0, 0.0, 1.0, 3.0).0 - 1.0).abs() < 1e-4);
    }

    #[test]
    fn velocity_matches_numerical_derivative() {
        for z in [0.5, 0.8, 1.0, 1.6] {
            let s = Spring::new(12.0, z);
            let h = 1e-3;
            for t in [0.05f32, 0.2, 0.5] {
                let d = (s.sample(3.0, -4.0, 8.0, t + h).0 - s.sample(3.0, -4.0, 8.0, t - h).0) / (2.0 * h);
                assert!((d - s.sample(3.0, -4.0, 8.0, t).1).abs() < 0.05, "zeta {z} t {t}");
            }
        }
    }

    #[test]
    fn interrupting_mid_flight_preserves_position_and_velocity() {
        let t0 = Instant::now();
        let mut a = Animated::new(0.0);
        let sp = Spring::new(15.0, 0.75);
        a.go(t0, 100.0, Some(sp));
        let mid = t0 + Duration::from_millis(80);
        let (x_before, v_before) = a.at(mid);
        let v_ret = a.go(mid, 20.0, Some(Spring::new(19.0, 1.0)));
        let (x_after, v_after) = a.at(mid);
        assert!((x_before - x_after).abs() < 1e-4);
        assert!((v_before - v_after).abs() < 1e-4);
        assert!((v_before - v_ret).abs() < 1e-4);
    }

    #[test]
    fn calm_style_never_overshoots() {
        let m = Motion { style: MotionStyle::Calm, pace: 1.0 };
        assert_eq!(m.panel().overshoot(), 0.0);
        assert_eq!(m.follow().overshoot(), 0.0);
        assert_eq!(m.bounce().overshoot(), 0.0);
        assert_eq!(m.hop_ms(), 0);
    }
}
