//! Server-side PLAY movement over the prepared vanilla collision registry.
//!
//! This adapter owns only the callbacks available in the current bootstrap. It
//! refuses movement when the scan touches an unloaded chunk; entity collisions
//! and active block-entity snapshots remain separate runtime work.
use crate::resources::ServerResources;
use horizon_core::{
    geometry::{Aabb, Vec3, VoxelShape, border::BorderGeometry},
    position::{BlockPos, ChunkPos},
};
use horizon_world::{
    block_collision::{DynamicCollisionWorld, ShulkerCollisionState},
    block_collision_scan::{BlockCollisionScan, BlockCollisionWorld, CollisionBlock},
    collision_context::{CollisionContext, CollisionEntity, CollisionItem, EntityContextKind},
    dynamic_support::DynamicSupportWorld,
    entity_obstruction::EntityIdentity,
    fluid::FluidState,
    level::{LevelAccess, ResidentLevel, data::state_flags},
    liquid_collision::LiquidCollisionWorld,
    powder_snow_collision::{PowderSnowEntity, PowderSnowWorld},
    world_movement::{
        CollisionCheckRequest, EntityMovementWorld, MovementRequest, no_world_collision,
        resolve_world_movement,
    },
};

const COLLISION_CANDIDATE_BUDGET: usize = 16_384;

/// `ServerGamePacketListenerImpl.noBlocksAround`: check the player's bounding
/// box expanded by 0.0625 and stretched 0.55 blocks down. Vanilla treats an
/// unloaded chunk as unknown, not as air, so it must not trigger the flying
/// check while streaming catches up.
pub(crate) fn no_blocks_around_player(
    level: &ResidentLevel<'_>,
    resources: &ServerResources,
    position: [f64; 3],
    height: f64,
) -> bool {
    let cell = |value: f64| value.floor() as i32;
    let half_width = 0.3 + 0.0625;
    let low = [
        position[0] - half_width,
        position[1] - 0.0625 - 0.55,
        position[2] - half_width,
    ];
    let high = [
        position[0] + half_width,
        position[1] + height + 0.0625,
        position[2] + half_width,
    ];
    let (min_x, max_x) = (cell(low[0]), cell(high[0]));
    let (min_y, max_y) = (cell(low[1]), cell(high[1]));
    let (min_z, max_z) = (cell(low[2]), cell(high[2]));

    for x in min_x..=max_x {
        for z in min_z..=max_z {
            if !level.is_loaded(BlockPos::new(x, level.min_y(), z)) {
                return false;
            }
            for y in min_y..=max_y {
                let state = level.block_state(BlockPos::new(x, y, z));
                if resources.behaviours.facts(state).flags & state_flags::AIR == 0 {
                    return false;
                }
            }
        }
    }
    true
}

pub(crate) fn resolve_player_move(
    level: &ResidentLevel<'_>,
    border: &BorderGeometry,
    resources: &ServerResources,
    entity_id: i32,
    from: [f64; 3],
    requested: [f64; 3],
    fall_distance: f64,
    on_ground: bool,
    height: f64,
    descending: bool,
    feet_are_leather_boots: bool,
    entity_collisions: Vec<VoxelShape>,
) -> Result<([f64; 3], bool), String> {
    resolve_entity_move(
        level,
        resources,
        EntityIdentity(entity_id as u32 as u64),
        EntityContextKind::Player,
        from,
        requested,
        fall_distance,
        on_ground,
        0.3,
        height,
        descending,
        feet_are_leather_boots,
        entity_collisions,
        0.6,
        border,
    )
}

