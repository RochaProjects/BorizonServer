//! Server-owned light-shape facts and pairwise face occlusion.
//!
//! The mask table is exported from vanilla 26.3's `BlockState.getFaceOcclusionShape`.
//! The Java exporter checks every unique face-shape pair against
//! `Shapes.faceShapeOccludes` before the table can be used here.

use horizon_core::geometry::Direction;
use horizon_protocol::{buf::set_bit, chunk::LightData};
use horizon_world::{
    level::Behaviours,
    registry::{BlockRegistry, BlockStateId},
    worldgen::generator::ProtoChunk,
};
use serde_json::Value;
use std::{collections::VecDeque, fs, path::Path};

const REGION_SIDE: usize = 48;

#[derive(Clone, Debug)]
pub(crate) struct LightOcclusion {
    masks_by_axis: [Vec<[u64; 4]>; 3],
    state_faces: Vec<[u32; 6]>,
}

/// Per-state dampening/opacity/emission, built once with the resources.
/// Rebuilding these over the whole registry on every chunk light job
/// (measured 2026-12-31) was pure overhead: the inputs never change
/// while the server runs.
#[derive(Clone, Debug)]
pub(crate) struct LightTables {
    dampening: Vec<u8>,
    opacity: Vec<u8>,
    emission: Vec<u8>,
}

impl LightTables {
    pub(crate) fn build(registry: &BlockRegistry, behaviours: &Behaviours) -> Self {
        let mut dampening = Vec::with_capacity(registry.len());
        let mut opacity = Vec::with_capacity(registry.len());
        let mut emission = Vec::with_capacity(registry.len());
        for index in 0..registry.len() {
            let facts = behaviours.facts(BlockStateId(index as u32));
            dampening.push(facts.dampening);
            opacity.push(facts.dampening.max(1));
            emission.push(facts.emission.min(15));
        }
        Self {
            dampening,
            opacity,
            emission,
        }
    }
}

impl LightOcclusion {
    pub(crate) fn load(root: &Path) -> Result<Self, String> {
        let path = root.join("light-occlusion.json");
        let bytes = fs::read(&path).map_err(|error| {
            format!("read server light occlusion ({}): {error}", path.display())
        })?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse server light occlusion: {error}"))?;
        Self::from_value(value)
    }

    fn from_value(value: Value) -> Result<Self, String> {
        if value.get("format").and_then(Value::as_u64) != Some(1) {
            return Err("unsupported light-occlusion.json format".into());
        }
        let axes = value
            .get("faces_by_axis")
            .and_then(Value::as_array)
            .filter(|axes| axes.len() == 3)
            .ok_or("light-occlusion.json must contain three face axes")?;
        let mut masks_by_axis: [Vec<[u64; 4]>; 3] = std::array::from_fn(|_| Vec::new());
        for (axis, masks) in axes.iter().enumerate() {
            let masks = masks.as_array().ok_or("light face masks must be arrays")?;
            if masks.is_empty() {
                return Err(format!("light face axis {axis} has no masks"));
            }
            for mask in masks {
                let text = mask
                    .as_str()
                    .filter(|text| text.len() == 64 && text.is_ascii())
                    .ok_or("a light face mask must be 64 ASCII hex digits")?;
                let mut words = [0_u64; 4];
                for (index, word) in words.iter_mut().enumerate() {
                    *word = u64::from_str_radix(&text[index * 16..index * 16 + 16], 16)
                        .map_err(|_| "a light face mask contains a non-hex digit")?;
                }
                masks_by_axis[axis].push(words);
            }
        }

        let states = value
            .get("states")
            .and_then(Value::as_array)
            .ok_or("light-occlusion.json has no state table")?;
        let mut state_faces = Vec::with_capacity(states.len());
        for (state_id, faces) in states.iter().enumerate() {
            let faces = faces
                .as_array()
                .filter(|faces| faces.len() == 6)
                .ok_or_else(|| format!("light state {state_id} must have six face ids"))?;
            let mut row = [0_u32; 6];
            for (face, id) in faces.iter().enumerate() {
                let id = id
                    .as_u64()
                    .and_then(|id| u32::try_from(id).ok())
                    .ok_or_else(|| format!("light state {state_id} has an invalid face id"))?;
                let axis = direction_axis(face);
                if id as usize >= masks_by_axis[axis].len() {
                    return Err(format!(
                        "light state {state_id} face {face} references absent axis-{axis} mask {id}"
                    ));
                }
                row[face] = id;
            }
            state_faces.push(row);
        }
        if state_faces.is_empty() {
            return Err("light-occlusion.json has no block states".into());
        }
        Ok(Self {
            masks_by_axis,
            state_faces,
        })
    }

