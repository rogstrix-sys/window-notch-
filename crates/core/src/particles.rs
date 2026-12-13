/// Fixed-capacity particle pool for celebratory micro-confetti bursts.
/// Zero heap allocations after construction.
pub const MAX_PARTICLES: usize = 48;

#[derive(Debug, Clone, Copy, Default)]
pub struct Particle {
    pub active: bool,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub size: f32,
    pub life: f32,
    pub max_life: f32,
    pub color_idx: u8,
}

#[derive(Debug, Clone)]
pub struct ParticlePool {
    pub items: [Particle; MAX_PARTICLES],
    seed: u32,
}

impl Default for ParticlePool {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn next_rand_seed(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed as f32) / (u32::MAX as f32)
}

impl ParticlePool {
    pub const fn new() -> Self {
        Self {
            items: [Particle {
                active: false,
                x: 0.0,
                y: 0.0,
                vx: 0.0,
                vy: 0.0,
                size: 0.0,
                life: 0.0,
                max_life: 1.0,
                color_idx: 0,
            }; MAX_PARTICLES],
            seed: 0x1357_9BDF,
        }
    }

    pub fn spawn_burst(&mut self, origin_x: f32, origin_y: f32) {
        let mut seed = self.seed;
        for (i, item) in self.items.iter_mut().enumerate() {
            let r1 = next_rand_seed(&mut seed);
            let r2 = next_rand_seed(&mut seed);
            let r3 = next_rand_seed(&mut seed);
            let r4 = next_rand_seed(&mut seed);
            let angle =
                (i as f32 / MAX_PARTICLES as f32) * core::f32::consts::TAU + (r1 - 0.5) * 0.35;
            let speed = 90.0 + r2 * 190.0;
            let life = 0.55 + r3 * 0.45;
            *item = Particle {
                active: true,
                x: origin_x,
                y: origin_y,
                vx: angle.cos() * speed,
                vy: angle.sin() * speed - 75.0,
                size: 3.0 + r4 * 3.5,
                life,
                max_life: life,
                color_idx: (i % 6) as u8,
            };
        }
        self.seed = seed;
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.items.iter().any(|p| p.active)
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        let mut any = false;
        for p in self.items.iter_mut() {
            if !p.active {
                continue;
            }
            p.life -= dt;
            if p.life <= 0.0 {
                p.active = false;
                continue;
            }
            p.vy += 380.0 * dt;
            p.vx *= 1.0 - (1.8 * dt).min(0.5);
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            any = true;
        }
        any
    }
}