pub(crate) fn player_pose_fits(
    level: &ResidentLevel<'_>,
    border: &BorderGeometry,
    resources: &ServerResources,
    entity_id: i32,
    position: [f64; 3],
    height: f64,
    descending: bool,
    feet_are_leather_boots: bool,
    entity_collisions: Vec<VoxelShape>,
) -> bool {
    let identity = EntityIdentity(entity_id as u32 as u64);
    let mut world = ResidentMovementWorld {
        level,
        resources,
        suffocation: &resources.suffocation,
        fall_distance: 0.0,
        half_width: 0.3,
        height,
        feet_are_leather_boots,
        entity_collisions,
        border: Some(border),
        unloaded_chunk_seen: false,
    };
    let bounds = entity_box(position, 0.3, height).deflate(Vec3::new(1.0e-7, 1.0e-7, 1.0e-7));
    no_world_collision(
        &mut world,
        CollisionCheckRequest {
            entity: identity,
            context: CollisionContext::for_entity(
                CollisionEntity {
                    identity,
                    kind: EntityContextKind::Player,
                    y: position[1],
                    descending,
                    main_hand: Some(CollisionItem::EMPTY),
                },
                false,
            ),
            bounds,
            candidate_budget: COLLISION_CANDIDATE_BUDGET,
        },
    )
    .is_ok_and(|fits| fits && !world.unloaded_chunk_seen)
}

pub(crate) fn player_is_in_wall(
    level: &ResidentLevel<'_>,
    resources: &ServerResources,
    entity_id: i32,
    position: [f64; 3],
    eye_height: f64,
) -> Result<bool, String> {
    let identity = EntityIdentity(entity_id as u32 as u64);
    let side = f64::from(0.6_f32 * 0.8_f32);
    let half = [side / 2.0, 1.0e-6 / 2.0, side / 2.0];
    let eye = [position[0], position[1] + eye_height, position[2]];
    let bounds = Aabb::new(
        Vec3::new(eye[0] - half[0], eye[1] - half[1], eye[2] - half[2]),
        Vec3::new(eye[0] + half[0], eye[1] + half[1], eye[2] + half[2]),
    );
    let mut world = ResidentMovementWorld {
        level,
        resources,
        suffocation: &resources.suffocation,
        fall_distance: 0.0,
        half_width: 0.3,
        height: 1.8,
        feet_are_leather_boots: false,
        entity_collisions: Vec::new(),
        border: None,
        unloaded_chunk_seen: false,
    };
    let context = CollisionContext::for_entity(
        CollisionEntity {
            identity,
            kind: EntityContextKind::Player,
            y: position[1],
            descending: false,
            main_hand: Some(CollisionItem::EMPTY),
        },
        false,
    );
    let hit = BlockCollisionScan::any_collision(
        &mut world,
        context,
        bounds,
        true,
        COLLISION_CANDIDATE_BUDGET,
    )
    .map_err(|error| format!("scan player eye for suffocating blocks: {error}"))?;
    if world.unloaded_chunk_seen {
        // Vanilla does not suffocate a player whose eye chunk is not
        // loaded yet (e.g. right after a long teleport, before the
        // destination chunks stream in); treating it as an error
        // dropped the whole session on the next survival tick.
        return Ok(false);
    }
    Ok(hit)
}

pub(crate) fn resolve_item_move(
    level: &ResidentLevel<'_>,
    border: &BorderGeometry,
    resources: &ServerResources,
    entity_id: i32,
    from: [f64; 3],
    requested: [f64; 3],
    on_ground: bool,
) -> Result<([f64; 3], bool), String> {
    resolve_entity_move(
        level,
        resources,
        EntityIdentity(entity_id as u32 as u64),
        EntityContextKind::Item,
        from,
        requested,
        0.0,
        on_ground,
        0.125,
        0.25,
        false,
        false,
        Vec::new(),
        0.0,
        border,
    )
}

pub(crate) fn resolve_experience_orb_move(
    level: &ResidentLevel<'_>,
    border: &BorderGeometry,
    resources: &ServerResources,
    entity_id: i32,
    from: [f64; 3],
    requested: [f64; 3],
    on_ground: bool,
) -> Result<([f64; 3], bool), String> {
    resolve_entity_move(
        level,
        resources,
        EntityIdentity(entity_id as u32 as u64),
        EntityContextKind::Other,
        from,
        requested,
        0.0,
        on_ground,
        0.25,
        0.5,
        false,
        false,
        Vec::new(),
        0.0,
        border,
    )
}