    /// Whether the two adjacent vanilla block faces completely occlude light.
    pub(crate) fn occludes(&self, first: u32, second: u32, direction: Direction) -> bool {
        let Some(first_faces) = self.state_faces.get(first as usize) else {
            return false;
        };
        let Some(second_faces) = self.state_faces.get(second as usize) else {
            return false;
        };
        let face = direction as usize;
        let opposite = direction.opposite() as usize;
        let masks = &self.masks_by_axis[direction_axis(face)];
        let a = masks[first_faces[face] as usize];
        let b = masks[second_faces[opposite] as usize];
        a.into_iter().zip(b).all(|(a, b)| a | b == u64::MAX)
    }

    pub(crate) fn state_count(&self) -> usize {
        self.state_faces.len()
    }

    /// Calculate block and dimension-appropriate sky light for a 3×3
    /// generated region. A one-chunk border is sufficient because light can
    /// attenuate at most 15 levels before it has no effect at the center.
    pub(crate) fn light_region(
        &self,
        chunks: &[ProtoChunk; 9],
        registry: &BlockRegistry,
        tables: &LightTables,
        has_skylight: bool,
    ) -> Result<LightData, String> {
        let refs: [&ProtoChunk; 9] = std::array::from_fn(|index| &chunks[index]);
        self.light_region_refs(&refs, registry, tables, has_skylight)
    }

