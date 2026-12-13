/// Default Apple Dynamic Island spring stiffness (`N/m` equivalent).
pub const DEFAULT_STIFFNESS: f32 = 350.0;
/// Default Apple Dynamic Island spring damping (`N*s/m` equivalent).
pub const DEFAULT_DAMPING: f32 = 30.0;
/// Default spring mass.
pub const DEFAULT_MASS: f32 = 1.0;
/// Maximum integration step clamped per frame (`<= 0.033s`, ~30 FPS floor).
pub const MAX_DT_SECS: f32 = 0.033;
/// Default sleep-on-settle threshold for position delta and velocity magnitude.
pub const DEFAULT_SETTLE_EPS: f32 = 0.05;

/// Analytical damped harmonic oscillator (`m * x'' + c * x' + k * (x - target) = 0`).
///
/// Supports underdamped (Apple Dynamic Island bounce), critically damped, and
/// overdamped regimes. Preserves position and velocity when `target` changes
/// mid-flight and enforces sleep-on-settle (`|value - target| < pos_eps && |velocity| < vel_eps`)
/// so idle render loops stop completely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DampedSpring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
    pub pos_eps: f32,
    pub vel_eps: f32,
}

/// Backwards-compatible alias for [`DampedSpring`].
pub type CriticallyDampedSpring = DampedSpring;