pub(crate) fn resolve_mob_move(
    level: &ResidentLevel<'_>,
    border: &BorderGeometry,
    resources: &ServerResources,
    entity_id: i32,
    from: [f64; 3],
    requested: [f64; 3],
    on_ground: bool,
    width: f64,
    height: f64,
    step_height: f64,
) -> Result<([f64; 3], bool), String> {
    resolve_entity_move(
        level,
        resources,
        EntityIdentity(entity_id as u32 as u64),
        EntityContextKind::Living,
        from,
        requested,
        0.0,
        on_ground,
        width / 2.0,
        height,
        false,
        false,
        Vec::new(),
        step_height as f32,
        border,
    )
}

fn resolve_entity_move(
    level: &ResidentLevel<'_>,
    resources: &ServerResources,
    identity: EntityIdentity,
    kind: EntityContextKind,
    from: [f64; 3],
    requested: [f64; 3],
    fall_distance: f64,
    on_ground: bool,
    half_width: f64,
    height: f64,
    descending: bool,
    feet_are_leather_boots: bool,
    entity_collisions: Vec<VoxelShape>,
    max_step: f32,
    border: &BorderGeometry,
) -> Result<([f64; 3], bool), String> {
    let movement = Vec3::new(
        requested[0] - from[0],
        requested[1] - from[1],
        requested[2] - from[2],
    );
    let context_entity = CollisionEntity {
        identity,
        kind,
        y: from[1],
        descending,
        main_hand: (kind == EntityContextKind::Player).then_some(CollisionItem::EMPTY),
    };
    let context = CollisionContext::for_entity(context_entity, false);
    let mut world = ResidentMovementWorld {
        level,
        resources,
        suffocation: &resources.suffocation,
        fall_distance,
        half_width,
        height,
        feet_are_leather_boots,
        entity_collisions,
        border: Some(border),
        unloaded_chunk_seen: false,
    };
    let resolved = resolve_world_movement(
        &mut world,
        MovementRequest {
            entity: identity,
            context,
            bounds: entity_box(from, half_width, height),
            movement,
            max_step,
            on_ground,
            candidate_budget: COLLISION_CANDIDATE_BUDGET,
        },
    )
    .map_err(|error| format!("resolve PLAY movement collision: {error}"))?;
    if world.unloaded_chunk_seen {
        return Err("movement collision scan reached an unloaded chunk".into());
    }
    let position = [
        from[0] + resolved.x,
        from[1] + resolved.y,
        from[2] + resolved.z,
    ];
    let grounded = movement.y < 0.0 && resolved.y != movement.y;
    Ok((position, grounded))
}

fn entity_box(position: [f64; 3], half_width: f64, height: f64) -> Aabb {
    Aabb::new(
        Vec3::new(
            position[0] - half_width,
            position[1],
            position[2] - half_width,
        ),
        Vec3::new(
            position[0] + half_width,
            position[1] + height,
            position[2] + half_width,
        ),
    )
}

struct ResidentMovementWorld<'a, 'r> {
    level: &'a ResidentLevel<'r>,
    resources: &'a ServerResources,
    suffocation: &'a horizon_world::suffocation::SuffocationRegistry<'static>,
    fall_distance: f64,
    half_width: f64,
    height: f64,
    feet_are_leather_boots: bool,
    entity_collisions: Vec<VoxelShape>,
    border: Option<&'a BorderGeometry>,
    unloaded_chunk_seen: bool,
}
impl DynamicSupportWorld for ResidentMovementWorld<'_, '_> {
    type Error = String;

    fn shulker_is_closed(&mut self, _position: [i32; 3]) -> Result<Option<bool>, Self::Error> {
        // A missing block-entity snapshot follows vanilla's closed-shulker fallback.
        Ok(None)
    }

    fn moving_piston_shape(
        &mut self,
        _position: [i32; 3],
    ) -> Result<Option<VoxelShape>, Self::Error> {
        // No active moving-piston block entities are owned by this bootstrap yet.
        Ok(None)
    }
}
impl DynamicCollisionWorld for ResidentMovementWorld<'_, '_> {
    fn shulker_collision_state(
        &mut self,
        _position: [i32; 3],
    ) -> Result<Option<ShulkerCollisionState>, Self::Error> {
        // Missing block-entity data uses the registry's vanilla full-cube fallback.
        Ok(None)
    }
}
impl LiquidCollisionWorld for ResidentMovementWorld<'_, '_> {
    type Error = String;