    /// Shared-proto form used by the server status pipeline: lighting reads
    /// immutable FEATURES chunks while retaining the owners for adjacent jobs.
    pub(crate) fn light_region_refs(
        &self,
        chunks: &[&ProtoChunk; 9],
        registry: &BlockRegistry,
        tables: &LightTables,
        has_skylight: bool,
    ) -> Result<LightData, String> {
        if self.state_count() != registry.len() {
            return Err("light table and block registry state counts differ".into());
        }
        let center = &chunks[4].terrain;
        let min_y = center.min_y();
        let height = usize::try_from(center.height())
            .map_err(|_| "generated dimension has a negative build height")?;
        if height == 0 || height % 16 != 0 {
            return Err(format!(
                "generated dimension has invalid light height {height}"
            ));
        }
        let max_y = min_y
            .checked_add(center.height())
            .ok_or("generated dimension build height overflows")?;
        for (index, chunk) in chunks.iter().enumerate() {
            if chunk.terrain.min_y() != min_y || chunk.terrain.height() != height as i32 {
                return Err("light region mixes chunks with different build heights".into());
            }
            let expected = horizon_core::position::ChunkPos::new(
                chunks[4].position().x + index as i32 % 3 - 1,
                chunks[4].position().z + index as i32 / 3 - 1,
            );
            if chunk.position() != expected {
                return Err("light region is not a row-major 3×3 neighborhood".into());
            }
        }
        let grid_volume = REGION_SIDE
            .checked_mul(REGION_SIDE)
            .and_then(|area| area.checked_mul(height))
            .ok_or("dimension light volume overflows address space")?;
        // Fill in grid order (y, z, x) so writes are sequential; the
        // per-chunk order wrote with a full-plane stride per cell.
        let mut states = vec![0_u32; grid_volume];
        for y in min_y..max_y {
            for gz in 0..REGION_SIDE {
                let chunk = &chunks[(gz / 16) * 3];
                let row = grid_index(0, (y - min_y) as usize, gz);
                for gx in 0..REGION_SIDE {
                    let chunk = if gx < 16 {
                        chunk
                    } else {
                        &chunks[(gz / 16) * 3 + gx / 16]
                    };
                    states[row + gx] = chunk.block((gx % 16) as i32, y, (gz % 16) as i32).0;
                }
            }
        }

        let dampening = &tables.dampening;
        let opacity = &tables.opacity;
        let emission = &tables.emission;
        if let Some(state) = states
            .iter()
            .find(|&&state| state as usize >= registry.len())
        {
            return Err(format!(
                "generated chunk references absent block state {state}"
            ));
        }

        let mut block = vec![0_u8; grid_volume];
        let mut block_queue = VecDeque::new();
        for (index, &state) in states.iter().enumerate() {
            let value = emission[state as usize];
            if value != 0 {
                block[index] = value;
                block_queue.push_back(queue_entry(index));
            }
        }
        propagate(&states, opacity, &mut block, &mut block_queue, self, height);

        let air = registry
            .default_state("minecraft:air")
            .ok_or("block registry is missing minecraft:air")?
            .0;
        let mut sky = vec![0_u8; grid_volume];
        let mut sky_queue = VecDeque::new();
        if has_skylight {
            for z in 0..REGION_SIDE {
                for x in 0..REGION_SIDE {
                    let mut above = air;
                    let mut incoming = 15_u8;
                    for y in (0..height).rev() {
                        let index = grid_index(x, y, z);
                        let state = states[index];
                        if self.occludes(above, state, Direction::Down) {
                            break;
                        }
                        // A vertical sky ray loses the state's actual opacity; air-like
                        // states have opacity zero and therefore preserve level 15.
                        incoming = incoming.saturating_sub(dampening[state as usize].min(15));
                        if incoming == 0 {
                            break;
                        }
                        sky[index] = incoming;
                        above = state;
                    }
                }
            }
            // Queue only cells that can still improve a neighbor. The
            // vertical scan leaves most open-air cells at 15 with
            // neighbors already at their reachable level; queueing all
            // of them (the old behavior) made propagation pop nearly
            // the whole grid. A neighbor whose current level already
            // reaches this cell's best possible contribution can never
            // be improved by it, since levels only rise.
            for y in 0..height {
                for z in 0..REGION_SIDE {
                    for x in 0..REGION_SIDE {
                        let index = grid_index(x, y, z);
                        let value = sky[index];
                        if value <= 1 {
                            continue;
                        }
                        let improves = NEIGHBOR_STEPS.iter().any(|&(dx, dy, dz, _)| {
                            let nx = x as i32 + dx;
                            let ny = y as i32 + dy;
                            let nz = z as i32 + dz;
                            if !(0..REGION_SIDE as i32).contains(&nx)
                                || !(0..height as i32).contains(&ny)
                                || !(0..REGION_SIDE as i32).contains(&nz)
                            {
                                return false;
                            }
                            let target = grid_index(nx as usize, ny as usize, nz as usize);
                            value.saturating_sub(opacity[states[target] as usize]) > sky[target]
                        });
                        if improves {
                            sky_queue.push_back((index, x as u8, y as u16, z as u8));
                        }
                    }
                }
            }
            propagate(&states, opacity, &mut sky, &mut sky_queue, self, height);
        }

        // Both callers only ever use the center chunk; encoding the
        // other eight was wasted work on every light job.
        Ok(encode_region_light(
            &sky,
            &block,
            1,
            1,
            height,
            has_skylight,
        ))
    }
}

#[cfg(test)]
fn direct_sky_step(incoming: u8, opacity: u8) -> u8 {
    incoming.saturating_sub(opacity.min(15))
}

fn direction_axis(face: usize) -> usize {
    match face {
        0 | 1 => 1,
        2 | 3 => 2,
        4 | 5 => 0,
        _ => unreachable!("six Minecraft block faces"),
    }
}

fn grid_index(x: usize, y: usize, z: usize) -> usize {
    (y * REGION_SIDE + z) * REGION_SIDE + x
}

const NEIGHBOR_STEPS: [(i32, i32, i32, Direction); 6] = [
    (0, -1, 0, Direction::Down),
    (0, 1, 0, Direction::Up),
    (0, 0, -1, Direction::North),
    (0, 0, 1, Direction::South),
    (-1, 0, 0, Direction::West),
    (1, 0, 0, Direction::East),
];