impl DampedSpring {
    /// Creates a critically damped spring from natural frequency `omega` (`mass = 1.0`).
    pub const fn new(initial: f32, omega: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness: omega * omega,
            damping: 2.0 * omega,
            mass: DEFAULT_MASS,
            pos_eps: DEFAULT_SETTLE_EPS,
            vel_eps: DEFAULT_SETTLE_EPS,
        }
    }

    /// Creates a spring with explicit `stiffness`, `damping`, and `mass`.
    pub const fn new_damped(initial: f32, stiffness: f32, damping: f32, mass: f32) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            stiffness,
            damping,
            mass,
            pos_eps: DEFAULT_SETTLE_EPS,
            vel_eps: DEFAULT_SETTLE_EPS,
        }
    }

    /// Creates a spring tuned to the Apple Dynamic Island feel (`stiffness = 350`, `damping = 30`, `mass = 1`).
    pub const fn apple_island(initial: f32) -> Self {
        Self::new_damped(initial, DEFAULT_STIFFNESS, DEFAULT_DAMPING, DEFAULT_MASS)
    }

    pub const fn with_params(mut self, stiffness: f32, damping: f32, mass: f32) -> Self {
        self.stiffness = stiffness;
        self.damping = damping;
        self.mass = mass;
        self
    }

    pub const fn with_eps(mut self, pos_eps: f32, vel_eps: f32) -> Self {
        self.pos_eps = pos_eps;
        self.vel_eps = vel_eps;
        self
    }

    /// Sets a new target while preserving current position and velocity on mid-flight interruptions.
    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    #[inline]
    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    #[inline]
    pub fn add_impulse(&mut self, dv: f32) {
        self.velocity += dv;
    }

    /// Returns `true` when position error and velocity are both strictly within settle epsilons.
    #[inline]
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < self.pos_eps && self.velocity.abs() < self.vel_eps
    }

    /// Advances the spring by `dt` seconds (clamped to `<= 0.033s`).
    /// Returns `true` while still animating, or `false` once settled and snapped.
    #[inline]
    pub fn step(&mut self, dt: f32) -> bool {
        if !self.value.is_finite() || !self.velocity.is_finite() || !self.target.is_finite() {
            self.value = if self.target.is_finite() { self.target } else { 0.0 };
            self.target = self.value;
            self.velocity = 0.0;
            return false;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        let dt = dt.clamp(0.0, MAX_DT_SECS);
        if dt <= 0.0 {
            return true;
        }

        let m = self.mass.max(1e-4);
        let k = self.stiffness.max(0.0);
        let c = self.damping.max(0.0);

        if k <= 1e-6 {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        let x0 = self.value - self.target;
        let v0 = self.velocity;
        let omega0 = (k / m).sqrt();
        let zeta = c / (2.0 * (k * m).sqrt());

        if (zeta - 1.0).abs() <= 1e-4 {
            let exp = (-omega0 * dt).exp();
            let c2 = v0 + omega0 * x0;
            self.value = self.target + (x0 + c2 * dt) * exp;
            self.velocity = (v0 - omega0 * c2 * dt) * exp;
        } else if zeta < 1.0 {
            let omega_d = omega0 * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega0 * dt).exp();
            let (sin_d, cos_d) = (omega_d * dt).sin_cos();
            let a = x0;
            let b = (v0 + zeta * omega0 * x0) / omega_d;
            self.value = self.target + decay * (a * cos_d + b * sin_d);
            self.velocity = decay
                * ((b * omega_d - a * zeta * omega0) * cos_d
                    - (a * omega_d + b * zeta * omega0) * sin_d);
        } else {
            let gamma = omega0 * (zeta * zeta - 1.0).sqrt();
            let r1 = -zeta * omega0 + gamma;
            let r2 = -zeta * omega0 - gamma;
            let c1 = (v0 - r2 * x0) / (2.0 * gamma);
            let c2 = x0 - c1;
            let e1 = (r1 * dt).exp();
            let e2 = (r2 * dt).exp();
            self.value = self.target + c1 * e1 + c2 * e2;
            self.velocity = c1 * r1 * e1 + c2 * r2 * e2;
        }

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// Collection of all animated properties for the island overlay.
#[derive(Debug, Clone)]
pub struct IslandSprings {
    pub width: DampedSpring,
    pub height: DampedSpring,
    pub radius: DampedSpring,
    pub y_offset: DampedSpring,
    pub expand_t: DampedSpring,
    pub tab_fade: DampedSpring,
    pub blur_radius: DampedSpring,
    pub hover_scale: DampedSpring,
    pub squash_x: DampedSpring,
    pub squash_y: DampedSpring,
    pub content_reveal: DampedSpring,
}

impl IslandSprings {
    pub fn new(initial_w: f32, initial_h: f32, initial_r: f32, initial_y: f32) -> Self {
        Self {
            width: DampedSpring::new_damped(initial_w, 350.0, 30.0, 1.0),
            height: DampedSpring::new_damped(initial_h, 330.0, 29.0, 1.0),
            radius: DampedSpring::new_damped(initial_r, 360.0, 30.5, 1.0),
            y_offset: DampedSpring::new_damped(initial_y, 380.0, 32.0, 1.0),
            expand_t: DampedSpring::new_damped(0.0, 340.0, 30.0, 1.0).with_eps(0.002, 0.02),
            tab_fade: DampedSpring::new_damped(1.0, 380.0, 32.0, 1.0).with_eps(0.005, 0.05),
            blur_radius: DampedSpring::new_damped(0.0, 360.0, 31.0, 1.0).with_eps(0.05, 0.05),
            hover_scale: DampedSpring::new_damped(1.0, 380.0, 31.0, 1.0).with_eps(0.001, 0.01),
            squash_x: DampedSpring::new_damped(1.0, 360.0, 28.5, 1.0).with_eps(0.001, 0.01),
            squash_y: DampedSpring::new_damped(1.0, 360.0, 28.5, 1.0).with_eps(0.001, 0.01),
            content_reveal: DampedSpring::new_damped(0.0, 320.0, 29.0, 1.0).with_eps(0.003, 0.02),
        }
    }

    pub fn is_active(&self) -> bool {
        !(self.width.is_settled()
            && self.height.is_settled()
            && self.radius.is_settled()
            && self.y_offset.is_settled()
            && self.expand_t.is_settled()
            && self.tab_fade.is_settled()
            && self.blur_radius.is_settled()
            && self.hover_scale.is_settled()
            && self.squash_x.is_settled()
            && self.squash_y.is_settled()
            && self.content_reveal.is_settled())
    }

    /// Steps all springs. Returns `true` if any spring remains active.
    pub fn step_all(&mut self, dt: f32) -> bool {
        let mut active = false;
        active |= self.width.step(dt);
        active |= self.height.step(dt);
        active |= self.radius.step(dt);
        active |= self.y_offset.step(dt);
        active |= self.expand_t.step(dt);
        active |= self.tab_fade.step(dt);
        active |= self.blur_radius.step(dt);
        active |= self.hover_scale.step(dt);
        active |= self.squash_x.step(dt);
        active |= self.squash_y.step(dt);
        active |= self.content_reveal.step(dt);
        active
    }

    pub fn snap_all(&mut self) {
        self.width.snap(self.width.target);
        self.height.snap(self.height.target);
        self.radius.snap(self.radius.target);
        self.y_offset.snap(self.y_offset.target);
        self.expand_t.snap(self.expand_t.target);
        self.tab_fade.snap(self.tab_fade.target);
        self.blur_radius.snap(self.blur_radius.target);
        self.hover_scale.snap(self.hover_scale.target);
        self.squash_x.snap(self.squash_x.target);
        self.squash_y.snap(self.squash_y.target);
        self.content_reveal.snap(self.content_reveal.target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_settles() {
        let mut s = DampedSpring::apple_island(100.0);
        s.set_target(400.0);
        let mut steps = 0;
        while s.step(1.0 / 120.0) {
            steps += 1;
            assert!(steps < 500, "spring failed to settle");
        }
        assert_eq!(s.value, 400.0);
        assert_eq!(s.velocity, 0.0);
        assert!(s.is_settled());
        assert!(!s.step(1.0 / 120.0));
    }

    #[test]
    fn spring_sleep_on_settle_enforces_exact_eps() {
        let mut s = DampedSpring::apple_island(100.0);
        s.value = 100.049;
        s.velocity = -0.049;
        assert!(s.is_settled());
        assert!(!s.step(1.0 / 120.0));
        assert_eq!(s.value, 100.0);
        assert_eq!(s.velocity, 0.0);

        let mut active = DampedSpring::apple_island(100.0);
        active.value = 100.04;
        active.velocity = 0.06;
        assert!(!active.is_settled());
    }

    #[test]
    fn spring_interrupt_preserves_velocity() {
        let mut s = DampedSpring::apple_island(0.0);
        s.set_target(100.0);
        for _ in 0..10 {
            s.step(1.0 / 120.0);
        }
        let v_mid = s.velocity;
        assert!(v_mid > 10.0);
        s.set_target(20.0);
        assert_eq!(s.velocity, v_mid);
        let mut steps = 0;
        while s.step(1.0 / 120.0) {
            steps += 1;
            assert!(steps < 500);
        }
        assert_eq!(s.value, 20.0);
        assert_eq!(s.velocity, 0.0);
    }

    #[test]
    fn spring_clamps_large_dt_and_supports_overdamped() {
        let mut s = DampedSpring::new_damped(0.0, 200.0, 40.0, 1.0);
        s.set_target(100.0);
        let mut s_clamped = s;
        s.step(1.0);
        s_clamped.step(MAX_DT_SECS);
        assert!((s.value - s_clamped.value).abs() < 1e-5);
        assert!((s.velocity - s_clamped.velocity).abs() < 1e-5);
        while s.step(1.0 / 60.0) {}
        assert_eq!(s.value, 100.0);
    }
}
