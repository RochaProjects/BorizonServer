//! Server-owned projectile entities (arrows first) replicated to PLAY.
//!
//! Same lifecycle shape as the mob owner: spawn, tick on the shared server
//! tick freezing outside entity-ticking chunks, removal on impact or after
//! a lifetime. Hit detection against players lives in the PLAY tick, which
//! owns the player broadcast.

use crate::entity_ids::EntityIdAllocator;
use std::{collections::HashMap, sync::Mutex, time::SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProjectileEntity {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    pub(crate) kind: String,
    pub(crate) position: [f64; 3],
    /// Position before the last tick; hit tests sweep this segment so a
    /// fast arrow cannot step over a player between ticks.
    pub(crate) previous_position: [f64; 3],
    pub(crate) velocity: [f64; 3],
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) damage: f32,
    /// Status effect applied to a player this projectile hits
    /// (stray slowness, bogged poison): (name, duration, amplifier).
    pub(crate) effect: Option<(&'static str, i32, i32)>,
    /// Entity ID of the shooter; its own projectile never hits it.
    pub(crate) owner_id: i32,
    pub(crate) age_ticks: u64,
    pub(crate) in_ground: bool,
    /// Evoker fangs: age tick the bite lands (delay + 8) and the age
    /// tick the entity is discarded. Ordinary projectiles: 0 / long.
    pub(crate) activate_at_age: u64,
    pub(crate) life_ticks: u64,
}

/// Vanilla arrows despawn after a minute stuck in the ground; flying ones
/// are removed by impact long before. One lifetime covers both here.
const MAX_AGE_TICKS: u64 = 1200;

#[derive(Default)]
struct Store {
    projectiles: HashMap<i32, ProjectileEntity>,
}

pub(crate) struct ProjectileEntityStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for ProjectileEntityStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl ProjectileEntityStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    pub(crate) fn spawn(
        &self,
        kind: &str,
        position: [f64; 3],
        velocity: [f64; 3],
        damage: f32,
        owner_id: i32,
        effect: Option<(&'static str, i32, i32)>,
    ) -> Result<i32, String> {
        self.spawn_delayed(kind, position, velocity, damage, owner_id, effect, 0)
    }

    /// Spawn with an activation delay (evoker fangs warmup).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_delayed(
        &self,
        kind: &str,
        position: [f64; 3],
        velocity: [f64; 3],
        damage: f32,
        owner_id: i32,
        effect: Option<(&'static str, i32, i32)>,
        delay_ticks: u64,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(41) ^ (id as u128).wrapping_mul(0x9e3779b97f4a7c15);
        let (yaw, pitch) = rotation_from_velocity(velocity);
        store.projectiles.insert(
            id,
            ProjectileEntity {
                id,
                uuid,
                kind: kind.to_owned(),
                position,
                previous_position: position,
                velocity,
                yaw,
                pitch,
                damage,
                effect,
                owner_id,
                age_ticks: 0,
                in_ground: false,
                activate_at_age: if delay_ticks > 0 || kind == "minecraft:evoker_fangs" {
                    delay_ticks + 8
                } else {
                    0
                },
                life_ticks: if kind == "minecraft:evoker_fangs" {
                    delay_ticks + 30
                } else {
                    MAX_AGE_TICKS
                },
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<ProjectileEntity> {
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut result: Vec<_> = store.projectiles.values().cloned().collect();
        result.sort_unstable_by_key(|projectile| projectile.id);
        result
    }

    /// Set velocity directly (shulker bullet homing).
    pub(crate) fn steer(&self, id: i32, velocity: [f64; 3]) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.velocity = velocity;
        }
    }

    pub(crate) fn remove(&self, id: i32) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .projectiles
            .remove(&id)
            .is_some()
    }

    /// Advance projectiles once. Arrow physics: gravity 0.05, drag 0.99.
    /// `move_projectile` returning `None` freezes the projectile (chunk
    /// not entity-ticking); a clipped move means impact with a block and
    /// sticks the projectile where it stopped.
    pub(crate) fn tick(
        &self,
        mut move_projectile: impl FnMut(
            &ProjectileEntity,
            [f64; 3],
        ) -> Result<Option<([f64; 3], bool)>, String>,
    ) -> Result<(), String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut ids: Vec<_> = store.projectiles.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(snapshot) = store.projectiles.get(&id).cloned() else {
                continue;
            };
            if snapshot.age_ticks >= snapshot.life_ticks {
                store.projectiles.remove(&id);
                continue;
            }
            if snapshot.in_ground {
                let projectile = store
                    .projectiles
                    .get_mut(&id)
                    .expect("projectile snapshot remains present");
                projectile.age_ticks = projectile.age_ticks.saturating_add(1);
                continue;
            }
            if snapshot.kind == "minecraft:evoker_fangs" {
                // Fangs rise in place: no motion, only the clock.
                let projectile = store
                    .projectiles
                    .get_mut(&id)
                    .expect("projectile snapshot remains present");
                projectile.age_ticks = projectile.age_ticks.saturating_add(1);
                continue;
            }
            let mut velocity = snapshot.velocity;
            // Fireballs fly straight; arrows and thrown potions arc.
            if !matches!(
                snapshot.kind.as_str(),
                "minecraft:small_fireball"
                    | "minecraft:fireball"
                    | "minecraft:shulker_bullet"
                    | "minecraft:wind_charge"
            ) {
                // Thrown items arc less than arrows (vanilla 0.03).
                velocity[1] -= match snapshot.kind.as_str() {
                    "minecraft:snowball"
                    | "minecraft:egg"
                    | "minecraft:ender_pearl"
                    | "minecraft:experience_bottle"
                    | "minecraft:fishing_bobber" => 0.03,
                    _ => 0.05,
                };
            }
            let wanted = std::array::from_fn(|axis| snapshot.position[axis] + velocity[axis]);
            let Some((position, _)) = move_projectile(&snapshot, wanted)? else {
                continue;
            };
            let clipped = (0..3).any(|axis| (position[axis] - wanted[axis]).abs() > 1.0e-7);
            for axis in 0..3 {
                velocity[axis] *= 0.99;
            }
            let (yaw, pitch) = rotation_from_velocity(velocity);
            let projectile = store
                .projectiles
                .get_mut(&id)
                .expect("projectile snapshot remains present");
            projectile.previous_position = snapshot.position;
            projectile.position = position;
            projectile.velocity = if clipped { [0.0; 3] } else { velocity };
            projectile.yaw = yaw;
            projectile.pitch = pitch;
            projectile.in_ground = clipped;
            projectile.age_ticks = projectile.age_ticks.saturating_add(1);
        }
        Ok(())
    }
}

