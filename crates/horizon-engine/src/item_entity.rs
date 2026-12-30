//! Server-owned item entities replicated to PLAY clients.

use crate::{entity_ids::EntityIdAllocator, inventory::PlayerInventory};
use horizon_protocol::item::{Component, Stack, component};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DroppedItem {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    pub(crate) stack: Stack,
    pub(crate) position: [f64; 3],
    pub(crate) velocity: [f64; 3],
    pub(crate) age: i32,
    pub(crate) ticks: u32,
    pub(crate) pickup_delay: i64,
    pub(crate) on_ground: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ItemPickup {
    pub(crate) id: i32,
    pub(crate) amount: i32,
    /// Where the item was taken from, for the observer take animation.
    pub(crate) position: [f64; 3],
}

#[derive(Default)]
struct Store {
    items: HashMap<i32, DroppedItem>,
}

type ItemCell = (i32, i32, i32);

fn item_cell(position: [f64; 3]) -> ItemCell {
    (
        position[0].floor() as i32,
        position[1].floor() as i32,
        position[2].floor() as i32,
    )
}

fn remove_from_index(index: &mut HashMap<ItemCell, Vec<i32>>, cell: ItemCell, id: i32) {
    if let Some(ids) = index.get_mut(&cell) {
        ids.retain(|other| *other != id);
        if ids.is_empty() {
            index.remove(&cell);
        }
    }
}

fn item_bounds(position: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    (
        [position[0] - 0.125, position[1], position[2] - 0.125],
        [position[0] + 0.125, position[1] + 0.25, position[2] + 0.125],
    )
}

fn merge_area(position: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let (mut min, mut max) = item_bounds(position);
    for axis in [0, 2] {
        min[axis] -= 0.5;
        max[axis] += 0.5;
    }
    (min, max)
}

fn item_intersects_merge_area(position: [f64; 3], area: ([f64; 3], [f64; 3])) -> bool {
    let (min, max) = item_bounds(position);
    (0..3).all(|axis| min[axis] < area.1[axis] && max[axis] > area.0[axis])
}

fn max_stack_size(stack: &Stack, default: i32) -> i32 {
    match stack.component(component::MAX_STACK_SIZE) {
        Some(Component::Int(value)) => (*value).clamp(1, 99),
        Some(_) => 1,
        None if stack.removed.contains(&component::MAX_STACK_SIZE) => 1,
        None => default.clamp(1, 99),
    }
}

fn same_item_and_components(first: &Stack, second: &Stack) -> bool {
    if first.item != second.item || first.added.len() != second.added.len() {
        return false;
    }
    let mut first_added = first.added.iter().collect::<Vec<_>>();
    let mut second_added = second.added.iter().collect::<Vec<_>>();
    first_added.sort_unstable_by_key(|(kind, _)| *kind);
    second_added.sort_unstable_by_key(|(kind, _)| *kind);
    let mut first_removed = first.removed.clone();
    let mut second_removed = second.removed.clone();
    first_removed.sort_unstable();
    second_removed.sort_unstable();
    first_added == second_added && first_removed == second_removed
}

fn is_mergeable(item: &DroppedItem, age: i32, max_stack: i32) -> bool {
    item.pickup_delay != i64::from(i16::MAX)
        && item.pickup_delay != i64::from(u32::MAX)
        && age < 6000
        && (item.stack.count as i64) < i64::from(max_stack)
}

/// Server-owned item-entity lifecycle shared by PLAY sessions.
pub(crate) struct ItemEntityStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for ItemEntityStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl ItemEntityStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    pub(crate) fn spawn(
        &self,
        stack: Stack,
        position: [f64; 3],
        velocity: [f64; 3],
    ) -> Result<i32, String> {
        self.spawn_with_pickup_delay(stack, position, velocity, 10)
    }

    /// Spawn with a caller-selected pickup delay. Player-thrown items use 40
    /// ticks; ordinary block loot keeps the vanilla 10-tick delay.
    pub(crate) fn spawn_with_pickup_delay(
        &self,
        stack: Stack,
        position: [f64; 3],
        velocity: [f64; 3],
        pickup_delay: u32,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(29) ^ (id as u128).wrapping_mul(0x9e3779b97f4a7c15);
        store.items.insert(
            id,
            DroppedItem {
                id,
                uuid,
                stack,
                position,
                velocity,
                age: 0,
                ticks: 0,
                pickup_delay: i64::from(pickup_delay),
                on_ground: false,
            },
        );
        Ok(id)
    }

    /// Restore a saved vanilla item entity with a fresh runtime entity ID and
    /// its persistent UUID. Network IDs are process-local; UUID is world data.
    pub(crate) fn restore(
        &self,
        stack: Stack,
        position: [f64; 3],
        velocity: [f64; 3],
        uuid: u128,
        age: i32,
        pickup_delay: i64,
        on_ground: bool,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        store.items.insert(
            id,
            DroppedItem {
                id,
                uuid,
                stack,
                position,
                velocity,
                age,
                ticks: 0,
                pickup_delay,
                on_ground,
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<DroppedItem> {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .items
            .values()
            .cloned()
            .collect()
    }

    /// Remove entities after their chunks were durably written and parked.
    pub(crate) fn remove_chunks(&self, chunks: &HashSet<(i32, i32)>) {
        if chunks.is_empty() {
            return;
        }
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .items
            .retain(|_, item| {
                let chunk = (
                    (item.position[0].floor() as i32).div_euclid(16),
                    (item.position[2].floor() as i32).div_euclid(16),
                );
                !chunks.contains(&chunk)
            });
    }

    /// Advance loaded item entities once on the shared server tick. Returning
    /// `None` from `move_item` means the entity's collision chunks are not
    /// resident; vanilla also freezes entities outside entity-ticking chunks.
    #[cfg(test)]
    pub(crate) fn tick(
        &self,
        move_item: impl FnMut(&DroppedItem, [f64; 3]) -> Result<Option<([f64; 3], bool)>, String>,
    ) -> Result<(), String> {
        self.tick_with_stack(move_item, |_| 64)
    }

    /// Tick and merge loaded items using their stack size from server data.
    /// The spatial index is created only when an entity reaches its merge
    /// cadence, avoiding a full index build on ordinary ticks.
    pub(crate) fn tick_with_stack(
        &self,
        mut move_item: impl FnMut(&DroppedItem, [f64; 3]) -> Result<Option<([f64; 3], bool)>, String>,
        mut default_max_stack: impl FnMut(&Stack) -> i32,
    ) -> Result<(), String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut ids: Vec<_> = store.items.keys().copied().collect();
        ids.sort_unstable();
        let mut spatial_index: Option<HashMap<ItemCell, Vec<i32>>> = None;
        for id in ids {
            let Some(snapshot) = store.items.get(&id) else {
                continue;
            };
            let mut velocity = snapshot.velocity;
            velocity[1] -= 0.04;
            let wanted = std::array::from_fn(|axis| snapshot.position[axis] + velocity[axis]);
            let old_position = snapshot.position;
            let Some((position, on_ground)) = move_item(snapshot, wanted)? else {
                continue;
            };
            let (age, ticks, pickup_delay) = {
                let item = store
                    .items
                    .get_mut(&id)
                    .expect("item snapshot remains present");
                item.age = item.age.saturating_add(1);
                item.ticks = item.ticks.saturating_add(1);
                if item.pickup_delay > 0
                    && item.pickup_delay != i64::from(i16::MAX)
                    && item.pickup_delay != i64::from(u32::MAX)
                {
                    item.pickup_delay -= 1;
                }
                item.position = position;
                item.on_ground = on_ground;
                (item.age, item.ticks, item.pickup_delay)
            };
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
            store
                .items
                .get_mut(&id)
                .expect("item snapshot remains present")
                .velocity = velocity;

            if let Some(index) = &mut spatial_index {
                let old_cell = item_cell(old_position);
                let new_cell = item_cell(position);
                if old_cell != new_cell {
                    remove_from_index(index, old_cell, id);
                    index.entry(new_cell).or_default().push(id);
                }
            }

            let moved_block =
                (0..3).any(|axis| old_position[axis].floor() != position[axis].floor());
            let interval = if moved_block { 2 } else { 40 };
            if ticks.is_multiple_of(interval)
                && ticks > 0
                && age.saturating_sub(1) < 6000
                && pickup_delay != i64::from(i16::MAX)
                && pickup_delay != i64::from(u32::MAX)
            {
                let index = spatial_index.get_or_insert_with(|| {
                    let mut index: HashMap<ItemCell, Vec<i32>> = HashMap::new();
                    for item in store.items.values() {
                        index
                            .entry(item_cell(item.position))
                            .or_default()
                            .push(item.id);
                    }
                    for ids in index.values_mut() {
                        ids.sort_unstable();
                    }
                    index
                });
                let area = merge_area(position);
                let mut nearby = Vec::new();
                let lo = [
                    (area.0[0] - 0.125).floor() as i32,
                    (area.0[1] - 0.25).floor() as i32,
                    (area.0[2] - 0.125).floor() as i32,
                ];
                let hi = [
                    (area.1[0] + 0.125).floor() as i32,
                    area.1[1].floor() as i32,
                    (area.1[2] + 0.125).floor() as i32,
                ];
                for x in lo[0]..=hi[0] {
                    for y in lo[1]..=hi[1] {
                        for z in lo[2]..=hi[2] {
                            if let Some(ids) = index.get(&(x, y, z)) {
                                nearby.extend(ids.iter().copied());
                            }
                        }
                    }
                }
                nearby.sort_unstable();
                nearby.dedup();
                for other_id in nearby {
                    if other_id == id {
                        continue;
                    }
                    let Some(current) = store.items.get(&id) else {
                        break;
                    };
                    let current_max =
                        max_stack_size(&current.stack, default_max_stack(&current.stack));
                    let current_age = current.age.saturating_sub(1);
                    if !is_mergeable(current, current_age, current_max) {
                        break;
                    }
                    let Some(other) = store.items.get(&other_id) else {
                        continue;
                    };
                    let other_max = max_stack_size(&other.stack, default_max_stack(&other.stack));
                    if !is_mergeable(other, other.age, other_max)
                        || !item_intersects_merge_area(other.position, area)
                        || !same_item_and_components(&current.stack, &other.stack)
                    {
                        continue;
                    }
                    let (to_id, from_id) = if other.stack.count < current.stack.count {
                        (id, other_id)
                    } else {
                        (other_id, id)
                    };
                    let (to_count, from_count, to_limit) = {
                        let to = &store.items[&to_id];
                        let from = &store.items[&from_id];
                        (
                            to.stack.count,
                            from.stack.count,
                            max_stack_size(&to.stack, default_max_stack(&to.stack)).min(64),
                        )
                    };
                    let room = i64::from(to_limit) - i64::from(to_count);
                    let moved = room.min(i64::from(from_count)).max(0);
                    if moved == 0 {
                        continue;
                    }
                    let from_age = if from_id == id {
                        current_age
                    } else {
                        store.items[&from_id].age
                    };
                    let to_age = if to_id == id {
                        current_age
                    } else {
                        store.items[&to_id].age
                    };
                    let merged_age = from_age.min(to_age) + i32::from(to_id == id);
                    let from_delay = store.items[&from_id].pickup_delay;
                    let to = store.items.get_mut(&to_id).expect("merge target exists");
                    to.stack.count = (i64::from(to_count) + moved) as i32;
                    to.pickup_delay = to.pickup_delay.max(from_delay);
                    to.age = merged_age;
                    let from = store.items.get_mut(&from_id).expect("merge source exists");
                    from.stack.count = (i64::from(from_count) - moved) as i32;
                    if from.stack.count <= 0 {
                        let removed = store
                            .items
                            .remove(&from_id)
                            .expect("empty merge source exists");
                        remove_from_index(index, item_cell(removed.position), from_id);
                    }
                }
            }
            if store.items.get(&id).is_some_and(|item| item.age >= 6000) {
                if let Some(index) = &mut spatial_index {
                    remove_from_index(index, item_cell(position), id);
                }
                store.items.remove(&id);
            }
        }
        Ok(())
    }

    /// Atomically transfer nearby eligible stacks into the player's inventory.
    /// The store lock arbitrates competing player pickups of the same entity.
    pub(crate) fn collect_near(
        &self,
        player_position: [f64; 3],
        inventory: &mut PlayerInventory,
        mut max_stack: impl FnMut(&Stack) -> i32,
    ) -> Vec<ItemPickup> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut ids: Vec<_> = store.items.keys().copied().collect();
        ids.sort_unstable();
        let player_min = [
            player_position[0] - 0.3,
            player_position[1],
            player_position[2] - 0.3,
        ];
        let player_max = [
            player_position[0] + 0.3,
            player_position[1] + 1.8,
            player_position[2] + 0.3,
        ];
        let mut picked = Vec::new();
        for id in ids {
            let Some(item) = store.items.get_mut(&id) else {
                continue;
            };
            if item.pickup_delay != 0 {
                continue;
            }
            let item_min = [
                item.position[0] - 0.125,
                item.position[1],
                item.position[2] - 0.125,
            ];
            let item_max = [
                item.position[0] + 0.125,
                item.position[1] + 0.25,
                item.position[2] + 0.125,
            ];
            let distance_squared = (0..3)
                .map(|axis| {
                    let separation = (player_min[axis] - item_max[axis])
                        .max(item_min[axis] - player_max[axis])
                        .max(0.0);
                    separation * separation
                })
                .sum::<f64>();
            if distance_squared > 1.0 {
                continue;
            }
            let moved = inventory.add_stack(&item.stack, max_stack(&item.stack));
            if moved <= 0 {
                continue;
            }
            item.stack.count -= moved;
            picked.push(ItemPickup {
                id,
                amount: moved,
                position: item.position,
            });
        }
        store.items.retain(|_, item| item.stack.count > 0);
        picked
    }

    /// Add velocity outright (a fishing hook pulling the item).
    pub(crate) fn add_velocity(&self, id: i32, delta: [f64; 3]) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.items.get_mut(&id) {
            Some(item) => {
                for axis in 0..3 {
                    item.velocity[axis] += delta[axis];
                }
                item.on_ground = false;
                true
            }
            None => false,
        }
    }

    pub(crate) fn remove(&self, id: i32) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .items
            .remove(&id)
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_entity_owner_allocates_distinct_replicable_ids() {
        let store = ItemEntityStore::default();
        let stack = Stack::new(1, 1);
        let first = store
            .spawn(stack.clone(), [1.5, 64.0, -2.5], [0.0, 0.2, 0.0])
            .unwrap();
        let second = store
            .spawn(stack, [2.5, 64.0, -2.5], [0.0, 0.2, 0.0])
            .unwrap();
        assert_ne!(first, second);
        let items = store.all();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item.id > 0));
        assert!(store.remove(first));
        assert!(!store.remove(first));
        assert_eq!(store.all().len(), 1);
    }

    #[test]
    fn item_tick_counts_pickup_delay_and_collection_updates_inventory_atomically() {
        let store = ItemEntityStore::default();
        let id = store
            .spawn(Stack::new(4, 3), [0.5, 64.0, 0.5], [0.0, 0.0, 0.0])
            .unwrap();
        for _ in 0..10 {
            store
                .tick(|item, _| Ok(Some((item.position, true))))
                .unwrap();
        }
        assert_eq!(store.all()[0].pickup_delay, 0);
        let mut inventory = PlayerInventory::default();
        let pickups = store.collect_near([0.5, 65.0, 0.5], &mut inventory, |_| 64);
        assert_eq!(
            pickups,
            vec![ItemPickup {
                id,
                amount: 3,
                position: [0.5, 64.0, 0.5]
            }]
        );
        assert!(store.all().is_empty());
        // Pickup uses vanilla Inventory.add storage order: hotbar first.
        assert_eq!(inventory.content_packet().items[36], Some(Stack::new(4, 3)));
    }

    #[test]
    fn restored_negative_pickup_delay_is_not_normalized_to_collectible_zero() {
        let store = ItemEntityStore::default();
        store
            .restore(
                Stack::new(4, 1),
                [0.5, 64.0, 0.5],
                [0.0; 3],
                0x1234,
                0,
                -1,
                false,
            )
            .unwrap();
        store
            .tick(|item, _| Ok(Some((item.position, true))))
            .unwrap();
        assert_eq!(store.all()[0].pickup_delay, -1);
        let mut inventory = PlayerInventory::default();
        assert!(
            store
                .collect_near([0.5, 65.0, 0.5], &mut inventory, |_| 64)
                .is_empty()
        );
        assert_eq!(store.all()[0].pickup_delay, -1);
    }

    #[test]
    fn positive_pickup_delay_decrements_only_on_entity_tick_then_allows_collection() {
        let store = ItemEntityStore::default();
        let id = store
            .restore(
                Stack::new(4, 1),
                [0.5, 64.0, 0.5],
                [0.0; 3],
                0x5678,
                0,
                1,
                false,
            )
            .unwrap();
        let mut inventory = PlayerInventory::default();
        assert!(
            store
                .collect_near([0.5, 65.0, 0.5], &mut inventory, |_| 64)
                .is_empty()
        );

        store.tick(|_, _| Ok(None)).unwrap();
        assert_eq!(store.all()[0].pickup_delay, 1);
        assert!(
            store
                .collect_near([0.5, 65.0, 0.5], &mut inventory, |_| 64)
                .is_empty()
        );

        store
            .tick(|item, _| Ok(Some((item.position, true))))
            .unwrap();
        assert_eq!(store.all()[0].pickup_delay, 0);
        assert_eq!(
            store.collect_near([0.5, 65.0, 0.5], &mut inventory, |_| 64),
            vec![ItemPickup {
                id,
                amount: 1,
                position: [0.5, 64.0, 0.5]
            }]
        );
        assert!(store.all().is_empty());
    }

    #[test]
    fn stationary_items_merge_on_forty_tick_cadence_and_preserve_stack_components() {
        let store = ItemEntityStore::default();
        let mut first = Stack::new(4, 30);
        first.added.push((component::RARITY, Component::Int(2)));
        first
            .added
            .push((component::MAX_STACK_SIZE, Component::Int(64)));
        let mut second = Stack::new(4, 20);
        second
            .added
            .push((component::MAX_STACK_SIZE, Component::Int(64)));
        second.added.push((component::RARITY, Component::Int(2)));
        let first_id = store
            .spawn_with_pickup_delay(first, [0.5, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        let second_id = store
            .spawn_with_pickup_delay(second, [0.6, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        {
            let mut inner = store.store.lock().unwrap();
            for item in inner.items.values_mut() {
                item.age = 39;
                item.ticks = 39;
            }
        }

        store
            .tick_with_stack(|item, _| Ok(Some((item.position, true))), |_| 64)
            .unwrap();

        let items = store.all();
        assert_eq!(items.len(), 1);
        assert!(items[0].id == first_id || items[0].id == second_id);
        assert_eq!(items[0].stack.count, 50);
        assert_eq!(items[0].age, 40);
        assert_eq!(
            items[0].stack.component(component::RARITY),
            Some(&Component::Int(2))
        );
    }

    #[test]
    fn moving_items_merge_every_two_ticks_and_partial_transfer_keeps_remainder() {
        let store = ItemEntityStore::default();
        let first = store
            .spawn_with_pickup_delay(Stack::new(4, 40), [0.5, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        store
            .spawn_with_pickup_delay(Stack::new(4, 40), [1.5, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        {
            let mut inner = store.store.lock().unwrap();
            inner.items.get_mut(&first).unwrap().ticks = 1;
        }

        store
            .tick_with_stack(
                |item, _| {
                    let position = if item.id == first {
                        [1.5, 64.0, 0.5]
                    } else {
                        item.position
                    };
                    Ok(Some((position, true)))
                },
                |_| 64,
            )
            .unwrap();

        let items = store.all();
        assert_eq!(items.len(), 2);
        let mut counts = items
            .iter()
            .map(|item| item.stack.count)
            .collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(counts, [16, 64]);
    }

    #[test]
    fn lazy_spatial_index_finds_adjacent_cell_but_rejects_touching_boxes() {
        let store = ItemEntityStore::default();
        store
            .spawn_with_pickup_delay(Stack::new(4, 1), [0.99, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        store
            .spawn_with_pickup_delay(Stack::new(4, 1), [1.72, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        {
            let mut inner = store.store.lock().unwrap();
            for item in inner.items.values_mut() {
                item.age = 39;
                item.ticks = 39;
            }
        }
        store
            .tick_with_stack(|item, _| Ok(Some((item.position, true))), |_| 64)
            .unwrap();
        let merged = store.all();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].stack.count, 2);

        let separated = ItemEntityStore::default();
        separated
            .spawn_with_pickup_delay(Stack::new(4, 1), [0.99, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        separated
            .spawn_with_pickup_delay(Stack::new(4, 1), [1.74, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        {
            let mut inner = separated.store.lock().unwrap();
            for item in inner.items.values_mut() {
                item.age = 39;
                item.ticks = 39;
            }
        }
        separated
            .tick_with_stack(|item, _| Ok(Some((item.position, true))), |_| 64)
            .unwrap();
        assert_eq!(separated.all().len(), 2);
    }

    #[test]
    fn overstacked_target_never_causes_negative_merge_transfer() {
        let store = ItemEntityStore::default();
        let mut larger = Stack::new(4, 70);
        larger
            .added
            .push((component::MAX_STACK_SIZE, Component::Int(99)));
        let mut smaller = Stack::new(4, 60);
        smaller
            .added
            .push((component::MAX_STACK_SIZE, Component::Int(99)));
        let large_id = store
            .spawn_with_pickup_delay(larger, [0.5, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        let small_id = store
            .spawn_with_pickup_delay(smaller, [0.6, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        {
            let mut inner = store.store.lock().unwrap();
            for item in inner.items.values_mut() {
                item.age = 39;
                item.ticks = 39;
            }
        }

        store
            .tick_with_stack(|item, _| Ok(Some((item.position, true))), |_| 64)
            .unwrap();

        let items = store.all();
        assert_eq!(items.len(), 2);
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == large_id)
                .unwrap()
                .stack
                .count,
            70
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == small_id)
                .unwrap()
                .stack
                .count,
            60
        );
    }

    #[test]
    fn item_stacks_with_different_components_or_infinite_delay_do_not_merge() {
        let store = ItemEntityStore::default();
        let mut first_stack = Stack::new(4, 1);
        first_stack
            .added
            .push((component::RARITY, Component::Int(1)));
        let mut other_stack = Stack::new(4, 1);
        other_stack
            .added
            .push((component::RARITY, Component::Int(2)));
        let first = store
            .spawn_with_pickup_delay(first_stack, [0.5, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        let second = store
            .spawn_with_pickup_delay(other_stack, [0.6, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        let third = store
            .spawn_with_pickup_delay(Stack::new(4, 1), [0.7, 64.0, 0.5], [0.0; 3], u32::MAX)
            .unwrap();
        let fourth = store
            .spawn_with_pickup_delay(Stack::new(4, 1), [0.8, 64.0, 0.5], [0.0; 3], 0)
            .unwrap();
        let fifth = store
            .spawn_with_pickup_delay(
                Stack::new(4, 1),
                [0.9, 64.0, 0.5],
                [0.0; 3],
                i16::MAX as u32,
            )
            .unwrap();
        {
            let mut inner = store.store.lock().unwrap();
            for item in inner.items.values_mut() {
                item.age = 39;
                item.ticks = 39;
            }
        }

        store
            .tick_with_stack(|item, _| Ok(Some((item.position, true))), |_| 64)
            .unwrap();

        let items = store.all();
        assert_eq!(items.len(), 5);
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == first)
                .unwrap()
                .stack
                .count,
            1
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == second)
                .unwrap()
                .stack
                .count,
            1
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == third)
                .unwrap()
                .pickup_delay,
            i64::from(u32::MAX)
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == fourth)
                .unwrap()
                .stack
                .count,
            1
        );
        assert_eq!(
            items
                .iter()
                .find(|item| item.id == fifth)
                .unwrap()
                .pickup_delay,
            i64::from(i16::MAX)
        );
    }
}
