//! Server-owned item frames (`ItemFrame` / `GlowItemFrame`, the hanging
//! entities a filled map can hang in), replicated to PLAY.
//!
//! Same lifecycle shape as the other entity owners: spawn, restore from the
//! entity chunk, removal on break or chunk unload. The frame's own tick
//! (`BlockAttachedEntity.tick`: the survives check every 100 ticks) runs in
//! the shared PLAY tick, which owns the resident level the check reads.

use crate::entity_ids::EntityIdAllocator;
use horizon_protocol::item::Stack;
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ItemFrameEntity {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    /// The block the frame hangs in (`block_pos`).
    pub(crate) pos: [i32; 3],
    /// `Direction.get3DDataValue`: down 0, up 1, north 2, south 3, west 4,
    /// east 5 — the direction the frame faces, away from its support.
    pub(crate) facing: u8,
    pub(crate) glow: bool,
    /// The framed stack, always count 1 (`ItemFrame.setItem`).
    pub(crate) item: Option<Stack>,
    /// `ItemRotation`, a Java `% 8` remainder, so -7..=7 in 45-degree steps.
    pub(crate) rotation: i8,
    pub(crate) drop_chance: f32,
    pub(crate) fixed: bool,
    pub(crate) invisible: bool,
    /// Ticks since the last survives check (`checkInterval`).
    pub(crate) check_interval: u32,
    /// Name from the placed frame item / saved `CustomName`.
    pub(crate) custom_name: Option<String>,
}

impl ItemFrameEntity {
    pub(crate) fn kind(&self) -> &'static str {
        if self.glow {
            "minecraft:glow_item_frame"
        } else {
            "minecraft:item_frame"
        }
    }

    /// The facing direction's step, away from the support block.
    pub(crate) fn step(&self) -> [i32; 3] {
        [
            [0, -1, 0],
            [0, 1, 0],
            [0, 0, -1],
            [0, 0, 1],
            [-1, 0, 0],
            [1, 0, 0],
        ][usize::from(self.facing.min(5))]
    }

    /// `ItemFrame.createBoundingBox` without a framed map: (min, max). The
    /// box sits against the support face: 0.75 wide, 0.0625 deep.
    pub(crate) fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        let s = self.step().map(f64::from);
        let c: [f64; 3] = std::array::from_fn(|i| f64::from(self.pos[i]) + 0.5 - s[i] * 0.46875);
        let size: [f64; 3] = std::array::from_fn(|i| if s[i] != 0.0 { 0.0625 } else { 0.75 });
        (
            std::array::from_fn(|i| c[i] - size[i] / 2.0),
            std::array::from_fn(|i| c[i] + size[i] / 2.0),
        )
    }

    /// The entity position vanilla saves and spawns with: the bounds centre.
    pub(crate) fn center(&self) -> [f64; 3] {
        let (lo, hi) = self.bounds();
        std::array::from_fn(|i| (lo[i] + hi[i]) / 2.0)
    }

    /// `ItemFrame.getAnalogOutput`: 0 empty, else 1 + the rotation step.
    /// Synced into the resident level each shared tick so comparators
    /// behind a conductor read it (`item_frame_analog_output`).
    pub(crate) fn analog_output(&self) -> i32 {
        if self.item.is_none() {
            0
        } else {
            1 + i32::from(self.rotation.rem_euclid(8))
        }
    }
}

#[derive(Default)]
struct Store {
    frames: HashMap<i32, ItemFrameEntity>,
}