/// Queue entries carry their coordinates so propagation does no
/// division/modulo per pop (the old form divided by the region side
/// three times for every cell visited).
type LightQueue = VecDeque<(usize, u8, u16, u8)>;

fn queue_entry(index: usize) -> (usize, u8, u16, u8) {
    (
        index,
        (index % REGION_SIDE) as u8,
        (index / (REGION_SIDE * REGION_SIDE)) as u16,
        ((index / REGION_SIDE) % REGION_SIDE) as u8,
    )
}

fn propagate(
    states: &[u32],
    opacity: &[u8],
    light: &mut [u8],
    queue: &mut LightQueue,
    occlusion: &LightOcclusion,
    height: usize,
) {
    while let Some((index, x, y, z)) = queue.pop_front() {
        let current = light[index];
        if current <= 1 {
            continue;
        }
        let source = states[index];
        for (dx, dy, dz, direction) in NEIGHBOR_STEPS {
            let nx = i32::from(x) + dx;
            let ny = i32::from(y) + dy;
            let nz = i32::from(z) + dz;
            if !(0..REGION_SIDE as i32).contains(&nx)
                || !(0..height as i32).contains(&ny)
                || !(0..REGION_SIDE as i32).contains(&nz)
            {
                continue;
            }
            let target = grid_index(nx as usize, ny as usize, nz as usize);
            let state = states[target];
            if occlusion.occludes(source, state, direction) {
                continue;
            }
            let value = current.saturating_sub(opacity[state as usize]);
            if value > light[target] {
                light[target] = value;
                queue.push_back((target, nx as u8, ny as u16, nz as u8));
            }
        }
    }
}

fn encode_region_light(
    sky: &[u8],
    block: &[u8],
    chunk_x: usize,
    chunk_z: usize,
    height: usize,
    has_skylight: bool,
) -> LightData {
    let mut data = LightData {
        sky_mask: Vec::new(),
        block_mask: Vec::new(),
        empty_sky_mask: Vec::new(),
        empty_block_mask: Vec::new(),
        sky: Vec::new(),
        block: Vec::new(),
    };
    // Light section 0 is below the build range; the last is above it.
    let block_sections = height / 16;
    for light_section in 0..=block_sections + 1 {
        let (sky_layer, block_layer) = if light_section == 0 {
            (vec![0_u8; 2048], vec![0_u8; 2048])
        } else if light_section == block_sections + 1 {
            (
                if has_skylight {
                    vec![0xff_u8; 2048]
                } else {
                    vec![0_u8; 2048]
                },
                vec![0_u8; 2048],
            )
        } else {
            let section = light_section - 1;
            (
                pack_region_layer(sky, section, chunk_x, chunk_z),
                pack_region_layer(block, section, chunk_x, chunk_z),
            )
        };
        let sky_has_values = sky_layer.iter().any(|&byte| byte != 0);
        let block_has_values = block_layer.iter().any(|&byte| byte != 0);
        if sky_has_values {
            set_bit(&mut data.sky_mask, light_section);
            data.sky.push(sky_layer);
        } else {
            set_bit(&mut data.empty_sky_mask, light_section);
        }
        if block_has_values {
            set_bit(&mut data.block_mask, light_section);
            data.block.push(block_layer);
        } else {
            set_bit(&mut data.empty_block_mask, light_section);
        }
    }
    data
}

fn pack_region_layer(light: &[u8], section: usize, chunk_x: usize, chunk_z: usize) -> Vec<u8> {
    let mut layer = vec![0_u8; 2048];
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                let gx = chunk_x * 16 + x;
                let gy = section * 16 + y;
                let gz = chunk_z * 16 + z;
                let value = light[grid_index(gx, gy, gz)].min(15);
                let index = (y << 8) | (z << 4) | x;
                if index & 1 == 0 {
                    layer[index >> 1] |= value;
                } else {
                    layer[index >> 1] |= value << 4;
                }
            }
        }
    }
    layer
}

#[cfg(test)]
mod tests {
    use super::{
        LightOcclusion, LightQueue, NEIGHBOR_STEPS, REGION_SIDE, direct_sky_step, grid_index,
        propagate, queue_entry,
    };
    use horizon_core::geometry::Direction;
    use std::collections::VecDeque;