fn rotation_from_velocity(velocity: [f64; 3]) -> (f32, f32) {
    let horizontal = (velocity[0] * velocity[0] + velocity[2] * velocity[2]).sqrt();
    let yaw = (-velocity[0]).atan2(velocity[2]).to_degrees() as f32;
    let pitch = (-velocity[1]).atan2(horizontal).to_degrees() as f32;
    (yaw, pitch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_falls_with_gravity_and_sticks_on_impact() {
        let store = ProjectileEntityStore::default();
        let id = store
            .spawn(
                "minecraft:arrow",
                [0.0, 64.0, 0.0],
                [1.0, 0.0, 0.0],
                4.0,
                7,
                None,
            )
            .unwrap();
        store.tick(|_, wanted| Ok(Some((wanted, false)))).unwrap();
        let arrow = &store.all()[0];
        assert_eq!(arrow.id, id);
        assert!(arrow.position[0] > 0.0);
        assert!(arrow.position[1] < 64.0);
        assert!(!arrow.in_ground);
        // Clipped move: sticks and stops.
        store
            .tick(|projectile, _| Ok(Some((projectile.position, true))))
            .unwrap();
        let arrow = &store.all()[0];
        assert!(arrow.in_ground);
        assert_eq!(arrow.velocity, [0.0; 3]);
    }

    #[test]
    fn frozen_projectile_does_not_age() {
        let store = ProjectileEntityStore::default();
        store
            .spawn(
                "minecraft:arrow",
                [0.0, 64.0, 0.0],
                [1.0, 0.0, 0.0],
                4.0,
                7,
                None,
            )
            .unwrap();
        store.tick(|_, _| Ok(None)).unwrap();
        assert_eq!(store.all()[0].age_ticks, 0);
    }
}