pub(crate) struct FrameEntityStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for FrameEntityStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl FrameEntityStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// `ItemFrameItem.useOn`'s new frame: empty, unrotated, drop chance 1.
    pub(crate) fn spawn(&self, pos: [i32; 3], facing: u8, glow: bool) -> Result<i32, String> {
        let mut store = self.lock();
        let id = self.entity_ids.allocate()?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(41) ^ (id as u128).wrapping_mul(0x9e3779b97f4a7c15);
        store.frames.insert(
            id,
            ItemFrameEntity {
                id,
                uuid,
                pos,
                facing,
                glow,
                item: None,
                rotation: 0,
                drop_chance: 1.0,
                fixed: false,
                invisible: false,
                check_interval: 0,
                custom_name: None,
            },
        );
        Ok(id)
    }

    pub(crate) fn set_custom_name(&self, id: i32, name: Option<String>) {
        if let Some(frame) = self.lock().frames.get_mut(&id) {
            frame.custom_name = name;
        }
    }

    /// A frame read back from its entity chunk; the saved UUID is kept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore(
        &self,
        uuid: u128,
        pos: [i32; 3],
        facing: u8,
        glow: bool,
        item: Option<Stack>,
        rotation: i8,
        drop_chance: f32,
        fixed: bool,
        invisible: bool,
        custom_name: Option<String>,
    ) -> Result<i32, String> {
        let mut store = self.lock();
        if store.frames.values().any(|frame| frame.uuid == uuid) {
            return Err("item frame UUID is already live".into());
        }
        let id = self.entity_ids.allocate()?;
        store.frames.insert(
            id,
            ItemFrameEntity {
                id,
                uuid,
                pos,
                facing,
                glow,
                item: item.map(|stack| Stack { count: 1, ..stack }),
                rotation,
                drop_chance,
                fixed,
                invisible,
                check_interval: 0,
                custom_name,
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<ItemFrameEntity> {
        let store = self.lock();
        let mut result: Vec<_> = store.frames.values().cloned().collect();
        result.sort_unstable_by_key(|frame| frame.id);
        result
    }

    pub(crate) fn get(&self, id: i32) -> Option<ItemFrameEntity> {
        self.lock().frames.get(&id).cloned()
    }

    pub(crate) fn remove(&self, id: i32) -> Option<ItemFrameEntity> {
        self.lock().frames.remove(&id)
    }

    pub(crate) fn remove_chunks(&self, chunks: &HashSet<(i32, i32)>) {
        self.lock()
            .frames
            .retain(|_, frame| !chunks.contains(&(frame.pos[0] >> 4, frame.pos[2] >> 4)));
    }

    /// `ItemFrame.setItem(stack, true)`: keeps one item; the previous framed
    /// stack comes back so the caller can forget its framed map.
    pub(crate) fn set_item(&self, id: i32, stack: Option<Stack>) -> Option<Option<Stack>> {
        let mut store = self.lock();
        let frame = store.frames.get_mut(&id)?;
        Some(std::mem::replace(
            &mut frame.item,
            stack.map(|stack| Stack { count: 1, ..stack }),
        ))
    }

    /// `ItemFrame.setRotation(getRotation() + 1)`: the new rotation, or None
    /// when the frame is gone.
    pub(crate) fn rotate(&self, id: i32) -> Option<i8> {
        let mut store = self.lock();
        let frame = store.frames.get_mut(&id)?;
        frame.rotation = (frame.rotation + 1) % 8;
        Some(frame.rotation)
    }

    /// One `BlockAttachedEntity.tick` step for every frame: the check
    /// interval advances and the frames due a survives check (every 100
    /// ticks) come back for the caller, which owns the level, to judge.
    pub(crate) fn due_survives_checks(&self) -> Vec<ItemFrameEntity> {
        let mut store = self.lock();
        let mut due = Vec::new();
        for frame in store.frames.values_mut() {
            frame.check_interval += 1;
            if frame.check_interval >= 100 {
                frame.check_interval = 0;
                due.push(frame.clone());
            }
        }
        due.sort_unstable_by_key(|frame| frame.id);
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_sit_against_the_support_face() {
        let store = FrameEntityStore::default();
        // Facing south (3): support is the block to the north, the box
        // hugs the north face of its own block, 0.75 wide and tall.
        let id = store.spawn([10, 64, -3], 3, false).unwrap();
        let frame = store.get(id).unwrap();
        let (lo, hi) = frame.bounds();
        assert_eq!(lo, [10.125, 64.125, -3.0]);
        assert_eq!(hi, [10.875, 64.875, -2.9375]);
        assert_eq!(frame.center(), [10.5, 64.5, -2.96875]);
        assert_eq!(frame.kind(), "minecraft:item_frame");
        assert_eq!(frame.analog_output(), 0);
    }

    #[test]
    fn floor_frame_faces_up_and_glow_kind() {
        let store = FrameEntityStore::default();
        let id = store.spawn([0, 64, 0], 1, true).unwrap();
        let frame = store.get(id).unwrap();
        let (lo, hi) = frame.bounds();
        assert_eq!(lo, [0.125, 64.0, 0.125]);
        assert_eq!(hi, [0.875, 64.0625, 0.875]);
        assert_eq!(frame.kind(), "minecraft:glow_item_frame");
    }

    #[test]
    fn set_item_keeps_one_and_rotate_wraps() {
        let store = FrameEntityStore::default();
        let id = store.spawn([0, 64, 0], 3, false).unwrap();
        let previous = store.set_item(id, Some(Stack::new(7, 64))).unwrap();
        assert!(previous.is_none());
        assert_eq!(store.get(id).unwrap().item.unwrap().count, 1);
        assert_eq!(store.get(id).unwrap().analog_output(), 1);
        for want in 1..=7 {
            assert_eq!(store.rotate(id), Some(want));
        }
        assert_eq!(store.get(id).unwrap().analog_output(), 8);
        assert_eq!(store.rotate(id), Some(0));
        let previous = store.set_item(id, None).unwrap();
        assert_eq!(previous.unwrap().item, 7);
        assert_eq!(store.get(id).unwrap().analog_output(), 0);
    }

    #[test]
    fn survives_check_is_due_every_hundred_ticks() {
        let store = FrameEntityStore::default();
        let id = store.spawn([0, 64, 0], 3, false).unwrap();
        for _ in 0..99 {
            assert!(store.due_survives_checks().is_empty());
        }
        let due = store.due_survives_checks();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, id);
        assert!(store.due_survives_checks().is_empty());
    }

    #[test]
    fn restore_keeps_uuid_and_refuses_a_duplicate() {
        let store = FrameEntityStore::default();
        let id = store
            .restore(42, [1, 64, 1], 5, false, None, -3, 0.5, true, true, None)
            .unwrap();
        let frame = store.get(id).unwrap();
        assert_eq!(frame.uuid, 42);
        assert_eq!(frame.rotation, -3);
        assert!(frame.fixed && frame.invisible);
        assert!(
            store
                .restore(42, [2, 64, 2], 5, false, None, 0, 1.0, false, false, None)
                .is_err()
        );
        store.remove_chunks(&HashSet::from([(0, 0)]));
        assert!(store.all().is_empty());
    }
}