    fn entity_liquid_shape(&mut self, _entity: EntityIdentity) -> Result<VoxelShape, Self::Error> {
        VoxelShape::from_box(Aabb::new(
            Vec3::ZERO,
            Vec3::new(self.half_width * 2.0, self.height, self.half_width * 2.0),
        ))
        .map_err(|error| error.to_string())
    }

    fn fluid(&mut self, position: BlockPos) -> Result<FluidState, Self::Error> {
        let state = self.level.block_state(position);
        Ok(self.resources.behaviours.facts(state).fluid)
    }

    fn entity_can_stand(
        &mut self,
        _entity: EntityIdentity,
        _fluid: FluidState,
    ) -> Result<bool, Self::Error> {
        // The current player snapshot has no stand-on-fluid effect or equipment.
        Ok(false)
    }
}
impl PowderSnowWorld for ResidentMovementWorld<'_, '_> {
    type Error = String;

    fn powder_snow_entity(
        &mut self,
        _entity: EntityIdentity,
    ) -> Result<PowderSnowEntity, Self::Error> {
        Ok(PowderSnowEntity {
            fall_distance: self.fall_distance,
            falling_block: false,
        })
    }

    fn powder_snow_walkable_tag(&mut self, _entity: EntityIdentity) -> Result<bool, Self::Error> {
        Ok(false)
    }

    fn feet_are_leather_boots(&mut self, _entity: EntityIdentity) -> Result<bool, Self::Error> {
        Ok(self.feet_are_leather_boots)
    }
}
impl BlockCollisionWorld for ResidentMovementWorld<'_, '_> {
    type Error = String;
    type Chunk = ChunkPos;

    fn collision_chunk(&mut self, position: ChunkPos) -> Result<Option<Self::Chunk>, Self::Error> {
        let probe = BlockPos::new(
            position.x.saturating_mul(16),
            self.level.min_y(),
            position.z.saturating_mul(16),
        );
        if self.level.is_loaded(probe) {
            Ok(Some(position))
        } else {
            self.unloaded_chunk_seen = true;
            Ok(None)
        }
    }

    fn collision_block(
        &mut self,
        _chunk: Self::Chunk,
        position: BlockPos,
    ) -> Result<CollisionBlock, Self::Error> {
        self.resources
            .collisions
            .collision_block(self.level.block_state(position))
            .map_err(|error| error.to_string())
    }

    fn is_suffocating(
        &mut self,
        _chunk: Self::Chunk,
        block: CollisionBlock,
        position: BlockPos,
    ) -> Result<bool, Self::Error> {
        let registry = self.suffocation;
        registry
            .is_suffocating(self, block.state, [position.x, position.y, position.z])
            .map_err(|error| format!("resolve player suffocation rule: {error}"))
    }

    fn context_shape(
        &mut self,
        block: CollisionBlock,
        position: BlockPos,
        context: &CollisionContext<'_>,
    ) -> Result<VoxelShape, Self::Error> {
        self.resources
            .collisions
            .collision_shape_with_context(self, block.state, position, context)
            .map_err(|error| error.to_string())
    }

    fn missing_chunks_stay_missing(&self) -> bool {
        true
    }
}
impl EntityMovementWorld for ResidentMovementWorld<'_, '_> {
    type Error = String;

    fn entity_collisions(
        &mut self,
        _entity: EntityIdentity,
        bounds: Aabb,
    ) -> Result<Vec<VoxelShape>, Self::Error> {
        Ok(self
            .entity_collisions
            .iter()
            .filter(|shape| shape.bounds().is_some_and(|other| other.intersects(bounds)))
            .cloned()
            .collect())
    }

    fn movement_border(
        &mut self,
        _entity: EntityIdentity,
        bounds: Aabb,
    ) -> Result<Option<VoxelShape>, Self::Error> {
        let Some(border) = self.border else {
            return Ok(None);
        };
        let center = bounds.bottom_center();
        if !border.is_inside_close_to_border(center.x, center.z, bounds) {
            return Ok(None);
        }
        border
            .collision_shape()
            .map(Some)
            .map_err(|error| format!("build world-border collision shape: {error}"))
    }
}
