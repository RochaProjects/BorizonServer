//! Server-owned paintings (`Painting`, the other hanging entity),
//! replicated to PLAY. Same lifecycle shape as item frames: spawn,
//! restore from the entity chunk, removal on break or chunk unload,
//! and the `BlockAttachedEntity.tick` survives check every 100 ticks
//! in the shared PLAY tick.

use crate::entity_ids::EntityIdAllocator;
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::SystemTime,
};

/// A `painting_variant` registry entry as the server needs it: the
/// synchronized-registry id (metadata sends it as a holder, id + 1),
/// its size in blocks, and whether `#minecraft:placeable` lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PaintingVariant {
    pub(crate) registry_id: i32,
    pub(crate) id: String,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) placeable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PaintingEntity {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    /// The block the painting hangs in (`block_pos`).
    pub(crate) pos: [i32; 3],
    /// `Direction.get2DDataValue`: south 0, west 1, north 2, east 3 —
    /// the direction the painting faces, away from its support.
    pub(crate) facing: u8,
    pub(crate) variant: String,
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// Ticks since the last survives check (`checkInterval`).
    pub(crate) check_interval: u32,
    /// Name from the placed painting item / saved `CustomName`.
    pub(crate) custom_name: Option<String>,
}

impl PaintingEntity {
    /// The facing direction's step, away from the support wall.
    pub(crate) fn step(&self) -> [i32; 3] {
        [[0, 0, 1], [-1, 0, 0], [0, 0, -1], [1, 0, 0]][usize::from(self.facing & 3)]
    }

    /// `Direction.getCounterClockWise` (the painting's left as it
    /// faces out of the wall).
    fn left(&self) -> [i32; 3] {
        [[1, 0, 0], [0, 0, 1], [-1, 0, 0], [0, 0, -1]][usize::from(self.facing & 3)]
    }

    /// `Painting.calculateBoundingBox`: (min, max). Even sizes shift
    /// half a block left/up from the hanging block.
    pub(crate) fn bounds(&self) -> ([f64; 3], [f64; 3]) {
        let s = self.step().map(f64::from);
        let l = self.left().map(f64::from);
        let off = |n: i32| if n % 2 == 0 { 0.5 } else { 0.0 };
        let (h, v) = (off(self.width), off(self.height));
        let c = [
            f64::from(self.pos[0]) + 0.5 - s[0] * 0.46875 + l[0] * h,
            f64::from(self.pos[1]) + 0.5 + v,
            f64::from(self.pos[2]) + 0.5 - s[2] * 0.46875 + l[2] * h,
        ];
        let along_x = s[0] != 0.0;
        let size = [
            if along_x {
                0.0625
            } else {
                f64::from(self.width)
            },
            f64::from(self.height),
            if along_x {
                f64::from(self.width)
            } else {
                0.0625
            },
        ];
        (
            std::array::from_fn(|i| c[i] - size[i] / 2.0),
            std::array::from_fn(|i| c[i] + size[i] / 2.0),
        )
    }

    /// The entity position vanilla saves and spawns with: the bounds
    /// centre.
    pub(crate) fn center(&self) -> [f64; 3] {
        let (lo, hi) = self.bounds();
        std::array::from_fn(|i| (lo[i] + hi[i]) / 2.0)
    }
}

#[derive(Default)]
struct Store {
    paintings: HashMap<i32, PaintingEntity>,
}

