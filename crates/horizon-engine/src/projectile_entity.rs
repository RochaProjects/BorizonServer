//! Server-owned projectile entities (arrows first) replicated to PLAY.
//!
//! Same lifecycle shape as the mob owner: spawn, tick on the shared server
//! tick freezing outside entity-ticking chunks, removal on impact or after
//! a lifetime. Hit detection against players lives in the PLAY tick, which
//! owns the player broadcast.

use crate::entity_ids::EntityIdAllocator;
use horizon_protocol::item::Stack;
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::SystemTime,
};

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
    /// Thrown trident (`ThrownTrident`): Loyalty level read off the thrown
    /// stack, the stack itself for pickup/return, and the arrow state the
    /// return keys on. Other projectiles keep the defaults.
    pub(crate) loyalty: i32,
    /// Channeling trident: lightning on hit during thunder.
    pub(crate) channeling: bool,
    /// Fired from a crossbow (KilledByArrowTrigger).
    pub(crate) from_crossbow: bool,
    pub(crate) return_stack: Option<Stack>,
    /// `ThrownTrident.dealtDamage`: hit an entity, or stuck past 4 ticks.
    pub(crate) dealt_damage: bool,
    /// `AbstractArrow.inGroundTime`: ticks stuck in a block.
    pub(crate) in_ground_time: u64,
    /// `Entity.noPhysics`: a Loyalty trident flying back through blocks.
    pub(crate) no_physics: bool,
    /// The return has started (the return sound plays once).
    pub(crate) returning: bool,
    /// Fishing bobber hooked into an entity (`FishingHook.hookedIn`):
    /// the entity ID it sticks to until retrieved.
    pub(crate) hooked_id: Option<i32>,
    /// `AbstractArrow.pickup`: Multishot side arrows are intangible
    /// (never picked up).
    pub(crate) pickup_allowed: bool,
    /// `Projectile.Owner` UUID, kept across a save/restore so the
    /// owner entity id can be re-resolved when the owner is back;
    /// `owner_id` alone does not survive a restart.
    pub(crate) owner_uuid: Option<u128>,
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
                loyalty: 0,
                channeling: false,
                from_crossbow: false,
                return_stack: None,
                dealt_damage: false,
                in_ground_time: 0,
                no_physics: false,
                returning: false,
                hooked_id: None,
                pickup_allowed: true,
                owner_uuid: None,
            },
        );
        Ok(id)
    }

    /// A projectile read back from its entity chunk; the saved UUID
    /// is kept, the entity id is fresh.
    pub(crate) fn restore(&self, mut projectile: ProjectileEntity) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        projectile.id = id;
        projectile.previous_position = projectile.position;
        store.projectiles.insert(id, projectile);
        Ok(id)
    }

    /// Re-resolve the owner entity id from the saved owner UUID.
    pub(crate) fn set_owner(&self, id: i32, owner_id: i32) {
        if let Some(projectile) = self
            .store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .projectiles
            .get_mut(&id)
        {
            projectile.owner_id = owner_id;
        }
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

    /// Attach the thrown trident's stack and Loyalty level so it can be
    /// picked up stuck or fly back to its owner.
    pub(crate) fn mark_from_crossbow(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.from_crossbow = true;
        }
    }

    pub(crate) fn attach_trident(&self, id: i32, loyalty: i32, channeling: bool, stack: Stack) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.loyalty = loyalty;
            projectile.channeling = channeling;
            projectile.return_stack = Some(stack);
        }
    }

    /// `ThrownTrident.onHitEntity`: dealt its damage and bounces off
    /// (REVERSE deflection scaled by (0.02, 0.2, 0.02)) instead of
    /// despawning like an arrow; Loyalty calls it back from here.
    pub(crate) fn trident_bounce(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.dealt_damage = true;
            projectile.in_ground = false;
            projectile.velocity = [
                projectile.velocity[0] * -0.01,
                projectile.velocity[1] * -0.1,
                projectile.velocity[2] * -0.01,
            ];
        }
    }

    /// `ThrownTrident.tick`'s Loyalty pull toward the owner's eye:
    /// position lifted by the eye gap, velocity damped and accelerated
    /// by 0.05 per level. Returns true on the first returning tick.
    pub(crate) fn loyalty_pull(&self, id: i32, owner_eye: [f64; 3]) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(projectile) = store.projectiles.get_mut(&id) else {
            return false;
        };
        let level = f64::from(projectile.loyalty.max(0));
        let delta = [
            owner_eye[0] - projectile.position[0],
            owner_eye[1] - projectile.position[1],
            owner_eye[2] - projectile.position[2],
        ];
        projectile.position[1] += delta[1] * 0.015 * level;
        let length = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2])
            .sqrt()
            .max(1.0e-9);
        let accel = 0.05 * level;
        for axis in 0..3 {
            projectile.velocity[axis] =
                projectile.velocity[axis] * 0.95 + delta[axis] / length * accel;
        }
        projectile.no_physics = true;
        projectile.in_ground = false;
        let first = !projectile.returning;
        projectile.returning = true;
        first
    }

    /// Set/clear a fishing bobber's hooked entity; hooking zeroes
    /// its velocity, as `FishingHook.onHitEntity` does.
    pub(crate) fn set_pickup_allowed(&self, id: i32, allowed: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.pickup_allowed = allowed;
        }
    }

    pub(crate) fn set_hooked(&self, id: i32, hooked_id: Option<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.hooked_id = hooked_id;
            if hooked_id.is_some() {
                projectile.velocity = [0.0; 3];
                projectile.in_ground = false;
            }
        }
    }

    /// Move a projectile outright (a hooked bobber follows its entity).
    pub(crate) fn set_position(&self, id: i32, position: [f64; 3]) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(projectile) = store.projectiles.get_mut(&id) {
            projectile.previous_position = projectile.position;
            projectile.position = position;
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

    /// Remove entities after their chunks were durably written and parked.
    pub(crate) fn remove_chunks(&self, chunks: &HashSet<(i32, i32)>) {
        if chunks.is_empty() {
            return;
        }
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .projectiles
            .retain(|_, projectile| {
                let chunk = (
                    (projectile.position[0].floor() as i32).div_euclid(16),
                    (projectile.position[2].floor() as i32).div_euclid(16),
                );
                !chunks.contains(&chunk)
            });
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
            // `ThrownTrident.tickDespawn`: a Loyalty trident that can be
            // picked up never despawns stuck, nor mid-return.
            let loyalty_keeps = snapshot.loyalty > 0
                && snapshot.return_stack.is_some()
                && (snapshot.in_ground || snapshot.no_physics);
            if snapshot.age_ticks >= snapshot.life_ticks && !loyalty_keeps {
                store.projectiles.remove(&id);
                continue;
            }
            if snapshot.in_ground && !snapshot.no_physics {
                let projectile = store
                    .projectiles
                    .get_mut(&id)
                    .expect("projectile snapshot remains present");
                projectile.age_ticks = projectile.age_ticks.saturating_add(1);
                projectile.in_ground_time = projectile.in_ground_time.saturating_add(1);
                // `ThrownTrident.tick`: stuck past 4 ticks counts as
                // dealt damage, which is what Loyalty waits for.
                if projectile.in_ground_time > 4 {
                    projectile.dealt_damage = true;
                }
                continue;
            }
            if snapshot.hooked_id.is_some() {
                // A hooked bobber sticks to its entity; the shared
                // tick moves it with the entity, no physics here.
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
            if snapshot.no_physics {
                // Loyalty return: straight by velocity, through blocks,
                // no gravity or drag (`AbstractArrow.tick` noPhysics).
                let wanted = std::array::from_fn(|axis| snapshot.position[axis] + velocity[axis]);
                let Some(_) = move_projectile(&snapshot, wanted)? else {
                    continue;
                };
                let (yaw, pitch) = rotation_from_velocity(velocity);
                let projectile = store
                    .projectiles
                    .get_mut(&id)
                    .expect("projectile snapshot remains present");
                projectile.previous_position = snapshot.position;
                projectile.position = wanted;
                projectile.yaw = yaw;
                projectile.pitch = pitch;
                projectile.age_ticks = projectile.age_ticks.saturating_add(1);
                continue;
            }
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
    fn loyalty_trident_returns_to_owner_eye() {
        let store = ProjectileEntityStore::default();
        let id = store
            .spawn(
                "minecraft:trident",
                [10.0, 64.0, 0.0],
                [0.0; 3],
                8.0,
                7,
                None,
            )
            .unwrap();
        store.attach_trident(id, 3, false, Stack::new(1, 1));
        // Stuck past 4 ticks: dealt damage, Loyalty may call it back.
        store
            .tick(|projectile, _| Ok(Some((projectile.position, true))))
            .unwrap();
        for _ in 0..5 {
            store.tick(|_, wanted| Ok(Some((wanted, false)))).unwrap();
        }
        let stuck = &store.all()[0];
        assert!(stuck.in_ground && stuck.dealt_damage);
        // Pull toward the eye at the origin: first tick reports the
        // return start, velocity accelerates by 0.05 * level.
        assert!(store.loyalty_pull(id, [0.0, 65.62, 0.0]));
        assert!(!store.loyalty_pull(id, [0.0, 65.62, 0.0]));
        let returning = &store.all()[0];
        assert!(returning.no_physics && !returning.in_ground);
        assert!(returning.velocity[0] < -0.1);
        // No-physics flight moves through the clip result untouched.
        let before = returning.position;
        store
            .tick(|projectile, _| Ok(Some((projectile.position, true))))
            .unwrap();
        let flown = &store.all()[0];
        assert!(flown.position[0] < before[0]);
        assert!(!flown.in_ground);
        // Bounce off a hit: dealt damage, reversed and scaled.
        store.trident_bounce(id);
        let bounced = &store.all()[0];
        assert!(bounced.dealt_damage);
        assert!(bounced.velocity[0] > 0.0 && bounced.velocity[0] < 0.01);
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
