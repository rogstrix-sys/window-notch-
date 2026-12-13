use criterion::{black_box, criterion_group, criterion_main, Criterion};
use islandrs_core::{
    color::extract_dominant_color,
    config::AppConfig,
    layout::{IslandLayout, LayoutScratch},
    spring::{CriticallyDampedSpring, IslandSprings},
    state::{StateMachine, TabId, UiEvent},
};

fn bench_spring_step(c: &mut Criterion) {
    c.bench_function("spring_single_step_120hz", |b| {
        let mut s = CriticallyDampedSpring::new(216.0, 22.0);
        s.set_target(468.0);
        b.iter(|| {
            s.value = 216.0;
            s.velocity = 140.0;
            black_box(s.step(black_box(1.0 / 120.0)))
        });
    });

    c.bench_function("springs_full_morph_converge", |b| {
        b.iter(|| {
            let mut sp = IslandSprings::new(216.0, 34.0, 17.0, 10.0);
            sp.width.set_target(468.0);
            sp.height.set_target(256.0);
            sp.radius.set_target(24.0);
            sp.expand_t.set_target(1.0);
            let mut n = 0u32;
            while sp.step_all(1.0 / 120.0) {
                n += 1;
            }
            black_box(n)
        });
    });
}

fn bench_layout_solve(c: &mut Criterion) {
    let cfg = AppConfig::default();
    let mut sm = StateMachine::new(&cfg);
    let mut cmds = Vec::new();
    sm.handle(UiEvent::ForceExpand(TabId::NowPlaying), &cfg, &mut cmds);
    sm.springs.snap_all();
    let mut scratch = LayoutScratch::new();

    c.bench_function("layout_compute_zero_alloc", |b| {
        b.iter(|| {
            let lay = IslandLayout::compute(black_box(&sm), cfg.mode, black_box(&mut scratch));
            black_box(lay)
        });
    });
}

fn bench_color_extract(c: &mut Criterion) {
    let pixels = vec![140u8; 32 * 32 * 4];
    c.bench_function("dominant_color_32x32", |b| {
        b.iter(|| black_box(extract_dominant_color(black_box(&pixels), 32, 32)));
    });
}

criterion_group!(
    benches,
    bench_spring_step,
    bench_layout_solve,
    bench_color_extract
);
criterion_main!(benches);
