//! Minimal server-owned experience-orb lifecycle.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

use crate::entity_ids::EntityIdAllocator;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExperienceOrb {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    pub(crate) position: [f64; 3],
    pub(crate) velocity: [f64; 3],
    pub(crate) value: i32,
    pub(crate) count: u32,
    pub(crate) age: i32,
    pub(crate) on_ground: bool,
    pub(crate) following: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ExperienceOrbTarget {
    pub(crate) id: i32,
    pub(crate) position: [f64; 3],
    pub(crate) attraction_position: [f64; 3],
    pub(crate) alive: bool,
}

fn closest_player_target(
    orb: &ExperienceOrb,
    players: &[ExperienceOrbTarget],
) -> Option<(i32, [f64; 3])> {
    let distance_squared = |position: [f64; 3]| {
        (0..3)
            .map(|axis| (position[axis] - orb.position[axis]).powi(2))
            .sum::<f64>()
    };
    let kept = orb
        .following
        .and_then(|id| players.iter().find(|player| player.id == id))
        .filter(|player| player.alive && distance_squared(player.position) <= 64.0);
    let nearest = kept.or_else(|| {
        players
            .iter()
            .filter(|player| player.alive && distance_squared(player.position) < 64.0)
            .min_by(|a, b| {
                distance_squared(a.position)
                    .total_cmp(&distance_squared(b.position))
                    .then_with(|| a.id.cmp(&b.id))
            })
    });
    nearest.map(|player| (player.id, player.attraction_position))
}

fn merge_ids_match(first: i32, second: i32) -> bool {
    first.abs_diff(second).is_multiple_of(40)
}

fn pull_toward_player(position: [f64; 3], velocity: [f64; 3], target: [f64; 3]) -> [f64; 3] {
    let direction: [f64; 3] = std::array::from_fn(|axis| (target[axis] - position[axis]) / 8.0);
    let length = direction
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    let power = 1.0 - length;
    if power > 0.0 && length > 1e-6 {
        let scale = power * power * 0.1 / length;
        std::array::from_fn(|axis| velocity[axis] + direction[axis] * scale)
    } else {
        velocity
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExperiencePickup {
    pub(crate) id: i32,
    pub(crate) value: u32,
    /// True when this unit was the orb's last `Count` and the entity is gone,
    /// so the session can send `RemoveEntities` in the same tick as the take
    /// animation instead of one sync later.
    pub(crate) exhausted: bool,
    /// Where the orb was taken from, for the observer take animation.
    pub(crate) position: [f64; 3],
}

#[derive(Default)]
struct Store {
    orbs: HashMap<i32, ExperienceOrb>,
}

type OrbCell = (i32, i32, i32);

fn orb_cell(position: [f64; 3]) -> OrbCell {
    (
        position[0].floor() as i32,
        position[1].floor() as i32,
        position[2].floor() as i32,
    )
}

fn remove_from_spatial_index(index: &mut HashMap<OrbCell, Vec<i32>>, cell: OrbCell, id: i32) {
    if let Some(ids) = index.get_mut(&cell) {
        ids.retain(|other| *other != id);
        if ids.is_empty() {
            index.remove(&cell);
        }
    }
}

pub(crate) struct ExperienceOrbStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for ExperienceOrbStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl ExperienceOrbStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    pub(crate) fn spawn_reward<R: horizon_core::random::RandomSource>(
        &self,
        mut reward: u32,
        position: [f64; 3],
        random: &mut R,
    ) -> Result<Vec<i32>, String> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut spawned = Vec::new();
        while reward > 0 {
            let value = horizon_world::level::removal::orb_value(reward);
            let id = self.entity_ids.allocate()?;
            let uuid = ((id as u128) << 64) | (id as u32 as u128);
            let velocity = [
                (random.next_double() * 0.2 - 0.1) * 2.0,
                random.next_double() * 0.2 * 2.0,
                (random.next_double() * 0.2 - 0.1) * 2.0,
            ];
            store.orbs.insert(
                id,
                ExperienceOrb {
                    id,
                    uuid,
                    position,
                    velocity,
                    value: value as i32,
                    count: 1,
                    age: 0,
                    on_ground: false,
                    following: None,
                },
            );
            spawned.push(id);
            reward -= value;
        }
        Ok(spawned)
    }

    /// Restore a saved vanilla experience orb under a new process-local ID.
    pub(crate) fn restore(
        &self,
        uuid: u128,
        position: [f64; 3],
        velocity: [f64; 3],
        value: i32,
        count: u32,
        age: i32,
        on_ground: bool,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        store.orbs.insert(
            id,
            ExperienceOrb {
                id,
                uuid,
                position,
                velocity,
                value,
                count,
                age,
                on_ground,
                following: None,
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<ExperienceOrb> {
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut result: Vec<_> = store.orbs.values().cloned().collect();
        result.sort_unstable_by_key(|orb| orb.id);
        result
    }

    pub(crate) fn remove(&self, id: i32) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .orbs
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
            .orbs
            .retain(|_, orb| {
                let chunk = (
                    (orb.position[0].floor() as i32).div_euclid(16),
                    (orb.position[2].floor() as i32).div_euclid(16),
                );
                !chunks.contains(&chunk)
            });
    }

    pub(crate) fn tick(
        &self,
        players: &[ExperienceOrbTarget],
        mut move_orb: impl FnMut(&ExperienceOrb, [f64; 3]) -> Result<Option<([f64; 3], bool)>, String>,
    ) -> Result<(), String> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<_> = store.orbs.keys().copied().collect();
        ids.sort_unstable();
        // Merges are only scanned every 20 active ticks. Avoid rebuilding and
        // maintaining this O(n) index on ticks where no orb can scan.
        let mut spatial_index: Option<HashMap<OrbCell, Vec<i32>>> = None;
        for id in ids {
            let Some(orb) = store.orbs.get(&id) else {
                continue;
            };
            let mut velocity = orb.velocity;
            velocity[1] -= 0.03;
            let target = closest_player_target(orb, players);
            if let Some((_, position)) = target {
                velocity = pull_toward_player(orb.position, velocity, position);
            }
            let wanted = std::array::from_fn(|axis| orb.position[axis] + velocity[axis]);
            let Some((position, on_ground)) = move_orb(orb, wanted)? else {
                continue;
            };
            let (orb_position, value, scan_for_merges) = {
                let orb = &store.orbs[&id];
                (orb.position, orb.value, orb.age % 20 == 0)
            };
            if scan_for_merges {
                let spatial_index = spatial_index.get_or_insert_with(|| {
                    let mut index: HashMap<OrbCell, Vec<i32>> = HashMap::new();
                    for orb in store.orbs.values() {
                        index
                            .entry(orb_cell(orb.position))
                            .or_default()
                            .push(orb.id);
                    }
                    for nearby in index.values_mut() {
                        nearby.sort_unstable();
                    }
                    index
                });
                let area_min = [
                    orb_position[0] - 0.75,
                    orb_position[1] - 0.5,
                    orb_position[2] - 0.75,
                ];
                let area_max = [
                    orb_position[0] + 0.75,
                    orb_position[1] + 1.0,
                    orb_position[2] + 0.75,
                ];
                let mut absorbed = Vec::new();
                let cell = orb_cell(orb_position);
                let mut nearby_ids = Vec::new();
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            let neighbor = (cell.0 + dx, cell.1 + dy, cell.2 + dz);
                            if let Some(ids) = spatial_index.get(&neighbor) {
                                nearby_ids.extend(ids.iter().copied());
                            }
                        }
                    }
                }
                nearby_ids.sort_unstable();
                nearby_ids.dedup();
                for other_id in nearby_ids {
                    if other_id == id || !merge_ids_match(other_id, id) {
                        continue;
                    }
                    let Some(other) = store.orbs.get(&other_id) else {
                        continue;
                    };
                    if other.value != value {
                        continue;
                    }
                    let other_min = [
                        other.position[0] - 0.25,
                        other.position[1],
                        other.position[2] - 0.25,
                    ];
                    let other_max = [
                        other.position[0] + 0.25,
                        other.position[1] + 0.5,
                        other.position[2] + 0.25,
                    ];
                    if (0..3).all(|axis| {
                        other_min[axis] < area_max[axis] && other_max[axis] > area_min[axis]
                    }) {
                        absorbed.push(other_id);
                    }
                }
                absorbed.sort_unstable();
                if !absorbed.is_empty() {
                    let mut total_count = store.orbs[&id].count;
                    let mut min_age = store.orbs[&id].age;
                    for absorbed_id in &absorbed {
                        if let Some(other) = store.orbs.get(absorbed_id) {
                            total_count = total_count.saturating_add(other.count);
                            min_age = min_age.min(other.age);
                            remove_from_spatial_index(
                                spatial_index,
                                orb_cell(other.position),
                                *absorbed_id,
                            );
                        }
                    }
                    if let Some(orb) = store.orbs.get_mut(&id) {
                        orb.count = total_count;
                        orb.age = min_age;
                    }
                    for absorbed_id in absorbed {
                        store.orbs.remove(&absorbed_id);
                    }
                }
            }
            let Some(orb) = store.orbs.get_mut(&id) else {
                continue;
            };
            let old_cell = orb_cell(orb.position);
            orb.age = orb.age.saturating_add(1);
            orb.position = position;
            orb.on_ground = on_ground;
            orb.following = target.map(|(id, _)| id);
            for axis in [0, 2] {
                if (position[axis] - wanted[axis]).abs() > 1.0e-7 {
                    velocity[axis] = 0.0;
                }
                velocity[axis] *= if on_ground { 0.588 } else { 0.98 };
            }
            if on_ground && wanted[1] != position[1] {
                velocity[1] = 0.0;
            } else {
                velocity[1] *= 0.98;
            }
            orb.velocity = velocity;
            let new_cell = orb_cell(position);
            if let Some(spatial_index) = &mut spatial_index
                && new_cell != old_cell
            {
                remove_from_spatial_index(spatial_index, old_cell, id);
                spatial_index.entry(new_cell).or_default().push(id);
            }
            if orb.age >= 6000 {
                if let Some(spatial_index) = &mut spatial_index {
                    remove_from_spatial_index(spatial_index, new_cell, id);
                }
                store.orbs.remove(&id);
            }
        }
        Ok(())
    }

    pub(crate) fn take_one_for_player(&self, position: [f64; 3]) -> Option<ExperiencePickup> {
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        // `Player.aiStep` inflates the standing player's 0.6×1.8×0.6 box by
        // (1, 0.5, 1) before `ExperienceOrb.playerTouch` tests intersection.
        let pmin = [position[0] - 1.3, position[1] - 0.5, position[2] - 1.3];
        let pmax = [position[0] + 1.3, position[1] + 2.3, position[2] + 1.3];
        let mut ids: Vec<_> = store.orbs.keys().copied().collect();
        ids.sort_unstable();
        let id = ids.into_iter().find(|id| {
            let o = &store.orbs[id];
            let omin = [o.position[0] - 0.25, o.position[1], o.position[2] - 0.25];
            let omax = [
                o.position[0] + 0.25,
                o.position[1] + 0.5,
                o.position[2] + 0.25,
            ];
            (0..3).all(|axis| pmin[axis] < omax[axis] && pmax[axis] > omin[axis])
        })?;
        let orb = store.orbs.get_mut(&id)?;
        let position = orb.position;
        let value = orb.value.max(0) as u32;
        let removed = orb.count <= 1;
        if removed {
            store.orbs.remove(&id);
        } else {
            orb.count -= 1;
        }
        Some(ExperiencePickup {
            id,
            value,
            exhausted: removed,
            position,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_core::random::LegacyRandom;

    #[test]
    fn split_conserves_reward_and_ids_are_distinct() {
        let store = ExperienceOrbStore::default();
        let ids = store
            .spawn_reward(100, [0.0; 3], &mut LegacyRandom::new(42))
            .unwrap();
        let orbs = store.all();
        assert_eq!(
            orbs.iter().map(|orb| orb.value).collect::<Vec<_>>(),
            [73, 17, 7, 3]
        );
        assert_eq!(orbs.iter().map(|orb| orb.value).sum::<i32>(), 100);
        assert_eq!(ids.len(), 4);
        assert!(ids.windows(2).all(|pair| pair[0] != pair[1]));
        assert!(orbs.iter().all(|orb| orb.id > 0));
        assert!(
            orbs.iter()
                .map(|orb| orb.uuid)
                .collect::<std::collections::HashSet<_>>()
                .len()
                == 4
        );
    }

    #[test]
    fn merge_id_cadence_uses_absolute_difference_in_both_directions() {
        assert!(merge_ids_match(1, 41));
        assert!(merge_ids_match(41, 1));
        assert!(!merge_ids_match(1, 40));
    }

    #[test]
    fn orb_keeps_live_target_within_eight_blocks_then_selects_nearest() {
        let store = ExperienceOrbStore::default();
        let id = store
            .spawn_reward(1, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap()[0];
        let mut orb = store.all().remove(0);
        let targets = [
            ExperienceOrbTarget {
                id: 10,
                position: [2.0, 0.0, 0.0],
                attraction_position: [2.0, 1.0, 0.0],
                alive: true,
            },
            ExperienceOrbTarget {
                id: 11,
                position: [7.0, 0.0, 0.0],
                attraction_position: [7.0, 1.0, 0.0],
                alive: true,
            },
            ExperienceOrbTarget {
                id: 12,
                position: [1.0, 0.0, 0.0],
                attraction_position: [1.0, 1.0, 0.0],
                alive: false,
            },
        ];
        assert_eq!(
            closest_player_target(&orb, &targets),
            Some((10, [2.0, 1.0, 0.0]))
        );

        orb.following = Some(11);
        assert_eq!(
            closest_player_target(&orb, &targets),
            Some((11, [7.0, 1.0, 0.0]))
        );

        let mut beyond_range = targets;
        beyond_range[1].position = [8.1, 0.0, 0.0];
        assert_eq!(
            closest_player_target(&orb, &beyond_range),
            Some((10, [2.0, 1.0, 0.0]))
        );
        assert_eq!(id, orb.id);
    }

    #[test]
    fn target_selection_uses_feet_while_homing_uses_attraction_position() {
        let orb = ExperienceOrb {
            id: 1,
            uuid: 1,
            position: [0.0; 3],
            velocity: [0.0; 3],
            value: 1,
            count: 1,
            age: 0,
            on_ground: false,
            following: None,
        };
        let players = [
            ExperienceOrbTarget {
                id: 10,
                position: [1.0, 0.0, 0.0],
                attraction_position: [100.0, 5.0, 0.0],
                alive: true,
            },
            ExperienceOrbTarget {
                id: 11,
                position: [2.0, 0.0, 0.0],
                attraction_position: [0.0, 5.0, 0.0],
                alive: true,
            },
        ];
        assert_eq!(
            closest_player_target(&orb, &players),
            Some((10, [100.0, 5.0, 0.0]))
        );
    }

    #[test]
    fn homing_force_matches_vanilla_distance_falloff_and_tick_velocity() {
        assert_eq!(
            pull_toward_player([0.0; 3], [0.0; 3], [8.0, 0.0, 0.0]),
            [0.0; 3]
        );
        assert_eq!(
            pull_toward_player([0.0; 3], [0.0; 3], [4.0, 0.0, 0.0]),
            [0.025, 0.0, 0.0]
        );

        let store = ExperienceOrbStore::default();
        let id = store
            .spawn_reward(1, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap()[0];
        store
            .store
            .lock()
            .unwrap()
            .orbs
            .get_mut(&id)
            .unwrap()
            .velocity = [0.0; 3];
        let target = ExperienceOrbTarget {
            id: 77,
            position: [4.0, 0.0, 0.0],
            attraction_position: [4.0, 0.0, 0.0],
            alive: true,
        };
        store
            .tick(&[target], |_, wanted| Ok(Some((wanted, false))))
            .unwrap();

        let orb = store.all().remove(0);
        assert_eq!(orb.id, id);
        assert_eq!(orb.following, Some(target.id));
        assert!((orb.position[0] - 0.025).abs() < 1e-12);
        assert!((orb.velocity[0] - 0.025 * 0.98).abs() < 1e-12);
    }

    #[test]
    fn pickup_requires_strict_intersection_and_removes_one_each_call() {
        let store = ExperienceOrbStore::default();
        let ids = store
            .spawn_reward(74, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap();
        assert!(store.take_one_for_player([2.0, 0.0, 0.0]).is_none());
        // The enlarged pickup area reaches the orb from one block away.
        assert_eq!(
            store.take_one_for_player([1.0, 0.0, 0.0]).unwrap().id,
            ids[0]
        );
        assert_eq!(store.take_one_for_player([0.0; 3]).unwrap().id, ids[1]);
        assert!(store.all().is_empty());
    }

    #[test]
    fn pickup_uses_strict_edges_of_the_expanded_player_box() {
        let store = ExperienceOrbStore::default();
        store
            .spawn_reward(1, [0.0; 3], &mut LegacyRandom::new(2))
            .unwrap();
        // At x=1.55 the player's minimum X equals the orb's maximum X (0.25);
        // touching only at the boundary is not an intersection.
        assert!(store.take_one_for_player([1.55, 0.0, 0.0]).is_none());
        assert!(store.take_one_for_player([1.54, 0.0, 0.0]).is_some());
    }

    #[test]
    fn tick_applies_gravity_physics_freeze_and_age_expiry() {
        let store = ExperienceOrbStore::default();
        let id = store
            .spawn_reward(1, [0.0; 3], &mut LegacyRandom::new(7))
            .unwrap()[0];
        let initial_velocity_y = store.all()[0].velocity[1];
        store
            .tick(&[], |_, wanted| Ok(Some((wanted, false))))
            .unwrap();
        let orb = store.all().remove(0);
        assert_eq!(orb.age, 1);
        assert!((orb.position[1] - (initial_velocity_y - 0.03)).abs() < 1e-12);
        assert!((orb.velocity[1] - (initial_velocity_y - 0.03) * 0.98).abs() < 1e-12);
        store.tick(&[], |_, _| Ok(None)).unwrap();
        assert_eq!(store.all()[0].age, 1);
        {
            let mut inner = store.store.lock().unwrap();
            inner.orbs.get_mut(&id).unwrap().age = 5999;
        }
        store
            .tick(&[], |_, wanted| Ok(Some((wanted, false))))
            .unwrap();
        assert!(store.all().is_empty());
    }

    #[test]
    fn tick_merges_matching_orbs_and_each_pickup_consumes_one_count() {
        let ids = EntityIdAllocator::default();
        let store = ExperienceOrbStore::with_allocator(ids.clone());
        let first = store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap()[0];
        for _ in 0..39 {
            ids.allocate().unwrap();
        }
        let second = store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(2))
            .unwrap()[0];
        assert_eq!(second - first, 40);

        store
            .tick(&[], |_, wanted| Ok(Some((wanted, false))))
            .unwrap();

        let merged = store.all();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, first);
        assert_eq!(merged[0].value, 3);
        assert_eq!(merged[0].count, 2);
        let partial = store.take_one_for_player([0.0; 3]).unwrap();
        assert_eq!(
            (partial.id, partial.value, partial.exhausted),
            (first, 3, false)
        );
        assert_eq!(store.all().len(), 1);
        assert_eq!(store.all()[0].id, first, "runtime entity id remains stable");
        assert_eq!(store.all()[0].count, 1);
        let last = store.take_one_for_player([0.0; 3]).unwrap();
        assert_eq!((last.id, last.value, last.exhausted), (first, 3, true));
        assert!(store.all().is_empty());
    }

    #[test]
    fn tick_does_not_merge_orbs_before_the_twenty_tick_scan() {
        let ids = EntityIdAllocator::default();
        let store = ExperienceOrbStore::with_allocator(ids.clone());
        let first = store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap()[0];
        for _ in 0..39 {
            ids.allocate().unwrap();
        }
        let second = store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(2))
            .unwrap()[0];
        {
            let mut inner = store.store.lock().unwrap();
            inner.orbs.get_mut(&first).unwrap().age = 1;
            inner.orbs.get_mut(&second).unwrap().age = 1;
        }

        store
            .tick(&[], |_, wanted| Ok(Some((wanted, false))))
            .unwrap();

        assert_eq!(store.all().len(), 2);
    }

    #[test]
    fn tick_does_not_merge_or_advance_orbs_when_the_chunk_is_inactive() {
        let ids = EntityIdAllocator::default();
        let store = ExperienceOrbStore::with_allocator(ids.clone());
        let first = store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(1))
            .unwrap()[0];
        for _ in 0..39 {
            ids.allocate().unwrap();
        }
        store
            .spawn_reward(3, [0.0; 3], &mut LegacyRandom::new(2))
            .unwrap();

        store.tick(&[], |_, _| Ok(None)).unwrap();

        let orbs = store.all();
        assert_eq!(orbs.len(), 2);
        assert!(orbs.iter().all(|orb| orb.age == 0 && orb.count == 1));
        assert_eq!(orbs[0].id, first);
    }

    #[test]
    fn item_entities_and_experience_orbs_share_one_global_id_allocator() {
        let ids = EntityIdAllocator::default();
        let items = crate::item_entity::ItemEntityStore::with_allocator(ids.clone());
        let orbs = ExperienceOrbStore::with_allocator(ids);
        let item_id = items
            .spawn(horizon_protocol::item::Stack::new(1, 1), [0.0; 3], [0.0; 3])
            .unwrap();
        let orb_id = orbs
            .spawn_reward(1, [0.0; 3], &mut LegacyRandom::new(2))
            .unwrap()[0];
        assert_eq!(item_id, 1);
        assert_eq!(orb_id, item_id + 1);
    }
}
