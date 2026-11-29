//! Server-owned experience orb entities replicated to PLAY clients.
//!
//! Each orb has a value (XP points), a position, velocity, gravity and a
//! pickup radius. Orbs within 0.5 blocks of each other merge on spawn.
//! They expire after 6000 ticks (5 minutes) like vanilla.

use std::{collections::HashMap, sync::Mutex, time::SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct XpOrb {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    pub(crate) value: i32,
    pub(crate) position: [f64; 3],
    pub(crate) velocity: [f64; 3],
    pub(crate) age: u32,
    pub(crate) on_ground: bool,
}

#[derive(Default)]
struct Store {
    next_id: i32,
    orbs: HashMap<i32, XpOrb>,
}

#[derive(Default)]
pub(crate) struct XpOrbStore {
    store: Mutex<Store>,
}

impl XpOrbStore {
    /// Spawn one orb. Merges with any existing orb within 0.5 blocks.
    pub(crate) fn spawn(&self, value: i32, position: [f64; 3]) -> Result<i32, String> {
        if value <= 0 {
            return Ok(-1);
        }
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        // Merge with nearby orb if one exists.
        for orb in store.orbs.values_mut() {
            let dist_sq: f64 = (0..3)
                .map(|i| (orb.position[i] - position[i]).powi(2))
                .sum();
            if dist_sq <= 0.25 {
                orb.value += value;
                return Ok(orb.id);
            }
        }
        // Spawn new orb.
        let id = store.next_id.max(2_000_000);
        store.next_id = id
            .checked_add(1)
            .ok_or_else(|| "PLAY XP orb ID space exhausted".to_owned())?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(13) ^ (id as u128).wrapping_mul(0x6c62272e07bb0142);
        store.orbs.insert(
            id,
            XpOrb {
                id,
                uuid,
                value,
                position,
                velocity: [0.0, 0.2, 0.0],
                age: 0,
                on_ground: false,
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<XpOrb> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .orbs
            .values()
            .cloned()
            .collect()
    }

    /// Advance orbs one tick (gravity + friction, expire at 6000 ticks).
    pub(crate) fn tick(
        &self,
        mut move_orb: impl FnMut(&XpOrb, [f64; 3]) -> Result<Option<([f64; 3], bool)>, String>,
    ) -> Result<(), String> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<i32> = store.orbs.keys().copied().collect();
        for id in ids {
            let Some(orb) = store.orbs.get_mut(&id) else {
                continue;
            };
            let mut vel = orb.velocity;
            vel[1] -= 0.03; // XP orb gravity (lighter than items)
            let wanted = std::array::from_fn(|i| orb.position[i] + vel[i]);
            let Some((pos, grounded)) = move_orb(orb, wanted)? else {
                continue;
            };
            orb.age = orb.age.saturating_add(1);
            orb.position = pos;
            orb.on_ground = grounded;
            for axis in [0usize, 2] {
                if (pos[axis] - wanted[axis]).abs() > 1e-7 {
                    vel[axis] = 0.0;
                }
                vel[axis] *= if grounded { 0.588 } else { 0.98 };
            }
            if grounded && wanted[1] != pos[1] {
                vel[1] = 0.0;
            } else {
                vel[1] *= 0.98;
            }
            orb.velocity = vel;
            if orb.age >= 6000 {
                store.orbs.remove(&id);
            }
        }
        Ok(())
    }

    /// Collect orbs within pickup radius (~1.5 blocks) of the player.
    /// Returns (orb_id, xp_value) pairs for each collected orb.
    pub(crate) fn collect_near(&self, player_pos: [f64; 3]) -> Vec<(i32, i32)> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let ids: Vec<i32> = store.orbs.keys().copied().collect();
        let mut collected = Vec::new();
        for id in ids {
            let Some(orb) = store.orbs.get(&id) else {
                continue;
            };
            let dist_sq: f64 = (0..3)
                .map(|i| (orb.position[i] - player_pos[i]).powi(2))
                .sum();
            if dist_sq <= 2.25 {
                // 1.5 blocks radius squared
                collected.push((id, orb.value));
                store.orbs.remove(&id);
            }
        }
        collected
    }
}