    fn table() -> LightOcclusion {
        let empty = "0000000000000000000000000000000000000000000000000000000000000000";
        let full = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        let left = "5555555555555555555555555555555555555555555555555555555555555555";
        let right = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let json = format!(
            r#"{{"format":1,"faces_by_axis":[["{empty}","{full}","{left}","{right}"],["{empty}","{full}","{left}","{right}"],["{empty}","{full}","{left}","{right}"]],"states":[[0,0,0,0,0,0],[1,1,1,1,1,1],[2,2,2,2,2,2],[3,3,3,3,3,3]]}}"#
        );
        LightOcclusion::from_value(serde_json::from_str(&json).unwrap()).unwrap()
    }

    #[test]
    fn combines_adjacent_vanilla_face_masks() {
        let table = table();
        assert!(table.occludes(1, 0, Direction::East));
        assert!(table.occludes(2, 3, Direction::East));
        assert!(!table.occludes(2, 2, Direction::East));
        assert_eq!(table.state_count(), 4);
    }

    /// The sky queue pruning in `light_region_refs` must not change the
    /// propagated result: queueing only cells that can improve a
    /// neighbor reaches the same fixpoint as queueing every lit cell.
    #[test]
    fn pruned_sky_queue_matches_full_queue() {
        let occlusion = table();
        let height = 32;
        let volume = REGION_SIDE * REGION_SIDE * height;
        // Deterministic pseudo-random states (0 air, 1 opaque, 2/3
        // partial faces) and opacity per state.
        let mut seed = 0x1234_5678_u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 16
        };
        let states: Vec<u32> = (0..volume).map(|_| next() % 4).collect();
        let opacity = [1_u8, 15, 2, 1];
        // Sky-like seed: columns lit from the top until an opaque cell.
        let mut initial = vec![0_u8; volume];
        for z in 0..REGION_SIDE {
            for x in 0..REGION_SIDE {
                let mut incoming = 15_u8;
                for y in (0..height).rev() {
                    let index = grid_index(x, y, z);
                    if states[index] == 1 {
                        break;
                    }
                    incoming = incoming.saturating_sub(if states[index] == 0 { 0 } else { 1 });
                    if incoming == 0 {
                        break;
                    }
                    initial[index] = incoming;
                }
            }
        }
        let mut full_light = initial.clone();
        let mut full_queue: LightQueue = (0..volume)
            .filter(|&index| initial[index] > 1)
            .map(queue_entry)
            .collect();
        propagate(
            &states,
            &opacity,
            &mut full_light,
            &mut full_queue,
            &occlusion,
            height,
        );
        let mut pruned_light = initial.clone();
        let mut pruned_queue: LightQueue = VecDeque::new();
        for y in 0..height {
            for z in 0..REGION_SIDE {
                for x in 0..REGION_SIDE {
                    let index = grid_index(x, y, z);
                    let value = initial[index];
                    if value <= 1 {
                        continue;
                    }
                    let improves = NEIGHBOR_STEPS.iter().any(|&(dx, dy, dz, _)| {
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        let nz = z as i32 + dz;
                        if !(0..REGION_SIDE as i32).contains(&nx)
                            || !(0..height as i32).contains(&ny)
                            || !(0..REGION_SIDE as i32).contains(&nz)
                        {
                            return false;
                        }
                        let target = grid_index(nx as usize, ny as usize, nz as usize);
                        value.saturating_sub(opacity[states[target] as usize]) > initial[target]
                    });
                    if improves {
                        pruned_queue.push_back((index, x as u8, y as u16, z as u8));
                    }
                }
            }
        }
        assert!(pruned_queue.len() < volume / 4);
        propagate(
            &states,
            &opacity,
            &mut pruned_light,
            &mut pruned_queue,
            &occlusion,
            height,
        );
        assert_eq!(full_light, pruned_light);
    }

    #[test]
    fn direct_sky_preserves_zero_opacity_and_applies_block_opacity() {
        assert_eq!(direct_sky_step(15, 0), 15);
        assert_eq!(direct_sky_step(15, 1), 14);
        assert_eq!(direct_sky_step(1, 1), 0);
        assert_eq!(direct_sky_step(15, 15), 0);
    }
}