pub(crate) struct PaintingEntityStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for PaintingEntityStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl PaintingEntityStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn spawn(
        &self,
        pos: [i32; 3],
        facing: u8,
        variant: &PaintingVariant,
    ) -> Result<i32, String> {
        let mut store = self.lock();
        let id = self.entity_ids.allocate()?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(41) ^ (id as u128).wrapping_mul(0x9e3779b97f4a7c15);
        store.paintings.insert(
            id,
            PaintingEntity {
                id,
                uuid,
                pos,
                facing,
                variant: variant.id.clone(),
                width: variant.width,
                height: variant.height,
                check_interval: 0,
                custom_name: None,
            },
        );
        Ok(id)
    }

    pub(crate) fn set_custom_name(&self, id: i32, name: Option<String>) {
        if let Some(painting) = self.lock().paintings.get_mut(&id) {
            painting.custom_name = name;
        }
    }

    /// A painting read back from its entity chunk; the saved UUID is
    /// kept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore(
        &self,
        uuid: u128,
        pos: [i32; 3],
        facing: u8,
        variant: String,
        width: i32,
        height: i32,
        custom_name: Option<String>,
    ) -> Result<i32, String> {
        let mut store = self.lock();
        if store
            .paintings
            .values()
            .any(|painting| painting.uuid == uuid)
        {
            return Err("painting UUID is already live".into());
        }
        let id = self.entity_ids.allocate()?;
        store.paintings.insert(
            id,
            PaintingEntity {
                id,
                uuid,
                pos,
                facing,
                variant,
                width,
                height,
                check_interval: 0,
                custom_name,
            },
        );
        Ok(id)
    }

    pub(crate) fn all(&self) -> Vec<PaintingEntity> {
        let store = self.lock();
        let mut result: Vec<_> = store.paintings.values().cloned().collect();
        result.sort_unstable_by_key(|painting| painting.id);
        result
    }

    pub(crate) fn get(&self, id: i32) -> Option<PaintingEntity> {
        self.lock().paintings.get(&id).cloned()
    }

    pub(crate) fn remove(&self, id: i32) -> Option<PaintingEntity> {
        self.lock().paintings.remove(&id)
    }

    pub(crate) fn remove_chunks(&self, chunks: &HashSet<(i32, i32)>) {
        self.lock()
            .paintings
            .retain(|_, painting| !chunks.contains(&(painting.pos[0] >> 4, painting.pos[2] >> 4)));
    }

    /// One `BlockAttachedEntity.tick` step for every painting: the
    /// check interval advances and the paintings due a survives check
    /// (every 100 ticks) come back for the caller, which owns the
    /// level, to judge.
    pub(crate) fn due_survives_checks(&self) -> Vec<PaintingEntity> {
        let mut store = self.lock();
        let mut due = Vec::new();
        for painting in store.paintings.values_mut() {
            painting.check_interval += 1;
            if painting.check_interval >= 100 {
                painting.check_interval = 0;
                due.push(painting.clone());
            }
        }
        due.sort_unstable_by_key(|painting| painting.id);
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(width: i32, height: i32) -> PaintingVariant {
        PaintingVariant {
            registry_id: 0,
            id: "minecraft:kebab".to_owned(),
            width,
            height,
            placeable: true,
        }
    }

    #[test]
    fn bounds_hug_the_wall_and_even_sizes_shift_half_a_block() {
        let store = PaintingEntityStore::default();
        // Facing south (0), 1x1: the box hugs the north face of its
        // block, one block wide and tall.
        let id = store.spawn([10, 64, -3], 0, &variant(1, 1)).unwrap();
        let painting = store.get(id).unwrap();
        let (lo, hi) = painting.bounds();
        assert_eq!(lo, [10.0, 64.0, -3.0]);
        assert_eq!(hi, [11.0, 65.0, -2.9375]);
        assert_eq!(painting.center(), [10.5, 64.5, -2.96875]);
        // 2x2 facing south shifts left (+x is counter-clockwise from
        // south... the painting's left) and up by half a block.
        let id = store.spawn([10, 64, -3], 0, &variant(2, 2)).unwrap();
        let painting = store.get(id).unwrap();
        let (lo, hi) = painting.bounds();
        assert_eq!(lo, [10.0, 64.0, -3.0]);
        assert_eq!(hi, [12.0, 66.0, -2.9375]);
        // Facing east (3), 4x2: depth along x, width along z.
        let id = store.spawn([0, 64, 0], 3, &variant(4, 2)).unwrap();
        let painting = store.get(id).unwrap();
        let (lo, hi) = painting.bounds();
        assert_eq!(lo[0], 0.0);
        assert_eq!(hi[0], 0.0625);
        assert_eq!(hi[2] - lo[2], 4.0);
        assert_eq!(hi[1] - lo[1], 2.0);
    }

    #[test]
    fn restore_keeps_uuid_and_refuses_a_duplicate() {
        let store = PaintingEntityStore::default();
        let id = store
            .restore(42, [1, 64, 1], 2, "minecraft:alban".to_owned(), 1, 1, None)
            .unwrap();
        assert_eq!(store.get(id).unwrap().uuid, 42);
        assert!(
            store
                .restore(42, [2, 64, 2], 2, "minecraft:alban".to_owned(), 1, 1, None)
                .is_err()
        );
        store.remove_chunks(&HashSet::from([(0, 0)]));
        assert!(store.all().is_empty());
    }
}
