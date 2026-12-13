//! Pure, OS-independent core logic for IslandRS.

pub mod color;
pub mod config;
pub mod layout;
pub mod particles;
pub mod spring;
pub mod state;

pub use config::{AppConfig, AppearanceMode, EffectsConfig, ThemeVariant};
pub use layout::{HitAction, HitRect, IslandLayout, LayoutScratch};
pub use particles::{Particle, ParticlePool};
pub use spring::{CriticallyDampedSpring, IslandSprings};
pub use state::{ActivityBadge, IslandState, StateMachine, TabId, UiCommand, UiEvent};
