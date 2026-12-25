//! Server-owned PLAY bootstrap with one resident Overworld shared by sessions.
//!
//! This is not yet the authoritative gameplay loop. Player movement uses resident
//! contextual collisions, basic survival mining, and queued chunk streaming. Dropped
//! items have a limited shared gravity/collision/pickup lifecycle;
//! player gravity, mobs, most block entities and interactions, complete
//! entity/chunk persistence, recovery, and full vanilla parity remain pending.

use crate::{
    entity_ids::EntityIdAllocator,
    entity_persistence::{self, RestoredEntity},
    experience_orb::{ExperienceOrb, ExperienceOrbStore},
    inventory::PlayerInventory,
    item_entity::{DroppedItem, ItemEntityStore},
    login::ConfiguredConnection,
    mob_entity::{MobEntity, MobEntityStore},
    play_chunk,
    projectile_entity::{ProjectileEntity, ProjectileEntityStore},
    resources::ServerResources,
};
#[cfg(test)]
use horizon_core::geometry::try_resolve_step_movement;
use horizon_core::{
    geometry::{Aabb, Direction, Vec3, VoxelShape},
    position::{BlockPos, ChunkPos},
    random::{LegacyRandom, RandomSource},
    ticks::TickTypeId,
};
use horizon_protocol::{
    buf::Codec,
    entity_data::{self, Value as EntityDataValue},
    item::{Component as ItemComponent, Stack},
    packets::{
        configuration::{Disconnect, KeepAlive},
        play,
    },
};
use horizon_world::{
    compression::Compression,
    fluid::FluidKind,
    level::{
        BlockId, LevelAccess, LevelEvent, PlaceContext, PlaceOutcome, PlayerContext,
        ResidentDimension, ResidentLevel, Ticks, data::state_flags,
    },
    loot::{BlockLootContext, LootBlockLocation, LootStack},
    nbt::{Limits, Tag},
    player_mining::{self, DestroySpeedModifiers},
    ticket_levels::Sources as ChunkTicketSources,
    world_runtime::LocalWorldRuntime,
    worldgen::generator::{GeneratorWorker, OverworldGenerator, ProtoChunk, SavedFinalWrite},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CHUNK_RADIUS: i32 = 1;
const CHUNK_COUNT: usize = 9;
const DEFAULT_VIEW_DISTANCE: i32 = 10;
#[cfg(test)]
const DEFAULT_SIMULATION_DISTANCE: i32 = 10;
const CHUNK_GENERATION_QUEUE: usize = 256;
const CHUNK_GENERATION_IDLE_RELEASE: Duration = Duration::from_secs(5);
const CHUNKS_PER_TICK: f32 = 9.0;
const MAX_CHUNK_BATCH: usize = 64;
const MAX_LIFECYCLE_CANDIDATES: usize = 4096;
const PLAY_TICK_BARRIER: Duration = Duration::from_millis(50);
const SERVER_TICK: Duration = Duration::from_millis(50);
const PACKETS_PER_TICK: usize = 400;
const INBOX_LIMIT: usize = 20 * PACKETS_PER_TICK;
const INBOX_BYTES: usize = 16 << 20;
const NETWORK_CHANNEL_CAPACITY: usize = 8;
const MAX_CLIENT_MOVEMENT_SQUARED_PER_TICK: f64 = 100.0;
const MAX_PLAYER_FLOATING_TICKS: u32 = 80;
const MAX_RETAINED_BLOCK_UPDATES: usize = 65_536;

pub(crate) struct PreparedPlayWorld {
    world_root: PathBuf,
    world_seed: i64,
    resources: Arc<ServerResources>,
    dimension_type: i32,
    spawn: [f64; 3],
    chunk_packets: Vec<Vec<u8>>,
    chunk_packet_cache: Mutex<HashMap<ChunkPos, Vec<u8>>>,
    chunk_generation: Option<ChunkGeneration>,
    view_distance: i32,
    simulation_distance: i32,
    game_mode: AtomicI32,
    difficulty: AtomicI32,
    max_players: usize,
    hardcore: bool,
    runtime: Mutex<LocalWorldRuntime<'static>>,
    player_chunks: Mutex<HashMap<i32, ChunkPos>>,
    block_updates: Mutex<BlockUpdateLog>,
    level_events: Mutex<LevelEventLog>,
    entity_ids: EntityIdAllocator,
    item_entities: ItemEntityStore,
    experience_orbs: ExperienceOrbStore,
    mob_entities: MobEntityStore,
    projectile_entities: ProjectileEntityStore,
    loaded_entity_chunks: Mutex<HashSet<ChunkPos>>,
    entity_chunks_to_save: Mutex<HashSet<ChunkPos>>,
    preserved_entities: Mutex<HashMap<ChunkPos, Vec<Tag>>>,
    raw_entity_tags: Mutex<HashMap<u128, Tag>>,
    experience_orb_targets: Mutex<HashMap<i32, crate::experience_orb::ExperienceOrbTarget>>,
    loot_random: Mutex<LegacyRandom>,
    random_sequences: Mutex<horizon_world::random_sequences::RandomSequences>,
    player_broadcast: PlayerBroadcast,
    /// Operator entries from `ops.json` beside the world directory:
    /// (uuid, name, permission level).
    ops: Mutex<Vec<(u128, String, i32)>>,
    /// Overworld weather state (`weather.dat`), ticked on the shared tick.
    weather: Mutex<horizon_world::weather::Weather>,
    whitelist_enabled: AtomicBool,
    /// World border state; sessions diff it into border packets and
    /// the player tick applies outside-border damage.
    world_border: Mutex<WorldBorderState>,
    world_spawn_override: Mutex<Option<[i32; 3]>>,
    /// Scoreboard objectives (name -> criterion), scores, display
    /// slots (DisplaySlot id -> objective) and teams (name -> members);
    /// sessions diff these into display packets each tick.
    scoreboard_objectives: Mutex<std::collections::HashMap<String, String>>,
    scoreboard_scores: Mutex<std::collections::HashMap<(String, String), i32>>,
    scoreboard_display: Mutex<std::collections::HashMap<i32, String>>,
    teams: Mutex<std::collections::HashMap<String, TeamState>>,
    bossbars: Mutex<std::collections::HashMap<String, BossBarState>>,
    forced_chunks: Mutex<HashSet<ChunkPos>>,
}

/// Custom boss bar (`/bossbar`); shown to every session while visible
/// (per-player assignment is a later slice).
#[derive(Clone, Debug, PartialEq)]
struct BossBarState {
    uuid: u128,
    title: String,
    value: i32,
    max: i32,
    color: i32,
    overlay: i32,
    visible: bool,
    /// None shows to everyone (creation default here); Some restricts
    /// to those player UUIDs (vanilla `set players`).
    players: Option<HashSet<u128>>,
}

impl BossBarState {
    fn progress(&self) -> f32 {
        if self.max <= 0 {
            0.0
        } else {
            (self.value as f32 / self.max as f32).clamp(0.0, 1.0)
        }
    }
}

/// Scoreboard team (`/team`): members plus display parameters.
#[derive(Clone, Debug, PartialEq)]
struct TeamState {
    members: Vec<String>,
    display_name: String,
    prefix: String,
    suffix: String,
    /// Team.Visibility id: 0 always, 1 never, 2 hide for other, 3 own.
    name_tag_visibility: i32,
    /// Team.CollisionRule id: 0 always, 1 never, 2 push other, 3 own.
    collision_rule: i32,
    color: Option<i32>,
    friendly_fire: bool,
    see_friendly_invisibles: bool,
}

impl Default for TeamState {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            display_name: String::new(),
            prefix: String::new(),
            suffix: String::new(),
            name_tag_visibility: 0,
            collision_rule: 0,
            color: None,
            friendly_fire: true,
            see_friendly_invisibles: false,
        }
    }
}

/// Vanilla world border defaults (damage 0.2/block beyond a 5-block
/// safe zone, warning 5 blocks / 15 seconds).
#[derive(Clone, Copy, Debug, PartialEq)]
struct WorldBorderState {
    size: f64,
    center: [f64; 2],
    warning_blocks: i32,
    warning_time: i32,
    damage_per_block: f64,
    safe_zone: f64,
}

impl Default for WorldBorderState {
    fn default() -> Self {
        Self {
            size: 59_999_968.0,
            center: [0.0, 0.0],
            warning_blocks: 5,
            warning_time: 15,
            damage_per_block: 0.2,
            safe_zone: 5.0,
        }
    }
}

/// Outside-border damage for one application (every 10 ticks), per the
/// reference `LivingEntity.baseTick`: beyond the safe zone the amount
/// is `floor(blocks_beyond * damage_per_block)`, at least 1.
fn border_damage_amount(border: &WorldBorderState, position: [f64; 3]) -> Option<f32> {
    if border.damage_per_block <= 0.0 {
        return None;
    }
    let half = border.size / 2.0;
    let dx = (position[0] - border.center[0]).abs() - half;
    let dz = (position[2] - border.center[1]).abs() - half;
    let beyond = dx.max(dz) - border.safe_zone;
    (beyond > 0.0).then(|| (beyond * border.damage_per_block).floor().max(1.0) as f32)
}

struct PlayEntityChunkStores<'a> {
    saved_item_nbt: &'a horizon_protocol::item::SavedNbtContext,
    item_entities: &'a ItemEntityStore,
    experience_orbs: &'a ExperienceOrbStore,
    mob_entities: &'a MobEntityStore,
    loaded_entity_chunks: &'a Mutex<HashSet<ChunkPos>>,
    entity_chunks_to_save: &'a Mutex<HashSet<ChunkPos>>,
    preserved_entities: &'a Mutex<HashMap<ChunkPos, Vec<Tag>>>,
    raw_entity_tags: &'a Mutex<HashMap<u128, Tag>>,
}

struct ChunkGeneration {
    requests: Arc<ChunkRequestQueue>,
    completed: Mutex<Receiver<ChunkWorkResult>>,
    pipeline: Mutex<ChunkPipeline>,
    generation_budget: usize,
    decoration_budget: usize,
    light_budget: usize,
}

struct ChunkPipeline {
    centers: Vec<ChunkPos>,
    radius: i32,
    requested: HashSet<ChunkPos>,
    targets: HashSet<ChunkPos>,
    feature_targets: HashSet<ChunkPos>,
    terrain_targets: HashSet<ChunkPos>,
    protos: HashMap<ChunkPos, Arc<ProtoChunk>>,
    saved_chunks: HashMap<ChunkPos, Arc<horizon_world::chunk::ChunkData>>,
    saved_checked: HashSet<ChunkPos>,
    terrain_jobs: HashSet<ChunkPos>,
    feature_jobs: HashSet<ChunkPos>,
    light_jobs: HashSet<ChunkPos>,
    features: HashSet<ChunkPos>,
    lit: HashSet<ChunkPos>,
    /// Payloads already handed to the packet cache, retained while the chunk
    /// stays in view so a cache prune (last player leaving, a move race)
    /// can be repaired by re-emitting instead of stranding a rejoin waiting
    /// for a chunk the pipeline considers delivered.
    delivered: HashMap<ChunkPos, (Vec<u8>, horizon_world::chunk::ChunkData)>,
    rank: HashMap<ChunkPos, usize>,
    rank_origins: HashSet<ChunkPos>,
}

impl Default for ChunkPipeline {
    fn default() -> Self {
        Self {
            centers: Vec::new(),
            radius: DEFAULT_VIEW_DISTANCE,
            requested: HashSet::new(),
            targets: HashSet::new(),
            feature_targets: HashSet::new(),
            terrain_targets: HashSet::new(),
            protos: HashMap::new(),
            saved_chunks: HashMap::new(),
            saved_checked: HashSet::new(),
            terrain_jobs: HashSet::new(),
            feature_jobs: HashSet::new(),
            light_jobs: HashSet::new(),
            features: HashSet::new(),
            lit: HashSet::new(),
            delivered: HashMap::new(),
            rank: HashMap::new(),
            rank_origins: HashSet::new(),
        }
    }
}

enum ChunkWork {
    Terrain(ChunkPos),
    Features(
        ChunkPos,
        Box<[ProtoChunk; CHUNK_COUNT]>,
        HashMap<ChunkPos, Arc<horizon_world::chunk::ChunkData>>,
    ),
    Light(ChunkPos, Box<[Arc<ProtoChunk>; CHUNK_COUNT]>),
}

impl ChunkWork {
    fn position(&self) -> ChunkPos {
        match self {
            Self::Terrain(position) | Self::Features(position, _, _) | Self::Light(position, _) => {
                *position
            }
        }
    }

    fn stage_priority(&self) -> i128 {
        match self {
            Self::Light(..) => 0,
            Self::Features(..) => 1,
            Self::Terrain(..) => 2,
        }
    }
}

enum ChunkWorkResult {
    Terrain(ChunkPos, Result<ProtoChunk, String>),
    Features(
        ChunkPos,
        Result<(Box<[ProtoChunk; CHUNK_COUNT]>, Vec<SavedFinalWrite>), String>,
    ),
    Light(
        ChunkPos,
        Result<(Vec<u8>, horizon_world::chunk::ChunkData), String>,
    ),
}

struct GeneratorIdleState {
    generator: OverworldGenerator,
    worker_count: usize,
    idle_workers: Mutex<usize>,
}

impl GeneratorIdleState {
    fn new(generator: OverworldGenerator, worker_count: usize) -> Self {
        Self {
            generator,
            worker_count,
            idle_workers: Mutex::new(0),
        }
    }

    fn worker_became_idle(&self) {
        let mut idle = self
            .idle_workers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *idle = idle.saturating_add(1).min(self.worker_count);
        if *idle == self.worker_count {
            self.generator.release_caches();
        }
    }

    fn worker_became_active(&self) {
        let mut idle = self
            .idle_workers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *idle = idle.saturating_sub(1);
    }
}

#[derive(Default)]
struct ChunkRequestQueue {
    state: Mutex<ChunkRequestState>,
    ready: Condvar,
}

#[derive(Default)]
struct ChunkRequestState {
    pending: VecDeque<(i128, ChunkWork)>,
    closed: bool,
}

impl ChunkRequestQueue {
    fn try_send(
        &self,
        work: ChunkWork,
        priority: i128,
    ) -> Result<(), (ChunkQueueSendError, ChunkWork)> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closed {
            return Err((ChunkQueueSendError::Closed, work));
        }
        if state.pending.len() >= CHUNK_GENERATION_QUEUE {
            return Err((ChunkQueueSendError::Full, work));
        }
        let at = state
            .pending
            .iter()
            .position(|(queued_priority, _)| *queued_priority > priority)
            .unwrap_or(state.pending.len());
        state.pending.insert(at, (priority, work));
        self.ready.notify_one();
        Ok(())
    }

    /// `Ok(None)` means shutdown; `Err(())` means the idle wait timed out.
    fn receive_timeout(&self, timeout: Duration) -> Result<Option<ChunkWork>, ()> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let (mut state, wait) = self
            .ready
            .wait_timeout_while(state, timeout, |state| {
                state.pending.is_empty() && !state.closed
            })
            .unwrap_or_else(|error| error.into_inner());
        if let Some((_, work)) = state.pending.pop_front() {
            return Ok(Some(work));
        }
        if state.closed {
            return Ok(None);
        }
        debug_assert!(wait.timed_out());
        Err(())
    }

    fn pending_len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .len()
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        state.pending.clear();
        self.ready.notify_all();
    }

    fn retain(
        &self,
        mut keep: impl FnMut(&ChunkWork) -> bool,
        mut priority: impl FnMut(&ChunkWork) -> i128,
    ) -> Vec<ChunkWork> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let mut removed = Vec::new();
        let mut retained = VecDeque::with_capacity(state.pending.len());
        while let Some((_, work)) = state.pending.pop_front() {
            if keep(&work) {
                retained.push_back((priority(&work), work));
            } else {
                removed.push(work);
            }
        }
        retained
            .make_contiguous()
            .sort_by_key(|(priority, _)| *priority);
        state.pending = retained;
        removed
    }
}

enum ChunkQueueSendError {
    Full,
    Closed,
}

impl Drop for ChunkGeneration {
    fn drop(&mut self) {
        self.requests.close();
    }
}

impl ChunkGeneration {
    fn start(
        generator: OverworldGenerator,
        resources: Arc<ServerResources>,
        initial_terrain: Option<[ProtoChunk; CHUNK_COUNT]>,
    ) -> Result<Self, String> {
        let request_queue = Arc::new(ChunkRequestQueue::default());
        let (results, completed) = mpsc::sync_channel(CHUNK_GENERATION_QUEUE);
        let worker_count =
            thread::available_parallelism().map_or(1, |count| count.get().div_ceil(2));
        // Match Streaming's per-stage in-flight limits. Bounding queued protos
        // keeps terrain from monopolizing memory before nearby chunks reach
        // FEATURES and LIGHT.
        let generation_budget = worker_count * 3;
        let decoration_budget = worker_count * 2;
        let light_budget = worker_count * 4;
        let idle_state = Arc::new(GeneratorIdleState::new(generator.clone(), worker_count));
        for index in 0..worker_count {
            let generator = generator.clone();
            let resources = resources.clone();
            let idle_state = idle_state.clone();
            let requests = request_queue.clone();
            let results = results.clone();
            let spawn = thread::Builder::new()
                .name(format!("borizon-chunk-generation-{index}"))
                .spawn(move || {
                    let mut worker = generator.worker();
                    let mut idle = false;
                    loop {
                        let request = requests.receive_timeout(CHUNK_GENERATION_IDLE_RELEASE);
                        match request {
                            Ok(Some(work)) => {
                                if idle {
                                    idle_state.worker_became_active();
                                    idle = false;
                                }
                                let work_started = Instant::now();
                                let work_label = format!(
                                    "{} ({},{})",
                                    match &work {
                                        ChunkWork::Terrain(_) => "terrain",
                                        ChunkWork::Features(..) => "features",
                                        ChunkWork::Light(..) => "light",
                                    },
                                    work.position().x,
                                    work.position().z
                                );
                                let result = match work {
                                    ChunkWork::Terrain(position) => {
                                        let result = worker
                                            .generate_proto(position)
                                            .map_err(|error| {
                                                format!("generate terrain chunk ({},{}): {error}", position.x, position.z)
                                            });
                                        ChunkWorkResult::Terrain(position, result)
                                    }
                                    ChunkWork::Features(position, mut region, saved) => {
                                        let result = region
                                            .iter_mut()
                                            .try_for_each(|proto| {
                                                if let Some(data) = saved.get(&proto.position()) {
                                                    proto.restore_saved_final(&data).map_err(
                                                        |error| {
                                                            format!(
                                                                "restore saved final chunk ({},{}): {error}",
                                                                proto.position().x,
                                                                proto.position().z
                                                            )
                                                        },
                                                    )?;
                                                }
                                                Ok::<_, String>(())
                                            })
                                            .and_then(|_| {
                                                worker.decorate(region.as_mut()).map_err(|error| {
                                                    format!("decorate features around ({},{}): {error}", position.x, position.z)
                                                })
                                            })
                                            .and_then(|_| {
                                                for proto in region.iter_mut() {
                                                    proto.finalize_block_entities();
                                                }
                                                if region[4].position() != position
                                                    || !region[4].is_decorated()
                                                {
                                                    return Err(format!(
                                                        "FEATURES stage did not complete chunk ({},{})",
                                                        position.x, position.z
                                                    ));
                                                }
                                                let mut final_writes = Vec::new();
                                                for proto in region.iter() {
                                                    if let Some(data) = saved.get(&proto.position()) {
                                                        final_writes.extend(
                                                            proto
                                                                .saved_final_writes(data)
                                                                .map_err(|error| {
                                                                    format!(
                                                                        "collect saved final writes for ({},{}): {error}",
                                                                        proto.position().x,
                                                                        proto.position().z
                                                                    )
                                                                })?,
                                                        );
                                                    }
                                                }
                                                Ok((region, final_writes))
                                            });
                                        ChunkWorkResult::Features(position, result)
                                    }
                                    ChunkWork::Light(position, region) => {
                                        let refs: [&ProtoChunk; CHUNK_COUNT] =
                                            std::array::from_fn(|index| region[index].as_ref());
                                        let result = resources
                                            .light_occlusion
                                            .light_region_refs(
                                                &refs,
                                                resources.registry,
                                                &resources.behaviours,
                                                true,
                                            )
                                            .and_then(|lights| {
                                                encode_center_chunk(
                                                    &region[4],
                                                    lights[4].clone(),
                                                    &resources,
                                                )
                                            });
                                        ChunkWorkResult::Light(position, result)
                                    }
                                };
                                if work_started.elapsed() > Duration::from_secs(5) {
                                    eprintln!(
                                        "chunk generation: slow {work_label} job took {:?}",
                                        work_started.elapsed()
                                    );
                                }
                                if results.send(result).is_err() {
                                    break;
                                }
                            }
                            Ok(None) => break,
                            Err(()) => {
                                worker.release();
                                if !idle {
                                    idle_state.worker_became_idle();
                                    idle = true;
                                }
                            }
                        }
                    }
                });
            if let Err(error) = spawn {
                request_queue.close();
                return Err(format!("start server chunk-generation worker: {error}"));
            }
        }
        drop(results);
        let mut pipeline = ChunkPipeline::default();
        if let Some(chunks) = initial_terrain {
            for chunk in chunks {
                pipeline.protos.insert(chunk.position(), Arc::new(chunk));
            }
        }
        Ok(Self {
            requests: request_queue,
            completed: Mutex::new(completed),
            pipeline: Mutex::new(pipeline),
            generation_budget,
            decoration_budget,
            light_budget,
        })
    }

    /// One-line pipeline state for `BORIZON_CHUNK_DEBUG=1` diagnostics.
    fn debug_summary(&self) -> String {
        let pipeline = self
            .pipeline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        format!(
            "targets={} feature_targets={} terrain_targets={} protos={} features={} lit={} delivered={} terrain_jobs={} feature_jobs={} light_jobs={} saved_checked={} queued={}",
            pipeline.targets.len(),
            pipeline.feature_targets.len(),
            pipeline.terrain_targets.len(),
            pipeline.protos.len(),
            pipeline.features.len(),
            pipeline.lit.len(),
            pipeline.delivered.len(),
            pipeline.terrain_jobs.len(),
            pipeline.feature_jobs.len(),
            pipeline.light_jobs.len(),
            pipeline.saved_checked.len(),
            self.requests.pending_len(),
        ) + &format!(
            " terrain_job_positions={:?} feature_job_positions={:?}",
            pipeline
                .terrain_jobs
                .iter()
                .map(|position| (position.x, position.z))
                .collect::<Vec<_>>(),
            pipeline
                .feature_jobs
                .iter()
                .map(|position| (position.x, position.z))
                .collect::<Vec<_>>(),
        )
    }

    /// Add a chunk to the desired view. The scheduler expands it into the
    /// TERRAIN, FEATURES and LIGHT dependencies required by the server status graph.
    fn request(&self, position: ChunkPos) -> Result<(), String> {
        self.pipeline
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .requested
            .insert(position);
        Ok(())
    }

    /// Ask for Anvil snapshots only when the next ordered FEATURES region has
    /// its terrain protos ready, keeping disk work bounded to one region.
    fn saved_snapshot_positions(&self, centers: &[ChunkPos], radius: i32) -> HashSet<ChunkPos> {
        let mut pipeline = self
            .pipeline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pipeline.set_view(centers, radius);
        let mut features = pipeline
            .feature_targets
            .iter()
            .copied()
            .filter(|center| {
                !pipeline.features.contains(center)
                    && !pipeline.feature_jobs.contains(center)
                    && !pipeline.feature_blocked(*center)
                    && !pipeline.feature_jobs.iter().any(|running| {
                        (running.x - center.x).abs() <= 2 && (running.z - center.z).abs() <= 2
                    })
            })
            .collect::<Vec<_>>();
        features.sort_by_key(|center| pipeline.priority_at(1, *center));
        let Some(center) = features.into_iter().find(|center| {
            region_positions(*center).iter().all(|position| {
                pipeline
                    .protos
                    .get(position)
                    .is_some_and(|proto| Arc::strong_count(proto) == 1)
            })
        }) else {
            return HashSet::new();
        };
        region_positions(center)
            .into_iter()
            .filter(|position| !pipeline.saved_checked.contains(position))
            .collect()
    }

    fn advance(
        &self,
        centers: &[ChunkPos],
        radius: i32,
        saved_snapshots: HashMap<ChunkPos, Option<horizon_world::chunk::ChunkData>>,
        cached_packets: &HashSet<ChunkPos>,
    ) -> Result<
        (
            Vec<(ChunkPos, (Vec<u8>, horizon_world::chunk::ChunkData))>,
            Vec<SavedFinalWrite>,
        ),
        String,
    > {
        let receiver = self
            .completed
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut results = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(result) => results.push(result),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("server chunk-generation worker stopped".into());
                }
            }
        }
        drop(receiver);

        let mut pipeline = self
            .pipeline
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pipeline.set_view(centers, radius);
        for (position, data) in saved_snapshots {
            pipeline.saved_checked.insert(position);
            if let Some(data) = data {
                pipeline.saved_chunks.insert(position, Arc::new(data));
            }
        }
        let mut ready = Vec::new();
        let mut saved_final_writes = Vec::new();
        for result in results {
            match result {
                ChunkWorkResult::Terrain(position, result) => {
                    pipeline.terrain_jobs.remove(&position);
                    let proto = result?;
                    if pipeline.terrain_targets.contains(&position) {
                        pipeline.protos.insert(position, Arc::new(proto));
                    }
                }
                ChunkWorkResult::Features(center, result) => {
                    pipeline.feature_jobs.remove(&center);
                    let (region, writes) = result?;
                    saved_final_writes.extend(writes);
                    for proto in *region {
                        let position = proto.position();
                        if pipeline.terrain_targets.contains(&position) {
                            pipeline.protos.insert(position, Arc::new(proto));
                        }
                    }
                    if pipeline.feature_targets.contains(&center) {
                        pipeline.features.insert(center);
                    }
                }
                ChunkWorkResult::Light(position, result) => {
                    pipeline.light_jobs.remove(&position);
                    let chunk = result?;
                    if pipeline.targets.contains(&position) {
                        pipeline.lit.insert(position);
                        pipeline.delivered.insert(position, chunk);
                    }
                }
            }
        }

        ready.extend(pipeline.missing_delivered(cached_packets));
        pipeline.schedule(
            &self.requests,
            self.generation_budget,
            self.decoration_budget,
            self.light_budget,
        )?;
        Ok((ready, saved_final_writes))
    }
}

impl ChunkPipeline {
    fn set_view(&mut self, centers: &[ChunkPos], radius: i32) {
        // A radius of one is used while preparing the initial 3×3 spawn view.
        // The live client view is clamped to at least two by build_with_settings.
        let radius = radius.max(1);
        let centers_changed = self.centers != centers || self.radius != radius;
        self.centers.clear();
        self.centers.extend_from_slice(centers);
        self.radius = radius;

        let mut targets = HashSet::new();
        for center in centers {
            targets.extend(square_chunks(*center, radius));
        }
        if centers.is_empty() {
            targets.extend(self.requested.iter().copied());
        } else {
            self.requested.retain(|position| {
                centers
                    .iter()
                    .any(|center| is_tracked(*center, radius, *position))
            });
            targets.extend(self.requested.iter().copied());
        }
        self.targets = targets;
        self.feature_targets = expand_chunks(&self.targets, 2);
        self.terrain_targets = expand_chunks(&self.feature_targets, 1);

        self.protos
            .retain(|position, _| self.terrain_targets.contains(position));
        self.features
            .retain(|position| self.feature_targets.contains(position));
        self.lit.retain(|position| self.targets.contains(position));
        self.delivered
            .retain(|position, _| self.targets.contains(position));

        let rank_origins = if centers.is_empty() {
            self.requested.clone()
        } else {
            centers.iter().copied().collect()
        };
        if centers_changed || self.rank_origins != rank_origins {
            self.rank_origins = rank_origins.clone();
            self.rank.clear();
            for center in &rank_origins {
                for (rank, (x, z)) in horizon_world::worldgen::decoration_order::vanilla_order(
                    (center.x, center.z),
                    radius + 2,
                )
                .into_iter()
                .enumerate()
                {
                    self.rank
                        .entry(ChunkPos::new(x, z))
                        .and_modify(|current| *current = (*current).min(rank))
                        .or_insert(rank);
                }
            }
        }

        let needed_protos = self.needed_protos();
        self.protos
            .retain(|position, _| needed_protos.contains(position));
        self.saved_chunks
            .retain(|position, _| self.terrain_targets.contains(position));
        self.saved_checked
            .retain(|position| self.terrain_targets.contains(position));
    }

    /// Protos an unfinished FEATURES center or an unlit target can still
    /// read through its 3×3 region. Keeping every terrain support chunk
    /// until it leaves the player's view retains hundreds of large protos
    /// after their packet has already been produced, and regenerating the
    /// dropped ones starves the frontier: terrain work is restricted to
    /// this set for the same reason retention is.
    fn needed_protos(&self) -> HashSet<ChunkPos> {
        let mut needed = HashSet::new();
        for center in self
            .feature_targets
            .difference(&self.features)
            .chain(self.targets.difference(&self.lit))
        {
            needed.extend(region_positions(*center));
        }
        needed
    }

    fn priority_at(&self, stage: i128, position: ChunkPos) -> i128 {
        let rank = self.rank.get(&position).copied().unwrap_or(usize::MAX / 2);
        stage * (1_i128 << 100)
            + centers_distance_key(&self.centers, position) * (1_i128 << 32)
            + rank as i128
    }

    /// Delivered payloads whose packet is no longer in the packet cache.
    /// The cache is pruned independently of this pipeline (a player leaving
    /// or moving), so without re-emitting, a rejoin to the same view would
    /// wait forever for chunks already marked delivered.
    fn missing_delivered(
        &self,
        cached_packets: &HashSet<ChunkPos>,
    ) -> Vec<(ChunkPos, (Vec<u8>, horizon_world::chunk::ChunkData))> {
        let mut missing = self
            .delivered
            .iter()
            .filter(|(position, _)| {
                self.targets.contains(position) && !cached_packets.contains(position)
            })
            .map(|(position, payload)| (*position, payload.clone()))
            .collect::<Vec<_>>();
        missing.sort_by_key(|(position, _)| (position.x, position.z));
        missing
    }

    fn schedule(
        &mut self,
        requests: &ChunkRequestQueue,
        generation_budget: usize,
        decoration_budget: usize,
        light_budget: usize,
    ) -> Result<(), String> {
        let removed = requests.retain(
            |work| match work {
                ChunkWork::Terrain(position) => self.terrain_targets.contains(position),
                ChunkWork::Features(position, _, _) => self.feature_targets.contains(position),
                ChunkWork::Light(position, _) => self.targets.contains(position),
            },
            |work| self.priority_at(work.stage_priority(), work.position()),
        );
        for work in removed {
            match work {
                ChunkWork::Terrain(position) => {
                    self.terrain_jobs.remove(&position);
                }
                ChunkWork::Features(position, region, _) => {
                    self.feature_jobs.remove(&position);
                    for proto in *region {
                        let position = proto.position();
                        if self.terrain_targets.contains(&position) {
                            self.protos.insert(position, Arc::new(proto));
                        }
                    }
                }
                ChunkWork::Light(position, _) => {
                    self.light_jobs.remove(&position);
                }
            }
        }

        let needed_protos = self.needed_protos();
        let mut terrain = self
            .terrain_targets
            .iter()
            .copied()
            .filter(|position| {
                needed_protos.contains(position)
                    && !self.protos.contains_key(position)
                    && !self.terrain_jobs.contains(position)
            })
            .collect::<Vec<_>>();
        terrain.sort_by_key(|position| self.priority_at(2, *position));
        terrain.truncate(generation_budget.saturating_sub(self.terrain_jobs.len()));
        for position in terrain {
            self.terrain_jobs.insert(position);
            let work = ChunkWork::Terrain(position);
            match requests.try_send(work, self.priority_at(2, position)) {
                Ok(()) => {}
                Err((ChunkQueueSendError::Full, _)) => {
                    self.terrain_jobs.remove(&position);
                    break;
                }
                Err((ChunkQueueSendError::Closed, _)) => {
                    self.terrain_jobs.remove(&position);
                    return Err("server chunk-generation queue is closed".into());
                }
            }
        }

        let mut features = self
            .feature_targets
            .iter()
            .copied()
            .filter(|position| {
                !self.features.contains(position) && !self.feature_jobs.contains(position)
            })
            .collect::<Vec<_>>();
        features.sort_by_key(|position| self.priority_at(1, *position));
        for center in features {
            if self.feature_jobs.len() >= decoration_budget {
                break;
            }
            if self.feature_blocked(center)
                || self.feature_jobs.iter().any(|running| {
                    (running.x - center.x).abs() <= 2 && (running.z - center.z).abs() <= 2
                })
            {
                continue;
            }
            let positions = region_positions(center);
            if positions
                .iter()
                .any(|position| !self.saved_checked.contains(position))
            {
                continue;
            }
            if positions.iter().any(|position| {
                self.protos
                    .get(position)
                    .is_none_or(|proto| Arc::strong_count(proto) != 1)
            }) {
                continue;
            }
            let mut chunks = Vec::with_capacity(CHUNK_COUNT);
            for &position in &positions {
                let proto = self
                    .protos
                    .remove(&position)
                    .expect("checked feature region");
                match Arc::try_unwrap(proto) {
                    Ok(proto) => chunks.push(proto),
                    Err(_) => unreachable!("checked FEATURES protos are uniquely owned"),
                }
            }
            let region: Box<[ProtoChunk; CHUNK_COUNT]> = match chunks.try_into() {
                Ok(region) => Box::new(region),
                Err(_) => unreachable!("FEATURES region has nine proto chunks"),
            };
            self.feature_jobs.insert(center);
            let saved = positions
                .iter()
                .filter_map(|position| {
                    self.saved_chunks
                        .get(position)
                        .cloned()
                        .map(|data| (*position, data))
                })
                .collect();
            let work = ChunkWork::Features(center, region, saved);
            let priority = self.priority_at(1, center);
            match requests.try_send(work, priority) {
                Ok(()) => {}
                Err((ChunkQueueSendError::Full, ChunkWork::Features(position, region, _))) => {
                    self.feature_jobs.remove(&position);
                    for proto in *region {
                        self.protos.insert(proto.position(), Arc::new(proto));
                    }
                    break;
                }
                Err((ChunkQueueSendError::Closed, _)) => {
                    self.feature_jobs.remove(&center);
                    return Err("server chunk-generation queue is closed".into());
                }
                Err(_) => unreachable!("FEATURES submission returns its own job"),
            }
        }

        let mut lights = self
            .targets
            .iter()
            .copied()
            .filter(|position| !self.lit.contains(position) && !self.light_jobs.contains(position))
            .collect::<Vec<_>>();
        lights.sort_by_key(|position| self.priority_at(0, *position));
        for center in lights {
            if self.light_jobs.len() >= light_budget {
                break;
            }
            let local_features_ready = (-2..=2).all(|dz| {
                (-2..=2).all(|dx| {
                    self.features
                        .contains(&ChunkPos::new(center.x + dx, center.z + dz))
                })
            });
            if !local_features_ready {
                continue;
            }
            let positions = region_positions(center);
            let Some(region) = positions
                .iter()
                .map(|position| self.protos.get(position).cloned())
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let region: Box<[Arc<ProtoChunk>; CHUNK_COUNT]> = match region.try_into() {
                Ok(region) => Box::new(region),
                Err(_) => unreachable!("light region has nine proto chunks"),
            };
            self.light_jobs.insert(center);
            let work = ChunkWork::Light(center, region);
            let priority = self.priority_at(0, center);
            match requests.try_send(work, priority) {
                Ok(()) => {}
                Err((ChunkQueueSendError::Full, ChunkWork::Light(position, _))) => {
                    self.light_jobs.remove(&position);
                    break;
                }
                Err((ChunkQueueSendError::Closed, _)) => {
                    self.light_jobs.remove(&center);
                    return Err("server chunk-generation queue is closed".into());
                }
                Err(_) => unreachable!("LIGHT submission returns its own job"),
            }
        }

        Ok(())
    }

    fn feature_blocked(&self, center: ChunkPos) -> bool {
        let own_rank = self.rank.get(&center).copied().unwrap_or(usize::MAX);
        (-2..=2).any(|dz| {
            (-2..=2).any(|dx| {
                if (dx, dz) == (0, 0) {
                    return false;
                }
                let neighbor = ChunkPos::new(center.x + dx, center.z + dz);
                self.feature_targets.contains(&neighbor)
                    && self.rank.get(&neighbor).copied().unwrap_or(usize::MAX) < own_rank
                    && !self.features.contains(&neighbor)
            })
        })
    }
}

fn square_chunks(center: ChunkPos, radius: i32) -> HashSet<ChunkPos> {
    let mut chunks = HashSet::new();
    for z in center.z - radius..=center.z + radius {
        for x in center.x - radius..=center.x + radius {
            chunks.insert(ChunkPos::new(x, z));
        }
    }
    chunks
}

fn expand_chunks(chunks: &HashSet<ChunkPos>, radius: i32) -> HashSet<ChunkPos> {
    let mut expanded = HashSet::new();
    for center in chunks {
        expanded.extend(square_chunks(*center, radius));
    }
    expanded
}

fn region_positions(center: ChunkPos) -> [ChunkPos; CHUNK_COUNT] {
    std::array::from_fn(|index| {
        ChunkPos::new(
            center.x + (index % CHUNK_COUNT_SIDE) as i32 - CHUNK_RADIUS,
            center.z + (index / CHUNK_COUNT_SIDE) as i32 - CHUNK_RADIUS,
        )
    })
}

#[derive(Clone, Debug)]
struct WorldBlockUpdate {
    sequence: u64,
    dimension: String,
    pos: [i32; 3],
    state: i32,
}

#[derive(Default)]
struct BlockUpdateLog {
    next_sequence: u64,
    updates: VecDeque<WorldBlockUpdate>,
}

impl BlockUpdateLog {
    fn latest_sequence(&self) -> u64 {
        self.next_sequence.saturating_sub(1)
    }

    fn append(&mut self, dimension: String, pos: [i32; 3], state: i32) -> Result<(), String> {
        let sequence = self.next_sequence.max(1);
        self.next_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| "PLAY block update sequence exhausted".to_owned())?;
        self.updates.push_back(WorldBlockUpdate {
            sequence,
            dimension,
            pos,
            state,
        });
        while self.updates.len() > MAX_RETAINED_BLOCK_UPDATES {
            self.updates.pop_front();
        }
        Ok(())
    }

    fn since(&self, cursor: u64) -> Result<(Vec<WorldBlockUpdate>, u64), String> {
        let latest = self.latest_sequence();
        let oldest = self
            .updates
            .front()
            .map(|update| update.sequence)
            .unwrap_or(latest);
        if cursor.saturating_add(1) < oldest {
            return Err(format!(
                "PLAY session fell behind block update stream (cursor {cursor}, oldest {oldest})"
            ));
        }
        Ok((
            self.updates
                .iter()
                .filter(|update| update.sequence > cursor)
                .cloned()
                .collect(),
            latest,
        ))
    }
}

#[derive(Clone, Debug)]
struct WorldLevelEvent {
    sequence: u64,
    dimension: String,
    event: PublishedLevelEvent,
}

#[derive(Clone, Debug)]
enum PublishedLevelEvent {
    Level {
        pos: [i32; 3],
        id: i32,
        data: i32,
    },
    Sound {
        pos: [i32; 3],
        sound: String,
        volume: f32,
        pitch: f32,
    },
    PlayerSound {
        position: [f64; 3],
        sound: crate::resources::SoundEventRef,
        volume: f32,
        pitch: f32,
        source: i32,
    },
    ItemParticle {
        position: [f64; 3],
        velocity: [f32; 3],
        stack: Stack,
    },
    EntityStatus {
        entity_id: i32,
        position: [f64; 3],
        event: i8,
    },
    Crack {
        entity_id: i32,
        pos: [i32; 3],
        progress: i32,
    },
    /// An item entity or experience orb was collected; observers who know
    /// the entity play the take animation toward the collector. The
    /// collector already received it directly and skips this event.
    /// Global game event (weather levels); no distance filter.
    GameEvent {
        event: u8,
        param: f32,
    },
    TakeItem {
        item_id: i32,
        collector_id: i32,
        amount: i32,
        position: [f64; 3],
    },
}

#[derive(Default)]
struct LevelEventLog {
    next_sequence: u64,
    events: VecDeque<WorldLevelEvent>,
}

impl LevelEventLog {
    fn latest_sequence(&self) -> u64 {
        self.next_sequence.saturating_sub(1)
    }

    fn append(&mut self, dimension: String, event: PublishedLevelEvent) -> Result<(), String> {
        let sequence = self.next_sequence.max(1);
        self.next_sequence = sequence
            .checked_add(1)
            .ok_or_else(|| "PLAY level event sequence exhausted".to_owned())?;
        self.events.push_back(WorldLevelEvent {
            sequence,
            dimension,
            event,
        });
        while self.events.len() > MAX_RETAINED_BLOCK_UPDATES {
            self.events.pop_front();
        }
        Ok(())
    }

    fn since(&self, cursor: u64) -> Result<(Vec<WorldLevelEvent>, u64), String> {
        let latest = self.latest_sequence();
        let oldest = self
            .events
            .front()
            .map(|event| event.sequence)
            .unwrap_or(latest);
        if cursor.saturating_add(1) < oldest {
            return Err(format!(
                "PLAY session fell behind level event stream (cursor {cursor}, oldest {oldest})"
            ));
        }
        Ok((
            self.events
                .iter()
                .filter(|event| event.sequence > cursor)
                .cloned()
                .collect(),
            latest,
        ))
    }
}

fn generated_chunk_data(
    proto: &ProtoChunk,
    resources: &ServerResources,
    light: Option<&horizon_protocol::chunk::LightData>,
    has_skylight: bool,
) -> Result<horizon_world::chunk::ChunkData, String> {
    let mut data = proto
        .to_chunk_data(
            |id| {
                u16::try_from(id.0)
                    .ok()
                    .filter(|id| usize::from(*id) < resources.behaviours.table.block_count())
                    .map(|id| {
                        resources
                            .behaviours
                            .table
                            .info(BlockId(id))
                            .name
                            .to_string()
                    })
            },
            |id| {
                usize::try_from(id.0)
                    .ok()
                    .and_then(|index| FluidKind::ALL.get(index))
                    .map(|fluid| fluid.name().to_owned())
            },
        )
        .map_err(|error| format!("encode generated resident chunk: {error}"))?;
    if let Some(light) = light {
        let section_count = usize::try_from(proto.terrain.height() / 16)
            .map_err(|_| "generated chunk has invalid section count")?;
        if section_count == 0 || proto.terrain.height() % 16 != 0 {
            return Err("generated chunk has invalid section height".into());
        }
        let min_section = proto.terrain.min_y().div_euclid(16);
        let light_layers = light.layers(section_count + 2);
        let mut root = data.into_nbt();
        let horizon_world::nbt::Tag::Compound(fields) = &mut root.tag else {
            unreachable!("generated chunk root is a compound")
        };
        fields.insert(
            "Status".into(),
            horizon_world::nbt::Tag::String("minecraft:full".into()),
        );
        fields.insert("isLightOn".into(), horizon_world::nbt::Tag::Byte(1));
        let Some(horizon_world::nbt::Tag::List(sections)) =
            fields.get_mut(&horizon_world::nbt::JavaString::from("sections"))
        else {
            return Err("generated chunk sections are not a list".into());
        };
        for section in sections {
            let Some(horizon_world::nbt::Tag::Byte(y)) = section.get("Y") else {
                return Err("generated section has no section Y".into());
            };
            let index = usize::try_from(i32::from(*y) - min_section)
                .map_err(|_| "generated section is outside the light range")?;
            let Some((sky, block)) = light_layers.get(index + 1) else {
                return Err("generated section is outside the light payload".into());
            };
            let horizon_world::nbt::Tag::Compound(section) = section else {
                return Err("generated section is not a compound".into());
            };
            if has_skylight {
                if let Some(sky) = sky {
                    section.insert(
                        "SkyLight".into(),
                        horizon_world::nbt::Tag::ByteArray(sky.clone()),
                    );
                }
            }
            if let Some(block) = block {
                section.insert(
                    "BlockLight".into(),
                    horizon_world::nbt::Tag::ByteArray(block.clone()),
                );
            }
        }
        data = horizon_world::chunk::ChunkData::new(root)
            .map_err(|error| format!("finalize generated chunk data: {error}"))?;
    }
    Ok(data)
}

fn resolve_block_tick(resources: &ServerResources, name: &str) -> Option<TickTypeId> {
    resources
        .behaviours
        .table
        .block_by_name(name)
        .map(|id| TickTypeId(u32::from(id.0)))
}

fn resolve_fluid_tick(name: &str) -> Option<TickTypeId> {
    FluidKind::ALL
        .into_iter()
        .find(|fluid| fluid.name() == name)
        .map(|fluid| TickTypeId(fluid.index() as u32))
}

fn block_tick_name(resources: &ServerResources, id: TickTypeId) -> Option<String> {
    u16::try_from(id.0)
        .ok()
        .filter(|id| usize::from(*id) < resources.behaviours.table.block_count())
        .map(|id| {
            resources
                .behaviours
                .table
                .info(BlockId(id))
                .name
                .to_string()
        })
}

fn fluid_tick_name(id: TickTypeId) -> Option<String> {
    usize::try_from(id.0)
        .ok()
        .and_then(|index| FluidKind::ALL.get(index))
        .map(|fluid| fluid.name().to_owned())
}

fn generate_terrain_region(
    worker: &mut GeneratorWorker,
    center: ChunkPos,
) -> Result<[ProtoChunk; CHUNK_COUNT], String> {
    let mut chunks = Vec::with_capacity(CHUNK_COUNT);
    for z in center.z - CHUNK_RADIUS..=center.z + CHUNK_RADIUS {
        for x in center.x - CHUNK_RADIUS..=center.x + CHUNK_RADIUS {
            chunks.push(
                worker
                    .generate_proto(ChunkPos::new(x, z))
                    .map_err(|error| format!("generate chunk ({x},{z}): {error}"))?,
            );
        }
    }
    let region: [ProtoChunk; CHUNK_COUNT] = chunks
        .try_into()
        .map_err(|_| "worldgen did not produce a 3×3 chunk region")?;
    if region[4].position() != center {
        return Err(format!(
            "worldgen did not generate the requested center chunk ({},{})",
            center.x, center.z
        ));
    }
    Ok(region)
}

const CHUNK_COUNT_SIDE: usize = (CHUNK_RADIUS as usize * 2) + 1;

fn save_runtime_dirty_chunks(
    runtime: &mut LocalWorldRuntime<'static>,
    resources: &ServerResources,
) -> Result<usize, String> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let report = runtime
        .save_dirty_chunks(
            usize::MAX,
            Compression::Zlib,
            timestamp,
            Limits::saved(),
            |id| block_tick_name(resources, id),
            fluid_tick_name,
        )
        .map_err(|error| format!("save dirty PLAY chunks: {error}"))?;
    if report.remaining_dirty != 0 {
        return Err(format!(
            "{} PLAY chunks remained dirty after a full save sweep",
            report.remaining_dirty
        ));
    }
    Ok(report.saved)
}

fn save_runtime_entity_chunks(
    runtime: &mut LocalWorldRuntime<'static>,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    let stores = world.entity_chunk_stores();
    save_runtime_entity_chunks_for(runtime, &stores, None)
}

fn save_runtime_entity_chunks_for(
    runtime: &mut LocalWorldRuntime<'static>,
    stores: &PlayEntityChunkStores<'_>,
    selected_chunks: Option<&HashSet<ChunkPos>>,
) -> Result<(), String> {
    let mut all_items = stores.item_entities.all();
    all_items.sort_unstable_by_key(|item| item.id);
    let all_orbs = stores.experience_orbs.all();
    let all_mobs = stores.mob_entities.all();
    let live_uuids = all_items
        .iter()
        .map(|item| item.uuid)
        .chain(all_orbs.iter().map(|orb| orb.uuid))
        .chain(all_mobs.iter().map(|mob| mob.uuid))
        .collect::<HashSet<_>>();
    let items = all_items
        .iter()
        .filter(|item| {
            selected_chunks.is_none_or(|chunks| chunks.contains(&entity_chunk(item.position)))
        })
        .collect::<Vec<_>>();
    let orbs = all_orbs
        .iter()
        .filter(|orb| {
            selected_chunks.is_none_or(|chunks| chunks.contains(&entity_chunk(orb.position)))
        })
        .collect::<Vec<_>>();
    let mobs = all_mobs
        .iter()
        .filter(|mob| {
            selected_chunks.is_none_or(|chunks| chunks.contains(&entity_chunk(mob.position)))
        })
        .collect::<Vec<_>>();
    let mut by_chunk = HashMap::<ChunkPos, Vec<Tag>>::new();
    let raw = stores
        .raw_entity_tags
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for item in &items {
        let chunk = entity_chunk(item.position);
        by_chunk
            .entry(chunk)
            .or_default()
            .push(entity_persistence::encode_item(
                item,
                raw.get(&item.uuid),
                &stores.saved_item_nbt,
            )?);
    }
    for orb in &orbs {
        let chunk = entity_chunk(orb.position);
        by_chunk
            .entry(chunk)
            .or_default()
            .push(entity_persistence::encode_orb(orb, raw.get(&orb.uuid)));
    }
    for mob in &mobs {
        let chunk = entity_chunk(mob.position);
        by_chunk
            .entry(chunk)
            .or_default()
            .push(entity_persistence::encode_mob(mob, raw.get(&mob.uuid)));
    }
    drop(raw);

    let preserved = stores
        .preserved_entities
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (chunk, entities) in preserved
        .iter()
        .filter(|(chunk, _)| selected_chunks.is_none_or(|selected| selected.contains(chunk)))
    {
        by_chunk
            .entry(*chunk)
            .or_default()
            .extend(entities.iter().cloned());
    }
    let mut dirty_chunks = stores
        .entity_chunks_to_save
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if let Some(selected) = selected_chunks {
        dirty_chunks.retain(|chunk| selected.contains(chunk));
    }
    dirty_chunks.extend(by_chunk.keys().copied());
    let mut dirty_chunks = dirty_chunks.into_iter().collect::<Vec<_>>();
    dirty_chunks.sort_unstable_by_key(|chunk| (chunk.z, chunk.x));
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let dimension = runtime
        .dimension_mut("minecraft:overworld")
        .expect("the PLAY Overworld is registered");
    for chunk in dirty_chunks {
        dimension
            .save_entity_chunk(
                chunk,
                by_chunk.remove(&chunk).unwrap_or_default(),
                Compression::Zlib,
                timestamp,
                Limits::saved(),
            )
            .map_err(|error| {
                format!("save PLAY entity chunk ({},{}): {error}", chunk.x, chunk.z)
            })?;
    }
    drop(preserved);

    let current_chunks = all_items
        .iter()
        .map(|item| entity_chunk(item.position))
        .chain(all_orbs.iter().map(|orb| entity_chunk(orb.position)))
        .chain(all_mobs.iter().map(|mob| entity_chunk(mob.position)))
        .chain(
            stores
                .preserved_entities
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .filter(|(_, entities)| !entities.is_empty())
                .map(|(chunk, _)| *chunk),
        )
        .collect::<HashSet<_>>();
    let mut tracked = stores
        .entity_chunks_to_save
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(selected) = selected_chunks {
        tracked.retain(|chunk| !selected.contains(chunk));
        tracked.extend(
            current_chunks
                .into_iter()
                .filter(|chunk| selected.contains(chunk)),
        );
    } else {
        *tracked = current_chunks;
    }
    drop(tracked);
    stores
        .raw_entity_tags
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|uuid, _| live_uuids.contains(uuid));
    Ok(())
}

fn load_runtime_entity_chunk(
    runtime: &mut LocalWorldRuntime<'static>,
    stores: &PlayEntityChunkStores<'_>,
    position: ChunkPos,
) -> Result<(), String> {
    let mut loaded = stores
        .loaded_entity_chunks
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if loaded.contains(&position) {
        return Ok(());
    }
    let entities = runtime
        .dimension_mut("minecraft:overworld")
        .expect("the PLAY Overworld is registered")
        .load_entity_chunk(position, Limits::saved())
        .map_err(|error| {
            format!(
                "load PLAY entity chunk ({},{}): {error}",
                position.x, position.z
            )
        })?
        .unwrap_or_default();
    let mut preserved = Vec::new();
    let mut has_saved_entities = false;
    for tag in entities {
        match entity_persistence::decode(&tag, stores.saved_item_nbt) {
            Some(RestoredEntity::Item {
                uuid,
                stack,
                position,
                velocity,
                age,
                pickup_delay,
                on_ground,
            }) => match stores.item_entities.restore(
                stack,
                position,
                velocity,
                uuid,
                age,
                pickup_delay,
                on_ground,
            ) {
                Ok(_) => {
                    stores
                        .raw_entity_tags
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(uuid, tag);
                    has_saved_entities = true;
                }
                Err(_) => preserved.push(tag),
            },
            Some(RestoredEntity::ExperienceOrb {
                uuid,
                position,
                velocity,
                value,
                count,
                age,
                on_ground,
            }) => match stores
                .experience_orbs
                .restore(uuid, position, velocity, value, count, age, on_ground)
            {
                Ok(_) => {
                    stores
                        .raw_entity_tags
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(uuid, tag);
                    has_saved_entities = true;
                }
                Err(_) => preserved.push(tag),
            },
            Some(RestoredEntity::Mob {
                kind,
                uuid,
                position,
                velocity,
                yaw,
                pitch,
                health,
                max_health,
                on_ground,
                persistent,
                sheared,
                owner,
                sitting,
                wool_color,
                custom_name,
                villager_profession,
                villager_level,
                villager_xp,
                trade_uses,
                saddled,
            }) => {
                let restored = crate::mob_entity::definition(&kind)
                    .ok_or_else(|| format!("mob kind {kind} lost its definition during restore"));
                match restored.and_then(|definition| {
                    stores.mob_entities.restore(
                        definition, uuid, position, velocity, yaw, pitch, health, max_health,
                        on_ground, persistent,
                    )
                }) {
                    Ok(id) => {
                        if sheared {
                            stores.mob_entities.set_sheared(id, true);
                        }
                        if wool_color != 0 {
                            stores.mob_entities.set_wool_color(id, wool_color);
                        }
                        if let Some(name) = custom_name {
                            stores.mob_entities.set_custom_name(id, name);
                        }
                        if saddled {
                            stores.mob_entities.set_saddled(id, true);
                        }
                        stores.mob_entities.set_villager_data(
                            id,
                            villager_profession,
                            villager_level,
                            villager_xp,
                        );
                        stores.mob_entities.set_trade_uses(id, trade_uses);
                        if let Some(owner) = owner {
                            stores.mob_entities.set_owner(id, owner);
                            if sitting {
                                stores.mob_entities.toggle_sitting(id);
                            }
                        }
                        stores
                            .raw_entity_tags
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(uuid, tag);
                        has_saved_entities = true;
                    }
                    Err(_) => preserved.push(tag),
                }
            }
            None => preserved.push(tag),
        }
    }
    if !preserved.is_empty() {
        stores
            .preserved_entities
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(position, preserved);
        has_saved_entities = true;
    }
    if has_saved_entities {
        stores
            .entity_chunks_to_save
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(position);
    }
    loaded.insert(position);
    Ok(())
}

fn reconcile_player_chunks_from_runtime(
    runtime: &Mutex<LocalWorldRuntime<'static>>,
    player_chunks: &Mutex<HashMap<i32, ChunkPos>>,
    stores: &PlayEntityChunkStores<'_>,
    view_distance: i32,
    simulation_distance: i32,
    resolve_block: impl FnMut(&str) -> Option<TickTypeId>,
    resolve_fluid: impl FnMut(&str) -> Option<TickTypeId>,
) -> Result<(), String> {
    let mut players = player_chunks
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values()
        .map(|chunk| (chunk.x, chunk.z))
        .collect::<Vec<_>>();
    players.sort_unstable();

    let mut runtime = runtime.lock().unwrap_or_else(|error| error.into_inner());
    let (reconcile_result, parked_entities) = reconcile_runtime_player_chunks(
        &mut runtime,
        stores,
        players,
        view_distance,
        simulation_distance,
        resolve_block,
        resolve_fluid,
    )?;
    drop(runtime);
    unload_parked_entity_chunks(stores, &parked_entities);
    reconcile_result?;
    Ok(())
}

fn reconcile_runtime_player_chunks(
    runtime: &mut LocalWorldRuntime<'static>,
    stores: &PlayEntityChunkStores<'_>,
    mut players: Vec<(i32, i32)>,
    view_distance: i32,
    simulation_distance: i32,
    mut resolve_block: impl FnMut(&str) -> Option<TickTypeId>,
    mut resolve_fluid: impl FnMut(&str) -> Option<TickTypeId>,
) -> Result<(Result<(), String>, HashSet<ChunkPos>), String> {
    players.sort_unstable();
    let game_time = runtime.game_time();
    let (plan, retiring_entities) = {
        let dimension = runtime
            .dimension_mut("minecraft:overworld")
            .expect("the Play Overworld is registered");
        dimension
            .resident_mut()
            .update_chunk_tickets(Some(ChunkTicketSources {
                players,
                view_distance,
                simulation_distance,
                ..ChunkTicketSources::default()
            }));
        let plan = dimension
            .lifecycle_candidates(MAX_LIFECYCLE_CANDIDATES)
            .map_err(|error| format!("plan PLAY chunk lifecycle: {error}"))?;
        let levels = dimension.resident().chunk_tickets().levels();
        let retiring_entities = stores
            .loaded_entity_chunks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|chunk| !levels.fully_loaded(chunk.x, chunk.z))
            .copied()
            .collect::<HashSet<_>>();
        (plan, retiring_entities)
    };
    save_before_entity_chunk_reconcile(runtime, stores, &retiring_entities, |runtime| {
        let dimension = runtime
            .dimension_mut("minecraft:overworld")
            .expect("the Play Overworld is registered");
        let reconcile_result = dimension
            .reconcile_ticketed_chunks(
                plan.candidates,
                Limits::saved(),
                game_time,
                &mut resolve_block,
                &mut resolve_fluid,
            )
            .map(|_| ())
            .map_err(|error| format!("reconcile PLAY chunk tickets: {error}"));
        let parked_entities = retiring_entities
            .iter()
            .copied()
            .filter(|chunk| dimension.is_chunk_parked(*chunk))
            .collect::<HashSet<_>>();
        (reconcile_result, parked_entities)
    })
}

fn save_before_entity_chunk_reconcile(
    runtime: &mut LocalWorldRuntime<'static>,
    stores: &PlayEntityChunkStores<'_>,
    retiring_chunks: &HashSet<ChunkPos>,
    reconcile: impl FnOnce(&mut LocalWorldRuntime<'static>) -> (Result<(), String>, HashSet<ChunkPos>),
) -> Result<(Result<(), String>, HashSet<ChunkPos>), String> {
    if !retiring_chunks.is_empty() {
        save_runtime_entity_chunks_for(runtime, stores, Some(retiring_chunks))?;
    }
    Ok(reconcile(runtime))
}

fn unload_parked_entity_chunks(stores: &PlayEntityChunkStores<'_>, chunks: &HashSet<ChunkPos>) {
    if chunks.is_empty() {
        return;
    }
    let coordinates = chunks
        .iter()
        .map(|chunk| (chunk.x, chunk.z))
        .collect::<HashSet<_>>();
    stores.item_entities.remove_chunks(&coordinates);
    stores.experience_orbs.remove_chunks(&coordinates);
    stores.mob_entities.remove_chunks(&coordinates);
    stores
        .loaded_entity_chunks
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|chunk| !chunks.contains(chunk));
    stores
        .entity_chunks_to_save
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|chunk| !chunks.contains(chunk));
    stores
        .preserved_entities
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|chunk, _| !chunks.contains(chunk));
    let mut live_uuids = stores
        .item_entities
        .all()
        .into_iter()
        .map(|item| item.uuid)
        .chain(stores.experience_orbs.all().into_iter().map(|orb| orb.uuid))
        .chain(stores.mob_entities.all().into_iter().map(|mob| mob.uuid))
        .collect::<HashSet<_>>();
    let preserved = stores
        .preserved_entities
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for entities in preserved.values() {
        for entity in entities {
            if let Some(uuid) = entity_persistence::uuid_from_tag(entity.get("UUID")) {
                live_uuids.insert(uuid);
            }
        }
    }
    stores
        .raw_entity_tags
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|uuid, _| live_uuids.contains(uuid));
}

fn entity_chunk(position: [f64; 3]) -> ChunkPos {
    ChunkPos::new(
        (position[0].floor() as i32).div_euclid(16),
        (position[2].floor() as i32).div_euclid(16),
    )
}

fn encode_center_chunk(
    proto: &ProtoChunk,
    light: horizon_protocol::chunk::LightData,
    resources: &ServerResources,
) -> Result<(Vec<u8>, horizon_world::chunk::ChunkData), String> {
    let position = proto.position();
    let mut chunk =
        play_chunk::encode_generated_chunk(proto, resources.registry, &resources.behaviours)?;
    let chunk_data = generated_chunk_data(proto, resources, Some(&light), true)?;
    play_chunk::overlay_saved_block_entities(&mut chunk, &chunk_data, resources)?;
    let packet = play::Clientbound::LevelChunkWithLight(play::LevelChunkWithLight {
        x: position.x,
        z: position.z,
        chunk,
        light,
    })
    .encode();
    Ok((packet, chunk_data))
}

// ── Player broadcast store ────────────────────────────────────────────────────
/// Snapshot of a connected player's state published into the shared store every
/// tick so other sessions can replicate it without locking the session thread.
#[derive(Clone, Debug)]
struct BroadcastedPlayer {
    entity_id: i32,
    uuid: u128,
    name: String,
    position: [f64; 3],
    yaw: f32,
    pitch: f32,
    on_ground: bool,
    game_mode: i32,
    shared_flags: i8,
    frozen_ticks: i32,
    pose: PlayerPose,
    effects: Vec<ActiveStatusEffect>,
    equipment: Vec<(u8, Option<Stack>)>,
    using_hand: Option<i32>,
    sleeping: bool,
}

#[derive(Default)]
struct PlayerBroadcast {
    /// entity_id → current snapshot; also used as the tab-list.
    players: Mutex<HashMap<i32, BroadcastedPlayer>>,
    /// Damage is applied by the target's owning session thread, never by the
    /// attacker thread. This keeps PlayerSession and its health owner single-writer.
    pending_attacks: Mutex<HashMap<i32, VecDeque<PendingPlayerAttack>>>,
    /// Private messages (`/msg`) delivered by the target's session.
    pending_messages: Mutex<HashMap<i32, VecDeque<String>>>,
    /// Kick reasons delivered by the target's own session thread.
    pending_kicks: Mutex<HashMap<i32, String>>,
    /// Aura effects (elder curse, warden darkness) applied by the
    /// target's own session: (effect name, duration, amplifier,
    /// game-event ID to send alongside, 0 = none).
    pending_effects: Mutex<HashMap<i32, VecDeque<(String, i32, i32, u8)>>>,
    /// Selector-command actions applied by the target's own session.
    pending_actions: Mutex<HashMap<i32, VecDeque<PendingPlayerAction>>>,
}

#[derive(Clone, Debug)]
enum PendingPlayerAction {
    Gamemode(i32),
    Teleport([f64; 3]),
    ClearEffects(Option<i32>),
    GiveItem(String, i32),
    ClearInventory(Option<String>, i32),
    Experience(i32, bool),
}

#[derive(Clone, Debug)]
struct PendingPlayerAttack {
    damage: f32,
    source_yaw: f32,
    /// Damage type id: `minecraft:player_attack` or `minecraft:mob_attack`.
    damage_name: &'static str,
    /// Set only for player attackers (death-message attribution).
    attacker_name: Option<String>,
    /// Signature status effect carried by the hit (husk hunger, stray
    /// slowness, ...): applied by the target session only when the hit
    /// actually lowered health, like the reference `doHurtTarget`.
    effect: Option<(&'static str, i32, i32)>,
    /// Knockback velocity applied to the target on a landed hit.
    knockback: [f64; 3],
}

impl PlayerBroadcast {
    fn publish(&self, state: BroadcastedPlayer) {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(state.entity_id, state);
    }

    fn remove(&self, entity_id: i32) {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id);
        self.pending_attacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id);
    }

    fn all(&self) -> Vec<BroadcastedPlayer> {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    fn queue_attack(&self, entity_id: i32, attack: PendingPlayerAttack) -> bool {
        if !self
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&entity_id)
        {
            return false;
        }
        let mut pending = self
            .pending_attacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let attacks = pending.entry(entity_id).or_default();
        // Bound queued work if a client floods attack packets while the target
        // session is stalled. A normal tick only needs a few events at most.
        if attacks.len() < PACKETS_PER_TICK {
            attacks.push_back(attack);
            true
        } else {
            false
        }
    }

    fn queue_message(&self, entity_id: i32, message: String) -> bool {
        if !self
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&entity_id)
        {
            return false;
        }
        let mut pending = self
            .pending_messages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let messages = pending.entry(entity_id).or_default();
        if messages.len() < 64 {
            messages.push_back(message);
            true
        } else {
            false
        }
    }

    fn take_messages(&self, entity_id: i32) -> Vec<String> {
        self.pending_messages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id)
            .map(VecDeque::into)
            .unwrap_or_default()
    }

    fn queue_kick(&self, entity_id: i32, reason: String) -> bool {
        if !self
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&entity_id)
        {
            return false;
        }
        self.pending_kicks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(entity_id, reason);
        true
    }

    fn take_kick(&self, entity_id: i32) -> Option<String> {
        self.pending_kicks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id)
    }

    fn queue_effect(
        &self,
        entity_id: i32,
        effect: &str,
        duration: i32,
        amplifier: i32,
        game_event: u8,
    ) {
        if !self
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&entity_id)
        {
            return;
        }
        let mut pending = self
            .pending_effects
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let effects = pending.entry(entity_id).or_default();
        if effects.len() < 16 {
            effects.push_back((effect.to_owned(), duration, amplifier, game_event));
        }
    }

    fn take_effects(&self, entity_id: i32) -> Vec<(String, i32, i32, u8)> {
        self.pending_effects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id)
            .map(VecDeque::into)
            .unwrap_or_default()
    }

    fn queue_action(&self, entity_id: i32, action: PendingPlayerAction) {
        if !self
            .players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&entity_id)
        {
            return;
        }
        let mut pending = self
            .pending_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let actions = pending.entry(entity_id).or_default();
        if actions.len() < 16 {
            actions.push_back(action);
        }
    }

    fn take_actions(&self, entity_id: i32) -> Vec<PendingPlayerAction> {
        self.pending_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id)
            .map(VecDeque::into)
            .unwrap_or_default()
    }

    fn take_attacks(&self, entity_id: i32) -> Vec<PendingPlayerAttack> {
        self.pending_attacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&entity_id)
            .map(VecDeque::into)
            .unwrap_or_default()
    }
}

// ── PlayServer ────────────────────────────────────────────────────────────────
/// Shared world admission state for the PLAY listener. The resident dimension
/// and generated chunk packet cache are shared; authoritative simulation and
/// cross-player updates remain incomplete.
pub(crate) struct PlayServer {
    world: Arc<PreparedPlayWorld>,
    entity_ids: EntityIdAllocator,
    players: Mutex<PlayerRegistry>,
    shutdown: Arc<AtomicBool>,
}

struct PlayerRegistry {
    by_uuid: HashMap<u128, i32>,
    max_players: usize,
}

impl Default for PlayerRegistry {
    fn default() -> Self {
        Self {
            by_uuid: HashMap::new(),
            max_players: 20,
        }
    }
}

/// Owns the shared world clock thread. Dropping or stopping the listener must
/// stop and join this thread before its world resources can be released.
pub(crate) struct WorldTickLoop {
    stop: SyncSender<()>,
    worker: Option<thread::JoinHandle<Result<(), String>>>,
}

impl WorldTickLoop {
    fn join_worker(&mut self) -> Result<(), String> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        let _ = self.stop.send(());
        worker
            .join()
            .map_err(|_| "PLAY world tick owner panicked".to_owned())?
    }

    pub(crate) fn stop_and_join(&mut self) -> Result<(), String> {
        self.join_worker()
    }
}

impl Drop for WorldTickLoop {
    fn drop(&mut self) {
        if let Err(error) = self.join_worker() {
            eprintln!("Borizon final world save: {error}");
        }
    }
}

impl PlayServer {
    pub(crate) fn new(world: Arc<PreparedPlayWorld>) -> Self {
        let max_players = world.max_players;
        let entity_ids = world.entity_ids.clone();
        Self {
            world,
            entity_ids,
            players: Mutex::new(PlayerRegistry {
                max_players,
                ..PlayerRegistry::default()
            }),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    /// Start one server-owned world clock. Connection threads never advance
    /// global time, so adding players cannot accelerate the world.
    pub(crate) fn start_world_tick_loop(self: &Arc<Self>) -> std::io::Result<WorldTickLoop> {
        let server = Arc::clone(self);
        let (stop, stop_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("borizon-world-tick".into())
            .spawn(move || -> Result<(), String> {
                // Main's autosave interval at the fixed 20 TPS used here:
                // 300 seconds of ticks, with its 100-tick minimum.
                const AUTOSAVE_TICKS: i64 = 20 * 300;
                let mut ticks_until_autosave = AUTOSAVE_TICKS.max(100);
                let mut next_tick = Instant::now() + SERVER_TICK;
                loop {
                    let now = Instant::now();
                    if now < next_tick {
                        match stop_rx.recv_timeout(next_tick - now) {
                            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                    }
                    while Instant::now() >= next_tick {
                        ticks_until_autosave -= 1;
                        let autosave = ticks_until_autosave <= 0;
                        if autosave {
                            ticks_until_autosave = AUTOSAVE_TICKS.max(100);
                        }
                        if let Err(error) = Self::tick_shared_world(&server.world, autosave) {
                            eprintln!("Borizon world tick: {error}");
                        }
                        next_tick += SERVER_TICK;
                        match stop_rx.try_recv() {
                            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => {
                                return Self::save_final_world(&server.world);
                            }
                            Err(mpsc::TryRecvError::Empty) => {}
                        }
                    }
                }
                Self::save_final_world(&server.world)
            })?;
        Ok(WorldTickLoop {
            stop,
            worker: Some(worker),
        })
    }

    fn save_final_world(world: &PreparedPlayWorld) -> Result<(), String> {
        let mut runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        save_runtime_dirty_chunks(&mut runtime, &world.resources)?;
        save_runtime_entity_chunks(&mut runtime, world)?;
        runtime
            .save_world_data()
            .map_err(|error| format!("save final PLAY world data: {error}"))?;
        runtime
            .sync_regions()
            .map_err(|error| format!("sync final PLAY Anvil regions: {error}"))?;
        Ok(())
    }

    fn tick_shared_world(world: &PreparedPlayWorld, autosave: bool) -> Result<(), String> {
        // Force-loaded chunks stay generated and entity-loaded even
        // with no player near (vanilla forceload ticket, simplified).
        {
            let forced: Vec<ChunkPos> = world
                .forced_chunks
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter()
                .copied()
                .collect();
            for position in forced {
                let _ = world.request_chunk(position);
                let _ = world.ensure_entity_chunk_loaded(position);
            }
        }
        let orb_targets = world.experience_orb_targets();
        let mut runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        runtime.advance_game_time();
        let daylight = runtime.game_rules().bool("advance_time");
        runtime
            .advance_dimension_day_time("minecraft:overworld", daylight)
            .ok_or_else(|| "PLAY Overworld disappeared from the shared world runtime".to_owned())?;
        // Weather cycle: timers under the advance_weather gamerule,
        // levels always interpolate; changes broadcast as game events
        // 7 (rain) and 8 (thunder) like vanilla.
        {
            let advance = runtime.game_rules().bool("advance_weather");
            let (rain, thunder, changed) = {
                let mut weather = world
                    .weather
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let before = (weather.rain_level.1, weather.thunder_level.1);
                if advance {
                    let mut random = world
                        .loot_random
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    weather.tick_timers(&mut random);
                }
                weather.tick_levels();
                let after = (weather.rain_level.1, weather.thunder_level.1);
                (after.0, after.1, before != after)
            };
            if changed {
                // publish after runtime lock? level_events is its own
                // lock and sessions never hold it while taking runtime.
                world.publish_game_event(7, rain)?;
                world.publish_game_event(8, thunder)?;
            }
            if autosave {
                let weather = *world
                    .weather
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let _ = horizon_world::world_saved_data::WorldSavedData::new(&world.world_root)
                    .save_weather(&weather);
            }
        }
        // Sleep: when enough survival/adventure players sleep through
        // the night (players_sleeping_percentage), jump to morning and
        // clear the weather like vanilla ServerLevel sleep skip.
        {
            let players = world.player_broadcast.all();
            let eligible: Vec<_> = players
                .iter()
                .filter(|player| matches!(player.game_mode, 0 | 2))
                .collect();
            let sleeping = eligible.iter().filter(|player| player.sleeping).count();
            let percentage = runtime
                .game_rules()
                .int("players_sleeping_percentage")
                .clamp(0, 100) as usize;
            let needed = ((eligible.len() * percentage).div_ceil(100)).max(1);
            if !eligible.is_empty() && sleeping >= needed {
                let day_time = runtime
                    .dimension("minecraft:overworld")
                    .map_or(0, |dimension| dimension.day_time());
                let daytime = day_time.rem_euclid(24_000);
                if (12_542..23_460).contains(&daytime)
                    && let Some(dimension) = runtime.dimension_mut("minecraft:overworld")
                {
                    dimension.set_day_time(day_time - daytime + 24_000);
                    let mut weather = world
                        .weather
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    weather.raining = false;
                    weather.thundering = false;
                    weather.clear_time = weather.clear_time.max(12_000);
                }
            }
        }
        runtime.tick_scheduled(&world.resources.behaviours);
        runtime.tick_random_chunks(&world.resources.behaviours);
        runtime.run_block_events(&world.resources.behaviours);
        runtime.tick_block_entities(&world.resources.behaviours);
        // Enderman block pickup/place and zombie door breaking (hard):
        // run before the resident borrow so blocks can change.
        {
            let mut changes_made = false;
            for mob in world.mob_entities.all() {
                let feet = BlockPos::new(
                    mob.position[0].floor() as i32,
                    mob.position[1].floor() as i32,
                    mob.position[2].floor() as i32,
                );
                if mob.kind == "minecraft:snow_golem" && mob.age_ticks % 5 == 0 {
                    // Snow trail on solid ground.
                    let below = BlockPos::new(feet.x, feet.y - 1, feet.z);
                    let resident = runtime
                        .dimension("minecraft:overworld")
                        .expect("the PLAY Overworld is registered")
                        .resident();
                    if resident.level().is_loaded(feet) {
                        let feet_name = world
                            .resources
                            .registry
                            .state(resident.level().block_state(feet))
                            .map(|state| state.name.as_ref())
                            .unwrap_or("");
                        let below_solid = world
                            .resources
                            .behaviours
                            .facts(resident.level().block_state(below))
                            .flags
                            & state_flags::FULL_COLLISION
                            != 0;
                        if feet_name == "minecraft:air"
                            && below_solid
                            && let Some(snow) =
                                world.resources.registry.default_state("minecraft:snow")
                        {
                            runtime
                                .dimension_mut("minecraft:overworld")
                                .expect("the PLAY Overworld is registered")
                                .resident_mut()
                                .set_block(&world.resources.behaviours, feet, snow, 3);
                            changes_made = true;
                        }
                    }
                }
                if mob.kind == "minecraft:enderman" && mob.age_ticks % 200 == 0 {
                    let resident = runtime
                        .dimension("minecraft:overworld")
                        .expect("the PLAY Overworld is registered")
                        .resident();
                    if mob.carried_block.is_none() {
                        // Pick up a carryable block beside the feet.
                        for offset in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                            let pos = BlockPos::new(feet.x + offset.0, feet.y, feet.z + offset.1);
                            if !resident.level().is_loaded(pos) {
                                continue;
                            }
                            let state = resident.level().block_state(pos);
                            let name = world
                                .resources
                                .registry
                                .state(state)
                                .map(|state| state.name.to_string())
                                .unwrap_or_default();
                            if matches!(
                                name.as_str(),
                                "minecraft:dirt"
                                    | "minecraft:grass_block"
                                    | "minecraft:sand"
                                    | "minecraft:gravel"
                                    | "minecraft:clay"
                                    | "minecraft:pumpkin"
                                    | "minecraft:melon"
                                    | "minecraft:tnt"
                                    | "minecraft:podzol"
                                    | "minecraft:mycelium"
                            ) {
                                if let Some(air) =
                                    world.resources.registry.default_state("minecraft:air")
                                {
                                    runtime
                                        .dimension_mut("minecraft:overworld")
                                        .expect("the PLAY Overworld is registered")
                                        .resident_mut()
                                        .set_block(&world.resources.behaviours, pos, air, 3);
                                    world.mob_entities.set_carried_block(mob.id, Some(name));
                                    changes_made = true;
                                }
                                break;
                            }
                        }
                    } else if let Some(carried) = &mob.carried_block {
                        // Place it on solid ground beside the feet.
                        for offset in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                            let pos = BlockPos::new(feet.x + offset.0, feet.y, feet.z + offset.1);
                            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
                            if !resident.level().is_loaded(pos) {
                                continue;
                            }
                            let state = resident.level().block_state(pos);
                            let name = world
                                .resources
                                .registry
                                .state(state)
                                .map(|state| state.name.as_ref())
                                .unwrap_or("");
                            let below_solid = world
                                .resources
                                .behaviours
                                .facts(resident.level().block_state(below))
                                .flags
                                & state_flags::FULL_COLLISION
                                != 0;
                            if name == "minecraft:air" && below_solid {
                                if let Some(block_state) =
                                    world.resources.registry.default_state(carried)
                                {
                                    runtime
                                        .dimension_mut("minecraft:overworld")
                                        .expect("the PLAY Overworld is registered")
                                        .resident_mut()
                                        .set_block(
                                            &world.resources.behaviours,
                                            pos,
                                            block_state,
                                            3,
                                        );
                                    world.mob_entities.set_carried_block(mob.id, None);
                                    changes_made = true;
                                }
                                break;
                            }
                        }
                    }
                }
                if mob.kind == "minecraft:sheep" && mob.sheared && mob.age_ticks % 200 == 0 {
                    // Grazing: sheared sheep eats grass, regrows wool,
                    // grass block becomes dirt.
                    let below = BlockPos::new(feet.x, feet.y - 1, feet.z);
                    let resident = runtime
                        .dimension("minecraft:overworld")
                        .expect("the PLAY Overworld is registered")
                        .resident();
                    if resident.level().is_loaded(below) {
                        let state = resident.level().block_state(below);
                        let name = world
                            .resources
                            .registry
                            .state(state)
                            .map(|state| state.name.as_ref())
                            .unwrap_or("");
                        if name == "minecraft:grass_block"
                            && let Some(dirt) =
                                world.resources.registry.default_state("minecraft:dirt")
                        {
                            runtime
                                .dimension_mut("minecraft:overworld")
                                .expect("the PLAY Overworld is registered")
                                .resident_mut()
                                .set_block(&world.resources.behaviours, below, dirt, 3);
                            world.mob_entities.set_wool_color(mob.id, mob.wool_color);
                            changes_made = true;
                        }
                    }
                }
                if mob.kind == "minecraft:zombie"
                    && world.difficulty() == 3
                    && mob.blocked_horizontal
                    && mob.age_ticks % 60 == 0
                {
                    // Hard-mode zombies break wooden doors they push on.
                    let resident = runtime
                        .dimension("minecraft:overworld")
                        .expect("the PLAY Overworld is registered")
                        .resident();
                    for offset in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                        let pos = BlockPos::new(feet.x + offset.0, feet.y, feet.z + offset.1);
                        if !resident.level().is_loaded(pos) {
                            continue;
                        }
                        let state = resident.level().block_state(pos);
                        let name = world
                            .resources
                            .registry
                            .state(state)
                            .map(|state| state.name.to_string())
                            .unwrap_or_default();
                        if name.ends_with("_door") && name != "minecraft:iron_door" {
                            if let Some(air) =
                                world.resources.registry.default_state("minecraft:air")
                            {
                                let dimension = runtime
                                    .dimension_mut("minecraft:overworld")
                                    .expect("the PLAY Overworld is registered");
                                dimension.resident_mut().set_block(
                                    &world.resources.behaviours,
                                    pos,
                                    air,
                                    3,
                                );
                                dimension.resident_mut().set_block(
                                    &world.resources.behaviours,
                                    BlockPos::new(pos.x, pos.y + 1, pos.z),
                                    air,
                                    3,
                                );
                                changes_made = true;
                                world.publish_named_sound(
                                    mob.position,
                                    "minecraft:entity.zombie.break_wooden_door",
                                    2.0,
                                    1.0,
                                )?;
                            }
                            break;
                        }
                    }
                }
            }
            if changes_made {
                let changes = runtime.take_block_changes();
                let events = runtime.take_level_events();
                world.publish_block_changes(changes)?;
                world.publish_level_events(events)?;
            }
        }
        let resident = runtime
            .dimension("minecraft:overworld")
            .expect("the PLAY Overworld is registered")
            .resident();
        let border = runtime
            .dimension("minecraft:overworld")
            .expect("the PLAY Overworld is registered")
            .border();
        let entity_ticking = resident.chunk_tickets().levels();
        world.item_entities.tick_with_stack(
            |item, wanted| {
                let block = BlockPos::new(
                    item.position[0].floor() as i32,
                    item.position[1].floor() as i32,
                    item.position[2].floor() as i32,
                );
                if !resident.level().is_loaded(block)
                    || !entity_ticking.entity_ticking_at(block.x, block.z)
                {
                    return Ok(None);
                }
                match crate::play_collision::resolve_item_move(
                    resident.level(),
                    border.geometry(),
                    &world.resources,
                    item.id,
                    item.position,
                    wanted,
                    item.on_ground,
                ) {
                    Ok(moved) => Ok(Some(moved)),
                    Err(error) if error.contains("unloaded chunk") => Ok(None),
                    Err(error) => Err(format!("tick dropped item {}: {error}", item.id)),
                }
            },
            |stack| {
                world.resources.loot.max_stack(
                    world
                        .resources
                        .item_ids
                        .name(stack.item)
                        .unwrap_or_default(),
                )
            },
        )?;
        world.experience_orbs.tick(&orb_targets, |orb, wanted| {
            let block = BlockPos::new(
                orb.position[0].floor() as i32,
                orb.position[1].floor() as i32,
                orb.position[2].floor() as i32,
            );
            if !resident.level().is_loaded(block)
                || !entity_ticking.entity_ticking_at(block.x, block.z)
            {
                return Ok(None);
            }
            match crate::play_collision::resolve_experience_orb_move(
                resident.level(),
                border.geometry(),
                &world.resources,
                orb.id,
                orb.position,
                wanted,
                orb.on_ground,
            ) {
                Ok(moved) => Ok(Some(moved)),
                Err(error) if error.contains("unloaded chunk") => Ok(None),
                Err(error) => Err(format!("tick experience orb {}: {error}", orb.id)),
            }
        })?;
        // Mob deaths inside this tick defer their loot until the runtime
        // lock drops: `spawn_mob_death_loot` reads game rules through the
        // same lock, so calling it here would deadlock the tick.
        let mut deferred_mob_loot: Vec<(String, [f64; 3], f64)> = Vec::new();
        let day_time = runtime
            .dimension("minecraft:overworld")
            .map_or(0, |dimension| dimension.day_time())
            .rem_euclid(24_000);
        // Mob AI (first slice): hostile mobs steer toward the nearest
        // survival/adventure player inside their follow range and melee
        // when close. Pathfinding, senses and goals are the E3 extraction;
        // this is straight-line steering with a jump when blocked, using
        // attribute defaults from the official bundle.
        let mob_targets: Vec<BroadcastedPlayer> = if world.difficulty() == 0 {
            Vec::new()
        } else {
            world
                .player_broadcast
                .all()
                .into_iter()
                .filter(|player| matches!(player.game_mode, 0 | 2))
                .collect()
        };
        let nearest_target = |position: [f64; 3], follow_range: f64| {
            mob_targets
                .iter()
                .map(|player| {
                    let dx = player.position[0] - position[0];
                    let dy = player.position[1] - position[1];
                    let dz = player.position[2] - position[2];
                    (dx * dx + dy * dy + dz * dz, player)
                })
                .filter(|(distance_squared, _)| *distance_squared <= follow_range * follow_range)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, player)| player)
        };
        let mob_sees_player = |mob: &MobEntity, player: &BroadcastedPlayer| {
            let level = resident.level();
            has_line_of_sight(
                [
                    mob.position[0],
                    mob.position[1] + mob.height * 0.85,
                    mob.position[2],
                ],
                [
                    player.position[0],
                    player.position[1] + 1.62,
                    player.position[2],
                ],
                |cell| {
                    let pos = BlockPos::new(cell[0], cell[1], cell[2]);
                    level.is_loaded(pos)
                        && world
                            .resources
                            .behaviours
                            .facts(level.block_state(pos))
                            .flags
                            & state_flags::FULL_COLLISION
                            != 0
                },
            )
        };
        // Senses: a hostile acquires a target it can see (line of
        // sight), hear at close range, or was provoked by; it remembers
        // the last seen position for 5 seconds after sight breaks.
        // The aggressive metadata flag follows the same rule.
        for mob in world.mob_entities.all() {
            let hostile = crate::mob_entity::definition(&mob.kind)
                .is_some_and(|definition| definition.hostile);
            let mut aggressive = false;
            if hostile {
                let follow_range = world
                    .resources
                    .entity_attribute_default(&mob.kind, "minecraft:follow_range")
                    .unwrap_or(16.0);
                if let Some(target) = nearest_target(mob.position, follow_range) {
                    let distance = (0..3)
                        .map(|axis| (target.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    if distance <= 4.0 || mob.aggro || mob_sees_player(&mob, target) {
                        world
                            .mob_entities
                            .remember_target(mob.id, target.position, mob.age_ticks);
                        aggressive = true;
                    }
                }
                if !aggressive {
                    aggressive = mob.last_seen_pos.is_some()
                        && mob.age_ticks.saturating_sub(mob.last_seen_tick) < 100;
                }
            }
            if aggressive != mob.aggressive {
                world.mob_entities.set_aggressive(mob.id, aggressive);
            }
        }
        // Enderman stare aggro: a survival player looking straight at its
        // head inside 64 blocks provokes it (vanilla Enderman.isLookingAtMe
        // without the pumpkin/line-of-sight refinements yet).
        for mob in world.mob_entities.all() {
            if mob.aggro
                || !crate::mob_entity::definition(&mob.kind)
                    .is_some_and(|definition| definition.neutral_until_provoked)
            {
                continue;
            }
            let eye = [mob.position[0], mob.position[1] + 2.55, mob.position[2]];
            for player in &mob_targets {
                // Carved pumpkin on the head blocks stare aggro.
                let wearing_pumpkin = player.equipment.iter().any(|(slot, stack)| {
                    *slot == 5
                        && stack.as_ref().is_some_and(|stack| {
                            world.resources.item_ids.name(stack.item)
                                == Some("minecraft:carved_pumpkin")
                        })
                });
                if wearing_pumpkin {
                    continue;
                }
                let delta = [
                    eye[0] - player.position[0],
                    eye[1] - (player.position[1] + 1.62),
                    eye[2] - player.position[2],
                ];
                let distance =
                    (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
                if distance > 64.0 || distance < 0.001 {
                    continue;
                }
                let yaw = f64::from(player.yaw).to_radians();
                let pitch = f64::from(player.pitch).to_radians();
                let look = [
                    -yaw.sin() * pitch.cos(),
                    -pitch.sin(),
                    yaw.cos() * pitch.cos(),
                ];
                let dot = (look[0] * delta[0] + look[1] * delta[1] + look[2] * delta[2]) / distance;
                if dot > 0.995 && mob_sees_player(&mob, player) {
                    world.mob_entities.set_aggro(mob.id);
                    break;
                }
            }
        }
        // Pathfinding pre-pass (outside the store lock the tick holds):
        // hostile chasers refresh an A* path to their target twice a
        // second; steering follows waypoints when a path exists.
        for mob in world.mob_entities.all() {
            let Some(definition) = crate::mob_entity::definition(&mob.kind) else {
                continue;
            };
            if !definition.hostile || definition.ranged || mob.age_ticks % 10 != 0 {
                continue;
            }
            let follow_range = world
                .resources
                .entity_attribute_default(&mob.kind, "minecraft:follow_range")
                .unwrap_or(16.0);
            let Some(target) = nearest_target(mob.position, follow_range) else {
                if !mob.path.is_empty() {
                    world.mob_entities.set_path(mob.id, Vec::new());
                }
                continue;
            };
            let start = [
                mob.position[0].floor() as i32,
                mob.position[1].floor() as i32,
                mob.position[2].floor() as i32,
            ];
            let goal = [
                target.position[0].floor() as i32,
                target.position[1].floor() as i32,
                target.position[2].floor() as i32,
            ];
            let level = resident.level();
            let path = find_mob_path(start, goal, |cell| {
                let pos = BlockPos::new(cell[0], cell[1], cell[2]);
                level.is_loaded(pos)
                    && world
                        .resources
                        .behaviours
                        .facts(level.block_state(pos))
                        .flags
                        & state_flags::FULL_COLLISION
                        != 0
            })
            .unwrap_or_default();
            world.mob_entities.set_path(mob.id, path);
        }
        // Villager job sites: an untraded villager claims the profession
        // of a workstation block nearby (vanilla POI claim, radius here
        // 4); trading locks the profession through villager_xp.
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:villager" || mob.villager_xp > 0 || mob.age_ticks % 100 != 0 {
                continue;
            }
            let feet = [
                mob.position[0].floor() as i32,
                mob.position[1].floor() as i32,
                mob.position[2].floor() as i32,
            ];
            let mut claimed = None;
            'scan: for dx in -4..=4 {
                for dy in -2..=2 {
                    for dz in -4..=4 {
                        let pos = BlockPos::new(feet[0] + dx, feet[1] + dy, feet[2] + dz);
                        if !resident.level().is_loaded(pos) {
                            continue;
                        }
                        let state = resident.level().block_state(pos);
                        let name = world
                            .resources
                            .registry
                            .state(state)
                            .map(|state| state.name.as_ref())
                            .unwrap_or("");
                        claimed = match name {
                            "minecraft:composter" => Some("minecraft:farmer"),
                            "minecraft:lectern" => Some("minecraft:librarian"),
                            "minecraft:brewing_stand" => Some("minecraft:cleric"),
                            "minecraft:blast_furnace" => Some("minecraft:armorer"),
                            "minecraft:smoker" => Some("minecraft:butcher"),
                            "minecraft:barrel" => Some("minecraft:fisherman"),
                            "minecraft:fletching_table" => Some("minecraft:fletcher"),
                            "minecraft:cauldron" => Some("minecraft:leatherworker"),
                            "minecraft:stonecutter" => Some("minecraft:mason"),
                            "minecraft:loom" => Some("minecraft:shepherd"),
                            "minecraft:smithing_table" => Some("minecraft:toolsmith"),
                            "minecraft:grindstone" => Some("minecraft:weaponsmith"),
                            "minecraft:cartography_table" => Some("minecraft:cartographer"),
                            _ => None,
                        };
                        if claimed.is_some() {
                            break 'scan;
                        }
                    }
                }
            }
            if let Some(profession) = claimed
                && mob.villager_profession.as_deref() != Some(profession)
            {
                world
                    .mob_entities
                    .set_villager_profession(mob.id, profession);
            }
        }
        // Water occupancy for buoyancy (feet block fluid).
        for mob in world.mob_entities.all() {
            let pos = BlockPos::new(
                mob.position[0].floor() as i32,
                mob.position[1].floor() as i32,
                mob.position[2].floor() as i32,
            );
            let in_water = resident.level().is_loaded(pos)
                && matches!(
                    world
                        .resources
                        .behaviours
                        .facts(resident.level().block_state(pos))
                        .fluid
                        .kind()
                        .index(),
                    1 | 2
                );
            if in_water != mob.in_water {
                world.mob_entities.set_in_water(mob.id, in_water);
            }
        }
        let zombie_positions: Vec<[f64; 3]> = world
            .mob_entities
            .all()
            .iter()
            .filter(|mob| {
                matches!(
                    mob.kind.as_str(),
                    "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned"
                )
            })
            .map(|mob| mob.position)
            .collect();
        let cat_positions: Vec<[f64; 3]> = world
            .mob_entities
            .all()
            .iter()
            .filter(|mob| matches!(mob.kind.as_str(), "minecraft:cat" | "minecraft:ocelot"))
            .map(|mob| mob.position)
            .collect();
        // Hostile mob positions for iron-golem defence steering.
        let hostile_positions: Vec<[f64; 3]> = world
            .mob_entities
            .all()
            .iter()
            .filter(|mob| {
                crate::mob_entity::definition(&mob.kind)
                    .is_some_and(|definition| definition.hostile && !definition.explodes)
            })
            .map(|mob| mob.position)
            .collect();
        let all_players = world.player_broadcast.all();
        let fall_events = world.mob_entities.tick(
            |mob| {
                let definition = crate::mob_entity::definition(&mob.kind)?;
                // Ridden mount: the rider's MoveVehicle drives it.
                if mob.rider.is_some() {
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [0.0, 0.0],
                        jump_velocity: None,
                        yaw: mob.yaw,
                        vertical_velocity: None,
                    });
                }
                // Tamed pet: sit still when told, else follow the owner
                // (teleport catch-up beyond 12 blocks is a later slice).
                // Mounts keep an owner too but do not follow.
                if let Some(owner) = &mob.owner
                    && matches!(
                        mob.kind.as_str(),
                        "minecraft:wolf" | "minecraft:cat" | "minecraft:allay" | "minecraft:parrot"
                    )
                {
                    if mob.sitting {
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [0.0, 0.0],
                            jump_velocity: None,
                            yaw: mob.yaw,
                            vertical_velocity: None,
                        });
                    }
                    if let Some(player) = all_players
                        .iter()
                        .find(|player| player.name.eq_ignore_ascii_case(owner))
                    {
                        let dx = player.position[0] - mob.position[0];
                        let dz = player.position[2] - mob.position[2];
                        let horizontal = (dx * dx + dz * dz).sqrt();
                        if horizontal > 2.0 {
                            let speed = world
                                .resources
                                .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                                .unwrap_or(0.3)
                                / 1.5;
                            return Some(crate::mob_entity::MobSteer {
                                velocity: [dx / horizontal * speed, dz / horizontal * speed],
                                jump_velocity: mob.blocked_horizontal.then_some(0.42),
                                yaw: (-dx).atan2(dz).to_degrees() as f32,
                                vertical_velocity: mob.in_water.then_some(0.04),
                            });
                        }
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [0.0, 0.0],
                            jump_velocity: None,
                            yaw: (-dx).atan2(dz).to_degrees() as f32,
                            vertical_velocity: None,
                        });
                    }
                }
                // Spiders are neutral while the sky is bright: they wander
                // like passives and only hunt in darkness.
                let spider_neutral = definition.neutral_in_daylight
                    && day_time < 12_000
                    && resident.level().sky_light(BlockPos::new(
                        mob.position[0].floor() as i32,
                        (mob.position[1] + mob.height).floor() as i32,
                        mob.position[2].floor() as i32,
                    )) - resident.level().sky_darken()
                        >= 12;
                if mob.kind == "minecraft:creeper"
                    && let Some(cat) = cat_positions.iter().min_by(|a, b| {
                        let dist = |pos: &[f64; 3]| {
                            (pos[0] - mob.position[0]).powi(2) + (pos[2] - mob.position[2]).powi(2)
                        };
                        dist(a).total_cmp(&dist(b))
                    })
                {
                    let dx = mob.position[0] - cat[0];
                    let dz = mob.position[2] - cat[2];
                    let horizontal = (dx * dx + dz * dz).sqrt();
                    if horizontal < 6.0 && horizontal > 0.001 {
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [dx / horizontal * 0.25, dz / horizontal * 0.25],
                            vertical_velocity: None,
                            jump_velocity: mob.blocked_horizontal.then_some(0.42),
                            yaw: (-dx).atan2(dz).to_degrees() as f32,
                        });
                    }
                }
                if definition.attacks_hostiles {
                    // Iron golem: chase the nearest hostile mob inside 16
                    // blocks, otherwise fall through to passive wander.
                    let nearest = hostile_positions
                        .iter()
                        .map(|position| {
                            let dx = position[0] - mob.position[0];
                            let dz = position[2] - mob.position[2];
                            (dx * dx + dz * dz, dx, dz)
                        })
                        .filter(|(distance_squared, _, _)| *distance_squared <= 256.0)
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    if let Some((_, dx, dz)) = nearest {
                        let horizontal = (dx * dx + dz * dz).sqrt();
                        let yaw = (-dx).atan2(dz).to_degrees() as f32;
                        if horizontal <= 1.8 {
                            return Some(crate::mob_entity::MobSteer {
                                velocity: [0.0, 0.0],
                                jump_velocity: None,
                                yaw,
                                vertical_velocity: None,
                            });
                        }
                        let speed = world
                            .resources
                            .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                            .unwrap_or(0.25)
                            / 2.0;
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [dx / horizontal * speed, dz / horizontal * speed],
                            jump_velocity: mob.blocked_horizontal.then(|| {
                                world
                                    .resources
                                    .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                                    .unwrap_or(0.42)
                            }),
                            yaw,
                            vertical_velocity: None,
                        });
                    }
                }
                let piglin_calm = (mob.kind == "minecraft:piglin"
                    && !mob.aggro
                    && nearest_target(mob.position, 16.0)
                        .is_none_or(|player| wearing_gold_armor(world, player)))
                    || (mob.kind == "minecraft:zombified_piglin" && !mob.aggro);
                if (!definition.hostile
                    && !(mob.aggro
                        && matches!(mob.kind.as_str(), "minecraft:bee" | "minecraft:wolf")))
                    || spider_neutral
                    || piglin_calm
                    || (definition.neutral_until_provoked && !mob.aggro)
                {
                    // Villagers flee zombies they can see nearby.
                    if mob.kind == "minecraft:villager"
                        && let Some(zombie) = zombie_positions.iter().min_by(|a, b| {
                            let dist = |pos: &[f64; 3]| {
                                (pos[0] - mob.position[0]).powi(2)
                                    + (pos[2] - mob.position[2]).powi(2)
                            };
                            dist(a).total_cmp(&dist(b))
                        })
                    {
                        let dx = mob.position[0] - zombie[0];
                        let dz = mob.position[2] - zombie[2];
                        let horizontal = (dx * dx + dz * dz).sqrt();
                        if horizontal < 8.0 && horizontal > 0.001 {
                            return Some(crate::mob_entity::MobSteer {
                                velocity: [dx / horizontal * 0.25, dz / horizontal * 0.25],
                                vertical_velocity: None,
                                jump_velocity: mob.blocked_horizontal.then_some(0.42),
                                yaw: (-dx).atan2(dz).to_degrees() as f32,
                            });
                        }
                    }
                    // Goat ram: a provoked goat charges the nearest
                    // player in bursts (knockback lands in melee).
                    if mob.kind == "minecraft:goat"
                        && mob.aggro
                        && let Some(player) = nearest_target(mob.position, 16.0)
                    {
                        let dx = player.position[0] - mob.position[0];
                        let dz = player.position[2] - mob.position[2];
                        let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
                        let speed = if mob.age_ticks % 100 < 30 { 0.45 } else { 0.15 };
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [dx / horizontal * speed, dz / horizontal * speed],
                            vertical_velocity: None,
                            jump_velocity: mob.blocked_horizontal.then_some(0.42),
                            yaw: (-dx).atan2(dz).to_degrees() as f32,
                        });
                    }
                    // Panic: a recently hurt passive flees the nearest
                    // player at chase speed.
                    if mob.age_ticks < mob.frightened_until
                        && let Some(player) = mob_targets.iter().min_by(|a, b| {
                            let da = (a.position[0] - mob.position[0]).powi(2)
                                + (a.position[2] - mob.position[2]).powi(2);
                            let db = (b.position[0] - mob.position[0]).powi(2)
                                + (b.position[2] - mob.position[2]).powi(2);
                            da.total_cmp(&db)
                        })
                    {
                        let dx = mob.position[0] - player.position[0];
                        let dz = mob.position[2] - player.position[2];
                        let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
                        let speed = world
                            .resources
                            .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                            .unwrap_or(0.25)
                            / 2.0;
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [dx / horizontal * speed, dz / horizontal * speed],
                            vertical_velocity: definition.flies.then_some(0.1),
                            jump_velocity: mob.blocked_horizontal.then(|| {
                                world
                                    .resources
                                    .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                                    .unwrap_or(0.42)
                            }),
                            yaw: (-dx).atan2(dz).to_degrees() as f32,
                        });
                    }
                    // Passive wander: a deterministic heading per mob per
                    // 4-second phase, idle one phase in three. Goals and
                    // pathfinding replace this in the E3 extraction.
                    let phase = mob.age_ticks / 80;
                    let hash = mob.uuid.wrapping_mul(0x9e3779b97f4a7c15).rotate_left(23)
                        ^ (phase as u128).wrapping_mul(0xbf58476d1ce4e5b9);
                    if hash % 3 == 0 {
                        return None;
                    }
                    let angle = (hash % 628) as f64 / 100.0;
                    let speed = world
                        .resources
                        .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                        .unwrap_or(0.2)
                        / 4.0;
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [angle.sin() * speed, angle.cos() * speed],
                        vertical_velocity: if definition.flies
                            || (mob.in_water && crate::mob_entity::is_aquatic(&mob.kind))
                        {
                            Some(
                                ((mob.age_ticks % 40) as f64 / 40.0 * std::f64::consts::TAU).sin()
                                    * 0.05,
                            )
                        } else {
                            None
                        },
                        jump_velocity: mob.blocked_horizontal.then(|| {
                            world
                                .resources
                                .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                                .unwrap_or(0.42)
                        }),
                        yaw: angle.to_degrees() as f32,
                    });
                }
                let follow_range = world
                    .resources
                    .entity_attribute_default(&mob.kind, "minecraft:follow_range")
                    .unwrap_or(16.0);
                let target = nearest_target(mob.position, follow_range)?;
                // Senses gate: chase the player only while seen/heard/
                // provoked; otherwise investigate the last seen spot
                // for 5 seconds, then give up (idle this tick).
                let target_distance = (0..3)
                    .map(|axis| (target.position[axis] - mob.position[axis]).powi(2))
                    .sum::<f64>()
                    .sqrt();
                let effective =
                    if target_distance <= 4.0 || mob.aggro || mob_sees_player(mob, target) {
                        target.position
                    } else if mob.age_ticks.saturating_sub(mob.last_seen_tick) < 100 {
                        mob.last_seen_pos?
                    } else {
                        return None;
                    };
                let dx = effective[0] - mob.position[0];
                let dz = effective[2] - mob.position[2];
                let horizontal = (dx * dx + dz * dz).sqrt();
                let yaw = (-dx).atan2(dz).to_degrees() as f32;
                if mob.kind == "minecraft:evoker" {
                    // CastingSpell stands still; AvoidEntity backs away
                    // inside 8 blocks; otherwise hold casting range.
                    let speed = world
                        .resources
                        .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                        .unwrap_or(0.5)
                        / 2.0;
                    let velocity = if mob.spell_id != 0 || horizontal >= 8.0 {
                        [0.0, 0.0]
                    } else if horizontal > 0.001 {
                        [-dx / horizontal * speed, -dz / horizontal * speed]
                    } else {
                        [0.0, 0.0]
                    };
                    return Some(crate::mob_entity::MobSteer {
                        velocity,
                        jump_velocity: mob.blocked_horizontal.then(|| {
                            world
                                .resources
                                .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                                .unwrap_or(0.42)
                        }),
                        yaw,
                        vertical_velocity: None,
                    });
                }
                if mob.kind == "minecraft:phantom" {
                    // Cats scare phantoms away.
                    if let Some(cat) = cat_positions.iter().find(|cat| {
                        (cat[0] - mob.position[0]).powi(2) + (cat[2] - mob.position[2]).powi(2)
                            < 256.0
                    }) {
                        let dx = mob.position[0] - cat[0];
                        let dz = mob.position[2] - cat[2];
                        let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [dx / horizontal * 0.3, dz / horizontal * 0.3],
                            jump_velocity: None,
                            yaw: (-dx).atan2(dz).to_degrees() as f32,
                            vertical_velocity: Some(0.2),
                        });
                    }
                    // Circle above the target, then swoop through it.
                    let swooping = mob.age_ticks % 160 >= 100;
                    let speed = if swooping { 0.35 } else { 0.2 };
                    let (vx, vz) = if horizontal > 0.001 {
                        if swooping {
                            (dx / horizontal * speed, dz / horizontal * speed)
                        } else {
                            // Orbit: perpendicular heading.
                            (-dz / horizontal * speed, dx / horizontal * speed)
                        }
                    } else {
                        (0.0, 0.0)
                    };
                    let target_y = if swooping {
                        effective[1] + 0.5
                    } else {
                        effective[1] + 8.0
                    };
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [vx, vz],
                        jump_velocity: None,
                        yaw,
                        vertical_velocity: Some(
                            ((target_y - mob.position[1]) * 0.1).clamp(-0.3, 0.3),
                        ),
                    });
                }
                if definition.beam && mob.beam_target != 0 {
                    // GuardianAttackGoal stops navigation while charging.
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [0.0, 0.0],
                        jump_velocity: None,
                        yaw,
                        vertical_velocity: None,
                    });
                }
                if definition.ranged && horizontal <= 16.0 {
                    // Ranged hostiles hold a firing band: back away inside
                    // 8 blocks, stand and shoot out to 16.
                    let speed = world
                        .resources
                        .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                        .unwrap_or(0.25)
                        / 2.0;
                    let velocity = if horizontal < 8.0 && horizontal > 0.001 {
                        [-dx / horizontal * speed, -dz / horizontal * speed]
                    } else if matches!(
                        mob.kind.as_str(),
                        "minecraft:skeleton" | "minecraft:stray" | "minecraft:bogged"
                    ) && horizontal > 0.001
                    {
                        // Skeleton strafe: sidestep, flipping direction
                        // every second while shooting.
                        let sign = if (mob.age_ticks / 20) % 2 == 0 {
                            1.0
                        } else {
                            -1.0
                        };
                        [
                            -dz / horizontal * speed * 0.6 * sign,
                            dx / horizontal * speed * 0.6 * sign,
                        ]
                    } else {
                        [0.0, 0.0]
                    };
                    return Some(crate::mob_entity::MobSteer {
                        velocity,
                        jump_velocity: if mob.kind == "minecraft:breeze" && mob.age_ticks % 40 == 0
                        {
                            // Breeze leap between wind-charge shots.
                            Some(0.6)
                        } else {
                            mob.blocked_horizontal.then(|| {
                                world
                                    .resources
                                    .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                                    .unwrap_or(0.42)
                            })
                        },
                        yaw,
                        vertical_velocity: None,
                    });
                }
                if horizontal <= 1.2 {
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [0.0, 0.0],
                        jump_velocity: None,
                        yaw,
                        vertical_velocity: None,
                    });
                }
                if definition.hops_and_splits {
                    // Slimes hop: sit half the cycle, then leap toward
                    // the target. Airborne steering stays straight.
                    if mob.age_ticks % 20 < 10 && mob.on_ground {
                        return Some(crate::mob_entity::MobSteer {
                            velocity: [0.0, 0.0],
                            jump_velocity: None,
                            yaw,
                            vertical_velocity: None,
                        });
                    }
                    let hop_speed = 0.22;
                    return Some(crate::mob_entity::MobSteer {
                        velocity: [dx / horizontal * hop_speed, dz / horizontal * hop_speed],
                        jump_velocity: mob.on_ground.then_some(0.42),
                        yaw,
                        vertical_velocity: None,
                    });
                }
                // movement_speed is an attribute scale, not blocks/tick;
                // half of it matches the zombie's vanilla chase pace until
                // the living travel kernel is ported per mob.
                let speed = world
                    .resources
                    .entity_attribute_default(&mob.kind, "minecraft:movement_speed")
                    .unwrap_or(0.23)
                    / 2.0
                    * if mob.baby && mob.kind.contains("zombie") {
                        1.5
                    } else {
                        1.0
                    };
                // Follow the A* path when one exists: aim at the first
                // waypoint still ahead, else straight at the target.
                let (aim_x, aim_z) = mob
                    .path
                    .iter()
                    .map(|cell| (f64::from(cell[0]) + 0.5, f64::from(cell[2]) + 0.5))
                    .find(|(x, z)| {
                        (x - mob.position[0]).powi(2) + (z - mob.position[2]).powi(2) > 0.36
                    })
                    .unwrap_or((target.position[0], target.position[2]));
                let adx = aim_x - mob.position[0];
                let adz = aim_z - mob.position[2];
                let aim_horizontal = (adx * adx + adz * adz).sqrt().max(0.001);
                Some(crate::mob_entity::MobSteer {
                    velocity: [adx / aim_horizontal * speed, adz / aim_horizontal * speed],
                    vertical_velocity: if definition.flies {
                        Some(((target.position[1] + 1.0 - mob.position[1]) * 0.1).clamp(-0.2, 0.2))
                    } else if matches!(
                        mob.kind.as_str(),
                        "minecraft:spider" | "minecraft:cave_spider"
                    ) && mob.blocked_horizontal
                    {
                        // Spider climbing: steady rise against the wall.
                        Some(0.2)
                    } else if mob.in_water && crate::mob_entity::is_aquatic(&mob.kind) {
                        // Swim toward the target's depth.
                        Some(((target.position[1] - mob.position[1]) * 0.1).clamp(-0.2, 0.2))
                    } else if mob.in_water {
                        Some(0.04)
                    } else {
                        None
                    },
                    jump_velocity: mob.blocked_horizontal.then(|| {
                        world
                            .resources
                            .entity_attribute_default(&mob.kind, "minecraft:jump_strength")
                            .unwrap_or(0.42)
                    }),
                    yaw,
                })
            },
            |mob, wanted| {
                let block = BlockPos::new(
                    mob.position[0].floor() as i32,
                    mob.position[1].floor() as i32,
                    mob.position[2].floor() as i32,
                );
                if !resident.level().is_loaded(block)
                    || !entity_ticking.entity_ticking_at(block.x, block.z)
                {
                    return Ok(None);
                }
                let step_height = crate::mob_entity::definition(&mob.kind)
                    .map_or(0.6, |definition| definition.step_height);
                match crate::play_collision::resolve_mob_move(
                    resident.level(),
                    border.geometry(),
                    &world.resources,
                    mob.id,
                    mob.position,
                    wanted,
                    mob.on_ground,
                    mob.width,
                    mob.height,
                    step_height,
                ) {
                    Ok(moved) => Ok(Some(moved)),
                    Err(error) if error.contains("unloaded chunk") => Ok(None),
                    Err(error) => Err(format!("tick mob {}: {error}", mob.id)),
                }
            },
        )?;
        for event in fall_events {
            world
                .entity_chunks_to_save
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(entity_chunk(event.position));
            world.publish_entity_status(
                event.id,
                event.position,
                if event.died { 3 } else { 2 },
            )?;
            world.publish_mob_sound(
                &event.kind,
                event.position,
                if event.died { "death" } else { "hurt" },
            )?;
            if event.died {
                deferred_mob_loot.push((event.kind, event.position, event.width));
            }
        }
        for mob in world.mob_entities.all() {
            if mob.attack_cooldown > 0
                || !crate::mob_entity::definition(&mob.kind).is_some_and(|definition| {
                    definition.hostile
                        && !definition.ranged
                        && !definition.explodes
                        && !definition.beam
                })
                || (crate::mob_entity::definition(&mob.kind)
                    .is_some_and(|definition| definition.neutral_until_provoked)
                    && !mob.aggro)
                || (crate::mob_entity::definition(&mob.kind)
                    .is_some_and(|definition| definition.neutral_in_daylight)
                    && day_time < 12_000
                    && resident.level().sky_light(BlockPos::new(
                        mob.position[0].floor() as i32,
                        (mob.position[1] + mob.height).floor() as i32,
                        mob.position[2].floor() as i32,
                    )) - resident.level().sky_darken()
                        >= 12)
            {
                continue;
            }
            let Some(target) = nearest_target(mob.position, 2.2) else {
                continue;
            };
            if !mob_sees_player(&mob, target) {
                continue;
            }
            if mob.kind == "minecraft:piglin" && !mob.aggro && wearing_gold_armor(world, target) {
                continue;
            }
            if !world.mob_entities.try_attack(mob.id) {
                continue;
            }
            let damage = if crate::mob_entity::definition(&mob.kind)
                .is_some_and(|definition| definition.hops_and_splits)
            {
                // Slime damage scales with size; small slimes are harmless.
                if mob.width < 0.6 {
                    0.0
                } else if mob.width < 1.5 {
                    2.0
                } else {
                    4.0
                }
            } else {
                world
                    .resources
                    .entity_attribute_default(&mob.kind, "minecraft:attack_damage")
                    .unwrap_or(1.0) as f32
            };
            if damage <= 0.0 {
                continue;
            }
            if mob.kind == "minecraft:bee" {
                // A stung bee loses its stinger and dies within a minute.
                world.mob_entities.set_lifetime(mob.id, 1200);
            }
            let dx = target.position[0] - mob.position[0];
            let dz = target.position[2] - mob.position[2];
            let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
            let knockback_power = match mob.kind.as_str() {
                // Goat ram, hoglin and ravager shove much harder.
                "minecraft:goat" | "minecraft:hoglin" | "minecraft:zoglin"
                | "minecraft:ravager" => 0.9,
                _ => 0.4,
            };
            world.player_broadcast.queue_attack(
                target.entity_id,
                PendingPlayerAttack {
                    damage,
                    source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                    damage_name: "minecraft:mob_attack",
                    attacker_name: None,
                    effect: crate::mob_entity::melee_signature_effect(
                        &mob.kind,
                        world.difficulty(),
                    ),
                    knockback: [
                        dx / horizontal * knockback_power,
                        0.4,
                        dz / horizontal * knockback_power,
                    ],
                },
            );
        }
        // Iron golems melee hostile mobs in reach (never creepers).
        for golem in world.mob_entities.all() {
            if golem.attack_cooldown > 0
                || !crate::mob_entity::definition(&golem.kind)
                    .is_some_and(|definition| definition.attacks_hostiles)
            {
                continue;
            }
            let target = world
                .mob_entities
                .all()
                .into_iter()
                .filter(|mob| {
                    crate::mob_entity::definition(&mob.kind)
                        .is_some_and(|definition| definition.hostile && !definition.explodes)
                })
                .map(|mob| {
                    let distance_squared = (0..3)
                        .map(|axis| (mob.position[axis] - golem.position[axis]).powi(2))
                        .sum::<f64>();
                    (distance_squared, mob)
                })
                .filter(|(distance_squared, _)| *distance_squared <= 2.8 * 2.8)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, mob)| mob);
            let Some(target) = target else { continue };
            if !world.mob_entities.try_attack(golem.id) {
                continue;
            }
            let damage = world
                .resources
                .entity_attribute_default(&golem.kind, "minecraft:attack_damage")
                .unwrap_or(15.0) as f32;
            let dx = target.position[0] - golem.position[0];
            let dz = target.position[2] - golem.position[2];
            let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
            if let Some(outcome) = world.mob_entities.hurt(
                target.id,
                damage,
                [dx / horizontal * 0.6, 0.5, dz / horizontal * 0.6],
            ) {
                world
                    .entity_chunks_to_save
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(entity_chunk(outcome.position));
                world.publish_entity_status(
                    target.id,
                    outcome.position,
                    if outcome.died { 3 } else { 2 },
                )?;
                world.publish_mob_sound(
                    &target.kind,
                    outcome.position,
                    if outcome.died { "death" } else { "hurt" },
                )?;
                if outcome.died {
                    deferred_mob_loot.push((target.kind.clone(), outcome.position, target.width));
                }
            }
        }
        // Ranged hostiles shoot at targets inside 16 blocks (ghast 64).
        // Blaze volleys and ghast charging run their own state machines;
        // the rest shoot on the shared 40-tick cooldown.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:snow_golem" {
                continue;
            }
            let trident_drowned = mob.kind == "minecraft:drowned" && mob.uuid % 2 == 0;
            let boss_shooter = matches!(
                mob.kind.as_str(),
                "minecraft:wither" | "minecraft:ender_dragon"
            );
            if !trident_drowned
                && !boss_shooter
                && !crate::mob_entity::definition(&mob.kind)
                    .is_some_and(|definition| definition.ranged)
            {
                continue;
            }
            let range = if mob.kind == "minecraft:ghast" {
                64.0
            } else if boss_shooter {
                32.0
            } else {
                16.0
            };
            let Some(target) = nearest_target(mob.position, range) else {
                if matches!(mob.kind.as_str(), "minecraft:blaze" | "minecraft:ghast")
                    && (mob.attack_step != 0 || mob.attack_timer != 0)
                {
                    world.mob_entities.reset_attack_state(mob.id);
                }
                continue;
            };
            if !mob_sees_player(&mob, target) {
                continue;
            }
            if mob.kind == "minecraft:blaze" {
                let distance_squared = (0..3)
                    .map(|axis| (target.position[axis] - mob.position[axis]).powi(2))
                    .sum::<f64>();
                match world
                    .mob_entities
                    .blaze_attack_tick(mob.id, distance_squared)
                {
                    crate::mob_entity::BlazeAction::Melee => {
                        let damage = world
                            .resources
                            .entity_attribute_default(&mob.kind, "minecraft:attack_damage")
                            .unwrap_or(6.0) as f32;
                        let dx = target.position[0] - mob.position[0];
                        let dz = target.position[2] - mob.position[2];
                        world.player_broadcast.queue_attack(
                            target.entity_id,
                            PendingPlayerAttack {
                                damage,
                                source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                                damage_name: "minecraft:mob_attack",
                                attacker_name: None,
                                effect: None,
                                knockback: [0.0; 3],
                            },
                        );
                        continue;
                    }
                    crate::mob_entity::BlazeAction::Shoot => {
                        world.publish_named_sound(
                            mob.position,
                            "minecraft:entity.blaze.shoot",
                            2.0,
                            1.0,
                        )?;
                    }
                    _ => continue,
                }
            } else if mob.kind == "minecraft:ghast" {
                match world.mob_entities.ghast_attack_tick(mob.id) {
                    crate::mob_entity::GhastAction::Warn => {
                        world.publish_named_sound(
                            mob.position,
                            "minecraft:entity.ghast.warn",
                            10.0,
                            1.0,
                        )?;
                        continue;
                    }
                    crate::mob_entity::GhastAction::Shoot => {
                        world.publish_named_sound(
                            mob.position,
                            "minecraft:entity.ghast.shoot",
                            10.0,
                            1.0,
                        )?;
                    }
                    crate::mob_entity::GhastAction::Idle => continue,
                }
            } else if mob.kind == "minecraft:witch"
                && mob.health < mob.max_health - 4.0
                && mob.attack_cooldown == 0
                && world.mob_entities.try_shoot(mob.id)
            {
                // Witch drinks a healing potion instead of throwing
                // when hurt (vanilla also drinks fire resistance /
                // speed / water breathing by situation).
                world.mob_entities.heal(mob.id, 8.0);
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.witch.drink",
                    1.0,
                    1.0,
                )?;
                continue;
            } else if mob.attack_cooldown > 0 || !world.mob_entities.try_shoot(mob.id) {
                continue;
            }
            let eye = [mob.position[0], mob.position[1] + 1.6, mob.position[2]];
            let aim = [
                target.position[0],
                target.position[1] + 1.4,
                target.position[2],
            ];
            let delta = [aim[0] - eye[0], aim[1] - eye[1], aim[2] - eye[2]];
            let horizontal = (delta[0] * delta[0] + delta[2] * delta[2]).sqrt();
            let length = (horizontal * horizontal + delta[1] * delta[1])
                .sqrt()
                .max(0.001);
            let speed = 1.6;
            let velocity = [
                delta[0] / length * speed,
                delta[1] / length * speed + horizontal * 0.02,
                delta[2] / length * speed,
            ];
            let definition =
                crate::mob_entity::definition(&mob.kind).expect("ranged mob has a definition");
            let (damage, effect) = if mob.kind == "minecraft:witch" {
                let has = |name: &str| {
                    target
                        .effects
                        .iter()
                        .any(|effect| effect.name == name && effect.duration > 0)
                };
                let roll = ((mob.uuid >> 16) % 100) as f64 / 100.0;
                crate::mob_entity::witch_potion(
                    horizontal,
                    20.0,
                    has("minecraft:slowness"),
                    has("minecraft:poison"),
                    has("minecraft:weakness"),
                    roll,
                )
            } else {
                let damage = if trident_drowned || mob.kind == "minecraft:wither" {
                    8.0
                } else if mob.kind == "minecraft:ender_dragon" {
                    6.0
                } else {
                    match definition.projectile {
                        // Blaze fireball and witch harming potion are flat.
                        "minecraft:small_fireball" => 5.0,
                        "minecraft:fireball" => 6.0,
                        "minecraft:potion" => 6.0,
                        "minecraft:shulker_bullet" => 4.0,
                        "minecraft:wind_charge" => 1.0,
                        _ => [0.0, 3.0, 4.0, 5.0][world.difficulty().clamp(0, 3) as usize],
                    }
                };
                (
                    damage,
                    if mob.kind == "minecraft:wither" {
                        Some(("minecraft:wither", 200, 0))
                    } else {
                        crate::mob_entity::ranged_signature_effect(&mob.kind)
                    },
                )
            };
            if mob.kind == "minecraft:witch" {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.witch.throw",
                    1.0,
                    1.0,
                )?;
            }
            if mob.kind == "minecraft:wither" {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.wither.shoot",
                    2.0,
                    1.0,
                )?;
            }
            let _ = world.projectile_entities.spawn(
                if trident_drowned {
                    "minecraft:trident"
                } else if mob.kind == "minecraft:wither" {
                    "minecraft:wither_skull"
                } else if mob.kind == "minecraft:ender_dragon" {
                    "minecraft:dragon_fireball"
                } else {
                    definition.projectile
                },
                eye,
                velocity,
                damage,
                mob.id,
                effect,
            );
        }
        // Snow golems throw snowballs at hostile mobs (0 damage, 3 to
        // blazes, handled in the projectile-vs-mob hit below).
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:snow_golem" || mob.attack_cooldown > 0 {
                continue;
            }
            let target = world
                .mob_entities
                .all()
                .into_iter()
                .filter(|other| {
                    crate::mob_entity::definition(&other.kind)
                        .is_some_and(|definition| definition.hostile)
                })
                .map(|other| {
                    let distance_squared = (0..3)
                        .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>();
                    (distance_squared, other)
                })
                .filter(|(distance_squared, _)| *distance_squared <= 100.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, other)| other);
            let Some(target) = target else { continue };
            if !world.mob_entities.try_shoot(mob.id) {
                continue;
            }
            let eye = [mob.position[0], mob.position[1] + 1.7, mob.position[2]];
            let aim = [
                target.position[0],
                target.position[1] + target.height / 2.0,
                target.position[2],
            ];
            let delta = [aim[0] - eye[0], aim[1] - eye[1], aim[2] - eye[2]];
            let length = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2])
                .sqrt()
                .max(0.001);
            let _ = world.projectile_entities.spawn(
                "minecraft:snowball",
                eye,
                [
                    delta[0] / length * 1.2,
                    delta[1] / length * 1.2 + 0.1,
                    delta[2] / length * 1.2,
                ],
                0.0,
                mob.id,
                None,
            );
        }
        // Evoker spells: summon 3 vexes (30-120s lifetime) when few are
        // near, else fangs (ring close, line of 16 far), 20-tick warmup,
        // per the reference spell goals. Wololo is a later slice.
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:evoker" {
                continue;
            }
            if mob.spell_id != 0 {
                if let Some(spell) = world.mob_entities.tick_cast(mob.id) {
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.evoker.cast_spell",
                        1.0,
                        1.0,
                    )?;
                    if spell == 3 {
                        // Wololo: nearest blue sheep turns red.
                        if let Some(sheep) = world
                            .mob_entities
                            .all()
                            .into_iter()
                            .filter(|other| {
                                other.kind == "minecraft:sheep" && other.wool_color == 11
                            })
                            .min_by(|a, b| {
                                let dist = |other: &MobEntity| {
                                    (0..3)
                                        .map(|axis| {
                                            (other.position[axis] - mob.position[axis]).powi(2)
                                        })
                                        .sum::<f64>()
                                };
                                dist(a).total_cmp(&dist(b))
                            })
                        {
                            world.mob_entities.set_wool_color(sheep.id, 14);
                        }
                    } else if spell == 1 {
                        if let Some(definition) = crate::mob_entity::definition("minecraft:vex") {
                            for index in 0..3 {
                                let offset = [
                                    (index as f64 - 1.0) * 1.5,
                                    1.0,
                                    ((index * 7) % 3) as f64 - 1.0,
                                ];
                                let position = [
                                    mob.position[0] + offset[0],
                                    mob.position[1] + offset[1],
                                    mob.position[2] + offset[2],
                                ];
                                if let Ok(vex_id) = world.mob_entities.spawn(
                                    definition,
                                    position,
                                    mob.yaw,
                                    definition.max_health,
                                ) {
                                    // 30-120 seconds, deterministic spread.
                                    let life = 600 + ((mob.uuid >> (index * 8)) % 1800) as u64;
                                    world.mob_entities.set_lifetime(vex_id, life);
                                    world
                                        .entity_chunks_to_save
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner())
                                        .insert(entity_chunk(position));
                                }
                            }
                        }
                    } else if let Some(target) = nearest_target(mob.position, 16.0) {
                        let angle = (target.position[2] - mob.position[2])
                            .atan2(target.position[0] - mob.position[0]);
                        let distance_squared = (0..3)
                            .map(|axis| (target.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>();
                        let place = |x: f64, z: f64, delay: u64| {
                            let _ = world.projectile_entities.spawn_delayed(
                                "minecraft:evoker_fangs",
                                [x, mob.position[1], z],
                                [0.0; 3],
                                6.0,
                                mob.id,
                                None,
                                delay,
                            );
                        };
                        if distance_squared < 9.0 {
                            for i in 0..5 {
                                let a = angle + f64::from(i) * std::f64::consts::PI * 0.4;
                                place(
                                    mob.position[0] + a.cos() * 1.5,
                                    mob.position[2] + a.sin() * 1.5,
                                    0,
                                );
                            }
                            for i in 0..8 {
                                let a = angle
                                    + f64::from(i) * std::f64::consts::PI * 2.0 / 8.0
                                    + std::f64::consts::PI * 2.0 / 5.0;
                                place(
                                    mob.position[0] + a.cos() * 2.5,
                                    mob.position[2] + a.sin() * 2.5,
                                    3,
                                );
                            }
                        } else {
                            for i in 0..16 {
                                let reach = 1.25 * (i as f64 + 1.0);
                                place(
                                    mob.position[0] + angle.cos() * reach,
                                    mob.position[2] + angle.sin() * reach,
                                    i as u64,
                                );
                            }
                        }
                    }
                }
                continue;
            }
            if mob.age_ticks < mob.spell_next_at {
                continue;
            }
            // Wololo takes priority when a blue sheep is near.
            let blue_sheep_near = world.mob_entities.all().iter().any(|other| {
                other.kind == "minecraft:sheep"
                    && other.wool_color == 11
                    && (0..3)
                        .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        <= 256.0
            });
            if blue_sheep_near {
                world
                    .mob_entities
                    .begin_cast(mob.id, 3, 40, mob.age_ticks + 340);
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.evoker.prepare_wololo",
                    1.0,
                    1.0,
                )?;
                continue;
            }
            let Some(cast_target) = nearest_target(mob.position, 16.0) else {
                continue;
            };
            if !mob_sees_player(&mob, cast_target) {
                continue;
            }
            let vexes_near = world
                .mob_entities
                .all()
                .iter()
                .filter(|other| {
                    other.kind == "minecraft:vex"
                        && (0..3)
                            .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>()
                            <= 256.0
                })
                .count();
            // Reference rolls 1..8 against the nearby vex count; the
            // deterministic stand-in summons only when none are near.
            let (spell, interval, sound) = if vexes_near == 0 {
                (1, 340, "minecraft:entity.evoker.prepare_summon")
            } else {
                (2, 100, "minecraft:entity.evoker.prepare_attack")
            };
            world
                .mob_entities
                .begin_cast(mob.id, spell, 20, mob.age_ticks + interval);
            world.publish_named_sound(mob.position, sound, 1.0, 1.0)?;
        }
        // Illusioner blindness cast (spell 5, 20-tick warmup) and
        // zombie-villager cure conversion finishing.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:illusioner" {
                if mob.spell_id != 0 {
                    if world.mob_entities.tick_cast(mob.id).is_some()
                        && let Some(target) = nearest_target(mob.position, 16.0)
                    {
                        world.player_broadcast.queue_effect(
                            target.entity_id,
                            "minecraft:blindness",
                            400,
                            0,
                            0,
                        );
                    }
                } else if mob.age_ticks >= mob.spell_next_at
                    && nearest_target(mob.position, 16.0)
                        .is_some_and(|target| mob_sees_player(&mob, target))
                {
                    world
                        .mob_entities
                        .begin_cast(mob.id, 5, 20, mob.age_ticks + 340);
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.illusioner.prepare_blindness",
                        1.0,
                        1.0,
                    )?;
                }
            }
            if mob.kind == "minecraft:zombie_villager"
                && mob.spell_id == 9
                && mob.age_ticks >= mob.spell_next_at
            {
                // Cure finished: replace with a villager in place.
                world.mob_entities.remove(mob.id);
                if let Some(definition) = crate::mob_entity::definition("minecraft:villager")
                    && let Ok(villager_id) = world.mob_entities.spawn(
                        definition,
                        mob.position,
                        mob.yaw,
                        definition.max_health,
                    )
                {
                    world.mob_entities.set_persistent(villager_id);
                    world
                        .entity_chunks_to_save
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(entity_chunk(mob.position));
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.zombie_villager.cure",
                        1.0,
                        1.0,
                    )?;
                }
            }
            if mob.kind == "minecraft:enderman" && mob.in_water && mob.age_ticks % 20 == 0 {
                // Endermen take water damage and teleport away.
                if let Some(outcome) = world.mob_entities.hurt(mob.id, 1.0, [0.0; 3]) {
                    world.publish_entity_status(
                        mob.id,
                        outcome.position,
                        if outcome.died { 3 } else { 2 },
                    )?;
                    if outcome.died {
                        deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                    } else if let Some(destination) =
                        enderman_teleport_destination(world, outcome.position)
                    {
                        world.mob_entities.teleport(mob.id, destination);
                    }
                }
            }
        }
        // Tamed cat morning gift and baby panda sneeze drops.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:cat"
                && mob.owner.is_some()
                && day_time == 100
                && mob.age_ticks % 20 == 0
            {
                let gift = match mob.uuid % 6 {
                    0 => "minecraft:string",
                    1 => "minecraft:rabbit_foot",
                    2 => "minecraft:rabbit_hide",
                    3 => "minecraft:feather",
                    4 => "minecraft:raw_chicken",
                    _ => "minecraft:phantom_membrane",
                };
                if let Some(stack) = item_stack_by_name(world, gift, 1) {
                    let _ = world.item_entities.spawn(
                        stack,
                        [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                        [0.0, 0.2, 0.0],
                    );
                }
            }
            if mob.kind == "minecraft:panda" && mob.baby && mob.age_ticks % 600 == 300 {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.panda.sneeze",
                    1.0,
                    1.0,
                )?;
                if mob.uuid % 700 < 1
                    && let Some(stack) = item_stack_by_name(world, "minecraft:slime_ball", 1)
                {
                    let _ = world.item_entities.spawn(
                        stack,
                        [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                        [0.0, 0.2, 0.0],
                    );
                }
            }
        }
        // Wither regeneration: 1 health per second.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:wither"
                && mob.age_ticks % 20 == 0
                && mob.health < mob.max_health
            {
                world.mob_entities.heal(mob.id, 1.0);
            }
        }
        // Ravager roar: periodic knockback wave around a fighting
        // ravager (vanilla roars after being hurt; cadence simplified).
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:ravager" || mob.age_ticks % 200 != 100 {
                continue;
            }
            let mut roared = false;
            for player in &mob_targets {
                let dx = player.position[0] - mob.position[0];
                let dz = player.position[2] - mob.position[2];
                let horizontal = (dx * dx + dz * dz).sqrt();
                if horizontal <= 8.0 && horizontal > 0.001 {
                    roared = true;
                    world.player_broadcast.queue_attack(
                        player.entity_id,
                        PendingPlayerAttack {
                            damage: 0.0,
                            source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                            damage_name: "minecraft:mob_attack",
                            attacker_name: None,
                            effect: None,
                            knockback: [dx / horizontal * 1.5, 0.5, dz / horizontal * 1.5],
                        },
                    );
                }
            }
            if roared {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.ravager.roar",
                    2.0,
                    1.0,
                )?;
            }
        }
        // Elder guardian curse: every minute, survival players within
        // 50 blocks get Mining Fatigue III for 5 minutes plus the
        // guardian-elder game event (vanilla curse cadence).
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:elder_guardian" || mob.age_ticks % 1200 != 0 {
                continue;
            }
            for player in &mob_targets {
                let distance_squared = (0..3)
                    .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                    .sum::<f64>();
                if distance_squared <= 2500.0 {
                    world.player_broadcast.queue_effect(
                        player.entity_id,
                        "minecraft:mining_fatigue",
                        6000,
                        2,
                        10,
                    );
                }
            }
        }
        // Warden: darkness aura nearby and sonic boom at range
        // (charge sound, 34-tick delay, 10 sonic_boom damage).
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:warden" {
                continue;
            }
            if mob.age_ticks % 120 == 0 {
                for player in &mob_targets {
                    let distance_squared = (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>();
                    if distance_squared <= 400.0 {
                        world.player_broadcast.queue_effect(
                            player.entity_id,
                            "minecraft:darkness",
                            260,
                            0,
                            0,
                        );
                    }
                }
            }
            let Some(target) = nearest_target(mob.position, 15.0) else {
                if mob.attack_step != 0 || mob.attack_timer != 0 {
                    world.mob_entities.reset_attack_state(mob.id);
                }
                continue;
            };
            let distance_squared = (0..3)
                .map(|axis| (target.position[axis] - mob.position[axis]).powi(2))
                .sum::<f64>();
            if distance_squared < 16.0 {
                continue;
            }
            // attack_step 1 = charging (timer counts down), then boom
            // and a 60-tick cooldown in attack_timer with step 0.
            if mob.attack_step == 1 {
                if mob.attack_timer <= 1 {
                    world.mob_entities.reset_attack_state(mob.id);
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.warden.sonic_boom",
                        3.0,
                        1.0,
                    )?;
                    let dx = target.position[0] - mob.position[0];
                    let dz = target.position[2] - mob.position[2];
                    world.player_broadcast.queue_attack(
                        target.entity_id,
                        PendingPlayerAttack {
                            damage: 10.0,
                            source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                            damage_name: "minecraft:sonic_boom",
                            attacker_name: None,
                            effect: None,
                            knockback: {
                                let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
                                [dx / horizontal * 2.5, 0.5, dz / horizontal * 2.5]
                            },
                        },
                    );
                    // Cooldown via spell_next_at age gate below.
                    world
                        .mob_entities
                        .begin_cast(mob.id, 0, 0, mob.age_ticks + 60);
                } else {
                    world
                        .mob_entities
                        .set_attack_timer(mob.id, mob.attack_timer - 1);
                }
            } else if mob.age_ticks >= mob.spell_next_at {
                world.mob_entities.set_attack_state(mob.id, 1, 34);
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.warden.sonic_charge",
                    3.0,
                    1.0,
                )?;
            }
        }
        // Guardian beam: charge 80 ticks (60 elder) at a target beyond
        // 3 blocks, then indirect-magic plus attack damage, per the
        // reference GuardianAttackGoal. Line-of-sight is not modelled
        // yet (senses slice), so walls do not break the beam.
        for mob in world.mob_entities.all() {
            if !crate::mob_entity::definition(&mob.kind).is_some_and(|definition| definition.beam) {
                continue;
            }
            let elder = mob.kind == "minecraft:elder_guardian";
            let target = nearest_target(mob.position, 16.0).filter(|player| {
                elder
                    || (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        > 9.0
            });
            let target = target.filter(|player| mob_sees_player(&mob, player));
            let outcome = world
                .mob_entities
                .advance_beam(mob.id, target.map_or(0, |player| player.entity_id));
            match outcome {
                crate::mob_entity::BeamOutcome::Charging => {
                    world.publish_entity_status(mob.id, mob.position, 21)?;
                }
                crate::mob_entity::BeamOutcome::Strike => {
                    if let Some(player) = target {
                        let magic = 1.0
                            + if world.difficulty() >= 3 { 2.0 } else { 0.0 }
                            + if elder { 2.0 } else { 0.0 };
                        let dx = player.position[0] - mob.position[0];
                        let dz = player.position[2] - mob.position[2];
                        let source_yaw = (-(dx as f32)).atan2(dz as f32).to_degrees();
                        world.player_broadcast.queue_attack(
                            player.entity_id,
                            PendingPlayerAttack {
                                damage: magic,
                                source_yaw,
                                damage_name: "minecraft:indirect_magic",
                                attacker_name: None,
                                effect: None,
                                knockback: [0.0; 3],
                            },
                        );
                        let damage = world
                            .resources
                            .entity_attribute_default(&mob.kind, "minecraft:attack_damage")
                            .unwrap_or(6.0) as f32;
                        world.player_broadcast.queue_attack(
                            player.entity_id,
                            PendingPlayerAttack {
                                damage,
                                source_yaw,
                                damage_name: "minecraft:mob_attack",
                                attacker_name: None,
                                effect: None,
                                knockback: [0.0; 3],
                            },
                        );
                    }
                }
                crate::mob_entity::BeamOutcome::Idle => {}
            }
        }
        // Shulker bullets home toward the nearest target.
        for projectile in world.projectile_entities.all() {
            if projectile.kind != "minecraft:shulker_bullet" {
                continue;
            }
            if let Some(target) = nearest_target(projectile.position, 32.0) {
                let aim = [
                    target.position[0],
                    target.position[1] + 0.9,
                    target.position[2],
                ];
                let delta = [
                    aim[0] - projectile.position[0],
                    aim[1] - projectile.position[1],
                    aim[2] - projectile.position[2],
                ];
                let length = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2])
                    .sqrt()
                    .max(0.001);
                let speed = 0.2;
                world.projectile_entities.steer(
                    projectile.id,
                    [
                        delta[0] / length * speed,
                        delta[1] / length * speed,
                        delta[2] / length * speed,
                    ],
                );
            }
        }
        // Projectiles: arrow physics on the shared tick, then player hits.
        world.projectile_entities.tick(|projectile, wanted| {
            let block = BlockPos::new(
                projectile.position[0].floor() as i32,
                projectile.position[1].floor() as i32,
                projectile.position[2].floor() as i32,
            );
            if !resident.level().is_loaded(block)
                || !entity_ticking.entity_ticking_at(block.x, block.z)
            {
                return Ok(None);
            }
            match crate::play_collision::resolve_mob_move(
                resident.level(),
                border.geometry(),
                &world.resources,
                projectile.id,
                projectile.position,
                wanted,
                false,
                0.5,
                0.5,
                0.0,
            ) {
                Ok(moved) => Ok(Some(moved)),
                Err(error) if error.contains("unloaded chunk") => Ok(None),
                Err(error) => Err(format!("tick projectile {}: {error}", projectile.id)),
            }
        })?;
        for projectile in world.projectile_entities.all() {
            if projectile.kind == "minecraft:evoker_fangs" {
                // Bite once, 8 ticks after the warmup delay, in the
                // 0.5x0.8 box inflated 0.2 sideways (reference).
                if projectile.age_ticks == projectile.activate_at_age {
                    world.publish_entity_status(projectile.id, projectile.position, 4)?;
                    world.publish_named_sound(
                        projectile.position,
                        "minecraft:entity.evoker_fangs.attack",
                        1.0,
                        1.0,
                    )?;
                    for player in &mob_targets {
                        let inside = (player.position[0] - projectile.position[0]).abs() <= 0.75
                            && (player.position[2] - projectile.position[2]).abs() <= 0.75
                            && player.position[1] < projectile.position[1] + 0.8
                            && player.position[1] + 1.8 > projectile.position[1];
                        if inside {
                            world.player_broadcast.queue_attack(
                                player.entity_id,
                                PendingPlayerAttack {
                                    damage: projectile.damage,
                                    source_yaw: player.yaw,
                                    damage_name: "minecraft:indirect_magic",
                                    attacker_name: None,
                                    effect: None,
                                    knockback: [0.0; 3],
                                },
                            );
                        }
                    }
                }
                continue;
            }
            if projectile.in_ground {
                continue;
            }
            for player in &mob_targets {
                if player.entity_id == projectile.owner_id {
                    continue;
                }
                let inside = segment_hits_player(
                    projectile.previous_position,
                    projectile.position,
                    player.position,
                );
                if inside {
                    world.player_broadcast.queue_attack(
                        player.entity_id,
                        PendingPlayerAttack {
                            damage: projectile.damage,
                            source_yaw: projectile.yaw,
                            damage_name: match projectile.kind.as_str() {
                                "minecraft:small_fireball" | "minecraft:fireball" => {
                                    "minecraft:fireball"
                                }
                                "minecraft:potion" => "minecraft:magic",
                                "minecraft:wind_charge" => "minecraft:wind_charge",
                                "minecraft:trident" => "minecraft:trident",
                                _ => "minecraft:arrow",
                            },
                            attacker_name: None,
                            effect: projectile.effect,
                            knockback: [0.0; 3],
                        },
                    );
                    world.projectile_entities.remove(projectile.id);
                    if let Some(radius) = explosive_radius(&projectile.kind) {
                        explode_at(
                            world,
                            &mob_targets,
                            projectile.position,
                            radius,
                            &mut deferred_mob_loot,
                        )?;
                    }
                    break;
                }
            }
        }
        // Projectiles also hit mobs (snowball vs blaze, stray arrows
        // in a crossfire): swept point against the mob box.
        for projectile in world.projectile_entities.all() {
            if projectile.in_ground || projectile.kind == "minecraft:evoker_fangs" {
                continue;
            }
            for mob in world.mob_entities.all() {
                if mob.id == projectile.owner_id {
                    continue;
                }
                let inside = (projectile.position[0] - mob.position[0]).abs()
                    <= mob.width / 2.0 + 0.3
                    && (projectile.position[2] - mob.position[2]).abs() <= mob.width / 2.0 + 0.3
                    && projectile.position[1] >= mob.position[1] - 0.3
                    && projectile.position[1] <= mob.position[1] + mob.height + 0.3;
                if !inside {
                    continue;
                }
                let damage = if projectile.kind == "minecraft:snowball" {
                    if mob.kind == "minecraft:blaze" {
                        3.0
                    } else {
                        0.0
                    }
                } else {
                    projectile.damage
                };
                world.projectile_entities.remove(projectile.id);
                if let Some(radius) = explosive_radius(&projectile.kind) {
                    explode_at(
                        world,
                        &mob_targets,
                        projectile.position,
                        radius,
                        &mut deferred_mob_loot,
                    )?;
                }
                if damage > 0.0
                    && let Some(outcome) = world.mob_entities.hurt(mob.id, damage, [0.0; 3])
                {
                    world
                        .entity_chunks_to_save
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(entity_chunk(outcome.position));
                    world.publish_entity_status(
                        mob.id,
                        outcome.position,
                        if outcome.died { 3 } else { 2 },
                    )?;
                    world.publish_mob_sound(
                        &mob.kind,
                        outcome.position,
                        if outcome.died { "death" } else { "hurt" },
                    )?;
                    if outcome.died {
                        deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                        if projectile.kind == "minecraft:wither_skull"
                            && let Some(stack) =
                                item_stack_by_name(world, "minecraft:wither_rose", 1)
                        {
                            let _ = world.item_entities.spawn(
                                stack,
                                [
                                    outcome.position[0],
                                    outcome.position[1] + 0.5,
                                    outcome.position[2],
                                ],
                                [0.0, 0.2, 0.0],
                            );
                        }
                    }
                }
                break;
            }
        }
        // Daylight burning for undead: bright sky ignites, fire deals 1
        // damage every 20 ticks, and a fire death drops loot without XP.
        for mob in world.mob_entities.all() {
            let Some(definition) = crate::mob_entity::definition(&mob.kind) else {
                continue;
            };
            if definition.burns_in_daylight && day_time < 12_000 {
                let block = BlockPos::new(
                    mob.position[0].floor() as i32,
                    (mob.position[1] + mob.height).floor() as i32,
                    mob.position[2].floor() as i32,
                );
                let sky = resident.level().sky_light(block) - resident.level().sky_darken();
                // Helmeted undead (the equipment slice's iron helmet)
                // do not ignite in daylight.
                let helmeted = matches!(
                    mob.kind.as_str(),
                    "minecraft:zombie"
                        | "minecraft:skeleton"
                        | "minecraft:husk"
                        | "minecraft:stray"
                ) && mob.uuid % 4 == 0;
                if sky >= 12 && !helmeted {
                    world.mob_entities.ignite(mob.id, 160);
                }
            }
            if mob.fire_ticks > 0 && mob.age_ticks.is_multiple_of(20) {
                if let Some(outcome) = world.mob_entities.hurt(mob.id, 1.0, [0.0; 3]) {
                    world
                        .entity_chunks_to_save
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(entity_chunk(outcome.position));
                    world.publish_entity_status(
                        mob.id,
                        outcome.position,
                        if outcome.died { 3 } else { 2 },
                    )?;
                    world.publish_mob_sound(
                        &mob.kind,
                        outcome.position,
                        if outcome.died { "death" } else { "hurt" },
                    )?;
                    if outcome.died {
                        deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                    }
                }
            }
        }
        // Breeding: two adults of a kind in love mode within 8 blocks
        // produce a baby (half geometry/health, grows after 20 minutes).
        {
            let lovers: Vec<_> = world
                .mob_entities
                .all()
                .into_iter()
                .filter(|mob| !mob.baby && mob.age_ticks < mob.love_until)
                .collect();
            let mut paired: Vec<i32> = Vec::new();
            for (index, first) in lovers.iter().enumerate() {
                if paired.contains(&first.id) {
                    continue;
                }
                let partner = lovers[index + 1..].iter().find(|second| {
                    second.kind == first.kind
                        && !paired.contains(&second.id)
                        && (0..3)
                            .map(|axis| (second.position[axis] - first.position[axis]).powi(2))
                            .sum::<f64>()
                            <= 64.0
                });
                if let Some(partner) = partner
                    && let Some(definition) = crate::mob_entity::definition(&first.kind)
                {
                    paired.push(first.id);
                    paired.push(partner.id);
                    world.mob_entities.clear_love(first.id);
                    world.mob_entities.clear_love(partner.id);
                    let position = [
                        (first.position[0] + partner.position[0]) / 2.0,
                        first.position[1],
                        (first.position[2] + partner.position[2]) / 2.0,
                    ];
                    if let Ok(baby_id) = world.mob_entities.spawn(
                        definition,
                        position,
                        first.yaw,
                        definition.max_health / 2.0,
                    ) {
                        world.mob_entities.set_baby(baby_id);
                        world
                            .entity_chunks_to_save
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(entity_chunk(position));
                    }
                }
            }
            for mob in world.mob_entities.all() {
                if mob.baby
                    && mob.age_ticks >= 24_000
                    && let Some(definition) = crate::mob_entity::definition(&mob.kind)
                {
                    world.mob_entities.grow_up(
                        mob.id,
                        definition.width,
                        definition.height,
                        definition.max_health,
                    );
                }
            }
        }
        // Chickens lay an egg every 5-10 minutes (deterministic per mob
        // from its UUID, inside the vanilla window).
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:chicken" {
                let period = 6_000 + (mob.uuid as u64 % 6_000);
                if mob.age_ticks > 0 && mob.age_ticks % period == 0 {
                    if let Some(egg) = item_stack_by_name(world, "minecraft:egg", 1) {
                        world.item_entities.spawn(
                            egg,
                            [mob.position[0], mob.position[1] + 0.3, mob.position[2]],
                            [0.0, 0.1, 0.0],
                        )?;
                    }
                    world.publish_mob_sound(&mob.kind, mob.position, "egg")?;
                }
            }
        }
        // Lava: mobs standing in lava ignite and take damage (fire-immune
        // nether families exempt).
        for mob in world.mob_entities.all() {
            if matches!(
                mob.kind.as_str(),
                "minecraft:blaze"
                    | "minecraft:magma_cube"
                    | "minecraft:strider"
                    | "minecraft:ghast"
                    | "minecraft:wither_skeleton"
                    | "minecraft:zombified_piglin"
            ) {
                continue;
            }
            let pos = BlockPos::new(
                mob.position[0].floor() as i32,
                mob.position[1].floor() as i32,
                mob.position[2].floor() as i32,
            );
            let in_lava = resident.level().is_loaded(pos)
                && matches!(
                    world
                        .resources
                        .behaviours
                        .facts(resident.level().block_state(pos))
                        .fluid
                        .kind()
                        .index(),
                    3 | 4
                );
            if in_lava {
                world.mob_entities.ignite(mob.id, 300);
                if mob.age_ticks % 10 == 0
                    && let Some(outcome) = world.mob_entities.hurt(mob.id, 4.0, [0.0; 3])
                {
                    world.publish_entity_status(
                        mob.id,
                        outcome.position,
                        if outcome.died { 3 } else { 2 },
                    )?;
                    if outcome.died {
                        deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                    }
                }
            }
        }
        // Drowning: land mobs with head underwater lose air and take
        // damage; aquatic kinds are exempt.
        for mob in world.mob_entities.all() {
            if matches!(
                mob.kind.as_str(),
                "minecraft:cod"
                    | "minecraft:salmon"
                    | "minecraft:pufferfish"
                    | "minecraft:tropical_fish"
                    | "minecraft:dolphin"
                    | "minecraft:squid"
                    | "minecraft:glow_squid"
                    | "minecraft:axolotl"
                    | "minecraft:turtle"
                    | "minecraft:guardian"
                    | "minecraft:elder_guardian"
                    | "minecraft:drowned"
            ) {
                continue;
            }
            let head = BlockPos::new(
                mob.position[0].floor() as i32,
                (mob.position[1] + mob.height).floor() as i32,
                mob.position[2].floor() as i32,
            );
            let head_in_water = resident.level().is_loaded(head)
                && matches!(
                    world
                        .resources
                        .behaviours
                        .facts(resident.level().block_state(head))
                        .fluid
                        .kind()
                        .index(),
                    1 | 2
                );
            if world.mob_entities.tick_air(mob.id, head_in_water)
                && let Some(outcome) = world.mob_entities.hurt(mob.id, 2.0, [0.0; 3])
            {
                world.publish_entity_status(
                    mob.id,
                    outcome.position,
                    if outcome.died { 3 } else { 2 },
                )?;
                if outcome.died {
                    deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                }
            }
        }
        // Lightning during thunder: rare strikes near a survival player
        // damage and ignite nearby mobs, damage the player if close, and
        // play the thunder sound. The bolt entity visual is a later slice.
        {
            let thundering = world
                .weather
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .thundering;
            if thundering && !mob_targets.is_empty() {
                let roll = {
                    let mut random = world
                        .loot_random
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    random.next_double()
                };
                if roll < 0.0005 {
                    let player = &mob_targets[0];
                    let strike = [
                        player.position[0] + (roll * 40_000.0) % 32.0 - 16.0,
                        player.position[1],
                        player.position[2] + (roll * 90_000.0) % 32.0 - 16.0,
                    ];
                    world.publish_named_sound(
                        strike,
                        "minecraft:entity.lightning_bolt.thunder",
                        10000.0,
                        1.0,
                    )?;
                    // Skeleton trap: rare lightning spawns a skeleton
                    // horse with a skeleton rider beside it.
                    if roll < 0.0001 {
                        for kind in ["minecraft:skeleton_horse", "minecraft:skeleton"] {
                            if let Some(definition) = crate::mob_entity::definition(kind) {
                                let _ = world.mob_entities.spawn(
                                    definition,
                                    strike,
                                    player.yaw,
                                    definition.max_health,
                                );
                            }
                        }
                    }
                    for mob in world.mob_entities.all() {
                        let distance = (0..3)
                            .map(|axis| (mob.position[axis] - strike[axis]).powi(2))
                            .sum::<f64>()
                            .sqrt();
                        if distance <= 3.0 {
                            // Lightning conversions: pig -> zombified
                            // piglin, villager -> witch.
                            match mob.kind.as_str() {
                                "minecraft:pig" => {
                                    convert_mob(world, &mob, "minecraft:zombified_piglin");
                                    continue;
                                }
                                "minecraft:villager" => {
                                    convert_mob(world, &mob, "minecraft:witch");
                                    continue;
                                }
                                _ => {}
                            }
                            if mob.kind == "minecraft:creeper" {
                                world.mob_entities.set_powered(mob.id);
                            }
                            world.mob_entities.ignite(mob.id, 160);
                            if let Some(outcome) = world.mob_entities.hurt(mob.id, 5.0, [0.0; 3]) {
                                world.publish_entity_status(
                                    mob.id,
                                    outcome.position,
                                    if outcome.died { 3 } else { 2 },
                                )?;
                                if outcome.died {
                                    deferred_mob_loot.push((
                                        mob.kind.clone(),
                                        outcome.position,
                                        mob.width,
                                    ));
                                }
                            }
                        }
                    }
                    for player in &mob_targets {
                        let distance = (0..3)
                            .map(|axis| (player.position[axis] - strike[axis]).powi(2))
                            .sum::<f64>()
                            .sqrt();
                        if distance <= 3.0 {
                            world.player_broadcast.queue_attack(
                                player.entity_id,
                                PendingPlayerAttack {
                                    damage: 5.0,
                                    source_yaw: player.yaw,
                                    damage_name: "minecraft:lightning_bolt",
                                    attacker_name: None,
                                    effect: None,
                                    knockback: [0.0; 3],
                                },
                            );
                        }
                    }
                }
            }
        }
        // Zombie drowns into a drowned, husk into a zombie, after
        // 30 seconds in water (vanilla conversion timers).
        for mob in world.mob_entities.all() {
            if matches!(mob.kind.as_str(), "minecraft:zombie" | "minecraft:husk") {
                let ticks = world.mob_entities.tick_water(mob.id, mob.in_water);
                if ticks >= 600 {
                    convert_mob(
                        world,
                        &mob,
                        if mob.kind == "minecraft:zombie" {
                            "minecraft:drowned"
                        } else {
                            "minecraft:zombie"
                        },
                    );
                }
            }
        }
        // Phantom insomnia spawns at night above survival players
        // (sleep tracking is a later slice; cadence simplified).
        if (13_000..23_000).contains(&day_time)
            && runtime.game_time().rem_euclid(1200) == 0
            && world.difficulty() > 0
            && runtime.game_rules().bool("spawn_monsters")
        {
            for player in &mob_targets {
                let roll = {
                    let mut random = world
                        .loot_random
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    random.next_double()
                };
                if roll < 0.3
                    && let Some(definition) = crate::mob_entity::definition("minecraft:phantom")
                {
                    let position = [
                        player.position[0] + (roll * 40.0) % 16.0 - 8.0,
                        player.position[1] + 24.0,
                        player.position[2] + (roll * 90.0) % 16.0 - 8.0,
                    ];
                    let _ = world.mob_entities.spawn(
                        definition,
                        position,
                        player.yaw,
                        definition.max_health,
                    );
                }
            }
        }
        // Pillager patrols by day and wandering trader visits,
        // cadence simplified from vanilla's per-player timers.
        if runtime.game_time().rem_euclid(24_000) == 12_000
            && world.difficulty() > 0
            && runtime.game_rules().bool("spawn_monsters")
            && !mob_targets.is_empty()
        {
            let player = &mob_targets[0];
            if let Some(definition) = crate::mob_entity::definition("minecraft:pillager") {
                for index in 0..3 {
                    let position = [
                        player.position[0] + 32.0 + f64::from(index) * 2.0,
                        player.position[1],
                        player.position[2] + f64::from(index),
                    ];
                    let _ = world.mob_entities.spawn(
                        definition,
                        position,
                        player.yaw,
                        definition.max_health,
                    );
                }
            }
        }
        if runtime.game_time().rem_euclid(48_000) == 24_000
            && runtime.game_rules().bool("spawn_mobs")
            && !mob_targets.is_empty()
        {
            let player = &mob_targets[0];
            for (kind, offset) in [
                ("minecraft:wandering_trader", 0.0),
                ("minecraft:trader_llama", 2.0),
                ("minecraft:trader_llama", -2.0),
            ] {
                if let Some(definition) = crate::mob_entity::definition(kind) {
                    let position = [
                        player.position[0] + 24.0 + offset,
                        player.position[1],
                        player.position[2] + offset,
                    ];
                    if let Ok(id) = world.mob_entities.spawn(
                        definition,
                        position,
                        player.yaw,
                        definition.max_health,
                    ) {
                        world.mob_entities.set_persistent(id);
                    }
                }
            }
        }
        // Zombies maul villagers they reach; a villager killed by a
        // zombie converts on normal/hard (vanilla odds simplified).
        for mob in world.mob_entities.all() {
            if !matches!(
                mob.kind.as_str(),
                "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned"
            ) || mob.attack_cooldown > 0
            {
                continue;
            }
            let victim = world.mob_entities.all().into_iter().find(|other| {
                other.kind == "minecraft:villager"
                    && (0..3)
                        .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        <= 4.0
            });
            if let Some(victim) = victim
                && world.mob_entities.try_shoot(mob.id)
                && let Some(outcome) = world.mob_entities.hurt(victim.id, 3.0, [0.0; 3])
            {
                world.publish_entity_status(
                    victim.id,
                    outcome.position,
                    if outcome.died { 3 } else { 2 },
                )?;
                if outcome.died {
                    if world.difficulty() >= 2 {
                        convert_mob(world, &victim, "minecraft:zombie_villager");
                    } else {
                        deferred_mob_loot.push((
                            victim.kind.clone(),
                            outcome.position,
                            victim.width,
                        ));
                    }
                }
            }
        }
        // Dolphin's grace for nearby swimming players, frog eating
        // small slimes for froglight, iron golem poppy offerings.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:dolphin" && mob.age_ticks % 20 == 0 {
                for player in &mob_targets {
                    let distance_squared = (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>();
                    if distance_squared <= 81.0 {
                        world.player_broadcast.queue_effect(
                            player.entity_id,
                            "minecraft:dolphins_grace",
                            100,
                            0,
                            0,
                        );
                    }
                }
            }
            if mob.kind == "minecraft:frog" && mob.age_ticks % 20 == 0 {
                let prey = world.mob_entities.all().into_iter().find(|other| {
                    matches!(
                        other.kind.as_str(),
                        "minecraft:slime" | "minecraft:magma_cube"
                    ) && other.width < 0.6
                        && (0..3)
                            .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>()
                            <= 9.0
                });
                if let Some(prey) = prey {
                    let froglight = if prey.kind == "minecraft:magma_cube" {
                        "minecraft:ochre_froglight"
                    } else {
                        "minecraft:pearlescent_froglight"
                    };
                    world.mob_entities.remove(prey.id);
                    if let Some(stack) = item_stack_by_name(world, froglight, 1) {
                        let _ = world.item_entities.spawn(
                            stack,
                            [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                            [0.0, 0.2, 0.0],
                        );
                    }
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.frog.eat",
                        1.0,
                        1.0,
                    )?;
                }
            }
            if mob.kind == "minecraft:iron_golem" && mob.age_ticks % 6000 == 3000 {
                let villager_near = world.mob_entities.all().iter().any(|other| {
                    other.kind == "minecraft:villager"
                        && (0..3)
                            .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>()
                            <= 64.0
                });
                if villager_near
                    && let Some(stack) = item_stack_by_name(world, "minecraft:poppy", 1)
                {
                    let _ = world.item_entities.spawn(
                        stack,
                        [mob.position[0], mob.position[1] + 1.0, mob.position[2]],
                        [0.0, 0.2, 0.0],
                    );
                }
            }
        }
        // Sniffer digs up ancient seeds periodically.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:sniffer" && mob.age_ticks % 6000 == 3000 {
                let seed = if mob.uuid % 2 == 0 {
                    "minecraft:torchflower_seeds"
                } else {
                    "minecraft:pitcher_pod"
                };
                if let Some(stack) = item_stack_by_name(world, seed, 1) {
                    let _ = world.item_entities.spawn(
                        stack,
                        [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                        [0.0, 0.2, 0.0],
                    );
                }
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.sniffer.digging",
                    1.0,
                    1.0,
                )?;
            }
        }
        // Johnny vindicator attacks every mob it reaches.
        for mob in world.mob_entities.all() {
            if mob.kind != "minecraft:vindicator"
                || mob.custom_name.as_deref() != Some("Johnny")
                || mob.attack_cooldown > 0
            {
                continue;
            }
            let victim = world.mob_entities.all().into_iter().find(|other| {
                other.id != mob.id
                    && (0..3)
                        .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        <= 4.0
            });
            if let Some(victim) = victim
                && world.mob_entities.try_shoot(mob.id)
                && let Some(outcome) = world.mob_entities.hurt(victim.id, 7.0, [0.0; 3])
            {
                world.publish_entity_status(
                    victim.id,
                    outcome.position,
                    if outcome.died { 3 } else { 2 },
                )?;
                if outcome.died {
                    deferred_mob_loot.push((victim.kind.clone(), outcome.position, victim.width));
                }
            }
        }
        // Village life: iron golems and cats appear near villager
        // clusters; axolotls regenerate after playing dead (simplified
        // to a periodic heal when hurt and idle in water).
        if runtime.game_time().rem_euclid(6000) == 3000 {
            let villagers: Vec<_> = world
                .mob_entities
                .all()
                .into_iter()
                .filter(|mob| mob.kind == "minecraft:villager")
                .collect();
            if villagers.len() >= 3 {
                let center = villagers[0].position;
                let golems = world
                    .mob_entities
                    .all()
                    .iter()
                    .filter(|mob| mob.kind == "minecraft:iron_golem")
                    .count();
                if golems < villagers.len() / 10 + 1
                    && let Some(definition) = crate::mob_entity::definition("minecraft:iron_golem")
                    && let Ok(id) = world.mob_entities.spawn(
                        definition,
                        [center[0] + 4.0, center[1], center[2]],
                        0.0,
                        definition.max_health,
                    )
                {
                    world.mob_entities.set_persistent(id);
                }
                let cats = world
                    .mob_entities
                    .all()
                    .iter()
                    .filter(|mob| mob.kind == "minecraft:cat")
                    .count();
                if cats < villagers.len() / 4 + 1
                    && let Some(definition) = crate::mob_entity::definition("minecraft:cat")
                    && let Ok(id) = world.mob_entities.spawn(
                        definition,
                        [center[0] - 4.0, center[1], center[2]],
                        0.0,
                        definition.max_health,
                    )
                {
                    world.mob_entities.set_persistent(id);
                }
            }
        }
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:axolotl"
                && mob.in_water
                && mob.health < mob.max_health
                && mob.age_ticks % 20 == 0
            {
                world.mob_entities.heal(mob.id, 0.5);
            }
            if mob.kind == "minecraft:turtle" && mob.age_ticks % 12_000 == 6000 && !mob.baby {
                // Turtle scute shedding is baby growth in vanilla; the
                // adult timer here stands in until growth drops land.
                if let Some(stack) = item_stack_by_name(world, "minecraft:turtle_scute", 1) {
                    let _ = world.item_entities.spawn(
                        stack,
                        [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                        [0.0, 0.2, 0.0],
                    );
                }
            }
        }
        // Nether mobs zombify in the overworld: piglin -> zombified
        // piglin, hoglin -> zoglin (age timer stand-in for the
        // dimension timer).
        for mob in world.mob_entities.all() {
            if mob.age_ticks == 300 {
                match mob.kind.as_str() {
                    "minecraft:piglin" => convert_mob(world, &mob, "minecraft:zombified_piglin"),
                    "minecraft:hoglin" => convert_mob(world, &mob, "minecraft:zoglin"),
                    _ => {}
                }
            }
        }
        // Pufferfish poison players who get too close in the water.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:pufferfish" && mob.age_ticks % 20 == 0 {
                for player in &mob_targets {
                    let distance_squared = (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>();
                    if distance_squared <= 2.25 {
                        world.player_broadcast.queue_effect(
                            player.entity_id,
                            "minecraft:poison",
                            140,
                            0,
                            0,
                        );
                        world.player_broadcast.queue_attack(
                            player.entity_id,
                            PendingPlayerAttack {
                                damage: 1.0,
                                source_yaw: player.yaw,
                                damage_name: "minecraft:mob_attack",
                                attacker_name: None,
                                effect: None,
                                knockback: [0.0; 3],
                            },
                        );
                    }
                }
            }
        }
        // Rain hurts endermen, blazes and snow golems caught in it.
        {
            let raining = world
                .weather
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .raining;
            if raining {
                for mob in world.mob_entities.all() {
                    if !matches!(
                        mob.kind.as_str(),
                        "minecraft:enderman" | "minecraft:blaze" | "minecraft:snow_golem"
                    ) || mob.age_ticks % 20 != 0
                    {
                        continue;
                    }
                    let head = BlockPos::new(
                        mob.position[0].floor() as i32,
                        (mob.position[1] + mob.height).floor() as i32,
                        mob.position[2].floor() as i32,
                    );
                    if resident.level().is_loaded(head)
                        && resident.level().sky_light(head) >= 15
                        && let Some(outcome) = world.mob_entities.hurt(mob.id, 1.0, [0.0; 3])
                    {
                        world.publish_entity_status(
                            mob.id,
                            outcome.position,
                            if outcome.died { 3 } else { 2 },
                        )?;
                        if outcome.died {
                            deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
                        } else if mob.kind == "minecraft:enderman"
                            && let Some(destination) =
                                enderman_teleport_destination(world, outcome.position)
                        {
                            world.mob_entities.teleport(mob.id, destination);
                        }
                    }
                }
            }
        }
        // Bats squeak when a player gets close.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:bat" && mob.age_ticks % 100 == 0 {
                let near = mob_targets.iter().any(|player| {
                    (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        <= 16.0
                });
                if near {
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.bat.ambient",
                        0.5,
                        1.0,
                    )?;
                }
            }
        }
        // Ender dragon regenerates slowly while alive (crystal healing
        // simplified to a flat regen).
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:ender_dragon"
                && mob.health < mob.max_health
                && mob.age_ticks % 20 == 0
            {
                world.mob_entities.heal(mob.id, 1.0);
            }
        }
        // Warden darkness aura already pulses; add heartbeat ambience
        // when a player is close.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:warden" && mob.age_ticks % 40 == 0 {
                let near = mob_targets.iter().any(|player| {
                    (0..3)
                        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                        .sum::<f64>()
                        <= 400.0
                });
                if near {
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.warden.heartbeat",
                        2.0,
                        1.0,
                    )?;
                }
            }
        }
        // Allays duplicate with amethyst is a later slice; they hum
        // near their owner meanwhile.
        for mob in world.mob_entities.all() {
            if mob.kind == "minecraft:allay" && mob.owner.is_some() && mob.age_ticks % 200 == 0 {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.allay.ambient_with_item",
                    0.5,
                    1.0,
                )?;
            }
        }
        world.mob_entities.regrow_wool();
        world.mob_entities.expire_lifetimes();
        // Ambient mob sounds, roughly vanilla cadence.
        for mob in world.mob_entities.all() {
            if mob.age_ticks > 0 && (mob.uuid as u64 ^ mob.age_ticks).is_multiple_of(997) {
                world.publish_mob_sound(&mob.kind, mob.position, "ambient")?;
            }
        }
        // Despawn: non-persistent hostile mobs vanish on peaceful, beyond
        // 128 blocks from every player, or randomly (1/800 per tick)
        // beyond 32. Passive and persistent mobs never despawn here.
        {
            let players = world.player_broadcast.all();
            if !players.is_empty() || world.difficulty() == 0 {
                for mob in world.mob_entities.all() {
                    if mob.persistent
                        || !crate::mob_entity::definition(&mob.kind)
                            .is_some_and(|definition| definition.hostile)
                    {
                        continue;
                    }
                    let nearest_squared = players
                        .iter()
                        .map(|player| {
                            (0..3)
                                .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                                .sum::<f64>()
                        })
                        .fold(f64::INFINITY, f64::min);
                    let despawn = world.difficulty() == 0
                        || nearest_squared > 128.0 * 128.0
                        || (nearest_squared > 32.0 * 32.0
                            && (mob.uuid as u64 ^ mob.age_ticks).is_multiple_of(800));
                    if despawn && world.mob_entities.remove(mob.id) {
                        world
                            .entity_chunks_to_save
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(entity_chunk(mob.position));
                    }
                }
            }
        }
        // Natural monster spawning (first slice): every second, each
        // survival player gets a few attempts at a dark, solid-ground spot
        // 24-32 blocks away, under the vanilla monster cap. Biome spawn
        // lists, pack spawning and structure spawns are the E6 extraction.
        if runtime.game_time().rem_euclid(20) == 0
            && world.difficulty() > 0
            && runtime.game_rules().bool("spawn_mobs")
            && runtime.game_rules().bool("spawn_monsters")
        {
            let players: Vec<_> = world
                .player_broadcast
                .all()
                .into_iter()
                .filter(|player| matches!(player.game_mode, 0 | 2))
                .collect();
            let hostile_count = world
                .mob_entities
                .all()
                .iter()
                .filter(|mob| {
                    crate::mob_entity::definition(&mob.kind)
                        .is_some_and(|definition| definition.hostile)
                })
                .count();
            if !players.is_empty() && hostile_count < 70 * players.len() {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                for player in &players {
                    for _ in 0..4 {
                        let angle = random.next_double() * std::f64::consts::TAU;
                        let distance = 24.0 + random.next_double() * 8.0;
                        let x = (player.position[0] + angle.sin() * distance).floor() as i32;
                        let z = (player.position[2] + angle.cos() * distance).floor() as i32;
                        let top = player.position[1].floor() as i32 + 8;
                        let bottom = player.position[1].floor() as i32 - 16;
                        let level = resident.level();
                        let Some(ground_y) = monster_spawn_ground_y(
                            x,
                            z,
                            top,
                            bottom,
                            |pos| {
                                level.is_loaded(pos)
                                    && world
                                        .resources
                                        .behaviours
                                        .facts(level.block_state(pos))
                                        .flags
                                        & state_flags::FULL_COLLISION
                                        != 0
                            },
                            |pos| {
                                level.is_loaded(pos)
                                    && world
                                        .resources
                                        .behaviours
                                        .facts(level.block_state(pos))
                                        .flags
                                        & state_flags::COLLISION_EMPTY
                                        != 0
                            },
                            |pos| {
                                (level.sky_light(pos) - level.sky_darken())
                                    .max(level.block_light(pos))
                            },
                        ) else {
                            continue;
                        };
                        let position = [
                            f64::from(x) + 0.5,
                            f64::from(ground_y + 1),
                            f64::from(z) + 0.5,
                        ];
                        // Monster pool weighted like vanilla overworld
                        // spawn lists until biome lists (E6) replace it.
                        let pool: &[(&str, u32)] = &[
                            ("minecraft:zombie", 95),
                            ("minecraft:skeleton", 100),
                            ("minecraft:creeper", 100),
                            ("minecraft:spider", 100),
                            ("minecraft:enderman", 10),
                            ("minecraft:witch", 5),
                            ("minecraft:slime", 5),
                        ];
                        let total: u32 = pool.iter().map(|(_, weight)| weight).sum();
                        let mut roll = (random.next_double() * f64::from(total)) as u32;
                        let mut definition = crate::mob_entity::ZOMBIE;
                        for (kind, weight) in pool {
                            if roll < *weight {
                                if let Some(found) = crate::mob_entity::definition(kind) {
                                    definition = found;
                                }
                                break;
                            }
                            roll -= weight;
                        }
                        let max_health = world
                            .resources
                            .entity_attribute_default(definition.kind, "minecraft:max_health")
                            .map(|value| value as f32)
                            .filter(|value| value.is_finite() && *value > 0.0)
                            .unwrap_or(definition.max_health);
                        world.mob_entities.spawn(
                            definition,
                            position,
                            (random.next_double() * 360.0) as f32,
                            max_health,
                        )?;
                        break;
                    }
                }
            }
        }
        // Natural passive spawning: every 20 seconds, farm animals on
        // bright solid ground 24-32 blocks out, under the vanilla
        // passive cap (10 per player). Biome lists/packs are E6.
        if runtime.game_time().rem_euclid(400) == 0 && runtime.game_rules().bool("spawn_mobs") {
            let players: Vec<_> = world
                .player_broadcast
                .all()
                .into_iter()
                .filter(|player| matches!(player.game_mode, 0 | 2))
                .collect();
            let passive_count = world
                .mob_entities
                .all()
                .iter()
                .filter(|mob| {
                    crate::mob_entity::definition(&mob.kind)
                        .is_some_and(|definition| !definition.hostile)
                })
                .count();
            if !players.is_empty() && passive_count < 10 * players.len() {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                for player in &players {
                    for _ in 0..4 {
                        let angle = random.next_double() * std::f64::consts::TAU;
                        let distance = 24.0 + random.next_double() * 8.0;
                        let x = (player.position[0] + angle.sin() * distance).floor() as i32;
                        let z = (player.position[2] + angle.cos() * distance).floor() as i32;
                        let top = player.position[1].floor() as i32 + 8;
                        let bottom = player.position[1].floor() as i32 - 16;
                        let level = resident.level();
                        let Some(ground_y) = passive_spawn_ground_y(
                            x,
                            z,
                            top,
                            bottom,
                            |pos| {
                                level.is_loaded(pos)
                                    && world
                                        .resources
                                        .behaviours
                                        .facts(level.block_state(pos))
                                        .flags
                                        & state_flags::FULL_COLLISION
                                        != 0
                            },
                            |pos| {
                                level.is_loaded(pos)
                                    && world
                                        .resources
                                        .behaviours
                                        .facts(level.block_state(pos))
                                        .flags
                                        & state_flags::COLLISION_EMPTY
                                        != 0
                            },
                            |pos| {
                                (level.sky_light(pos) - level.sky_darken())
                                    .max(level.block_light(pos))
                            },
                        ) else {
                            continue;
                        };
                        let pool: &[(&str, u32)] = &[
                            ("minecraft:cow", 8),
                            ("minecraft:pig", 10),
                            ("minecraft:sheep", 12),
                            ("minecraft:chicken", 10),
                            ("minecraft:horse", 5),
                            ("minecraft:donkey", 1),
                            ("minecraft:rabbit", 4),
                            ("minecraft:fox", 2),
                            ("minecraft:wolf", 5),
                            ("minecraft:bee", 5),
                            ("minecraft:goat", 5),
                            ("minecraft:llama", 2),
                        ];
                        let total: u32 = pool.iter().map(|(_, weight)| weight).sum();
                        let mut roll = (random.next_double() * f64::from(total)) as u32;
                        let mut definition = crate::mob_entity::COW;
                        for (kind, weight) in pool {
                            if roll < *weight {
                                if let Some(found) = crate::mob_entity::definition(kind) {
                                    definition = found;
                                }
                                break;
                            }
                            roll -= weight;
                        }
                        let max_health = world
                            .resources
                            .entity_attribute_default(definition.kind, "minecraft:max_health")
                            .map(|value| value as f32)
                            .filter(|value| value.is_finite() && *value > 0.0)
                            .unwrap_or(definition.max_health);
                        world.mob_entities.spawn(
                            definition,
                            [
                                f64::from(x) + 0.5,
                                f64::from(ground_y + 1),
                                f64::from(z) + 0.5,
                            ],
                            (random.next_double() * 360.0) as f32,
                            max_health,
                        )?;
                        break;
                    }
                }
            }
        }
        // Creeper fuse and explosion: swell while a target is inside 3
        // blocks, wind down when it leaves, explode at max swell. Block
        // destruction honours `mob_griefing`; damage falls off with
        // distance. Raycast exposure and per-block blast resistance are
        // the full explosion extraction — this slice uses hardness as the
        // resistance proxy and full exposure, and says so.
        for mob in world.mob_entities.all() {
            if !crate::mob_entity::definition(&mob.kind)
                .is_some_and(|definition| definition.explodes)
            {
                continue;
            }
            let target_close = nearest_target(mob.position, 3.0).is_some();
            match world.mob_entities.advance_fuse(mob.id, target_close) {
                crate::mob_entity::FuseOutcome::Idle => {}
                crate::mob_entity::FuseOutcome::Primed => {
                    world.publish_mob_sound(&mob.kind, mob.position, "primed")?;
                }
                crate::mob_entity::FuseOutcome::Explode => {
                    world.mob_entities.remove(mob.id);
                    world
                        .entity_chunks_to_save
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(entity_chunk(mob.position));
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.generic.explode",
                        4.0,
                        0.7,
                    )?;
                    let radius = crate::mob_entity::CREEPER_EXPLOSION_RADIUS
                        * if mob.powered { 2.0 } else { 1.0 };
                    for player in &mob_targets {
                        let distance = (0..3)
                            .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>()
                            .sqrt();
                        let damage = explosion_damage(radius, distance);
                        if damage > 0.0 {
                            let dx = player.position[0] - mob.position[0];
                            let dz = player.position[2] - mob.position[2];
                            world.player_broadcast.queue_attack(
                                player.entity_id,
                                PendingPlayerAttack {
                                    damage,
                                    source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                                    damage_name: "minecraft:explosion",
                                    attacker_name: None,
                                    effect: None,
                                    knockback: [0.0; 3],
                                },
                            );
                        }
                    }
                    for other in world.mob_entities.all() {
                        let distance = (0..3)
                            .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                            .sum::<f64>()
                            .sqrt();
                        if other.kind == "minecraft:creeper" && distance <= radius {
                            world.mob_entities.ignite_creeper(other.id);
                        }
                        let damage = explosion_damage(radius, distance);
                        if damage > 0.0
                            && let Some(outcome) =
                                world.mob_entities.hurt(other.id, damage, [0.0; 3])
                        {
                            world
                                .entity_chunks_to_save
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .insert(entity_chunk(outcome.position));
                            world.publish_entity_status(
                                other.id,
                                outcome.position,
                                if outcome.died { 3 } else { 2 },
                            )?;
                            if outcome.died {
                                deferred_mob_loot.push((
                                    other.kind.clone(),
                                    outcome.position,
                                    other.width,
                                ));
                            }
                        }
                    }
                    if runtime.game_rules().bool("mob_griefing") {
                        let center = [
                            mob.position[0].floor() as i32,
                            mob.position[1].floor() as i32,
                            mob.position[2].floor() as i32,
                        ];
                        let reach = radius.ceil() as i32;
                        let mut doomed = Vec::new();
                        {
                            let level = runtime
                                .dimension("minecraft:overworld")
                                .expect("the PLAY Overworld is registered")
                                .resident()
                                .level();
                            for dx in -reach..=reach {
                                for dy in -reach..=reach {
                                    for dz in -reach..=reach {
                                        let pos = BlockPos::new(
                                            center[0] + dx,
                                            center[1] + dy,
                                            center[2] + dz,
                                        );
                                        if !level.is_loaded(pos) {
                                            continue;
                                        }
                                        let dist = ((dx * dx + dy * dy + dz * dz) as f64).sqrt();
                                        let hardness = world
                                            .resources
                                            .behaviours
                                            .facts(level.block_state(pos))
                                            .hardness;
                                        if hardness >= 0.0
                                            && dist <= radius * (1.0 - f64::from(hardness) / 12.0)
                                        {
                                            doomed.push(pos);
                                        }
                                    }
                                }
                            }
                        }
                        let resident_mut = runtime
                            .dimension_mut("minecraft:overworld")
                            .expect("the PLAY Overworld is registered")
                            .resident_mut();
                        for pos in doomed {
                            resident_mut.destroy_block(&world.resources.behaviours, pos, false);
                        }
                    }
                }
            }
        }
        let changes = runtime.take_block_changes();
        let events = runtime.take_level_events();
        let save_result = if autosave {
            save_runtime_dirty_chunks(&mut runtime, &world.resources)
                .and_then(|_| save_runtime_entity_chunks(&mut runtime, world))
                .and_then(|_| {
                    runtime
                        .save_world_data()
                        .map_err(|error| format!("autosave PLAY world data: {error}"))
                })
                .and_then(|_| {
                    runtime
                        .sync_regions()
                        .map_err(|error| format!("autosave sync PLAY Anvil regions: {error}"))
                })
        } else {
            Ok(())
        };
        drop(runtime);
        world.publish_block_changes(changes)?;
        world.publish_level_events(events)?;
        for (kind, position, width) in deferred_mob_loot {
            spawn_mob_death_loot(world, &kind, position, width, false)?;
        }
        save_result?;
        Ok(())
    }

    pub(crate) fn online_players(&self) -> usize {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .online()
    }

    pub(crate) fn max_players(&self) -> usize {
        self.world.max_players
    }

    fn register_player(&self, uuid: u128, name: &str) -> Result<i32, String> {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .register(uuid, name, &self.entity_ids)
    }

    pub(crate) fn initialize(&self, configured: ConfiguredConnection) -> Result<(), String> {
        let uuid = configured.profile.uuid;
        let player_id = self.register_player(uuid, &configured.profile.name)?;
        let _permit = PlayerPermit {
            players: &self.players,
            uuid,
        };
        self.world
            .initialize(configured, player_id, Arc::clone(&self.shutdown))
    }
}

impl PlayerRegistry {
    fn online(&self) -> usize {
        self.by_uuid.len()
    }

    fn register(
        &mut self,
        uuid: u128,
        name: &str,
        entity_ids: &EntityIdAllocator,
    ) -> Result<i32, String> {
        if self.by_uuid.contains_key(&uuid) {
            return Err(format!("player {name} is already connected"));
        }
        if self.by_uuid.len() >= self.max_players {
            return Err("server is full".into());
        }
        let id = entity_ids.allocate()?;
        self.by_uuid.insert(uuid, id);
        Ok(id)
    }
}

struct PlayerPermit<'a> {
    players: &'a Mutex<PlayerRegistry>,
    uuid: u128,
}

struct PlayerChunkAdmission<'a> {
    world: &'a PreparedPlayWorld,
    player_id: i32,
    release_on_drop: bool,
}

impl Drop for PlayerChunkAdmission<'_> {
    fn drop(&mut self) {
        if self.release_on_drop {
            let _ = self.world.remove_player_chunk(self.player_id);
        }
    }
}

impl Drop for PlayerPermit<'_> {
    fn drop(&mut self) {
        self.players
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_uuid
            .remove(&self.uuid);
    }
}

impl PreparedPlayWorld {
    fn entity_chunk_stores(&self) -> PlayEntityChunkStores<'_> {
        PlayEntityChunkStores {
            saved_item_nbt: &self.resources.saved_item_nbt,
            item_entities: &self.item_entities,
            experience_orbs: &self.experience_orbs,
            mob_entities: &self.mob_entities,
            loaded_entity_chunks: &self.loaded_entity_chunks,
            entity_chunks_to_save: &self.entity_chunks_to_save,
            preserved_entities: &self.preserved_entities,
            raw_entity_tags: &self.raw_entity_tags,
        }
    }

    fn ensure_entity_chunk_loaded(&self, position: ChunkPos) -> Result<(), String> {
        // Keep lock order consistent with save: world runtime, loaded marker,
        // then entity stores. A chunk's entity record is consumed once only.
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let stores = self.entity_chunk_stores();
        load_runtime_entity_chunk(&mut runtime, &stores, position)
    }

    #[cfg(test)]
    pub(crate) fn build(
        resources: Arc<ServerResources>,
        seed: i64,
        world_root: &Path,
    ) -> Result<Self, String> {
        Self::build_with_settings(
            resources,
            seed,
            world_root,
            DEFAULT_VIEW_DISTANCE,
            DEFAULT_SIMULATION_DISTANCE,
            0,
            1,
            20,
            false,
        )
    }

    pub(crate) fn build_with_settings(
        resources: Arc<ServerResources>,
        seed: i64,
        world_root: &Path,
        view_distance: i32,
        simulation_distance: i32,
        game_mode: i32,
        difficulty: i32,
        max_players: usize,
        hardcore: bool,
    ) -> Result<Self, String> {
        let dimension_type = resources
            .synchronized_registries
            .entry_index("minecraft:dimension_type", "minecraft:overworld")
            .ok_or("synchronized dimension_type registry has no minecraft:overworld")?;
        let saved_world = horizon_world::world_saved_data::WorldSavedData::new(world_root);
        saved_world
            .restore_level_dat_old()
            .map_err(|error| format!("restore PLAY level.dat_old: {error}"))?;
        let level_path = world_root.join("level.dat");
        if !level_path.exists()
            && std::fs::read_dir(world_root)
                .ok()
                .and_then(|mut entries| entries.next())
                .is_some()
        {
            return Err(format!(
                "PLAY world {} contains data but has no readable level.dat or level.dat_old",
                world_root.display()
            ));
        }
        if let Some(root) = horizon_world::datafix::files::read_dat(&level_path)
            .map_err(|error| format!("read PLAY level.dat: {error}"))?
        {
            let data = root.get("Data");
            let version = data.map_or(-1, |data| {
                horizon_world::datafix::files::data_version(data, -1)
            });
            if version > horizon_world::datafix::CURRENT {
                return Err(format!(
                    "PLAY world DataVersion {version} is newer than this server ({})",
                    horizon_world::datafix::CURRENT
                ));
            }
            if version < horizon_world::datafix::CURRENT {
                horizon_world::datafix::files::upgrade_world_with(
                    world_root,
                    &horizon_world::datafix::progress::UpgradeProgress::new(),
                )
                .map_err(|error| format!("upgrade PLAY world data: {error}"))?;
            }
        }
        let saved_basics = saved_world
            .load_world_basics()
            .map_err(|error| format!("read saved PLAY world settings: {error}"))?;
        let seed = saved_basics.seed.unwrap_or(seed);
        let random_sequences = saved_world
            .load_random_sequences()
            .map_err(|error| format!("read PLAY random sequences: {error}"))?;
        let generator = OverworldGenerator::new(resources.worldgen.clone(), seed)
            .map_err(|error| format!("create vanilla Overworld generator: {error}"))?;
        let origin = ChunkPos::new(0, 0);
        let mut worker = generator.worker();
        let (spawn, spawn_center, initial_terrain) = if let Some([x, y, z]) = saved_basics.spawn {
            let spawn = [f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5];
            let center = chunk_center(spawn);
            (spawn, center, None)
        } else {
            // Spawn selection needs terrain and its surface map; feature
            // decoration is performed later by the same staged pipeline used
            // for every streamed chunk.
            let origin_region = generate_terrain_region(&mut worker, origin)?;
            let spawn = find_spawn(&origin_region, &resources)?;
            let center = chunk_center(spawn);
            (spawn, center, Some(origin_region))
        };

        let mut runtime = LocalWorldRuntime::open(world_root, &[]).map_err(|error| {
            format!("open PLAY world storage {}: {error}", world_root.display())
        })?;
        for key in [
            "minecraft:overworld",
            "minecraft:the_nether",
            "minecraft:the_end",
        ] {
            let height = horizon_world::worldgen::overrides::LevelHeight::vanilla(key)
                .ok_or_else(|| format!("missing vanilla height for dimension {key}"))?;
            let resident = ResidentDimension::new(
                key,
                ResidentLevel::new(resources.registry, height.min_y, height.height, seed)
                    .map_err(|error| format!("create resident {key}: {error}"))?,
                Ticks::new(seed as i32),
            );
            runtime
                .add_dimension(resident)
                .map_err(|error| format!("register PLAY dimension {key}: {error}"))?;
        }
        let chunk_packets = Vec::with_capacity(CHUNK_COUNT);
        let chunk_packet_cache = HashMap::with_capacity(CHUNK_COUNT);
        let difficulty_name =
            ["peaceful", "easy", "normal", "hard"][difficulty.clamp(0, 3) as usize];
        let level_name = world_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("world");
        horizon_world::world_saved_data::WorldSavedData::new(world_root)
            .save_world_basics(
                seed,
                [
                    spawn[0].floor() as i32,
                    spawn[1].floor() as i32,
                    spawn[2].floor() as i32,
                ],
                level_name,
                game_mode,
                difficulty_name,
                hardcore,
            )
            .map_err(|error| format!("save PLAY world seed and spawn: {error}"))?;
        let chunk_generation =
            ChunkGeneration::start(generator, resources.clone(), initial_terrain)?;
        let entity_ids = EntityIdAllocator::default();
        let mut prepared = Self {
            world_root: world_root.to_owned(),
            world_seed: seed,
            resources,
            dimension_type,
            spawn,
            chunk_packets,
            chunk_packet_cache: Mutex::new(chunk_packet_cache),
            chunk_generation: Some(chunk_generation),
            view_distance: view_distance.clamp(2, 32),
            simulation_distance: simulation_distance.clamp(2, 32),
            game_mode: AtomicI32::new(game_mode.clamp(0, 3)),
            difficulty: AtomicI32::new(difficulty.clamp(0, 3)),
            max_players: max_players.max(1),
            hardcore,
            runtime: Mutex::new(runtime),
            player_chunks: Mutex::new(HashMap::new()),
            block_updates: Mutex::new(BlockUpdateLog::default()),
            level_events: Mutex::new(LevelEventLog::default()),
            entity_ids: entity_ids.clone(),
            item_entities: ItemEntityStore::with_allocator(entity_ids.clone()),
            experience_orbs: ExperienceOrbStore::with_allocator(entity_ids.clone()),
            mob_entities: MobEntityStore::with_allocator(entity_ids.clone()),
            projectile_entities: ProjectileEntityStore::with_allocator(entity_ids),
            loaded_entity_chunks: Mutex::new(HashSet::new()),
            entity_chunks_to_save: Mutex::new(HashSet::new()),
            preserved_entities: Mutex::new(HashMap::new()),
            raw_entity_tags: Mutex::new(HashMap::new()),
            experience_orb_targets: Mutex::new(HashMap::new()),
            loot_random: Mutex::new(LegacyRandom::new(seed)),
            random_sequences: Mutex::new(random_sequences),
            player_broadcast: PlayerBroadcast::default(),
            ops: Mutex::new(load_ops(world_root)),
            weather: Mutex::new(
                horizon_world::world_saved_data::WorldSavedData::new(world_root)
                    .load_weather()
                    .unwrap_or_default(),
            ),
            whitelist_enabled: AtomicBool::new(whitelist_enabled_in_properties(world_root)),
            world_border: Mutex::new(WorldBorderState::default()),
            world_spawn_override: Mutex::new(None),
            scoreboard_objectives: Mutex::new(std::collections::HashMap::new()),
            scoreboard_scores: Mutex::new(std::collections::HashMap::new()),
            scoreboard_display: Mutex::new(std::collections::HashMap::new()),
            teams: Mutex::new(std::collections::HashMap::new()),
            bossbars: Mutex::new(std::collections::HashMap::new()),
            forced_chunks: Mutex::new(HashSet::new()),
        };
        prepared.prepare_spawn_chunks(spawn_center)?;
        Ok(prepared)
    }

    pub(crate) fn initialize(
        &self,
        mut configured: ConfiguredConnection,
        player_id: i32,
        shutdown: Arc<AtomicBool>,
    ) -> Result<(), String> {
        // Ban enforcement: banned-players.json beside the world directory,
        // matched by UUID or name (offline mode).
        if let Some(server_root) = self.world_root.parent() {
            let mut bans = horizon_server_files::user_lists::BanList::new(
                server_root.join("banned-players.json"),
            );
            if bans.load().is_ok() {
                let banned = bans.entries().into_iter().find(|entry| {
                    (configured.profile.uuid != 0 && entry.user.id == configured.profile.uuid)
                        || entry
                            .user
                            .name
                            .eq_ignore_ascii_case(&configured.profile.name)
                });
                if let Some(entry) = banned {
                    let reason_text = entry
                        .reason
                        .clone()
                        .unwrap_or_else(|| "Banned by an operator".to_string());
                    let reason = horizon_world::nbt::Tag::compound([(
                        "text",
                        horizon_world::nbt::Tag::String(
                            format!("You are banned from this server: {reason_text}")
                                .as_str()
                                .into(),
                        ),
                    )]);
                    let _ = configured
                        .connection
                        .send(&play::Clientbound::Disconnect(Disconnect { reason }).encode());
                    return Err(format!("banned player {} refused", configured.profile.name));
                }
            }
        }
        if self.whitelist_enabled.load(Ordering::Relaxed)
            && self.permission_level(configured.profile.uuid, &configured.profile.name) == 0
            && let Some(server_root) = self.world_root.parent()
        {
            let mut list = horizon_server_files::user_lists::WhiteList::new(
                server_root.join("whitelist.json"),
            );
            let allowed = list.load().is_ok()
                && list.entries().into_iter().any(|entry| {
                    (configured.profile.uuid != 0 && entry.user.id == configured.profile.uuid)
                        || entry
                            .user
                            .name
                            .eq_ignore_ascii_case(&configured.profile.name)
                });
            if !allowed {
                let reason = horizon_world::nbt::Tag::compound([(
                    "text",
                    horizon_world::nbt::Tag::String(
                        "You are not white-listed on this server".into(),
                    ),
                )]);
                let _ = configured
                    .connection
                    .send(&play::Clientbound::Disconnect(Disconnect { reason }).encode());
                return Err(format!(
                    "non-whitelisted player {} refused",
                    configured.profile.name
                ));
            }
        }
        let saved_player = crate::player_data::load(
            &self.world_root,
            configured.profile.uuid,
            &self.resources.saved_item_nbt,
        )?;
        let player_position = saved_player
            .as_ref()
            .map_or(self.spawn, |saved| saved.position);
        let fall_distance = saved_player
            .as_ref()
            .map_or(0.0, |saved| saved.fall_distance);
        let player_yaw = saved_player.as_ref().map_or(0.0, |saved| saved.yaw);
        let player_pitch = saved_player.as_ref().map_or(0.0, |saved| saved.pitch);
        let selected_slot = saved_player.as_ref().map_or(0, |saved| saved.selected_slot);
        let health = saved_player
            .as_ref()
            .map_or(self.resources.player_max_health, |saved| {
                saved.health.clamp(0.0, self.resources.player_max_health)
            });
        let food = saved_player
            .as_ref()
            .map_or_else(horizon_world::food::FoodData::default, |saved| saved.food);
        let fire_ticks = saved_player.as_ref().map_or(0, |saved| saved.fire_ticks);
        let air = saved_player.as_ref().map_or(300, |saved| saved.air);
        let frozen_ticks = saved_player.as_ref().map_or(0, |saved| saved.frozen_ticks);
        let recipe_book_settings = saved_player
            .as_ref()
            .map_or([(false, false); 4], |saved| saved.recipe_book_settings);
        let known_recipes = saved_player
            .as_ref()
            .map_or_else(BTreeSet::new, |saved| saved.known_recipes.clone());
        let recipes_to_display = saved_player
            .as_ref()
            .map_or_else(BTreeSet::new, |saved| saved.recipes_to_display.clone());
        let advancements_done = saved_player
            .as_ref()
            .map(|saved| saved.advancements_done.clone())
            .unwrap_or_default();
        let experience_progress = saved_player
            .as_ref()
            .map_or(0.0, |saved| saved.experience_progress);
        let experience_level = saved_player
            .as_ref()
            .map_or(0, |saved| saved.experience_level);
        let experience_total = saved_player
            .as_ref()
            .map_or(0, |saved| saved.experience_total);
        let respawn_point = saved_player
            .as_ref()
            .and_then(|saved| saved.respawn_point.clone());
        let active_effects = saved_player
            .as_ref()
            .map(|saved| {
                saved
                    .active_effects
                    .iter()
                    .filter_map(|effect| restore_status_effect(effect, &self.resources, None))
                    .map(|effect| (effect.id, effect))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default();
        let inventory = saved_player.map_or_else(PlayerInventory::default, |saved| saved.inventory);
        let view_distance = configured
            .client_information
            .as_ref()
            .map_or(self.view_distance, |info| i32::from(info.view_distance))
            .clamp(2, self.view_distance);
        let player_block = BlockPos::new(
            player_position[0].floor() as i32,
            player_position[1].floor() as i32,
            player_position[2].floor() as i32,
        );
        let player_chunk = chunk_center(player_position);
        let mut admission = PlayerChunkAdmission {
            world: self,
            player_id,
            release_on_drop: true,
        };
        self.set_player_chunk(player_id, player_chunk)?;
        let initial_chunks = self.prepare_player_chunks(player_chunk, Some(&shutdown))?;
        for position in region_positions(player_chunk) {
            self.ensure_entity_chunk_loaded(position)?;
        }
        let player_chunk_loaded = || {
            self.runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .dimension("minecraft:overworld")
                .expect("the Play Overworld is registered")
                .resident()
                .level()
                .is_loaded(player_block)
        };
        if !player_chunk_loaded() {
            return Err("player ticket did not load the saved PLAY position".into());
        }
        // The client sends its terminal CONFIGURATION acknowledgement before
        // installing its PLAY encoder. The reference server hands the session
        // to its game tick before sending the join sequence; mirror that tick
        // boundary so the client's protocol swap has completed.
        std::thread::sleep(PLAY_TICK_BARRIER);
        let dimension = "minecraft:overworld".to_owned();
        let spawn_block = [
            self.spawn[0].floor() as i32,
            self.spawn[1].floor() as i32,
            self.spawn[2].floor() as i32,
        ];
        let border = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .border()
            .clone();
        let [border_center_x, border_center_z] = border.center();
        let packets = [
            play::Clientbound::Login(play::Login {
                player_id,
                hardcore: self.hardcore,
                levels: vec![
                    "minecraft:overworld".into(),
                    "minecraft:the_nether".into(),
                    "minecraft:the_end".into(),
                ],
                max_players: self.max_players.min(i32::MAX as usize) as i32,
                chunk_radius: view_distance,
                simulation_distance: self.simulation_distance,
                reduced_debug_info: false,
                show_death_screen: true,
                limited_crafting: false,
                spawn: play::SpawnInfo {
                    dimension_type: self.dimension_type,
                    dimension: dimension.clone(),
                    seed: 0,
                    game_type: self.game_mode.load(Ordering::Relaxed),
                    previous_game_type: None,
                    debug: false,
                    flat: false,
                    last_death: None,
                    portal_cooldown: 0,
                    sea_level: 63,
                },
                online_mode: false,
                enforces_secure_chat: false,
            }),
            play::Clientbound::ChangeDifficulty(play::ChangeDifficulty {
                difficulty: self.difficulty(),
                locked: false,
            }),
            play::Clientbound::PlayerAbilities(play::PlayerAbilities {
                flags: match self.game_mode.load(Ordering::Relaxed) {
                    1 => 0b1101, // invulnerable, may fly, instant build
                    3 => 0b0111, // invulnerable, flying, may fly
                    _ => 0,
                },
                flying_speed: 0.05,
                walking_speed: 0.1,
            }),
            play::Clientbound::SetDefaultSpawnPosition(play::SetDefaultSpawnPosition {
                pos: play::GlobalPos {
                    dimension,
                    pos: spawn_block,
                },
                yaw: 0.0,
                pitch: 0.0,
            }),
            // ClientPacketListener keeps the "Loading terrain" screen up until
            // the server announces LEVEL_CHUNKS_LOAD_START (event 13). Vanilla
            // sends it with PlayerList.sendLevelInfo before the chunk stream.
            play::Clientbound::GameEvent(play::GameEvent {
                event: 13,
                param: 0.0,
            }),
            play::Clientbound::SetChunkCacheRadius(play::Distance {
                distance: view_distance,
            }),
            play::Clientbound::SetSimulationDistance(play::Distance {
                distance: self.simulation_distance,
            }),
            play::Clientbound::InitializeBorder(play::InitializeBorder {
                center_x: border_center_x,
                center_z: border_center_z,
                old_size: border.size(),
                new_size: border.target_size(),
                lerp_time: border.remaining_ticks(),
                absolute_max_size: border.absolute_max_size(),
                warning_blocks: border.warning_distance,
                warning_time: border.warning_time,
            }),
            play::Clientbound::SetChunkCacheCenter(play::SetChunkCacheCenter {
                x: player_chunk.x,
                z: player_chunk.z,
            }),
            play::Clientbound::ChunkBatchStart(horizon_protocol::packets::Empty),
        ];
        for packet in packets {
            configured
                .connection
                .send(&packet.encode())
                .map_err(|error| format!("send PLAY bootstrap packet: {error}"))?;
        }
        for packet in &initial_chunks {
            configured
                .connection
                .send(packet)
                .map_err(|error| format!("send spawn chunk: {error}"))?;
        }
        configured
            .connection
            .send(
                &play::Clientbound::ChunkBatchFinished(play::ChunkBatchFinished {
                    size: initial_chunks.len() as i32,
                })
                .encode(),
            )
            .map_err(|error| format!("finish spawn chunk batch: {error}"))?;
        configured
            .connection
            .send(
                &play::Clientbound::RecipeBookSettings(
                    horizon_protocol::packets::recipes::RecipeBookSettings {
                        books: recipe_book_settings,
                    },
                )
                .encode(),
            )
            .map_err(|error| format!("send initial recipe book settings: {error}"))?;
        let recipes = crate::crafting::recipe_book_entries(
            self.resources.loot.crafting_recipes(),
            &self.resources.item_ids,
            &self.resources.builtin_registries,
            &known_recipes,
            &recipes_to_display,
        );
        configured
            .connection
            .send(
                &play::Clientbound::RecipeBookAdd(
                    horizon_protocol::packets::recipes::RecipeBookAdd {
                        entries: recipes,
                        replace: true,
                    },
                )
                .encode(),
            )
            .map_err(|error| format!("send initial crafting recipes: {error}"))?;
        configured
            .connection
            .send(
                &play::Clientbound::UpdateAdvancements(
                    horizon_protocol::packets::play::UpdateAdvancements {
                        reset: true,
                        added: advancement_definitions(self),
                        removed: Vec::new(),
                        progress: advancements_done
                            .iter()
                            .map(|(id, criteria)| {
                                (
                                    id.clone(),
                                    criteria
                                        .iter()
                                        .map(|name| (name.clone(), Some(0)))
                                        .collect(),
                                )
                            })
                            .collect(),
                        show: false,
                    },
                )
                .encode(),
            )
            .map_err(|error| format!("send advancement definitions: {error}"))?;
        configured
            .connection
            .send(
                &play::Clientbound::SetHealth(play::SetHealth {
                    health,
                    food: food.food,
                    saturation: food.saturation,
                })
                .encode(),
            )
            .map_err(|error| format!("send initial player health and food: {error}"))?;
        configured
            .connection
            .send(
                &play::Clientbound::SetExperience(play::SetExperience {
                    progress: experience_progress,
                    level: experience_level,
                    total: experience_total,
                })
                .encode(),
            )
            .map_err(|error| format!("send initial player experience: {error}"))?;
        configured
            .connection
            .send(
                &play::Clientbound::PlayerPosition(play::PlayerPosition {
                    teleport: 1,
                    position: player_position,
                    delta: [0.0; 3],
                    yaw: player_yaw,
                    pitch: player_pitch,
                    relatives: 0,
                })
                .encode(),
            )
            .map_err(|error| format!("send initial player position: {error}"))?;
        println!(
            "Horizon: entered initial PLAY for {} at ({:.1}, {:.1}, {:.1}); gameplay simulation is incomplete",
            configured.profile.name, player_position[0], player_position[1], player_position[2]
        );
        // Publish this player into the shared broadcast store so other sessions
        // can replicate them immediately on their next tick.
        self.player_broadcast.publish(BroadcastedPlayer {
            entity_id: player_id,
            uuid: configured.profile.uuid,
            name: configured.profile.name.clone(),
            position: player_position,
            yaw: player_yaw,
            pitch: player_pitch,
            on_ground: false,
            game_mode: self.game_mode.load(Ordering::Relaxed),
            shared_flags: 0,
            frozen_ticks,
            pose: PlayerPose::Standing,
            effects: active_effects.values().cloned().collect(),
            equipment: inventory.equipment_snapshot(selected_slot),
            using_hand: None,
            sleeping: false,
        });
        let player_name = configured.profile.name.clone();
        let player_uuid = configured.profile.uuid;
        admission.release_on_drop = false;
        let result = serve_until_disconnect_with_player_data(
            configured,
            player_position,
            player_yaw,
            player_pitch,
            player_id,
            player_name,
            player_uuid,
            selected_slot,
            inventory,
            health,
            food,
            fire_ticks,
            air,
            frozen_ticks,
            fall_distance,
            experience_progress,
            experience_level,
            experience_total,
            active_effects.into_values().collect(),
            respawn_point,
            recipe_book_settings,
            known_recipes,
            recipes_to_display,
            advancements_done,
            Some(shutdown),
            Some(self),
            view_distance,
            player_chunk,
        );
        let cleanup = self.finish_player_session(player_id);
        match (result, cleanup) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    fn finish_player_session(&self, player_id: i32) -> Result<(), String> {
        self.mob_entities.clear_rider(player_id);
        self.experience_orb_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&player_id);
        self.player_broadcast.remove(player_id);
        let mut first_error = self.remove_player_chunk(player_id).err();
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Err(error) = runtime.save_world_data() {
            first_error
                .get_or_insert_with(|| format!("save PLAY world data after session: {error}"));
        }
        if let Err(error) = runtime.sync_regions() {
            first_error
                .get_or_insert_with(|| format!("sync PLAY Anvil regions after session: {error}"));
        }
        first_error.map_or(Ok(()), Err)
    }

    fn prepare_player_chunks(
        &self,
        center: ChunkPos,
        shutdown: Option<&AtomicBool>,
    ) -> Result<Vec<Vec<u8>>, String> {
        let expected = region_positions(center);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err("server is shutting down".into());
            }
            self.poll_chunk_generation()?;
            let cache = self
                .chunk_packet_cache
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if expected.iter().all(|position| cache.contains_key(position)) {
                let packets = expected
                    .iter()
                    .map(|position| {
                        cache
                            .get(position)
                            .expect("all initial player chunks were prepared")
                            .clone()
                    })
                    .collect();
                drop(cache);
                return Ok(packets);
            }
            drop(cache);
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out preparing initial player chunks around ({},{})",
                    center.x, center.z
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn save_player_position(&self, uuid: u128, player: &PlayerSession) -> Result<(), String> {
        let active_effects = player
            .active_effects
            .values()
            .map(persist_status_effect)
            .collect::<Vec<_>>();
        crate::player_data::save(
            &self.world_root,
            uuid,
            player.position,
            player.fall_distance,
            player.yaw,
            player.pitch,
            player.selected_slot,
            &player.inventory,
            &self.resources.saved_item_nbt,
            player.health,
            player.food,
            player.fire_ticks,
            player.air,
            player.frozen_ticks,
            player.experience_progress,
            player.experience_level,
            player.experience_total,
            &active_effects,
            player.respawn_point.as_ref(),
            player.recipe_book_settings,
            &player.known_recipes,
            &player.recipes_to_display,
            &player.advancements_done,
        )
    }

    fn set_experience_orb_target(
        &self,
        id: i32,
        position: [f64; 3],
        attraction_position: [f64; 3],
        alive: bool,
    ) {
        self.experience_orb_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                id,
                crate::experience_orb::ExperienceOrbTarget {
                    id,
                    position,
                    attraction_position,
                    alive,
                },
            );
    }

    fn experience_orb_targets(&self) -> Vec<crate::experience_orb::ExperienceOrbTarget> {
        let targets = self
            .experience_orb_targets
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut targets: Vec<_> = targets.values().copied().collect();
        targets.sort_unstable_by_key(|target| target.id);
        targets
    }

    fn set_player_chunk(&self, player_id: i32, center: ChunkPos) -> Result<(), String> {
        let changed = {
            let mut players = self
                .player_chunks
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if players.get(&player_id) == Some(&center) {
                false
            } else {
                players.insert(player_id, center);
                true
            }
        };
        if changed {
            self.reconcile_player_chunks()?;
            self.prune_chunk_packet_cache();
        }
        Ok(())
    }

    fn remove_player_chunk(&self, player_id: i32) -> Result<(), String> {
        let removed = self
            .player_chunks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&player_id)
            .is_some();
        if removed {
            self.reconcile_player_chunks()?;
            self.prune_chunk_packet_cache();
        }
        Ok(())
    }

    fn reconcile_player_chunks(&self) -> Result<(), String> {
        let stores = self.entity_chunk_stores();
        reconcile_player_chunks_from_runtime(
            &self.runtime,
            &self.player_chunks,
            &stores,
            self.view_distance,
            self.simulation_distance,
            |name| resolve_block_tick(&self.resources, name),
            resolve_fluid_tick,
        )
    }

    fn resolve_player_move(
        &self,
        entity_id: i32,
        from: [f64; 3],
        requested: [f64; 3],
        fall_distance: f64,
        on_ground: bool,
        height: f64,
        descending: bool,
        feet_are_leather_boots: bool,
    ) -> Result<([f64; 3], bool), String> {
        let entity_collisions = self.player_collision_shapes(entity_id)?;
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let dimension = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered");
        crate::play_collision::resolve_player_move(
            dimension.resident().level(),
            dimension.border().geometry(),
            &self.resources,
            entity_id,
            from,
            requested,
            fall_distance,
            on_ground,
            height,
            descending,
            feet_are_leather_boots,
            entity_collisions,
        )
    }

    fn player_pose_fits(
        &self,
        entity_id: i32,
        position: [f64; 3],
        height: f64,
        descending: bool,
        feet_are_leather_boots: bool,
    ) -> bool {
        let Ok(entity_collisions) = self.player_collision_shapes(entity_id) else {
            return false;
        };
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let dimension = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered");
        crate::play_collision::player_pose_fits(
            dimension.resident().level(),
            dimension.border().geometry(),
            &self.resources,
            entity_id,
            position,
            height,
            descending,
            feet_are_leather_boots,
            entity_collisions,
        )
    }

    fn player_collision_shapes(&self, entity_id: i32) -> Result<Vec<VoxelShape>, String> {
        let mut players = self.player_broadcast.all();
        players.sort_by_key(|player| player.entity_id);
        players
            .into_iter()
            .filter(|player| player.entity_id != entity_id && player.game_mode != 3)
            .map(|player| {
                let half_width = 0.3;
                let height = player.pose.collision_height();
                VoxelShape::from_box(Aabb::new(
                    Vec3::new(
                        player.position[0] - half_width,
                        player.position[1],
                        player.position[2] - half_width,
                    ),
                    Vec3::new(
                        player.position[0] + half_width,
                        player.position[1] + height,
                        player.position[2] + half_width,
                    ),
                ))
                .map_err(|error| format!("build player entity collision shape: {error}"))
            })
            .collect()
    }

    fn request_chunk(&self, position: ChunkPos) -> Result<(), String> {
        if self
            .chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&position)
        {
            return Ok(());
        }
        self.chunk_generation
            .as_ref()
            .ok_or_else(|| "server chunk-generation worker is unavailable".to_owned())?
            .request(position)
    }

    fn load_saved_chunk_snapshots(
        &self,
        positions: HashSet<ChunkPos>,
    ) -> Result<HashMap<ChunkPos, Option<horizon_world::chunk::ChunkData>>, String> {
        if positions.is_empty() {
            return Ok(HashMap::new());
        }
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let game_time = runtime.game_time();
        let dimension = runtime
            .dimension_mut("minecraft:overworld")
            .expect("the Play Overworld is registered");
        let mut snapshots = HashMap::with_capacity(positions.len());
        for position in positions {
            dimension
                .load_chunk_from_region(
                    position,
                    Limits::saved(),
                    game_time,
                    |name| resolve_block_tick(&self.resources, name),
                    resolve_fluid_tick,
                )
                .map_err(|error| {
                    format!(
                        "read saved neighbor chunk ({},{}): {error}",
                        position.x, position.z
                    )
                })?;
            let active = dimension.active_chunk_data(position).is_some();
            let mut data = dimension.retained_chunk_data(position).cloned();
            if active && let Some(data) = &mut data {
                dimension
                    .resident_mut()
                    .save_chunk_data(
                        data,
                        game_time,
                        |id| block_tick_name(&self.resources, id),
                        fluid_tick_name,
                    )
                    .map_err(|error| {
                        format!(
                            "snapshot active saved neighbor ({},{}): {error}",
                            position.x, position.z
                        )
                    })?;
            }
            snapshots.insert(position, data);
        }
        Ok(snapshots)
    }

    fn apply_saved_final_writes(&self, writes: Vec<SavedFinalWrite>) -> Result<(), String> {
        if writes.is_empty() {
            return Ok(());
        }
        let changes = {
            let mut runtime = self
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let game_time = runtime.game_time();
            let dimension = runtime
                .dimension_mut("minecraft:overworld")
                .expect("the Play Overworld is registered");
            let mut block_entity_updates =
                HashMap::<ChunkPos, Vec<(BlockPos, Option<horizon_world::nbt::Compound>)>>::new();
            for write in writes {
                let position = write.position;
                let chunk = position.chunk();
                if dimension.is_chunk_parked(chunk) {
                    dimension
                        .activate_parked_chunk(
                            chunk,
                            game_time,
                            |name| resolve_block_tick(&self.resources, name),
                            resolve_fluid_tick,
                        )
                        .map_err(|error| {
                            format!(
                                "activate saved chunk for final write ({},{}): {error}",
                                chunk.x, chunk.z
                            )
                        })?;
                }
                if !dimension.resident().level().is_loaded(position) {
                    dimension
                        .load_chunk_from_region(
                            chunk,
                            Limits::saved(),
                            game_time,
                            |name| resolve_block_tick(&self.resources, name),
                            resolve_fluid_tick,
                        )
                        .map_err(|error| {
                            format!(
                                "load saved chunk for final write ({},{}): {error}",
                                chunk.x, chunk.z
                            )
                        })?;
                }
                if dimension
                    .resident_mut()
                    .level_mut()
                    .set_raw(position, write.state)
                    .is_none()
                {
                    return Err(format!(
                        "could not apply final worldgen write at ({},{},{})",
                        position.x, position.y, position.z
                    ));
                }
                block_entity_updates
                    .entry(chunk)
                    .or_default()
                    .push((position, write.block_entity));
            }
            for (chunk, updates) in block_entity_updates {
                dimension
                    .update_block_entities(chunk, updates)
                    .map_err(|error| {
                        format!(
                            "apply generated block entities for ({},{}): {error}",
                            chunk.x, chunk.z
                        )
                    })?;
            }
            runtime.take_block_changes()
        };
        self.publish_block_changes(changes)
    }

    fn advance_chunk_generation(
        &self,
        generation: &ChunkGeneration,
        centers: &[ChunkPos],
        radius: i32,
    ) -> Result<Vec<(ChunkPos, (Vec<u8>, horizon_world::chunk::ChunkData))>, String> {
        let positions = generation.saved_snapshot_positions(centers, radius);
        let snapshots = self.load_saved_chunk_snapshots(positions)?;
        let cached_packets = self
            .chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .keys()
            .copied()
            .collect::<HashSet<_>>();
        let (ready, final_writes) =
            generation.advance(centers, radius, snapshots, &cached_packets)?;
        self.apply_saved_final_writes(final_writes)?;
        Ok(ready)
    }

    fn prepare_spawn_chunks(&mut self, center: ChunkPos) -> Result<(), String> {
        let generation = self
            .chunk_generation
            .as_ref()
            .ok_or_else(|| "server chunk-generation worker is unavailable".to_owned())?;
        let expected = square_chunks(center, CHUNK_RADIUS);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            for (position, (packet, chunk_data)) in
                self.advance_chunk_generation(generation, &[center], CHUNK_RADIUS)?
            {
                self.install_chunk(position, packet, chunk_data)?;
            }
            let cache = self
                .chunk_packet_cache
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if expected.iter().all(|position| cache.contains_key(position)) {
                self.chunk_packets = region_positions(center)
                    .iter()
                    .map(|position| {
                        cache
                            .get(position)
                            .cloned()
                            .expect("all initial spawn chunks were prepared")
                    })
                    .collect();
                break;
            }
            drop(cache);
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out preparing the initial 3×3 spawn chunks around ({},{})",
                    center.x, center.z
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        save_runtime_dirty_chunks(&mut runtime, &self.resources)?;
        Ok(())
    }

    fn poll_chunk_generation(&self) -> Result<(), String> {
        let Some(generation) = &self.chunk_generation else {
            return Ok(());
        };
        let centers = self
            .player_chunks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .copied()
            .collect::<Vec<_>>();
        if std::env::var_os("BORIZON_CHUNK_DEBUG").is_some() {
            static POLLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if POLLS.fetch_add(1, Ordering::Relaxed) % 100 == 0 {
                eprintln!("chunk pipeline: {}", generation.debug_summary());
            }
        }
        for (position, (packet, chunk_data)) in
            self.advance_chunk_generation(generation, &centers, self.view_distance)?
        {
            // A worker may finish a job after the last player moved away.
            // Like the reference scheduler, do not make that stale result
            // resident or keep its packet in the view cache.
            if !centers.is_empty()
                && !centers
                    .iter()
                    .any(|center| is_tracked(*center, self.view_distance, position))
            {
                continue;
            }
            self.install_chunk(position, packet, chunk_data)?;
        }
        Ok(())
    }

    fn prune_chunk_packet_cache(&self) {
        let centers = self
            .player_chunks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .copied()
            .collect::<Vec<_>>();
        self.chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|position, _| {
                centers
                    .iter()
                    .any(|center| is_tracked(*center, self.view_distance, *position))
            });
    }

    #[cfg(test)]
    fn prepare_chunk(&self, position: ChunkPos) -> Result<(), String> {
        self.request_chunk(position)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.poll_chunk_generation()?;
            if self
                .chunk_packet_cache
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&position)
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out generating PLAY chunk ({},{})",
                    position.x, position.z
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn install_chunk(
        &self,
        position: ChunkPos,
        mut packet: Vec<u8>,
        chunk_data: horizon_world::chunk::ChunkData,
    ) -> Result<(), String> {
        if self
            .chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(&position)
        {
            return Ok(());
        }
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let game_time = runtime.game_time();
        let level = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .resident()
            .level();
        let min_y = level.min_y();
        let height = level.max_y() - min_y;
        let probe = BlockPos::new(position.x * 16, min_y, position.z * 16);
        let already_resident = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .resident()
            .level()
            .is_loaded(probe);
        let dimension = runtime
            .dimension_mut("minecraft:overworld")
            .expect("the Play Overworld is registered");
        if already_resident {
            // A chunk can already be resident as a worldgen support chunk even
            // when it has not yet been sent to this player. Snapshot current
            // block/tick state without sweeping every dirty region to disk.
            let mut snapshot = dimension
                .active_chunk_data(position)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "resident streamed chunk ({},{}) has no active saved data",
                        position.x, position.z
                    )
                })?;
            dimension
                .resident_mut()
                .save_chunk_data(
                    &mut snapshot,
                    game_time,
                    |id| block_tick_name(&self.resources, id),
                    fluid_tick_name,
                )
                .map_err(|error| format!("snapshot resident streamed chunk: {error}"))?;
            play_chunk::overlay_saved_chunk_data(
                &mut packet,
                &snapshot,
                min_y,
                height,
                &self.resources,
            )?;
        } else {
            let loaded = dimension
                .load_chunk_from_region(
                    position,
                    Limits::saved(),
                    game_time,
                    |name| resolve_block_tick(&self.resources, name),
                    resolve_fluid_tick,
                )
                .map_err(|error| {
                    format!(
                        "load persisted streamed chunk ({},{}): {error}",
                        position.x, position.z
                    )
                })?;
            if loaded {
                let saved = dimension
                    .active_chunk_data(position)
                    .expect("loaded PLAY chunk retains its saved NBT");
                play_chunk::overlay_saved_chunk_data(
                    &mut packet,
                    saved,
                    min_y,
                    height,
                    &self.resources,
                )?;
            } else {
                dimension
                    .insert_generated_chunk(
                        chunk_data,
                        game_time,
                        |name| resolve_block_tick(&self.resources, name),
                        resolve_fluid_tick,
                    )
                    .map_err(|error| {
                        format!(
                            "install streamed PLAY chunk ({},{}): {error}",
                            position.x, position.z
                        )
                    })?;
            }
        }
        drop(runtime);
        self.chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(position, packet);
        Ok(())
    }

    fn patch_cached_block_state(
        &self,
        pos: BlockPos,
        state: horizon_world::registry::BlockStateId,
    ) -> Result<(), String> {
        let (min_y, height) = {
            let runtime = self
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let level = runtime
                .dimension("minecraft:overworld")
                .expect("the Play Overworld is registered")
                .resident()
                .level();
            let min_y = level.min_y();
            (min_y, level.max_y() - min_y)
        };
        let chunk = pos.chunk();
        let mut cache = self
            .chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(packet) = cache.get_mut(&chunk) else {
            return Ok(());
        };
        play_chunk::patch_cached_block_state(
            packet,
            pos,
            state,
            min_y,
            height,
            &self.resources.behaviours,
        )
    }

    fn publish_block_changes(
        &self,
        changes: Vec<(String, BlockPos, horizon_world::registry::BlockStateId)>,
    ) -> Result<(), String> {
        let mut log = self
            .block_updates
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (dimension, pos, state) in changes {
            if dimension == "minecraft:overworld" {
                self.patch_cached_block_state(pos, state)?;
            }
            log.append(dimension, [pos.x, pos.y, pos.z], state.0 as i32)?;
        }
        Ok(())
    }

    fn block_updates_since(&self, cursor: u64) -> Result<(Vec<WorldBlockUpdate>, u64), String> {
        self.block_updates
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .since(cursor)
    }

    fn latest_block_update(&self) -> u64 {
        self.block_updates
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .latest_sequence()
    }

    fn publish_level_events(&self, events: Vec<(String, LevelEvent)>) -> Result<(), String> {
        let mut log = self
            .level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (dimension, event) in events {
            let event = match event {
                LevelEvent::LevelEvent { id, pos, data } => PublishedLevelEvent::Level {
                    pos: [pos.x, pos.y, pos.z],
                    id,
                    data,
                },
                LevelEvent::Sound {
                    pos,
                    sound,
                    volume,
                    pitch,
                } => PublishedLevelEvent::Sound {
                    pos: [pos.x, pos.y, pos.z],
                    sound: sound.to_string(),
                    volume,
                    pitch,
                },
                _ => continue,
            };
            log.append(dimension, event)?;
        }
        Ok(())
    }

    fn publish_crack_progress(
        &self,
        entity_id: i32,
        pos: [i32; 3],
        progress: i32,
    ) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::Crack {
                    entity_id,
                    pos,
                    progress,
                },
            )
    }

    fn publish_player_sound(
        &self,
        position: [f64; 3],
        sound: crate::resources::SoundEventRef,
        volume: f32,
        pitch: f32,
        source: i32,
    ) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::PlayerSound {
                    position,
                    sound,
                    volume,
                    pitch,
                    source,
                },
            )
    }

    fn publish_item_particle(
        &self,
        position: [f64; 3],
        velocity: [f32; 3],
        stack: Stack,
    ) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::ItemParticle {
                    position,
                    velocity,
                    stack,
                },
            )
    }

    fn publish_entity_status(
        &self,
        entity_id: i32,
        position: [f64; 3],
        event: i8,
    ) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::EntityStatus {
                    entity_id,
                    position,
                    event,
                },
            )
    }

    /// Mob hurt/death/ambient sound (`entity.<kind>.<event>`), hostile or
    /// neutral source by definition. Unknown sound names are skipped.
    fn publish_mob_sound(&self, kind: &str, position: [f64; 3], event: &str) -> Result<(), String> {
        let Some((_, name)) = kind.split_once(':') else {
            return Ok(());
        };
        let Some(id) = self
            .resources
            .builtin_registries
            .get("minecraft:sound_event")
            .and_then(|ids| ids.id(&format!("minecraft:entity.{name}.{event}")))
        else {
            return Ok(());
        };
        let hostile =
            crate::mob_entity::definition(kind).is_some_and(|definition| definition.hostile);
        self.publish_player_sound(
            position,
            crate::resources::SoundEventRef::Registry(id),
            1.0,
            1.0,
            if hostile { 5 } else { 6 },
        )
    }

    /// One named sound event at a position (explosions and other
    /// non-mob sources). Unknown sound names are skipped.
    fn publish_named_sound(
        &self,
        position: [f64; 3],
        sound: &str,
        volume: f32,
        pitch: f32,
    ) -> Result<(), String> {
        let Some(id) = self
            .resources
            .builtin_registries
            .get("minecraft:sound_event")
            .and_then(|ids| ids.id(sound))
        else {
            return Ok(());
        };
        self.publish_player_sound(
            position,
            crate::resources::SoundEventRef::Registry(id),
            volume,
            pitch,
            4,
        )
    }

    fn publish_game_event(&self, event: u8, param: f32) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::GameEvent { event, param },
            )
    }

    fn publish_take_item(
        &self,
        item_id: i32,
        collector_id: i32,
        amount: i32,
        position: [f64; 3],
    ) -> Result<(), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(
                "minecraft:overworld".into(),
                PublishedLevelEvent::TakeItem {
                    item_id,
                    collector_id,
                    amount,
                    position,
                },
            )
    }

    fn level_events_since(&self, cursor: u64) -> Result<(Vec<WorldLevelEvent>, u64), String> {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .since(cursor)
    }

    fn latest_level_event_sequence(&self) -> u64 {
        self.level_events
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .latest_sequence()
    }

    fn update_client_chunk_view(
        &self,
        writer: &mut horizon_protocol::connection::ConnWriter,
        player: &mut PlayerSession,
        center: ChunkPos,
    ) -> Result<(), String> {
        if center == player.chunk_center {
            return Ok(());
        }
        writer
            .send(
                &play::Clientbound::SetChunkCacheCenter(play::SetChunkCacheCenter {
                    x: center.x,
                    z: center.z,
                })
                .encode(),
            )
            .map_err(|error| format!("update client chunk cache center: {error}"))?;

        let desired = tracked_chunks(center, player.view_distance);
        let mut forgotten = player
            .sent_chunks
            .difference(&desired)
            .copied()
            .collect::<Vec<_>>();
        forgotten.sort_by_key(|chunk| (chunk.z, chunk.x));
        for chunk in forgotten {
            writer
                .send(
                    &play::Clientbound::ForgetLevelChunk(play::ForgetLevelChunk {
                        pos: [chunk.x, chunk.z],
                    })
                    .encode(),
                )
                .map_err(|error| {
                    format!("forget client chunk ({},{}): {error}", chunk.x, chunk.z)
                })?;
        }

        player.sent_chunks.retain(|chunk| desired.contains(chunk));
        requeue_chunks(player, center);
        player.chunk_center = center;
        Ok(())
    }

    fn stream_chunks(
        &self,
        writer: &mut horizon_protocol::connection::ConnWriter,
        player: &mut PlayerSession,
    ) -> Result<(), String> {
        self.poll_chunk_generation()?;
        self.prune_chunk_packet_cache();
        let request_positions = player
            .chunk_queue
            .iter()
            .filter(|chunk| !player.sent_chunks.contains(chunk))
            .take(MAX_CHUNK_BATCH)
            .copied()
            .collect::<Vec<_>>();
        for position in request_positions {
            self.request_chunk(position)?;
        }

        if player.unacknowledged_batches >= player.max_unacknowledged_batches {
            return Ok(());
        }
        player.batch_quota =
            (player.batch_quota + player.chunks_per_tick).min(player.chunks_per_tick.max(1.0));
        let limit = (player.batch_quota.floor() as usize).min(MAX_CHUNK_BATCH);
        if limit == 0 {
            return Ok(());
        }
        let cache = self
            .chunk_packet_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let ready = player
            .chunk_queue
            .iter()
            .filter(|chunk| !player.sent_chunks.contains(chunk) && cache.contains_key(chunk))
            .take(limit)
            .copied()
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return Ok(());
        }
        let packets = ready
            .iter()
            .map(|chunk| {
                cache
                    .get(chunk)
                    .expect("ready chunk packet is cached")
                    .clone()
            })
            .collect::<Vec<_>>();
        drop(cache);
        for chunk in &ready {
            self.ensure_entity_chunk_loaded(*chunk)?;
        }
        writer
            .send(&play::Clientbound::ChunkBatchStart(horizon_protocol::packets::Empty).encode())
            .map_err(|error| format!("start streamed chunk batch: {error}"))?;
        for (chunk, packet) in ready.iter().zip(&packets) {
            writer.send(packet).map_err(|error| {
                format!("send streamed chunk ({},{}): {error}", chunk.x, chunk.z)
            })?;
        }
        writer
            .send(
                &play::Clientbound::ChunkBatchFinished(play::ChunkBatchFinished {
                    size: ready.len() as i32,
                })
                .encode(),
            )
            .map_err(|error| format!("finish streamed chunk batch: {error}"))?;
        let ready_set = ready.iter().copied().collect::<HashSet<_>>();
        player
            .chunk_queue
            .retain(|chunk| !ready_set.contains(chunk));
        player.sent_chunks.extend(ready.iter().copied());
        player.batch_quota -= ready.len() as f32;
        player.unacknowledged_batches += 1;
        Ok(())
    }
}

#[cfg(test)]
fn player_box(position: [f64; 3], half_width: f64, height: f64) -> Aabb {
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

#[cfg(test)]
fn resolve_movement_with_shapes<E>(
    from: [f64; 3],
    requested: [f64; 3],
    on_ground: bool,
    collect: impl FnMut(Aabb) -> Result<Vec<VoxelShape>, E>,
) -> Result<([f64; 3], bool), E> {
    let movement = Vec3::new(
        requested[0] - from[0],
        requested[1] - from[1],
        requested[2] - from[2],
    );
    let resolved = try_resolve_step_movement(
        movement,
        player_box(from, 0.3, 1.8),
        0.6,
        on_ground,
        collect,
    )?;
    Ok((
        [
            from[0] + resolved.x,
            from[1] + resolved.y,
            from[2] + resolved.z,
        ],
        movement.y < 0.0 && resolved.y != movement.y,
    ))
}

fn find_spawn(
    region: &[ProtoChunk; CHUNK_COUNT],
    resources: &ServerResources,
) -> Result<[f64; 3], String> {
    let air = resources
        .registry
        .default_state("minecraft:air")
        .ok_or("block registry is missing minecraft:air")?;
    let mut dry = Vec::new();
    let mut water_surface = Vec::new();
    for chunk in region {
        let chunk_pos = chunk.position();
        for z in 0..16 {
            for x in 0..16 {
                let y = chunk.surface_height(x, z) - 1;
                if !(-63..318).contains(&y) {
                    continue;
                }
                let floor = chunk.block(x, y, z);
                if chunk.block(x, y + 1, z) != air || chunk.block(x, y + 2, z) != air {
                    continue;
                }
                let location = [
                    f64::from(chunk_pos.x * 16 + x) + 0.5,
                    f64::from(y + 1),
                    f64::from(chunk_pos.z * 16 + z) + 0.5,
                ];
                if resources.behaviours.facts(floor).flags & state_flags::FULL_COLLISION != 0
                    && resources.behaviours.facts(floor).fluid
                        == horizon_world::fluid::FluidState::EMPTY
                {
                    let distance = location[0].powi(2) + location[2].powi(2);
                    dry.push((distance, location));
                } else if chunk.block_name(x, y, z) == "minecraft:water" {
                    let distance = location[0].powi(2) + location[2].powi(2);
                    water_surface.push((distance, location));
                }
            }
        }
    }
    dry.sort_by(|a, b| a.0.total_cmp(&b.0));
    water_surface.sort_by(|a, b| a.0.total_cmp(&b.0));
    dry.first()
        .or_else(|| water_surface.first())
        .map(|(_, pos)| *pos)
        .ok_or_else(|| "spawn 3×3 has no exposed full-collision ground or water surface".into())
}

fn chunk_center(position: [f64; 3]) -> ChunkPos {
    ChunkPos::new(
        (position[0].floor() as i32).div_euclid(16),
        (position[2].floor() as i32).div_euclid(16),
    )
}

fn chunks_in_view(center: ChunkPos) -> HashSet<ChunkPos> {
    let mut chunks = HashSet::with_capacity(CHUNK_COUNT);
    for z in center.z - CHUNK_RADIUS..=center.z + CHUNK_RADIUS {
        for x in center.x - CHUNK_RADIUS..=center.x + CHUNK_RADIUS {
            chunks.insert(ChunkPos::new(x, z));
        }
    }
    chunks
}

fn tracked_chunks(center: ChunkPos, radius: i32) -> HashSet<ChunkPos> {
    // Vanilla's chunk map tracks a square centered on the player. Keep this
    // in sync with SetChunkCacheRadius; a circular filter silently leaves the
    // client without the corner chunks it was told to expect.
    let radius = radius.max(2);
    let mut chunks = HashSet::new();
    for z in center.z - radius..=center.z + radius {
        for x in center.x - radius..=center.x + radius {
            chunks.insert(ChunkPos::new(x, z));
        }
    }
    chunks
}

fn requeue_chunks(player: &mut PlayerSession, center: ChunkPos) {
    player.chunk_queue.retain(|chunk| {
        is_tracked(center, player.view_distance, *chunk) && !player.sent_chunks.contains(chunk)
    });
    let queued = player.chunk_queue.iter().copied().collect::<HashSet<_>>();
    let radius = player.view_distance.max(2);
    let mut added = Vec::new();
    for z in center.z - radius..=center.z + radius {
        for x in center.x - radius..=center.x + radius {
            let chunk = ChunkPos::new(x, z);
            if !player.sent_chunks.contains(&chunk) && !queued.contains(&chunk) {
                added.push(chunk);
            }
        }
    }
    let vanilla_order =
        horizon_world::worldgen::decoration_order::vanilla_order((center.x, center.z), radius);
    let rank: HashMap<_, _> = vanilla_order
        .into_iter()
        .enumerate()
        .map(|(rank, position)| (position, rank))
        .collect();
    added.sort_by_key(|chunk| {
        let dx = i64::from(chunk.x - center.x);
        let dz = i64::from(chunk.z - center.z);
        (
            rank.get(&(chunk.x, chunk.z)).copied().unwrap_or(usize::MAX),
            dx * dx + dz * dz,
            chunk.z,
            chunk.x,
        )
    });
    player.chunk_queue.extend(added);
}

fn is_tracked(center: ChunkPos, radius: i32, chunk: ChunkPos) -> bool {
    let radius = radius.max(2);
    (i64::from(chunk.x) - i64::from(center.x)).abs() <= i64::from(radius)
        && (i64::from(chunk.z) - i64::from(center.z)).abs() <= i64::from(radius)
}

fn centers_distance_key(centers: &[ChunkPos], position: ChunkPos) -> i128 {
    centers
        .iter()
        .map(|center| {
            let dx = i128::from(position.x) - i128::from(center.x);
            let dz = i128::from(position.z) - i128::from(center.z);
            dx * dx + dz * dz
        })
        .min()
        .unwrap_or(i128::MAX)
}

#[derive(Clone, Debug)]
struct PlayerSession {
    entity_id: i32,
    uuid: u128,
    name: String,
    position: [f64; 3],
    chunk_center: ChunkPos,
    sent_chunks: HashSet<ChunkPos>,
    view_distance: i32,
    chunk_queue: VecDeque<ChunkPos>,
    chunks_per_tick: f32,
    batch_quota: f32,
    unacknowledged_batches: usize,
    max_unacknowledged_batches: usize,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
    client_is_floating: bool,
    above_ground_ticks: u32,
    fall_distance: f64,
    last_teleport_id: i32,
    awaiting_teleport: Option<(i32, [f64; 3])>,
    loaded: bool,
    position_packet_this_tick: bool,
    moved_horizontally_this_tick: bool,
    game_mode: i32,
    selected_slot: i16,
    inventory: PlayerInventory,
    open_chest: Option<OpenChestMenu>,
    crafting_table: Option<OpenCraftingTable>,
    merchant: Option<OpenMerchant>,
    health: f32,
    health_state: Option<crate::survival::PlayerHealth>,
    last_player_attacker: Option<(String, u64)>,
    death_announced: bool,
    food: horizon_world::food::FoodData,
    item_use: Option<FoodUseState>,
    active_effects: HashMap<i32, ActiveStatusEffect>,
    last_health_sync: Option<(f32, i32, f32)>,
    experience_progress: f32,
    experience_level: i32,
    experience_total: i32,
    player_random: LegacyRandom,
    respawn_point: Option<crate::player_data::RespawnPoint>,
    recipe_book_settings: [(bool, bool); 4],
    known_recipes: BTreeSet<String>,
    recipes_to_display: BTreeSet<String>,
    advancements_done: std::collections::HashMap<String, Vec<String>>,
    experience_pickup_delay: u8,
    input_flags: u8,
    sprinting: bool,
    swimming: bool,
    pose: PlayerPose,
    fire_ticks: i32,
    air: i32,
    frozen_ticks: i32,
    was_eye_in_water: bool,
    was_in_water: bool,
    server_tick: u64,
    last_attack_tick: Option<u64>,
    digging: Option<DiggingState>,
    delayed_dig: Option<DiggingState>,
    dig_clock: Option<([i32; 3], u64)>,
    world_update_cursor: u64,
    level_event_cursor: u64,
    known_item_entities: HashMap<i32, DroppedItem>,
    known_experience_orbs: HashMap<i32, ExperienceOrb>,
    known_mob_entities: HashMap<i32, MobEntity>,
    known_projectile_entities: HashMap<i32, ProjectileEntity>,
    /// entity_id → last-seen snapshot for other players; used to send diffs.
    known_players: HashMap<i32, BroadcastedPlayer>,
    /// Last scoreboard/team state this session was sent (display diff).
    known_objectives: HashSet<String>,
    known_scores: HashMap<(String, String), i32>,
    known_display: HashMap<i32, String>,
    known_teams: HashMap<String, TeamState>,
    known_border: Option<WorldBorderState>,
    /// Mob entity ID this player is riding, if any.
    riding: Option<i32>,
    known_passengers: HashMap<i32, Vec<i32>>,
    known_bossbars: HashMap<String, BossBarState>,
    sleeping: bool,
    sent_sleeping_pose: bool,
    last_sent_clock: Option<(i64, u64)>,
}

#[derive(Clone, Copy, Debug)]
struct OpenChestMenu {
    container: i32,
    positions: [BlockPos; 2],
    part_count: usize,
    state_id: i32,
}

#[derive(Clone, Debug)]
struct OpenMerchant {
    container: i32,
    villager_id: i32,
    costs: [Option<Stack>; 2],
    selected: Option<usize>,
    state_id: i32,
}

#[derive(Clone, Debug)]
struct OpenCraftingTable {
    container: i32,
    position: BlockPos,
    grid: [Option<Stack>; 9],
    state_id: i32,
    quick_craft: crate::inventory::QuickCraftState,
}

#[derive(Clone, Debug)]
struct FoodUseState {
    item_id: i32,
    hand: i32,
    started_at: u64,
    food: crate::resources::ConsumableItem,
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveStatusEffect {
    id: i32,
    name: String,
    duration: i32,
    amplifier: i32,
    ambient: bool,
    show_particles: bool,
    show_icon: bool,
    hidden: Option<Box<ActiveStatusEffect>>,
}

fn restore_status_effect(
    saved: &crate::player_data::SavedStatusEffect,
    resources: &ServerResources,
    inherited_id: Option<i32>,
) -> Option<ActiveStatusEffect> {
    let id = if saved.name.is_empty() {
        inherited_id?
    } else {
        resources.mob_effect_ids.id(&saved.name)?
    };
    Some(ActiveStatusEffect {
        id,
        name: resources.mob_effect_name(id)?.to_owned(),
        duration: saved.duration,
        amplifier: saved.amplifier,
        ambient: saved.ambient,
        show_particles: saved.show_particles,
        show_icon: saved.show_icon,
        hidden: saved
            .hidden
            .as_deref()
            .and_then(|hidden| restore_status_effect(hidden, resources, Some(id)))
            .map(Box::new),
    })
}

fn persist_status_effect(effect: &ActiveStatusEffect) -> crate::player_data::SavedStatusEffect {
    crate::player_data::SavedStatusEffect {
        name: effect.name.clone(),
        duration: effect.duration,
        amplifier: effect.amplifier,
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
        hidden: effect
            .hidden
            .as_deref()
            .map(persist_hidden_status_effect)
            .map(Box::new),
    }
}

fn persist_hidden_status_effect(
    effect: &ActiveStatusEffect,
) -> crate::player_data::SavedStatusEffect {
    crate::player_data::SavedStatusEffect {
        name: String::new(),
        duration: effect.duration,
        amplifier: effect.amplifier,
        ambient: effect.ambient,
        show_particles: effect.show_particles,
        show_icon: effect.show_icon,
        hidden: effect
            .hidden
            .as_deref()
            .map(persist_hidden_status_effect)
            .map(Box::new),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DiggingState {
    pos: [i32; 3],
    started_at: u64,
    per_tick: f32,
    progress: f32,
    last_stage: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PlayerPose {
    #[default]
    Standing,
    Crouching,
    Swimming,
    Sleeping,
}

impl PlayerPose {
    fn network_id(self) -> i32 {
        match self {
            Self::Standing => 0,
            Self::Sleeping => 2,
            Self::Swimming => 3,
            Self::Crouching => 5,
        }
    }

    fn collision_height(self) -> f64 {
        match self {
            Self::Standing => 1.8,
            Self::Crouching => 1.5,
            Self::Swimming | Self::Sleeping => 0.6,
        }
    }
}

impl PlayerSession {
    fn eye_height(&self) -> f64 {
        f64::from(match self.pose {
            PlayerPose::Standing => 1.62_f32,
            PlayerPose::Crouching => 1.27_f32,
            PlayerPose::Swimming | PlayerPose::Sleeping => 0.4_f32,
        })
    }
    fn collision_height(&self) -> f64 {
        self.pose.collision_height()
    }
    fn shared_entity_flags(&self) -> i8 {
        i8::from(self.fire_ticks > 0)
            | (i8::from(self.input_flags & 0x20 != 0) << 1)
            | (i8::from(self.sprinting) << 3)
    }
    fn update_pose_after_movement(&mut self, world: &PreparedPlayWorld) {
        let crouching = self.input_flags & 0x20 != 0;
        let desired = if self.swimming {
            PlayerPose::Swimming
        } else if crouching {
            PlayerPose::Crouching
        } else {
            PlayerPose::Standing
        };
        let descending = self.input_flags & 0x20 != 0;
        let feet_are_leather_boots = self
            .inventory
            .feet_are_leather_boots(&world.resources.item_ids);
        let fits = |pose: PlayerPose| {
            world.player_pose_fits(
                self.entity_id,
                self.position,
                pose.collision_height(),
                descending,
                feet_are_leather_boots,
            )
        };
        if desired == self.pose && fits(self.pose) {
            return;
        }
        if !fits(PlayerPose::Swimming) {
            return;
        }
        if self.game_mode == 3 || fits(desired) {
            self.pose = desired;
        } else if fits(PlayerPose::Crouching) {
            self.pose = PlayerPose::Crouching;
        } else {
            self.pose = PlayerPose::Swimming;
        }
    }
    fn death_drop_position(&self) -> [f64; 3] {
        [
            self.position[0],
            self.position[1] + self.eye_height() - f64::from(0.3_f32),
            self.position[2],
        ]
    }
    fn experience_orb_attraction_position(&self) -> [f64; 3] {
        [
            self.position[0],
            self.position[1] + self.eye_height() / 2.0,
            self.position[2],
        ]
    }
    fn new(spawn: [f64; 3], teleport_id: i32, entity_id: i32) -> Self {
        let chunk_center = chunk_center(spawn);
        let mut player = Self {
            entity_id,
            uuid: 0,
            name: "Player".into(),
            position: spawn,
            chunk_center,
            sent_chunks: chunks_in_view(chunk_center),
            view_distance: DEFAULT_VIEW_DISTANCE,
            chunk_queue: VecDeque::new(),
            chunks_per_tick: CHUNKS_PER_TICK,
            batch_quota: 0.0,
            unacknowledged_batches: 1,
            max_unacknowledged_batches: 1,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: false,
            client_is_floating: false,
            above_ground_ticks: 0,
            fall_distance: 0.0,
            last_teleport_id: teleport_id,
            awaiting_teleport: Some((teleport_id, spawn)),
            loaded: false,
            position_packet_this_tick: false,
            moved_horizontally_this_tick: false,
            game_mode: 0,
            selected_slot: 0,
            inventory: PlayerInventory::default(),
            open_chest: None,
            crafting_table: None,
            merchant: None,
            health: 20.0,
            health_state: None,
            last_player_attacker: None,
            death_announced: false,
            food: horizon_world::food::FoodData::default(),
            item_use: None,
            active_effects: HashMap::new(),
            last_health_sync: None,
            experience_progress: 0.0,
            experience_level: 0,
            experience_total: 0,
            player_random: LegacyRandom::new(i64::from(entity_id)),
            respawn_point: None,
            recipe_book_settings: [(false, false); 4],
            known_recipes: BTreeSet::new(),
            advancements_done: std::collections::HashMap::new(),
            recipes_to_display: BTreeSet::new(),
            experience_pickup_delay: 0,
            input_flags: 0,
            sprinting: false,
            swimming: false,
            pose: PlayerPose::Standing,
            fire_ticks: 0,
            air: 300,
            frozen_ticks: 0,
            was_eye_in_water: false,
            was_in_water: false,
            server_tick: 0,
            last_attack_tick: None,
            digging: None,
            delayed_dig: None,
            dig_clock: None,
            world_update_cursor: 0,
            level_event_cursor: 0,
            known_item_entities: HashMap::new(),
            known_experience_orbs: HashMap::new(),
            known_mob_entities: HashMap::new(),
            known_projectile_entities: HashMap::new(),
            known_players: HashMap::new(),
            known_objectives: HashSet::new(),
            known_scores: HashMap::new(),
            known_display: HashMap::new(),
            known_teams: HashMap::new(),
            known_border: None,
            riding: None,
            known_passengers: HashMap::new(),
            known_bossbars: HashMap::new(),
            sleeping: false,
            sent_sleeping_pose: false,
            last_sent_clock: None,
        };
        // The spawn batch is sent first, but the rest of the announced view
        // must already be queued even if the player remains in this chunk.
        requeue_chunks(&mut player, chunk_center);
        player
    }

    fn accept_teleport(&mut self, packet: &play::AcceptTeleportation) -> Result<(), String> {
        if packet.id != self.last_teleport_id {
            return Ok(());
        }
        let Some((_, assigned_position)) = self.awaiting_teleport.take() else {
            return Err("client confirmed a teleport that is not pending".into());
        };
        if [packet.x, packet.y, packet.z]
            .iter()
            .any(|value| !value.is_finite())
            || !packet.yaw.is_finite()
            || !packet.pitch.is_finite()
        {
            return Err("client sent invalid movement values while confirming teleport".into());
        }
        self.position = assigned_position;
        self.yaw = wrap_degrees(packet.yaw);
        self.pitch = wrap_degrees(packet.pitch);
        Ok(())
    }

    fn update_movement(
        &mut self,
        position: Option<[f64; 3]>,
        rotation: Option<(f32, f32)>,
        flags: u8,
    ) -> Result<(), String> {
        if position.is_some_and(|position| position.iter().any(|value| !value.is_finite())) {
            return Err("client sent invalid movement coordinates".into());
        }
        let (yaw, pitch) = rotation.unwrap_or_default();
        if !yaw.is_finite() || !pitch.is_finite() {
            return Err("client sent invalid movement rotation".into());
        }
        if position.is_some() {
            if self.position_packet_this_tick {
                return Err("client sent more than one position packet in a tick".into());
            }
            self.position_packet_this_tick = true;
        }
        if !self.loaded || self.awaiting_teleport.is_some() {
            return Ok(());
        }
        if let Some(position) = position {
            self.position = clamp_position(position[0], position[1], position[2]);
        }
        if rotation.is_some() {
            self.yaw = wrap_degrees(yaw);
            self.pitch = wrap_degrees(pitch).clamp(-90.0, 90.0);
        }
        self.on_ground = flags & 1 != 0;
        Ok(())
    }

    fn send_correction(
        &mut self,
        writer: &mut horizon_protocol::connection::ConnWriter,
        position: [f64; 3],
    ) -> Result<(), String> {
        let next = self.last_teleport_id.wrapping_add(1);
        self.last_teleport_id = next;
        self.position = position;
        self.awaiting_teleport = Some((next, position));
        writer
            .send(
                &play::Clientbound::PlayerPosition(play::PlayerPosition {
                    teleport: next,
                    position,
                    delta: [0.0; 3],
                    yaw: self.yaw,
                    pitch: self.pitch,
                    relatives: 0,
                })
                .encode(),
            )
            .map_err(|error| format!("send movement correction: {error}"))
    }

    fn end_tick(&mut self) {
        self.position_packet_this_tick = false;
    }

    /// Mirrors the server's `tickFloating`: a player may not remain in open
    /// air without flight permission, levitation, or fall-flying support.
    fn tick_floating(&mut self) -> bool {
        if self.client_is_floating
            && !matches!(self.game_mode, 1 | 3)
            && self
                .health_state
                .as_ref()
                .is_none_or(|health| !health.is_dead())
        {
            self.above_ground_ticks = self.above_ground_ticks.saturating_add(1);
            self.above_ground_ticks > MAX_PLAYER_FLOATING_TICKS
        } else {
            self.client_is_floating = false;
            self.above_ground_ticks = 0;
            false
        }
    }
}

fn clamp_position(x: f64, y: f64, z: f64) -> [f64; 3] {
    [
        x.clamp(-3.0e7, 3.0e7),
        y.clamp(-2.0e7, 2.0e7),
        z.clamp(-3.0e7, 3.0e7),
    ]
}

fn wrap_degrees(degrees: f32) -> f32 {
    let mut wrapped = degrees % 360.0;
    if wrapped >= 180.0 {
        wrapped -= 360.0;
    }
    if wrapped < -180.0 {
        wrapped += 360.0;
    }
    wrapped
}

#[cfg(test)]
fn serve_until_disconnect(
    configured: ConfiguredConnection,
    spawn: [f64; 3],
    entity_id: i32,
    player_name: String,
    world: Option<&PreparedPlayWorld>,
    view_distance: i32,
    _simulation_distance: i32,
    spawn_center: ChunkPos,
) -> Result<(), String> {
    let uuid = configured.profile.uuid;
    serve_until_disconnect_with_player_data(
        configured,
        spawn,
        0.0,
        0.0,
        entity_id,
        player_name,
        uuid,
        0,
        PlayerInventory::default(),
        20.0,
        horizon_world::food::FoodData::default(),
        0,
        300,
        0,
        0.0,
        0.0,
        0,
        0,
        Vec::new(),
        None,
        [(false, false); 4],
        BTreeSet::new(),
        BTreeSet::new(),
        Default::default(),
        None,
        world,
        view_distance,
        spawn_center,
    )
}

fn serve_until_disconnect_with_player_data(
    configured: ConfiguredConnection,
    spawn: [f64; 3],
    yaw: f32,
    pitch: f32,
    entity_id: i32,
    player_name: String,
    player_uuid: u128,
    selected_slot: i16,
    inventory: PlayerInventory,
    health: f32,
    food: horizon_world::food::FoodData,
    fire_ticks: i32,
    air: i32,
    frozen_ticks: i32,
    fall_distance: f64,
    experience_progress: f32,
    experience_level: i32,
    experience_total: i32,
    active_effects: Vec<ActiveStatusEffect>,
    respawn_point: Option<crate::player_data::RespawnPoint>,
    recipe_book_settings: [(bool, bool); 4],
    known_recipes: BTreeSet<String>,
    recipes_to_display: BTreeSet<String>,
    advancements_done: std::collections::HashMap<String, Vec<String>>,
    shutdown: Option<Arc<AtomicBool>>,
    world: Option<&PreparedPlayWorld>,
    view_distance: i32,
    spawn_center: ChunkPos,
) -> Result<(), String> {
    let mut player = PlayerSession::new(spawn, 1, entity_id);
    player.player_random =
        LegacyRandom::new((player_uuid as u64 ^ (player_uuid >> 64) as u64) as i64);
    player.name = player_name;
    player.uuid = player_uuid;
    player.yaw = yaw;
    player.pitch = pitch;
    player.selected_slot = selected_slot.clamp(0, 8);
    player.inventory = inventory;
    player.respawn_point = respawn_point;
    player.recipe_book_settings = recipe_book_settings;
    player.known_recipes = known_recipes;
    player.recipes_to_display = recipes_to_display;
    player.advancements_done = advancements_done;
    player.active_effects = active_effects
        .into_iter()
        .map(|effect| (effect.id, effect))
        .collect();
    player.health = health;
    player.fire_ticks = fire_ticks;
    player.air = air;
    player.frozen_ticks = frozen_ticks.clamp(0, 140);
    player.fall_distance = if fall_distance.is_finite() && fall_distance >= 0.0 {
        fall_distance
    } else {
        0.0
    };
    if let Some(world) = world {
        player.health_state = Some(crate::survival::PlayerHealth::new(
            world.resources.player_attributes.clone(),
            world.resources.player_float_ids,
            health,
        )?);
        player.health = player
            .health_state
            .as_ref()
            .expect("health state was initialized")
            .health();
    }
    player.food = food;
    player.last_health_sync = Some((health, food.food, food.saturation));
    player.experience_progress = experience_progress;
    player.experience_level = experience_level;
    player.experience_total = experience_total;
    player.game_mode = world.map_or(0, |world| world.game_mode.load(Ordering::Relaxed));
    player.view_distance = view_distance;
    player.chunk_center = spawn_center;
    requeue_chunks(&mut player, spawn_center);
    let (reader, mut writer) = configured.connection.split();
    for effect in player.active_effects.values() {
        send_status_effect(&mut writer, player.entity_id, effect)?;
    }
    if player.frozen_ticks != 0 {
        send_player_frozen_ticks(&mut writer, player.entity_id, player.frozen_ticks)?;
    }
    reader
        .set_read_timeout(None)
        .map_err(|error| format!("configure PLAY network reader: {error}"))?;
    let closer = reader
        .closer()
        .map_err(|error| format!("create PLAY network closer: {error}"))?;
    let (incoming, received) = mpsc::sync_channel(NETWORK_CHANNEL_CAPACITY);
    let network_reader = thread::Builder::new()
        .name("borizon-play-reader".into())
        .spawn(move || read_play_packets(reader, incoming))
        .map_err(|error| format!("start PLAY network reader: {error}"))?;
    let result = run_play_session(
        &mut writer,
        received,
        &mut player,
        world,
        shutdown.as_deref(),
    );
    closer.close();
    let _ = network_reader.join();
    if let Some(world) = world {
        if let Some(menu) = player.crafting_table.take() {
            for mut stack in menu.grid.into_iter().flatten() {
                let max_stack = world
                    .resources
                    .item_ids
                    .name(stack.item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64);
                let inserted = player.inventory.insert_stack(&stack, max_stack);
                stack.count -= inserted;
                if stack.count > 0 {
                    world.item_entities.spawn_with_pickup_delay(
                        stack,
                        [
                            player.position[0],
                            player.position[1] + 0.25,
                            player.position[2],
                        ],
                        [0.0; 3],
                        10,
                    )?;
                }
            }
        }
        for mut stack in player.inventory.take_crafting_grid() {
            let max_stack = world
                .resources
                .item_ids
                .name(stack.item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64);
            let inserted = player.inventory.insert_stack(&stack, max_stack);
            stack.count -= inserted;
            if stack.count > 0 {
                world.item_entities.spawn_with_pickup_delay(
                    stack,
                    [
                        player.position[0],
                        player.position[1] + 0.25,
                        player.position[2],
                    ],
                    [0.0; 3],
                    10,
                )?;
            }
        }
        if let Some(stack) = player.inventory.return_carried_to_storage(|item| {
            world
                .resources
                .item_ids
                .name(item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64)
        }) {
            world.item_entities.spawn_with_pickup_delay(
                stack,
                [
                    player.position[0],
                    player.position[1] + 0.25,
                    player.position[2],
                ],
                [0.0; 3],
                10,
            )?;
        }
    }
    let saved = world.map_or(Ok(()), |world| {
        world.save_player_position(player_uuid, &player)
    });
    match (result, saved) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

fn read_play_packets(
    mut reader: horizon_protocol::connection::ConnReader,
    incoming: SyncSender<Result<(i32, Vec<u8>), String>>,
) {
    loop {
        let event = reader.recv().map_err(|error| error.to_string());
        let closed = event.is_err();
        if incoming.send(event).is_err() || closed {
            return;
        }
    }
}

#[derive(Default)]
struct PendingPackets {
    packets: VecDeque<(i32, Vec<u8>)>,
    bytes: usize,
}

impl PendingPackets {
    fn push(&mut self, packet: (i32, Vec<u8>)) -> Result<(), String> {
        let bytes = packet.1.len();
        if self.packets.len() >= INBOX_LIMIT || self.bytes.saturating_add(bytes) > INBOX_BYTES {
            return Err(format!(
                "client exceeded PLAY inbox limit ({} packets, {} bytes)",
                self.packets.len(),
                self.bytes
            ));
        }
        self.bytes += bytes;
        self.packets.push_back(packet);
        Ok(())
    }

    fn pop(&mut self) -> Option<(i32, Vec<u8>)> {
        let packet = self.packets.pop_front()?;
        self.bytes -= packet.1.len();
        Some(packet)
    }
}

fn run_play_session(
    writer: &mut horizon_protocol::connection::ConnWriter,
    received: Receiver<Result<(i32, Vec<u8>), String>>,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
    shutdown: Option<&AtomicBool>,
) -> Result<(), String> {
    const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
    const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(30);

    let mut last_keepalive = Instant::now();
    let mut next_keepalive_id = 1_i64;
    let mut pending_keepalive: Option<(i64, Instant)> = None;
    writer
        .send(&play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode())
        .map_err(|error| format!("send initial player inventory: {error}"))?;
    if let Some(world) = world {
        refresh_recipe_unlocks(writer, player, world, false)?;
    }
    if let Some(world) = world {
        player.world_update_cursor = world.latest_block_update();
        player.level_event_cursor = world.latest_level_event_sequence();
        world.set_experience_orb_target(
            player.entity_id,
            player.position,
            player.experience_orb_attraction_position(),
            player.game_mode != 3
                && player
                    .health_state
                    .as_ref()
                    .is_none_or(|health| !health.is_dead()),
        );
    }
    let mut inbox = PendingPackets::default();
    let mut previous_inventory = player.inventory.clone();
    let mut next_tick = Instant::now() + SERVER_TICK;
    loop {
        if shutdown.is_some_and(|shutdown| shutdown.load(Ordering::Acquire)) {
            return Ok(());
        }
        let now = Instant::now();
        let wait = next_tick.saturating_duration_since(now);
        match received.recv_timeout(wait) {
            Ok(Ok(packet)) => inbox.push(packet)?,
            Ok(Err(error)) => return Err(format!("read PLAY packet: {error}")),
            Err(RecvTimeoutError::Disconnected) => {
                return Err("PLAY network reader stopped unexpectedly".into());
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        maintain_keepalive(
            writer,
            now,
            KEEPALIVE_INTERVAL,
            KEEPALIVE_TIMEOUT,
            &mut last_keepalive,
            &mut pending_keepalive,
            &mut next_keepalive_id,
        )?;
        while now >= next_tick {
            for _ in 0..PACKETS_PER_TICK {
                let Some((id, payload)) = inbox.pop() else {
                    break;
                };
                let packet = play::Serverbound::decode(id, &payload)
                    .map_err(|error| format!("decode PLAY packet: {error}"))?;
                process_play_packet(
                    writer,
                    packet,
                    player,
                    &mut pending_keepalive,
                    &mut last_keepalive,
                    world,
                )?;
            }
            if let Some(world) = world {
                validate_open_menus(writer, player, world)?;
            }
            advance_player_mining(writer, player, world)?;
            apply_pending_player_attacks(writer, player, world)?;
            if let Some(world) = world {
                for message in world.player_broadcast.take_messages(player.entity_id) {
                    writer
                        .send(
                            &play::Clientbound::SystemChat(play::SystemChat {
                                content: horizon_world::nbt::Tag::String(message.as_str().into()),
                                overlay: false,
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("deliver private message: {error}"))?;
                }
            }
            if let Some(world) = world
                && let Some(reason) = world.player_broadcast.take_kick(player.entity_id)
            {
                let reason = horizon_world::nbt::Tag::compound([(
                    "text",
                    horizon_world::nbt::Tag::String(reason.as_str().into()),
                )]);
                writer
                    .send(&play::Clientbound::Disconnect(Disconnect { reason }).encode())
                    .map_err(|error| format!("kick player: {error}"))?;
                return Err("kicked by operator".to_string());
            }
            advance_player_survival(writer, player, world)?;
            if player.tick_floating() {
                let reason = Tag::compound([(
                    "translate",
                    Tag::String("multiplayer.disconnect.flying".into()),
                )]);
                writer
                    .send(&play::Clientbound::Disconnect(Disconnect { reason }).encode())
                    .map_err(|error| format!("disconnect player for floating: {error}"))?;
                return Ok(());
            }
            if let Some(world) = world {
                world.set_experience_orb_target(
                    player.entity_id,
                    player.position,
                    player.experience_orb_attraction_position(),
                    player.game_mode != 3
                        && player
                            .health_state
                            .as_ref()
                            .is_none_or(|health| !health.is_dead()),
                );
                world.stream_chunks(writer, player)?;
                sync_item_entities(writer, player, world)?;
                if player.inventory != previous_inventory {
                    refresh_recipe_unlocks(writer, player, world, false)?;
                    previous_inventory = player.inventory.clone();
                }
                sync_experience_orbs(writer, player, world)?;
                sync_mob_entities(writer, player, world)?;
                sync_projectile_entities(writer, player, world)?;
                sync_other_players(writer, player, world)?;
                sync_scoreboard(writer, player, world)?;
                sync_world_border(writer, player, world)?;
                sync_bossbars(writer, player, world)?;
                sync_time(writer, player, world)?;
                publish_player_state(player, world);
            }
            next_tick += SERVER_TICK;
        }
    }
}

/// Advancement definitions from the data bundle as clientbound entries.
/// Layout is a simple depth/index placement, not vanilla's tree layout.
fn advancement_definitions(
    world: &PreparedPlayWorld,
) -> Vec<horizon_protocol::packets::play::Advancement> {
    let definitions = world.resources.loot.advancements();
    let depth_of = |id: &str| -> usize {
        let mut depth = 0;
        let mut current = id.to_string();
        for _ in 0..16 {
            match definitions
                .iter()
                .find(|(candidate, _)| *candidate == current)
                .and_then(|(_, value)| value["parent"].as_str())
            {
                Some(parent) => {
                    depth += 1;
                    current = parent.to_string();
                }
                None => break,
            }
        }
        depth
    };
    definitions
        .iter()
        .enumerate()
        .map(|(index, (id, value))| {
            let display = value.get("display").map(|display| {
                let text = |field: &str| {
                    let node = &display[field];
                    if let Some(key) = node["translate"].as_str() {
                        Tag::compound([("translate", Tag::String(key.into()))])
                    } else if let Some(plain) = node.as_str() {
                        Tag::compound([("text", Tag::String(plain.into()))])
                    } else {
                        Tag::compound([("text", Tag::String("".into()))])
                    }
                };
                let icon_id = display["icon"]["id"].as_str().unwrap_or("minecraft:stone");
                horizon_protocol::packets::play::AdvancementDisplay {
                    title: text("title"),
                    description: text("description"),
                    icon: horizon_protocol::item::Stack::new(
                        world.resources.item_ids.id(icon_id).unwrap_or(1),
                        1,
                    ),
                    frame: match display["frame"].as_str() {
                        Some("challenge") => 1,
                        Some("goal") => 2,
                        _ => 0,
                    },
                    show_toast: display["show_toast"].as_bool().unwrap_or(true),
                    hidden: display["hidden"].as_bool().unwrap_or(false),
                    background: display["background"].as_str().map(str::to_string),
                }
            });
            let requirements = value["requirements"]
                .as_array()
                .map(|groups| {
                    groups
                        .iter()
                        .map(|group| {
                            group
                                .as_array()
                                .map(|names| {
                                    names
                                        .iter()
                                        .filter_map(|name| name.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default()
                        })
                        .collect()
                })
                .unwrap_or_default();
            horizon_protocol::packets::play::Advancement {
                id: id.clone(),
                parent: value["parent"].as_str().map(str::to_string),
                display,
                requirements,
                telemetry: value["sends_telemetry_event"].as_bool().unwrap_or(false),
                x: depth_of(id) as f32,
                y: index as f32,
            }
        })
        .collect()
}

/// Grant `inventory_changed` advancement criteria whose item condition
/// the inventory now satisfies (plain item ids and id lists; tag and
/// predicate conditions are a later slice).
fn refresh_advancement_triggers(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    inventory: &std::collections::HashMap<String, i32>,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0);
    let mut progress = Vec::new();
    for (id, definition) in world.resources.loot.advancements() {
        let Some(criteria) = definition["criteria"].as_object() else {
            continue;
        };
        let done = player.advancements_done.entry(id.clone()).or_default();
        let mut granted = Vec::new();
        for (name, criterion) in criteria {
            if done.contains(name)
                || criterion["trigger"].as_str() != Some("minecraft:inventory_changed")
            {
                continue;
            }
            let Some(items) = criterion["conditions"]["items"].as_array() else {
                continue;
            };
            let satisfied = items.iter().all(|condition| {
                let wanted: Vec<&str> = match &condition["items"] {
                    serde_json::Value::String(single) => vec![single.as_str()],
                    serde_json::Value::Array(list) => {
                        list.iter().filter_map(|v| v.as_str()).collect()
                    }
                    _ => Vec::new(),
                };
                !wanted.is_empty()
                    && wanted
                        .iter()
                        .any(|item| inventory.get(*item).copied().unwrap_or(0) > 0)
            });
            if satisfied && !items.is_empty() {
                done.push(name.clone());
                granted.push((name.clone(), Some(now)));
            }
        }
        if done.is_empty() {
            player.advancements_done.remove(id);
        }
        if !granted.is_empty() {
            progress.push((id.clone(), granted));
        }
    }
    if progress.is_empty() {
        return Ok(());
    }
    writer
        .send(
            &play::Clientbound::UpdateAdvancements(
                horizon_protocol::packets::play::UpdateAdvancements {
                    reset: false,
                    added: Vec::new(),
                    removed: Vec::new(),
                    progress,
                    show: true,
                },
            )
            .encode(),
        )
        .map_err(|error| format!("send advancement progress: {error}"))
}

fn refresh_recipe_unlocks(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    entered_water: bool,
) -> Result<(), String> {
    let inventory = player.inventory.item_counts(&world.resources.item_ids);
    refresh_advancement_triggers(writer, player, world, &inventory)?;
    let unlocked = crate::crafting::unlock_recipes_from_inventory(
        world.resources.loot.advancements(),
        &inventory,
        player.inventory.occupied_inventory_slots(),
        entered_water,
        &player.known_recipes,
        &world.resources.loot,
    );
    if unlocked.is_empty() {
        return Ok(());
    }
    let additions = unlocked.iter().cloned().collect::<BTreeSet<_>>();
    player.recipes_to_display.extend(additions.iter().cloned());
    player.known_recipes.extend(unlocked);
    let mut entries = crate::crafting::recipe_book_entries(
        world.resources.loot.crafting_recipes(),
        &world.resources.item_ids,
        &world.resources.builtin_registries,
        &additions,
        &additions,
    );
    for entry in &mut entries {
        entry.flags = 3;
    }
    writer
        .send(
            &play::Clientbound::RecipeBookAdd(horizon_protocol::packets::recipes::RecipeBookAdd {
                entries,
                replace: false,
            })
            .encode(),
        )
        .map_err(|error| format!("send newly unlocked crafting recipes: {error}"))
}

fn advance_player_survival(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    advance_food_use(writer, player, world)?;
    advance_status_effects(writer, player, world)?;
    let (natural_regeneration, drowning_damage_enabled) = {
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (
            runtime.game_rules().bool("natural_health_regeneration"),
            runtime.game_rules().bool("drowning_damage"),
        )
    };
    let difficulty = match world.difficulty() {
        0 => horizon_world::food::Difficulty::Peaceful,
        1 => horizon_world::food::Difficulty::Easy,
        2 => horizon_world::food::Difficulty::Normal,
        _ => horizon_world::food::Difficulty::Hard,
    };
    let resistance_amplifier = player_effect_amplifier(player, "minecraft:resistance");
    let was_on_fire = player.fire_ticks > 0;
    let was_frozen_ticks = player.frozen_ticks;
    let (below_world_y, in_wall, environment_contact) = {
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let level = runtime
            .dimension("minecraft:overworld")
            .ok_or("player world has no minecraft:overworld dimension")?
            .resident()
            .level();
        let below_world_y = f64::from(level.min_y()) - 64.0;
        let in_wall = player.game_mode != 3
            && player.position[1] >= below_world_y
            && crate::play_collision::player_is_in_wall(
                level,
                &world.resources,
                player.entity_id,
                player.position,
                player.eye_height(),
            )?;
        let environment_contact = crate::survival::player_environmental_contact(
            &world.resources,
            level,
            player.position,
            player.pose == PlayerPose::Crouching,
            player.eye_height(),
            player.on_ground,
            player.moved_horizontally_this_tick,
        );
        (below_world_y, in_wall, environment_contact)
    };
    if player.game_mode == 3 {
        player.fire_ticks = 0;
    } else {
        if player.fire_ticks > 0 {
            if player.fire_ticks % 20 == 0 && !environment_contact.touching_lava {
                hurt_player_environmentally(player, world, difficulty, "minecraft:on_fire", 1.0)?;
            }
            player.fire_ticks -= 1;
        }
        if environment_contact.touching_water {
            player.fire_ticks = player.fire_ticks.min(0);
        }
        if environment_contact.fire_damage > 0.0 {
            if !environment_contact.touching_water {
                if player.fire_ticks < 0 {
                    player.fire_ticks += 1;
                } else {
                    player.fire_ticks += 1 + player
                        .player_random
                        .next_int_bound(2)
                        .map_err(|error| format!("roll fire ignition duration: {error}"))?;
                }
                if player.fire_ticks >= 0 {
                    let burning_time = player
                        .health_state
                        .as_mut()
                        .map(crate::survival::PlayerHealth::burning_time)
                        .unwrap_or(1.0);
                    player.fire_ticks = player.fire_ticks.max((160.0 * burning_time).ceil() as i32);
                }
            }
            hurt_player_environmentally(
                player,
                world,
                difficulty,
                "minecraft:in_fire",
                environment_contact.fire_damage,
            )?;
        } else if player.fire_ticks <= 0 {
            player.fire_ticks = -20;
        }
        if environment_contact.touching_lava {
            player.fire_ticks = player.fire_ticks.max(300);
            hurt_player_environmentally(player, world, difficulty, "minecraft:lava", 4.0)?;
        }
        if environment_contact.lava_cauldron {
            player.fire_ticks = player.fire_ticks.max(300);
            hurt_player_environmentally(player, world, difficulty, "minecraft:lava", 4.0)?;
        }
        if environment_contact.extinguishes_fire {
            player.fire_ticks = player.fire_ticks.min(0);
        }
        if player.game_mode != 3 {
            let burn_from_stepping_immune = player
                .inventory
                .boots_enchantment_level(world.resources.frost_walker_enchantment_id)
                > 0;
            if environment_contact.cactus {
                hurt_player_environmentally(player, world, difficulty, "minecraft:cactus", 1.0)?;
            }
            if environment_contact.campfire_damage > 0.0 && !burn_from_stepping_immune {
                hurt_player_environmentally(
                    player,
                    world,
                    difficulty,
                    "minecraft:campfire",
                    environment_contact.campfire_damage,
                )?;
            }
            if environment_contact.magma_block_below && !burn_from_stepping_immune {
                hurt_player_environmentally(player, world, difficulty, "minecraft:hot_floor", 1.0)?;
            }
            if environment_contact.sweet_berry_bush {
                hurt_player_environmentally(
                    player,
                    world,
                    difficulty,
                    "minecraft:sweet_berry_bush",
                    1.0,
                )?;
            }
        }
        player.moved_horizontally_this_tick = false;
    }
    let freeze_immune = player.game_mode == 3
        || player
            .inventory
            .has_freeze_immune_armor(&world.resources.item_ids, &world.resources.loot);
    if environment_contact.fire_damage > 0.0
        || environment_contact.touching_lava
        || environment_contact.lava_cauldron
    {
        player.frozen_ticks = 0;
    } else if environment_contact.in_powder_snow && !freeze_immune {
        player.frozen_ticks = player.frozen_ticks.saturating_add(1).min(140);
    } else {
        player.frozen_ticks = player.frozen_ticks.saturating_sub(2).max(0);
    }
    if player.frozen_ticks >= 140 && player.server_tick.is_multiple_of(40) {
        hurt_player_environmentally(player, world, difficulty, "minecraft:freeze", 1.0)?;
    }
    if player.server_tick.is_multiple_of(10) {
        let border = *world
            .world_border
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(amount) = border_damage_amount(&border, player.position) {
            hurt_player_environmentally(
                player,
                world,
                difficulty,
                "minecraft:outside_border",
                amount,
            )?;
        }
    }
    let previous_air = player.air;
    let can_drown = environment_contact.eyes_in_drowning_water
        && player.game_mode != 1
        && player.game_mode != 3
        && player_effect_amplifier(player, "minecraft:water_breathing").is_none();
    if can_drown {
        let respiration = player
            .inventory
            .helmet_enchantment_level(world.resources.respiration_enchantment_id);
        let oxygen_bonus = player
            .health_state
            .as_mut()
            .map(crate::survival::PlayerHealth::oxygen_bonus)
            .unwrap_or(0.0)
            .max(f64::from(respiration));
        let consumes_air =
            oxygen_bonus <= 0.0 || player.player_random.next_double() < 1.0 / (oxygen_bonus + 1.0);
        if consumes_air {
            player.air = player.air.saturating_sub(1);
        }
        if player.air <= -20 {
            player.air = 0;
            if drowning_damage_enabled {
                hurt_player_environmentally(player, world, difficulty, "minecraft:drown", 2.0)?;
            }
        }
    } else {
        player.air = player.air.saturating_add(4).min(300);
    }
    if player.air != previous_air {
        send_player_air_supply(writer, player.entity_id, player.air)?;
    }
    if was_on_fire != (player.fire_ticks > 0) {
        send_player_shared_flags(writer, player.entity_id, player.shared_entity_flags())?;
    }
    if was_frozen_ticks != player.frozen_ticks {
        send_player_frozen_ticks(writer, player.entity_id, player.frozen_ticks)?;
    }
    if player.position[1] < below_world_y
        && player.game_mode != 3
        && let Some(health) = player.health_state.as_mut()
    {
        crate::survival::hurt(
            health,
            &world.resources.damage_sources,
            "minecraft:out_of_world",
            &mut player.food,
            difficulty,
            false,
            player.server_tick,
            0.0,
            resistance_amplifier,
            4.0,
        )?;
        player.health = health.health();
    }
    if in_wall && let Some(health) = player.health_state.as_mut() {
        crate::survival::hurt(
            health,
            &world.resources.damage_sources,
            "minecraft:in_wall",
            &mut player.food,
            difficulty,
            player.game_mode == 1,
            player.server_tick,
            0.0,
            resistance_amplifier,
            1.0,
        )?;
        player.health = health.health();
    }
    if let Some(health) = player.health_state.as_mut() {
        crate::survival::tick_food(
            health,
            &world.resources.damage_sources,
            &mut player.food,
            difficulty,
            natural_regeneration,
            matches!(player.game_mode, 1 | 3),
            resistance_amplifier,
            player.server_tick,
        )?;
        player.health = health.health();
    }

    if player
        .health_state
        .as_ref()
        .is_some_and(crate::survival::PlayerHealth::is_dead)
        && !player.death_announced
    {
        let keep_inventory = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .game_rules()
            .bool("keep_inventory");
        if !keep_inventory && player.game_mode != 3 {
            let reward = crate::experience::death_reward(player.experience_level, false);
            let mut drops = player.inventory.take_death_drops();
            if let Some(menu) = player.crafting_table.take() {
                writer
                    .send(
                        &play::Clientbound::ContainerClose(play::ContainerClose {
                            container: menu.container,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("close crafting table on death: {error}"))?;
                drops.extend(menu.grid.into_iter().flatten());
            }
            let mut random = world
                .loot_random
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            for stack in drops {
                let velocity = player_drop_motion(&mut random, player.yaw, player.pitch);
                world
                    .item_entities
                    .spawn(stack, player.death_drop_position(), velocity)?;
            }
            world
                .experience_orbs
                .spawn_reward(reward, player.position, &mut *random)?;
            player.experience_progress = 0.0;
            player.experience_level = 0;
            player.experience_total = 0;
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| format!("sync inventory after death drops: {error}"))?;
            writer
                .send(
                    &play::Clientbound::SetExperience(play::SetExperience {
                        progress: player.experience_progress,
                        level: player.experience_level,
                        total: player.experience_total,
                    })
                    .encode(),
                )
                .map_err(|error| format!("sync experience after death: {error}"))?;
        } else if player.crafting_table.is_some() {
            close_crafting_table_menu(writer, player, Some(world), true)?;
        }
        use horizon_world::nbt::{JavaString, Tag};
        let death_message_key = player
            .health_state
            .as_ref()
            .expect("dead state has a health owner")
            .death_message()
            .to_owned();
        let mut death_message_arguments = vec![Tag::String(JavaString::from(player.name.as_str()))];
        if death_message_key == "death.attack.player"
            && let Some((attacker, tick)) = &player.last_player_attacker
            && player.server_tick.saturating_sub(*tick) <= 100
        {
            death_message_arguments.push(Tag::String(JavaString::from(attacker.as_str())));
        }
        let message = Tag::Compound(
            [
                (
                    JavaString::from("translate"),
                    Tag::String(JavaString::from(death_message_key.as_str())),
                ),
                (JavaString::from("with"), Tag::List(death_message_arguments)),
            ]
            .into_iter()
            .collect(),
        );
        writer
            .send(
                &play::Clientbound::PlayerCombatKill(play::PlayerCombatKill {
                    id: player.entity_id,
                    message,
                })
                .encode(),
            )
            .map_err(|error| format!("send player death notification: {error}"))?;
        player.death_announced = true;
    }

    let state = (player.health, player.food.food, player.food.saturation);
    if player.last_health_sync != Some(state) {
        writer
            .send(
                &play::Clientbound::SetHealth(play::SetHealth {
                    health: state.0,
                    food: state.1,
                    saturation: state.2,
                })
                .encode(),
            )
            .map_err(|error| format!("sync player health and food: {error}"))?;
        player.last_health_sync = Some(state);
    }
    Ok(())
}

/// Melee attributes of the attacker with held-item modifiers applied:
/// (entity interaction range, attack damage, attack speed).
fn attacker_melee_attributes(
    attacker: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<Option<(f64, f64, f64)>, String> {
    let equipment_modifiers = attacker.inventory.equipped_attribute_modifiers(
        attacker.selected_slot,
        &world.resources.item_ids,
        &world.resources.item_defaults,
    );
    let Some(health) = attacker.health_state.as_mut() else {
        return Ok(None);
    };
    if health.is_dead() {
        return Ok(None);
    }
    health.apply_equipment_modifiers(&equipment_modifiers)?;
    let values = (
        health.attribute_value("minecraft:entity_interaction_range", 3.0),
        health.attribute_value("minecraft:attack_damage", 1.0),
        health.attribute_value("minecraft:attack_speed", 4.0),
    );
    health.clear_equipment_modifiers()?;
    Ok(Some(values))
}

/// Eye-to-box reach check shared by player and mob targets. Measure from
/// the attacker's eye to the nearest point on the target box, matching
/// entity reach checks more closely than comparing feet positions.
fn melee_in_range(
    attacker: &PlayerSession,
    target_position: [f64; 3],
    half_width: f64,
    height: f64,
    attack_range: f64,
) -> bool {
    if !attack_range.is_finite() || attack_range <= 0.0 {
        return false;
    }
    let eye = [
        attacker.position[0],
        attacker.position[1] + 1.62,
        attacker.position[2],
    ];
    let closest = [
        eye[0].clamp(
            target_position[0] - half_width,
            target_position[0] + half_width,
        ),
        eye[1].clamp(target_position[1], target_position[1] + height),
        eye[2].clamp(
            target_position[2] - half_width,
            target_position[2] + half_width,
        ),
    ];
    let distance_squared = (eye[0] - closest[0]).powi(2)
        + (eye[1] - closest[1]).powi(2)
        + (eye[2] - closest[2]).powi(2);
    distance_squared <= attack_range.powi(2)
}

/// Charged melee damage, stamping the attack tick. `Player.attack` scales
/// damage while the attack-strength ticker refills; a partly charged hit
/// remains valid, with the vanilla 20% floor. Two hits in one tick are
/// refused.
fn charged_melee_damage(
    attacker: &mut PlayerSession,
    base_damage: f64,
    attack_speed: f64,
) -> Option<f64> {
    let cooldown_ticks = (20.0 / attack_speed.max(0.1)).ceil() as u64;
    let elapsed_ticks = attacker
        .last_attack_tick
        .map(|last| attacker.server_tick.saturating_sub(last))
        .unwrap_or(cooldown_ticks);
    if elapsed_ticks == 0 {
        return None;
    }
    attacker.last_attack_tick = Some(attacker.server_tick);
    if !base_damage.is_finite() || base_damage <= 0.0 {
        return None;
    }
    let strength = (elapsed_ticks as f64 / cooldown_ticks.max(1) as f64).clamp(0.0, 1.0);
    Some(base_damage * (0.2 + strength * strength * 0.8))
}

/// Accept a melee attack against a connected player (queued for the
/// target's session thread, gated by the `pvp` gamerule) or a server-owned
/// mob (applied to the shared store at once), inside the server-side
/// interaction range either way.
fn process_player_attack(
    attacker: &mut PlayerSession,
    target_id: i32,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    if !attacker.loaded || !matches!(attacker.game_mode, 0 | 2) || attacker.health <= 0.0 {
        return Ok(());
    }
    let player_target = world
        .player_broadcast
        .all()
        .into_iter()
        .find(|target| target.entity_id == target_id);
    if let Some(target) = player_target {
        if target.entity_id == attacker.entity_id || target.game_mode == 3 {
            return Ok(());
        }
        let pvp_enabled = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .game_rules()
            .bool("pvp");
        if !pvp_enabled {
            return Ok(());
        }
        let Some((attack_range, base_damage, attack_speed)) =
            attacker_melee_attributes(attacker, world)?
        else {
            return Ok(());
        };
        // Player's standing hit box is 0.6 × 1.8.
        if !melee_in_range(attacker, target.position, 0.3, 1.8, attack_range) {
            return Ok(());
        }
        let Some(damage) = charged_melee_damage(attacker, base_damage, attack_speed) else {
            return Ok(());
        };
        let dx = target.position[0] - attacker.position[0];
        let dz = target.position[2] - attacker.position[2];
        let source_yaw = (-(dx as f32)).atan2(dz as f32).to_degrees();
        world.player_broadcast.queue_attack(
            target_id,
            PendingPlayerAttack {
                damage: damage as f32,
                source_yaw,
                damage_name: "minecraft:player_attack",
                attacker_name: Some(attacker.name.clone()),
                effect: None,
                knockback: [0.0; 3],
            },
        );
        return Ok(());
    }

    let Some(mob) = world.mob_entities.get(target_id) else {
        return Ok(());
    };
    let Some((attack_range, base_damage, attack_speed)) =
        attacker_melee_attributes(attacker, world)?
    else {
        return Ok(());
    };
    if !melee_in_range(
        attacker,
        mob.position,
        mob.width / 2.0,
        mob.height,
        attack_range,
    ) {
        return Ok(());
    }
    let Some(damage) = charged_melee_damage(attacker, base_damage, attack_speed) else {
        return Ok(());
    };
    let dx = mob.position[0] - attacker.position[0];
    let dz = mob.position[2] - attacker.position[2];
    let horizontal = (dx * dx + dz * dz).sqrt();
    let knockback = if horizontal > 1.0e-6 {
        [dx / horizontal * 0.4, 0.1, dz / horizontal * 0.4]
    } else {
        [0.0, 0.1, 0.0]
    };
    let Some(outcome) = world.mob_entities.hurt(target_id, damage as f32, knockback) else {
        return Ok(());
    };
    // The mob's chunk must be rewritten even if it died before any autosave
    // tracked it, or the saved compound would resurrect it.
    world
        .entity_chunks_to_save
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(entity_chunk(outcome.position));
    // Vanilla entity status: 2 = hurt, 3 = death. Observers (including the
    // attacker) learn health through the metadata sync; a dead mob leaves
    // their view through the stale-entity removal in `sync_mob_entities`.
    world.publish_entity_status(
        target_id,
        outcome.position,
        if outcome.died { 3 } else { 2 },
    )?;
    world.publish_mob_sound(
        &mob.kind,
        outcome.position,
        if outcome.died { "death" } else { "hurt" },
    )?;
    if !outcome.died
        && crate::mob_entity::definition(&mob.kind).is_some_and(|definition| definition.beam)
        && mob.velocity[0].abs() + mob.velocity[2].abs() < 0.01
    {
        // Guardian spikes: a still guardian thorns a melee attacker.
        world.player_broadcast.queue_attack(
            attacker.entity_id,
            PendingPlayerAttack {
                damage: 2.0,
                source_yaw: attacker.yaw,
                damage_name: "minecraft:thorns",
                attacker_name: None,
                effect: None,
                knockback: [0.0; 3],
            },
        );
    }
    if outcome.died {
        spawn_mob_death_loot(world, &mob.kind, outcome.position, mob.width, true)?;
        if mob.kind == "minecraft:ender_dragon"
            && let Some(stack) = item_stack_by_name(world, "minecraft:dragon_egg", 1)
        {
            let _ = world.item_entities.spawn(
                stack,
                [
                    outcome.position[0],
                    outcome.position[1] + 1.0,
                    outcome.position[2],
                ],
                [0.0, 0.2, 0.0],
            );
        }
        if mob.kind == "minecraft:wither"
            && let Some(stack) = item_stack_by_name(world, "minecraft:nether_star", 1)
        {
            let _ = world.item_entities.spawn(
                stack,
                [
                    outcome.position[0],
                    outcome.position[1] + 1.0,
                    outcome.position[2],
                ],
                [0.0, 0.2, 0.0],
            );
        }
    } else if matches!(
        mob.kind.as_str(),
        "minecraft:bee"
            | "minecraft:wolf"
            | "minecraft:piglin"
            | "minecraft:zombified_piglin"
            | "minecraft:goat"
    ) {
        world.mob_entities.set_aggro(target_id);
        if matches!(
            mob.kind.as_str(),
            "minecraft:piglin" | "minecraft:zombified_piglin" | "minecraft:bee" | "minecraft:wolf"
        ) {
            // Group anger: nearby kin join the fight.
            for other in world.mob_entities.all() {
                if other.kind == mob.kind
                    || (matches!(
                        mob.kind.as_str(),
                        "minecraft:piglin" | "minecraft:zombified_piglin"
                    ) && matches!(
                        other.kind.as_str(),
                        "minecraft:piglin" | "minecraft:zombified_piglin"
                    ))
                {
                    // fallthrough to distance check below
                } else {
                    continue;
                }
                if (0..3)
                    .map(|axis| (other.position[axis] - mob.position[axis]).powi(2))
                    .sum::<f64>()
                    <= 256.0
                {
                    world.mob_entities.set_aggro(other.id);
                }
            }
        }
    } else if mob.kind == "minecraft:zombie" && {
        let mut random = world
            .loot_random
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        random.next_double() < 0.1
    } {
        // Zombie reinforcements: a hurt zombie may call another.
        if let Some(definition) = crate::mob_entity::definition("minecraft:zombie") {
            let position = [
                outcome.position[0] + 4.0,
                outcome.position[1],
                outcome.position[2],
            ];
            if world
                .mob_entities
                .spawn(definition, position, mob.yaw, definition.max_health)
                .is_ok()
            {
                world
                    .entity_chunks_to_save
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(entity_chunk(position));
            }
        }
    } else if mob.kind == "minecraft:creaking" {
        // Creaking sheds resin when hurt.
        if let Some(stack) = item_stack_by_name(world, "minecraft:resin_clump", 1) {
            let _ = world.item_entities.spawn(
                stack,
                [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                [0.0, 0.2, 0.0],
            );
        }
    } else if matches!(
        mob.kind.as_str(),
        "minecraft:squid" | "minecraft:glow_squid"
    ) {
        // Ink cloud blinds the attacker briefly.
        world
            .player_broadcast
            .queue_effect(attacker.entity_id, "minecraft:blindness", 100, 0, 0);
        world.publish_named_sound(mob.position, "minecraft:entity.squid.squirt", 1.0, 1.0)?;
    } else if matches!(
        mob.kind.as_str(),
        "minecraft:llama" | "minecraft:trader_llama"
    ) {
        // Llama spit at the attacker.
        let eye = [mob.position[0], mob.position[1] + 1.6, mob.position[2]];
        let dx = attacker.position[0] - eye[0];
        let dy = attacker.position[1] + 1.4 - eye[1];
        let dz = attacker.position[2] - eye[2];
        let length = (dx * dx + dy * dy + dz * dz).sqrt().max(0.001);
        let _ = world.projectile_entities.spawn(
            "minecraft:llama_spit",
            eye,
            [dx / length * 0.6, dy / length * 0.6, dz / length * 0.6],
            1.0,
            target_id,
            None,
        );
        world.publish_named_sound(mob.position, "minecraft:entity.llama.spit", 1.0, 1.0)?;
    } else if mob.kind == "minecraft:shulker" && mob.age_ticks % 4 == 0 {
        // Shulker teleports away when hurt (vanilla chance-based).
        if let Some(destination) = enderman_teleport_destination(world, outcome.position) {
            world.mob_entities.teleport(target_id, destination);
            world.publish_named_sound(
                destination,
                "minecraft:entity.shulker.teleport",
                1.0,
                1.0,
            )?;
        }
    } else if crate::mob_entity::definition(&mob.kind)
        .is_some_and(|definition| definition.neutral_until_provoked)
    {
        // Provoked enderman: aggro and teleport away (vanilla teleports
        // on hurt with high probability; deterministic here).
        world.mob_entities.set_aggro(target_id);
        if let Some(destination) = enderman_teleport_destination(world, outcome.position) {
            world.mob_entities.teleport(target_id, destination);
            world
                .entity_chunks_to_save
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(entity_chunk(destination));
            world.publish_named_sound(
                destination,
                "minecraft:entity.enderman.teleport",
                1.0,
                1.0,
            )?;
        }
    }
    Ok(())
}

/// Replace a mob with another kind in place (conversions), keeping
/// position, yaw, health fraction and persistence.
fn convert_mob(world: &PreparedPlayWorld, mob: &MobEntity, new_kind: &str) {
    let Some(definition) = crate::mob_entity::definition(new_kind) else {
        return;
    };
    let health = (mob.health / mob.max_health.max(1.0) * definition.max_health).max(1.0);
    world.mob_entities.remove(mob.id);
    if let Ok(new_id) = world
        .mob_entities
        .spawn(definition, mob.position, mob.yaw, health)
    {
        if mob.persistent {
            world.mob_entities.set_persistent(new_id);
        }
        world
            .entity_chunks_to_save
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(entity_chunk(mob.position));
    }
}

/// Find a standable spot within 16 blocks for an enderman teleport:
/// solid ground with three blocks of headroom, loaded chunks only.
fn enderman_teleport_destination(world: &PreparedPlayWorld, from: [f64; 3]) -> Option<[f64; 3]> {
    let mut random = world
        .loot_random
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let level = runtime.dimension("minecraft:overworld")?.resident().level();
    let solid = |pos: BlockPos| {
        level.is_loaded(pos)
            && world
                .resources
                .behaviours
                .facts(level.block_state(pos))
                .flags
                & state_flags::FULL_COLLISION
                != 0
    };
    for _ in 0..32 {
        let x = (from[0] + (random.next_double() * 32.0 - 16.0)).floor() as i32;
        let z = (from[2] + (random.next_double() * 32.0 - 16.0)).floor() as i32;
        let top = from[1].floor() as i32 + 8;
        for y in (top - 24..=top).rev() {
            if solid(BlockPos::new(x, y, z))
                && !solid(BlockPos::new(x, y + 1, z))
                && !solid(BlockPos::new(x, y + 2, z))
                && !solid(BlockPos::new(x, y + 3, z))
            {
                return Some([f64::from(x) + 0.5, f64::from(y + 1), f64::from(z) + 0.5]);
            }
        }
    }
    None
}

/// Right-click interaction with a server-owned mob: milking, shearing
/// and feeding (heals; love mode/breeding is a later slice). Range and
/// held item are checked server-side like melee.
/// Families a saddle mounts in this slice.
fn is_mountable(kind: &str) -> bool {
    matches!(
        kind,
        "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:camel"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:pig"
            | "minecraft:strider"
    )
}

fn process_mob_interact(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    target_id: i32,
    hand: i32,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    if !player.loaded || player.game_mode == 3 || player.health <= 0.0 {
        return Ok(());
    }
    let Some(mob) = world.mob_entities.get(target_id) else {
        return Ok(());
    };
    let Some((attack_range, _, _)) = attacker_melee_attributes(player, world)? else {
        return Ok(());
    };
    if !melee_in_range(
        player,
        mob.position,
        mob.width / 2.0,
        mob.height,
        attack_range,
    ) {
        return Ok(());
    }
    let held = player
        .inventory
        .hotbar(player.selected_slot)
        .and_then(|stack| world.resources.item_ids.name(stack.item))
        .map(str::to_owned);
    // Mount: empty hand on a saddled mount with a free seat. An untamed
    // equine may buck the rider off instead (vanilla taming by riding);
    // success tames it to the rider.
    if held.is_none()
        && is_mountable(&mob.kind)
        && mob.saddled
        && mob.rider.is_none()
        && player.riding.is_none()
        && !mob.baby
    {
        let equine = matches!(
            mob.kind.as_str(),
            "minecraft:horse" | "minecraft:donkey" | "minecraft:mule" | "minecraft:camel"
        );
        if equine && mob.owner.is_none() {
            let roll = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                random.next_double()
            };
            if roll >= 1.0 / 3.0 {
                world.publish_entity_status(target_id, mob.position, 6)?;
                return Ok(());
            }
            world.mob_entities.set_owner(target_id, player.name.clone());
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        if world
            .mob_entities
            .set_rider(target_id, Some(player.entity_id))
        {
            player.riding = Some(target_id);
            player.position = [
                mob.position[0],
                mob.position[1] + mob.height * 0.75,
                mob.position[2],
            ];
            writer
                .send(
                    &play::Clientbound::SetPassengers(play::SetPassengers {
                        vehicle: target_id,
                        passengers: vec![player.entity_id],
                    })
                    .encode(),
                )
                .map_err(|error| format!("send mount passengers: {error}"))?;
            player
                .known_passengers
                .insert(target_id, vec![player.entity_id]);
        }
        return Ok(());
    }
    // Tamed pet: owner right-click with empty hand toggles sitting.
    if held.is_none()
        && mob.owner.as_deref() == Some(player.name.as_str())
        && matches!(mob.kind.as_str(), "minecraft:wolf" | "minecraft:cat")
    {
        world.mob_entities.toggle_sitting(target_id);
        return Ok(());
    }
    // Villager trading: right-click opens the merchant menu (name tag
    // still renames, like vanilla).
    if mob.kind == "minecraft:villager"
        && !mob.baby
        && held.as_deref() != Some("minecraft:name_tag")
    {
        return open_merchant_menu(writer, player, world, &mob);
    }
    let Some(held) = held else {
        return Ok(());
    };
    let creative = player.game_mode == 1;
    let mut sync_inventory = false;
    match (mob.kind.as_str(), held.as_str()) {
        (kind, "minecraft:saddle") if is_mountable(kind) && !mob.saddled && !mob.baby => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.set_saddled(target_id, true);
            world.publish_named_sound(mob.position, "minecraft:entity.horse.saddle", 1.0, 1.0)?;
        }
        ("minecraft:cow" | "minecraft:mooshroom", "minecraft:bucket") => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
            }
            if let Some(milk) = item_stack_by_name(world, "minecraft:milk_bucket", 1) {
                let max_stack = world.resources.loot.max_stack("minecraft:milk_bucket");
                player.inventory.insert_stack(&milk, max_stack);
            }
            sync_inventory = true;
            world.publish_mob_sound(&mob.kind, mob.position, "milk")?;
        }
        ("minecraft:iron_golem", "minecraft:iron_ingot") if mob.health < mob.max_health => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 25.0);
            world.publish_named_sound(
                mob.position,
                "minecraft:entity.iron_golem.repair",
                1.0,
                1.0,
            )?;
        }
        ("minecraft:zombie_villager", "minecraft:golden_apple") if mob.spell_id == 0 => {
            // Cure: golden apple starts the conversion (weakness
            // splash is not modelled on mobs yet); 3-5 minutes in
            // vanilla, 3 here.
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world
                .mob_entities
                .begin_cast(target_id, 9, 0, mob.age_ticks + 3600);
            world.publish_named_sound(
                mob.position,
                "minecraft:entity.zombie_villager.cure",
                1.0,
                1.0,
            )?;
        }
        ("minecraft:piglin", "minecraft:gold_ingot") => {
            // Bartering: gold ingot for a random nether good.
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            let roll = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                random.next_double()
            };
            let (item, count) = match roll {
                r if r < 0.05 => ("minecraft:ender_pearl", 3),
                r if r < 0.13 => ("minecraft:string", 6),
                r if r < 0.21 => ("minecraft:quartz", 8),
                r if r < 0.29 => ("minecraft:obsidian", 1),
                r if r < 0.37 => ("minecraft:crying_obsidian", 2),
                r if r < 0.45 => ("minecraft:fire_charge", 1),
                r if r < 0.55 => ("minecraft:leather", 3),
                r if r < 0.65 => ("minecraft:soul_sand", 3),
                r if r < 0.75 => ("minecraft:nether_brick", 3),
                r if r < 0.85 => ("minecraft:spectral_arrow", 8),
                r if r < 0.93 => ("minecraft:gravel", 6),
                _ => ("minecraft:blackstone", 8),
            };
            if let Some(stack) = item_stack_by_name(world, item, count) {
                world.item_entities.spawn(
                    stack,
                    [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                    [0.0, 0.2, 0.0],
                )?;
            }
            world.publish_named_sound(
                mob.position,
                "minecraft:entity.piglin.admiring_item",
                1.0,
                1.0,
            )?;
        }
        (_, "minecraft:name_tag") => {
            if let Some(name) = player.inventory.held_custom_name(player.selected_slot) {
                if !creative {
                    player.inventory.consume_hand(hand, player.selected_slot);
                    sync_inventory = true;
                }
                world.mob_entities.set_custom_name(target_id, name);
            }
        }
        ("minecraft:creeper", "minecraft:flint_and_steel" | "minecraft:fire_charge") => {
            if held == "minecraft:fire_charge" && !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.ignite_creeper(target_id);
            world.publish_named_sound(mob.position, "minecraft:entity.creeper.primed", 1.0, 1.0)?;
        }
        ("minecraft:sheep", dye) if dye.ends_with("_dye") => {
            let color = match dye {
                "minecraft:white_dye" => 0,
                "minecraft:orange_dye" => 1,
                "minecraft:magenta_dye" => 2,
                "minecraft:light_blue_dye" => 3,
                "minecraft:yellow_dye" => 4,
                "minecraft:lime_dye" => 5,
                "minecraft:pink_dye" => 6,
                "minecraft:gray_dye" => 7,
                "minecraft:light_gray_dye" => 8,
                "minecraft:cyan_dye" => 9,
                "minecraft:purple_dye" => 10,
                "minecraft:blue_dye" => 11,
                "minecraft:brown_dye" => 12,
                "minecraft:green_dye" => 13,
                "minecraft:red_dye" => 14,
                "minecraft:black_dye" => 15,
                _ => return Ok(()),
            };
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.set_wool_color(target_id, color);
        }
        ("minecraft:mooshroom", "minecraft:bowl") => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
            }
            if let Some(stew) = item_stack_by_name(world, "minecraft:mushroom_stew", 1) {
                let max_stack = world.resources.loot.max_stack("minecraft:mushroom_stew");
                player.inventory.insert_stack(&stew, max_stack);
            }
            sync_inventory = true;
            world.publish_mob_sound(&mob.kind, mob.position, "milk")?;
        }
        ("minecraft:goat", "minecraft:bucket") => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
            }
            if let Some(milk) = item_stack_by_name(world, "minecraft:milk_bucket", 1) {
                let max_stack = world.resources.loot.max_stack("minecraft:milk_bucket");
                player.inventory.insert_stack(&milk, max_stack);
            }
            sync_inventory = true;
            world.publish_mob_sound(&mob.kind, mob.position, "milk")?;
        }
        (
            "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:axolotl"
            | "minecraft:tadpole",
            "minecraft:water_bucket",
        ) => {
            // Bucketing a fish: mob leaves the world inside the bucket.
            let bucket_item = format!("{}_bucket", mob.kind);
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
            }
            if let Some(bucket) = item_stack_by_name(world, &bucket_item, 1) {
                let max_stack = world.resources.loot.max_stack(&bucket_item);
                player.inventory.insert_stack(&bucket, max_stack);
            }
            sync_inventory = true;
            world.mob_entities.remove(target_id);
            world.publish_named_sound(mob.position, "minecraft:item.bucket.fill_fish", 1.0, 1.0)?;
        }
        ("minecraft:fox", "minecraft:sweet_berries" | "minecraft:glow_berries") => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 4.0);
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        (
            "minecraft:wolf",
            "minecraft:cooked_beef"
            | "minecraft:cooked_porkchop"
            | "minecraft:cooked_chicken"
            | "minecraft:cooked_mutton"
            | "minecraft:cooked_rabbit",
        ) if mob.owner.is_some() => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 8.0);
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        ("minecraft:cat", "minecraft:cod" | "minecraft:salmon") if mob.owner.is_some() => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 4.0);
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        ("minecraft:armadillo", "minecraft:brush") => {
            if let Some(stack) = item_stack_by_name(world, "minecraft:armadillo_scute", 1) {
                let max_stack = world.resources.loot.max_stack("minecraft:armadillo_scute");
                player.inventory.insert_stack(&stack, max_stack);
            }
            sync_inventory = true;
            world.publish_named_sound(
                mob.position,
                "minecraft:entity.armadillo.brush",
                1.0,
                1.0,
            )?;
        }
        ("minecraft:parrot", "minecraft:cookie") => {
            // Cookies are poisonous to parrots.
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            if let Some(outcome) = world.mob_entities.hurt(target_id, 1000.0, [0.0; 3]) {
                world.publish_entity_status(
                    target_id,
                    outcome.position,
                    if outcome.died { 3 } else { 2 },
                )?;
            }
        }
        ("minecraft:ocelot", "minecraft:cod" | "minecraft:salmon") if mob.owner.is_none() => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            let roll = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                random.next_double()
            };
            if roll < 1.0 / 3.0 {
                world.mob_entities.set_owner(target_id, player.name.clone());
                world.publish_entity_status(target_id, mob.position, 7)?;
            } else {
                world.publish_entity_status(target_id, mob.position, 6)?;
            }
        }
        (
            "minecraft:horse" | "minecraft:donkey" | "minecraft:mule" | "minecraft:camel",
            "minecraft:apple" | "minecraft:golden_carrot" | "minecraft:hay_block",
        ) => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 10.0);
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        ("minecraft:allay", "minecraft:amethyst_shard") if mob.owner.is_none() => {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.set_owner(target_id, player.name.clone());
            world.publish_entity_status(target_id, mob.position, 7)?;
        }
        ("minecraft:wolf", "minecraft:bone")
        | ("minecraft:cat", "minecraft:cod" | "minecraft:salmon")
            if mob.owner.is_none() =>
        {
            // Taming: one-in-three per treat (vanilla odds).
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            let roll = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                random.next_double()
            };
            if roll < 1.0 / 3.0 {
                world.mob_entities.set_owner(target_id, player.name.clone());
                world.mob_entities.heal(target_id, mob.max_health);
                world.publish_entity_status(target_id, mob.position, 7)?;
            } else {
                world.publish_entity_status(target_id, mob.position, 6)?;
            }
        }
        ("minecraft:sheep", "minecraft:shears") if world.mob_entities.try_shear(target_id) => {
            let wool_count = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                1 + (random.next_double() * 3.0) as i32
            };
            if let Some(wool) = item_stack_by_name(world, "minecraft:white_wool", wool_count) {
                world.item_entities.spawn(
                    wool,
                    [mob.position[0], mob.position[1] + 0.5, mob.position[2]],
                    [0.0, 0.2, 0.0],
                )?;
            }
            world.publish_mob_sound(&mob.kind, mob.position, "shear")?;
        }
        (kind, food)
            if matches!(
                (kind, food),
                (
                    "minecraft:cow" | "minecraft:sheep" | "minecraft:mooshroom",
                    "minecraft:wheat"
                ) | (
                    "minecraft:pig",
                    "minecraft:carrot" | "minecraft:potato" | "minecraft:beetroot"
                ) | (
                    "minecraft:chicken",
                    "minecraft:wheat_seeds"
                        | "minecraft:beetroot_seeds"
                        | "minecraft:melon_seeds"
                        | "minecraft:pumpkin_seeds"
                ) | (
                    "minecraft:horse" | "minecraft:donkey" | "minecraft:mule",
                    "minecraft:apple" | "minecraft:golden_carrot"
                ) | ("minecraft:wolf", "minecraft:bone")
                    | (
                        "minecraft:cat" | "minecraft:ocelot",
                        "minecraft:cod" | "minecraft:salmon"
                    )
                    | (
                        "minecraft:rabbit",
                        "minecraft:carrot" | "minecraft:dandelion"
                    )
                    | ("minecraft:llama", "minecraft:hay_block")
                    | ("minecraft:goat", "minecraft:wheat")
                    | ("minecraft:panda", "minecraft:bamboo")
                    | ("minecraft:fox", "minecraft:sweet_berries")
                    | ("minecraft:turtle", "minecraft:seagrass")
                    | ("minecraft:axolotl", "minecraft:tropical_fish_bucket")
            ) =>
        {
            if !creative {
                player.inventory.consume_hand(hand, player.selected_slot);
                sync_inventory = true;
            }
            world.mob_entities.heal(target_id, 4.0);
            world.mob_entities.set_love(target_id);
            world.publish_mob_sound(&mob.kind, mob.position, "ambient")?;
        }
        _ => return Ok(()),
    }
    if sync_inventory {
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after mob interact: {error}"))?;
    }
    Ok(())
}

/// Build a plain stack by item name through the saved-item decoder, the
/// same path loot and `/give` use.
fn item_stack_by_name(world: &PreparedPlayWorld, item: &str, count: i32) -> Option<Stack> {
    use horizon_world::nbt::{Compound, Tag};
    if world.resources.item_ids.id(item).is_none() {
        return None;
    }
    let saved = Tag::compound([
        ("id", Tag::String(item.into())),
        ("count", Tag::Int(count)),
        ("components", Tag::Compound(Compound::new())),
    ]);
    world.resources.saved_item_nbt.read(&saved).ok()
}

/// Death drops for a mob: the entity loot table
/// (`minecraft:entities/<kind>`, gated by the `mob_drops` gamerule), plus
/// the kind's experience reward as orbs when a player landed the killing
/// blow (vanilla drops no XP otherwise). Equipment drops wait for the
/// equipment slice.
fn spawn_mob_death_loot(
    world: &PreparedPlayWorld,
    kind: &str,
    position: [f64; 3],
    mob_width: f64,
    killed_by_player: bool,
) -> Result<(), String> {
    // Slime family splits on death into 2-4 small children (size 1,
    // harmless in vanilla: they still hop but deal no melee damage —
    // attack_damage attribute of the kind applies here until per-size
    // attributes land).
    if let Some(definition) = crate::mob_entity::definition(kind)
        && definition.hops_and_splits
        && mob_width > 0.6
    {
        let children = {
            let mut random = world
                .loot_random
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            2 + (random.next_double() * 3.0) as usize
        };
        for index in 0..children {
            let offset = [
                position[0] + (index as f64 - 1.0) * 0.4,
                position[1],
                position[2] + ((index % 2) as f64 - 0.5) * 0.4,
            ];
            if let Ok(id) = world
                .mob_entities
                .spawn(definition, offset, (index as f32) * 90.0, 1.0)
            {
                world
                    .mob_entities
                    .set_geometry_and_health(id, 0.52, 0.52, 1.0);
            }
        }
        world
            .entity_chunks_to_save
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(entity_chunk(position));
    }
    let mob_drops = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .game_rules()
        .bool("mob_drops");
    if mob_drops && let Some((namespace, name)) = kind.split_once(':') {
        let table = format!("{namespace}:entities/{name}");
        let params = horizon_world::loot::EntityLootParams {
            this: horizon_world::loot::LootEntity::new(kind),
            damage: killed_by_player.then(|| horizon_world::loot::LootDamage {
                kind: "minecraft:player_attack".into(),
                source: Some(horizon_world::loot::LootEntity::new("minecraft:player")),
                direct: Some(horizon_world::loot::LootEntity::new("minecraft:player")),
            }),
            player: killed_by_player
                .then(|| horizon_world::loot::LootEntity::new("minecraft:player")),
            luck: 0.0,
        };
        let loot = &world.resources.loot;
        let drops = if let Some(sequence) = loot.random_sequence(&table) {
            let mut sequences = world
                .random_sequences
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let drops =
                loot.roll_entity(&table, sequences.get(sequence, world.world_seed), &params);
            horizon_world::world_saved_data::WorldSavedData::new(&world.world_root)
                .save_random_sequences(&sequences)
                .map_err(|error| format!("save mob loot random sequence: {error}"))?;
            drops
        } else {
            let mut random = world
                .loot_random
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            loot.roll_entity(&table, &mut *random, &params)
        };
        let mut random = world
            .loot_random
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for drop in drops {
            if drop.count <= 0 {
                continue;
            }
            let stack = block_loot_stack(&drop, world)?;
            let velocity = [
                random.next_double() * 0.2 - 0.1,
                0.2,
                random.next_double() * 0.2 - 0.1,
            ];
            world.item_entities.spawn(
                stack,
                [position[0], position[1] + 0.5, position[2]],
                velocity,
            )?;
        }
    }
    if killed_by_player
        && let Some(definition) = crate::mob_entity::definition(kind)
        && definition.xp_reward.1 > 0
    {
        let mut random = world
            .loot_random
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (min, max) = definition.xp_reward;
        let reward = if max > min {
            random
                .next_int_between_inclusive(min as i32, max as i32)
                .unwrap_or(min as i32) as u32
        } else {
            min
        };
        world
            .experience_orbs
            .spawn_reward(reward, position, &mut *random)?;
    }
    Ok(())
}

/// Ground search for a natural monster spawn: the highest solid block in
/// the column window with two open blocks above it and raw brightness at
/// most 7 at feet level (vanilla monster darkness, simplified).
/// Vanilla explosion damage at `distance` from the centre, full exposure:
/// impact falls linearly to zero at twice the radius.
fn explosion_damage(radius: f64, distance: f64) -> f32 {
    let impact = 1.0 - distance / (2.0 * radius);
    if impact <= 0.0 {
        return 0.0;
    }
    (((impact * impact + impact) / 2.0) * 7.0 * 2.0 * radius + 1.0) as f32
}

/// Line of sight between two eye points: sampled every quarter block,
/// blocked by any full-collision cell strictly between the endpoints.
/// First senses slice; partial shapes (slabs, fences) do not block yet.
fn has_line_of_sight(
    from: [f64; 3],
    to: [f64; 3],
    mut is_solid: impl FnMut([i32; 3]) -> bool,
) -> bool {
    let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let distance = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
    if distance < 0.001 {
        return true;
    }
    let steps = (distance / 0.25).ceil() as i32;
    for step in 1..steps {
        let t = f64::from(step) / f64::from(steps);
        let cell = [
            (from[0] + delta[0] * t).floor() as i32,
            (from[1] + delta[1] * t).floor() as i32,
            (from[2] + delta[2] * t).floor() as i32,
        ];
        if is_solid(cell) {
            return false;
        }
    }
    true
}

/// Grid A* for mob pathfinding (first E3 slice): 4-directional moves with
/// one-block step up/down, a cell is passable when feet and head are free
/// and the ground below is solid. Bounded node budget keeps a tick cheap;
/// `None` means straight-line steering stays in charge. Doors, swimming,
/// climbing and jump-over-gap are later E3 work.
fn find_mob_path(
    start: [i32; 3],
    goal: [i32; 3],
    mut is_solid: impl FnMut([i32; 3]) -> bool,
) -> Option<Vec<[i32; 3]>> {
    use std::collections::{BinaryHeap, HashMap};
    let passable = |cell: [i32; 3], is_solid: &mut dyn FnMut([i32; 3]) -> bool| {
        !is_solid(cell)
            && !is_solid([cell[0], cell[1] + 1, cell[2]])
            && is_solid([cell[0], cell[1] - 1, cell[2]])
    };
    if start == goal {
        return Some(vec![start]);
    }
    let heuristic = |cell: [i32; 3]| {
        (cell[0] - goal[0]).abs() + (cell[1] - goal[1]).abs() + (cell[2] - goal[2]).abs()
    };
    #[derive(Eq, PartialEq)]
    struct Node {
        cost: i32,
        cell: [i32; 3],
    }
    impl Ord for Node {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            other.cost.cmp(&self.cost)
        }
    }
    impl PartialOrd for Node {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    let mut open = BinaryHeap::new();
    let mut came_from: HashMap<[i32; 3], [i32; 3]> = HashMap::new();
    let mut best: HashMap<[i32; 3], i32> = HashMap::new();
    open.push(Node {
        cost: heuristic(start),
        cell: start,
    });
    best.insert(start, 0);
    let mut explored = 0;
    while let Some(Node { cell, .. }) = open.pop() {
        if cell == goal {
            let mut path = vec![cell];
            let mut current = cell;
            while let Some(previous) = came_from.get(&current) {
                current = *previous;
                path.push(current);
            }
            path.reverse();
            return Some(path);
        }
        explored += 1;
        if explored > 512 {
            return None;
        }
        let cell_cost = best[&cell];
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            for dy in [0, 1, -1] {
                let next = [cell[0] + dx, cell[1] + dy, cell[2] + dz];
                if dy == 1 && is_solid([cell[0], cell[1] + 2, cell[2]]) {
                    continue;
                }
                if !passable(next, &mut is_solid) {
                    continue;
                }
                let cost = cell_cost + 1 + dy.abs();
                if cost < *best.get(&next).unwrap_or(&i32::MAX) {
                    best.insert(next, cost);
                    came_from.insert(next, cell);
                    open.push(Node {
                        cost: cost + heuristic(next),
                        cell: next,
                    });
                }
                break;
            }
        }
    }
    None
}

fn monster_spawn_ground_y(
    x: i32,
    z: i32,
    top: i32,
    bottom: i32,
    is_solid: impl FnMut(BlockPos) -> bool,
    is_open: impl FnMut(BlockPos) -> bool,
    brightness: impl FnMut(BlockPos) -> i32,
) -> Option<i32> {
    spawn_ground_y(x, z, top, bottom, is_solid, is_open, brightness, |light| {
        light <= 7
    })
}

/// Passive counterpart: bright ground (vanilla animals need light >= 9).
fn passive_spawn_ground_y(
    x: i32,
    z: i32,
    top: i32,
    bottom: i32,
    is_solid: impl FnMut(BlockPos) -> bool,
    is_open: impl FnMut(BlockPos) -> bool,
    brightness: impl FnMut(BlockPos) -> i32,
) -> Option<i32> {
    spawn_ground_y(x, z, top, bottom, is_solid, is_open, brightness, |light| {
        light >= 9
    })
}

fn spawn_ground_y(
    x: i32,
    z: i32,
    top: i32,
    bottom: i32,
    mut is_solid: impl FnMut(BlockPos) -> bool,
    mut is_open: impl FnMut(BlockPos) -> bool,
    mut brightness: impl FnMut(BlockPos) -> i32,
    light_ok: impl Fn(i32) -> bool,
) -> Option<i32> {
    (bottom..=top).rev().find(|y| {
        is_solid(BlockPos::new(x, *y, z))
            && is_open(BlockPos::new(x, y + 1, z))
            && is_open(BlockPos::new(x, y + 2, z))
            && light_ok(brightness(BlockPos::new(x, y + 1, z)))
    })
}

fn apply_pending_player_attacks(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    for (name, duration, amplifier, game_event) in
        world.player_broadcast.take_effects(player.entity_id)
    {
        if player.game_mode == 3 || player.health <= 0.0 {
            continue;
        }
        if let Some(id) = world.resources.mob_effect_ids.id(&name) {
            let spec = crate::resources::StatusEffectSpec {
                id,
                name: name.clone(),
                duration,
                amplifier,
                ambient: false,
                show_particles: true,
                show_icon: true,
                hidden: None,
            };
            add_status_effect(writer, player, world, &spec)?;
        }
        if game_event != 0 {
            writer
                .send(
                    &play::Clientbound::GameEvent(play::GameEvent {
                        event: game_event,
                        param: 1.0,
                    })
                    .encode(),
                )
                .map_err(|error| format!("send aura game event: {error}"))?;
        }
    }
    for action in world.player_broadcast.take_actions(player.entity_id) {
        match action {
            PendingPlayerAction::Gamemode(mode) => {
                player.game_mode = mode;
                writer
                    .send(
                        &play::Clientbound::GameEvent(play::GameEvent {
                            event: 3,
                            param: mode as f32,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send gamemode change: {error}"))?;
            }
            PendingPlayerAction::Teleport(position) => {
                player.send_correction(writer, position)?;
            }
            PendingPlayerAction::GiveItem(item, count) => {
                if let Some(stack) = item_stack_by_name(world, &item, count) {
                    let max_stack = world.resources.loot.max_stack(&item);
                    player.inventory.insert_stack(&stack, max_stack);
                    writer
                        .send(
                            &play::Clientbound::ContainerSetContent(
                                player.inventory.content_packet(),
                            )
                            .encode(),
                        )
                        .map_err(|error| format!("sync inventory after /give: {error}"))?;
                }
            }
            PendingPlayerAction::ClearInventory(item, max_count) => {
                match &item {
                    Some(item) => {
                        if let Some(id) = world.resources.item_ids.id(item) {
                            player.inventory.clear_item(id, max_count);
                        }
                    }
                    None => {
                        player.inventory.clear_all();
                    }
                }
                writer
                    .send(
                        &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                            .encode(),
                    )
                    .map_err(|error| format!("sync inventory after /clear: {error}"))?;
            }
            PendingPlayerAction::Experience(amount, levels) => {
                if levels {
                    player.experience_level = (player.experience_level + amount).max(0);
                } else if amount > 0 {
                    crate::experience::give_points(
                        &mut player.experience_level,
                        &mut player.experience_progress,
                        &mut player.experience_total,
                        amount as u32,
                    );
                } else {
                    player.experience_total = (player.experience_total + amount).max(0);
                }
                writer
                    .send(
                        &play::Clientbound::SetExperience(play::SetExperience {
                            progress: player.experience_progress,
                            level: player.experience_level,
                            total: player.experience_total,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync experience after /xp: {error}"))?;
            }
            PendingPlayerAction::ClearEffects(effect_id) => {
                let removed: Vec<i32> = match effect_id {
                    Some(id) => {
                        if player.active_effects.contains_key(&id) {
                            vec![id]
                        } else {
                            Vec::new()
                        }
                    }
                    None => player.active_effects.keys().copied().collect(),
                };
                for id in removed {
                    player.active_effects.remove(&id);
                    remove_status_effect(writer, player.entity_id, id)?;
                }
            }
        }
    }
    for attack in world.player_broadcast.take_attacks(player.entity_id) {
        if player.game_mode == 3 || player.health <= 0.0 {
            continue;
        }
        let health_before = player.health;
        hurt_player_environmentally(
            player,
            world,
            match world.difficulty() {
                0 => horizon_world::food::Difficulty::Peaceful,
                1 => horizon_world::food::Difficulty::Easy,
                2 => horizon_world::food::Difficulty::Normal,
                _ => horizon_world::food::Difficulty::Hard,
            },
            attack.damage_name,
            attack.damage,
        )?;
        if player.health < health_before {
            if let Some(attacker_name) = attack.attacker_name {
                player.last_player_attacker = Some((attacker_name, player.server_tick));
            }
        }
        // Effect-only hits (witch slowness/poison/weakness potions)
        // deal no instant damage but still apply.
        if player.health < health_before || attack.damage <= 0.0 {
            if let Some((name, duration, amplifier)) = attack.effect
                && let Some(id) = world.resources.mob_effect_ids.id(name)
            {
                let spec = crate::resources::StatusEffectSpec {
                    id,
                    name: name.to_owned(),
                    duration,
                    amplifier,
                    ambient: false,
                    show_particles: true,
                    show_icon: true,
                    hidden: None,
                };
                add_status_effect(writer, player, world, &spec)?;
            }
        }
        writer
            .send(
                &play::Clientbound::HurtAnimation(play::HurtAnimation {
                    id: player.entity_id,
                    yaw: attack.source_yaw,
                })
                .encode(),
            )
            .map_err(|error| format!("send player melee hurt animation: {error}"))?;
        if (player.health < health_before || attack.damage == 0.0) && attack.knockback != [0.0; 3] {
            writer
                .send(
                    &play::Clientbound::SetEntityMotion(play::SetEntityMotion {
                        id: player.entity_id,
                        velocity: attack.knockback,
                    })
                    .encode(),
                )
                .map_err(|error| format!("send player knockback: {error}"))?;
        }
    }
    Ok(())
}

/// Operator list from `ops.json` in the server directory (the world
/// directory's parent, where vanilla keeps it). A missing or unreadable
/// file means no operators, never a startup failure.
fn whitelist_enabled_in_properties(world_root: &Path) -> bool {
    let Some(server_root) = world_root.parent() else {
        return false;
    };
    std::fs::read_to_string(server_root.join("server.properties"))
        .map(|text| {
            text.lines().any(|line| {
                line.trim()
                    .strip_prefix("white-list=")
                    .is_some_and(|value| value.trim() == "true")
            })
        })
        .unwrap_or(false)
}

fn load_ops(world_root: &Path) -> Vec<(u128, String, i32)> {
    let Some(server_root) = world_root.parent() else {
        return Vec::new();
    };
    let mut ops = horizon_server_files::user_lists::OpList::new(server_root.join("ops.json"));
    if ops.load().is_err() {
        return Vec::new();
    }
    ops.entries()
        .into_iter()
        .map(|entry| (entry.user.id, entry.user.name.clone(), entry.level))
        .collect()
}

impl PreparedPlayWorld {
    /// Permission level from `ops.json`, matched by UUID or by name
    /// (offline-mode operators are usually added by name).
    fn difficulty(&self) -> i32 {
        self.difficulty.load(Ordering::Relaxed)
    }

    fn set_difficulty(&self, level: i32) {
        self.difficulty.store(level.clamp(0, 3), Ordering::Relaxed);
    }

    fn permission_level(&self, uuid: u128, name: &str) -> i32 {
        self.ops
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|(op_uuid, op_name, _)| {
                (uuid != 0 && *op_uuid == uuid) || op_name.eq_ignore_ascii_case(name)
            })
            .map(|(_, _, level)| *level)
            .max()
            .unwrap_or(0)
    }
}

/// Target selector (`@a/@p/@r/@s/@e` with `type=`, `limit=`, `sort=`,
/// `distance=`, `name=` arguments, or a plain player name). First
/// selector slice; the full grammar arrives with the command tree.
#[derive(Clone, Debug, PartialEq)]
struct Selector {
    base: char,
    type_filter: Option<String>,
    type_negated: bool,
    limit: Option<usize>,
    sort: &'static str,
    distance_min: Option<f64>,
    distance_max: Option<f64>,
    name_filter: Option<String>,
    gamemode_filter: Option<i32>,
    team_filter: Option<String>,
    center: [Option<f64>; 3],
}

fn parse_selector(arg: &str) -> Option<Selector> {
    let rest = arg.strip_prefix('@')?;
    let mut chars = rest.chars();
    let base = chars.next()?;
    if !matches!(base, 'a' | 'p' | 'r' | 's' | 'e') {
        return None;
    }
    let tail = chars.as_str();
    let mut selector = Selector {
        base,
        type_filter: None,
        type_negated: false,
        limit: None,
        sort: match base {
            'p' => "nearest",
            'r' => "random",
            _ => "arbitrary",
        },
        distance_min: None,
        distance_max: None,
        name_filter: None,
        gamemode_filter: None,
        team_filter: None,
        center: [None; 3],
    };
    if tail.is_empty() {
        return Some(selector);
    }
    let inner = tail.strip_prefix('[')?.strip_suffix(']')?;
    if inner.is_empty() {
        return Some(selector);
    }
    for pair in inner.split(',') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "type" => {
                let (negated, value) = match value.strip_prefix('!') {
                    Some(rest) => (true, rest),
                    None => (false, value),
                };
                selector.type_negated = negated;
                selector.type_filter = Some(if value.contains(':') {
                    value.to_string()
                } else {
                    format!("minecraft:{value}")
                });
            }
            "gamemode" => {
                selector.gamemode_filter = Some(match value {
                    "survival" | "0" => 0,
                    "creative" | "1" => 1,
                    "adventure" | "2" => 2,
                    "spectator" | "3" => 3,
                    _ => return None,
                });
            }
            "team" => selector.team_filter = Some(value.to_string()),
            "x" => selector.center[0] = value.parse().ok(),
            "y" => selector.center[1] = value.parse().ok(),
            "z" => selector.center[2] = value.parse().ok(),
            "limit" => selector.limit = value.parse().ok().filter(|limit| *limit > 0),
            "sort" => {
                selector.sort = match value {
                    "nearest" => "nearest",
                    "furthest" => "furthest",
                    "random" => "random",
                    "arbitrary" => "arbitrary",
                    _ => return None,
                };
            }
            "distance" => {
                if let Some((min, max)) = value.split_once("..") {
                    if !min.is_empty() {
                        selector.distance_min =
                            Some(min.parse::<f64>().ok().filter(|d| *d >= 0.0)?);
                    }
                    if !max.is_empty() {
                        selector.distance_max =
                            Some(max.parse::<f64>().ok().filter(|d| *d >= 0.0)?);
                    }
                } else {
                    let exact = value
                        .parse::<f64>()
                        .ok()
                        .filter(|distance| *distance >= 0.0)?;
                    selector.distance_min = Some(exact);
                    selector.distance_max = Some(exact);
                }
            }
            "name" => selector.name_filter = Some(value.to_string()),
            _ => return None,
        }
    }
    Some(selector)
}

/// Resolve a selector (or player name) to connected players, sorted
/// and limited per the selector. `@e` resolves to players here; mob
/// handling for `@e` lives in `/kill`.
fn resolve_player_selector(
    world: &PreparedPlayWorld,
    player: &PlayerSession,
    arg: &str,
) -> Option<Vec<BroadcastedPlayer>> {
    let all = world.player_broadcast.all();
    let Some(selector) = parse_selector(arg) else {
        // Plain player name.
        return Some(
            all.into_iter()
                .filter(|candidate| candidate.name.eq_ignore_ascii_case(arg))
                .collect(),
        );
    };
    if selector.type_filter.as_deref().is_some_and(|kind| {
        if selector.type_negated {
            kind == "minecraft:player"
        } else {
            kind != "minecraft:player"
        }
    }) {
        return Some(Vec::new());
    }
    let mut candidates: Vec<BroadcastedPlayer> = match selector.base {
        's' => all
            .into_iter()
            .filter(|candidate| candidate.entity_id == player.entity_id)
            .collect(),
        _ => all,
    };
    if let Some(name) = &selector.name_filter {
        candidates.retain(|candidate| candidate.name.eq_ignore_ascii_case(name));
    }
    if let Some(gamemode) = selector.gamemode_filter {
        candidates.retain(|candidate| candidate.game_mode == gamemode);
    }
    if let Some(team) = &selector.team_filter {
        let members = world
            .teams
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(team)
            .map(|state| state.members.clone())
            .unwrap_or_default();
        candidates.retain(|candidate| members.contains(&candidate.name));
    }
    let center = [
        selector.center[0].unwrap_or(player.position[0]),
        selector.center[1].unwrap_or(player.position[1]),
        selector.center[2].unwrap_or(player.position[2]),
    ];
    if selector.distance_min.is_some() || selector.distance_max.is_some() {
        candidates.retain(|candidate| {
            let distance = (0..3)
                .map(|axis| (candidate.position[axis] - center[axis]).powi(2))
                .sum::<f64>()
                .sqrt();
            selector.distance_min.is_none_or(|min| distance >= min)
                && selector.distance_max.is_none_or(|max| distance <= max)
        });
    }
    let distance = |candidate: &BroadcastedPlayer| {
        (0..3)
            .map(|axis| (candidate.position[axis] - center[axis]).powi(2))
            .sum::<f64>()
    };
    match selector.sort {
        "nearest" => candidates.sort_by(|a, b| distance(a).total_cmp(&distance(b))),
        "furthest" => candidates.sort_by(|a, b| distance(b).total_cmp(&distance(a))),
        "random" => candidates.sort_by_key(|candidate| {
            candidate
                .uuid
                .wrapping_mul(0x9e3779b97f4a7c15)
                .rotate_left(31)
        }),
        _ => candidates.sort_by_key(|candidate| candidate.entity_id),
    }
    let limit = selector.limit.or(match selector.base {
        'p' | 'r' | 's' => Some(1),
        _ => None,
    });
    if let Some(limit) = limit {
        candidates.truncate(limit);
    }
    Some(candidates)
}

/// Minimal unsigned command surface until the vanilla command tree is
/// ported: known commands answer, unknown ones get the vanilla-style
/// error, and no command packet may end the PLAY session. Write commands
/// (`/summon`, `/time set`, `/gamerule` setter) require operator level 2
/// from `ops.json`, like vanilla.
/// Block coordinates with vanilla `~` relative support.
fn parse_block_coords(args: &[&str], origin: [f64; 3]) -> Option<Vec<i32>> {
    args.iter()
        .enumerate()
        .map(|(index, arg)| {
            let axis = index % 3;
            if let Some(rest) = arg.strip_prefix('~') {
                if rest.is_empty() {
                    Some(origin[axis].floor() as i32)
                } else {
                    rest.parse::<i32>()
                        .ok()
                        .map(|delta| origin[axis].floor() as i32 + delta)
                }
            } else {
                arg.parse().ok()
            }
        })
        .collect()
}

fn handle_chat_command(
    writer: &mut horizon_protocol::connection::ConnWriter,
    command: &str,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    // /execute [as|at <selector>] run <command>: context modifiers
    // other than self are not modelled yet; the inner command runs
    // with the caller's identity and permission.
    {
        let trimmed = command.trim_start_matches('/');
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        if parts.next() == Some("execute")
            && let Some(rest) = parts.next()
            && let Some(index) = rest.split_whitespace().position(|word| word == "run")
        {
            let inner: Vec<&str> = rest.split_whitespace().skip(index + 1).collect();
            if !inner.is_empty() {
                return handle_chat_command(writer, &inner.join(" "), player, world);
            }
        }
    }
    let player_name = player.name.clone();
    let player_name = player_name.as_str();
    let permission = world.map_or(0, |world| world.permission_level(player.uuid, player_name));
    let args: Vec<&str> = command.trim_start_matches('/').split_whitespace().collect();
    let name = args.first().copied().unwrap_or_default();
    let content = match name {
        "help" | "?" => {
            "Available commands: /help, /list, /time, /seed, /difficulty, /gamerule, /summon, /gamemode, /tp, /kill, /give, /clear, /xp, /effect, /enchant, /setblock, /fill, /clone, /msg, /say, /me, /spawnpoint, /setworldspawn, /worldborder, /attribute, /data, /locate, /scoreboard, /team, /item, /loot, /execute, /title, /kick"
                .to_string()
        }
        "summon" => {
            // Vanilla /summon <entity> [x y z], operator level 2. Only
            // kinds with a mob definition can be summoned so far.
            let kind = args.get(1).map(|kind| {
                if kind.contains(':') {
                    kind.to_string()
                } else {
                    format!("minecraft:{kind}")
                }
            });
            let position = match args.len() {
                2 => Some(player.position),
                5 => {
                    let origin = player.position;
                    let parsed: Option<Vec<f64>> = args[2..5]
                        .iter()
                        .enumerate()
                        .map(|(axis, arg)| {
                            if let Some(rest) = arg.strip_prefix('~') {
                                if rest.is_empty() {
                                    Some(origin[axis])
                                } else {
                                    rest.parse::<f64>().ok().map(|delta| origin[axis] + delta)
                                }
                            } else {
                                arg.parse().ok()
                            }
                        })
                        .collect();
                    parsed
                        .filter(|coords| coords.iter().all(|value| value.is_finite()))
                        .map(|coords| [coords[0], coords[1], coords[2]])
                }
                _ => None,
            };
            match (permission >= 2, kind, position, world) {
                (true, Some(kind), Some(position), Some(world)) => {
                    match crate::mob_entity::definition(&kind) {
                        Some(definition) => {
                            let max_health = world
                                .resources
                                .entity_attribute_default(&kind, "minecraft:max_health")
                                .map(|value| value as f32)
                                .filter(|value| value.is_finite() && *value > 0.0)
                                .unwrap_or(definition.max_health);
                            match world.mob_entities.spawn(
                                definition,
                                position,
                                player.yaw + 180.0,
                                max_health,
                            ) {
                                Ok(_) => {
                                    world
                                        .entity_chunks_to_save
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner())
                                        .insert(entity_chunk(position));
                                    format!("Summoned new {kind}")
                                }
                                Err(error) => format!("Could not summon {kind}: {error}"),
                            }
                        }
                        None => format!("Unknown entity type: {kind}"),
                    }
                }
                (false, _, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /summon".to_string(),
            }
        }
        "kill" => {
            // Vanilla /kill [targets], operator level 2. Selectors:
            // @s/@a/@p/@r/@e with type/limit/sort/distance, or a name.
            let target = args.get(1).copied().unwrap_or("@s");
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if args.len() > 2 {
                "Unknown or incomplete command: /kill".to_string()
            } else {
                match world {
                    Some(world) => {
                        let selector = parse_selector(target);
                        let mut killed = 0;
                        // Players: every selector except @e[type=<mob>].
                        let kill_players = match &selector {
                            Some(selector) => selector
                                .type_filter
                                .as_deref()
                                .is_none_or(|kind| kind == "minecraft:player"),
                            None => true,
                        };
                        if kill_players
                            && let Some(players) =
                                resolve_player_selector(world, player, target)
                        {
                            for victim in players {
                                world.player_broadcast.queue_attack(
                                    victim.entity_id,
                                    PendingPlayerAttack {
                                        damage: f32::MAX / 4.0,
                                        source_yaw: player.yaw,
                                        damage_name: "minecraft:generic_kill",
                                        attacker_name: None,
                                        effect: None,
                                knockback: [0.0; 3],
                                    },
                                );
                                killed += 1;
                            }
                        }
                        // Mobs: only @e (optionally type-filtered).
                        if let Some(selector) = &selector
                            && selector.base == 'e'
                            && selector.type_filter.as_deref().is_none_or(|kind| {
                                selector.type_negated || kind != "minecraft:player"
                            })
                        {
                            let mut mobs: Vec<_> = world
                                .mob_entities
                                .all()
                                .into_iter()
                                .filter(|mob| {
                                    selector.type_filter.as_deref().is_none_or(|kind| {
                                        if selector.type_negated {
                                            kind != mob.kind
                                        } else {
                                            kind == mob.kind
                                        }
                                    }) && {
                                        let distance = (0..3)
                                            .map(|axis| {
                                                (mob.position[axis] - player.position[axis])
                                                    .powi(2)
                                            })
                                            .sum::<f64>()
                                            .sqrt();
                                        selector
                                            .distance_min
                                            .is_none_or(|min| distance >= min)
                                            && selector
                                                .distance_max
                                                .is_none_or(|max| distance <= max)
                                    }
                                })
                                .collect();
                            if selector.sort == "nearest" {
                                mobs.sort_by(|a, b| {
                                    let dist = |mob: &MobEntity| {
                                        (0..3)
                                            .map(|axis| {
                                                (mob.position[axis] - player.position[axis])
                                                    .powi(2)
                                            })
                                            .sum::<f64>()
                                    };
                                    dist(a).total_cmp(&dist(b))
                                });
                            }
                            if let Some(limit) = selector.limit {
                                mobs.truncate(limit);
                            }
                            for mob in mobs {
                                if world.mob_entities.remove(mob.id) {
                                    killed += 1;
                                    world
                                        .entity_chunks_to_save
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner())
                                        .insert(entity_chunk(mob.position));
                                    let _ =
                                        world.publish_entity_status(mob.id, mob.position, 3);
                                    let _ = spawn_mob_death_loot(
                                        world,
                                        &mob.kind,
                                        mob.position,
                                        mob.width,
                                        false,
                                    );
                                }
                            }
                        }
                        if killed == 0 {
                            "No entity was found".to_string()
                        } else if killed == 1 {
                            "Killed 1 entity".to_string()
                        } else {
                            format!("Killed {killed} entities")
                        }
                    }
                    None => "Unknown or incomplete command: /kill".to_string(),
                }
            }
        }
        "give" if args.get(1).is_some_and(|arg| parse_selector(arg).is_some()) => {
            // Vanilla /give <targets> <item> [count], operator level 2.
            let item = args.get(2).map(|item| {
                if item.contains(':') {
                    item.to_string()
                } else {
                    format!("minecraft:{item}")
                }
            });
            let count = match args.get(3) {
                None => Some(1),
                Some(value) => value.parse::<i32>().ok().filter(|count| *count > 0),
            };
            match (permission >= 2, item, count, world) {
                (true, Some(item), Some(count), Some(world)) => {
                    if world.resources.item_ids.id(&item).is_none() {
                        format!("Unknown item: {item}")
                    } else {
                        let targets =
                            resolve_player_selector(world, player, args[1]).unwrap_or_default();
                        if targets.is_empty() {
                            "No entity was found".to_string()
                        } else {
                            for target in &targets {
                                if target.entity_id == player.entity_id {
                                    if let Some(stack) =
                                        item_stack_by_name(world, &item, count)
                                    {
                                        let max_stack = world.resources.loot.max_stack(&item);
                                        player.inventory.insert_stack(&stack, max_stack);
                                        writer
                                            .send(
                                                &play::Clientbound::ContainerSetContent(
                                                    player.inventory.content_packet(),
                                                )
                                                .encode(),
                                            )
                                            .map_err(|error| {
                                                format!("sync inventory after /give: {error}")
                                            })?;
                                    }
                                } else {
                                    world.player_broadcast.queue_action(
                                        target.entity_id,
                                        PendingPlayerAction::GiveItem(item.clone(), count),
                                    );
                                }
                            }
                            format!("Gave {count} [{item}] to {} players", targets.len())
                        }
                    }
                }
                (false, _, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /give".to_string(),
            }
        }
        "give" => {
            // Self form: /give <item> [count].
            let item = args.get(1).map(|item| {
                if item.contains(':') {
                    item.to_string()
                } else {
                    format!("minecraft:{item}")
                }
            });
            let count = match args.get(2) {
                None => Some(1),
                Some(value) => value.parse::<i32>().ok().filter(|count| *count > 0),
            };
            match (permission >= 2, item, count, world) {
                (true, Some(item), Some(count), Some(world)) => {
                    if world.resources.item_ids.id(&item).is_none() {
                        format!("Unknown item: {item}")
                    } else {
                        use horizon_world::nbt::{Compound, Tag};
                        let saved = Tag::compound([
                            ("id", Tag::String(item.as_str().into())),
                            ("count", Tag::Int(count)),
                            ("components", Tag::Compound(Compound::new())),
                        ]);
                        match world.resources.saved_item_nbt.read(&saved) {
                            Ok(stack) => {
                                let max_stack = world.resources.loot.max_stack(&item);
                                let inserted =
                                    player.inventory.insert_stack(&stack, max_stack);
                                writer
                                    .send(
                                        &play::Clientbound::ContainerSetContent(
                                            player.inventory.content_packet(),
                                        )
                                        .encode(),
                                    )
                                    .map_err(|error| {
                                        format!("sync inventory after /give: {error}")
                                    })?;
                                if inserted < count {
                                    format!(
                                        "Gave {inserted} [{item}] to {player_name} (inventory full for the rest)"
                                    )
                                } else {
                                    format!("Gave {count} [{item}] to {player_name}")
                                }
                            }
                            Err(error) => format!("Could not give {item}: {error}"),
                        }
                    }
                }
                (false, _, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /give".to_string(),
            }
        }
        "clear" => {
            // Vanilla /clear [targets] [item] [maxCount], operator
            // level 2; bare form clears self, item form filters.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if args.len() == 1 {
                let removed = player.inventory.clear_all();
                writer
                    .send(
                        &play::Clientbound::ContainerSetContent(
                            player.inventory.content_packet(),
                        )
                        .encode(),
                    )
                    .map_err(|error| format!("sync inventory after /clear: {error}"))?;
                format!("Removed {removed} items from player {player_name}")
            } else if args.get(1).is_some_and(|arg| parse_selector(arg).is_some())
                && world.is_some()
            {
                let world = world.expect("checked above");
                let targets =
                    resolve_player_selector(world, player, args[1]).unwrap_or_default();
                let item = args.get(2).map(|item| {
                    if item.contains(':') {
                        item.to_string()
                    } else {
                        format!("minecraft:{item}")
                    }
                });
                let max_count = args
                    .get(3)
                    .and_then(|value| value.parse::<i32>().ok())
                    .unwrap_or(0);
                if targets.is_empty() {
                    "No entity was found".to_string()
                } else if item
                    .as_deref()
                    .is_some_and(|item| world.resources.item_ids.id(item).is_none())
                {
                    format!("Unknown item: {}", item.unwrap_or_default())
                } else {
                    for target in &targets {
                        if target.entity_id == player.entity_id {
                            match &item {
                                Some(item) => {
                                    if let Some(id) = world.resources.item_ids.id(item) {
                                        player.inventory.clear_item(id, max_count);
                                    }
                                }
                                None => {
                                    player.inventory.clear_all();
                                }
                            }
                            writer
                                .send(
                                    &play::Clientbound::ContainerSetContent(
                                        player.inventory.content_packet(),
                                    )
                                    .encode(),
                                )
                                .map_err(|error| {
                                    format!("sync inventory after /clear: {error}")
                                })?;
                        } else {
                            world.player_broadcast.queue_action(
                                target.entity_id,
                                PendingPlayerAction::ClearInventory(item.clone(), max_count),
                            );
                        }
                    }
                    format!("Cleared inventory of {} players", targets.len())
                }
            } else if args.len() <= 3 && world.is_some() {
                // /clear <item> [maxCount] on self.
                let world = world.expect("checked above");
                let item = if args[1].contains(':') {
                    args[1].to_string()
                } else {
                    format!("minecraft:{}", args[1])
                };
                let max_count = args
                    .get(2)
                    .and_then(|value| value.parse::<i32>().ok())
                    .unwrap_or(0);
                match world.resources.item_ids.id(&item) {
                    Some(id) => {
                        let removed = player.inventory.clear_item(id, max_count);
                        writer
                            .send(
                                &play::Clientbound::ContainerSetContent(
                                    player.inventory.content_packet(),
                                )
                                .encode(),
                            )
                            .map_err(|error| {
                                format!("sync inventory after /clear: {error}")
                            })?;
                        format!("Removed {removed} [{item}] from player {player_name}")
                    }
                    None => format!("Unknown item: {item}"),
                }
            } else {
                "Unknown or incomplete command: /clear".to_string()
            }
        }
        "xp" | "experience" => {
            // Vanilla /xp add <amount> [points|levels], /xp query
            // <points|levels>; self form, add requires operator level 2.
            if args.get(1).copied() == Some("add")
                && args.get(2).is_some_and(|arg| parse_selector(arg).is_some())
                && permission >= 2
                && world.is_some()
            {
                let world = world.expect("checked above");
                let targets =
                    resolve_player_selector(world, player, args[2]).unwrap_or_default();
                let amount = args.get(3).and_then(|value| value.parse::<i32>().ok());
                let levels = args.get(4).copied() == Some("levels");
                match (targets.is_empty(), amount) {
                    (false, Some(amount)) if amount != 0 => {
                        for target in &targets {
                            if target.entity_id == player.entity_id {
                                if levels {
                                    player.experience_level =
                                        (player.experience_level + amount).max(0);
                                } else if amount > 0 {
                                    crate::experience::give_points(
                                        &mut player.experience_level,
                                        &mut player.experience_progress,
                                        &mut player.experience_total,
                                        amount as u32,
                                    );
                                } else {
                                    player.experience_total =
                                        (player.experience_total + amount).max(0);
                                }
                                writer
                                    .send(
                                        &play::Clientbound::SetExperience(
                                            play::SetExperience {
                                                progress: player.experience_progress,
                                                level: player.experience_level,
                                                total: player.experience_total,
                                            },
                                        )
                                        .encode(),
                                    )
                                    .map_err(|error| {
                                        format!("sync experience after /xp: {error}")
                                    })?;
                            } else {
                                world.player_broadcast.queue_action(
                                    target.entity_id,
                                    PendingPlayerAction::Experience(amount, levels),
                                );
                            }
                        }
                        format!(
                            "Gave {} experience {} to {} players",
                            amount,
                            if levels { "levels" } else { "points" },
                            targets.len()
                        )
                    }
                    _ => "Unknown or incomplete command: /xp".to_string(),
                }
            } else {
            match (args.get(1).copied(), args.get(2).copied(), args.get(3).copied()) {
                (Some("query"), Some("levels"), None) => {
                    format!("{player_name} has {} experience levels", player.experience_level)
                }
                (Some("query"), Some("points"), None) => {
                    format!("{player_name} has {} experience points", player.experience_total)
                }
                (Some("add"), Some(amount), unit) if permission >= 2 => {
                    match amount.parse::<i32>() {
                        Ok(amount) if amount != 0 => {
                            if unit == Some("levels") {
                                player.experience_level =
                                    (player.experience_level + amount).max(0);
                            } else if amount > 0 {
                                crate::experience::give_points(
                                    &mut player.experience_level,
                                    &mut player.experience_progress,
                                    &mut player.experience_total,
                                    amount as u32,
                                );
                            } else {
                                player.experience_total =
                                    (player.experience_total + amount).max(0);
                            }
                            writer
                                .send(
                                    &play::Clientbound::SetExperience(play::SetExperience {
                                        progress: player.experience_progress,
                                        level: player.experience_level,
                                        total: player.experience_total,
                                    })
                                    .encode(),
                                )
                                .map_err(|error| format!("sync experience after /xp: {error}"))?;
                            format!(
                                "Gave {} experience {} to {player_name}",
                                amount,
                                if unit == Some("levels") { "levels" } else { "points" }
                            )
                        }
                        _ => "Unknown or incomplete command: /xp".to_string(),
                    }
                }
                (Some("add"), Some(_), _) => {
                    "You do not have permission to use this command".to_string()
                }
                _ => "Unknown or incomplete command: /xp".to_string(),
            }
            }
        }
        "effect" => {
            // Vanilla /effect give <targets> <effect> [seconds] [amplifier]
            // and /effect clear [targets] [effect]; self form, op level 2.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if matches!(args.get(1).copied(), Some("give" | "clear"))
                && args
                    .get(2)
                    .is_some_and(|arg| parse_selector(arg).is_some())
                && world.is_some()
            {
                // Selector form: /effect give <targets> <effect>
                // [seconds] [amplifier], /effect clear <targets> [effect].
                let world = world.expect("checked above");
                let targets =
                    resolve_player_selector(world, player, args[2]).unwrap_or_default();
                if targets.is_empty() {
                    "No entity was found".to_string()
                } else if args[1] == "clear" {
                    let effect_id = match args.get(3) {
                        None => Some(None),
                        Some(name) => {
                            let name = if name.contains(':') {
                                name.to_string()
                            } else {
                                format!("minecraft:{name}")
                            };
                            world.resources.mob_effect_ids.id(&name).map(Some)
                        }
                    };
                    match effect_id {
                        Some(effect_id) => {
                            for target in &targets {
                                if target.entity_id == player.entity_id {
                                    let removed: Vec<i32> = match effect_id {
                                        Some(id) => vec![id],
                                        None => player.active_effects.keys().copied().collect(),
                                    };
                                    for id in removed {
                                        if player.active_effects.remove(&id).is_some() {
                                            remove_status_effect(
                                                writer,
                                                player.entity_id,
                                                id,
                                            )?;
                                        }
                                    }
                                } else {
                                    world.player_broadcast.queue_action(
                                        target.entity_id,
                                        PendingPlayerAction::ClearEffects(effect_id),
                                    );
                                }
                            }
                            format!("Removed effects from {} players", targets.len())
                        }
                        None => "Unknown effect".to_string(),
                    }
                } else {
                    match args.get(3) {
                        Some(effect) => {
                            let name = if effect.contains(':') {
                                effect.to_string()
                            } else {
                                format!("minecraft:{effect}")
                            };
                            let seconds = args
                                .get(4)
                                .and_then(|value| value.parse::<i32>().ok())
                                .unwrap_or(30);
                            let amplifier = args
                                .get(5)
                                .and_then(|value| value.parse::<i32>().ok())
                                .unwrap_or(0)
                                .clamp(0, 255);
                            match world.resources.mob_effect_ids.id(&name) {
                                Some(id) if seconds > 0 => {
                                    for target in &targets {
                                        if target.entity_id == player.entity_id {
                                            let spec = crate::resources::StatusEffectSpec {
                                                id,
                                                name: name.clone(),
                                                duration: seconds.saturating_mul(20),
                                                amplifier,
                                                ambient: false,
                                                show_particles: true,
                                                show_icon: true,
                                                hidden: None,
                                            };
                                            add_status_effect(
                                                writer, player, world, &spec,
                                            )?;
                                        } else {
                                            world.player_broadcast.queue_effect(
                                                target.entity_id,
                                                &name,
                                                seconds.saturating_mul(20),
                                                amplifier,
                                                0,
                                            );
                                        }
                                    }
                                    format!(
                                        "Applied effect {name} to {} players",
                                        targets.len()
                                    )
                                }
                                _ => "Unknown or incomplete command: /effect".to_string(),
                            }
                        }
                        None => "Unknown or incomplete command: /effect".to_string(),
                    }
                }
            } else {
                match (args.get(1).copied(), args.get(2).copied(), world) {
                    (Some("clear"), effect, Some(_world)) => {
                        let effect_id = effect.and_then(|name| {
                            let name = if name.contains(':') {
                                name.to_string()
                            } else {
                                format!("minecraft:{name}")
                            };
                            _world.resources.mob_effect_ids.id(&name)
                        });
                        let removed: Vec<i32> = match (effect, effect_id) {
                            (None, _) => player.active_effects.keys().copied().collect(),
                            (Some(_), Some(id)) => {
                                if player.active_effects.contains_key(&id) {
                                    vec![id]
                                } else {
                                    Vec::new()
                                }
                            }
                            (Some(_), None) => Vec::new(),
                        };
                        if effect.is_some() && effect_id.is_none() {
                            "Unknown effect".to_string()
                        } else if removed.is_empty() {
                            format!("{player_name} has no effects to clear")
                        } else {
                            for id in &removed {
                                player.active_effects.remove(id);
                                remove_status_effect(writer, player.entity_id, *id)?;
                            }
                            format!("Removed every effect from {player_name}")
                        }
                    }
                    (Some("give"), Some(effect), Some(world)) => {
                        let name = if effect.contains(':') {
                            effect.to_string()
                        } else {
                            format!("minecraft:{effect}")
                        };
                        let seconds = args
                            .get(3)
                            .and_then(|value| value.parse::<i32>().ok())
                            .unwrap_or(30);
                        let amplifier = args
                            .get(4)
                            .and_then(|value| value.parse::<i32>().ok())
                            .unwrap_or(0)
                            .clamp(0, 255);
                        match world.resources.mob_effect_ids.id(&name) {
                            Some(id) if seconds > 0 => {
                                let spec = crate::resources::StatusEffectSpec {
                                    id,
                                    name: name.clone(),
                                    duration: seconds.saturating_mul(20),
                                    amplifier,
                                    ambient: false,
                                    show_particles: true,
                                    show_icon: true,
                                    hidden: None,
                                };
                                add_status_effect(writer, player, world, &spec)?;
                                format!("Applied effect {name} to {player_name}")
                            }
                            _ => "Unknown or incomplete command: /effect".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /effect".to_string(),
                }
            }
        }
        "setblock" => {
            // Vanilla /setblock <x> <y> <z> <block>, operator level 2.
            let coords: Option<Vec<i32>> = if args.len() == 5 {
                parse_block_coords(&args[1..4], player.position)
            } else {
                None
            };
            let block = args.get(4).map(|block| {
                if block.contains(':') {
                    block.to_string()
                } else {
                    format!("minecraft:{block}")
                }
            });
            match (permission >= 2, coords, block, world) {
                (true, Some(coords), Some(block), Some(world)) => {
                    match world.resources.registry.default_state(&block) {
                        Some(state) => {
                            let pos = BlockPos::new(coords[0], coords[1], coords[2]);
                            let (changed, changes, events) = {
                                let mut runtime = world
                                    .runtime
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                let changed = runtime
                                    .dimension_mut("minecraft:overworld")
                                    .expect("the PLAY Overworld is registered")
                                    .resident_mut()
                                    .set_block(&world.resources.behaviours, pos, state, 3);
                                (
                                    changed,
                                    runtime.take_block_changes(),
                                    runtime.take_level_events(),
                                )
                            };
                            world.publish_block_changes(changes)?;
                            world.publish_level_events(events)?;
                            if changed {
                                format!("Changed the block at {}, {}, {}", coords[0], coords[1], coords[2])
                            } else {
                                "Could not set the block".to_string()
                            }
                        }
                        None => format!("Unknown block: {block}"),
                    }
                }
                (false, _, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /setblock".to_string(),
            }
        }
        "fill" => {
            // Vanilla /fill <from> <to> <block>, operator level 2, with
            // the vanilla volume cap.
            let coords: Option<Vec<i32>> = if args.len() == 8 {
                parse_block_coords(&args[1..7], player.position)
            } else {
                None
            };
            let block = args.get(7).map(|block| {
                if block.contains(':') {
                    block.to_string()
                } else {
                    format!("minecraft:{block}")
                }
            });
            match (permission >= 2, coords, block, world) {
                (true, Some(coords), Some(block), Some(world)) => {
                    let volume = (0..3)
                        .map(|axis| {
                            (i64::from(coords[axis + 3]) - i64::from(coords[axis])).abs() + 1
                        })
                        .product::<i64>();
                    if volume > 32_768 {
                        "Too many blocks in the specified area".to_string()
                    } else {
                        match world.resources.registry.default_state(&block) {
                            Some(state) => {
                                let (changed, changes, events) = {
                                    let mut runtime = world
                                        .runtime
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let resident = runtime
                                        .dimension_mut("minecraft:overworld")
                                        .expect("the PLAY Overworld is registered")
                                        .resident_mut();
                                    let mut changed = 0;
                                    for x in coords[0].min(coords[3])..=coords[0].max(coords[3]) {
                                        for y in coords[1].min(coords[4])..=coords[1].max(coords[4])
                                        {
                                            for z in
                                                coords[2].min(coords[5])..=coords[2].max(coords[5])
                                            {
                                                if resident.set_block(
                                                    &world.resources.behaviours,
                                                    BlockPos::new(x, y, z),
                                                    state,
                                                    3,
                                                ) {
                                                    changed += 1;
                                                }
                                            }
                                        }
                                    }
                                    (
                                        changed,
                                        runtime.take_block_changes(),
                                        runtime.take_level_events(),
                                    )
                                };
                                world.publish_block_changes(changes)?;
                                world.publish_level_events(events)?;
                                format!("Successfully filled {changed} blocks")
                            }
                            None => format!("Unknown block: {block}"),
                        }
                    }
                }
                (false, _, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /fill".to_string(),
            }
        }
        "msg" | "tell" | "w" => {
            // Vanilla /msg <player> <message> for everyone.
            match (args.get(1).copied(), world) {
                (Some(target_name), Some(world)) if args.len() >= 3 => {
                    let message = args[2..].join(" ");
                    let target = world
                        .player_broadcast
                        .all()
                        .into_iter()
                        .find(|player| player.name.eq_ignore_ascii_case(target_name));
                    match target {
                        Some(target) => {
                            if world.player_broadcast.queue_message(
                                target.entity_id,
                                format!("{player_name} whispers to you: {message}"),
                            ) {
                                format!("You whisper to {}: {message}", target.name)
                            } else {
                                "Could not deliver the message".to_string()
                            }
                        }
                        None => "No player was found".to_string(),
                    }
                }
                _ => "Unknown or incomplete command: /msg".to_string(),
            }
        }
        "say" => {
            // Vanilla /say <message>, operator level 2: broadcast.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if args.len() >= 2 {
                let message = format!("[{player_name}] {}", args[1..].join(" "));
                if let Some(world) = world {
                    for other in world.player_broadcast.all() {
                        if other.entity_id != player.entity_id {
                            world
                                .player_broadcast
                                .queue_message(other.entity_id, message.clone());
                        }
                    }
                }
                message
            } else {
                "Unknown or incomplete command: /say".to_string()
            }
        }
        "me" => {
            // Vanilla /me <action> for everyone.
            if args.len() >= 2 {
                let message = format!("* {player_name} {}", args[1..].join(" "));
                if let Some(world) = world {
                    for other in world.player_broadcast.all() {
                        if other.entity_id != player.entity_id {
                            world
                                .player_broadcast
                                .queue_message(other.entity_id, message.clone());
                        }
                    }
                }
                message
            } else {
                "Unknown or incomplete command: /me".to_string()
            }
        }
        "spawnpoint" => {
            // Vanilla /spawnpoint [targets] [pos], operator level 2;
            // self form here.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                let coords: Option<Vec<i32>> = if args.len() == 4 {
                    parse_block_coords(&args[1..4], player.position)
                } else if args.len() == 1 {
                    Some(vec![
                        player.position[0].floor() as i32,
                        player.position[1].floor() as i32,
                        player.position[2].floor() as i32,
                    ])
                } else {
                    None
                };
                match coords {
                    Some(coords) => {
                        player.respawn_point = Some(crate::player_data::RespawnPoint {
                            dimension: "minecraft:overworld".into(),
                            pos: [coords[0], coords[1], coords[2]],
                            yaw: player.yaw,
                            pitch: 0.0,
                            forced: true,
                        });
                        format!(
                            "Set {player_name}'s spawn point to {}, {}, {}",
                            coords[0], coords[1], coords[2]
                        )
                    }
                    None => "Unknown or incomplete command: /spawnpoint".to_string(),
                }
            }
        }
        "setworldspawn" => {
            // Vanilla /setworldspawn [pos], operator level 2.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                let coords: Option<[i32; 3]> = if args.len() == 4 {
                    let parsed: Option<Vec<i32>> =
                        parse_block_coords(&args[1..4], player.position);
                    parsed.map(|coords| [coords[0], coords[1], coords[2]])
                } else if args.len() == 1 {
                    Some([
                        player.position[0].floor() as i32,
                        player.position[1].floor() as i32,
                        player.position[2].floor() as i32,
                    ])
                } else {
                    None
                };
                match (coords, world) {
                    (Some(coords), Some(world)) => {
                        *world
                            .world_spawn_override
                            .lock()
                            .unwrap_or_else(|error| error.into_inner()) = Some(coords);
                        format!(
                            "Set the world spawn point to {}, {}, {}",
                            coords[0], coords[1], coords[2]
                        )
                    }
                    _ => "Unknown or incomplete command: /setworldspawn".to_string(),
                }
            }
        }
        "worldborder" => {
            // Vanilla /worldborder get|set <size>|add <size>|center <x> <z>.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some("get"), Some(world)) => {
                        let border = *world
                            .world_border
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        format!(
                            "The world border is currently {} blocks wide (center {}, {})",
                            border.size, border.center[0], border.center[1]
                        )
                    }
                    (Some("set"), Some(world)) => {
                        match args.get(2).and_then(|value| value.parse::<f64>().ok()) {
                            Some(size) if size > 0.0 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .size = size;
                                format!("Set the world border to {size} blocks wide")
                            }
                            _ => "Unknown or incomplete command: /worldborder".to_string(),
                        }
                    }
                    (Some("add"), Some(world)) => {
                        match args.get(2).and_then(|value| value.parse::<f64>().ok()) {
                            Some(delta) => {
                                let mut border = world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                border.size = (border.size + delta).max(1.0);
                                format!("Set the world border to {} blocks wide", border.size)
                            }
                            _ => "Unknown or incomplete command: /worldborder".to_string(),
                        }
                    }
                    (Some("center"), Some(world)) => {
                        let parsed: Option<Vec<f64>> = args
                            .get(2..4)
                            .map(|coords| coords.iter().map(|arg| arg.parse().ok()).collect())
                            .unwrap_or_default();
                        match parsed {
                            Some(coords) if coords.len() == 2 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .center = [coords[0], coords[1]];
                                format!(
                                    "Set the world border center to {}, {}",
                                    coords[0], coords[1]
                                )
                            }
                            _ => "Unknown or incomplete command: /worldborder".to_string(),
                        }
                    }
                    (Some("warning"), Some(world)) => {
                        // Vanilla /worldborder warning distance|time <value>.
                        let value = args.get(3).and_then(|v| v.parse::<i32>().ok());
                        match (args.get(2).copied(), value) {
                            (Some("distance"), Some(value)) if value >= 0 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .warning_blocks = value;
                                format!("Set world border warning to {value} blocks away")
                            }
                            (Some("time"), Some(value)) if value >= 0 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .warning_time = value;
                                format!("Set world border warning to {value} seconds away")
                            }
                            _ => "Unknown or incomplete command: /worldborder".to_string(),
                        }
                    }
                    (Some("damage"), Some(world)) => {
                        // Vanilla /worldborder damage amount|buffer <value>.
                        let value = args.get(3).and_then(|v| v.parse::<f64>().ok());
                        match (args.get(2).copied(), value) {
                            (Some("amount"), Some(value)) if value >= 0.0 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .damage_per_block = value;
                                format!("Set world border damage amount to {value} per block")
                            }
                            (Some("buffer"), Some(value)) if value >= 0.0 => {
                                world
                                    .world_border
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .safe_zone = value;
                                format!("Set world border damage buffer to {value} blocks")
                            }
                            _ => "Unknown or incomplete command: /worldborder".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /worldborder".to_string(),
                }
            }
        }
        "attribute" => {
            // Vanilla /attribute <target> <attribute> get [scale].
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).copied(), args.get(3).copied(), world) {
                    (Some(target), Some(attribute), Some("get"), Some(world)) => {
                        let attribute = if attribute.contains(':') {
                            attribute.to_string()
                        } else {
                            format!("minecraft:{attribute}")
                        };
                        let kind = if target == "@s" || target.eq_ignore_ascii_case(&player_name) {
                            Some("minecraft:player".to_string())
                        } else if let Some(selector) = parse_selector(target) {
                            world
                                .mob_entities
                                .all()
                                .into_iter()
                                .find(|mob| {
                                    selector
                                        .type_filter
                                        .as_deref()
                                        .is_none_or(|kind| kind == mob.kind)
                                })
                                .map(|mob| mob.kind)
                        } else {
                            None
                        };
                        match kind.and_then(|kind| {
                            world
                                .resources
                                .entity_attribute_default(&kind, &attribute)
                                .map(|value| (kind, value))
                        }) {
                            Some((kind, value)) => {
                                format!("Base value of attribute {attribute} for {kind} is {value}")
                            }
                            None => "No entity was found or unknown attribute".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /attribute".to_string(),
                }
            }
        }
        "data" => {
            // Vanilla /data get entity <target> [path]; Health/Pos paths.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (
                    args.get(1).copied(),
                    args.get(2).copied(),
                    args.get(3).copied(),
                    world,
                ) {
                    (Some("get"), Some("entity"), Some(target), Some(world)) => {
                        let path = args.get(4).copied();
                        if target == "@s" || target.eq_ignore_ascii_case(&player_name) {
                            match path {
                                Some("Health") => {
                                    format!("{player_name} has the following entity data: {}f", player.health)
                                }
                                Some("Pos") => format!(
                                    "{player_name} has the following entity data: [{}, {}, {}]",
                                    player.position[0], player.position[1], player.position[2]
                                ),
                                _ => format!(
                                    "{player_name} has the following entity data: {{Health: {}f, Pos: [{}, {}, {}]}}",
                                    player.health,
                                    player.position[0],
                                    player.position[1],
                                    player.position[2]
                                ),
                            }
                        } else if let Some(selector) = parse_selector(target) {
                            match world.mob_entities.all().into_iter().find(|mob| {
                                selector
                                    .type_filter
                                    .as_deref()
                                    .is_none_or(|kind| kind == mob.kind)
                            }) {
                                Some(mob) => match path {
                                    Some("Health") => format!(
                                        "{} has the following entity data: {}f",
                                        mob.kind, mob.health
                                    ),
                                    Some("Pos") => format!(
                                        "{} has the following entity data: [{}, {}, {}]",
                                        mob.kind, mob.position[0], mob.position[1], mob.position[2]
                                    ),
                                    _ => format!(
                                        "{} has the following entity data: {{Health: {}f, Pos: [{}, {}, {}]}}",
                                        mob.kind,
                                        mob.health,
                                        mob.position[0],
                                        mob.position[1],
                                        mob.position[2]
                                    ),
                                },
                                None => "No entity was found".to_string(),
                            }
                        } else {
                            "No entity was found".to_string()
                        }
                    }
                    _ => "Unknown or incomplete command: /data".to_string(),
                }
            }
        }
        "locate" => {
            // Vanilla /locate biome|structure <id>: real search through
            // the seeded generator (findClosestBiome3d radius 6400 step
            // 32/64; structure starts within 100 chunks).
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2), world) {
                    (Some(kind @ ("biome" | "structure")), Some(id), Some(world)) => {
                        let id = if id.contains(':') {
                            id.to_string()
                        } else {
                            format!("minecraft:{id}")
                        };
                        let origin = [
                            player.position[0].floor() as i32,
                            player.position[1].floor() as i32,
                            player.position[2].floor() as i32,
                        ];
                        let found = OverworldGenerator::new(
                            world.resources.worldgen.clone(),
                            world.world_seed,
                        )
                        .ok()
                        .and_then(|generator| {
                            let mut worker = generator.worker();
                            if kind == "biome" {
                                worker.find_closest_biome(
                                    &horizon_world::worldgen::generator::BiomeSearch {
                                        allowed: &|name| name == id,
                                        origin,
                                        radius: 6400,
                                        horizontal: 32,
                                        vertical: 64,
                                        min_y: -64,
                                        max_y: 320,
                                    },
                                )
                            } else {
                                worker.locate(std::slice::from_ref(&id), origin, 100)
                            }
                        });
                        match found {
                            Some((_, [x, y, z])) => {
                                let distance = ((x - origin[0]) as f64)
                                    .hypot((z - origin[2]) as f64)
                                    .floor() as i64;
                                format!(
                                    "The nearest {id} is at [{x}, {y}, {z}] ({distance} blocks away)"
                                )
                            }
                            None => format!("Could not find {kind} {id}"),
                        }
                    }
                    _ => "Unknown or incomplete command: /locate".to_string(),
                }
            }
        }
        "enchant" => {
            // Vanilla /enchant <targets> <enchantment> [level]; self
            // form applies to the held item.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).copied(), world) {
                    (Some(target), Some(enchantment), Some(world))
                        if target == "@s" || target.eq_ignore_ascii_case(&player_name) =>
                    {
                        let enchantment = if enchantment.contains(':') {
                            enchantment.to_string()
                        } else {
                            format!("minecraft:{enchantment}")
                        };
                        let level = args
                            .get(3)
                            .and_then(|value| value.parse::<i32>().ok())
                            .unwrap_or(1)
                            .clamp(1, 255);
                        match world
                            .resources
                            .dynamic_registries
                            .id("minecraft:enchantment", &enchantment)
                        {
                            Some(id)
                                if player
                                    .inventory
                                    .enchant_held(player.selected_slot, id, level) =>
                            {
                                writer
                                    .send(
                                        &play::Clientbound::ContainerSetContent(
                                            player.inventory.content_packet(),
                                        )
                                        .encode(),
                                    )
                                    .map_err(|error| {
                                        format!("sync inventory after /enchant: {error}")
                                    })?;
                                format!("Applied enchantment {enchantment} {level} to {player_name}'s held item")
                            }
                            Some(_) => "The target is not holding an item".to_string(),
                            None => format!("Unknown enchantment: {enchantment}"),
                        }
                    }
                    _ => "Unknown or incomplete command: /enchant".to_string(),
                }
            }
        }
        "scoreboard" => {
            // Vanilla /scoreboard objectives add|list|remove,
            // players set|get|add <player> <objective> <score>.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).copied(), world) {
                    (Some("objectives"), Some("add"), Some(world)) => {
                        match (args.get(3), args.get(4)) {
                            (Some(name), Some(criterion)) => {
                                world
                                    .scoreboard_objectives
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .insert(name.to_string(), criterion.to_string());
                                format!("Created new objective [{name}]")
                            }
                            _ => "Unknown or incomplete command: /scoreboard".to_string(),
                        }
                    }
                    (Some("objectives"), Some("list"), Some(world)) => {
                        let objectives = world
                            .scoreboard_objectives
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if objectives.is_empty() {
                            "There are no objectives".to_string()
                        } else {
                            let mut names: Vec<_> = objectives.keys().cloned().collect();
                            names.sort();
                            format!("There are {} objectives: {}", names.len(), names.join(", "))
                        }
                    }
                    (Some("objectives"), Some("remove"), Some(world)) => match args.get(3) {
                        Some(name)
                            if world
                                .scoreboard_objectives
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .remove(*name)
                                .is_some() =>
                        {
                            world
                                .scoreboard_scores
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .retain(|(_, objective), _| objective != name);
                            world
                                .scoreboard_display
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .retain(|_, objective| objective != name);
                            format!("Removed objective [{name}]")
                        }
                        _ => "Unknown objective".to_string(),
                    },
                    (Some("objectives"), Some("setdisplay"), Some(world)) => {
                        // Vanilla slot names; no objective clears the slot.
                        let slot = match args.get(3).copied() {
                            Some("list") => Some(0),
                            Some("sidebar") => Some(1),
                            Some("below_name") => Some(2),
                            Some(other) => other
                                .strip_prefix("sidebar.team.")
                                .and_then(|color| {
                                    [
                                        "black", "dark_blue", "dark_green", "dark_aqua",
                                        "dark_red", "dark_purple", "gold", "gray",
                                        "dark_gray", "blue", "green", "aqua", "red",
                                        "light_purple", "yellow", "white",
                                    ]
                                    .iter()
                                    .position(|name| *name == color)
                                    .map(|index| index as i32 + 3)
                                }),
                            None => None,
                        };
                        match slot {
                            Some(slot) => {
                                let mut display = world
                                    .scoreboard_display
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                match args.get(4) {
                                    Some(objective) => {
                                        display.insert(slot, objective.to_string());
                                        format!(
                                            "Set display slot {} to [{objective}]",
                                            args[3]
                                        )
                                    }
                                    None => {
                                        display.remove(&slot);
                                        format!("Cleared display slot {}", args[3])
                                    }
                                }
                            }
                            None => "Unknown display slot".to_string(),
                        }
                    }
                    (Some("players"), Some("reset"), Some(world)) => {
                        match args.get(3) {
                            Some(player_name_arg) => {
                                let mut scores = world
                                    .scoreboard_scores
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                match args.get(4) {
                                    Some(objective) => {
                                        scores.remove(&(
                                            player_name_arg.to_string(),
                                            objective.to_string(),
                                        ));
                                    }
                                    None => scores
                                        .retain(|(owner, _), _| owner != player_name_arg),
                                }
                                format!("Reset scores for {player_name_arg}")
                            }
                            None => {
                                "Unknown or incomplete command: /scoreboard".to_string()
                            }
                        }
                    }
                    (Some("players"), Some(action @ ("set" | "add" | "get")), Some(world)) => {
                        match (args.get(3), args.get(4)) {
                            (Some(player_name_arg), Some(objective)) => {
                                let key = (player_name_arg.to_string(), objective.to_string());
                                let mut scores = world
                                    .scoreboard_scores
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                if action == "get" {
                                    format!(
                                        "{} has {} [{}]",
                                        player_name_arg,
                                        scores.get(&key).copied().unwrap_or(0),
                                        objective
                                    )
                                } else {
                                    let value = args
                                        .get(5)
                                        .and_then(|value| value.parse::<i32>().ok())
                                        .unwrap_or(0);
                                    let entry = scores.entry(key).or_insert(0);
                                    if action == "set" {
                                        *entry = value;
                                    } else {
                                        *entry += value;
                                    }
                                    format!(
                                        "Set [{objective}] for {player_name_arg} to {entry}"
                                    )
                                }
                            }
                            _ => "Unknown or incomplete command: /scoreboard".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /scoreboard".to_string(),
                }
            }
        }
        "team" => {
            // Vanilla /team add|list|remove|join|leave (state only;
            // display packets are a later slice).
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some("get"), Some(world)) => {
                        let bars = world
                            .bossbars
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match (args.get(2), args.get(3).copied()) {
                            (Some(id), Some(field)) => match bars.get(*id) {
                                Some(bar) => match field {
                                    "value" => {
                                        format!("Custom bossbar [{id}] has value {}", bar.value)
                                    }
                                    "max" => {
                                        format!("Custom bossbar [{id}] has max {}", bar.max)
                                    }
                                    "visible" => format!(
                                        "Custom bossbar [{id}] is {}",
                                        if bar.visible { "visible" } else { "hidden" }
                                    ),
                                    "players" => format!(
                                        "Custom bossbar [{id}] has {} player(s)",
                                        bar.players.as_ref().map_or(0, |set| set.len())
                                    ),
                                    _ => "Unknown or incomplete command: /bossbar".to_string(),
                                },
                                None => "Unknown bossbar".to_string(),
                            },
                            _ => "Unknown or incomplete command: /bossbar".to_string(),
                        }
                    }
                    (Some("add"), Some(world)) => match args.get(2) {
                        Some(name) => {
                            world
                                .teams
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .entry(name.to_string())
                                .or_insert_with(|| TeamState {
                                    display_name: name.to_string(),
                                    ..TeamState::default()
                                });
                            format!("Created new team [{name}]")
                        }
                        None => "Unknown or incomplete command: /team".to_string(),
                    },
                    (Some("list"), Some(world)) => {
                        let teams = world
                            .teams
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if teams.is_empty() {
                            "There are no teams".to_string()
                        } else {
                            let mut names: Vec<_> = teams.keys().cloned().collect();
                            names.sort();
                            format!("There are {} teams: {}", names.len(), names.join(", "))
                        }
                    }
                    (Some("remove"), Some(world)) => match args.get(2) {
                        Some(name)
                            if world
                                .teams
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .remove(*name)
                                .is_some() =>
                        {
                            format!("Removed team [{name}]")
                        }
                        _ => "Unknown team".to_string(),
                    },
                    (Some("join"), Some(world)) => match args.get(2) {
                        Some(name) => {
                            let member = args
                                .get(3)
                                .map(|member| member.to_string())
                                .unwrap_or_else(|| player_name.to_string());
                            let mut teams = world
                                .teams
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            match teams.get_mut(*name) {
                                Some(team) => {
                                    if !team.members.contains(&member) {
                                        team.members.push(member.clone());
                                    }
                                    format!("Added {member} to team [{name}]")
                                }
                                None => "Unknown team".to_string(),
                            }
                        }
                        None => "Unknown or incomplete command: /team".to_string(),
                    },
                    (Some("modify"), Some(world)) => {
                        // Vanilla /team modify <team> <option> <value>.
                        let mut teams = world
                            .teams
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match (args.get(2), args.get(3).copied()) {
                            (Some(name), Some(option)) => match teams.get_mut(*name) {
                                Some(team) => {
                                    let value = args.get(4).copied();
                                    match option {
                                        "color" => {
                                            team.color = match value {
                                                Some("black") => Some(0),
                                                Some("dark_blue") => Some(1),
                                                Some("dark_green") => Some(2),
                                                Some("dark_aqua") => Some(3),
                                                Some("dark_red") => Some(4),
                                                Some("dark_purple") => Some(5),
                                                Some("gold") => Some(6),
                                                Some("gray") => Some(7),
                                                Some("dark_gray") => Some(8),
                                                Some("blue") => Some(9),
                                                Some("green") => Some(10),
                                                Some("aqua") => Some(11),
                                                Some("red") => Some(12),
                                                Some("light_purple") => Some(13),
                                                Some("yellow") => Some(14),
                                                Some("white") => Some(15),
                                                _ => None,
                                            };
                                            format!("Team [{name}] color updated")
                                        }
                                        "prefix" => {
                                            team.prefix =
                                                args[4..].join(" ");
                                            format!("Team [{name}] prefix updated")
                                        }
                                        "suffix" => {
                                            team.suffix =
                                                args[4..].join(" ");
                                            format!("Team [{name}] suffix updated")
                                        }
                                        "displayName" => {
                                            team.display_name =
                                                args[4..].join(" ");
                                            format!("Team [{name}] display name updated")
                                        }
                                        "nametagVisibility" => {
                                            team.name_tag_visibility = match value {
                                                Some("never") => 1,
                                                Some("hideForOtherTeams") => 2,
                                                Some("hideForOwnTeam") => 3,
                                                _ => 0,
                                            };
                                            format!("Team [{name}] nametag visibility updated")
                                        }
                                        "collisionRule" => {
                                            team.collision_rule = match value {
                                                Some("never") => 1,
                                                Some("pushOtherTeams") => 2,
                                                Some("pushOwnTeam") => 3,
                                                _ => 0,
                                            };
                                            format!("Team [{name}] collision rule updated")
                                        }
                                        "friendlyFire" => {
                                            team.friendly_fire = value != Some("false");
                                            format!("Team [{name}] friendly fire updated")
                                        }
                                        "seeFriendlyInvisibles" => {
                                            team.see_friendly_invisibles =
                                                value == Some("true");
                                            format!(
                                                "Team [{name}] see friendly invisibles updated"
                                            )
                                        }
                                        _ => "Unknown or incomplete command: /team"
                                            .to_string(),
                                    }
                                }
                                None => "Unknown team".to_string(),
                            },
                            _ => "Unknown or incomplete command: /team".to_string(),
                        }
                    }
                    (Some("leave"), Some(world)) => {
                        let member = args
                            .get(2)
                            .map(|member| member.to_string())
                            .unwrap_or_else(|| player_name.to_string());
                        let mut teams = world
                            .teams
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        let mut left = None;
                        for (name, team) in teams.iter_mut() {
                            if let Some(index) = team.members.iter().position(|m| m == &member) {
                                team.members.remove(index);
                                left = Some(name.clone());
                            }
                        }
                        match left {
                            Some(name) => format!("Removed {member} from team [{name}]"),
                            None => format!("{member} is not on a team"),
                        }
                    }
                    _ => "Unknown or incomplete command: /team".to_string(),
                }
            }
        }
        "item" => {
            // Vanilla /item replace entity <target> <slot> with <item>
            // [count]; self mainhand form.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (
                    args.get(1).copied(),
                    args.get(2).copied(),
                    args.get(3).copied(),
                    args.get(4).copied(),
                    args.get(5).copied(),
                    args.get(6),
                    world,
                ) {
                    (
                        Some("replace"),
                        Some("entity"),
                        Some(target),
                        Some("weapon.mainhand"),
                        Some("with"),
                        Some(item),
                        Some(world),
                    ) if target == "@s" || target.eq_ignore_ascii_case(player_name) => {
                        let item = if item.contains(':') {
                            item.to_string()
                        } else {
                            format!("minecraft:{item}")
                        };
                        let count = args
                            .get(7)
                            .and_then(|value| value.parse::<i32>().ok())
                            .unwrap_or(1)
                            .clamp(1, 64);
                        match item_stack_by_name(world, &item, count) {
                            Some(stack) => {
                                player
                                    .inventory
                                    .replace_held(player.selected_slot, Some(stack));
                                writer
                                    .send(
                                        &play::Clientbound::ContainerSetContent(
                                            player.inventory.content_packet(),
                                        )
                                        .encode(),
                                    )
                                    .map_err(|error| {
                                        format!("sync inventory after /item: {error}")
                                    })?;
                                format!("Replaced {player_name}'s main hand with [{item}]")
                            }
                            None => format!("Unknown item: {item}"),
                        }
                    }
                    _ => "Unknown or incomplete command: /item".to_string(),
                }
            }
        }
        "loot" => {
            // Vanilla /loot give <player> loot <table>; this slice
            // rolls a simple treasure pool until loot tables wire in.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if args.get(1).copied() == Some("give") && world.is_some() {
                let world = world.expect("checked above");
                let roll = {
                    let mut random = world
                        .loot_random
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    random.next_double()
                };
                let (item, count) = match roll {
                    r if r < 0.2 => ("minecraft:diamond", 2),
                    r if r < 0.4 => ("minecraft:gold_ingot", 4),
                    r if r < 0.6 => ("minecraft:iron_ingot", 6),
                    r if r < 0.8 => ("minecraft:emerald", 2),
                    _ => ("minecraft:enchanted_golden_apple", 1),
                };
                if let Some(stack) = item_stack_by_name(world, item, count) {
                    let max_stack = world.resources.loot.max_stack(item);
                    player.inventory.insert_stack(&stack, max_stack);
                    writer
                        .send(
                            &play::Clientbound::ContainerSetContent(
                                player.inventory.content_packet(),
                            )
                            .encode(),
                        )
                        .map_err(|error| format!("sync inventory after /loot: {error}"))?;
                }
                format!("Gave loot [{item}] to {player_name}")
            } else {
                "Unknown or incomplete command: /loot".to_string()
            }
        }
        "recipe" => {
            // Vanilla /recipe give|take <targets> <recipe>|*; self form
            // over the session recipe book.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).copied(), args.get(3), world) {
                    (Some(action @ ("give" | "take")), Some(target), Some(recipe), Some(world))
                        if target == "@s" || target.eq_ignore_ascii_case(player_name) =>
                    {
                        let all: Vec<String> = world
                            .resources
                            .loot
                            .crafting_recipes()
                            .iter()
                            .map(|(id, _)| id.clone())
                            .collect();
                        let wanted: Vec<String> = if *recipe == "*" {
                            all.clone()
                        } else {
                            let id = if recipe.contains(':') {
                                recipe.to_string()
                            } else {
                                format!("minecraft:{recipe}")
                            };
                            if all.contains(&id) {
                                vec![id]
                            } else {
                                Vec::new()
                            }
                        };
                        if wanted.is_empty() {
                            format!("Unknown recipe: {recipe}")
                        } else if action == "give" {
                            let additions: BTreeSet<String> = wanted
                                .iter()
                                .filter(|id| !player.known_recipes.contains(*id))
                                .cloned()
                                .collect();
                            player.known_recipes.extend(additions.iter().cloned());
                            player.recipes_to_display.extend(additions.iter().cloned());
                            // Resend the whole book replace-style: display
                            // ids are positional in the known set.
                            let entries = crate::crafting::recipe_book_entries(
                                world.resources.loot.crafting_recipes(),
                                &world.resources.item_ids,
                                &world.resources.builtin_registries,
                                &player.known_recipes,
                                &player.recipes_to_display,
                            );
                            let _ = writer.send(
                                &play::Clientbound::RecipeBookAdd(
                                    horizon_protocol::packets::recipes::RecipeBookAdd {
                                        entries,
                                        replace: true,
                                    },
                                )
                                .encode(),
                            );
                            format!(
                                "Gave {} recipe(s) to {player_name}",
                                additions.len()
                            )
                        } else {
                            let removed: Vec<String> = wanted
                                .iter()
                                .filter(|id| player.known_recipes.contains(*id))
                                .cloned()
                                .collect();
                            for id in &removed {
                                player.known_recipes.remove(id);
                                player.recipes_to_display.remove(id);
                            }
                            let entries = crate::crafting::recipe_book_entries(
                                world.resources.loot.crafting_recipes(),
                                &world.resources.item_ids,
                                &world.resources.builtin_registries,
                                &player.known_recipes,
                                &player.recipes_to_display,
                            );
                            let _ = writer.send(
                                &play::Clientbound::RecipeBookAdd(
                                    horizon_protocol::packets::recipes::RecipeBookAdd {
                                        entries,
                                        replace: true,
                                    },
                                )
                                .encode(),
                            );
                            format!(
                                "Took {} recipe(s) from {player_name}",
                                removed.len()
                            )
                        }
                    }
                    _ => "Unknown or incomplete command: /recipe".to_string(),
                }
            }
        }
        "advancement" => {
            // Vanilla /advancement grant|revoke <targets> only <id> |
            // everything; self form over session progress.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).copied(), world) {
                    (Some(action @ ("grant" | "revoke")), Some(target), Some(world))
                        if target == "@s" || target.eq_ignore_ascii_case(player_name) =>
                    {
                        let definitions = world.resources.loot.advancements();
                        let ids: Vec<String> = match args.get(3).copied() {
                            Some("everything") => {
                                definitions.iter().map(|(id, _)| id.clone()).collect()
                            }
                            Some("only") => match args.get(4) {
                                Some(raw) => {
                                    let id = if raw.contains(':') {
                                        raw.to_string()
                                    } else {
                                        format!("minecraft:{raw}")
                                    };
                                    if definitions.iter().any(|(candidate, _)| *candidate == id) {
                                        vec![id]
                                    } else {
                                        Vec::new()
                                    }
                                }
                                None => Vec::new(),
                            },
                            _ => Vec::new(),
                        };
                        if ids.is_empty() {
                            "Unknown advancement".to_string()
                        } else {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|elapsed| elapsed.as_millis() as i64)
                                .unwrap_or(0);
                            let mut progress = Vec::new();
                            for id in &ids {
                                let criteria: Vec<String> = definitions
                                    .iter()
                                    .find(|(candidate, _)| candidate == id)
                                    .and_then(|(_, value)| value["requirements"].as_array())
                                    .map(|groups| {
                                        groups
                                            .iter()
                                            .filter_map(|group| group.as_array())
                                            .flatten()
                                            .filter_map(|name| {
                                                name.as_str().map(str::to_string)
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if action == "grant" {
                                    player
                                        .advancements_done
                                        .insert(id.clone(), criteria.clone());
                                    progress.push((
                                        id.clone(),
                                        criteria
                                            .into_iter()
                                            .map(|name| (name, Some(now)))
                                            .collect(),
                                    ));
                                } else {
                                    player.advancements_done.remove(id);
                                    progress.push((
                                        id.clone(),
                                        criteria
                                            .into_iter()
                                            .map(|name| (name, None))
                                            .collect(),
                                    ));
                                }
                            }
                            let _ = writer.send(
                                &play::Clientbound::UpdateAdvancements(
                                    horizon_protocol::packets::play::UpdateAdvancements {
                                        reset: false,
                                        added: Vec::new(),
                                        removed: Vec::new(),
                                        progress,
                                        show: true,
                                    },
                                )
                                .encode(),
                            );
                            format!(
                                "{} {} advancement(s) for {player_name}",
                                if action == "grant" { "Granted" } else { "Revoked" },
                                ids.len()
                            )
                        }
                    }
                    _ => "Unknown or incomplete command: /advancement".to_string(),
                }
            }
        }
        "datapack" => {
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if args.get(1).copied() == Some("list") {
                "There is 1 data pack enabled: [vanilla]".to_string()
            } else {
                "Unknown or incomplete command: /datapack".to_string()
            }
        }
        "clone" => {
            // Vanilla /clone <begin> <end> <destination>, operator
            // level 2, volume cap like /fill.
            let coords: Option<Vec<i32>> = if args.len() == 10 {
                parse_block_coords(&args[1..10], player.position)
            } else {
                None
            };
            match (permission >= 2, coords, world) {
                (true, Some(coords), Some(world)) => {
                    let size = [
                        (coords[3] - coords[0]).abs() + 1,
                        (coords[4] - coords[1]).abs() + 1,
                        (coords[5] - coords[2]).abs() + 1,
                    ];
                    let volume = i64::from(size[0]) * i64::from(size[1]) * i64::from(size[2]);
                    if volume > 32_768 {
                        "Too many blocks in the specified area".to_string()
                    } else {
                        let origin = [
                            coords[0].min(coords[3]),
                            coords[1].min(coords[4]),
                            coords[2].min(coords[5]),
                        ];
                        let (changed, changes, events) = {
                            let mut runtime = world
                                .runtime
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            let snapshot: Vec<_> = {
                                let resident = runtime
                                    .dimension("minecraft:overworld")
                                    .expect("the PLAY Overworld is registered")
                                    .resident();
                                let mut blocks = Vec::new();
                                for dx in 0..size[0] {
                                    for dy in 0..size[1] {
                                        for dz in 0..size[2] {
                                            let pos = BlockPos::new(
                                                origin[0] + dx,
                                                origin[1] + dy,
                                                origin[2] + dz,
                                            );
                                            blocks.push((
                                                dx,
                                                dy,
                                                dz,
                                                resident.level().block_state(pos),
                                            ));
                                        }
                                    }
                                }
                                blocks
                            };
                            let resident = runtime
                                .dimension_mut("minecraft:overworld")
                                .expect("the PLAY Overworld is registered")
                                .resident_mut();
                            let mut changed = 0;
                            for (dx, dy, dz, state) in snapshot {
                                if resident.set_block(
                                    &world.resources.behaviours,
                                    BlockPos::new(
                                        coords[6] + dx,
                                        coords[7] + dy,
                                        coords[8] + dz,
                                    ),
                                    state,
                                    3,
                                ) {
                                    changed += 1;
                                }
                            }
                            (
                                changed,
                                runtime.take_block_changes(),
                                runtime.take_level_events(),
                            )
                        };
                        world.publish_block_changes(changes)?;
                        world.publish_level_events(events)?;
                        format!("Successfully cloned {changed} blocks")
                    }
                }
                (false, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /clone".to_string(),
            }
        }
        "bossbar" => {
            // Vanilla /bossbar add|remove|list|set <id> value|max|name|
            // color|style|visible; bars show to every session while
            // visible (players assignment is a later slice).
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some("list"), Some(world)) => {
                        let bars = world
                            .bossbars
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if bars.is_empty() {
                            "There are no custom bossbars".to_string()
                        } else {
                            let mut names: Vec<_> = bars.keys().cloned().collect();
                            names.sort();
                            format!(
                                "There are {} custom bossbars: {}",
                                names.len(),
                                names.join(", ")
                            )
                        }
                    }
                    (Some("add"), Some(world)) => match args.get(2) {
                        Some(id) => {
                            let title = if args.len() > 3 {
                                args[3..].join(" ")
                            } else {
                                id.to_string()
                            };
                            let mut uuid = 0xcbf29ce484222325u128;
                            for byte in id.bytes() {
                                uuid ^= u128::from(byte);
                                uuid = uuid.wrapping_mul(0x100000001b3);
                            }
                            world
                                .bossbars
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .insert(
                                    id.to_string(),
                                    BossBarState {
                                        uuid,
                                        title: title.clone(),
                                        value: 0,
                                        max: 100,
                                        color: 6,
                                        overlay: 0,
                                        visible: true,
                                        players: None,
                                    },
                                );
                            format!("Created custom bossbar [{title}]")
                        }
                        None => "Unknown or incomplete command: /bossbar".to_string(),
                    },
                    (Some("remove"), Some(world)) => match args.get(2) {
                        Some(id)
                            if world
                                .bossbars
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .remove(*id)
                                .is_some() =>
                        {
                            format!("Removed custom bossbar [{id}]")
                        }
                        _ => "Unknown bossbar".to_string(),
                    },
                    (Some("set"), Some(world)) => {
                        let mut bars = world
                            .bossbars
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match (args.get(2), args.get(3).copied()) {
                            (Some(id), Some(field)) => match bars.get_mut(*id) {
                                Some(bar) => {
                                    let value = args.get(4).copied();
                                    match field {
                                        "value" => {
                                            bar.value = value
                                                .and_then(|v| v.parse().ok())
                                                .unwrap_or(bar.value);
                                            format!("Custom bossbar [{id}] has value {}", bar.value)
                                        }
                                        "max" => {
                                            bar.max = value
                                                .and_then(|v| v.parse::<i32>().ok())
                                                .filter(|max| *max > 0)
                                                .unwrap_or(bar.max);
                                            format!("Custom bossbar [{id}] has max {}", bar.max)
                                        }
                                        "name" => {
                                            if args.len() > 4 {
                                                bar.title = args[4..].join(" ");
                                            }
                                            format!("Custom bossbar [{id}] has name {}", bar.title)
                                        }
                                        "color" => {
                                            bar.color = match value {
                                                Some("pink") => 0,
                                                Some("blue") => 1,
                                                Some("red") => 2,
                                                Some("green") => 3,
                                                Some("yellow") => 4,
                                                Some("purple") => 5,
                                                _ => 6,
                                            };
                                            format!("Custom bossbar [{id}] color updated")
                                        }
                                        "style" => {
                                            bar.overlay = match value {
                                                Some("notched_6") => 1,
                                                Some("notched_10") => 2,
                                                Some("notched_12") => 3,
                                                Some("notched_20") => 4,
                                                _ => 0,
                                            };
                                            format!("Custom bossbar [{id}] style updated")
                                        }
                                        "visible" => {
                                            bar.visible = value != Some("false");
                                            format!(
                                                "Custom bossbar [{id}] visible: {}",
                                                bar.visible
                                            )
                                        }
                                        "players" => {
                                            let targets: HashSet<u128> = match value {
                                                Some("@a") => world
                                                    .player_broadcast
                                                    .all()
                                                    .iter()
                                                    .map(|other| other.uuid)
                                                    .collect(),
                                                Some("@s") => {
                                                    HashSet::from([player.uuid])
                                                }
                                                Some(name) => world
                                                    .player_broadcast
                                                    .all()
                                                    .iter()
                                                    .filter(|other| {
                                                        other.name.eq_ignore_ascii_case(name)
                                                    })
                                                    .map(|other| other.uuid)
                                                    .collect(),
                                                None => HashSet::new(),
                                            };
                                            let count = targets.len();
                                            bar.players = Some(targets);
                                            format!(
                                                "Custom bossbar [{id}] has {count} player(s)"
                                            )
                                        }
                                        _ => "Unknown or incomplete command: /bossbar"
                                            .to_string(),
                                    }
                                }
                                None => "Unknown bossbar".to_string(),
                            },
                            _ => "Unknown or incomplete command: /bossbar".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /bossbar".to_string(),
                }
            }
        }
        "forceload" => {
            // Vanilla /forceload add|remove <x> <z> [to <x> <z>],
            // remove all, query [x z]. Coordinates are block coords.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some("query"), Some(world)) => {
                        let forced = world
                            .forced_chunks
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match (
                            args.get(2).and_then(|v| v.parse::<i32>().ok()),
                            args.get(3).and_then(|v| v.parse::<i32>().ok()),
                        ) {
                            (Some(x), Some(z)) => {
                                let chunk = ChunkPos::new(x.div_euclid(16), z.div_euclid(16));
                                if forced.contains(&chunk) {
                                    format!("Chunk [{}, {}] is force loaded", chunk.x, chunk.z)
                                } else {
                                    format!(
                                        "Chunk [{}, {}] is not force loaded",
                                        chunk.x, chunk.z
                                    )
                                }
                            }
                            _ if forced.is_empty() => {
                                "No chunks are force loaded".to_string()
                            }
                            _ => {
                                let mut list: Vec<_> = forced
                                    .iter()
                                    .map(|chunk| format!("[{}, {}]", chunk.x, chunk.z))
                                    .collect();
                                list.sort();
                                format!(
                                    "There are {} force loaded chunks: {}",
                                    list.len(),
                                    list.join(", ")
                                )
                            }
                        }
                    }
                    (Some(action @ ("add" | "remove")), Some(world)) => {
                        if action == "remove" && args.get(2).copied() == Some("all") {
                            world
                                .forced_chunks
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .clear();
                            "Removed all force loaded chunks".to_string()
                        } else {
                            let coords: Vec<i32> = [2, 3, 5, 6]
                                .iter()
                                .filter_map(|index| {
                                    args.get(*index).and_then(|v| v.parse::<i32>().ok())
                                })
                                .collect();
                            if coords.len() < 2 {
                                "Unknown or incomplete command: /forceload".to_string()
                            } else {
                                let (x1, z1) = (coords[0].div_euclid(16), coords[1].div_euclid(16));
                                let (x2, z2) = if coords.len() >= 4 {
                                    (coords[2].div_euclid(16), coords[3].div_euclid(16))
                                } else {
                                    (x1, z1)
                                };
                                let mut forced = world
                                    .forced_chunks
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                let mut count = 0;
                                for x in x1.min(x2)..=x1.max(x2) {
                                    for z in z1.min(z2)..=z1.max(z2) {
                                        if action == "add" {
                                            forced.insert(ChunkPos::new(x, z));
                                        } else {
                                            forced.remove(&ChunkPos::new(x, z));
                                        }
                                        count += 1;
                                    }
                                }
                                if action == "add" {
                                    format!("Force loaded {count} chunk(s)")
                                } else {
                                    format!("Removed force load from {count} chunk(s)")
                                }
                            }
                        }
                    }
                    _ => "Unknown or incomplete command: /forceload".to_string(),
                }
            }
        }
        "damage" => {
            // Vanilla /damage <target> <amount> [damageType]; self form.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), args.get(2).and_then(|v| v.parse::<f32>().ok()), world) {
                    (Some(target), Some(amount), Some(world))
                        if target == "@s" || target.eq_ignore_ascii_case(player_name) =>
                    {
                        world.player_broadcast.queue_attack(
                            player.entity_id,
                            PendingPlayerAttack {
                                damage: amount,
                                source_yaw: player.yaw,
                                damage_name: "minecraft:generic",
                                attacker_name: None,
                                effect: None,
                                knockback: [0.0; 3],
                            },
                        );
                        format!("Applied {amount} damage to {player_name}")
                    }
                    _ => "Unknown or incomplete command: /damage".to_string(),
                }
            }
        }
        "spreadplayers" => {
            // Vanilla /spreadplayers <x> <z> <spread> <maxRange> <targets>;
            // self form teleports to a random spot in range.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                let parsed: Option<Vec<f64>> = args
                    .get(1..5)
                    .map(|coords| coords.iter().map(|arg| arg.parse().ok()).collect())
                    .unwrap_or_default();
                match (parsed, world) {
                    (Some(coords), Some(world)) if coords.len() == 4 => {
                        let (roll_x, roll_z) = {
                            let mut random = world
                                .loot_random
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            (random.next_double(), random.next_double())
                        };
                        let range = coords[3].max(1.0);
                        let position = [
                            coords[0] + (roll_x * 2.0 - 1.0) * range,
                            player.position[1] + 16.0,
                            coords[1] + (roll_z * 2.0 - 1.0) * range,
                        ];
                        player.send_correction(writer, position)?;
                        format!(
                            "Spread {player_name} to {}, {}",
                            position[0].floor() as i32,
                            position[2].floor() as i32
                        )
                    }
                    _ => "Unknown or incomplete command: /spreadplayers".to_string(),
                }
            }
        }
        "rotate" => {
            // Vanilla /rotate <target> <yaw> <pitch>; self form.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (
                    args.get(1).copied(),
                    args.get(2).and_then(|v| v.parse::<f32>().ok()),
                    args.get(3).and_then(|v| v.parse::<f32>().ok()),
                ) {
                    (Some(target), Some(yaw), Some(pitch))
                        if target == "@s" || target.eq_ignore_ascii_case(player_name) =>
                    {
                        player.yaw = yaw;
                        player.pitch = pitch.clamp(-90.0, 90.0);
                        let position = player.position;
                        player.send_correction(writer, position)?;
                        format!("Rotated {player_name} to {yaw}, {pitch}")
                    }
                    _ => "Unknown or incomplete command: /rotate".to_string(),
                }
            }
        }
        "trigger" => {
            // Vanilla /trigger <objective> [add|set <value>].
            match (args.get(1), world) {
                (Some(objective), Some(world)) => {
                    let value = args
                        .get(3)
                        .and_then(|value| value.parse::<i32>().ok())
                        .unwrap_or(1);
                    let key = (player_name.to_string(), objective.to_string());
                    let mut scores = world
                        .scoreboard_scores
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    let entry = scores.entry(key).or_insert(0);
                    if args.get(2).copied() == Some("set") {
                        *entry = value;
                    } else {
                        *entry += value;
                    }
                    format!("Triggered [{objective}] for {player_name}: {entry}")
                }
                _ => "Unknown or incomplete command: /trigger".to_string(),
            }
        }
        "random" => {
            // Vanilla /random value <range>|roll <range>.
            match (args.get(1).copied(), args.get(2), world) {
                (Some("value" | "roll"), Some(range), Some(world)) => {
                    let bounds: Option<(i64, i64)> = range
                        .split_once("..")
                        .and_then(|(min, max)| Some((min.parse().ok()?, max.parse().ok()?)));
                    match bounds {
                        Some((min, max)) if max >= min => {
                            let roll = {
                                let mut random = world
                                    .loot_random
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner());
                                random.next_double()
                            };
                            let value = min + (roll * ((max - min + 1) as f64)) as i64;
                            format!("Random value: {}", value.min(max))
                        }
                        _ => "Unknown or incomplete command: /random".to_string(),
                    }
                }
                _ => "Unknown or incomplete command: /random".to_string(),
            }
        }
        "kick" => {
            // Vanilla /kick <player> [reason], operator level 3.
            if permission < 3 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some(target_name), Some(world)) => {
                        let target = world
                            .player_broadcast
                            .all()
                            .into_iter()
                            .find(|player| player.name.eq_ignore_ascii_case(target_name));
                        match target {
                            Some(target) => {
                                let reason = if args.len() >= 3 {
                                    args[2..].join(" ")
                                } else {
                                    "Kicked by an operator".to_string()
                                };
                                if world.player_broadcast.queue_kick(target.entity_id, reason) {
                                    format!("Kicked {}", target.name)
                                } else {
                                    "Could not kick that player".to_string()
                                }
                            }
                            None => "No player was found".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /kick".to_string(),
                }
            }
        }
        "title" => {
            // Vanilla /title <targets> <title|subtitle|actionbar|clear>
            // <text>; self form, operator level 2.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match args.get(1).copied() {
                    Some("clear") => {
                        writer
                            .send(&play::Clientbound::ClearTitles(play::Bool1 { value: true }).encode())
                            .map_err(|error| format!("clear titles: {error}"))?;
                        "Cleared titles".to_string()
                    }
                    Some(kind @ ("title" | "subtitle" | "actionbar")) if args.len() >= 3 => {
                        let text = play::Text { text: horizon_world::nbt::Tag::String(args[2..].join(" ").as_str().into()) };
                        let packet = match kind {
                            "title" => play::Clientbound::SetTitleText(text),
                            "subtitle" => play::Clientbound::SetSubtitleText(text),
                            _ => play::Clientbound::SetActionBarText(text),
                        };
                        writer
                            .send(&packet.encode())
                            .map_err(|error| format!("send title: {error}"))?;
                        format!("Showing {kind}")
                    }
                    _ => "Unknown or incomplete command: /title".to_string(),
                }
            }
        }
        "playsound" => {
            // Vanilla /playsound <sound> <source> [targets] [pos] [volume]
            // [pitch]; self form /playsound <sound>, operator level 2.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some(sound), Some(world)) => {
                        let name = if sound.contains(':') {
                            sound.to_string()
                        } else {
                            format!("minecraft:{sound}")
                        };
                        let known = world
                            .resources
                            .builtin_registries
                            .get("minecraft:sound_event")
                            .and_then(|ids| ids.id(&name))
                            .is_some();
                        if known {
                            world.publish_named_sound(player.position, &name, 1.0, 1.0)?;
                            format!("Played sound {name} to {player_name}")
                        } else {
                            format!("Unknown sound: {name}")
                        }
                    }
                    _ => "Unknown or incomplete command: /playsound".to_string(),
                }
            }
        }
        "weather" => {
            // Vanilla /weather <clear|rain|thunder> [duration], op level 2.
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some(kind @ ("clear" | "rain" | "thunder")), Some(world)) => {
                        let duration = args
                            .get(2)
                            .and_then(|value| value.parse::<i32>().ok())
                            .map(|seconds| seconds.saturating_mul(20));
                        let mut weather = world
                            .weather
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match kind {
                            "clear" => weather.set_parameters(
                                duration.unwrap_or(12_000),
                                0,
                                false,
                                false,
                            ),
                            "rain" => weather.set_parameters(
                                0,
                                duration.unwrap_or(12_000),
                                true,
                                false,
                            ),
                            _ => weather.set_parameters(
                                0,
                                duration.unwrap_or(6_000),
                                true,
                                true,
                            ),
                        }
                        format!("Set the weather to {kind}")
                    }
                    _ => "Unknown or incomplete command: /weather".to_string(),
                }
            }
        }
        "op" | "deop" => {
            // Vanilla /op and /deop <player>, operator level 3; persists
            // to ops.json beside the world directory.
            if permission < 3 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some(target_name), Some(world)) => {
                        let target = world
                            .player_broadcast
                            .all()
                            .into_iter()
                            .find(|player| player.name.eq_ignore_ascii_case(target_name));
                        let (uuid, display_name) = match &target {
                            Some(target) => (target.uuid, target.name.clone()),
                            None => (0, target_name.to_string()),
                        };
                        let granting = name == "op";
                        {
                            let mut ops = world
                                .ops
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            ops.retain(|(_, op_name, _)| {
                                !op_name.eq_ignore_ascii_case(&display_name)
                            });
                            if granting {
                                ops.push((uuid, display_name.clone(), 4));
                            }
                        }
                        if let Some(server_root) = world.world_root.parent() {
                            let mut list = horizon_server_files::user_lists::OpList::new(
                                server_root.join("ops.json"),
                            );
                            let _ = list.load();
                            let user = horizon_server_files::user_lists::NameAndId {
                                id: uuid,
                                name: display_name.clone(),
                            };
                            if granting {
                                list.add(horizon_server_files::user_lists::OpEntry {
                                    user,
                                    level: 4,
                                    bypasses_player_limit: false,
                                });
                            } else {
                                list.remove(&user);
                            }
                            let _ = list.save();
                        }
                        if granting {
                            format!("Made {display_name} a server operator")
                        } else {
                            format!("Made {display_name} no longer a server operator")
                        }
                    }
                    _ => format!("Unknown or incomplete command: /{name}"),
                }
            }
        }
        "ban" | "pardon" => {
            // Vanilla /ban <player> [reason] and /pardon <player>,
            // operator level 3; persists to banned-players.json and kicks
            // a banned online player.
            if permission < 3 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some(target_name), Some(world)) => {
                        let target = world
                            .player_broadcast
                            .all()
                            .into_iter()
                            .find(|player| player.name.eq_ignore_ascii_case(target_name));
                        let (uuid, display_name) = match &target {
                            Some(target) => (target.uuid, target.name.clone()),
                            None => (0, target_name.to_string()),
                        };
                        let banning = name == "ban";
                        let reason = if args.len() >= 3 {
                            Some(args[2..].join(" "))
                        } else {
                            None
                        };
                        if let Some(server_root) = world.world_root.parent() {
                            let mut list = horizon_server_files::user_lists::BanList::new(
                                server_root.join("banned-players.json"),
                            );
                            let _ = list.load();
                            let user = horizon_server_files::user_lists::NameAndId {
                                id: uuid,
                                name: display_name.clone(),
                            };
                            if banning {
                                list.add(horizon_server_files::user_lists::BanEntry::new(
                                    user,
                                    Some(player_name.to_string()),
                                    None,
                                    reason.clone(),
                                ));
                            } else {
                                list.remove(&user);
                            }
                            let _ = list.save();
                        }
                        if banning {
                            if let Some(target) = target {
                                world.player_broadcast.queue_kick(
                                    target.entity_id,
                                    reason
                                        .clone()
                                        .unwrap_or_else(|| "Banned by an operator".to_string()),
                                );
                            }
                            format!("Banned {display_name}")
                        } else {
                            format!("Pardoned {display_name}")
                        }
                    }
                    _ => format!("Unknown or incomplete command: /{name}"),
                }
            }
        }
        "whitelist" => {
            // Vanilla /whitelist <on|off|list|add|remove>, op level 3.
            if permission < 3 {
                "You do not have permission to use this command".to_string()
            } else {
                match (args.get(1).copied(), world) {
                    (Some("on"), Some(world)) => {
                        world.whitelist_enabled.store(true, Ordering::Relaxed);
                        "Whitelist is now turned on".to_string()
                    }
                    (Some("off"), Some(world)) => {
                        world.whitelist_enabled.store(false, Ordering::Relaxed);
                        "Whitelist is now turned off".to_string()
                    }
                    (Some("list"), Some(world)) => {
                        let names = world
                            .world_root
                            .parent()
                            .map(|server_root| {
                                let mut list =
                                    horizon_server_files::user_lists::WhiteList::new(
                                        server_root.join("whitelist.json"),
                                    );
                                let _ = list.load();
                                list.entries()
                                    .into_iter()
                                    .map(|entry| entry.user.name.clone())
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        format!(
                            "There are {} whitelisted players: {}",
                            names.len(),
                            names.join(", ")
                        )
                    }
                    (Some(action @ ("add" | "remove")), Some(world)) => {
                        match args.get(2).copied() {
                            Some(target_name) => {
                                let target = world
                                    .player_broadcast
                                    .all()
                                    .into_iter()
                                    .find(|player| {
                                        player.name.eq_ignore_ascii_case(target_name)
                                    });
                                let (uuid, display_name) = match &target {
                                    Some(target) => (target.uuid, target.name.clone()),
                                    None => (0, target_name.to_string()),
                                };
                                if let Some(server_root) = world.world_root.parent() {
                                    let mut list =
                                        horizon_server_files::user_lists::WhiteList::new(
                                            server_root.join("whitelist.json"),
                                        );
                                    let _ = list.load();
                                    let user =
                                        horizon_server_files::user_lists::NameAndId {
                                            id: uuid,
                                            name: display_name.clone(),
                                        };
                                    if action == "add" {
                                        list.add(
                                            horizon_server_files::user_lists::WhiteEntry {
                                                user,
                                            },
                                        );
                                    } else {
                                        list.remove(&user);
                                    }
                                    let _ = list.save();
                                }
                                if action == "add" {
                                    format!("Added {display_name} to the whitelist")
                                } else {
                                    format!("Removed {display_name} from the whitelist")
                                }
                            }
                            None => "Unknown or incomplete command: /whitelist".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /whitelist".to_string(),
                }
            }
        }
        "defaultgamemode" => {
            // Vanilla /defaultgamemode <mode>, operator level 2.
            let mode = match args.get(1).copied() {
                Some("survival" | "0") => Some(0),
                Some("creative" | "1") => Some(1),
                Some("adventure" | "2") => Some(2),
                Some("spectator" | "3") => Some(3),
                _ => None,
            };
            match (permission >= 2, mode, world) {
                (true, Some(mode), Some(world)) => {
                    world.game_mode.store(mode, Ordering::Relaxed);
                    let name = ["Survival", "Creative", "Adventure", "Spectator"][mode as usize];
                    format!("The default game mode is now {name} Mode")
                }
                (false, _, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /defaultgamemode".to_string(),
            }
        }
        "tp" | "teleport" => {
            // Vanilla /tp <x> <y> <z>, /tp <destination>,
            // /tp <targets> <x> <y> <z>, /tp <targets> <destination>;
            // operator level 2. Relative (~) coords are a later slice.
            let origin = player.position;
            let parse_coords = |args: &[&str]| -> Option<[f64; 3]> {
                if args.len() != 3 {
                    return None;
                }
                let parsed: Option<Vec<f64>> = args
                    .iter()
                    .enumerate()
                    .map(|(axis, arg)| {
                        if let Some(rest) = arg.strip_prefix('~') {
                            if rest.is_empty() {
                                Some(origin[axis])
                            } else {
                                rest.parse::<f64>().ok().map(|delta| origin[axis] + delta)
                            }
                        } else {
                            arg.parse().ok()
                        }
                    })
                    .collect();
                parsed
                    .filter(|coords| coords.iter().all(|value| value.is_finite()))
                    .map(|coords| [coords[0], coords[1], coords[2]])
            };
            if permission < 2 {
                "You do not have permission to use this command".to_string()
            } else if let Some(position) = parse_coords(&args[1..]) {
                player.send_correction(writer, position)?;
                format!(
                    "Teleported {player_name} to {}, {}, {}",
                    position[0], position[1], position[2]
                )
            } else {
                match world {
                    Some(world) if args.len() == 2 => {
                        // /tp <destination>: self to that player.
                        match resolve_player_selector(world, player, args[1])
                            .and_then(|targets| targets.into_iter().next())
                        {
                            Some(destination) => {
                                player.send_correction(writer, destination.position)?;
                                format!(
                                    "Teleported {player_name} to {}",
                                    destination.name
                                )
                            }
                            None => "No entity was found".to_string(),
                        }
                    }
                    Some(world) if args.len() == 5 || args.len() == 3 => {
                        let targets =
                            resolve_player_selector(world, player, args[1])
                                .unwrap_or_default();
                        let destination = if args.len() == 5 {
                            parse_coords(&args[2..])
                        } else {
                            resolve_player_selector(world, player, args[2])
                                .and_then(|found| found.into_iter().next())
                                .map(|found| found.position)
                        };
                        match (targets.is_empty(), destination) {
                            (false, Some(position)) => {
                                for target in &targets {
                                    if target.entity_id == player.entity_id {
                                        player.send_correction(writer, position)?;
                                    } else {
                                        world.player_broadcast.queue_action(
                                            target.entity_id,
                                            PendingPlayerAction::Teleport(position),
                                        );
                                    }
                                }
                                format!(
                                    "Teleported {} players to {}, {}, {}",
                                    targets.len(),
                                    position[0],
                                    position[1],
                                    position[2]
                                )
                            }
                            _ => "No entity was found".to_string(),
                        }
                    }
                    _ => "Unknown or incomplete command: /tp".to_string(),
                }
            }
        }
        "gamemode" => {
            // Vanilla /gamemode <mode> [targets], operator level 2.
            let mode = match args.get(1).copied() {
                Some("survival" | "0") => Some(0),
                Some("creative" | "1") => Some(1),
                Some("adventure" | "2") => Some(2),
                Some("spectator" | "3") => Some(3),
                _ => None,
            };
            match (permission >= 2, mode) {
                (true, Some(mode)) => {
                    let name = ["Survival", "Creative", "Adventure", "Spectator"][mode as usize];
                    match (args.get(2).copied(), world) {
                        (None, _) => {
                            player.game_mode = mode;
                            writer
                                .send(
                                    &play::Clientbound::GameEvent(play::GameEvent {
                                        event: 3,
                                        param: mode as f32,
                                    })
                                    .encode(),
                                )
                                .map_err(|error| {
                                    format!("send gamemode change: {error}")
                                })?;
                            format!("Set own game mode to {name} Mode")
                        }
                        (Some(selector), Some(world)) => {
                            let targets =
                                resolve_player_selector(world, player, selector)
                                    .unwrap_or_default();
                            if targets.is_empty() {
                                "No entity was found".to_string()
                            } else {
                                for target in &targets {
                                    if target.entity_id == player.entity_id {
                                        player.game_mode = mode;
                                        writer
                                            .send(
                                                &play::Clientbound::GameEvent(
                                                    play::GameEvent {
                                                        event: 3,
                                                        param: mode as f32,
                                                    },
                                                )
                                                .encode(),
                                            )
                                            .map_err(|error| {
                                                format!("send gamemode change: {error}")
                                            })?;
                                    } else {
                                        world.player_broadcast.queue_action(
                                            target.entity_id,
                                            PendingPlayerAction::Gamemode(mode),
                                        );
                                    }
                                }
                                format!(
                                    "Set game mode of {} players to {name} Mode",
                                    targets.len()
                                )
                            }
                        }
                        _ => "Unknown or incomplete command: /gamemode".to_string(),
                    }
                }
                (false, _) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /gamemode".to_string(),
            }
        }
        "gamerule" => {
            // Vanilla /gamerule <rule> reports the value; the setter form
            // requires operator level 2.
            match (args.get(1), args.get(2)) {
                (Some(rule), None) => {
                    let value = world.map_or_else(
                        || horizon_world::gamerules::GameRules::default().get(rule),
                        |world| {
                            world
                                .runtime
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .game_rules()
                                .get(rule)
                        },
                    );
                    match value {
                        Some(value) => format!("Gamerule {rule} is currently set to: {value}"),
                        None => "Unknown or incomplete command: /gamerule".to_string(),
                    }
                }
                (Some(rule), Some(value)) if permission >= 2 => match world {
                    Some(world) => {
                        let mut runtime = world
                            .runtime
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if runtime.game_rules_mut().set_string(rule, value) {
                            let current = runtime.game_rules().get(rule);
                            format!("Gamerule {rule} is now set to: {}", current.unwrap())
                        } else {
                            "Unknown or incomplete command: /gamerule".to_string()
                        }
                    }
                    None => "Unknown or incomplete command: /gamerule".to_string(),
                },
                (Some(_), Some(_)) => "You do not have permission to use this command".to_string(),
                _ => "Unknown or incomplete command: /gamerule".to_string(),
            }
        }
        "seed" => {
            // Vanilla /seed (read-only): the prepared world's seed.
            format!("Seed: [{}]", world.map_or(0, |world| world.world_seed))
        }
        "difficulty" => {
            // Vanilla /difficulty reports the level; with an argument it
            // sets it (operator level 2).
            let level = match args.get(1).copied() {
                None => None,
                Some("peaceful" | "0") => Some(0),
                Some("easy" | "1") => Some(1),
                Some("normal" | "2") => Some(2),
                Some("hard" | "3") => Some(3),
                Some(_) => Some(-1),
            };
            match (args.len(), level, permission >= 2, world) {
                (1, _, _, _) => {
                    let level = world.map_or(2, |world| world.difficulty()).clamp(0, 3);
                    let name = ["Peaceful", "Easy", "Normal", "Hard"][level as usize];
                    format!("The difficulty is {name}")
                }
                (2, Some(level), true, Some(world)) if level >= 0 => {
                    world.set_difficulty(level);
                    writer
                        .send(
                            &play::Clientbound::ChangeDifficulty(play::ChangeDifficulty {
                                difficulty: level,
                                locked: false,
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("send difficulty change: {error}"))?;
                    let name = ["Peaceful", "Easy", "Normal", "Hard"][level as usize];
                    format!("The difficulty has been set to {name}")
                }
                (2, Some(_), false, _) => {
                    "You do not have permission to use this command".to_string()
                }
                _ => "Unknown or incomplete command: /difficulty".to_string(),
            }
        }
        "list" => {
            // Vanilla /list: roster from the shared player broadcast (the
            // same owner that feeds the tab-list), sorted for a stable
            // answer; without a world the caller is the only known player.
            let mut names: Vec<String> = world
                .map(|world| {
                    world
                        .player_broadcast
                        .all()
                        .into_iter()
                        .map(|player| player.name)
                        .collect()
                })
                .unwrap_or_default();
            if !names.iter().any(|known| known == player_name) {
                names.push(player_name.to_string());
            }
            names.sort();
            format!(
                "There are {} of a max of {} players online: {}",
                names.len(),
                world.map_or(names.len(), |world| world.max_players),
                names.join(", ")
            )
        }
        "time" => {
            // Vanilla /time query <daytime|gametime|day> for everyone;
            // /time set <day|noon|night|midnight|value> for operators.
            let (day_time, game_time) = world.map_or((0, 0), |world| {
                let runtime = world
                    .runtime
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                (
                    runtime
                        .dimension("minecraft:overworld")
                        .map_or(0, |dimension| dimension.day_time()),
                    runtime.game_time(),
                )
            });
            match (args.get(1).copied(), args.get(2).copied()) {
                (Some("query"), Some("daytime")) => format!("The time is {day_time}"),
                (Some("query"), Some("gametime")) => format!("The time is {game_time}"),
                (Some("query"), Some("day")) => {
                    format!("The day is {}", day_time.div_euclid(24_000))
                }
                (Some("set"), Some(value)) if permission >= 2 => {
                    let target = match value {
                        "day" => Some(1_000),
                        "noon" => Some(6_000),
                        "night" => Some(13_000),
                        "midnight" => Some(18_000),
                        other => other.parse::<i64>().ok(),
                    };
                    match (target, world) {
                        (Some(target), Some(world)) => {
                            let mut runtime = world
                                .runtime
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if let Some(dimension) = runtime.dimension_mut("minecraft:overworld") {
                                dimension.set_day_time(target);
                            }
                            format!("Set the time to {target}")
                        }
                        _ => "Unknown or incomplete command: /time".to_string(),
                    }
                }
                (Some("add"), Some(value)) if permission >= 2 => {
                    match (value.parse::<i64>().ok(), world) {
                        (Some(delta), Some(world)) => {
                            let target = day_time + delta;
                            let mut runtime = world
                                .runtime
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if let Some(dimension) = runtime.dimension_mut("minecraft:overworld") {
                                dimension.set_day_time(target);
                            }
                            format!("Set the time to {target}")
                        }
                        _ => "Unknown or incomplete command: /time".to_string(),
                    }
                }
                (Some("set" | "add"), Some(_)) => {
                    "You do not have permission to use this command".to_string()
                }
                _ => "Unknown or incomplete command: /time".to_string(),
            }
        }
        "" => "Unknown or incomplete command".to_string(),
        other => format!("Unknown or incomplete command: /{other}"),
    };
    writer
        .send(
            &play::Clientbound::SystemChat(play::SystemChat {
                content: horizon_world::nbt::Tag::String(content.as_str().into()),
                overlay: false,
            })
            .encode(),
        )
        .map_err(|error| format!("answer PLAY chat command: {error}"))
}

fn process_play_packet(
    writer: &mut horizon_protocol::connection::ConnWriter,
    packet: play::Serverbound,
    player: &mut PlayerSession,
    pending_keepalive: &mut Option<(i64, Instant)>,
    last_keepalive: &mut Instant,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    match packet {
        play::Serverbound::AcceptTeleportation(packet) => player.accept_teleport(&packet)?,
        play::Serverbound::PlayerAction(packet) => {
            process_player_action(writer, player, packet, world)?;
        }
        play::Serverbound::Attack(packet) => {
            process_player_attack(player, packet.id, world)?;
        }
        play::Serverbound::KeepAlive(response) => match pending_keepalive.take() {
            Some((expected, _)) if response.id == expected => *last_keepalive = Instant::now(),
            Some((expected, _)) => {
                return Err(format!(
                    "client answered PLAY keepalive {} while {} was pending",
                    response.id, expected
                ));
            }
            None => return Err("client answered an unsolicited PLAY keepalive".into()),
        },
        play::Serverbound::PlayerLoaded(_) => player.loaded = true,
        play::Serverbound::ClientCommand(packet) if packet.action == 0 => {
            respawn_player(writer, player, world)?;
        }
        play::Serverbound::ClientTickEnd(_) => player.end_tick(),
        play::Serverbound::PlayerInput(packet) => {
            player.input_flags = packet.flags;
            // Shift while riding dismounts (vanilla stop-riding input).
            if packet.flags & 32 != 0
                && let Some(vehicle) = player.riding.take()
                && let Some(world) = world
            {
                world.mob_entities.set_rider(vehicle, None);
                if let Some(mob) = world.mob_entities.get(vehicle) {
                    player.position = [
                        mob.position[0] + mob.width,
                        mob.position[1],
                        mob.position[2],
                    ];
                }
                writer
                    .send(
                        &play::Clientbound::SetPassengers(play::SetPassengers {
                            vehicle,
                            passengers: Vec::new(),
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send dismount passengers: {error}"))?;
                player.known_passengers.insert(vehicle, Vec::new());
            }
            if let Some(world) = world {
                player.update_pose_after_movement(world);
            }
        }
        play::Serverbound::MoveVehicle(packet) => {
            // The rider drives its mount; accept sane steps only.
            if let (Some(vehicle), Some(world)) = (player.riding, world)
                && let Some(mob) = world.mob_entities.get(vehicle)
                && mob.rider == Some(player.entity_id)
            {
                let step = (0..3)
                    .map(|axis| (packet.position[axis] - mob.position[axis]).powi(2))
                    .sum::<f64>()
                    .sqrt();
                if step <= 32.0 && packet.position.iter().all(|value| value.is_finite()) {
                    world.mob_entities.move_vehicle(
                        vehicle,
                        packet.position,
                        packet.yaw,
                        packet.on_ground,
                    );
                    player.position = [
                        packet.position[0],
                        packet.position[1] + mob.height * 0.75,
                        packet.position[2],
                    ];
                    player.yaw = packet.yaw;
                    player.pitch = packet.pitch;
                    player.on_ground = packet.on_ground;
                    world
                        .entity_chunks_to_save
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(entity_chunk(packet.position));
                }
            }
        }
        play::Serverbound::SetCarriedItem(packet) => {
            if (0..9).contains(&packet.slot) {
                if player
                    .item_use
                    .as_ref()
                    .is_some_and(|state| state.hand == 0)
                {
                    player.item_use = None;
                    send_player_use_flags(writer, player.entity_id, None)?;
                }
                player.selected_slot = packet.slot;
            } else {
                writer
                    .send(
                        &play::Clientbound::SetHeldSlot(play::SetHeldSlot {
                            slot: i32::from(player.selected_slot),
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("restore invalid carried-item slot: {error}"))?;
            }
        }
        play::Serverbound::PlayerCommand(packet) if packet.id == player.entity_id => {
            match packet.action {
                0 => player.sleeping = false,
                1 => player.sprinting = true,
                2 => player.sprinting = false,
                _ => {}
            }
        }
        play::Serverbound::UseItemOn(packet) => {
            process_use_item_on(writer, player, packet, world)?;
        }
        play::Serverbound::UseItem(packet) => {
            start_food_use(writer, player, packet, world)?;
        }
        play::Serverbound::Chat(packet) => {
            // Secure chat is disabled for this offline listener. Keep the
            // session alive and echo the ordinary unsigned message as a
            // vanilla system component until the shared chat owner is ported.
            let content = format!("<{}> {}", player.name, packet.message);
            writer
                .send(
                    &play::Clientbound::SystemChat(play::SystemChat {
                        content: horizon_world::nbt::Tag::String(content.as_str().into()),
                        overlay: false,
                    })
                    .encode(),
                )
                .map_err(|error| format!("echo offline PLAY chat: {error}"))?;
        }
        play::Serverbound::ChatAck(_) => {}
        play::Serverbound::ChatCommand(packet) => {
            handle_chat_command(writer, &packet.command, player, world)?;
        }
        play::Serverbound::ChatCommandSigned(packet) => {
            // Secure chat is disabled on this offline listener; the command
            // text is still authoritative for the unsigned command surface.
            handle_chat_command(writer, &packet.command, player, world)?;
        }
        play::Serverbound::RecipeBookChangeSettings(packet) => {
            if let Ok(index) = usize::try_from(packet.book_type)
                && let Some(settings) = player.recipe_book_settings.get_mut(index)
            {
                *settings = (packet.open, packet.filtering);
            }
        }
        play::Serverbound::RecipeBookSeenRecipe(packet) => {
            if let Some(world) = world
                && let Some(id) = crate::crafting::recipe_id_for_display(
                    world.resources.loot.crafting_recipes(),
                    packet.recipe,
                    &player.known_recipes,
                    &world.resources.item_ids,
                )
            {
                player.recipes_to_display.remove(id);
            }
        }
        play::Serverbound::PlaceRecipe(packet) => {
            process_place_recipe(writer, player, packet, world)?;
        }
        play::Serverbound::SelectTrade(packet) => {
            process_select_trade(writer, player, packet.item, world)?;
        }
        play::Serverbound::ContainerClick(packet)
            if player
                .merchant
                .as_ref()
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            process_merchant_click(writer, player, packet, world)?;
        }
        play::Serverbound::ContainerClose(packet)
            if player
                .merchant
                .as_ref()
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            close_merchant_menu(writer, player, world, false)?;
        }
        play::Serverbound::ContainerClick(packet)
            if player
                .crafting_table
                .as_ref()
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            process_crafting_table_click(writer, player, packet, world)?;
        }
        play::Serverbound::ContainerClick(packet)
            if packet.container == 0
                && player.open_chest.is_none()
                && player.crafting_table.is_none()
                && player.merchant.is_none() =>
        {
            if packet.state == player.inventory.state_id() {
                let overflow = if packet.slot == 0 && packet.input == 0 && packet.button == 0 {
                    world.and_then(|world| {
                        let (result, consumed, remainders) = crate::crafting::player_recipe(
                            world.resources.loot.crafting_recipes(),
                            &player.inventory.crafting_grid(),
                            2,
                            2,
                            &world.resources.item_ids,
                            &world.resources.loot,
                        )?;
                        let max_stack = world
                            .resources
                            .item_ids
                            .name(result.item)
                            .map(|name| world.resources.loot.max_stack(name))
                            .unwrap_or(64);
                        let remainders = remainders
                            .into_iter()
                            .map(|(slot, stack)| {
                                let max_stack = world
                                    .resources
                                    .item_ids
                                    .name(stack.item)
                                    .map(|name| world.resources.loot.max_stack(name))
                                    .unwrap_or(64);
                                (slot, stack, max_stack)
                            })
                            .collect::<Vec<_>>();
                        player.inventory.take_crafting_result(
                            result,
                            &consumed,
                            max_stack,
                            &remainders,
                        )
                    })
                } else {
                    None
                };
                if let Some(overflow) = &overflow
                    && let Some(world) = world
                {
                    for stack in overflow {
                        world.item_entities.spawn(
                            stack.clone(),
                            player.death_drop_position(),
                            [0.0, 0.1, 0.0],
                        )?;
                    }
                }
                let crafted = overflow.is_some();
                if packet.slot != 0 {
                    player.inventory.click_storage(
                        packet.slot,
                        packet.button,
                        packet.input,
                        |item| {
                            world
                                .and_then(|world| {
                                    world
                                        .resources
                                        .item_ids
                                        .name(item)
                                        .map(|name| world.resources.loot.max_stack(name))
                                })
                                .unwrap_or(64)
                        },
                    );
                }
                if crafted || (1..=4).contains(&packet.slot) {
                    refresh_player_crafting_result(player, world);
                }
            }
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| format!("sync player inventory after click: {error}"))?;
        }
        play::Serverbound::ContainerClick(packet)
            if player
                .open_chest
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            process_chest_click(writer, player, packet, world)?;
        }
        play::Serverbound::ContainerClose(packet)
            if player
                .open_chest
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            player.open_chest = None;
            if let Some(world) = world {
                if let Some(stack) = player.inventory.return_carried_to_storage(|item| {
                    world
                        .resources
                        .item_ids
                        .name(item)
                        .map(|name| world.resources.loot.max_stack(name))
                        .unwrap_or(64)
                }) {
                    world.item_entities.spawn(
                        stack,
                        player.death_drop_position(),
                        [0.0, 0.1, 0.0],
                    )?;
                }
                writer
                    .send(
                        &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                            .encode(),
                    )
                    .map_err(|error| format!("return cursor item after closing chest: {error}"))?;
            }
        }
        play::Serverbound::ContainerClose(packet)
            if player
                .crafting_table
                .as_ref()
                .is_some_and(|menu| menu.container == packet.container) =>
        {
            close_crafting_table_menu(writer, player, world, false)?;
        }
        play::Serverbound::SetCreativeModeSlot(packet) => {
            if player.game_mode == 1 && packet.slot != 0 {
                player.inventory.set_creative_slot(packet.slot, packet.item);
            }
            if (0..=4).contains(&packet.slot) {
                refresh_player_crafting_result(player, world);
            }
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| format!("resync player inventory after creative slot: {error}"))?;
        }
        play::Serverbound::Punch(_)
        | play::Serverbound::ClientCommand(_)
        | play::Serverbound::ChatSessionUpdate(_)
        | play::Serverbound::SeenAdvancements(_)
        | play::Serverbound::ContainerClose(_)
        | play::Serverbound::ContainerClick(_) => {}
        play::Serverbound::Interact(packet) => {
            process_mob_interact(writer, player, packet.id, packet.hand, world)?;
        }
        play::Serverbound::MovePlayerPos(packet) => {
            update_player_movement(
                writer,
                player,
                Some([packet.x, packet.y, packet.z]),
                None,
                packet.flags,
                world,
            )?;
        }
        play::Serverbound::MovePlayerPosRot(packet) => update_player_movement(
            writer,
            player,
            Some([packet.x, packet.y, packet.z]),
            Some((packet.yaw, packet.pitch)),
            packet.flags,
            world,
        )?,
        play::Serverbound::MovePlayerRot(packet) => {
            update_player_movement(
                writer,
                player,
                None,
                Some((packet.yaw, packet.pitch)),
                packet.flags,
                world,
            )?;
        }
        play::Serverbound::MovePlayerStatus(packet) => {
            update_player_movement(writer, player, None, None, packet.flags, world)?;
        }
        play::Serverbound::ClientInformation(_) => {}
        play::Serverbound::ChunkBatchReceived(batch) => {
            player.unacknowledged_batches = player.unacknowledged_batches.saturating_sub(1);
            player.chunks_per_tick = if batch.chunks_per_tick.is_finite() {
                batch.chunks_per_tick.clamp(0.01, 64.0)
            } else {
                0.01
            };
            if player.unacknowledged_batches == 0 {
                player.batch_quota = player.batch_quota.max(1.0);
                player.max_unacknowledged_batches = 10;
            }
        }
        play::Serverbound::PingRequest(ping) => writer
            .send(&play::Clientbound::PongResponse(ping).encode())
            .map_err(|error| format!("reply to PLAY ping: {error}"))?,
        packet => {
            return Err(format!(
                "PLAY gameplay packet {} is not implemented yet",
                packet.name()
            ));
        }
    }
    Ok(())
}

fn refresh_player_crafting_result(player: &mut PlayerSession, world: Option<&PreparedPlayWorld>) {
    let result = world.and_then(|world| {
        crate::crafting::player_recipe(
            world.resources.loot.crafting_recipes(),
            &player.inventory.crafting_grid(),
            2,
            2,
            &world.resources.item_ids,
            &world.resources.loot,
        )
        .map(|(result, _, _)| result)
    });
    player.inventory.set_crafting_result(result);
}

fn food_use_for_stack(
    stack: &Stack,
    resources: &ServerResources,
) -> Option<crate::resources::ConsumableItem> {
    const FOOD_COMPONENT: i32 = 23;
    let default = resources.consumable_items.get(&stack.item).cloned();
    if stack.removed.contains(&FOOD_COMPONENT)
        || stack
            .removed
            .contains(&horizon_protocol::item::component::CONSUMABLE)
    {
        return None;
    }
    let component_consumable = match stack.component(horizon_protocol::item::component::CONSUMABLE)
    {
        Some(ItemComponent::Raw(bytes)) => Some(decode_consumable_component(bytes, resources)?),
        Some(_) => return None,
        None => None,
    };
    let food = match stack.component(FOOD_COMPONENT) {
        Some(ItemComponent::Raw(bytes)) => {
            let mut reader = horizon_protocol::buf::Reader::new(bytes);
            let nutrition = reader.varint().ok()?;
            let saturation = reader.f32().ok()?;
            let can_always_eat = reader.bool().ok()?;
            if reader.remaining() != 0 || !saturation.is_finite() {
                return None;
            }
            crate::resources::ConsumableItem {
                nutrition: Some(nutrition),
                saturation: Some(saturation),
                can_always_eat,
                consume_ticks: component_consumable
                    .as_ref()
                    .map(|component| component.consume_ticks)
                    .or_else(|| default.as_ref().map(|item| item.consume_ticks))?,
                is_drink: component_consumable
                    .as_ref()
                    .map(|component| component.is_drink)
                    .or_else(|| default.as_ref().map(|item| item.is_drink))
                    .unwrap_or(false),
                sound: component_consumable
                    .as_ref()
                    .map(|component| component.sound.clone())
                    .or_else(|| default.as_ref().map(|item| item.sound.clone()))?,
                has_consume_particles: component_consumable
                    .as_ref()
                    .map(|component| component.has_consume_particles)
                    .or_else(|| default.as_ref().map(|item| item.has_consume_particles))
                    .unwrap_or(true),
                remainder: default.as_ref().and_then(|item| item.remainder),
                effects: component_consumable
                    .as_ref()
                    .map(|component| component.effects.clone())
                    .or_else(|| default.as_ref().map(|item| item.effects.clone()))
                    .unwrap_or_default(),
            }
        }
        Some(_) => return None,
        None => match (default, component_consumable.as_ref()) {
            (Some(default), _) => default,
            (None, Some(component)) => component.clone(),
            (None, None) => return None,
        },
    };
    let consume_ticks = component_consumable
        .as_ref()
        .map(|component| component.consume_ticks)
        .unwrap_or(food.consume_ticks);
    const USE_REMAINDER_COMPONENT: i32 = 25;
    let remainder = match stack.component(USE_REMAINDER_COMPONENT) {
        Some(ItemComponent::Raw(bytes)) => {
            let mut reader = horizon_protocol::buf::Reader::new(bytes);
            let remainder = horizon_protocol::item::Template::read(&mut reader).ok()?;
            if reader.remaining() != 0 || remainder.count <= 0 {
                return None;
            }
            Some((remainder.item, remainder.count))
        }
        Some(_) => return None,
        None if stack.removed.contains(&USE_REMAINDER_COMPONENT) => None,
        None => food.remainder,
    };
    Some(crate::resources::ConsumableItem {
        consume_ticks,
        remainder,
        ..food
    })
}

fn decode_consumable_component(
    bytes: &[u8],
    resources: &ServerResources,
) -> Option<crate::resources::ConsumableItem> {
    let mut reader = horizon_protocol::buf::Reader::new(bytes);
    let seconds = reader.f32().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let animation = reader.varint().ok()?;
    let sound = read_sound_holder(&mut reader, &resources.builtin_registries)?;
    let has_consume_particles = reader.bool().ok()?;
    let count = reader.count(65_536).ok()?;
    let mut effects = Vec::with_capacity(count);
    for _ in 0..count {
        effects.push(read_consume_effect(&mut reader, resources)?);
    }
    if reader.remaining() != 0 {
        return None;
    }
    Some(crate::resources::ConsumableItem {
        nutrition: None,
        saturation: None,
        can_always_eat: true,
        consume_ticks: (seconds * 20.0) as i32,
        is_drink: animation == 2,
        sound,
        has_consume_particles,
        remainder: None,
        effects,
    })
}

fn read_sound_holder(
    reader: &mut horizon_protocol::buf::Reader<'_>,
    registries: &horizon_protocol::registry::Builtin,
) -> Option<crate::resources::SoundEventRef> {
    match reader.varint().ok()? {
        0 => {
            let name = reader.string(32_767).ok()?;
            if !crate::registry_sync::valid_resource_id(&name) {
                return None;
            }
            let fixed_range = if reader.bool().ok()? {
                let range = reader.f32().ok()?;
                if !range.is_finite() || range < 0.0 {
                    return None;
                }
                Some(range)
            } else {
                None
            };
            Some(crate::resources::SoundEventRef::Direct { name, fixed_range })
        }
        id => {
            let id = id.checked_sub(1)?;
            registries.get("minecraft:sound_event")?.name(id)?;
            Some(crate::resources::SoundEventRef::Registry(id))
        }
    }
}

fn read_consume_effect(
    reader: &mut horizon_protocol::buf::Reader<'_>,
    resources: &ServerResources,
) -> Option<crate::resources::ConsumeEffect> {
    use crate::resources::{ConsumeEffect, StatusEffectSet};
    match reader.varint().ok()? {
        0 => {
            let count = reader.count(65_536).ok()?;
            let mut effects = Vec::with_capacity(count);
            for _ in 0..count {
                let id = reader.varint().ok()?;
                let name = resources.mob_effect_name(id)?.to_owned();
                effects.push(read_effect_details(reader, id, &name, resources, 0)?);
            }
            let probability = reader.f32().ok()?;
            if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
                return None;
            }
            Some(ConsumeEffect::ApplyStatus {
                effects,
                probability,
            })
        }
        1 => match reader.varint().ok()? {
            0 => {
                let tag = reader.string(32_767).ok()?;
                if !crate::registry_sync::valid_resource_id(&tag) {
                    return None;
                }
                Some(ConsumeEffect::RemoveStatus(StatusEffectSet::Tag(tag)))
            }
            encoded_count => {
                let count = usize::try_from(encoded_count.checked_sub(1)?).ok()?;
                if count > reader.remaining() {
                    return None;
                }
                let ids = (0..count)
                    .map(|_| reader.varint().ok())
                    .collect::<Option<Vec<_>>>()?;
                if ids
                    .iter()
                    .any(|id| resources.mob_effect_name(*id).is_none())
                {
                    return None;
                }
                Some(ConsumeEffect::RemoveStatus(StatusEffectSet::Ids(ids)))
            }
        },
        2 => Some(ConsumeEffect::ClearStatus),
        3 => {
            let diameter = reader.f32().ok()?;
            let directional_particles = reader.bool().ok()?;
            if !diameter.is_finite() || diameter < 0.0 {
                return None;
            }
            Some(ConsumeEffect::TeleportRandomly {
                diameter,
                directional_particles,
            })
        }
        4 => Some(ConsumeEffect::PlaySound(read_sound_holder(
            reader,
            &resources.builtin_registries,
        )?)),
        _ => None,
    }
}

fn read_effect_details(
    reader: &mut horizon_protocol::buf::Reader<'_>,
    id: i32,
    name: &str,
    resources: &ServerResources,
    depth: usize,
) -> Option<crate::resources::StatusEffectSpec> {
    if depth >= 64 {
        return None;
    }
    let amplifier = reader.varint().ok()?.clamp(0, 255);
    let duration = reader.varint().ok()?;
    if duration == 0 || duration < -1 {
        return None;
    }
    let ambient = reader.bool().ok()?;
    let show_particles = reader.bool().ok()?;
    let show_icon = reader.bool().ok()?;
    let hidden = if reader.bool().ok()? {
        Some(Box::new(read_effect_details(
            reader,
            id,
            name,
            resources,
            depth + 1,
        )?))
    } else {
        None
    };
    Some(crate::resources::StatusEffectSpec {
        id,
        name: name.to_owned(),
        duration,
        amplifier,
        ambient,
        show_particles,
        show_icon,
        hidden,
    })
}

fn start_food_use(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    packet: play::UseItem,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::BlockChangedAck(play::BlockChangedAck {
                sequence: packet.sequence,
            })
            .encode(),
        )
        .map_err(|error| format!("acknowledge item use: {error}"))?;
    player.item_use = None;
    if !packet.yaw.is_finite() || !packet.pitch.is_finite() {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    player.yaw = wrap_degrees(packet.yaw);
    player.pitch = wrap_degrees(packet.pitch).clamp(-90.0, 90.0);
    if !player.loaded || player.awaiting_teleport.is_some() || player.game_mode == 3 {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    let Some(world) = world else {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    };
    let Some(stack) = player.inventory.hand(packet.hand, player.selected_slot) else {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    };
    let Some(food) = food_use_for_stack(stack, &world.resources) else {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    };
    let item_id = stack.item;
    if food.nutrition.is_some() && !food.can_always_eat && !player.food.needs_food() {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    player.item_use = None;
    if food.consume_ticks <= 0 {
        finish_food_use(writer, player, world, packet.hand, item_id, food)?;
    } else {
        player.item_use = Some(FoodUseState {
            item_id,
            hand: packet.hand,
            started_at: player.server_tick,
            food,
        });
        send_player_use_flags(writer, player.entity_id, Some(packet.hand))?;
    }
    Ok(())
}

fn finish_food_use(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    hand: i32,
    item_id: i32,
    food: crate::resources::ConsumableItem,
) -> Result<(), String> {
    let Some(held) = player.inventory.hand(hand, player.selected_slot) else {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    };
    if held.item != item_id {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    let held_count = held.count;
    emit_consumable_feedback(world, player, held.clone(), &food)?;
    if let (Some(nutrition), Some(saturation)) = (food.nutrition, food.saturation) {
        player.food.eat_properties(nutrition, saturation);
        let burp_pitch = 0.9 + player.player_random.next_float() * 0.1;
        if let Some(id) = world
            .resources
            .builtin_registries
            .get("minecraft:sound_event")
            .and_then(|ids| ids.id("minecraft:entity.player.burp"))
        {
            world.publish_player_sound(
                player.position,
                crate::resources::SoundEventRef::Registry(id),
                0.5,
                burp_pitch,
                7,
            )?;
        }
    }
    apply_consume_effects(writer, player, world, &food.effects)?;
    if player.game_mode != 1 {
        player.inventory.consume_hand(hand, player.selected_slot);
        if let Some((remainder_id, remainder_count)) = food.remainder {
            let mut remainder = Stack::new(remainder_id, remainder_count);
            if held_count == 1
                && player
                    .inventory
                    .set_hand_if_empty(hand, player.selected_slot, remainder.clone())
            {
                remainder.count = 0;
            } else {
                let remainder_name = world.resources.item_ids.name(remainder_id);
                let max_stack = remainder_name
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64);
                let accepted = player.inventory.insert_stack(&remainder, max_stack);
                remainder.count -= accepted;
                if remainder.count > 0 {
                    let velocity = {
                        let mut random = world
                            .loot_random
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        player_drop_motion(&mut random, player.yaw, player.pitch)
                    };
                    world.item_entities.spawn_with_pickup_delay(
                        remainder,
                        player.death_drop_position(),
                        velocity,
                        40,
                    )?;
                }
            }
        }
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after consuming food: {error}"))?;
    }
    writer
        .send(
            &play::Clientbound::EntityEvent(play::EntityEvent {
                id: player.entity_id,
                event: 9,
            })
            .encode(),
        )
        .map_err(|error| format!("finish food use animation: {error}"))?;
    send_player_use_flags(writer, player.entity_id, None)?;
    world.publish_entity_status(player.entity_id, player.position, 9)?;
    Ok(())
}

fn emit_consumable_feedback(
    world: &PreparedPlayWorld,
    player: &mut PlayerSession,
    stack: Stack,
    consumable: &crate::resources::ConsumableItem,
) -> Result<(), String> {
    let eat_volume = if player.player_random.next_boolean() {
        0.5
    } else {
        1.0
    };
    let eat_pitch = player.player_random.triangle_float(1.0, 0.2);
    let drink_pitch = 0.9 + player.player_random.next_float() * 0.1;
    let (volume, pitch) = if consumable.is_drink {
        (0.5, drink_pitch)
    } else {
        (eat_volume, eat_pitch)
    };

    if consumable.has_consume_particles {
        let pitch_radians = -player.pitch * (std::f32::consts::PI / 180.0);
        let yaw_radians = -player.yaw * (std::f32::consts::PI / 180.0);
        let eye_y = player.position[1] + player.eye_height();
        for _ in 0..16 {
            let velocity = Vec3::new(
                (f64::from(player.player_random.next_float()) - 0.5) * 0.1,
                f64::from(player.player_random.next_float()) * 0.1 + 0.1,
                0.0,
            )
            .rotate_x(pitch_radians)
            .rotate_y(yaw_radians);
            let y = f64::from(-player.player_random.next_float()) * 0.6 - 0.3;
            let offset = Vec3::new(
                (f64::from(player.player_random.next_float()) - 0.5) * 0.3,
                y,
                0.6,
            )
            .rotate_x(pitch_radians)
            .rotate_y(yaw_radians);
            world.publish_item_particle(
                [
                    offset.x + player.position[0],
                    offset.y + eye_y,
                    offset.z + player.position[2],
                ],
                [
                    velocity.x as f32,
                    velocity.y as f32 + 0.05,
                    velocity.z as f32,
                ],
                stack.clone(),
            )?;
        }
    }
    world.publish_player_sound(player.position, consumable.sound.clone(), volume, pitch, 7)
}

fn send_status_effect(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    effect: &ActiveStatusEffect,
) -> Result<(), String> {
    let flags = i8::from(effect.ambient)
        | (i8::from(effect.show_particles) << 1)
        | (i8::from(effect.show_icon) << 2);
    writer
        .send(
            &play::Clientbound::UpdateMobEffect(play::UpdateMobEffect {
                id: entity_id,
                effect: effect.id,
                amplifier: effect.amplifier,
                duration: effect.duration,
                flags,
            })
            .encode(),
        )
        .map_err(|error| format!("sync status effect {}: {error}", effect.name))
}

fn send_player_use_flags(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    hand: Option<i32>,
) -> Result<(), String> {
    let flags = hand.map_or(0, |hand| 1 | (i32::from(hand == 1) << 1)) as i8;
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: entity_id,
                values: vec![(
                    8,
                    entity_data::serializer::BYTE,
                    EntityDataValue::Byte(flags),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("sync player item-use flags: {error}"))
}

fn send_player_air_supply(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    air: i32,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: entity_id,
                values: vec![(1, entity_data::serializer::INT, EntityDataValue::Int(air))],
            })
            .encode(),
        )
        .map_err(|error| format!("sync player air supply: {error}"))
}

fn send_player_frozen_ticks(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    ticks: i32,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: entity_id,
                values: vec![(7, entity_data::serializer::INT, EntityDataValue::Int(ticks))],
            })
            .encode(),
        )
        .map_err(|error| format!("sync player frozen ticks: {error}"))
}

fn remove_status_effect(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    effect_id: i32,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::RemoveMobEffect(play::RemoveMobEffect {
                id: entity_id,
                effect: effect_id,
            })
            .encode(),
        )
        .map_err(|error| format!("remove status effect {effect_id}: {error}"))
}

fn add_status_effect(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    spec: &crate::resources::StatusEffectSpec,
) -> Result<(), String> {
    if spec.name == "minecraft:instant_health" {
        if let Some(health) = player.health_state.as_mut() {
            let amount = 4.0 * 2.0_f32.powi(spec.amplifier.min(30));
            health.heal(amount)?;
            player.health = health.health();
        }
        return Ok(());
    }
    if spec.name == "minecraft:instant_damage" {
        let protection = player_damage_protection(player, &world.resources, "minecraft:magic");
        let resistance_amplifier = player_effect_amplifier(player, "minecraft:resistance");
        if let Some(health) = player.health_state.as_mut() {
            let amount = 6.0 * 2.0_f32.powi(spec.amplifier.min(30));
            let difficulty = match world.difficulty() {
                0 => horizon_world::food::Difficulty::Peaceful,
                1 => horizon_world::food::Difficulty::Easy,
                2 => horizon_world::food::Difficulty::Normal,
                _ => horizon_world::food::Difficulty::Hard,
            };
            crate::survival::hurt(
                health,
                &world.resources.damage_sources,
                "minecraft:magic",
                &mut player.food,
                difficulty,
                matches!(player.game_mode, 1 | 3),
                player.server_tick,
                protection,
                resistance_amplifier,
                amount,
            )?;
            player.health = health.health();
        }
        return Ok(());
    }
    if spec.name == "minecraft:saturation" {
        let amount = spec.amplifier.saturating_add(1);
        player.food.eat_properties(amount, (amount * 2) as f32);
        return Ok(());
    }

    let incoming = ActiveStatusEffect {
        id: spec.id,
        name: spec.name.clone(),
        duration: spec.duration,
        amplifier: spec.amplifier,
        ambient: spec.ambient,
        show_particles: spec.show_particles,
        show_icon: spec.show_icon,
        hidden: spec
            .hidden
            .as_deref()
            .map(active_status_effect_from_spec)
            .map(Box::new),
    };
    let update = match player.active_effects.get_mut(&spec.id) {
        Some(current) => {
            let before = (
                current.duration,
                current.amplifier,
                current.ambient,
                current.show_particles,
                current.show_icon,
            );
            let current_instance = active_status_effect_to_shared(current);
            let incoming_instance = active_status_effect_to_shared(&incoming);
            current_instance.update(&incoming_instance);
            *current = active_status_effect_from_shared(spec.id, &current_instance);
            before
                != (
                    current.duration,
                    current.amplifier,
                    current.ambient,
                    current.show_particles,
                    current.show_icon,
                )
        }
        None => {
            player.active_effects.insert(spec.id, incoming);
            true
        }
    };
    if update {
        send_status_effect(
            writer,
            player.entity_id,
            player
                .active_effects
                .get(&spec.id)
                .expect("effect inserted"),
        )?;
    }
    Ok(())
}

fn active_status_effect_from_spec(spec: &crate::resources::StatusEffectSpec) -> ActiveStatusEffect {
    ActiveStatusEffect {
        id: spec.id,
        name: spec.name.clone(),
        duration: spec.duration,
        amplifier: spec.amplifier,
        ambient: spec.ambient,
        show_particles: spec.show_particles,
        show_icon: spec.show_icon,
        hidden: spec
            .hidden
            .as_deref()
            .map(active_status_effect_from_spec)
            .map(Box::new),
    }
}

fn active_status_effect_to_shared(
    effect: &ActiveStatusEffect,
) -> horizon_world::status_effect::EffectInstance<String> {
    use horizon_world::status_effect::{Details, EffectInstance};
    EffectInstance::new(
        effect.name.clone(),
        Details {
            duration: effect.duration,
            amplifier: effect.amplifier,
            ambient: effect.ambient,
            visible: effect.show_particles,
            show_icon: effect.show_icon,
        },
        effect.hidden.as_deref().map(active_status_effect_to_shared),
    )
}

fn active_status_effect_from_shared(
    id: i32,
    effect: &horizon_world::status_effect::EffectInstance<String>,
) -> ActiveStatusEffect {
    let data = effect.read();
    let name = data.effect.clone();
    let details = data.details;
    let hidden = data.hidden.clone();
    drop(data);
    ActiveStatusEffect {
        id,
        name,
        duration: details.duration,
        amplifier: details.amplifier,
        ambient: details.ambient,
        show_particles: details.visible,
        show_icon: details.show_icon,
        hidden: hidden
            .as_ref()
            .map(|hidden| active_status_effect_from_shared(id, hidden))
            .map(Box::new),
    }
}

fn tick_down_status_effect(effect: &mut ActiveStatusEffect) {
    if let Some(hidden) = effect.hidden.as_deref_mut() {
        tick_down_status_effect(hidden);
    }
    if effect.duration != -1 && effect.duration != 0 {
        effect.duration = effect.duration.wrapping_sub(1);
    }
}

fn player_damage_protection(
    player: &PlayerSession,
    resources: &ServerResources,
    damage_name: &str,
) -> f32 {
    player.inventory.damage_protection(
        damage_name,
        &resources.damage_sources,
        resources.protection_enchantment_id,
        resources.fire_protection_enchantment_id,
        resources.blast_protection_enchantment_id,
        resources.projectile_protection_enchantment_id,
        resources.feather_falling_enchantment_id,
    )
}

fn hurt_player_environmentally(
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    difficulty: horizon_world::food::Difficulty,
    damage_name: &str,
    amount: f32,
) -> Result<(), String> {
    if matches!(player.game_mode, 1 | 3) {
        return Ok(());
    }
    let damage_types = &world.resources.damage_sources;
    if player_effect_amplifier(player, "minecraft:fire_resistance").is_some()
        && damage_types
            .id(damage_name)
            .is_some_and(|id| damage_types.in_tag(id, "minecraft:is_fire"))
    {
        return Ok(());
    }
    let protection = player_damage_protection(player, &world.resources, damage_name);
    let resistance_amplifier = player_effect_amplifier(player, "minecraft:resistance");
    let equipment_modifiers = player.inventory.equipped_attribute_modifiers(
        player.selected_slot,
        &world.resources.item_ids,
        &world.resources.item_defaults,
    );
    if let Some(health) = player.health_state.as_mut() {
        health.apply_equipment_modifiers(&equipment_modifiers)?;
        let damage_result = crate::survival::hurt(
            health,
            damage_types,
            damage_name,
            &mut player.food,
            difficulty,
            false,
            player.server_tick,
            protection,
            resistance_amplifier,
            amount,
        );
        let cleanup_result = health.clear_equipment_modifiers();
        damage_result?;
        cleanup_result?;
        player.health = health.health();
    }
    Ok(())
}

fn player_effect_amplifier(player: &PlayerSession, effect_name: &str) -> Option<i32> {
    player
        .active_effects
        .values()
        .find(|effect| effect.name == effect_name && effect.duration > 0)
        .map(|effect| effect.amplifier.max(0))
}

fn apply_consume_effects(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    effects: &[crate::resources::ConsumeEffect],
) -> Result<(), String> {
    for effect in effects {
        match effect {
            crate::resources::ConsumeEffect::ApplyStatus {
                effects,
                probability,
            } => {
                // ApplyStatusEffectsConsumeEffect draws once even for p=1.
                if player.player_random.next_float() < *probability {
                    for effect in effects {
                        add_status_effect(writer, player, world, effect)?;
                    }
                }
            }
            crate::resources::ConsumeEffect::RemoveStatus(targets) => {
                let ids: Vec<i32> = match targets {
                    crate::resources::StatusEffectSet::Ids(ids) => ids.clone(),
                    crate::resources::StatusEffectSet::Tag(tag) => world
                        .resources
                        .synchronized_registries
                        .tag_ids("minecraft:mob_effect", tag)
                        .unwrap_or_default()
                        .to_vec(),
                };
                for id in ids {
                    if player.active_effects.remove(&id).is_some() {
                        remove_status_effect(writer, player.entity_id, id)?;
                    }
                }
            }
            crate::resources::ConsumeEffect::ClearStatus => {
                let ids: Vec<_> = player.active_effects.drain().map(|(id, _)| id).collect();
                for id in ids {
                    remove_status_effect(writer, player.entity_id, id)?;
                }
            }
            crate::resources::ConsumeEffect::PlaySound(sound) => {
                let x = (player.position[0] * 8.0) as i32;
                let y = (player.position[1] * 8.0) as i32;
                let z = (player.position[2] * 8.0) as i32;
                let sound = match sound {
                    crate::resources::SoundEventRef::Registry(id) => (*id, None),
                    crate::resources::SoundEventRef::Direct { name, fixed_range } => {
                        (-1, Some((name.clone(), *fixed_range)))
                    }
                };
                writer
                    .send(
                        &play::Clientbound::Sound(play::Sound {
                            sound,
                            source: 7,
                            x,
                            y,
                            z,
                            volume: 1.0,
                            pitch: 1.0,
                            seed: player.player_random.next_long(),
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("play consume-effect sound: {error}"))?;
            }
            crate::resources::ConsumeEffect::TeleportRandomly {
                diameter,
                directional_particles,
            } => {
                chorus_fruit_teleport(writer, player, world, *diameter, *directional_particles)?;
            }
        }
    }
    Ok(())
}

fn chorus_fruit_teleport(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    diameter: f32,
    directional_particles: bool,
) -> Result<(), String> {
    if !player.loaded || player.awaiting_teleport.is_some() || player.game_mode == 3 {
        return Ok(());
    }
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let resident = runtime
        .dimension("minecraft:overworld")
        .expect("the Play Overworld is registered")
        .resident();
    let level = resident.level();
    let min_y = level.min_y();
    let max_y = level.max_y();

    let old_position = player.position;
    for _ in 0..16 {
        let x =
            player.position[0] + (player.player_random.next_double() - 0.5) * f64::from(diameter);
        let y = (player.position[1]
            + (player.player_random.next_double() - 0.5) * f64::from(diameter))
        .clamp(f64::from(min_y), f64::from(max_y - 1));
        let z =
            player.position[2] + (player.player_random.next_double() - 0.5) * f64::from(diameter);
        let mut support = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        if !level.is_loaded(support) {
            continue;
        }
        let mut landing_y = None;
        while support.y > min_y {
            support.y -= 1;
            if !level.is_loaded(support) {
                break;
            }
            let facts = world.resources.behaviours.facts(level.block_state(support));
            if facts.flags & state_flags::FULL_COLLISION != 0
                && facts.flags & state_flags::LIQUID == 0
            {
                landing_y = Some(support.y.saturating_add(1));
                break;
            }
        }
        let Some(landing_y) = landing_y else {
            continue;
        };
        // Validate the player's standing volume at all intersected block
        // cells. The current PLAY owner has no world-border owner yet.
        let target = [x, f64::from(landing_y), z];
        let min_x = (target[0] - 0.3).floor() as i32;
        let max_x = (target[0] + 0.3).floor() as i32;
        let min_z = (target[2] - 0.3).floor() as i32;
        let max_z = (target[2] + 0.3).floor() as i32;
        let min_body_y = target[1].floor() as i32;
        let max_body_y = (target[1] + 1.8).floor() as i32;
        let mut clear = true;
        'body: for block_x in min_x..=max_x {
            for block_y in min_body_y..=max_body_y {
                for block_z in min_z..=max_z {
                    let pos = BlockPos::new(block_x, block_y, block_z);
                    if !level.is_loaded(pos) {
                        clear = false;
                        break 'body;
                    }
                    let facts = world.resources.behaviours.facts(level.block_state(pos));
                    if facts.flags & state_flags::COLLISION_EMPTY == 0
                        || facts.flags & state_flags::LIQUID != 0
                    {
                        clear = false;
                        break 'body;
                    }
                }
            }
        }
        if !clear {
            continue;
        }
        drop(runtime);
        player.send_correction(writer, target)?;
        player.fall_distance = 0.0;
        writer
            .send(
                &play::Clientbound::EntityEvent(play::EntityEvent {
                    id: player.entity_id,
                    event: 46,
                })
                .encode(),
            )
            .map_err(|error| format!("send chorus-fruit teleport event: {error}"))?;
        if directional_particles {
            let origin = BlockPos::new(
                old_position[0].floor() as i32,
                old_position[1].floor() as i32,
                old_position[2].floor() as i32,
            );
            let destination = BlockPos::new(
                target[0].floor() as i32,
                target[1].floor() as i32,
                target[2].floor() as i32,
            );
            let axis = |from: i32, to: i32| to.wrapping_sub(from).clamp(-127, 127) + 127;
            let offset = (axis(origin.x, destination.x) << 16)
                | (axis(origin.y, destination.y) << 8)
                | axis(origin.z, destination.z);
            writer
                .send(
                    &play::Clientbound::LevelEvent(play::LevelEvent {
                        kind: 2017,
                        pos: [origin.x, origin.y, origin.z],
                        data: offset,
                        global: false,
                    })
                    .encode(),
                )
                .map_err(|error| format!("send chorus-fruit particles: {error}"))?;
        }
        if let Some(sound) = world
            .resources
            .builtin_registries
            .get("minecraft:sound_event")
            .and_then(|ids| ids.id("minecraft:item.chorus_fruit.teleport"))
        {
            writer
                .send(
                    &play::Clientbound::Sound(play::Sound {
                        sound: (sound, None),
                        source: 7,
                        x: (target[0] * 8.0) as i32,
                        y: (target[1] * 8.0) as i32,
                        z: (target[2] * 8.0) as i32,
                        volume: 1.0,
                        pitch: 1.0,
                        seed: player.player_random.next_long(),
                    })
                    .encode(),
                )
                .map_err(|error| format!("play chorus-fruit teleport sound: {error}"))?;
        }
        return Ok(());
    }
    Ok(())
}

fn advance_status_effects(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    let difficulty = match world.difficulty() {
        0 => horizon_world::food::Difficulty::Peaceful,
        1 => horizon_world::food::Difficulty::Easy,
        2 => horizon_world::food::Difficulty::Normal,
        _ => horizon_world::food::Difficulty::Hard,
    };
    let magic_protection = player_damage_protection(player, &world.resources, "minecraft:magic");
    let wither_protection = player_damage_protection(player, &world.resources, "minecraft:wither");
    let resistance_amplifier = player_effect_amplifier(player, "minecraft:resistance");
    let mut expired = Vec::new();
    for (&id, effect) in &mut player.active_effects {
        let duration = effect.duration;
        if duration == 0 {
            if let Some(hidden) = effect.hidden.take() {
                *effect = *hidden;
                send_status_effect(writer, player.entity_id, effect)?;
            } else {
                expired.push(id);
            }
            continue;
        }
        let periodic_interval = match effect.name.as_str() {
            "minecraft:regeneration" => Some(50_i32),
            "minecraft:poison" => Some(25_i32),
            "minecraft:wither" => Some(40_i32),
            _ => None,
        };
        if let Some(base_interval) = periodic_interval {
            let interval = base_interval
                .checked_shr(effect.amplifier as u32)
                .unwrap_or(0)
                .max(1);
            if duration > 0 && duration % interval == 0 {
                match effect.name.as_str() {
                    "minecraft:regeneration" => {
                        if let Some(health) = player.health_state.as_mut() {
                            health.heal(1.0)?;
                            player.health = health.health();
                        }
                    }
                    "minecraft:poison" if player.health > 1.0 => {
                        if let Some(health) = player.health_state.as_mut() {
                            crate::survival::hurt(
                                health,
                                &world.resources.damage_sources,
                                "minecraft:magic",
                                &mut player.food,
                                difficulty,
                                matches!(player.game_mode, 1 | 3),
                                player.server_tick,
                                magic_protection,
                                resistance_amplifier,
                                1.0,
                            )?;
                            player.health = health.health();
                        }
                    }
                    "minecraft:wither" => {
                        if let Some(health) = player.health_state.as_mut() {
                            crate::survival::hurt(
                                health,
                                &world.resources.damage_sources,
                                "minecraft:wither",
                                &mut player.food,
                                difficulty,
                                matches!(player.game_mode, 1 | 3),
                                player.server_tick,
                                wither_protection,
                                resistance_amplifier,
                                1.0,
                            )?;
                            player.health = health.health();
                        }
                    }
                    _ => {}
                }
            }
        }
        if effect.name == "minecraft:hunger" {
            player
                .food
                .add_exhaustion(0.005 * (effect.amplifier + 1) as f32);
        }
        tick_down_status_effect(effect);
        if effect.duration == 0 {
            if let Some(hidden) = effect.hidden.take() {
                *effect = *hidden;
                send_status_effect(writer, player.entity_id, effect)?;
            } else {
                expired.push(id);
            }
        } else if effect.duration > 0 && effect.duration % 600 == 0 {
            send_status_effect(writer, player.entity_id, effect)?;
        }
    }
    for id in expired {
        player.active_effects.remove(&id);
        remove_status_effect(writer, player.entity_id, id)?;
    }
    Ok(())
}

fn advance_food_use(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    let Some(state) = player.item_use.take() else {
        return Ok(());
    };
    if player
        .inventory
        .hand(state.hand, player.selected_slot)
        .is_none_or(|stack| stack.item != state.item_id)
    {
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    if player.server_tick.wrapping_sub(state.started_at) >= state.food.consume_ticks as u64 {
        finish_food_use(writer, player, world, state.hand, state.item_id, state.food)?;
    } else {
        player.item_use = Some(state);
    }
    Ok(())
}

fn process_use_item_on(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    action: play::UseItemOn,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::BlockChangedAck(play::BlockChangedAck {
                sequence: action.sequence,
            })
            .encode(),
        )
        .map_err(|error| format!("acknowledge block-use action: {error}"))?;

    // Match the reference's hit-point and reach checks before item/block behaviour.
    if action.hand < 0 || action.hand > 1 || !(0..=5).contains(&action.face) {
        return Ok(());
    }
    let hit_is_near_block = action
        .cursor
        .iter()
        .all(|coordinate| (f64::from(*coordinate) - 0.5).abs() < 1.0000001);
    if !hit_is_near_block || !player.loaded || player.awaiting_teleport.is_some() {
        return Ok(());
    }
    let Some(world) = world else {
        return Ok(());
    };
    let eye = [
        player.position[0],
        player.position[1] + player.eye_height(),
        player.position[2],
    ];
    if !player_mining::within_block_range(eye, 5.5, action.pos) {
        return Ok(());
    }
    let pos = BlockPos::new(action.pos[0], action.pos[1], action.pos[2]);
    let face = Direction::ALL[action.face as usize];
    let hit = Vec3::new(
        f64::from(action.pos[0]) + f64::from(action.cursor[0]),
        f64::from(action.pos[1]) + f64::from(action.cursor[1]),
        f64::from(action.pos[2]) + f64::from(action.cursor[2]),
    );
    let mut runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dimension = runtime
        .dimension_mut("minecraft:overworld")
        .expect("the Play Overworld is registered");
    {
        let resident = dimension.resident();
        if !resident.level().is_loaded(pos)
            || !(resident.level().min_y()..resident.level().max_y()).contains(&pos.y)
        {
            return Ok(());
        }
    }

    let held_item = player
        .inventory
        .hand(action.hand, player.selected_slot)
        .and_then(|stack| world.resources.item_ids.name(stack.item))
        .map(str::to_owned);
    // Block interaction gets first refusal. A Pass continues to vanilla
    // BlockItem placement if the selected stack has a registered block item.
    let interaction = dimension.resident_mut().use_without_item(
        &world.resources.behaviours,
        pos,
        face,
        hit,
        PlayerContext {
            yaw: player.yaw,
            pitch: player.pitch,
            may_build: true,
            can_eat: false,
            game_master: false,
        },
    );
    let mut placed = false;
    let mut spawned = false;
    if interaction == horizon_world::level::InteractionResult::Pass {
        // Spawn egg for a kind with a mob definition: the mob appears in
        // the cell the clicked face points at, facing the player. Kinds
        // without a definition yet do nothing and keep the egg.
        if let Some(kind) = held_item
            .as_deref()
            .and_then(|item| item.strip_suffix("_spawn_egg"))
            && let Some(definition) = crate::mob_entity::definition(kind)
        {
            let normal = face.normal();
            let position = [
                f64::from(pos.x + normal[0]) + 0.5,
                f64::from(pos.y + normal[1]),
                f64::from(pos.z + normal[2]) + 0.5,
            ];
            let max_health = world
                .resources
                .entity_attribute_default(kind, "minecraft:max_health")
                .map(|value| value as f32)
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or(definition.max_health);
            let spawned_id =
                world
                    .mob_entities
                    .spawn(definition, position, player.yaw + 180.0, max_health)?;
            // Spawn-egg mobs are persistence-required in vanilla.
            world.mob_entities.set_persistent(spawned_id);
            world
                .entity_chunks_to_save
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(entity_chunk(position));
            spawned = true;
            if player.game_mode != 1 {
                player
                    .inventory
                    .consume_hand(action.hand, player.selected_slot);
            }
        } else if let Some(item) = held_item.as_deref()
            && world.resources.behaviours.item_binding(item).is_some()
        {
            let outcome = dimension.resident_mut().place_block(
                &world.resources.behaviours,
                &PlaceContext {
                    clicked_pos: pos,
                    face,
                    hit,
                    inside: action.inside,
                    yaw: player.yaw,
                    pitch: player.pitch,
                    sneaking: player.input_flags & 0x20 != 0,
                    item: item.to_owned(),
                    can_use_game_master_blocks: player.game_mode == 1,
                },
            );
            if matches!(outcome, PlaceOutcome::Placed { .. }) {
                placed = true;
                if player.game_mode != 1 {
                    player
                        .inventory
                        .consume_hand(action.hand, player.selected_slot);
                }
            }
        }
    }
    let changes = runtime.take_block_changes();
    let events = runtime.take_level_events();
    drop(runtime);

    let chest_to_open = events.iter().find_map(|(dimension, event)| {
        let horizon_world::level::LevelEvent::Player {
            pos,
            state,
            effect: horizon_world::level::PlayerEffect::OpenMenu,
        } = event
        else {
            return None;
        };
        if dimension != "minecraft:overworld"
            || !world
                .resources
                .registry
                .state(*state)
                .is_some_and(|block| is_chest_block(&block.name))
        {
            return None;
        }
        Some(*pos)
    });
    let crafting_table_to_open = events.iter().find_map(|(dimension, event)| {
        let horizon_world::level::LevelEvent::Player {
            pos,
            state,
            effect: horizon_world::level::PlayerEffect::OpenMenu,
        } = event
        else {
            return None;
        };
        (dimension == "minecraft:overworld"
            && world
                .resources
                .registry
                .state(*state)
                .is_some_and(|block| block.name == "minecraft:crafting_table"))
        .then_some(*pos)
    });

    // Detect bed interaction: if use_without_item emitted a Sleep player
    // effect, set this player's individual respawn point to that bed position.
    for (dim, event) in &events {
        if dim == "minecraft:overworld" {
            if let horizon_world::level::LevelEvent::Player {
                pos: bed_pos,
                effect: horizon_world::level::PlayerEffect::Sleep,
                ..
            } = event
            {
                player.respawn_point = Some(crate::player_data::RespawnPoint {
                    dimension: "minecraft:overworld".into(),
                    pos: [bed_pos.x, bed_pos.y, bed_pos.z],
                    yaw: player.yaw,
                    pitch: 0.0,
                    forced: true,
                });
                // Sleep only at night (vanilla canSleep window); the
                // shared tick skips to morning once everyone sleeps.
                let daytime = {
                    let runtime = world
                        .runtime
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    runtime
                        .dimension("minecraft:overworld")
                        .map_or(0, |dimension| dimension.day_time().rem_euclid(24_000))
                };
                if (12_542..23_460).contains(&daytime) {
                    player.sleeping = true;
                } else {
                    writer
                        .send(
                            &play::Clientbound::SystemChat(play::SystemChat {
                                content: Tag::compound([(
                                    "translate",
                                    Tag::String("block.minecraft.bed.no_sleep".into()),
                                )]),
                                overlay: false,
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("send bed no-sleep message: {error}"))?;
                }
            }
        }
    }

    world.publish_block_changes(changes)?;
    world.publish_level_events(events)?;
    if let Some(pos) = chest_to_open {
        open_chest_menu(writer, player, world, pos)?;
    }
    if let Some(pos) = crafting_table_to_open {
        open_crafting_table_menu(writer, player, world, pos)?;
    }
    if placed || spawned {
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after placing block: {error}"))?;
    }
    Ok(())
}

fn is_chest_block(name: &str) -> bool {
    name == "minecraft:chest" || name == "minecraft:trapped_chest" || name.ends_with("copper_chest")
}

fn nbt_int(tag: &horizon_world::nbt::Tag, key: &str) -> Option<i32> {
    use horizon_world::nbt::Tag;
    match tag.get(key)? {
        Tag::Byte(value) => Some(i32::from(*value)),
        Tag::Short(value) => Some(i32::from(*value)),
        Tag::Int(value) => Some(*value),
        Tag::Long(value) => i32::try_from(*value).ok(),
        _ => None,
    }
}

fn read_chest_block_entity(
    root: &horizon_world::nbt::Tag,
    pos: BlockPos,
) -> Option<horizon_world::nbt::Compound> {
    let horizon_world::nbt::Tag::List(entities) = root.get("block_entities")? else {
        return None;
    };
    entities.iter().find_map(|entity| {
        (nbt_int(entity, "x") == Some(pos.x)
            && nbt_int(entity, "y") == Some(pos.y)
            && nbt_int(entity, "z") == Some(pos.z))
        .then(|| match entity {
            horizon_world::nbt::Tag::Compound(fields) => Some(fields.clone()),
            _ => None,
        })
        .flatten()
    })
}

fn chest_menu_positions(
    world: &PreparedPlayWorld,
    pos: BlockPos,
) -> Result<([BlockPos; 2], usize), String> {
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let resident = runtime
        .dimension("minecraft:overworld")
        .ok_or("the Play Overworld is not registered")?
        .resident();
    let state = resident.level().block_state(pos);
    let Some(block) = world.resources.registry.state(state) else {
        return Ok(([pos, pos], 1));
    };
    if !is_chest_block(&block.name) {
        return Ok(([pos, pos], 1));
    }
    let Some(kind) = block.properties.get("type").map(String::as_str) else {
        return Ok(([pos, pos], 1));
    };
    let Some(facing) = block.properties.get("facing").map(String::as_str) else {
        return Ok(([pos, pos], 1));
    };
    let (fx, fz) = match facing {
        "north" => (0, -1),
        "south" => (0, 1),
        "west" => (-1, 0),
        "east" => (1, 0),
        _ => return Ok(([pos, pos], 1)),
    };
    let (dx, dz) = match kind {
        "left" => (-fz, fx),
        "right" => (fz, -fx),
        _ => return Ok(([pos, pos], 1)),
    };
    let other = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
    let other_state = resident.level().block_state(other);
    let Some(other) = world.resources.registry.state(other_state) else {
        return Ok(([pos, pos], 1));
    };
    let other_kind = other.properties.get("type").map(String::as_str);
    let other_facing = other.properties.get("facing").map(String::as_str);
    let paired = other.name == block.name
        && other_facing == Some(facing)
        && other_kind.is_some_and(|other_kind| {
            other_kind != "single" && other_kind != kind && matches!(other_kind, "left" | "right")
        });
    if !paired {
        return Ok(([pos, pos], 1));
    }
    // ChestMenu's DoubleBlockCombiner stores the right half before the left.
    let positions = if kind == "right" {
        [pos, other_pos(pos, dx, dz)]
    } else {
        [other_pos(pos, dx, dz), pos]
    };
    Ok((positions, 2))
}

fn other_pos(pos: BlockPos, dx: i32, dz: i32) -> BlockPos {
    BlockPos::new(pos.x + dx, pos.y, pos.z + dz)
}

fn load_chest_menu_slots(
    world: &PreparedPlayWorld,
    positions: [BlockPos; 2],
    part_count: usize,
) -> Result<Vec<Option<Stack>>, String> {
    use horizon_world::nbt::{JavaString, Tag};
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dimension = runtime
        .dimension("minecraft:overworld")
        .ok_or("the Play Overworld is not registered")?;
    let mut menu_slots = Vec::with_capacity(part_count * 27);
    for pos in positions.into_iter().take(part_count) {
        let chunk = dimension.retained_chunk_data(pos.chunk()).ok_or_else(|| {
            format!(
                "chest chunk for ({},{},{}) is not retained",
                pos.x, pos.y, pos.z
            )
        })?;
        let block_entity = read_chest_block_entity(&chunk.root().tag, pos);
        let mut slots = vec![None; 27];
        if let Some(Tag::List(items)) = block_entity
            .as_ref()
            .and_then(|entity| entity.get(&JavaString::from("Items")))
        {
            for item in items {
                let Some(slot) = nbt_int(item, "Slot").and_then(|slot| usize::try_from(slot).ok())
                else {
                    continue;
                };
                if slot >= slots.len() {
                    continue;
                }
                if let Ok(stack) = world.resources.saved_item_nbt.read(item)
                    && stack.count > 0
                {
                    slots[slot] = Some(stack);
                }
            }
        }
        menu_slots.extend(slots);
    }
    Ok(menu_slots)
}

fn save_chest_menu_slots(
    world: &PreparedPlayWorld,
    positions: [BlockPos; 2],
    part_count: usize,
    slots: &[Option<Stack>],
) -> Result<(), String> {
    use horizon_world::nbt::{Compound, JavaString, Tag};
    let mut runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let dimension = runtime
        .dimension_mut("minecraft:overworld")
        .ok_or("the Play Overworld is not registered")?;
    for (part, pos) in positions.into_iter().take(part_count).enumerate() {
        let chunk = dimension.retained_chunk_data(pos.chunk()).ok_or_else(|| {
            format!(
                "chest chunk for ({},{},{}) is not retained",
                pos.x, pos.y, pos.z
            )
        })?;
        let mut block_entity =
            read_chest_block_entity(&chunk.root().tag, pos).unwrap_or_else(|| {
                let mut fields = Compound::new();
                let state = dimension.resident().level().block_state(pos);
                let name = world
                    .resources
                    .registry
                    .state(state)
                    .map(|block| block.name.as_str())
                    .filter(|name| is_chest_block(name))
                    .unwrap_or("minecraft:chest");
                fields.insert(JavaString::from("id"), Tag::String(JavaString::from(name)));
                fields.insert(JavaString::from("x"), Tag::Int(pos.x));
                fields.insert(JavaString::from("y"), Tag::Int(pos.y));
                fields.insert(JavaString::from("z"), Tag::Int(pos.z));
                fields
            });
        let mut items = Vec::new();
        let start = part * 27;
        for (slot, stack) in slots.iter().skip(start).take(27).enumerate() {
            let Some(stack) = stack.as_ref().filter(|stack| stack.count > 0) else {
                continue;
            };
            let mut saved = world
                .resources
                .saved_item_nbt
                .write(stack)
                .map_err(|error| format!("encode chest slot {slot}: {error}"))?;
            let Tag::Compound(fields) = &mut saved else {
                return Err("item stack encoder returned a non-compound chest item".into());
            };
            fields.insert(JavaString::from("Slot"), Tag::Byte(slot as i8));
            items.push(saved);
        }
        block_entity.insert(JavaString::from("Items"), Tag::List(items));
        dimension
            .update_block_entities(pos.chunk(), [(pos, Some(block_entity))])
            .map_err(|error| format!("store chest inventory in chunk NBT: {error}"))?;
    }
    Ok(())
}

/// World day number (for villager restock).
fn world_day(world: &PreparedPlayWorld) -> i64 {
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    runtime
        .dimension("minecraft:overworld")
        .map_or(0, |dimension| dimension.day_time())
        .div_euclid(24_000)
}

fn merchant_offers_packet(
    world: &PreparedPlayWorld,
    container: i32,
    mob: &MobEntity,
) -> Option<play::MerchantOffers> {
    let profession = mob
        .villager_profession
        .clone()
        .unwrap_or_else(|| crate::mob_entity::villager_profession_for(mob.uuid).to_owned());
    let mut offers = Vec::new();
    for (index, offer) in crate::mob_entity::villager_offers(&profession, mob.villager_level)
        .into_iter()
        .enumerate()
    {
        let cost =
            |item: (&str, i32)| {
                world.resources.item_ids.id(item.0).map(|id| {
                    horizon_protocol::packets::play::NetCost {
                        item: id,
                        count: item.1,
                        components: Vec::new(),
                    }
                })
            };
        offers.push(horizon_protocol::packets::play::NetOffer {
            cost_a: cost(offer.cost_a)?,
            result: item_stack_by_name(world, offer.result.0, offer.result.1)?,
            cost_b: match offer.cost_b {
                Some(cost_b) => Some(cost(cost_b)?),
                None => None,
            },
            out_of_stock: mob.trade_uses.get(index).copied().unwrap_or(0) >= offer.max_uses,
            uses: mob.trade_uses.get(index).copied().unwrap_or(0),
            max_uses: offer.max_uses,
            xp: offer.xp,
            special_price: 0,
            price_multiplier: 0.05,
            demand: 0,
        });
    }
    Some(play::MerchantOffers {
        container,
        offers,
        level: i32::from(mob.villager_level),
        xp: mob.villager_xp,
        show_progress: true,
        can_restock: true,
    })
}

/// The offer the current payment slots satisfy, if any: the selected
/// offer wins, otherwise the first matching in-stock offer (vanilla
/// `MerchantMenu.getResult` recomputes from the payment slots).
fn merchant_result(
    world: &PreparedPlayWorld,
    menu: &OpenMerchant,
    mob: &MobEntity,
) -> Option<(usize, crate::mob_entity::TradeOffer, Stack)> {
    let profession = mob
        .villager_profession
        .clone()
        .unwrap_or_else(|| crate::mob_entity::villager_profession_for(mob.uuid).to_owned());
    let offers = crate::mob_entity::villager_offers(&profession, mob.villager_level);
    let satisfies = |slot: &Option<Stack>, want: Option<(&str, i32)>| match (slot, want) {
        (_, None) => true,
        (Some(stack), Some((name, count))) => {
            stack.count >= count && world.resources.item_ids.name(stack.item) == Some(name)
        }
        (None, Some(_)) => false,
    };
    let mut order: Vec<usize> = menu.selected.into_iter().collect();
    order.extend((0..offers.len()).filter(|index| Some(*index) != menu.selected));
    for index in order {
        let offer = offers[index];
        if mob.trade_uses.get(index).copied().unwrap_or(0) >= offer.max_uses {
            continue;
        }
        if satisfies(&menu.costs[0], Some(offer.cost_a))
            && satisfies(&menu.costs[1], offer.cost_b)
            && let Some(result) = item_stack_by_name(world, offer.result.0, offer.result.1)
        {
            return Some((index, offer, result));
        }
    }
    None
}

fn send_merchant_state(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &PlayerSession,
    world: &PreparedPlayWorld,
    menu: &OpenMerchant,
) -> Result<(), String> {
    let result = world
        .mob_entities
        .get(menu.villager_id)
        .and_then(|mob| merchant_result(world, menu, &mob))
        .map(|(_, _, result)| result);
    writer
        .send(
            &play::Clientbound::ContainerSetContent(player.inventory.merchant_menu_packet(
                menu.container,
                menu.state_id,
                &menu.costs,
                result,
            ))
            .encode(),
        )
        .map_err(|error| format!("sync merchant menu: {error}"))
}

fn open_merchant_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    mob: &MobEntity,
) -> Result<(), String> {
    if let Some(chest) = player.open_chest {
        close_invalid_chest_menu(writer, player, world, chest.container)?;
    }
    if player.crafting_table.is_some() {
        close_crafting_table_menu(writer, player, Some(world), true)?;
    }
    if player.merchant.is_some() {
        close_merchant_menu(writer, player, Some(world), true)?;
    }
    world.mob_entities.restock_trades(mob.id, world_day(world));
    let Some(mob) = world.mob_entities.get(mob.id) else {
        return Ok(());
    };
    let menu_type = world
        .resources
        .builtin_registries
        .get("minecraft:menu")
        .and_then(|ids| ids.id("minecraft:merchant"))
        .ok_or("built-in menu registry has no minecraft:merchant")?;
    let title = match &mob.custom_name {
        Some(name) => horizon_world::nbt::Tag::compound([(
            "text",
            horizon_world::nbt::Tag::String(name.as_str().into()),
        )]),
        None => horizon_world::nbt::Tag::compound([(
            "translate",
            horizon_world::nbt::Tag::String("entity.minecraft.villager".into()),
        )]),
    };
    writer
        .send(
            &play::Clientbound::OpenScreen(play::OpenScreen {
                container: 3,
                menu: menu_type,
                title,
            })
            .encode(),
        )
        .map_err(|error| format!("open merchant menu: {error}"))?;
    let menu = OpenMerchant {
        container: 3,
        villager_id: mob.id,
        costs: [None, None],
        selected: None,
        state_id: 1,
    };
    if let Some(offers) = merchant_offers_packet(world, menu.container, &mob) {
        writer
            .send(&play::Clientbound::MerchantOffers(offers).encode())
            .map_err(|error| format!("send merchant offers: {error}"))?;
    }
    player.merchant = Some(menu.clone());
    send_merchant_state(writer, player, world, &menu)
}

fn close_merchant_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
    notify_client: bool,
) -> Result<(), String> {
    let Some(mut menu) = player.merchant.take() else {
        return Ok(());
    };
    if notify_client {
        writer
            .send(
                &play::Clientbound::ContainerClose(play::ContainerClose {
                    container: menu.container,
                })
                .encode(),
            )
            .map_err(|error| format!("close merchant menu: {error}"))?;
    }
    if let Some(world) = world {
        let max_stack = |item: i32| {
            world
                .resources
                .item_ids
                .name(item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64)
        };
        let mut overflow = player
            .inventory
            .return_merchant_costs(&mut menu.costs, max_stack);
        if let Some(stack) = player.inventory.return_carried_to_storage(max_stack) {
            overflow.push(stack);
        }
        for stack in overflow {
            world.item_entities.spawn(
                stack,
                [
                    player.position[0],
                    player.position[1] + 0.25,
                    player.position[2],
                ],
                [0.0, 0.1, 0.0],
            )?;
        }
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after closing merchant: {error}"))?;
    }
    Ok(())
}

fn process_select_trade(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    index: i32,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    let Some(mut menu) = player.merchant.clone() else {
        return Ok(());
    };
    let Some(mob) = world.mob_entities.get(menu.villager_id) else {
        return close_merchant_menu(writer, player, Some(world), true);
    };
    let profession = mob
        .villager_profession
        .clone()
        .unwrap_or_else(|| crate::mob_entity::villager_profession_for(mob.uuid).to_owned());
    let offers = crate::mob_entity::villager_offers(&profession, mob.villager_level);
    let Ok(index) = usize::try_from(index) else {
        return Ok(());
    };
    let Some(offer) = offers.get(index) else {
        return Ok(());
    };
    menu.selected = Some(index);
    if let (Some(cost_a), cost_b) = (
        item_stack_by_name(world, offer.cost_a.0, offer.cost_a.1),
        offer
            .cost_b
            .and_then(|cost| item_stack_by_name(world, cost.0, cost.1)),
    ) {
        player
            .inventory
            .fill_trade_costs(&mut menu.costs, &cost_a, cost_b.as_ref(), |item| {
                world
                    .resources
                    .item_ids
                    .name(item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64)
            });
    }
    menu.state_id = menu.state_id.wrapping_add(1) & 0x7fff;
    player.merchant = Some(menu.clone());
    send_merchant_state(writer, player, world, &menu)
}

fn process_merchant_click(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    packet: play::ContainerClick,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    let Some(mut menu) = player.merchant.clone() else {
        return Ok(());
    };
    let Some(mob) = world.mob_entities.get(menu.villager_id) else {
        return close_merchant_menu(writer, player, Some(world), true);
    };
    // Walking away closes the trade, like a chest menu.
    let distance = (0..3)
        .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
        .sum::<f64>();
    if distance > 64.0 {
        return close_merchant_menu(writer, player, Some(world), true);
    }
    let max_stack = |item: i32| {
        world
            .resources
            .item_ids
            .name(item)
            .map(|name| world.resources.loot.max_stack(name))
            .unwrap_or(64)
    };
    if packet.state == menu.state_id {
        if packet.slot == 2 && matches!(packet.input, 0 | 1) {
            // Take the result: complete the trade (shift-click repeats
            // while payment and stock last).
            let repeats = if packet.input == 1 { 64 } else { 1 };
            let mut traded = false;
            let mut levelled = false;
            for _ in 0..repeats {
                let Some(mob) = world.mob_entities.get(menu.villager_id) else {
                    break;
                };
                let Some((index, offer, result)) = merchant_result(world, &menu, &mob) else {
                    break;
                };
                if !world
                    .mob_entities
                    .record_trade(menu.villager_id, index, offer.max_uses)
                {
                    break;
                }
                for (slot, want) in menu
                    .costs
                    .iter_mut()
                    .zip([Some(offer.cost_a), offer.cost_b])
                {
                    if let (Some(stack), Some((_, count))) = (slot.as_mut(), want) {
                        stack.count -= count;
                        if stack.count <= 0 {
                            *slot = None;
                        }
                    }
                }
                let limit = max_stack(result.item);
                if let Some(overflow) = player.inventory.take_trade_result(result, limit) {
                    world.item_entities.spawn(
                        overflow,
                        player.death_drop_position(),
                        [0.0, 0.1, 0.0],
                    )?;
                }
                if world
                    .mob_entities
                    .add_villager_xp(menu.villager_id, offer.xp)
                {
                    levelled = true;
                }
                // Vanilla rewards player XP for most trades.
                {
                    let mut random = world
                        .loot_random
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    world.experience_orbs.spawn_reward(
                        offer.xp.max(0) as u32,
                        mob.position,
                        &mut *random,
                    )?;
                }
                traded = true;
                if packet.input == 0 {
                    break;
                }
            }
            if traded {
                world.publish_named_sound(
                    mob.position,
                    "minecraft:entity.villager.trade",
                    1.0,
                    1.0,
                )?;
                if levelled {
                    world.publish_named_sound(
                        mob.position,
                        "minecraft:entity.villager.yes",
                        1.0,
                        1.0,
                    )?;
                }
                if let Some(mob) = world.mob_entities.get(menu.villager_id)
                    && let Some(offers) = merchant_offers_packet(world, menu.container, &mob)
                {
                    writer
                        .send(&play::Clientbound::MerchantOffers(offers).encode())
                        .map_err(|error| format!("refresh merchant offers: {error}"))?;
                }
            }
        } else if packet.input == 1 {
            player
                .inventory
                .quick_move_merchant_menu(&mut menu.costs, packet.slot, max_stack);
        } else {
            player.inventory.click_merchant_menu(
                &mut menu.costs,
                packet.slot,
                packet.button,
                packet.input,
                max_stack,
            );
        }
    }
    menu.state_id = menu.state_id.wrapping_add(1) & 0x7fff;
    player.merchant = Some(menu.clone());
    send_merchant_state(writer, player, world, &menu)
}

fn open_chest_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    pos: BlockPos,
) -> Result<(), String> {
    use horizon_world::nbt::{JavaString, Tag};
    if player.crafting_table.is_some() {
        close_crafting_table_menu(writer, player, Some(world), true)?;
    }
    let (positions, part_count) = chest_menu_positions(world, pos)?;
    let menu_name = if part_count == 2 {
        "minecraft:generic_9x6"
    } else {
        "minecraft:generic_9x3"
    };
    let menu_type = world
        .resources
        .builtin_registries
        .get("minecraft:menu")
        .and_then(|ids| ids.id(menu_name))
        .ok_or_else(|| format!("built-in menu registry has no {menu_name}"))?;
    let slots = load_chest_menu_slots(world, positions, part_count)?;
    let title = Tag::compound([(
        "translate",
        Tag::String(JavaString::from(if part_count == 2 {
            "container.chestDouble"
        } else {
            "container.chest"
        })),
    )]);
    writer
        .send(
            &play::Clientbound::OpenScreen(play::OpenScreen {
                container: 1,
                menu: menu_type,
                title,
            })
            .encode(),
        )
        .map_err(|error| format!("open chest menu: {error}"))?;
    player.open_chest = Some(OpenChestMenu {
        container: 1,
        positions,
        part_count,
        state_id: 1,
    });
    writer
        .send(
            &play::Clientbound::ContainerSetContent(
                player.inventory.chest_menu_packet(1, 1, &slots),
            )
            .encode(),
        )
        .map_err(|error| format!("send initial chest contents: {error}"))
}

fn process_chest_click(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    packet: play::ContainerClick,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    let Some(mut menu) = player.open_chest else {
        return Ok(());
    };
    if !chest_menu_still_valid(player, world, menu) {
        close_invalid_chest_menu(writer, player, world, menu.container)?;
        return Ok(());
    }
    let mut slots = load_chest_menu_slots(world, menu.positions, menu.part_count)?;
    if packet.state == menu.state_id {
        let max_stack = |item| {
            world
                .resources
                .item_ids
                .name(item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64)
        };
        let changed = match packet.input {
            0 => player.inventory.click_chest_menu(
                &mut slots,
                packet.slot,
                packet.button,
                packet.input,
                max_stack,
            ),
            1 if matches!(packet.button, 0 | 1) => {
                player
                    .inventory
                    .quick_move_chest_menu(&mut slots, packet.slot, max_stack)
            }
            _ => false,
        };
        if changed {
            save_chest_menu_slots(world, menu.positions, menu.part_count, &slots)?;
        }
    }
    menu.state_id = menu.state_id.wrapping_add(1) & 0x7fff;
    player.open_chest = Some(menu);
    writer
        .send(
            &play::Clientbound::ContainerSetContent(player.inventory.chest_menu_packet(
                menu.container,
                menu.state_id,
                &slots,
            ))
            .encode(),
        )
        .map_err(|error| format!("sync chest menu after click: {error}"))
}

/// Mirrors `Container.stillValidBlockEntity` from the dedicated reference:
/// each half must still resolve to the same chest menu, and every half must
/// remain inside the player's block interaction range plus the 4-block buffer.
/// Called both when handling a click and after accepted player movement.
fn chest_menu_still_valid(
    player: &PlayerSession,
    world: &PreparedPlayWorld,
    menu: OpenChestMenu,
) -> bool {
    if !player.loaded || player.awaiting_teleport.is_some() {
        return false;
    }
    let Ok((positions, part_count)) = chest_menu_positions(world, menu.positions[0]) else {
        return false;
    };
    if positions != menu.positions || part_count != menu.part_count {
        return false;
    }

    let eye = [
        player.position[0],
        player.position[1] + player.eye_height(),
        player.position[2],
    ];
    let range = (if player.game_mode == 1 { 5.0 } else { 4.5 }) + 4.0;
    menu.positions[..menu.part_count].iter().all(|pos| {
        (0..3)
            .map(|axis| {
                let min = f64::from([pos.x, pos.y, pos.z][axis]);
                (min - eye[axis])
                    .max(eye[axis] - min - 1.0)
                    .max(0.0)
                    .powi(2)
            })
            .sum::<f64>()
            < range * range
    })
}

fn close_invalid_chest_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    container: i32,
) -> Result<(), String> {
    player.open_chest = None;
    writer
        .send(&play::Clientbound::ContainerClose(play::ContainerClose { container }).encode())
        .map_err(|error| format!("close invalid chest menu: {error}"))?;
    if let Some(stack) = player.inventory.return_carried_to_storage(|item| {
        world
            .resources
            .item_ids
            .name(item)
            .map(|name| world.resources.loot.max_stack(name))
            .unwrap_or(64)
    }) {
        world
            .item_entities
            .spawn(stack, player.death_drop_position(), [0.0, 0.1, 0.0])?;
    }
    writer
        .send(&play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode())
        .map_err(|error| format!("sync inventory after invalid chest menu: {error}"))
}

fn open_crafting_table_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    position: BlockPos,
) -> Result<(), String> {
    if let Some(menu) = player.open_chest {
        close_invalid_chest_menu(writer, player, world, menu.container)?;
    }
    if player.crafting_table.is_some() {
        close_crafting_table_menu(writer, player, Some(world), true)?;
    }
    let menu_type = world
        .resources
        .builtin_registries
        .get("minecraft:menu")
        .and_then(|ids| ids.id("minecraft:crafting"))
        .ok_or("built-in menu registry has no minecraft:crafting")?;
    let title = horizon_world::nbt::Tag::compound([(
        "translate",
        horizon_world::nbt::Tag::String("container.crafting".into()),
    )]);
    writer
        .send(
            &play::Clientbound::OpenScreen(play::OpenScreen {
                container: 2,
                menu: menu_type,
                title,
            })
            .encode(),
        )
        .map_err(|error| format!("open crafting table menu: {error}"))?;
    let menu = OpenCraftingTable {
        container: 2,
        position,
        grid: std::array::from_fn(|_| None),
        state_id: 1,
        quick_craft: crate::inventory::QuickCraftState::default(),
    };
    player.crafting_table = Some(menu.clone());
    writer
        .send(
            &play::Clientbound::ContainerSetContent(
                player
                    .inventory
                    .crafting_table_packet(2, 1, &menu.grid, None),
            )
            .encode(),
        )
        .map_err(|error| format!("send initial crafting table contents: {error}"))
}

fn crafting_table_is_valid(
    player: &PlayerSession,
    world: &PreparedPlayWorld,
    pos: BlockPos,
) -> bool {
    if !player.loaded || player.awaiting_teleport.is_some() {
        return false;
    }
    let state = {
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(dimension) = runtime.dimension("minecraft:overworld") else {
            return false;
        };
        dimension.resident().level().block_state(pos)
    };
    if !world
        .resources
        .registry
        .state(state)
        .is_some_and(|block| block.name == "minecraft:crafting_table")
    {
        return false;
    }
    let eye = [
        player.position[0],
        player.position[1] + player.eye_height(),
        player.position[2],
    ];
    let range = (if player.game_mode == 1 { 5.0 } else { 4.5 }) + 4.0;
    (0..3)
        .map(|axis| {
            let min = f64::from([pos.x, pos.y, pos.z][axis]);
            (min - eye[axis])
                .max(eye[axis] - min - 1.0)
                .max(0.0)
                .powi(2)
        })
        .sum::<f64>()
        < range * range
}

fn crafting_table_result(
    world: Option<&PreparedPlayWorld>,
    grid: &[Option<Stack>; 9],
) -> Option<Stack> {
    let world = world?;
    crate::crafting::player_recipe(
        world.resources.loot.crafting_recipes(),
        grid,
        3,
        3,
        &world.resources.item_ids,
        &world.resources.loot,
    )
    .map(|(result, _, _)| result)
}

fn process_place_recipe(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    packet: horizon_protocol::packets::recipes::PlaceRecipe,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    let is_table = packet.container != 0
        && player
            .crafting_table
            .as_ref()
            .is_some_and(|menu| menu.container == packet.container);
    if packet.container != 0 && !is_table {
        return Ok(());
    }
    if is_table
        && !player
            .crafting_table
            .as_ref()
            .is_some_and(|menu| crafting_table_is_valid(player, world, menu.position))
    {
        return close_crafting_table_menu(writer, player, Some(world), true);
    }
    if packet.container == 0 && (player.open_chest.is_some() || player.crafting_table.is_some()) {
        return Ok(());
    }
    let (width, height) = if is_table { (3, 3) } else { (2, 2) };
    let recipe_data = world.resources.loot.crafting_recipes();
    let Some(requirements) = crate::crafting::placement_for_display(
        recipe_data,
        packet.recipe,
        width,
        height,
        &world.resources.item_ids,
        &world.resources.builtin_registries,
        &world.resources.loot,
        &player.known_recipes,
    ) else {
        return Ok(());
    };
    let placed = if is_table {
        let Some(menu) = player.crafting_table.as_mut() else {
            return Ok(());
        };
        let placed = player.inventory.place_crafting_recipe(
            Some(&mut menu.grid),
            &requirements,
            packet.use_max,
            |item| {
                world
                    .resources
                    .item_ids
                    .name(item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64)
            },
        );
        if placed {
            menu.state_id = menu.state_id.wrapping_add(1);
            menu.quick_craft.reset();
            let result = crafting_table_result(Some(world), &menu.grid);
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(
                        player.inventory.crafting_table_packet(
                            menu.container,
                            menu.state_id,
                            &menu.grid,
                            result,
                        ),
                    )
                    .encode(),
                )
                .map_err(|error| {
                    format!("sync recipe-book placement in crafting table: {error}")
                })?;
        }
        placed
    } else {
        let placed =
            player
                .inventory
                .place_crafting_recipe(None, &requirements, packet.use_max, |item| {
                    world
                        .resources
                        .item_ids
                        .name(item)
                        .map(|name| world.resources.loot.max_stack(name))
                        .unwrap_or(64)
                });
        if placed {
            refresh_player_crafting_result(player, Some(world));
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| {
                    format!("sync recipe-book placement in player inventory: {error}")
                })?;
        }
        placed
    };
    if !placed {
        if let Some(display) = crate::crafting::recipe_book_entries(
            recipe_data,
            &world.resources.item_ids,
            &world.resources.builtin_registries,
            &player.known_recipes,
            &player.recipes_to_display,
        )
        .into_iter()
        .find(|entry| entry.id == packet.recipe)
        .map(|entry| entry.display)
        {
            writer
                .send(
                    &play::Clientbound::PlaceGhostRecipe(
                        horizon_protocol::packets::recipes::PlaceGhostRecipe {
                            container: packet.container,
                            display,
                        },
                    )
                    .encode(),
                )
                .map_err(|error| format!("send unavailable recipe ghost: {error}"))?;
        }
    }
    Ok(())
}

fn process_crafting_table_click(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    packet: play::ContainerClick,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    let Some(mut menu) = player.crafting_table.take() else {
        return Ok(());
    };
    if !crafting_table_is_valid(player, world, menu.position) {
        player.crafting_table = Some(menu);
        return close_crafting_table_menu(writer, player, Some(world), true);
    }

    let mut overflow = Vec::new();
    if packet.state == menu.state_id {
        if packet.input == 5 {
            player.inventory.quick_craft_table(
                &mut menu.grid,
                &mut menu.quick_craft,
                packet.slot,
                packet.button,
                player.game_mode == 1,
                |item| {
                    world
                        .resources
                        .item_ids
                        .name(item)
                        .map(|name| world.resources.loot.max_stack(name))
                        .unwrap_or(64)
                },
            );
        } else if player.inventory.cancel_quick_craft(&mut menu.quick_craft) {
            // AbstractContainerMenu.click resets an active drag and ignores
            // the non-drag click that interrupted it.
        } else if packet.slot == 0 && packet.input == 1 && matches!(packet.button, 0 | 1) {
            // CraftingMenu.quickMoveStack repeatedly takes the current result
            // while the whole output fits in player storage and the recipe
            // remains valid. Bound the loop by the maximum vanilla grid stack.
            for _ in 0..128 {
                let Some((result, consumed, remainders)) = crate::crafting::player_recipe(
                    world.resources.loot.crafting_recipes(),
                    &menu.grid,
                    3,
                    3,
                    &world.resources.item_ids,
                    &world.resources.loot,
                ) else {
                    break;
                };
                let result_limit = world
                    .resources
                    .item_ids
                    .name(result.item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64);
                let remainders = remainders
                    .into_iter()
                    .map(|(slot, stack)| {
                        let limit = world
                            .resources
                            .item_ids
                            .name(stack.item)
                            .map(|name| world.resources.loot.max_stack(name))
                            .unwrap_or(64);
                        (slot, stack, limit)
                    })
                    .collect::<Vec<_>>();
                let Some(drops) = player.inventory.take_external_crafting_result_to_inventory(
                    &mut menu.grid,
                    result,
                    &consumed,
                    &remainders,
                    result_limit,
                ) else {
                    break;
                };
                overflow.extend(drops);
            }
        } else if packet.slot == 0 && packet.input == 0 && packet.button == 0 {
            if let Some((result, consumed, remainders)) = crate::crafting::player_recipe(
                world.resources.loot.crafting_recipes(),
                &menu.grid,
                3,
                3,
                &world.resources.item_ids,
                &world.resources.loot,
            ) {
                let result_limit = world
                    .resources
                    .item_ids
                    .name(result.item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64);
                let remainders = remainders
                    .into_iter()
                    .map(|(slot, stack)| {
                        let limit = world
                            .resources
                            .item_ids
                            .name(stack.item)
                            .map(|name| world.resources.loot.max_stack(name))
                            .unwrap_or(64);
                        (slot, stack, limit)
                    })
                    .collect::<Vec<_>>();
                if let Some(drops) = player.inventory.take_external_crafting_result(
                    &mut menu.grid,
                    result,
                    &consumed,
                    result_limit,
                    &remainders,
                ) {
                    overflow.extend(drops);
                }
            }
        } else if packet.input == 1 {
            player
                .inventory
                .quick_move_crafting_table(&mut menu.grid, packet.slot, |item| {
                    world
                        .resources
                        .item_ids
                        .name(item)
                        .map(|name| world.resources.loot.max_stack(name))
                        .unwrap_or(64)
                });
        } else {
            player.inventory.click_crafting_table(
                &mut menu.grid,
                packet.slot,
                packet.button,
                packet.input,
                |item| {
                    world
                        .resources
                        .item_ids
                        .name(item)
                        .map(|name| world.resources.loot.max_stack(name))
                        .unwrap_or(64)
                },
            );
        }
    }
    for stack in overflow {
        world
            .item_entities
            .spawn(stack, player.death_drop_position(), [0.0, 0.1, 0.0])?;
    }
    menu.state_id = menu.state_id.wrapping_add(1) & 0x7fff;
    let result = crafting_table_result(Some(world), &menu.grid);
    let packet =
        player
            .inventory
            .crafting_table_packet(menu.container, menu.state_id, &menu.grid, result);
    player.crafting_table = Some(menu);
    writer
        .send(&play::Clientbound::ContainerSetContent(packet).encode())
        .map_err(|error| format!("sync crafting table after click: {error}"))
}

fn close_crafting_table_menu(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
    notify_client: bool,
) -> Result<(), String> {
    let Some(menu) = player.crafting_table.take() else {
        return Ok(());
    };
    if notify_client {
        writer
            .send(
                &play::Clientbound::ContainerClose(play::ContainerClose {
                    container: menu.container,
                })
                .encode(),
            )
            .map_err(|error| format!("close invalid crafting table menu: {error}"))?;
    }
    if let Some(world) = world {
        for mut stack in menu.grid.into_iter().flatten() {
            let max_stack = world
                .resources
                .item_ids
                .name(stack.item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64);
            let inserted = player.inventory.insert_stack(&stack, max_stack);
            stack.count -= inserted;
            if stack.count > 0 {
                world.item_entities.spawn(
                    stack,
                    [
                        player.position[0],
                        player.position[1] + 0.25,
                        player.position[2],
                    ],
                    [0.0, 0.1, 0.0],
                )?;
            }
        }
        if let Some(stack) = player.inventory.return_carried_to_storage(|item| {
            world
                .resources
                .item_ids
                .name(item)
                .map(|name| world.resources.loot.max_stack(name))
                .unwrap_or(64)
        }) {
            world.item_entities.spawn(
                stack,
                [
                    player.position[0],
                    player.position[1] + 0.25,
                    player.position[2],
                ],
                [0.0, 0.1, 0.0],
            )?;
        }
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after closing crafting table: {error}"))?;
    }
    Ok(())
}

fn validate_open_menus(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if let Some(menu) = player.open_chest
        && !chest_menu_still_valid(player, world, menu)
    {
        close_invalid_chest_menu(writer, player, world, menu.container)?;
    }
    if player
        .crafting_table
        .as_ref()
        .is_some_and(|menu| !crafting_table_is_valid(player, world, menu.position))
    {
        close_crafting_table_menu(writer, player, Some(world), true)?;
    }
    if let Some(menu) = &player.merchant {
        let valid = world.mob_entities.get(menu.villager_id).is_some_and(|mob| {
            (0..3)
                .map(|axis| (player.position[axis] - mob.position[axis]).powi(2))
                .sum::<f64>()
                <= 64.0
        });
        if !valid {
            close_merchant_menu(writer, player, Some(world), true)?;
        }
    }
    Ok(())
}

/// The reference's `Game::destroy_progress` order, including player mining
/// attributes, status effects, airborne slowdown and submerged mining speed.
fn player_destroy_progress(
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    state: horizon_world::registry::BlockStateId,
    hardness: f32,
    flags: u32,
) -> f32 {
    let block = world
        .resources
        .registry
        .state(state)
        .map(|state| state.name.as_str())
        .unwrap_or("minecraft:air");
    let held_item = player
        .inventory
        .hotbar(player.selected_slot)
        .and_then(|stack| world.resources.item_ids.name(stack.item));
    let harvest = flags & state_flags::REQUIRES_TOOL == 0
        || world
            .resources
            .loot
            .correct_tool_for_drops(held_item, block);
    let tool_speed = world.resources.loot.mining_speed(held_item, block);
    let efficiency_level = player
        .inventory
        .held_enchantment_level(
            player.selected_slot,
            world.resources.efficiency_enchantment_id,
        )
        .clamp(0, 255);
    let mining_efficiency = player
        .health_state
        .as_mut()
        .map(|health| health.attribute_value("minecraft:mining_efficiency", 0.0) as f32)
        .unwrap_or(0.0)
        + if efficiency_level > 0 {
            (efficiency_level
                .saturating_mul(efficiency_level)
                .saturating_add(1)) as f32
        } else {
            0.0
        };
    let attribute_factor = player
        .health_state
        .as_mut()
        .map(|health| health.attribute_value("minecraft:block_break_speed", 1.0) as f32)
        .unwrap_or(1.0);
    let effect_level = |name: &str| {
        player
            .active_effects
            .values()
            .filter(|effect| effect.name == name && effect.duration != 0)
            .map(|effect| effect.amplifier.max(0) + 1)
            .max()
            .unwrap_or(0)
    };
    let haste = effect_level("minecraft:haste").max(effect_level("minecraft:conduit_power"));
    let fatigue = effect_level("minecraft:mining_fatigue");
    let haste_factor = 1.0 + 0.2 * haste.min(255) as f32;
    let fatigue_factor = if fatigue == 0 {
        1.0
    } else {
        horizon_core::jmath::pow(0.3, f64::from(fatigue.min(255))) as f32
    };
    let submerged_mining_speed = if player.was_eye_in_water {
        Some(
            if player
                .inventory
                .helmet_enchantment_level(world.resources.aqua_affinity_enchantment_id)
                > 0
            {
                1.0
            } else {
                player
                    .health_state
                    .as_mut()
                    .map(|health| {
                        health.attribute_value("minecraft:submerged_mining_speed", 0.2) as f32
                    })
                    .unwrap_or(0.2)
            },
        )
    } else {
        None
    };
    player_mining::destroy_progress(
        hardness,
        harvest,
        player_mining::destroy_speed(
            tool_speed,
            &DestroySpeedModifiers {
                mining_efficiency: if tool_speed > 1.0 {
                    mining_efficiency
                } else {
                    0.0
                },
                effects: haste_factor * fatigue_factor,
                block_break_speed: attribute_factor,
                submerged_mining_speed,
                on_ground: player.on_ground,
                ..DestroySpeedModifiers::default()
            },
        ),
    )
}

fn block_action_reach(game_mode: i32) -> f64 {
    // Mirrors Player.isWithinBlockInteractionRange(pos, 1.0) in origin/main:
    // default range is 4.5 in survival and 5.0 in creative.
    (if game_mode == 1 { 5.0 } else { 4.5 }) + 1.0
}

fn process_player_action(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    action: play::PlayerAction,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    // Reference order: START, STOP and ABORT are sequence-ACKed before reach
    // or loaded-chunk rejection. CHANGE_DESTROY_DIRECTION is not ACKed.
    if matches!(action.action, 0 | 2 | 3) {
        writer
            .send(
                &play::Clientbound::BlockChangedAck(play::BlockChangedAck {
                    sequence: action.sequence,
                })
                .encode(),
            )
            .map_err(|error| format!("acknowledge block action: {error}"))?;
    }
    if action.action == 1 {
        return Ok(());
    }
    // ServerPlayer.drop(boolean): action 4 drops the whole selected stack,
    // action 5 drops one item. Item entities are shared and replicated by the
    // ordinary PLAY item-entity sync path.
    if matches!(action.action, 4 | 5) {
        if !player.loaded || player.awaiting_teleport.is_some() || player.game_mode == 3 {
            return Ok(());
        }
        let Some(world) = world else {
            return Ok(());
        };
        if let Some(stack) =
            player
                .inventory
                .take_held_drop(player.selected_slot, action.action == 4, false)
        {
            let velocity = {
                let mut random = world
                    .loot_random
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                player_drop_motion(&mut random, player.yaw, player.pitch)
            };
            world.item_entities.spawn_with_pickup_delay(
                stack,
                [
                    player.position[0],
                    player.position[1] + player.eye_height() - f64::from(0.3f32),
                    player.position[2],
                ],
                velocity,
                40,
            )?;
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| format!("sync inventory after dropping item: {error}"))?;
        }
        return Ok(());
    }
    // ServerGamePacketListenerImpl stops item use before swapping hands.
    if action.action == 7 {
        player.item_use = None;
        send_player_use_flags(writer, player.entity_id, None)?;
        if player.game_mode != 3 && player.inventory.swap_offhand(player.selected_slot) {
            writer
                .send(
                    &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                        .encode(),
                )
                .map_err(|error| format!("sync inventory after offhand swap: {error}"))?;
        }
        return Ok(());
    }
    // Food use is cancelled when the client releases before the vanilla
    // consume duration. Other release-driven items are not wired yet.
    if action.action == 6 {
        player.item_use = None;
        send_player_use_flags(writer, player.entity_id, None)?;
        return Ok(());
    }
    if !matches!(action.action, 0 | 2 | 3) {
        return Err(format!("unsupported PlayerAction {}", action.action));
    }
    if !player.loaded || player.awaiting_teleport.is_some() {
        return Ok(());
    }
    let Some(world) = world else {
        return Ok(());
    };
    let pos = BlockPos::new(action.pos[0], action.pos[1], action.pos[2]);
    let eye = [
        player.position[0],
        player.position[1] + player.eye_height(),
        player.position[2],
    ];
    let in_reach =
        player_mining::within_block_range(eye, block_action_reach(player.game_mode), action.pos);

    if action.action == 0 {
        // main's `Player.blockActionRestricted` always rejects spectators;
        // otherwise this dedicated handler would fall through to survival.
        if player.game_mode == 3 {
            return Ok(());
        }
        if !in_reach {
            return Ok(());
        }
        if let Some(previous_dig) = player.digging.take() {
            if previous_dig.last_stage >= 0 {
                world.publish_crack_progress(player.entity_id, previous_dig.pos, -1)?;
            }
        }
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let resident = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .resident();
        if !resident.level().is_loaded(pos)
            || pos.y < resident.level().min_y()
            || pos.y >= resident.level().max_y()
        {
            return Ok(());
        }
        let state = resident.level().block_state(pos);
        if player.game_mode == 1 {
            player.digging = None;
            drop(runtime);
            destroy_player_block(
                writer,
                player,
                world,
                DiggingState {
                    pos: action.pos,
                    started_at: player.server_tick,
                    per_tick: 1.0,
                    progress: 1.0,
                    last_stage: -1,
                },
            )?;
            return Ok(());
        }
        let facts = world.resources.behaviours.facts(state);
        let per_tick = player_destroy_progress(player, world, state, facts.hardness, facts.flags);
        let mut digging = DiggingState {
            pos: action.pos,
            started_at: player.server_tick,
            per_tick,
            progress: 0.0,
            last_stage: -1,
        };
        if per_tick >= 1.0 {
            player.digging = None;
            drop(runtime);
            destroy_player_block(writer, player, world, digging)?;
        } else {
            player.dig_clock = Some((action.pos, player.server_tick));
            drop(runtime);
            publish_mining_stage(player, world, &mut digging, per_tick)?;
            player.digging = Some(digging);
        }
        return Ok(());
    }

    if action.action == 2 {
        player.digging = None;
        world.publish_crack_progress(player.entity_id, action.pos, -1)?;
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let resident = runtime
            .dimension("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .resident();
        let state = resident.level().block_state(pos);
        drop(runtime);
        send_block_update(writer, action.pos, state.0 as i32)?;
        send_crack_progress(writer, player.entity_id, action.pos, -1)?;
        return Ok(());
    }

    let active_dig = player.digging.take().filter(|dig| dig.pos == action.pos);
    let started_at = player
        .dig_clock
        .filter(|(pos, _)| *pos == action.pos)
        .map(|(_, started_at)| started_at);
    if !in_reach {
        return Ok(());
    }
    let Some(mut digging) = active_dig.or_else(|| {
        started_at.map(|started_at| DiggingState {
            pos: action.pos,
            started_at,
            per_tick: 0.0,
            progress: 0.0,
            last_stage: -1,
        })
    }) else {
        return Ok(());
    };
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let resident = runtime
        .dimension("minecraft:overworld")
        .expect("the Play Overworld is registered")
        .resident();
    if !resident.level().is_loaded(pos)
        || pos.y < resident.level().min_y()
        || pos.y >= resident.level().max_y()
    {
        return Ok(());
    }
    let state = resident.level().block_state(pos);
    let facts = world.resources.behaviours.facts(state);
    if facts.flags & state_flags::AIR != 0 {
        return Ok(());
    }
    // Match main's `guest_stop_digging`: resolve destroy progress from the
    // player's current held item and the real block/tool rules, not a
    // hand-speed approximation. STOP is allowed to arrive after the held
    // item changed while the client was mining.
    digging.per_tick = player_destroy_progress(player, world, state, facts.hardness, facts.flags);
    drop(runtime);
    digging.progress =
        dig_progress_at_tick(digging.per_tick, player.server_tick, digging.started_at);
    if stop_dig_breaks(digging.progress) {
        destroy_player_block(writer, player, world, digging)?;
    } else if player.delayed_dig.is_none() {
        player.delayed_dig = Some(digging);
    }
    Ok(())
}

fn player_drop_motion(random: &mut LegacyRandom, yaw: f32, pitch: f32) -> [f64; 3] {
    use horizon_core::{geometry::trig, jmath};

    let tau = std::f32::consts::TAU;
    let (pitch, yaw) = (
        f64::from(pitch * trig::DEG_TO_RAD),
        f64::from(yaw * trig::DEG_TO_RAD),
    );
    let (sin_pitch, cos_pitch, sin_yaw, cos_yaw) = (
        f64::from(trig::sin(pitch)),
        f64::from(trig::cos(pitch)),
        f64::from(trig::sin(yaw)),
        f64::from(trig::cos(yaw)),
    );
    let direction = f64::from(random.next_float() * tau);
    let power = f64::from(0.02 * random.next_float());
    [
        -sin_yaw * cos_pitch * 0.3 + jmath::cos(direction) * power,
        -sin_pitch * 0.3 + 0.1 + f64::from((random.next_float() - random.next_float()) * 0.1),
        cos_yaw * cos_pitch * 0.3 + jmath::sin(direction) * power,
    ]
}

/// `lan_actions/dig_stop.rs::stop_dig`: STOP breaks outright at 70%; below
/// that it becomes a server-side delayed dig.
fn stop_dig_breaks(progress: f32) -> bool {
    progress >= 0.7
}

fn dig_progress_at_tick(per_tick: f32, current_tick: u64, started_at: u64) -> f32 {
    per_tick * (current_tick - started_at + 1) as f32
}

fn publish_mining_stage(
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    digging: &mut DiggingState,
    progress: f32,
) -> Result<(), String> {
    let stage = (progress * 10.0) as i32;
    if stage != digging.last_stage {
        world.publish_crack_progress(player.entity_id, digging.pos, stage)?;
        digging.last_stage = stage;
    }
    Ok(())
}

fn send_block_update(
    writer: &mut horizon_protocol::connection::ConnWriter,
    pos: [i32; 3],
    state: i32,
) -> Result<(), String> {
    writer
        .send(&play::Clientbound::BlockUpdate(play::BlockUpdate { pos, state }).encode())
        .map_err(|error| format!("send block update: {error}"))
}

fn send_crack_progress(
    writer: &mut horizon_protocol::connection::ConnWriter,
    id: i32,
    pos: [i32; 3],
    progress: i32,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::BlockDestruction(play::BlockDestruction {
                id,
                pos,
                progress: progress as u8,
            })
            .encode(),
        )
        .map_err(|error| format!("send block destruction stage: {error}"))
}

fn destroy_player_block(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
    digging: DiggingState,
) -> Result<(), String> {
    let pos = BlockPos::new(digging.pos[0], digging.pos[1], digging.pos[2]);
    let mut runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (
        destroyed,
        old_state,
        old_state_id,
        block_entity,
        locations,
        hardness,
        correct_tool,
        block_drops,
    ) = {
        let block_entity = runtime
            .dimension("minecraft:overworld")
            .and_then(|dimension| dimension.active_chunk_data(pos.chunk()))
            .and_then(|chunk| read_chest_block_entity(&chunk.root().tag, pos));
        let resident = runtime
            .dimension_mut("minecraft:overworld")
            .expect("the Play Overworld is registered")
            .resident_mut();
        if !resident.level().is_loaded(pos) {
            return Ok(());
        }
        let state = resident.level().block_state(pos);
        let block = world
            .resources
            .registry
            .state(state)
            .ok_or("resident block state is absent from the registry")?;
        let mut locations = HashMap::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let offset = [dx, dy, dz];
                    let sample_pos = pos.offset(dx, dy, dz);
                    if !resident.level().is_loaded(sample_pos) {
                        continue;
                    }
                    let sample_id = resident.level().block_state(sample_pos);
                    let Some(sample) = world.resources.registry.state(sample_id) else {
                        continue;
                    };
                    locations.insert(
                        offset,
                        LootBlockLocation {
                            block: sample.name.clone(),
                            properties: sample
                                .properties
                                .iter()
                                .map(|(key, value)| (key.clone(), value.clone()))
                                .collect(),
                            biome: resident.level().biome_name(sample_pos).map(str::to_owned),
                        },
                    );
                }
            }
        }
        let facts = world.resources.behaviours.facts(state);
        let flags = facts.flags;
        let hardness = facts.hardness;
        let held_item = player
            .inventory
            .hotbar(player.selected_slot)
            .and_then(|stack| world.resources.item_ids.name(stack.item));
        let correct_tool = flags & state_flags::REQUIRES_TOOL == 0
            || world
                .resources
                .loot
                .correct_tool_for_drops(held_item, &block.name);
        let block = block.clone();
        let creative = player.game_mode == 1;
        let destroyed = resident.destroy_block_by_player(
            &world.resources.behaviours,
            pos,
            creative,
            correct_tool,
        );
        let block_drops = runtime.game_rules().bool("block_drops");
        (
            destroyed,
            block,
            state,
            block_entity,
            locations,
            hardness,
            correct_tool,
            block_drops,
        )
    };
    let (changes, events) = if destroyed {
        save_runtime_dirty_chunks(&mut runtime, &world.resources)?;
        (runtime.take_block_changes(), runtime.take_level_events())
    } else {
        (Vec::new(), Vec::new())
    };
    drop(runtime);
    if destroyed {
        world.publish_block_changes(changes)?;
        world.publish_level_events(events)?;
        if digging.last_stage >= 0 {
            world.publish_crack_progress(player.entity_id, digging.pos, -1)?;
        }
        if player.game_mode != 1 && correct_tool && block_drops {
            spawn_block_loot(player, world, &old_state, pos, block_entity, locations)?;
        }
        spawn_block_experience(player, world, &old_state, pos, block_drops)?;
        let prevents_ice_melting = player_has_enchantment(player, world, "minecraft:silk_touch");
        let (changes, events) = {
            let mut runtime = world
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let resident = runtime
                .dimension_mut("minecraft:overworld")
                .expect("the Play Overworld is registered")
                .resident_mut();
            if player.game_mode != 1 && correct_tool {
                resident.turtle_egg_destroyed_by_player(
                    &world.resources.behaviours,
                    pos,
                    old_state_id,
                );
            }
            if player.game_mode != 1 {
                resident.ice_destroyed_by_player(
                    &world.resources.behaviours,
                    pos,
                    old_state_id,
                    prevents_ice_melting,
                );
            }
            save_runtime_dirty_chunks(&mut runtime, &world.resources)?;
            (runtime.take_block_changes(), runtime.take_level_events())
        };
        world.publish_block_changes(changes)?;
        world.publish_level_events(events)?;
        if player.game_mode != 1 {
            let held_item_id = player
                .inventory
                .hotbar(player.selected_slot)
                .map(|stack| stack.item);
            if let Some(item_name) = held_item_id.and_then(|id| world.resources.item_ids.name(id)) {
                let wears = if item_name == "minecraft:shears" {
                    !world
                        .resources
                        .loot
                        .in_tag("block", "minecraft:fire", &old_state.name)
                } else {
                    hardness != 0.0
                };
                if wears
                    && let Some(damage_per_block) =
                        world.resources.loot.tool_damage_per_block(item_name)
                    && {
                        let mut random = world
                            .loot_random
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        player.inventory.damage_hotbar_tool_with_unbreaking(
                            player.selected_slot,
                            damage_per_block,
                            world.resources.loot.max_damage(item_name),
                            world.resources.unbreaking_enchantment_id,
                            &mut *random,
                        )
                    }
                {
                    writer
                        .send(
                            &play::Clientbound::ContainerSetContent(
                                player.inventory.content_packet(),
                            )
                            .encode(),
                        )
                        .map_err(|error| {
                            format!("sync inventory after mining tool damage: {error}")
                        })?;
                }
            }
        }
        send_crack_progress(writer, player.entity_id, digging.pos, -1)?;
    }
    Ok(())
}

fn spawn_block_loot(
    player: &PlayerSession,
    world: &PreparedPlayWorld,
    block: &horizon_world::chunk::BlockState,
    pos: BlockPos,
    block_entity: Option<horizon_world::nbt::Compound>,
    locations: HashMap<[i32; 3], LootBlockLocation>,
) -> Result<(), String> {
    let Some((namespace, name)) = block.name.split_once(':') else {
        return Ok(());
    };
    let table = format!("{namespace}:blocks/{name}");
    let held_tool = player
        .inventory
        .hotbar(player.selected_slot)
        .and_then(|stack| loot_tool_stack(stack, world));
    let mut context = BlockLootContext {
        block: block.name.clone(),
        tool: held_tool,
        this_entity: true,
        block_entity,
        locations,
        ..BlockLootContext::default()
    };
    for (key, value) in &block.properties {
        context.properties.insert(key.clone(), value.clone());
    }

    let loot = &world.resources.loot;
    let drops = if let Some(sequence) = loot.random_sequence(&table) {
        let mut sequences = world
            .random_sequences
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let drops = loot.roll_block(&table, sequences.get(sequence, world.world_seed), &context);
        horizon_world::world_saved_data::WorldSavedData::new(&world.world_root)
            .save_random_sequences(&sequences)
            .map_err(|error| format!("save block loot random sequence: {error}"))?;
        drops
    } else {
        let mut random = world
            .loot_random
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loot.roll_block(&table, &mut *random, &context)
    };
    let mut random = world
        .loot_random
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for drop in drops {
        let stack = block_loot_stack(&drop, world)?;

        // Match Block.popResource's randomized point; the item's own random
        // stream supplies the small constructor velocity until entity ticking
        // and independent per-entity RNG are ported.
        let position = horizon_world::level::removal::pop_resource_position(&mut *random, pos);
        let velocity = [
            random.next_double() * 0.2 - 0.1,
            0.2,
            random.next_double() * 0.2 - 0.1,
        ];
        world.item_entities.spawn(stack, position, velocity)?;
    }
    Ok(())
}

fn block_loot_stack(drop: &LootStack, world: &PreparedPlayWorld) -> Result<Stack, String> {
    use horizon_world::nbt::{Compound, JavaString, Tag};

    if world.resources.item_ids.id(&drop.item).is_none() {
        return Err(format!("loot table produced unknown item {}", drop.item));
    }
    let mut components = Compound::new();
    let mut insert = |name: &str, value: Tag| {
        components.insert(JavaString::from(name), value);
    };
    if drop.damage > 0 {
        insert("minecraft:damage", Tag::Int(drop.damage));
    }
    if !drop.enchantments.is_empty() {
        let levels = drop
            .enchantments
            .iter()
            .map(|(name, level)| (JavaString::from(name.as_str()), Tag::Int(*level)))
            .collect();
        insert(
            "minecraft:enchantments",
            Tag::compound([("levels", Tag::Compound(levels))]),
        );
    }
    if let Some(potion) = &drop.potion {
        insert(
            "minecraft:potion_contents",
            Tag::compound([("potion", Tag::String(potion.as_str().into()))]),
        );
    }
    for (name, value) in &drop.names {
        if let Some(value) = horizon_world::loot::json_tag(value) {
            insert(name, value);
        }
    }
    for (name, value) in &drop.components {
        if value.is_null() {
            insert(&format!("!{name}"), Tag::Byte(1));
        } else {
            if let Some(value) = horizon_world::loot::json_tag(value) {
                insert(name, value);
            }
        }
    }
    for (name, value) in &drop.nbt_components {
        insert(name, value.clone());
    }
    if let Some(amplifier) = drop.ominous_amplifier {
        insert("minecraft:ominous_bottle_amplifier", Tag::Int(amplifier));
    }
    if !drop.stew_effects.is_empty() {
        let effects = drop
            .stew_effects
            .iter()
            .map(|(effect, duration)| {
                Tag::compound([
                    ("id", Tag::String(effect.as_str().into())),
                    ("duration", Tag::Int(*duration)),
                ])
            })
            .collect();
        insert("minecraft:suspicious_stew_effects", Tag::List(effects));
    }
    let saved = Tag::compound([
        ("id", Tag::String(drop.item.as_str().into())),
        ("count", Tag::Int(drop.count)),
        ("components", Tag::Compound(components)),
    ]);
    world
        .resources
        .saved_item_nbt
        .read(&saved)
        .map_err(|error| format!("decode item produced by loot table: {error}"))
}

fn loot_tool_stack(stack: &Stack, world: &PreparedPlayWorld) -> Option<LootStack> {
    let item = world.resources.item_ids.name(stack.item)?;
    let mut loot_stack = LootStack::new(item);
    loot_stack.count = stack.count;
    loot_stack.damage = stack.damage();
    if let Some(ItemComponent::Enchantments(enchantments)) =
        stack.component(horizon_protocol::item::component::ENCHANTMENTS)
    {
        if let Some(registry) = world
            .resources
            .builtin_registries
            .get("minecraft:enchantment")
        {
            loot_stack.enchantments = enchantments
                .iter()
                .filter_map(|(id, level)| Some((registry.name(*id)?.to_owned(), *level)))
                .collect();
        }
    }
    Some(loot_stack)
}

fn player_has_enchantment(player: &PlayerSession, world: &PreparedPlayWorld, name: &str) -> bool {
    let Some(enchantment_id) = world
        .resources
        .builtin_registries
        .get("minecraft:enchantment")
        .and_then(|registry| registry.id(name))
    else {
        return false;
    };
    player
        .inventory
        .hotbar(player.selected_slot)
        .and_then(|stack| stack.component(horizon_protocol::item::component::ENCHANTMENTS))
        .is_some_and(|component| {
            matches!(component, ItemComponent::Enchantments(enchantments)
                if enchantments.iter().any(|(id, level)| *id == enchantment_id && *level > 0))
        })
}

fn spawn_block_experience(
    player: &PlayerSession,
    world: &PreparedPlayWorld,
    block: &horizon_world::chunk::BlockState,
    pos: BlockPos,
    block_drops: bool,
) -> Result<(), String> {
    let silk_touch = player_has_enchantment(player, world, "minecraft:silk_touch");
    let mut random = world
        .loot_random
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(reward) = crate::experience::block_break_reward(
        &mut *random,
        &block.name,
        player.game_mode == 1,
        block_drops,
        silk_touch,
    ) else {
        return Ok(());
    };
    let position = [
        f64::from(pos.x) + 0.5,
        f64::from(pos.y) + 0.5,
        f64::from(pos.z) + 0.5,
    ];
    world
        .experience_orbs
        .spawn_reward(reward, position, &mut *random)?;
    Ok(())
}

fn send_pending_block_updates(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    let (updates, latest) = world.block_updates_since(player.world_update_cursor)?;
    for update in updates {
        if update.dimension == "minecraft:overworld"
            && player.sent_chunks.contains(&ChunkPos::new(
                update.pos[0].div_euclid(16),
                update.pos[2].div_euclid(16),
            ))
        {
            send_block_update(writer, update.pos, update.state)?;
        }
    }
    player.world_update_cursor = latest;
    send_pending_level_events(writer, player, world)?;
    Ok(())
}

fn send_pending_level_events(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    let (events, latest) = world.level_events_since(player.level_event_cursor)?;
    for event in events {
        if event.dimension != "minecraft:overworld" {
            continue;
        }
        let pos = event_pos(&event.event);
        let chunk = ChunkPos::new(pos[0].div_euclid(16), pos[2].div_euclid(16));
        if !player.sent_chunks.contains(&chunk) {
            continue;
        }
        let location = event_location(&event.event);
        let distance_squared = (0..3)
            .map(|axis| (player.position[axis] - location[axis]).powi(2))
            .sum::<f64>();
        match event.event {
            PublishedLevelEvent::Crack {
                entity_id,
                pos,
                progress,
            } => {
                let distance_squared = (0..3)
                    .map(|axis| (player.position[axis] - f64::from(pos[axis])).powi(2))
                    .sum::<f64>();
                if entity_id == player.entity_id || distance_squared >= 32.0 * 32.0 {
                    continue;
                }
                writer
                    .send(
                        &play::Clientbound::BlockDestruction(play::BlockDestruction {
                            id: entity_id,
                            pos,
                            progress: progress as u8,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY mining progress: {error}"))?;
            }
            PublishedLevelEvent::Level { pos, id, data } => {
                if distance_squared > 64.0 * 64.0 {
                    continue;
                }
                writer
                    .send(
                        &play::Clientbound::LevelEvent(play::LevelEvent {
                            kind: id,
                            pos,
                            data,
                            global: false,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY level event: {error}"))?;
            }
            PublishedLevelEvent::Sound {
                pos,
                sound,
                volume,
                pitch,
            } => {
                let range = if volume > 1.0 { volume * 16.0 } else { 16.0 };
                if distance_squared > f64::from(range).powi(2) {
                    continue;
                }
                writer
                    .send(
                        &play::Clientbound::Sound(play::Sound {
                            sound: (-1, Some((sound, None))),
                            source: 4,
                            x: pos[0] * 8 + 4,
                            y: pos[1] * 8 + 4,
                            z: pos[2] * 8 + 4,
                            volume,
                            pitch,
                            seed: event.sequence as i64,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY block sound: {error}"))?;
            }
            PublishedLevelEvent::PlayerSound {
                position,
                sound,
                volume,
                pitch,
                source,
            } => {
                let range = if volume > 1.0 { volume * 16.0 } else { 16.0 };
                if distance_squared > f64::from(range).powi(2) {
                    continue;
                }
                let sound = match sound {
                    crate::resources::SoundEventRef::Registry(id) => (id, None),
                    crate::resources::SoundEventRef::Direct { name, fixed_range } => {
                        (-1, Some((name, fixed_range)))
                    }
                };
                writer
                    .send(
                        &play::Clientbound::Sound(play::Sound {
                            sound,
                            source,
                            x: (position[0] * 8.0) as i32,
                            y: (position[1] * 8.0) as i32,
                            z: (position[2] * 8.0) as i32,
                            volume,
                            pitch,
                            seed: event.sequence as i64,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY consumable sound: {error}"))?;
            }
            PublishedLevelEvent::ItemParticle {
                position,
                velocity,
                stack,
            } => {
                if distance_squared > 32.0 * 32.0 {
                    continue;
                }
                let Some(particle_id) = world
                    .resources
                    .builtin_registries
                    .get("minecraft:particle_type")
                    .and_then(|ids| ids.id("minecraft:item"))
                else {
                    continue;
                };
                writer
                    .send(
                        &play::Clientbound::LevelParticles(play::LevelParticles {
                            particle: horizon_protocol::entity_data::Particle {
                                id: particle_id,
                                data: Some(horizon_protocol::entity_data::ParticleData::Item(
                                    stack,
                                )),
                            },
                            override_limiter: false,
                            always_show: false,
                            pos: position,
                            dist: velocity,
                            max_speed: [1.0; 3],
                            count: 0,
                            randomization: 0,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY consumable particle: {error}"))?;
            }
            PublishedLevelEvent::GameEvent { event, param } => {
                writer
                    .send(&play::Clientbound::GameEvent(play::GameEvent { event, param }).encode())
                    .map_err(|error| format!("send PLAY game event: {error}"))?;
            }
            PublishedLevelEvent::TakeItem {
                item_id,
                collector_id,
                amount,
                ..
            } => {
                if collector_id == player.entity_id
                    || (!player.known_item_entities.contains_key(&item_id)
                        && !player.known_experience_orbs.contains_key(&item_id))
                {
                    continue;
                }
                writer
                    .send(
                        &play::Clientbound::TakeItemEntity(play::TakeItemEntity {
                            item: item_id,
                            player: collector_id,
                            amount,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY take item animation: {error}"))?;
            }
            PublishedLevelEvent::EntityStatus {
                entity_id, event, ..
            } => {
                if entity_id == player.entity_id || distance_squared > 64.0 * 64.0 {
                    continue;
                }
                writer
                    .send(
                        &play::Clientbound::EntityEvent(play::EntityEvent {
                            id: entity_id,
                            event,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send PLAY entity status: {error}"))?;
            }
        }
    }
    player.level_event_cursor = latest;
    Ok(())
}

fn sync_item_entities(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let pickups =
        world
            .item_entities
            .collect_near(player.position, &mut player.inventory, |stack| {
                world
                    .resources
                    .item_ids
                    .name(stack.item)
                    .map(|name| world.resources.loot.max_stack(name))
                    .unwrap_or(64)
            });
    for pickup in &pickups {
        writer
            .send(
                &play::Clientbound::TakeItemEntity(play::TakeItemEntity {
                    item: pickup.id,
                    player: player.entity_id,
                    amount: pickup.amount,
                })
                .encode(),
            )
            .map_err(|error| format!("send collected item animation: {error}"))?;
        world.publish_take_item(pickup.id, player.entity_id, pickup.amount, pickup.position)?;
    }
    if !pickups.is_empty() {
        writer
            .send(
                &play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode(),
            )
            .map_err(|error| format!("sync inventory after item pickup: {error}"))?;
    }
    let items = world.item_entities.all();
    let mut visible = HashSet::new();
    for item in items {
        let chunk = ChunkPos::new(
            (item.position[0].floor() as i32).div_euclid(16),
            (item.position[2].floor() as i32).div_euclid(16),
        );
        if !player.sent_chunks.contains(&chunk) {
            continue;
        }
        visible.insert(item.id);
        if let Some(previous) = player.known_item_entities.get(&item.id) {
            if previous.position != item.position {
                writer
                    .send(
                        &play::Clientbound::EntityPositionSync(play::EntityPositionSync {
                            id: item.id,
                            path: play::PositionPath::Linear(item.position),
                            yaw: 0.0,
                            pitch: 0.0,
                            on_ground: item.on_ground,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync dropped item position: {error}"))?;
            }
            if previous.velocity != item.velocity {
                writer
                    .send(
                        &play::Clientbound::SetEntityMotion(play::SetEntityMotion {
                            id: item.id,
                            velocity: item.velocity,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync dropped item velocity: {error}"))?;
            }
            if previous.stack != item.stack {
                send_item_entity_stack(writer, &item)?;
            }
            player.known_item_entities.insert(item.id, item);
            continue;
        }
        let entity_kind = world
            .resources
            .builtin_registries
            .get("minecraft:entity_type")
            .and_then(|ids| ids.id("minecraft:item"))
            .ok_or("registries.json has no minecraft:item entity type")?;
        writer
            .send(
                &play::Clientbound::AddEntity(play::AddEntity {
                    id: item.id,
                    uuid: item.uuid,
                    kind: entity_kind,
                    position: item.position,
                    velocity: item.velocity,
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: 0,
                })
                .encode(),
            )
            .map_err(|error| format!("send dropped item entity spawn: {error}"))?;
        send_item_entity_stack(writer, &item)?;
        player.known_item_entities.insert(item.id, item);
    }
    let stale: Vec<i32> = player
        .known_item_entities
        .keys()
        .copied()
        .filter(|id| !visible.contains(id))
        .collect();
    if !stale.is_empty() {
        writer
            .send(
                &play::Clientbound::RemoveEntities(play::RemoveEntities { ids: stale.clone() })
                    .encode(),
            )
            .map_err(|error| format!("remove stale dropped item entities: {error}"))?;
        for id in stale {
            player.known_item_entities.remove(&id);
        }
    }
    Ok(())
}

fn sync_experience_orbs(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let pickup_ready = crate::experience::advance_pickup_delay(&mut player.experience_pickup_delay);
    let alive = player
        .health_state
        .as_ref()
        .is_none_or(|health| !health.is_dead());

    let mut visible = HashSet::new();
    for orb in world.experience_orbs.all() {
        let chunk = ChunkPos::new(
            (orb.position[0].floor() as i32).div_euclid(16),
            (orb.position[2].floor() as i32).div_euclid(16),
        );
        if !player.sent_chunks.contains(&chunk) {
            continue;
        }
        visible.insert(orb.id);
        if let Some(previous) = player.known_experience_orbs.get(&orb.id) {
            if previous.position != orb.position {
                writer
                    .send(
                        &play::Clientbound::EntityPositionSync(play::EntityPositionSync {
                            id: orb.id,
                            path: play::PositionPath::Linear(orb.position),
                            yaw: 0.0,
                            pitch: 0.0,
                            on_ground: orb.on_ground,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync experience orb position: {error}"))?;
            }
            if previous.velocity != orb.velocity {
                writer
                    .send(
                        &play::Clientbound::SetEntityMotion(play::SetEntityMotion {
                            id: orb.id,
                            velocity: orb.velocity,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync experience orb velocity: {error}"))?;
            }
            if previous.value != orb.value {
                send_experience_orb_value(writer, &orb)?;
            }
            player.known_experience_orbs.insert(orb.id, orb);
            continue;
        }
        let entity_kind = world
            .resources
            .builtin_registries
            .get("minecraft:entity_type")
            .and_then(|ids| ids.id("minecraft:experience_orb"))
            .ok_or("registries.json has no minecraft:experience_orb entity type")?;
        writer
            .send(
                &play::Clientbound::AddEntity(play::AddEntity {
                    id: orb.id,
                    uuid: orb.uuid,
                    kind: entity_kind,
                    position: orb.position,
                    velocity: orb.velocity,
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: 0,
                })
                .encode(),
            )
            .map_err(|error| format!("send experience orb entity spawn: {error}"))?;
        send_experience_orb_value(writer, &orb)?;
        player.known_experience_orbs.insert(orb.id, orb);
    }
    if alive && player.game_mode != 3 && pickup_ready {
        if let Some(pickup) = world.experience_orbs.take_one_for_player(player.position) {
            writer
                .send(
                    &play::Clientbound::TakeItemEntity(play::TakeItemEntity {
                        item: pickup.id,
                        player: player.entity_id,
                        amount: 1,
                    })
                    .encode(),
                )
                .map_err(|error| format!("send collected experience orb animation: {error}"))?;
            world.publish_take_item(pickup.id, player.entity_id, 1, pickup.position)?;
            let (remaining_xp, repaired) = player.inventory.mend_equipped(
                player.selected_slot,
                pickup.value,
                world.resources.mending_enchantment_id,
                |item| {
                    world
                        .resources
                        .loot
                        .max_damage(world.resources.item_ids.name(item).unwrap_or_default())
                },
                &mut player.player_random,
            );
            if repaired {
                writer
                    .send(
                        &play::Clientbound::ContainerSetContent(player.inventory.content_packet())
                            .encode(),
                    )
                    .map_err(|error| format!("sync inventory after Mending repair: {error}"))?;
            }
            if remaining_xp > 0 {
                crate::experience::give_points(
                    &mut player.experience_level,
                    &mut player.experience_progress,
                    &mut player.experience_total,
                    remaining_xp,
                );
            }
            player.experience_pickup_delay = 2;
            if remaining_xp > 0 {
                writer
                    .send(
                        &play::Clientbound::SetExperience(play::SetExperience {
                            progress: player.experience_progress,
                            level: player.experience_level,
                            total: player.experience_total,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync experience after orb pickup: {error}"))?;
            }
            // Vanilla removes the orb in the same tick as the final take;
            // without this the collector kept a ghost entity until the next
            // sync found it stale. A partial pickup leaves it known/alive.
            if pickup.exhausted && player.known_experience_orbs.remove(&pickup.id).is_some() {
                writer
                    .send(
                        &play::Clientbound::RemoveEntities(play::RemoveEntities {
                            ids: vec![pickup.id],
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("remove exhausted experience orb: {error}"))?;
            }
        }
    }
    let stale: Vec<i32> = player
        .known_experience_orbs
        .keys()
        .copied()
        .filter(|id| !visible.contains(id))
        .collect();
    if !stale.is_empty() {
        writer
            .send(
                &play::Clientbound::RemoveEntities(play::RemoveEntities { ids: stale.clone() })
                    .encode(),
            )
            .map_err(|error| format!("remove stale experience orb entities: {error}"))?;
        for id in stale {
            player.known_experience_orbs.remove(&id);
        }
    }
    Ok(())
}

fn send_experience_orb_value(
    writer: &mut horizon_protocol::connection::ConnWriter,
    orb: &ExperienceOrb,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: orb.id,
                values: vec![(
                    entity_data::EXPERIENCE_ORB_VALUE,
                    entity_data::serializer::INT,
                    EntityDataValue::Int(orb.value),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("send experience orb value metadata: {error}"))
}

fn send_item_entity_stack(
    writer: &mut horizon_protocol::connection::ConnWriter,
    item: &DroppedItem,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: item.id,
                values: vec![(
                    entity_data::ITEM_ENTITY_ITEM,
                    entity_data::serializer::ITEM_STACK,
                    EntityDataValue::Item(Some(item.stack.clone())),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("send dropped item entity stack: {error}"))
}

fn event_pos(event: &PublishedLevelEvent) -> [i32; 3] {
    match event {
        PublishedLevelEvent::Level { pos, .. }
        | PublishedLevelEvent::Sound { pos, .. }
        | PublishedLevelEvent::Crack { pos, .. } => *pos,
        PublishedLevelEvent::PlayerSound { position, .. }
        | PublishedLevelEvent::ItemParticle { position, .. }
        | PublishedLevelEvent::EntityStatus { position, .. }
        | PublishedLevelEvent::TakeItem { position, .. } => {
            position.map(|value| value.floor() as i32)
        }
        PublishedLevelEvent::GameEvent { .. } => [0, 0, 0],
    }
}

fn event_location(event: &PublishedLevelEvent) -> [f64; 3] {
    match event {
        PublishedLevelEvent::Level { pos, .. } | PublishedLevelEvent::Sound { pos, .. } => {
            pos.map(|value| f64::from(value) + 0.5)
        }
        PublishedLevelEvent::Crack { pos, .. } => pos.map(f64::from),
        PublishedLevelEvent::PlayerSound { position, .. }
        | PublishedLevelEvent::ItemParticle { position, .. }
        | PublishedLevelEvent::EntityStatus { position, .. }
        | PublishedLevelEvent::TakeItem { position, .. } => *position,
        PublishedLevelEvent::GameEvent { .. } => [0.0, 0.0, 0.0],
    }
}

/// Publish the session's current position/rotation into the shared broadcast
/// store every tick. Other sessions read this on their own tick to replicate
/// the player without coupling session threads.
fn publish_player_state(player: &PlayerSession, world: &PreparedPlayWorld) {
    let mut store = world
        .player_broadcast
        .players
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = store.get_mut(&player.entity_id) {
        entry.position = player.position;
        entry.yaw = player.yaw;
        entry.pitch = player.pitch;
        entry.on_ground = player.on_ground;
        entry.game_mode = player.game_mode;
        entry.shared_flags = player.shared_entity_flags();
        entry.frozen_ticks = player.frozen_ticks;
        entry.pose = if player.sleeping {
            PlayerPose::Sleeping
        } else {
            player.pose
        };
        entry.effects = player.active_effects.values().cloned().collect();
        entry.equipment = player.inventory.equipment_snapshot(player.selected_slot);
        entry.using_hand = player.item_use.as_ref().map(|use_state| use_state.hand);
        entry.sleeping = player.sleeping;
    }
    // If the entry was removed by finish_player_session racing with a final
    // tick, do not re-insert a stale snapshot.
}

/// Replicate server-owned mobs to this session, mirroring
/// `sync_item_entities`: new in a sent chunk -> AddEntity + health metadata,
/// moved -> position/motion, hurt -> health metadata, gone or out of view ->
/// RemoveEntities. A mob whose kind is missing from the entity-type registry
/// is skipped rather than ending the session.
fn sync_mob_entities(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let mut visible = HashSet::new();
    for mob in world.mob_entities.all() {
        if !player.sent_chunks.contains(&entity_chunk(mob.position)) {
            continue;
        }
        let Some(entity_kind) = world
            .resources
            .builtin_registries
            .get("minecraft:entity_type")
            .and_then(|ids| ids.id(&mob.kind))
        else {
            continue;
        };
        visible.insert(mob.id);
        if let Some(previous) = player.known_mob_entities.get(&mob.id) {
            if previous.position != mob.position || previous.yaw != mob.yaw {
                writer
                    .send(
                        &play::Clientbound::EntityPositionSync(play::EntityPositionSync {
                            id: mob.id,
                            path: play::PositionPath::Linear(mob.position),
                            yaw: mob.yaw,
                            pitch: mob.pitch,
                            on_ground: mob.on_ground,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync mob position: {error}"))?;
            }
            if previous.velocity != mob.velocity {
                writer
                    .send(
                        &play::Clientbound::SetEntityMotion(play::SetEntityMotion {
                            id: mob.id,
                            velocity: mob.velocity,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync mob velocity: {error}"))?;
            }
            if previous.health != mob.health {
                send_mob_health(writer, world, &mob)?;
            }
            if previous.saddled != mob.saddled {
                let stack = mob
                    .saddled
                    .then(|| item_stack_by_name(world, "minecraft:saddle", 1))
                    .flatten();
                writer
                    .send(
                        &play::Clientbound::SetEquipment(play::SetEquipment {
                            id: mob.id,
                            slots: vec![(7, stack)],
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send mob saddle: {error}"))?;
            }
            let passengers: Vec<i32> = mob.rider.into_iter().collect();
            if player.known_passengers.get(&mob.id) != Some(&passengers)
                && (!passengers.is_empty() || player.known_passengers.contains_key(&mob.id))
            {
                writer
                    .send(
                        &play::Clientbound::SetPassengers(play::SetPassengers {
                            vehicle: mob.id,
                            passengers: passengers.clone(),
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("send mob passengers: {error}"))?;
                player.known_passengers.insert(mob.id, passengers);
            }
            send_mob_metadata(writer, world, Some(previous), &mob)?;
            player.known_mob_entities.insert(mob.id, mob);
            continue;
        }
        writer
            .send(
                &play::Clientbound::AddEntity(play::AddEntity {
                    id: mob.id,
                    uuid: mob.uuid,
                    kind: entity_kind,
                    position: mob.position,
                    velocity: mob.velocity,
                    pitch: (mob.pitch * 256.0 / 360.0) as i8,
                    yaw: (mob.yaw * 256.0 / 360.0) as i8,
                    head_yaw: (mob.yaw * 256.0 / 360.0) as i8,
                    data: 0,
                })
                .encode(),
            )
            .map_err(|error| format!("send mob entity spawn: {error}"))?;
        send_mob_health(writer, world, &mob)?;
        send_mob_metadata(writer, world, None, &mob)?;
        // Signature held item (and occasional armor) so ranged and
        // melee families read correctly on the client.
        let mainhand = match mob.kind.as_str() {
            "minecraft:skeleton" | "minecraft:stray" | "minecraft:bogged" => Some("minecraft:bow"),
            "minecraft:pillager" => Some("minecraft:crossbow"),
            "minecraft:vindicator" => Some("minecraft:iron_axe"),
            "minecraft:evoker" | "minecraft:illusioner" => None,
            "minecraft:piglin" | "minecraft:zombified_piglin" => Some("minecraft:golden_sword"),
            "minecraft:piglin_brute" => Some("minecraft:golden_axe"),
            "minecraft:drowned" if mob.uuid % 2 == 0 => Some("minecraft:trident"),
            "minecraft:wither_skeleton" => Some("minecraft:stone_sword"),
            "minecraft:witch" => Some("minecraft:potion"),
            _ => None,
        };
        let mut slots: Vec<(u8, Option<horizon_protocol::item::Stack>)> = Vec::new();
        if let Some(item) = mainhand
            && let Some(stack) = item_stack_by_name(world, item, 1)
        {
            slots.push((0, Some(stack)));
        }
        if matches!(
            mob.kind.as_str(),
            "minecraft:zombie" | "minecraft:skeleton" | "minecraft:husk" | "minecraft:stray"
        ) && mob.uuid % 4 == 0
            && let Some(stack) = item_stack_by_name(world, "minecraft:iron_helmet", 1)
        {
            slots.push((5, Some(stack)));
        }
        if mob.saddled
            && let Some(stack) = item_stack_by_name(world, "minecraft:saddle", 1)
        {
            // EquipmentSlot.SADDLE ordinal.
            slots.push((7, Some(stack)));
        }
        if !slots.is_empty() {
            writer
                .send(
                    &play::Clientbound::SetEquipment(play::SetEquipment { id: mob.id, slots })
                        .encode(),
                )
                .map_err(|error| format!("send mob equipment: {error}"))?;
        }
        if let Some(rider) = mob.rider {
            writer
                .send(
                    &play::Clientbound::SetPassengers(play::SetPassengers {
                        vehicle: mob.id,
                        passengers: vec![rider],
                    })
                    .encode(),
                )
                .map_err(|error| format!("send mob passengers: {error}"))?;
            player.known_passengers.insert(mob.id, vec![rider]);
        }
        player.known_mob_entities.insert(mob.id, mob);
    }
    let stale: Vec<i32> = player
        .known_mob_entities
        .keys()
        .copied()
        .filter(|id| !visible.contains(id))
        .collect();
    if !stale.is_empty() {
        writer
            .send(
                &play::Clientbound::RemoveEntities(play::RemoveEntities { ids: stale.clone() })
                    .encode(),
            )
            .map_err(|error| format!("remove stale mob entities: {error}"))?;
        for id in stale {
            player.known_mob_entities.remove(&id);
            player.known_passengers.remove(&id);
            if player.riding == Some(id) {
                player.riding = None;
            }
        }
    }
    Ok(())
}

/// Explosive projectile detonation: area damage with falloff plus
/// the generic explosion sound. Block destruction stays with the
/// creeper/TNT extraction.
fn explode_at(
    world: &PreparedPlayWorld,
    targets: &[BroadcastedPlayer],
    position: [f64; 3],
    radius: f64,
    deferred_mob_loot: &mut Vec<(String, [f64; 3], f64)>,
) -> Result<(), String> {
    world.publish_named_sound(position, "minecraft:entity.generic.explode", 4.0, 0.7)?;
    for player in targets {
        let distance = (0..3)
            .map(|axis| (player.position[axis] - position[axis]).powi(2))
            .sum::<f64>()
            .sqrt();
        let damage = explosion_damage(radius, distance);
        if damage > 0.0 {
            let dx = player.position[0] - position[0];
            let dz = player.position[2] - position[2];
            let horizontal = (dx * dx + dz * dz).sqrt().max(0.001);
            world.player_broadcast.queue_attack(
                player.entity_id,
                PendingPlayerAttack {
                    damage,
                    source_yaw: (-(dx as f32)).atan2(dz as f32).to_degrees(),
                    damage_name: "minecraft:explosion",
                    attacker_name: None,
                    effect: None,
                    knockback: [dx / horizontal * 0.8, 0.4, dz / horizontal * 0.8],
                },
            );
        }
    }
    for mob in world.mob_entities.all() {
        let distance = (0..3)
            .map(|axis| (mob.position[axis] - position[axis]).powi(2))
            .sum::<f64>()
            .sqrt();
        let damage = explosion_damage(radius, distance);
        if damage > 0.0
            && let Some(outcome) = world.mob_entities.hurt(mob.id, damage, [0.0; 3])
        {
            world.publish_entity_status(
                mob.id,
                outcome.position,
                if outcome.died { 3 } else { 2 },
            )?;
            if outcome.died {
                deferred_mob_loot.push((mob.kind.clone(), outcome.position, mob.width));
            }
        }
    }
    Ok(())
}

fn wearing_gold_armor(world: &PreparedPlayWorld, player: &BroadcastedPlayer) -> bool {
    player.equipment.iter().any(|(slot, stack)| {
        (2..=5).contains(slot)
            && stack.as_ref().is_some_and(|stack| {
                world
                    .resources
                    .item_ids
                    .name(stack.item)
                    .is_some_and(|name| name.contains("golden_"))
            })
    })
}

fn explosive_radius(kind: &str) -> Option<f64> {
    match kind {
        "minecraft:fireball" => Some(1.0),
        "minecraft:wither_skull" => Some(1.0),
        "minecraft:dragon_fireball" => Some(1.0),
        "minecraft:wind_charge" => Some(1.2),
        _ => None,
    }
}

/// Swept segment vs the player box expanded by the vanilla projectile
/// margin (0.3): fast arrows move more than a box width per tick.
fn segment_hits_player(from: [f64; 3], to: [f64; 3], player: [f64; 3]) -> bool {
    let min = [player[0] - 0.6, player[1] - 0.3, player[2] - 0.6];
    let max = [player[0] + 0.6, player[1] + 2.1, player[2] + 0.6];
    let mut t_min = 0.0f64;
    let mut t_max = 1.0f64;
    for axis in 0..3 {
        let direction = to[axis] - from[axis];
        if direction.abs() < 1.0e-9 {
            if from[axis] < min[axis] || from[axis] > max[axis] {
                return false;
            }
            continue;
        }
        let mut t1 = (min[axis] - from[axis]) / direction;
        let mut t2 = (max[axis] - from[axis]) / direction;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        t_min = t_min.max(t1);
        t_max = t_max.min(t2);
        if t_min > t_max {
            return false;
        }
    }
    true
}

fn sync_projectile_entities(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let mut visible = HashSet::new();
    for projectile in world.projectile_entities.all() {
        if !player
            .sent_chunks
            .contains(&entity_chunk(projectile.position))
        {
            continue;
        }
        let Some(entity_kind) = world
            .resources
            .builtin_registries
            .get("minecraft:entity_type")
            .and_then(|ids| ids.id(&projectile.kind))
        else {
            continue;
        };
        visible.insert(projectile.id);
        if let Some(previous) = player.known_projectile_entities.get(&projectile.id) {
            if previous.position != projectile.position {
                writer
                    .send(
                        &play::Clientbound::EntityPositionSync(play::EntityPositionSync {
                            id: projectile.id,
                            path: play::PositionPath::Linear(projectile.position),
                            yaw: projectile.yaw,
                            pitch: projectile.pitch,
                            on_ground: projectile.in_ground,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("sync projectile position: {error}"))?;
            }
            player
                .known_projectile_entities
                .insert(projectile.id, projectile);
            continue;
        }
        writer
            .send(
                &play::Clientbound::AddEntity(play::AddEntity {
                    id: projectile.id,
                    uuid: projectile.uuid,
                    kind: entity_kind,
                    position: projectile.position,
                    velocity: projectile.velocity,
                    pitch: (projectile.pitch * 256.0 / 360.0) as i8,
                    yaw: (projectile.yaw * 256.0 / 360.0) as i8,
                    head_yaw: (projectile.yaw * 256.0 / 360.0) as i8,
                    data: projectile.owner_id,
                })
                .encode(),
            )
            .map_err(|error| format!("send projectile spawn: {error}"))?;
        player
            .known_projectile_entities
            .insert(projectile.id, projectile);
    }
    let stale: Vec<i32> = player
        .known_projectile_entities
        .keys()
        .copied()
        .filter(|id| !visible.contains(id))
        .collect();
    if !stale.is_empty() {
        writer
            .send(
                &play::Clientbound::RemoveEntities(play::RemoveEntities { ids: stale.clone() })
                    .encode(),
            )
            .map_err(|error| format!("remove stale projectiles: {error}"))?;
        for id in stale {
            player.known_projectile_entities.remove(&id);
        }
    }
    Ok(())
}

fn send_mob_health(
    writer: &mut horizon_protocol::connection::ConnWriter,
    world: &PreparedPlayWorld,
    mob: &MobEntity,
) -> Result<(), String> {
    // LivingEntity health metadata; the ID is the one the resource exporter
    // read from the official runtime (shared with the player path).
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: mob.id,
                values: vec![(
                    world.resources.player_float_ids.health,
                    entity_data::serializer::FLOAT,
                    EntityDataValue::Float(mob.health),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("send mob health metadata: {error}"))
}

/// Signature metadata diff for one mob (indices per the reference
/// `mob_meta`: Entity shared flags 0, AgeableMob baby 16, Creeper
/// swell-dir 16, Sheep wool 18). `previous` is what this session last
/// saw; `None` is a fresh spawn, where only non-default values go out.
fn send_mob_metadata(
    writer: &mut horizon_protocol::connection::ConnWriter,
    world: &PreparedPlayWorld,
    previous: Option<&MobEntity>,
    mob: &MobEntity,
) -> Result<(), String> {
    let mut values = Vec::new();
    let on_fire = mob.fire_ticks > 0;
    if previous.map_or(on_fire, |prev| (prev.fire_ticks > 0) != on_fire) {
        values.push((
            0,
            entity_data::serializer::BYTE,
            EntityDataValue::Byte(i8::from(on_fire)),
        ));
    }
    if mob.kind == "minecraft:creeper" {
        let dir = if mob.swell > 0 { 1 } else { -1 };
        let previous_dir = previous.map(|prev| if prev.swell > 0 { 1 } else { -1 });
        if previous_dir != Some(dir) && (previous.is_some() || dir > 0) {
            values.push((16, entity_data::serializer::INT, EntityDataValue::Int(dir)));
        }
    } else if previous.map_or(mob.baby, |prev| prev.baby != mob.baby) {
        // AgeableMob/Zombie DATA_BABY_ID. Kinds whose index 16 means
        // something else (phantom size, guardian moving, ...) are never
        // babies in this owner, so the flag only fires for breedables.
        values.push((
            16,
            entity_data::serializer::BOOLEAN,
            EntityDataValue::Bool(mob.baby),
        ));
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:guardian" | "minecraft:elder_guardian"
    ) && previous.map_or(mob.beam_target != 0, |prev| {
        prev.beam_target != mob.beam_target
    }) {
        // Guardian.DATA_ID_ATTACK_TARGET: the client draws the beam.
        values.push((
            17,
            entity_data::serializer::INT,
            EntityDataValue::Int(mob.beam_target),
        ));
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:evoker" | "minecraft:illusioner"
    ) && previous.map_or(mob.spell_id != 0, |prev| prev.spell_id != mob.spell_id)
    {
        // SpellcasterIllager.DATA_SPELL_CASTING_ID: the casting pose.
        values.push((
            17,
            entity_data::serializer::BYTE,
            EntityDataValue::Byte(mob.spell_id as i8),
        ));
    }
    if mob.kind == "minecraft:blaze" {
        // Blaze.DATA_FLAGS_ID: charged bit while the volley runs.
        let charged = |m: &MobEntity| (1..=4).contains(&m.attack_step);
        if previous.map_or(charged(mob), |prev| charged(prev) != charged(mob)) {
            values.push((
                16,
                entity_data::serializer::BYTE,
                EntityDataValue::Byte(i8::from(charged(mob))),
            ));
        }
    }
    if mob.kind == "minecraft:ghast" {
        // Ghast.DATA_IS_CHARGING: the shooting texture.
        let charging = |m: &MobEntity| m.attack_timer > 0;
        if previous.map_or(charging(mob), |prev| charging(prev) != charging(mob)) {
            values.push((
                16,
                entity_data::serializer::BOOLEAN,
                EntityDataValue::Bool(charging(mob)),
            ));
        }
    }
    if previous.map_or(mob.aggressive, |prev| prev.aggressive != mob.aggressive) {
        // Mob.DATA_MOB_FLAGS_ID: aggressive bit 4 (drawn axe/bow poses).
        values.push((
            15,
            entity_data::serializer::BYTE,
            EntityDataValue::Byte(if mob.aggressive { 4 } else { 0 }),
        ));
    }
    if mob.kind == "minecraft:pillager" {
        // Pillager.IS_CHARGING_CROSSBOW while the shot cooldown runs.
        let charging = |m: &MobEntity| m.aggressive && m.attack_cooldown > 20;
        if previous.map_or(charging(mob), |prev| charging(prev) != charging(mob)) {
            values.push((
                17,
                entity_data::serializer::BOOLEAN,
                EntityDataValue::Bool(charging(mob)),
            ));
        }
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:spider" | "minecraft:cave_spider"
    ) {
        // Spider.DATA_FLAGS_ID: climbing bit.
        let climbing = |m: &MobEntity| m.blocked_horizontal && !m.on_ground;
        if previous.map_or(climbing(mob), |prev| climbing(prev) != climbing(mob)) {
            values.push((
                16,
                entity_data::serializer::BYTE,
                EntityDataValue::Byte(i8::from(climbing(mob))),
            ));
        }
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:slime" | "minecraft:magma_cube"
    ) {
        // AbstractCubeMob.ID_SIZE from the modelled width.
        let size = |m: &MobEntity| {
            if m.width < 0.6 {
                1
            } else if m.width < 1.5 {
                2
            } else {
                4
            }
        };
        if previous.map_or(size(mob) != 1, |prev| size(prev) != size(mob)) {
            values.push((
                18,
                entity_data::serializer::INT,
                EntityDataValue::Int(size(mob)),
            ));
        }
    }
    if mob.kind == "minecraft:creeper"
        && previous.map_or(mob.powered, |prev| prev.powered != mob.powered)
    {
        // Creeper.DATA_IS_POWERED: the charged aura.
        values.push((
            17,
            entity_data::serializer::BOOLEAN,
            EntityDataValue::Bool(mob.powered),
        ));
    }
    if previous.map_or(mob.custom_name.is_some(), |prev| {
        prev.custom_name != mob.custom_name
    }) && let Some(name) = &mob.custom_name
    {
        // Entity.DATA_CUSTOM_NAME (optional component) + visible flag.
        values.push((
            2,
            entity_data::serializer::OPTIONAL_COMPONENT,
            EntityDataValue::OptText(Some(horizon_world::nbt::Tag::compound([(
                "text",
                horizon_world::nbt::Tag::String(name.as_str().into()),
            )]))),
        ));
        values.push((
            3,
            entity_data::serializer::BOOLEAN,
            EntityDataValue::Bool(true),
        ));
    }
    if mob.kind == "minecraft:sheep"
        && previous.map_or(mob.sheared || mob.wool_color != 0, |prev| {
            prev.sheared != mob.sheared || prev.wool_color != mob.wool_color
        })
    {
        // Sheep.DATA_WOOL_ID: colour low nibble (white = 0), 16 sheared.
        values.push((
            18,
            entity_data::serializer::BYTE,
            EntityDataValue::Byte(if mob.sheared {
                16
            } else {
                mob.wool_color as i8
            }),
        ));
    }
    if matches!(mob.kind.as_str(), "minecraft:wolf" | "minecraft:cat") {
        // TamableAnimal.DATA_FLAGS_ID: sitting 0x01, tamed 0x04.
        let flags = |m: &MobEntity| {
            (if m.sitting { 1 } else { 0 }) | (if m.owner.is_some() { 4 } else { 0 })
        };
        if previous.map_or(flags(mob) != 0, |prev| flags(prev) != flags(mob)) {
            values.push((
                18,
                entity_data::serializer::BYTE,
                EntityDataValue::Byte(flags(mob)),
            ));
        }
        if mob.kind == "minecraft:wolf"
            && previous.map_or(mob.owner.is_some(), |prev| prev.owner != mob.owner)
            && mob.owner.is_some()
        {
            // Wolf.DATA_COLLAR_COLOR: red (14) by default once tamed.
            values.push((20, entity_data::serializer::INT, EntityDataValue::Int(14)));
        }
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:llama"
            | "minecraft:trader_llama"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:camel"
    ) {
        // AbstractHorse.DATA_ID_FLAGS: tame bit 2.
        let flags = |m: &MobEntity| if m.owner.is_some() { 2 } else { 0 };
        if previous.map_or(flags(mob) != 0, |prev| flags(prev) != flags(mob)) {
            values.push((
                18,
                entity_data::serializer::BYTE,
                EntityDataValue::Byte(flags(mob)),
            ));
        }
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:villager" | "minecraft:zombie_villager"
    ) && previous.map_or(true, |prev| {
        prev.villager_profession != mob.villager_profession
            || prev.villager_level != mob.villager_level
    }) {
        // Villager.DATA_VILLAGER_DATA (19; zombie villager 20 after
        // Zombie's baby/converting slots): type/profession registry IDs
        // plus level, so the client draws the profession outfit/badge.
        let profession = mob
            .villager_profession
            .clone()
            .unwrap_or_else(|| crate::mob_entity::villager_profession_for(mob.uuid).to_owned());
        let ids = &world.resources.builtin_registries;
        if let (Some(villager_type), Some(profession_id)) = (
            ids.get("minecraft:villager_type")
                .and_then(|registry| registry.id("minecraft:plains")),
            ids.get("minecraft:villager_profession")
                .and_then(|registry| registry.id(&profession)),
        ) {
            values.push((
                if mob.kind == "minecraft:villager" {
                    19
                } else {
                    20
                },
                entity_data::serializer::VILLAGER_DATA,
                EntityDataValue::Ids(vec![
                    villager_type,
                    profession_id,
                    i32::from(mob.villager_level.clamp(1, 5)),
                ]),
            ));
        }
    }
    if values.is_empty() {
        return Ok(());
    }
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData { id: mob.id, values }).encode(),
        )
        .map_err(|error| format!("send mob metadata: {error}"))
}

/// Replicate other connected players to this session. The pattern mirrors
/// `sync_item_entities`: new → AddEntity+PlayerInfoUpdate, moved → positional
/// packets, gone → RemoveEntities+PlayerInfoRemove.

/// Diff the shared scoreboard/team state into this session's display:
/// objectives, scores, display slots and teams (vanilla packets).

/// Send the world border to this session: initialize once, then diffs.
fn sync_world_border(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let border = *world
        .world_border
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match player.known_border {
        None => {
            writer
                .send(
                    &play::Clientbound::InitializeBorder(play::InitializeBorder {
                        center_x: border.center[0],
                        center_z: border.center[1],
                        old_size: border.size,
                        new_size: border.size,
                        lerp_time: 0,
                        absolute_max_size: 29_999_984,
                        warning_blocks: border.warning_blocks,
                        warning_time: border.warning_time,
                    })
                    .encode(),
                )
                .map_err(|error| format!("initialize world border: {error}"))?;
        }
        Some(previous) if previous != border => {
            if previous.center != border.center {
                writer
                    .send(
                        &play::Clientbound::SetBorderCenter(play::SetBorderCenter {
                            x: border.center[0],
                            z: border.center[1],
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("set border center: {error}"))?;
            }
            if previous.size != border.size {
                writer
                    .send(
                        &play::Clientbound::SetBorderSize(play::SetBorderSize {
                            size: border.size,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("set border size: {error}"))?;
            }
            if previous.warning_blocks != border.warning_blocks {
                writer
                    .send(
                        &play::Clientbound::SetBorderWarningDistance(
                            play::SetBorderWarningDistance {
                                blocks: border.warning_blocks,
                            },
                        )
                        .encode(),
                    )
                    .map_err(|error| format!("set border warning distance: {error}"))?;
            }
            if previous.warning_time != border.warning_time {
                writer
                    .send(
                        &play::Clientbound::SetBorderWarningDelay(play::SetBorderWarningDelay {
                            delay: border.warning_time,
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("set border warning delay: {error}"))?;
            }
        }
        _ => {}
    }
    player.known_border = Some(border);
    Ok(())
}

/// Diff custom boss bars into this session (add/remove/update packets).

/// World clock sync: full clock on join and on jumps (`/time set`,
/// sleep skip), game time alone every second like vanilla.
fn sync_time(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let (day_time, game_time) = {
        let runtime = world
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (
            runtime
                .dimension("minecraft:overworld")
                .map_or(0, |dimension| dimension.day_time()),
            runtime.game_time(),
        )
    };
    // Morning wakes sleepers (sleep skip or /time set day).
    if player.sleeping && !(12_542..23_460).contains(&day_time.rem_euclid(24_000)) {
        player.sleeping = false;
    }
    if player.sleeping != player.sent_sleeping_pose {
        player.sent_sleeping_pose = player.sleeping;
        send_player_pose(
            writer,
            player.entity_id,
            if player.sleeping {
                PlayerPose::Sleeping
            } else {
                PlayerPose::Standing
            },
        )?;
    }
    let jumped = match player.last_sent_clock {
        None => true,
        Some((last_day, last_tick)) => {
            day_time != last_day + (player.server_tick - last_tick) as i64 && day_time != last_day
        }
    };
    if jumped {
        let clock = world
            .resources
            .dynamic_registries
            .id("minecraft:world_clock", "minecraft:overworld")
            .unwrap_or(0);
        writer
            .send(
                &play::Clientbound::SetTime(play::SetTime {
                    game_time,
                    clocks: vec![play::ClockState {
                        clock,
                        total_ticks: day_time,
                        partial_tick: 0.0,
                        rate: 1.0,
                    }],
                })
                .encode(),
            )
            .map_err(|error| format!("sync world clock: {error}"))?;
        player.last_sent_clock = Some((day_time, player.server_tick));
    } else if player.server_tick.is_multiple_of(20) {
        writer
            .send(
                &play::Clientbound::SetTime(play::SetTime {
                    game_time,
                    clocks: Vec::new(),
                })
                .encode(),
            )
            .map_err(|error| format!("sync game time: {error}"))?;
        player.last_sent_clock = Some((day_time, player.server_tick));
    }
    Ok(())
}

fn sync_bossbars(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let bars: std::collections::HashMap<String, BossBarState> = world
        .bossbars
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|(_, bar)| {
            bar.visible
                && bar
                    .players
                    .as_ref()
                    .is_none_or(|players| players.contains(&player.uuid))
        })
        .map(|(id, bar)| (id.clone(), bar.clone()))
        .collect();
    if bars == player.known_bossbars {
        return Ok(());
    }
    let text = |value: &str| Tag::compound([("text", Tag::String(value.into()))]);
    for (id, bar) in &player.known_bossbars {
        if !bars.contains_key(id) {
            writer
                .send(
                    &play::Clientbound::BossEvent(play::BossEvent {
                        id: bar.uuid,
                        action: play::BossAction::Remove,
                    })
                    .encode(),
                )
                .map_err(|error| format!("remove bossbar: {error}"))?;
        }
    }
    for (id, bar) in &bars {
        match player.known_bossbars.get(id) {
            None => {
                writer
                    .send(
                        &play::Clientbound::BossEvent(play::BossEvent {
                            id: bar.uuid,
                            action: play::BossAction::Add {
                                name: text(&bar.title),
                                progress: bar.progress(),
                                color: bar.color,
                                overlay: bar.overlay,
                                darken: false,
                                music: false,
                                fog: false,
                            },
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("add bossbar: {error}"))?;
            }
            Some(previous) if previous != bar => {
                if previous.progress() != bar.progress() {
                    writer
                        .send(
                            &play::Clientbound::BossEvent(play::BossEvent {
                                id: bar.uuid,
                                action: play::BossAction::UpdateProgress {
                                    progress: bar.progress(),
                                },
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("update bossbar progress: {error}"))?;
                }
                if previous.title != bar.title {
                    writer
                        .send(
                            &play::Clientbound::BossEvent(play::BossEvent {
                                id: bar.uuid,
                                action: play::BossAction::UpdateName {
                                    name: text(&bar.title),
                                },
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("update bossbar name: {error}"))?;
                }
                if previous.color != bar.color || previous.overlay != bar.overlay {
                    writer
                        .send(
                            &play::Clientbound::BossEvent(play::BossEvent {
                                id: bar.uuid,
                                action: play::BossAction::UpdateStyle {
                                    color: bar.color,
                                    overlay: bar.overlay,
                                },
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("update bossbar style: {error}"))?;
                }
            }
            _ => {}
        }
    }
    player.known_bossbars = bars;
    Ok(())
}

fn sync_scoreboard(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let objectives = world
        .scoreboard_objectives
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let scores = world
        .scoreboard_scores
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let display = world
        .scoreboard_display
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let teams = world
        .teams
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if objectives.keys().collect::<HashSet<_>>()
        == player.known_objectives.iter().collect::<HashSet<_>>()
        && scores == player.known_scores
        && display == player.known_display
        && teams == player.known_teams
    {
        return Ok(());
    }
    let text = |value: &str| Tag::compound([("text", Tag::String(value.into()))]);
    // Removed objectives first so scores/display referencing them die
    // with the objective on the client.
    for name in player
        .known_objectives
        .difference(&objectives.keys().cloned().collect::<HashSet<_>>())
    {
        writer
            .send(
                &play::Clientbound::SetObjective(play::SetObjective {
                    name: name.clone(),
                    method: 1,
                    display: None,
                })
                .encode(),
            )
            .map_err(|error| format!("remove objective: {error}"))?;
    }
    for (name, criterion) in &objectives {
        if !player.known_objectives.contains(name) {
            writer
                .send(
                    &play::Clientbound::SetObjective(play::SetObjective {
                        name: name.clone(),
                        method: 0,
                        display: Some((text(name), i32::from(criterion == "health"), None)),
                    })
                    .encode(),
                )
                .map_err(|error| format!("add objective: {error}"))?;
        }
    }
    for ((owner, objective), score) in &scores {
        if player.known_scores.get(&(owner.clone(), objective.clone())) != Some(score) {
            writer
                .send(
                    &play::Clientbound::SetScore(play::SetScore {
                        owner: owner.clone(),
                        objective: objective.clone(),
                        score: *score,
                        display: None,
                        number_format: None,
                    })
                    .encode(),
                )
                .map_err(|error| format!("set score: {error}"))?;
        }
    }
    for (owner, objective) in player.known_scores.keys() {
        if !scores.contains_key(&(owner.clone(), objective.clone()))
            && objectives.contains_key(objective)
        {
            writer
                .send(
                    &play::Clientbound::ResetScore(play::ResetScore {
                        owner: owner.clone(),
                        objective: Some(objective.clone()),
                    })
                    .encode(),
                )
                .map_err(|error| format!("reset score: {error}"))?;
        }
    }
    for slot in 0..=18 {
        let current = display.get(&slot);
        if player.known_display.get(&slot) != current {
            writer
                .send(
                    &play::Clientbound::SetDisplayObjective(play::SetDisplayObjective {
                        slot,
                        objective: current.cloned().unwrap_or_default(),
                    })
                    .encode(),
                )
                .map_err(|error| format!("set display objective: {error}"))?;
        }
    }
    for name in player.known_teams.keys() {
        if !teams.contains_key(name) {
            writer
                .send(
                    &play::Clientbound::SetPlayerTeam(play::SetPlayerTeam {
                        name: name.clone(),
                        method: 1,
                        parameters: None,
                        players: Vec::new(),
                    })
                    .encode(),
                )
                .map_err(|error| format!("remove team: {error}"))?;
        }
    }
    for (name, team) in &teams {
        let parameters = play::TeamParameters {
            display_name: text(if team.display_name.is_empty() {
                name
            } else {
                &team.display_name
            }),
            prefix: text(&team.prefix),
            suffix: text(&team.suffix),
            name_tag_visibility: team.name_tag_visibility,
            collision_rule: team.collision_rule,
            color: team.color,
            options: i8::from(team.friendly_fire) | (i8::from(team.see_friendly_invisibles) << 1),
        };
        match player.known_teams.get(name) {
            None => {
                writer
                    .send(
                        &play::Clientbound::SetPlayerTeam(play::SetPlayerTeam {
                            name: name.clone(),
                            method: 0,
                            parameters: Some(parameters),
                            players: team.members.clone(),
                        })
                        .encode(),
                    )
                    .map_err(|error| format!("add team: {error}"))?;
            }
            Some(previous) if previous != team => {
                if previous.members != team.members {
                    let joined: Vec<_> = team
                        .members
                        .iter()
                        .filter(|member| !previous.members.contains(member))
                        .cloned()
                        .collect();
                    let left: Vec<_> = previous
                        .members
                        .iter()
                        .filter(|member| !team.members.contains(member))
                        .cloned()
                        .collect();
                    for (method, players) in [(3, joined), (4, left)] {
                        if !players.is_empty() {
                            writer
                                .send(
                                    &play::Clientbound::SetPlayerTeam(play::SetPlayerTeam {
                                        name: name.clone(),
                                        method,
                                        parameters: None,
                                        players,
                                    })
                                    .encode(),
                                )
                                .map_err(|error| format!("update team members: {error}"))?;
                        }
                    }
                }
                let mut previous_params = previous.clone();
                previous_params.members = team.members.clone();
                if previous_params != *team {
                    writer
                        .send(
                            &play::Clientbound::SetPlayerTeam(play::SetPlayerTeam {
                                name: name.clone(),
                                method: 2,
                                parameters: Some(parameters),
                                players: Vec::new(),
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("update team parameters: {error}"))?;
                }
            }
            _ => {}
        }
    }
    player.known_objectives = objectives.keys().cloned().collect();
    player.known_scores = scores;
    player.known_display = display;
    player.known_teams = teams;
    Ok(())
}

fn sync_other_players(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: &PreparedPlayWorld,
) -> Result<(), String> {
    if !player.loaded {
        return Ok(());
    }
    let others = world.player_broadcast.all();
    let mut visible_ids = HashSet::new();

    for other in others {
        // Never replicate the session itself.
        if other.entity_id == player.entity_id {
            continue;
        }
        visible_ids.insert(other.entity_id);

        if let Some(previous) = player.known_players.get(&other.entity_id) {
            // Already known: send movement/rotation diffs only.
            let pos_changed =
                previous.position != other.position || previous.on_ground != other.on_ground;
            let rot_changed = previous.yaw != other.yaw || previous.pitch != other.pitch;
            if pos_changed || rot_changed {
                let dx = other.position[0] - previous.position[0];
                let dy = other.position[1] - previous.position[1];
                let dz = other.position[2] - previous.position[2];
                let large = dx.abs() > 7.9 || dy.abs() > 7.9 || dz.abs() > 7.9;
                if large {
                    writer
                        .send(
                            &play::Clientbound::EntityPositionSync(play::EntityPositionSync {
                                id: other.entity_id,
                                path: play::PositionPath::Linear(other.position),
                                yaw: other.yaw,
                                pitch: other.pitch,
                                on_ground: other.on_ground,
                            })
                            .encode(),
                        )
                        .map_err(|e| format!("sync player {} position: {e}", other.entity_id))?;
                } else {
                    let to_delta = |d: f64| -> i16 {
                        (d * 4096.0).clamp(i16::MIN as f64, i16::MAX as f64) as i16
                    };
                    let (rotation, head_yaw) = if rot_changed {
                        let yaw_byte = (other.yaw * 256.0 / 360.0) as i8;
                        let pitch_byte = (other.pitch * 256.0 / 360.0) as i8;
                        (Some((yaw_byte, pitch_byte)), Some(yaw_byte))
                    } else {
                        (None, None)
                    };
                    writer
                        .send(
                            &play::Clientbound::MoveEntityPosRot(play::MoveEntityPosRot(
                                play::MoveEntity {
                                    id: other.entity_id,
                                    delta: Some(play::VecDelta::Linear([
                                        to_delta(dx),
                                        to_delta(dy),
                                        to_delta(dz),
                                    ])),
                                    rotation,
                                    on_ground: other.on_ground,
                                },
                            ))
                            .encode(),
                        )
                        .map_err(|e| format!("move player {} entity: {e}", other.entity_id))?;
                    if let Some(yaw) = head_yaw {
                        writer
                            .send(
                                &play::Clientbound::RotateHead(play::RotateHead {
                                    id: other.entity_id,
                                    head_yaw: yaw,
                                })
                                .encode(),
                            )
                            .map_err(|e| {
                                format!("rotate head for player {}: {e}", other.entity_id)
                            })?;
                    }
                }
            }
            if previous.pose != other.pose {
                send_player_pose(writer, other.entity_id, other.pose)?;
            }
            if previous.shared_flags != other.shared_flags {
                send_player_shared_flags(writer, other.entity_id, other.shared_flags)?;
            }
            if previous.frozen_ticks != other.frozen_ticks {
                send_player_frozen_ticks(writer, other.entity_id, other.frozen_ticks)?;
            }
            for old in &previous.effects {
                if !other.effects.iter().any(|effect| effect.id == old.id) {
                    remove_status_effect(writer, other.entity_id, old.id)?;
                }
            }
            for effect in &other.effects {
                if previous.effects.iter().find(|old| old.id == effect.id) != Some(effect) {
                    send_status_effect(writer, other.entity_id, effect)?;
                }
            }
            let changed_equipment = other
                .equipment
                .iter()
                .filter(|(slot, stack)| {
                    previous
                        .equipment
                        .iter()
                        .find(|(old_slot, _)| old_slot == slot)
                        .is_none_or(|(_, old_stack)| old_stack != stack)
                })
                .cloned()
                .collect::<Vec<_>>();
            if !changed_equipment.is_empty() {
                writer
                    .send(
                        &play::Clientbound::SetEquipment(play::SetEquipment {
                            id: other.entity_id,
                            slots: changed_equipment,
                        })
                        .encode(),
                    )
                    .map_err(|error| {
                        format!("sync player {} equipment: {error}", other.entity_id)
                    })?;
            }
            if previous.using_hand != other.using_hand {
                send_player_use_flags(writer, other.entity_id, other.using_hand)?;
            }
            player.known_players.insert(other.entity_id, other);
        } else {
            // New player: add to tab list and spawn entity.
            let player_entity_kind = world
                .resources
                .builtin_registries
                .get("minecraft:entity_type")
                .and_then(|ids| ids.id("minecraft:player"))
                .ok_or("registries.json has no minecraft:player entity type")?;
            // PlayerInfoUpdate with ADD_PLAYER (1) | UPDATE_LISTED (8) | UPDATE_GAME_MODE (4).
            writer
                .send(
                    &play::Clientbound::PlayerInfoUpdate(play::PlayerInfoUpdate {
                        actions: 0x01 | 0x04 | 0x08,
                        entries: vec![play::PlayerInfo {
                            uuid: other.uuid,
                            name: Some(other.name.clone()),
                            properties: vec![],
                            chat_session: None,
                            game_mode: Some(other.game_mode),
                            listed: Some(true),
                            latency: Some(0),
                            display_name: None,
                            list_order: None,
                            show_hat: None,
                        }],
                    })
                    .encode(),
                )
                .map_err(|e| format!("add player {} to tab list: {e}", other.entity_id))?;
            writer
                .send(
                    &play::Clientbound::AddEntity(play::AddEntity {
                        id: other.entity_id,
                        uuid: other.uuid,
                        kind: player_entity_kind,
                        position: other.position,
                        velocity: [0.0; 3],
                        pitch: (other.pitch * 256.0 / 360.0) as i8,
                        yaw: (other.yaw * 256.0 / 360.0) as i8,
                        head_yaw: (other.yaw * 256.0 / 360.0) as i8,
                        data: 0,
                    })
                    .encode(),
                )
                .map_err(|e| format!("spawn player {} entity: {e}", other.entity_id))?;
            writer
                .send(
                    &play::Clientbound::SetEquipment(play::SetEquipment {
                        id: other.entity_id,
                        slots: other.equipment.clone(),
                    })
                    .encode(),
                )
                .map_err(|error| format!("sync initial player equipment: {error}"))?;
            if other.using_hand.is_some() {
                send_player_use_flags(writer, other.entity_id, other.using_hand)?;
            }
            if other.pose != PlayerPose::Standing {
                send_player_pose(writer, other.entity_id, other.pose)?;
            }
            if other.shared_flags != 0 {
                send_player_shared_flags(writer, other.entity_id, other.shared_flags)?;
            }
            if other.frozen_ticks != 0 {
                send_player_frozen_ticks(writer, other.entity_id, other.frozen_ticks)?;
            }
            for effect in &other.effects {
                send_status_effect(writer, other.entity_id, effect)?;
            }
            player.known_players.insert(other.entity_id, other);
        }
    }

    // Players that left: remove entity and tab-list entry.
    let stale: Vec<BroadcastedPlayer> = player
        .known_players
        .values()
        .filter(|p| !visible_ids.contains(&p.entity_id))
        .cloned()
        .collect();
    if !stale.is_empty() {
        let ids: Vec<i32> = stale.iter().map(|p| p.entity_id).collect();
        let uuids: Vec<u128> = stale.iter().map(|p| p.uuid).collect();
        writer
            .send(
                &play::Clientbound::RemoveEntities(play::RemoveEntities { ids: ids.clone() })
                    .encode(),
            )
            .map_err(|e| format!("remove departed player entities: {e}"))?;
        writer
            .send(&play::Clientbound::PlayerInfoRemove(play::PlayerInfoRemove { uuids }).encode())
            .map_err(|e| format!("remove departed players from tab list: {e}"))?;
        for id in ids {
            player.known_players.remove(&id);
        }
    }
    Ok(())
}

fn send_player_pose(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    pose: PlayerPose,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: entity_id,
                values: vec![(
                    6,
                    entity_data::serializer::POSE,
                    EntityDataValue::Id(pose.network_id()),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("sync player {entity_id} pose: {error}"))
}

fn send_player_shared_flags(
    writer: &mut horizon_protocol::connection::ConnWriter,
    entity_id: i32,
    flags: i8,
) -> Result<(), String> {
    writer
        .send(
            &play::Clientbound::SetEntityData(play::SetEntityData {
                id: entity_id,
                values: vec![(
                    0,
                    entity_data::serializer::BYTE,
                    EntityDataValue::Byte(flags),
                )],
            })
            .encode(),
        )
        .map_err(|error| format!("sync player {entity_id} flags: {error}"))
}

fn advance_player_mining(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        player.server_tick = player.server_tick.wrapping_add(1);
        if let Some(health) = player.health_state.as_mut() {
            health.tick_hurt_cooldown();
        }
        return Ok(());
    };
    let runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let resident = runtime
        .dimension("minecraft:overworld")
        .expect("the Play Overworld is registered")
        .resident();
    let mut delayed_completion = None;
    if let Some(mut digging) = player.digging.take() {
        let pos = BlockPos::new(digging.pos[0], digging.pos[1], digging.pos[2]);
        if resident.level().is_loaded(pos)
            && (resident.level().min_y()..resident.level().max_y()).contains(&pos.y)
        {
            let state = resident.level().block_state(pos);
            let facts = world.resources.behaviours.facts(state);
            if facts.flags & state_flags::AIR == 0 {
                digging.per_tick =
                    player_destroy_progress(player, world, state, facts.hardness, facts.flags);
                digging.progress =
                    dig_progress_at_tick(digging.per_tick, player.server_tick, digging.started_at);
                let progress = digging.progress;
                publish_mining_stage(player, world, &mut digging, progress)?;
                player.digging = Some(digging);
            }
        }
    }
    if let Some(mut digging) = player.delayed_dig.take() {
        let pos = BlockPos::new(digging.pos[0], digging.pos[1], digging.pos[2]);
        if resident.level().is_loaded(pos)
            && (resident.level().min_y()..resident.level().max_y()).contains(&pos.y)
        {
            let state = resident.level().block_state(pos);
            let facts = world.resources.behaviours.facts(state);
            if facts.flags & state_flags::AIR == 0 {
                digging.per_tick =
                    player_destroy_progress(player, world, state, facts.hardness, facts.flags);
                digging.progress =
                    dig_progress_at_tick(digging.per_tick, player.server_tick, digging.started_at);
                let progress = digging.progress;
                publish_mining_stage(player, world, &mut digging, progress)?;
                if digging.progress >= 1.0 {
                    delayed_completion = Some(digging);
                } else {
                    player.delayed_dig = Some(digging);
                }
            }
        }
    }
    drop(runtime);
    if let Some(digging) = delayed_completion {
        destroy_player_block(writer, player, world, digging)?;
    }
    player.server_tick = player.server_tick.wrapping_add(1);
    if let Some(health) = player.health_state.as_mut() {
        health.tick_hurt_cooldown();
    }
    send_pending_block_updates(writer, player, world)?;
    Ok(())
}

fn forced_respawn_block_is_allowed(state_name: &str, flags: u32) -> bool {
    if state_name.ends_with("_bed") || state_name == "minecraft:respawn_anchor" {
        return false;
    }
    let exception = state_name.ends_with("_banner")
        || state_name.ends_with("_sign")
        || state_name.ends_with("_pressure_plate");
    flags & state_flags::LIQUID == 0 && (flags & state_flags::SOLID == 0 || exception)
}

fn resolve_forced_respawn_point(
    world: &PreparedPlayWorld,
    point: &crate::player_data::RespawnPoint,
) -> Result<Option<([f64; 3], f32, f32)>, String> {
    if !point.forced || point.dimension != "minecraft:overworld" {
        return Ok(None);
    }
    let [x, y, z] = point.pos;
    let above_y = y.saturating_add(1);
    let mut runtime = world
        .runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let resident = runtime
        .dimension_mut("minecraft:overworld")
        .expect("the PLAY Overworld is registered")
        .resident_mut();
    if y < resident.level().min_y() || above_y >= resident.level().max_y() {
        return Ok(None);
    }
    let feet = BlockPos::new(x, y, z);
    let head = BlockPos::new(x, above_y, z);
    if !resident.level().is_loaded(feet) || !resident.level().is_loaded(head) {
        return Ok(None);
    }
    let saved_state = resident.level().block_state(feet);
    let saved_name = world
        .resources
        .registry
        .state(saved_state)
        .map(|state| state.name.as_ref())
        .unwrap_or("");
    if saved_name.ends_with("_bed") {
        let spawn_feet = BlockPos::new(x, y.saturating_add(1), z);
        let spawn_head = BlockPos::new(x, y.saturating_add(2), z);
        if spawn_head.y >= resident.level().max_y()
            || !resident.level().is_loaded(spawn_feet)
            || !resident.level().is_loaded(spawn_head)
        {
            return Ok(None);
        }
        for pos in [spawn_feet, spawn_head] {
            let state = resident.level().block_state(pos);
            let state_name = world
                .resources
                .registry
                .state(state)
                .map(|state| state.name.as_ref())
                .unwrap_or("");
            let flags = world.resources.behaviours.facts(state).flags;
            if !forced_respawn_block_is_allowed(state_name, flags) {
                return Ok(None);
            }
        }
        return Ok(Some((
            [f64::from(x) + 0.5, f64::from(y) + 1.1, f64::from(z) + 0.5],
            point.yaw,
            point.pitch,
        )));
    }
    for pos in [feet, head] {
        let state = resident.level().block_state(pos);
        let state_name = world
            .resources
            .registry
            .state(state)
            .map(|state| state.name.as_ref())
            .unwrap_or("");
        // Beds and anchors require their dedicated safe-position/charge
        // resolver; do not treat them as generic forced blocks.
        let flags = world.resources.behaviours.facts(state).flags;
        if !forced_respawn_block_is_allowed(state_name, flags) {
            return Ok(None);
        }
    }
    Ok(Some((
        [f64::from(x) + 0.5, f64::from(y) + 0.1, f64::from(z) + 0.5],
        point.yaw,
        point.pitch,
    )))
}

fn respawn_player(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let Some(world) = world else {
        return Ok(());
    };
    if !player
        .health_state
        .as_ref()
        .is_some_and(crate::survival::PlayerHealth::is_dead)
    {
        return Ok(());
    }

    let spawn_default = world.spawn;
    let default_center = chunk_center(spawn_default);
    let mut spawn = spawn_default;
    let mut center = default_center;
    let mut spawn_yaw = 0.0;
    let mut spawn_pitch = 0.0;
    let initial_chunks;
    if let Some(point) = player
        .respawn_point
        .as_ref()
        .filter(|point| point.forced && point.dimension == "minecraft:overworld")
    {
        let candidate = [
            f64::from(point.pos[0]) + 0.5,
            f64::from(point.pos[1]) + 0.1,
            f64::from(point.pos[2]) + 0.5,
        ];
        let candidate_center = chunk_center(candidate);
        world.set_player_chunk(player.entity_id, candidate_center)?;
        let candidate_chunks = world.prepare_player_chunks(candidate_center, None)?;
        if let Some((position, yaw, pitch)) = resolve_forced_respawn_point(world, point)? {
            spawn = position;
            center = candidate_center;
            spawn_yaw = yaw;
            spawn_pitch = pitch;
            initial_chunks = candidate_chunks;
        } else {
            player.respawn_point = None;
            world.set_player_chunk(player.entity_id, default_center)?;
            initial_chunks = world.prepare_player_chunks(default_center, None)?;
        }
    } else {
        world.set_player_chunk(player.entity_id, default_center)?;
        initial_chunks = world.prepare_player_chunks(default_center, None)?;
    }
    for position in region_positions(center) {
        world.ensure_entity_chunk_loaded(position)?;
    }
    if world.hardcore {
        player.game_mode = 3;
    }
    player.health = world.resources.player_max_health;
    player
        .health_state
        .as_mut()
        .expect("PLAY health state is initialized")
        .respawn(player.health)?;
    let active_effect_ids: Vec<_> = player.active_effects.drain().map(|(id, _)| id).collect();
    for id in active_effect_ids {
        remove_status_effect(writer, player.entity_id, id)?;
    }
    player.item_use = None;
    player.food = horizon_world::food::FoodData::default();
    player.last_player_attacker = None;
    player.death_announced = false;
    player.position = spawn;
    player.chunk_center = center;
    player.yaw = spawn_yaw;
    player.pitch = spawn_pitch;
    player.on_ground = false;
    player.fall_distance = 0.0;
    player.swimming = false;
    player.was_eye_in_water = false;
    player.pose = PlayerPose::Standing;
    player.fire_ticks = 0;
    player.air = 300;
    player.frozen_ticks = 0;
    player.loaded = false;
    player.sprinting = false;
    player.digging = None;
    player.delayed_dig = None;
    player.dig_clock = None;
    player.sent_chunks = chunks_in_view(center);
    player.chunk_queue.clear();
    requeue_chunks(player, center);
    player
        .chunk_queue
        .retain(|chunk| !player.sent_chunks.contains(chunk));
    player.unacknowledged_batches = 1;
    player.max_unacknowledged_batches = 1;
    player.batch_quota = 0.0;

    let dimension = "minecraft:overworld".to_owned();
    writer
        .send(
            &play::Clientbound::Respawn(play::Respawn {
                spawn: play::SpawnInfo {
                    dimension_type: world.dimension_type,
                    dimension: dimension.clone(),
                    seed: 0,
                    game_type: player.game_mode,
                    previous_game_type: None,
                    debug: false,
                    flat: false,
                    last_death: None,
                    portal_cooldown: 0,
                    sea_level: 63,
                },
                keep: 0,
            })
            .encode(),
        )
        .map_err(|error| format!("send player respawn: {error}"))?;
    writer
        .send(
            &play::Clientbound::PlayerAbilities(play::PlayerAbilities {
                flags: if player.game_mode == 3 { 0b0111 } else { 0 },
                flying_speed: 0.05,
                walking_speed: 0.1,
            })
            .encode(),
        )
        .map_err(|error| format!("sync respawned player abilities: {error}"))?;
    send_player_use_flags(writer, player.entity_id, None)?;
    send_player_frozen_ticks(writer, player.entity_id, 0)?;
    writer
        .send(
            &play::Clientbound::ChangeDifficulty(play::ChangeDifficulty {
                difficulty: world.difficulty(),
                locked: false,
            })
            .encode(),
        )
        .map_err(|error| format!("sync difficulty after respawn: {error}"))?;
    writer
        .send(
            &play::Clientbound::SetDefaultSpawnPosition(play::SetDefaultSpawnPosition {
                pos: play::GlobalPos {
                    dimension,
                    pos: [
                        world.spawn[0].floor() as i32,
                        world.spawn[1].floor() as i32,
                        world.spawn[2].floor() as i32,
                    ],
                },
                yaw: 0.0,
                pitch: 0.0,
            })
            .encode(),
        )
        .map_err(|error| format!("sync world spawn after respawn: {error}"))?;
    writer
        .send(
            &play::Clientbound::GameEvent(play::GameEvent {
                event: 13,
                param: 0.0,
            })
            .encode(),
        )
        .map_err(|error| format!("start respawn terrain loading: {error}"))?;
    writer
        .send(
            &play::Clientbound::SetChunkCacheCenter(play::SetChunkCacheCenter {
                x: center.x,
                z: center.z,
            })
            .encode(),
        )
        .map_err(|error| format!("set respawn chunk center: {error}"))?;
    writer
        .send(&play::Clientbound::ChunkBatchStart(horizon_protocol::packets::Empty).encode())
        .map_err(|error| format!("start respawn chunk batch: {error}"))?;
    for chunk in &initial_chunks {
        writer
            .send(chunk)
            .map_err(|error| format!("send respawn chunk: {error}"))?;
    }
    writer
        .send(
            &play::Clientbound::ChunkBatchFinished(play::ChunkBatchFinished {
                size: initial_chunks.len() as i32,
            })
            .encode(),
        )
        .map_err(|error| format!("finish respawn chunk batch: {error}"))?;
    writer
        .send(
            &play::Clientbound::SetHealth(play::SetHealth {
                health: player.health,
                food: player.food.food,
                saturation: player.food.saturation,
            })
            .encode(),
        )
        .map_err(|error| format!("sync respawned player health: {error}"))?;
    player.last_health_sync = Some((player.health, player.food.food, player.food.saturation));
    writer
        .send(
            &play::Clientbound::SetExperience(play::SetExperience {
                progress: player.experience_progress,
                level: player.experience_level,
                total: player.experience_total,
            })
            .encode(),
        )
        .map_err(|error| format!("sync respawned player experience: {error}"))?;
    writer
        .send(&play::Clientbound::ContainerSetContent(player.inventory.content_packet()).encode())
        .map_err(|error| format!("sync respawned player inventory: {error}"))?;
    player.send_correction(writer, spawn)?;
    Ok(())
}

fn update_player_movement(
    writer: &mut horizon_protocol::connection::ConnWriter,
    player: &mut PlayerSession,
    position: Option<[f64; 3]>,
    rotation: Option<(f32, f32)>,
    flags: u8,
    world: Option<&PreparedPlayWorld>,
) -> Result<(), String> {
    let start = player.position;
    let can_move = player.loaded && player.awaiting_teleport.is_none();
    player.update_movement(position, rotation, flags)?;
    if !can_move || position.is_none() {
        return Ok(());
    }
    let requested = player.position;
    let Some(world) = world else {
        return Ok(());
    };
    if exceeds_base_movement_limit(start, requested) {
        return player.send_correction(writer, start);
    }
    match world.resolve_player_move(
        player.entity_id,
        start,
        requested,
        player.fall_distance,
        flags & 1 != 0,
        player.collision_height(),
        player.input_flags & 0x20 != 0,
        player
            .inventory
            .feet_are_leather_boots(&world.resources.item_ids),
    ) {
        Ok((resolved, grounded)) => {
            let runtime = world
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let resident = runtime
                .dimension("minecraft:overworld")
                .expect("the Play Overworld is registered")
                .resident();
            let eye_height = player.eye_height();
            let crouching_pose = player.pose == PlayerPose::Crouching;
            let crouching_input = player.input_flags & 0x20 != 0;
            let (swimming, body_in_water, eyes_in_water) = crate::survival::update_swimming(
                &world.resources,
                resident.level(),
                resolved,
                crouching_pose,
                eye_height,
                player.sprinting,
                player.swimming,
                player.was_eye_in_water,
            );
            player.swimming = swimming;
            player.was_eye_in_water = eyes_in_water;
            let in_water = crate::survival::accepted_movement(
                &mut player.food,
                &world.resources,
                resident.level(),
                start,
                resolved,
                grounded || flags & 1 != 0,
                swimming,
                body_in_water,
                eyes_in_water,
                player.sprinting,
                crouching_input,
                matches!(player.game_mode, 1 | 3),
            );
            let on_climbable =
                crate::survival::player_on_climbable(&world.resources, resident.level(), resolved);
            let levitating = player.active_effects.keys().any(|effect| {
                world.resources.mob_effect_name(*effect) == Some("minecraft:levitation")
            });
            player.client_is_floating = !matches!(player.game_mode, 1 | 3)
                && !levitating
                && player
                    .health_state
                    .as_ref()
                    .is_none_or(|health| !health.is_dead())
                && resolved[1] - start[1] >= -0.03125
                && !grounded
                && crate::play_collision::no_blocks_around_player(
                    resident.level(),
                    &world.resources,
                    resolved,
                    player.collision_height(),
                );
            let mut landing_feedback = horizon_world::block_landing::LandingFeedback::Generic;
            let mut landing_fall_sound = None;
            let mut honey_fall_parameters = None;
            let mut landing_fall_reduction = 0.0f32;
            let mut landing_fall_callback =
                horizon_world::block_landing::FallDamageCallback::default();
            if grounded {
                let support = horizon_core::position::BlockPos::new(
                    resolved[0].floor() as i32,
                    (resolved[1] - 1.0e-4).floor() as i32,
                    resolved[2].floor() as i32,
                );
                if resident.level().is_loaded(support) {
                    let state = resident.level().block_state(support);
                    landing_fall_reduction = world
                        .resources
                        .landing
                        .fall_distance_reduction(state)
                        .map_err(|error| {
                            format!("read landing fall-distance reduction: {error}")
                        })?;
                    landing_fall_callback = world
                        .resources
                        .landing
                        .fall_damage_callback(state)
                        .map_err(|error| format!("read landing fall callback: {error}"))?;
                    landing_feedback = world
                        .resources
                        .landing
                        .feedback(state)
                        .map_err(|error| format!("read landing feedback: {error}"))?;
                    honey_fall_parameters = world
                        .resources
                        .landing
                        .honey_fall_sound_parameters(state)
                        .map_err(|error| format!("read honey landing sound parameters: {error}"))?;
                    let sound = world.resources.behaviours.facts(state);
                    landing_fall_sound = Some((
                        sound.fall_sound.clone(),
                        sound.sound_volume,
                        sound.sound_pitch,
                    ));
                }
            }
            let entered_water = body_in_water && !player.was_in_water;
            player.was_in_water = body_in_water;
            let fall_damage_enabled = runtime.game_rules().bool("fall_damage");
            drop(runtime);
            player.moved_horizontally_this_tick |=
                (resolved[0] - start[0]).abs() >= 0.003 || (resolved[2] - start[2]).abs() >= 0.003;
            player.position = resolved;
            player.on_ground = grounded || flags & 1 != 0;
            if grounded {
                let landed_distance = player.fall_distance;
                let honey_landing = landed_distance > 0.0
                    && landing_feedback == horizon_world::block_landing::LandingFeedback::Honey;
                if honey_landing {
                    publish_landing_sound(world, resolved, "minecraft:block.honey_block.slide")?;
                    writer
                        .send(
                            &play::Clientbound::EntityEvent(play::EntityEvent {
                                id: player.entity_id,
                                event: 54,
                            })
                            .encode(),
                        )
                        .map_err(|error| format!("send honey landing entity event: {error}"))?;
                    world.publish_entity_status(player.entity_id, resolved, 54)?;
                }
                let mut calculated_fall_damage = 0.0f32;
                if player.fall_distance > 0.0
                    && !in_water
                    && !on_climbable
                    && fall_damage_enabled
                    && !matches!(player.game_mode, 1 | 3)
                {
                    let protection = player_damage_protection(
                        player,
                        &world.resources,
                        landing_damage_type(landing_fall_callback.damage),
                    );
                    let resistance_amplifier =
                        player_effect_amplifier(player, "minecraft:resistance");
                    if let Some(health) = player.health_state.as_mut() {
                        let damage = health.fall_damage(
                            player_landing_fall_distance(
                                player.fall_distance,
                                landing_fall_reduction,
                                landing_fall_callback.added_distance,
                            ),
                            landing_fall_callback.multiplier,
                        );
                        if damage > 0.0 {
                            calculated_fall_damage = damage;
                            if let Some(sound_name) = living_fall_sound_name(damage) {
                                publish_landing_sound(world, resolved, sound_name)?;
                            }
                            if let Some((sound_name, volume, pitch)) = landing_fall_sound.as_ref() {
                                publish_block_fall_sound(
                                    world, resolved, sound_name, *volume, *pitch,
                                )?;
                            }
                            let difficulty = match world.difficulty() {
                                0 => horizon_world::food::Difficulty::Peaceful,
                                1 => horizon_world::food::Difficulty::Easy,
                                2 => horizon_world::food::Difficulty::Normal,
                                _ => horizon_world::food::Difficulty::Hard,
                            };
                            crate::survival::hurt(
                                health,
                                &world.resources.damage_sources,
                                landing_damage_type(landing_fall_callback.damage),
                                &mut player.food,
                                difficulty,
                                false,
                                player.server_tick,
                                protection,
                                resistance_amplifier,
                                damage,
                            )?;
                            player.health = health.health();
                        }
                    }
                }
                if let Some(sound_name) =
                    powder_snow_fall_sound_name(landing_feedback, landed_distance)
                {
                    publish_landing_sound(world, resolved, sound_name)?;
                }
                if let Some(sound_name) =
                    honey_fall_sound_name(landing_feedback, calculated_fall_damage)
                {
                    let (volume, pitch) = honey_fall_parameters.unwrap_or((1.0, 1.0));
                    let (volume, pitch) = vanilla_block_fall_sound_parameters(volume, pitch);
                    publish_landing_sound_with_parameters(
                        world, resolved, sound_name, volume, pitch,
                    )?;
                }
                player.fall_distance = 0.0;
            } else {
                player.fall_distance = next_fall_distance(
                    player.fall_distance,
                    start[1],
                    resolved[1],
                    in_water,
                    on_climbable,
                );
            }
            player.update_pose_after_movement(world);
            if (0..3).any(|axis| (resolved[axis] - requested[axis]).abs() > 1.0e-4) {
                player.send_correction(writer, resolved)?;
            }
            let center = chunk_center(resolved);
            world.update_client_chunk_view(writer, player, center)?;
            requeue_chunks(player, center);
            world.set_player_chunk(player.entity_id, center)?;
            validate_open_menus(writer, player, world)?;
            if entered_water {
                refresh_recipe_unlocks(writer, player, world, true)?;
            }
        }
        Err(_) => player.send_correction(writer, start)?,
    }
    Ok(())
}

fn exceeds_base_movement_limit(from: [f64; 3], to: [f64; 3]) -> bool {
    (0..3)
        .map(|axis| (to[axis] - from[axis]).powi(2))
        .sum::<f64>()
        > MAX_CLIENT_MOVEMENT_SQUARED_PER_TICK
}

fn next_fall_distance(
    current: f64,
    start_y: f64,
    end_y: f64,
    in_water: bool,
    on_climbable: bool,
) -> f64 {
    if in_water || on_climbable {
        0.0
    } else if end_y < start_y {
        current + f64::from((start_y - end_y) as f32)
    } else {
        current
    }
}

fn player_landing_fall_distance(distance: f64, reduction: f32, added_distance: f64) -> f64 {
    distance * f64::from(1.0f32 - reduction) + added_distance
}

fn landing_damage_type(damage: horizon_world::block_landing::LandingDamage) -> &'static str {
    match damage {
        horizon_world::block_landing::LandingDamage::Fall => "minecraft:fall",
        horizon_world::block_landing::LandingDamage::Stalagmite => "minecraft:stalagmite",
    }
}

fn living_fall_sound_name(damage: f32) -> Option<&'static str> {
    if damage <= 0.0 || !damage.is_finite() {
        None
    } else if damage > 4.0 {
        Some("minecraft:entity.generic.big_fall")
    } else {
        Some("minecraft:entity.generic.small_fall")
    }
}

fn powder_snow_fall_sound_name(
    feedback: horizon_world::block_landing::LandingFeedback,
    distance: f64,
) -> Option<&'static str> {
    if feedback != horizon_world::block_landing::LandingFeedback::PowderSnow
        || !(distance >= 4.0 || distance.is_nan())
    {
        return None;
    }
    Some(if distance >= 7.0 || distance.is_nan() {
        "minecraft:entity.generic.big_fall"
    } else {
        "minecraft:entity.generic.small_fall"
    })
}

fn honey_fall_sound_name(
    feedback: horizon_world::block_landing::LandingFeedback,
    damage: f32,
) -> Option<&'static str> {
    (feedback == horizon_world::block_landing::LandingFeedback::Honey && damage > 0.0)
        .then_some("minecraft:block.honey_block.fall")
}

fn vanilla_block_fall_sound_parameters(volume: f32, pitch: f32) -> (f32, f32) {
    (volume * 0.5, pitch * 0.75)
}

fn publish_block_fall_sound(
    world: &PreparedPlayWorld,
    position: [f64; 3],
    sound_name: &str,
    volume: f32,
    pitch: f32,
) -> Result<(), String> {
    let (volume, pitch) = vanilla_block_fall_sound_parameters(volume, pitch);
    publish_landing_sound_with_parameters(world, position, sound_name, volume, pitch)
}

fn publish_landing_sound(
    world: &PreparedPlayWorld,
    position: [f64; 3],
    sound_name: &str,
) -> Result<(), String> {
    publish_landing_sound_with_parameters(world, position, sound_name, 1.0, 1.0)
}

fn publish_landing_sound_with_parameters(
    world: &PreparedPlayWorld,
    position: [f64; 3],
    sound_name: &str,
    volume: f32,
    pitch: f32,
) -> Result<(), String> {
    let sound_id = world
        .resources
        .builtin_registries
        .get("minecraft:sound_event")
        .and_then(|ids| ids.id(sound_name))
        .ok_or_else(|| format!("missing required landing sound event {sound_name}"))?;
    world.publish_player_sound(
        position,
        crate::resources::SoundEventRef::Registry(sound_id),
        volume,
        pitch,
        7,
    )
}

fn maintain_keepalive(
    connection: &mut horizon_protocol::connection::ConnWriter,
    now: Instant,
    interval: Duration,
    timeout: Duration,
    last_keepalive: &mut Instant,
    pending: &mut Option<(i64, Instant)>,
    next_id: &mut i64,
) -> Result<(), String> {
    if let Some((_, sent_at)) = pending {
        if now.duration_since(*sent_at) >= timeout {
            return Err(format!(
                "client did not answer PLAY keepalive within {} seconds",
                timeout.as_secs()
            ));
        }
    } else if now.duration_since(*last_keepalive) >= interval {
        connection
            .send(&play::Clientbound::KeepAlive(KeepAlive { id: *next_id }).encode())
            .map_err(|error| format!("send PLAY keepalive: {error}"))?;
        *pending = Some((*next_id, now));
        *last_keepalive = now;
        *next_id = next_id.wrapping_add(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::login::OfflineProfile;
    use horizon_protocol::connection::{Connection, Pipe};

    #[test]
    fn floating_player_is_disconnected_after_the_vanilla_grace_period() {
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.client_is_floating = true;
        for _ in 0..MAX_PLAYER_FLOATING_TICKS {
            assert!(!player.tick_floating());
        }
        assert_eq!(player.above_ground_ticks, MAX_PLAYER_FLOATING_TICKS);
        assert!(player.tick_floating());
        assert_eq!(player.above_ground_ticks, MAX_PLAYER_FLOATING_TICKS + 1);
    }

    #[test]
    fn creative_and_spectator_players_are_exempt_from_floating_kick() {
        for game_mode in [1, 3] {
            let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
            player.game_mode = game_mode;
            player.client_is_floating = true;
            player.above_ground_ticks = MAX_PLAYER_FLOATING_TICKS;
            assert!(!player.tick_floating());
            assert_eq!(player.above_ground_ticks, 0);
            assert!(!player.client_is_floating);
        }
    }

    #[test]
    fn explicit_world_tick_join_returns_final_save_failure() {
        let (stop, _stop_rx) = mpsc::sync_channel(1);
        let worker =
            thread::spawn(|| -> Result<(), String> { Err("injected final-save failure".into()) });
        let mut tick_loop = WorldTickLoop {
            stop,
            worker: Some(worker),
        };

        assert_eq!(
            tick_loop.stop_and_join(),
            Err("injected final-save failure".into())
        );
    }

    #[test]
    fn landing_feedback_matches_honey_and_powder_snow_rules() {
        use horizon_world::block_landing::LandingFeedback::{Generic, Honey, PowderSnow};

        assert_eq!(living_fall_sound_name(0.0), None);
        assert_eq!(
            living_fall_sound_name(4.0),
            Some("minecraft:entity.generic.small_fall")
        );
        assert_eq!(
            living_fall_sound_name(5.0),
            Some("minecraft:entity.generic.big_fall")
        );
        assert_eq!(powder_snow_fall_sound_name(PowderSnow, 3.99), None);
        assert_eq!(
            powder_snow_fall_sound_name(PowderSnow, 4.0),
            Some("minecraft:entity.generic.small_fall")
        );
        assert_eq!(
            powder_snow_fall_sound_name(PowderSnow, 7.0),
            Some("minecraft:entity.generic.big_fall")
        );
        assert_eq!(powder_snow_fall_sound_name(Generic, 9.0), None);
        assert_eq!(honey_fall_sound_name(Honey, 0.0), None);
        assert_eq!(
            honey_fall_sound_name(Honey, 1.0),
            Some("minecraft:block.honey_block.fall")
        );
    }

    #[test]
    fn block_fall_sound_uses_vanilla_volume_and_pitch_multipliers() {
        assert_eq!(vanilla_block_fall_sound_parameters(1.0, 1.0), (0.5, 0.75));
        let (volume, pitch) = vanilla_block_fall_sound_parameters(2.0, 1.2);
        assert_eq!(volume, 1.0);
        assert!((pitch - 0.9).abs() < 1.0e-6);
    }

    #[test]
    fn entity_simulation_uses_entity_ticking_ticket_range() {
        let mut tickets = horizon_world::ticket_levels::ChunkTickets::default();
        tickets.update(Some(ChunkTicketSources {
            players: vec![(0, 0)],
            view_distance: 10,
            simulation_distance: 2,
            ..ChunkTicketSources::default()
        }));
        let levels = tickets.levels();
        assert!(levels.entity_ticking(0, 0));
        assert!(levels.entity_ticking(2, 0));
        assert!(!levels.entity_ticking(3, 0));
    }

    #[test]
    fn forced_respawn_block_rule_matches_vanilla_safe_block_checks() {
        assert!(forced_respawn_block_is_allowed("minecraft:air", 0));
        assert!(!forced_respawn_block_is_allowed(
            "minecraft:stone",
            state_flags::SOLID
        ));
        assert!(!forced_respawn_block_is_allowed(
            "minecraft:water",
            state_flags::LIQUID
        ));
        for name in [
            "minecraft:white_banner",
            "minecraft:oak_wall_sign",
            "minecraft:stone_pressure_plate",
        ] {
            assert!(forced_respawn_block_is_allowed(name, state_flags::SOLID));
        }
        assert!(!forced_respawn_block_is_allowed("minecraft:oak_bed", 0));
        assert!(!forced_respawn_block_is_allowed(
            "minecraft:respawn_anchor",
            0
        ));
    }

    #[test]
    fn block_update_log_delivers_ordered_updates_from_each_cursor() {
        let mut log = BlockUpdateLog::default();
        log.append("minecraft:overworld".into(), [1, 2, 3], 4)
            .unwrap();
        log.append("minecraft:overworld".into(), [1, 2, 3], 0)
            .unwrap();

        let (all, latest) = log.since(0).unwrap();
        assert_eq!(latest, 2);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].sequence, 1);
        assert_eq!(all[0].state, 4);
        assert_eq!(all[1].sequence, 2);
        assert_eq!(all[1].state, 0);

        let (after_first, latest) = log.since(1).unwrap();
        assert_eq!(latest, 2);
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].pos, [1, 2, 3]);
    }

    #[test]
    fn player_pose_eye_height_drives_drop_and_orb_attraction_positions() {
        let mut player = PlayerSession::new([2.0, 64.0, -3.0], 0, 1);
        assert_eq!(
            player.experience_orb_attraction_position(),
            [2.0, 64.0 + f64::from(1.62_f32) / 2.0, -3.0]
        );
        assert_eq!(
            player.death_drop_position(),
            [2.0, 64.0 + f64::from(1.62_f32) - f64::from(0.3_f32), -3.0]
        );
        player.pose = PlayerPose::Crouching;
        player.input_flags = 0x20;
        assert_eq!(
            player.experience_orb_attraction_position(),
            [2.0, 64.0 + f64::from(1.27_f32) / 2.0, -3.0]
        );
        assert_eq!(
            player.death_drop_position(),
            [2.0, 64.0 + f64::from(1.27_f32) - f64::from(0.3_f32), -3.0]
        );
    }

    #[test]
    fn experience_orb_metadata_uses_vanilla_index_and_int_serializer() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let orb = ExperienceOrb {
            id: 2_000_001,
            uuid: 17,
            position: [1.0, 65.0, 1.0],
            velocity: [0.0; 3],
            value: 12,
            count: 1,
            age: 0,
            on_ground: false,
            following: None,
        };

        send_experience_orb_value(&mut writer, &orb).unwrap();

        assert_eq!(
            receive_clientbound(&mut client),
            play::Clientbound::SetEntityData(play::SetEntityData {
                id: orb.id,
                values: vec![(
                    entity_data::EXPERIENCE_ORB_VALUE,
                    entity_data::serializer::INT,
                    EntityDataValue::Int(12),
                )],
            })
        );
    }

    fn receive_clientbound(client: &mut Connection) -> play::Clientbound {
        let (id, payload) = client.recv().unwrap();
        play::Clientbound::decode(id, &payload).unwrap()
    }

    #[test]
    fn active_play_loop_returns_on_shared_shutdown_signal() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let (_sender, received) = mpsc::sync_channel(1);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 0, 1);
        let shutdown = AtomicBool::new(true);

        run_play_session(&mut writer, received, &mut player, None, Some(&shutdown)).unwrap();

        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::ContainerSetContent(_)
        ));
        drop(writer);
        assert!(client.recv().is_err());
    }

    fn test_world_root() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "borizon-play-world-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    fn runtime_with_resident(
        resident: ResidentDimension<'static>,
    ) -> (LocalWorldRuntime<'static>, std::path::PathBuf) {
        let root = test_world_root();
        let mut runtime = LocalWorldRuntime::open(&root, &[]).expect("open temporary world");
        runtime
            .add_dimension(resident)
            .expect("register temporary Overworld");
        (runtime, root)
    }

    fn world_block_state(
        world: &PreparedPlayWorld,
        pos: BlockPos,
    ) -> horizon_world::registry::BlockStateId {
        let runtime = world.runtime.lock().unwrap();
        runtime
            .dimension("minecraft:overworld")
            .unwrap()
            .resident()
            .level()
            .block_state(pos)
    }

    fn set_world_block_state(
        world: &PreparedPlayWorld,
        pos: BlockPos,
        state: horizon_world::registry::BlockStateId,
    ) -> Option<horizon_world::registry::BlockStateId> {
        let mut runtime = world.runtime.lock().unwrap();
        runtime
            .dimension_mut("minecraft:overworld")
            .unwrap()
            .resident_mut()
            .level_mut()
            .set_raw(pos, state)
    }

    fn packet_block_state(packet: &[u8], pos: BlockPos) -> i32 {
        let mut reader = horizon_protocol::buf::Reader::new(packet);
        let id = reader.varint().unwrap();
        let play::Clientbound::LevelChunkWithLight(decoded) =
            play::Clientbound::decode(id, reader.rest()).unwrap()
        else {
            panic!("expected LevelChunkWithLight packet");
        };
        let sections = decoded.chunk.sections(24, 16, 7).unwrap();
        let section_y = pos.y.div_euclid(16);
        let section_index = usize::try_from(section_y + 4).unwrap();
        let index = (pos.y.rem_euclid(16) as usize) << 8
            | (pos.z.rem_euclid(16) as usize) << 4
            | pos.x.rem_euclid(16) as usize;
        sections[section_index].states.get(index)
    }

    fn chunk_data_at(
        source: &horizon_world::chunk::ChunkData,
        position: ChunkPos,
    ) -> horizon_world::chunk::ChunkData {
        let mut nbt = source.clone().into_nbt();
        let horizon_world::nbt::Tag::Compound(root) = &mut nbt.tag else {
            panic!("ChunkData root must be a compound");
        };
        root.insert(
            horizon_world::nbt::JavaString::from("xPos"),
            horizon_world::nbt::Tag::Int(position.x),
        );
        root.insert(
            horizon_world::nbt::JavaString::from("zPos"),
            horizon_world::nbt::Tag::Int(position.z),
        );
        horizon_world::chunk::ChunkData::new(nbt).expect("clone valid Anvil chunk NBT")
    }

    #[test]
    fn delivered_chunks_are_reemitted_when_the_packet_cache_loses_them() {
        // Regression: the last player leaving pruned the packet cache to
        // empty while the pipeline kept the view marked delivered, so a
        // rejoin to the same view waited out the whole preparation timeout.
        let center = ChunkPos::new(-1, -1);
        let mut pipeline = ChunkPipeline::default();
        pipeline.set_view(&[center], 4);
        let data = horizon_world::chunk::ChunkData::new(horizon_world::nbt::NamedTag {
            name: "".into(),
            tag: Tag::compound([
                ("DataVersion", Tag::Int(horizon_world::DATA_VERSION)),
                ("xPos", Tag::Int(center.x)),
                ("zPos", Tag::Int(center.z)),
                ("sections", Tag::List(Vec::new())),
            ]),
        })
        .expect("create empty chunk fixture");
        pipeline.delivered.insert(center, (vec![1, 2, 3], data));
        pipeline.lit.insert(center);

        let cached = HashSet::from([center]);
        assert!(pipeline.missing_delivered(&cached).is_empty());

        let missing = pipeline.missing_delivered(&HashSet::new());
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, center);
        assert_eq!(missing[0].1.0, vec![1, 2, 3]);

        // Leaving the view entirely still forgets the retained payload.
        pipeline.set_view(&[ChunkPos::new(100, 100)], 4);
        assert!(pipeline.missing_delivered(&HashSet::new()).is_empty());
        assert!(pipeline.delivered.is_empty());
    }

    #[test]
    fn terrain_work_is_restricted_to_protos_the_frontier_still_needs() {
        // Regression: dropped protos of finished center chunks were
        // regenerated forever (center-first priority), consuming the whole
        // terrain budget and starving feature/light progress at view 10.
        let center = ChunkPos::new(0, 0);
        let mut pipeline = ChunkPipeline::default();
        pipeline.set_view(&[center], 4);
        let queue = ChunkRequestQueue::default();
        pipeline
            .schedule(&queue, 6, 4, 8)
            .expect("schedule frontier terrain");
        assert!(
            !pipeline.terrain_jobs.is_empty(),
            "an unfinished view must schedule terrain work"
        );
        assert!(
            pipeline
                .terrain_jobs
                .iter()
                .all(|position| pipeline.needed_protos().contains(position)),
            "terrain jobs must be needed protos"
        );

        // Finish every feature and light target, drop all protos (as
        // set_view retention does), and schedule again: no terrain work may
        // be created for chunks nobody can read any more.
        pipeline.features = pipeline.feature_targets.clone();
        pipeline.lit = pipeline.targets.clone();
        pipeline.protos.clear();
        pipeline.terrain_jobs.clear();
        let queue = ChunkRequestQueue::default();
        pipeline
            .schedule(&queue, 6, 4, 8)
            .expect("schedule finished view");
        assert!(
            pipeline.terrain_jobs.is_empty(),
            "finished chunks must not be regenerated: {:?}",
            pipeline.terrain_jobs
        );
    }

    #[test]
    fn stop_dig_matches_reference_seventy_percent_threshold() {
        assert!(!stop_dig_breaks(0.699_999));
        assert!(stop_dig_breaks(0.7));
        assert!(stop_dig_breaks(1.0));
    }
    #[test]
    fn creative_block_interaction_reach_matches_reference_default() {
        let eye = [0.5, 1.62, 0.5];
        let edge_block = [6, 1, 0];
        assert!(!player_mining::within_block_range(
            eye,
            block_action_reach(0),
            edge_block
        ));
        assert!(player_mining::within_block_range(
            eye,
            block_action_reach(1),
            edge_block
        ));
    }
    #[test]
    fn mining_progress_uses_server_ticks_not_client_tick_end_packets() {
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.end_tick();
        player.end_tick();
        assert_eq!(player.server_tick, 0);
        assert_eq!(dig_progress_at_tick(0.1, player.server_tick, 0), 0.1);
        assert_eq!(dig_progress_at_tick(0.1, 3, 0), 0.4);
    }
    #[test]
    fn block_action_ack_is_sent_for_start_stop_abort_but_not_direction_changes() {
        for action in [0, 2, 3] {
            let (server_pipe, client_pipe) = Pipe::pair();
            let (_, mut writer) = Connection::local(server_pipe).split();
            let mut client = Connection::local(client_pipe);
            let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
            process_player_action(
                &mut writer,
                &mut player,
                play::PlayerAction {
                    action,
                    pos: [0, 64, 0],
                    direction: 1,
                    sequence: 120 + action,
                },
                None,
            )
            .unwrap();
            let (id, payload) = client.recv().unwrap();
            assert_eq!(
                play::Clientbound::decode(id, &payload).unwrap(),
                play::Clientbound::BlockChangedAck(play::BlockChangedAck {
                    sequence: 120 + action,
                })
            );
        }

        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 1,
                pos: [0, 64, 0],
                direction: 1,
                sequence: 124,
            },
            None,
        )
        .unwrap();
        drop(writer);
        assert!(client.recv().is_err());
    }

    #[test]
    fn container_clicks_move_player_items_using_menu_state() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.inventory.insert_stack(&Stack::new(4, 5), 64);
        player.inventory.content_packet();
        let mut pending_keepalive = None;
        let mut last_keepalive = Instant::now();

        process_play_packet(
            &mut writer,
            play::Serverbound::ContainerClick(play::ContainerClick {
                container: 0,
                state: player.inventory.state_id(),
                slot: 9,
                button: 0,
                input: 0,
                changed: Vec::new(),
                carried: None,
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        let snapshot = receive_clientbound(&mut client);
        assert!(matches!(
            snapshot,
            play::Clientbound::ContainerSetContent(play::ContainerSetContent { items, carried: Some(stack), .. })
                if items[9].is_none() && stack == Stack::new(4, 5)
        ));

        process_play_packet(
            &mut writer,
            play::Serverbound::ContainerClick(play::ContainerClick {
                container: 0,
                state: player.inventory.state_id(),
                slot: 36,
                button: 1,
                input: 0,
                changed: Vec::new(),
                carried: None,
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent { items, carried: Some(stack), .. })
                if items[36].as_ref().is_some_and(|stack| stack.count == 1)
                    && stack.count == 4
        ));
    }

    #[test]
    fn offline_chat_is_echoed_without_ending_the_play_session() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.name = "BorizonTest".into();
        let mut pending_keepalive = None;
        let mut last_keepalive = Instant::now();

        process_play_packet(
            &mut writer,
            play::Serverbound::Chat(play::Chat {
                message: "hello".into(),
                timestamp: 0,
                salt: 0,
                signature: None,
                last_seen: play::LastSeenUpdate {
                    offset: 0,
                    acknowledged: [0; 3],
                    checksum: 0,
                },
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();

        assert_eq!(
            receive_clientbound(&mut client),
            play::Clientbound::SystemChat(play::SystemChat {
                content: horizon_world::nbt::Tag::String("<BorizonTest> hello".into()),
                overlay: false,
            })
        );
    }

    #[test]
    fn explosion_damage_falls_to_zero_at_twice_the_radius() {
        assert!(explosion_damage(3.0, 0.0) > 40.0);
        assert!(explosion_damage(3.0, 3.0) < explosion_damage(3.0, 0.0));
        assert_eq!(explosion_damage(3.0, 6.0), 0.0);
        assert_eq!(explosion_damage(3.0, 9.0), 0.0);
    }

    #[test]
    fn border_damage_starts_beyond_the_safe_zone() {
        let border = WorldBorderState {
            size: 100.0,
            ..WorldBorderState::default()
        };
        // Inside and inside the 5-block safe zone: no damage.
        assert_eq!(border_damage_amount(&border, [0.0, 64.0, 0.0]), None);
        assert_eq!(border_damage_amount(&border, [54.0, 64.0, 0.0]), None);
        // 1 block beyond the safe zone: floor(0.2) raised to the minimum 1.
        assert_eq!(border_damage_amount(&border, [56.0, 64.0, 0.0]), Some(1.0));
        // 25 blocks beyond: floor(25 * 0.2) = 5.
        assert_eq!(border_damage_amount(&border, [0.0, 64.0, -80.0]), Some(5.0));
        // Damage amount zero disables it entirely.
        let harmless = WorldBorderState {
            damage_per_block: 0.0,
            ..border
        };
        assert_eq!(border_damage_amount(&harmless, [500.0, 64.0, 0.0]), None);
    }

    #[test]
    fn mob_path_routes_around_a_wall_and_steps_up() {
        // Floor at y=63 everywhere; wall column x=2 (z -1..=1) two high.
        let solid = |cell: [i32; 3]| {
            cell[1] == 63 || (cell[0] == 2 && (-1..=1).contains(&cell[2]) && cell[1] <= 65)
        };
        let path = find_mob_path([0, 64, 0], [4, 64, 0], solid).expect("path around wall");
        assert_eq!(path.first(), Some(&[0, 64, 0]));
        assert_eq!(path.last(), Some(&[4, 64, 0]));
        assert!(
            path.iter()
                .all(|cell| !(cell[0] == 2 && cell[2].abs() <= 1))
        );
        // Sealed goal: no path, steering falls back to straight line.
        let sealed = |cell: [i32; 3]| cell[1] == 63 || cell[0] == 2;
        assert!(find_mob_path([0, 64, 0], [4, 64, 0], sealed).is_none());
        // One-block step up is allowed.
        let step = |cell: [i32; 3]| cell[1] == 63 || (cell[0] >= 2 && cell[1] == 64);
        let path = find_mob_path([0, 64, 0], [3, 65, 0], step).expect("step up path");
        assert_eq!(path.last(), Some(&[3, 65, 0]));
    }

    #[test]
    fn block_coords_support_relative_tilde() {
        assert_eq!(
            parse_block_coords(&["~", "~2", "~-3"], [10.5, 64.0, -4.2]),
            Some(vec![10, 66, -8])
        );
        assert_eq!(
            parse_block_coords(&["1", "2", "3", "~1", "~", "~"], [0.0, 70.0, 0.0]),
            Some(vec![1, 2, 3, 1, 70, 0])
        );
        assert!(parse_block_coords(&["x"], [0.0; 3]).is_none());
    }

    #[test]
    fn selector_parser_reads_base_and_arguments() {
        let selector = parse_selector("@e[type=zombie,limit=3,sort=nearest,distance=..16]")
            .expect("parse selector");
        assert_eq!(selector.base, 'e');
        assert_eq!(selector.type_filter.as_deref(), Some("minecraft:zombie"));
        assert_eq!(selector.limit, Some(3));
        assert_eq!(selector.sort, "nearest");
        assert_eq!(selector.distance_max, Some(16.0));
        assert_eq!(parse_selector("@p").unwrap().sort, "nearest");
        let extended =
            parse_selector("@a[gamemode=creative,team=red,distance=5..20,x=1,y=64,z=-2]")
                .expect("extended selector");
        assert_eq!(extended.gamemode_filter, Some(1));
        assert_eq!(extended.team_filter.as_deref(), Some("red"));
        assert_eq!(extended.distance_min, Some(5.0));
        assert_eq!(extended.distance_max, Some(20.0));
        assert_eq!(extended.center, [Some(1.0), Some(64.0), Some(-2.0)]);
        let negated = parse_selector("@e[type=!player]").expect("negated type");
        assert!(negated.type_negated);
        assert_eq!(negated.type_filter.as_deref(), Some("minecraft:player"));
        assert!(parse_selector("@x").is_none());
        assert!(parse_selector("@a[foo=bar]").is_none());
        assert!(parse_selector("Steve").is_none());
    }

    #[test]
    fn line_of_sight_blocked_by_wall_not_by_floor() {
        let wall = |cell: [i32; 3]| cell[1] == 63 || (cell[0] == 2 && cell[1] <= 66);
        assert!(!has_line_of_sight([0.5, 65.6, 0.5], [4.5, 65.6, 0.5], wall));
        assert!(has_line_of_sight([0.5, 65.6, 0.5], [1.5, 65.6, 0.5], wall));
        let floor_only = |cell: [i32; 3]| cell[1] == 63;
        assert!(has_line_of_sight(
            [0.5, 65.6, 0.5],
            [4.5, 65.6, 0.5],
            floor_only
        ));
    }

    #[test]
    fn monster_spawn_ground_needs_dark_solid_ground_with_headroom() {
        // Solid floor at y=63, open above, dark: spawns on the floor.
        assert_eq!(
            monster_spawn_ground_y(0, 0, 72, 48, |pos| pos.y == 63, |pos| pos.y > 63, |_| 0),
            Some(63)
        );
        // Bright feet level refuses the same column.
        assert_eq!(
            monster_spawn_ground_y(0, 0, 72, 48, |pos| pos.y == 63, |pos| pos.y > 63, |_| 15),
            None
        );
        // A ceiling one block above the floor refuses it too.
        assert_eq!(
            monster_spawn_ground_y(
                0,
                0,
                72,
                48,
                |pos| pos.y == 63 || pos.y == 65,
                |pos| pos.y == 64,
                |_| 0
            ),
            None
        );
    }

    #[test]
    fn chat_commands_answer_without_ending_the_play_session() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.name = "BorizonTest".into();
        let mut pending_keepalive = None;
        let mut last_keepalive = Instant::now();

        for (command, expected) in [
            (
                "help",
                "Available commands: /help, /list, /time, /seed, /difficulty, /gamerule, /summon, /gamemode, /tp, /kill, /give, /clear, /xp, /effect, /enchant, /setblock, /fill, /clone, /msg, /say, /me, /spawnpoint, /setworldspawn, /worldborder, /attribute, /data, /locate, /scoreboard, /team, /item, /loot, /execute, /title, /kick",
            ),
            (
                "gamerule advance_time",
                "Gamerule advance_time is currently set to: true",
            ),
            (
                "gamerule advance_time false",
                "You do not have permission to use this command",
            ),
            (
                "gamerule nao_existe",
                "Unknown or incomplete command: /gamerule",
            ),
            ("seed", "Seed: [0]"),
            ("difficulty", "The difficulty is Normal"),
            (
                "difficulty hard",
                "You do not have permission to use this command",
            ),
            ("time query daytime", "The time is 0"),
            ("time query day", "The day is 0"),
            (
                "time set day",
                "You do not have permission to use this command",
            ),
            (
                "summon zombie",
                "You do not have permission to use this command",
            ),
            (
                "gamerule mob_drops false",
                "You do not have permission to use this command",
            ),
            (
                "list",
                "There are 1 of a max of 1 players online: BorizonTest",
            ),
            (
                "gamemode creative",
                "You do not have permission to use this command",
            ),
            (
                "tp 0 64 0",
                "You do not have permission to use this command",
            ),
            ("kill", "You do not have permission to use this command"),
        ] {
            process_play_packet(
                &mut writer,
                play::Serverbound::ChatCommand(play::ChatCommand {
                    command: command.into(),
                }),
                &mut player,
                &mut pending_keepalive,
                &mut last_keepalive,
                None,
            )
            .unwrap();
            assert_eq!(
                receive_clientbound(&mut client),
                play::Clientbound::SystemChat(play::SystemChat {
                    content: horizon_world::nbt::Tag::String(expected.into()),
                    overlay: false,
                })
            );
        }
    }

    #[test]
    fn ordinary_empty_hand_play_packets_are_processed_without_dropping_session() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        player.loaded = true;
        player.awaiting_teleport = None;
        let mut pending_keepalive = None;
        let mut last_keepalive = Instant::now();

        process_play_packet(
            &mut writer,
            play::Serverbound::PlayerInput(play::PlayerInput { flags: 0x51 }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        process_play_packet(
            &mut writer,
            play::Serverbound::PlayerCommand(play::PlayerCommand {
                id: 9,
                action: 1,
                data: 0,
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        process_play_packet(
            &mut writer,
            play::Serverbound::SetCarriedItem(play::SetCarriedItem { slot: 4 }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        assert_eq!(player.input_flags, 0x51);
        assert!(player.sprinting);
        assert_eq!(player.selected_slot, 4);

        process_play_packet(
            &mut writer,
            play::Serverbound::UseItemOn(play::UseItemOn {
                hand: 0,
                pos: [0, 64, 0],
                face: 1,
                cursor: [0.5, 0.5, 0.5],
                inside: true,
                world_border: true,
                sequence: 70,
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        process_play_packet(
            &mut writer,
            play::Serverbound::UseItem(play::UseItem {
                hand: 0,
                sequence: 71,
                yaw: 0.0,
                pitch: 0.0,
            }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        for sequence in [70, 71] {
            assert_eq!(
                receive_clientbound(&mut client),
                play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence })
            );
        }
        assert_eq!(
            receive_clientbound(&mut client),
            play::Clientbound::SetEntityData(play::SetEntityData {
                id: 9,
                values: vec![(8, entity_data::serializer::BYTE, EntityDataValue::Byte(0))],
            })
        );

        process_play_packet(
            &mut writer,
            play::Serverbound::SetCarriedItem(play::SetCarriedItem { slot: 9 }),
            &mut player,
            &mut pending_keepalive,
            &mut last_keepalive,
            None,
        )
        .unwrap();
        assert_eq!(
            receive_clientbound(&mut client),
            play::Clientbound::SetHeldSlot(play::SetHeldSlot { slot: 4 })
        );
    }

    #[test]
    fn play_entity_chunk_save_precedes_park_and_retries_after_io_failure() {
        use horizon_protocol::registry::{Builtin, Dynamic};

        let registry_tag = Tag::compound([
            ("DataVersion", Tag::Int(horizon_world::DATA_VERSION)),
            (
                "states",
                Tag::List(vec![Tag::String("minecraft:air".into())]),
            ),
            ("defaults", Tag::compound([("minecraft:air", Tag::Int(0))])),
        ]);
        let registry = Box::leak(Box::new(
            horizon_world::registry::BlockRegistry::from_nbt(&registry_tag)
                .expect("build minimal server-safe air registry"),
        ));
        let resident = ResidentDimension::new(
            "minecraft:overworld",
            ResidentLevel::new(registry, -64, 384, 0).expect("create test resident level"),
            Ticks::new(0),
        );
        let (mut runtime, world_root) = runtime_with_resident(resident);
        let chunk = ChunkPos::new(0, 0);
        let block_chunk = horizon_world::chunk::ChunkData::new(horizon_world::nbt::NamedTag {
            name: "".into(),
            tag: Tag::compound([
                ("DataVersion", Tag::Int(horizon_world::DATA_VERSION)),
                ("xPos", Tag::Int(chunk.x)),
                ("zPos", Tag::Int(chunk.z)),
                ("sections", Tag::List(Vec::new())),
            ]),
        })
        .expect("create empty block-chunk fixture");
        {
            let dimension = runtime
                .dimension_mut("minecraft:overworld")
                .expect("test Overworld is registered");
            assert!(
                dimension
                    .insert_generated_chunk(block_chunk, 0, |_| None, |_| None)
                    .expect("insert clean test chunk")
            );
            let revision = dimension
                .resident_mut()
                .chunk_save_revision(chunk)
                .expect("capture test chunk revision");
            assert!(
                dimension
                    .resident_mut()
                    .mark_chunk_snapshot_saved(chunk, &revision)
            );
            dimension
                .resident_mut()
                .update_chunk_tickets(Some(ChunkTicketSources::default()));
        }

        let ids = EntityIdAllocator::default();
        let items = ItemEntityStore::with_allocator(ids.clone());
        let orbs = ExperienceOrbStore::with_allocator(ids);
        let item_uuid = 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef_u128;
        items
            .restore(
                Stack::new(1, 3),
                [2.5, 64.0, 2.5],
                [0.0, 0.1, 0.0],
                item_uuid,
                -12,
                -1,
                true,
            )
            .expect("insert test item entity");
        let uuid = 0xfeed_cafe_u128;
        orbs.restore(
            uuid,
            [1.5, 64.0, 1.5],
            [0.25, 0.0, -0.125],
            13,
            2,
            -25,
            true,
        )
        .expect("insert test XP orb");
        let mut builtin = Builtin::default();
        builtin.registries.insert(
            "minecraft:item".into(),
            horizon_protocol::registry::Ids::from_names(vec![
                "minecraft:air".into(),
                "minecraft:stone".into(),
            ]),
        );
        let dynamic = Dynamic::default();
        let saved_item_nbt = horizon_protocol::item::SavedNbtContext::new(&builtin, &dynamic);
        let loaded = Mutex::new(HashSet::from([chunk]));
        let dirty = Mutex::new(HashSet::new());
        let opaque_uuid = 0x9988_7766_5544_3322_1100_aabb_ccdd_eeff_u128;
        let opaque_entity = Tag::compound([
            ("id", Tag::String("minecraft:zombie".into())),
            (
                "UUID",
                Tag::IntArray(
                    opaque_uuid
                        .to_be_bytes()
                        .chunks_exact(4)
                        .map(|word| i32::from_be_bytes(word.try_into().unwrap()))
                        .collect(),
                ),
            ),
            ("CustomName", Tag::String("opaque fixture".into())),
            ("FixturePayload", Tag::Int(42)),
        ]);
        let invalid_item_uuid = 0x8877_6655_4433_2211_0099_aabb_ccdd_eeff_u128;
        let invalid_empty_item = Tag::compound([
            ("id", Tag::String("minecraft:item".into())),
            (
                "UUID",
                Tag::IntArray(
                    invalid_item_uuid
                        .to_be_bytes()
                        .chunks_exact(4)
                        .map(|word| i32::from_be_bytes(word.try_into().unwrap()))
                        .collect(),
                ),
            ),
            (
                "Pos",
                Tag::List([2.5f64, 64.0, 2.5].map(|v| Tag::Double(v.to_bits())).into()),
            ),
            (
                "Motion",
                Tag::List([0.0f64; 3].map(|v| Tag::Double(v.to_bits())).into()),
            ),
            (
                "Item",
                Tag::compound([
                    ("id", Tag::String("minecraft:stone".into())),
                    ("Count", Tag::Byte(0)),
                ]),
            ),
        ]);
        let preserved = Mutex::new(HashMap::from([(
            chunk,
            vec![opaque_entity.clone(), invalid_empty_item.clone()],
        )]));
        let raw = Mutex::new(HashMap::from([
            (item_uuid, Tag::compound([("FixtureItem", Tag::Int(7))])),
            (
                uuid,
                Tag::compound([("FixtureOrb", Tag::String("preserve".into()))]),
            ),
        ]));
        let mobs = MobEntityStore::default();
        let stores = PlayEntityChunkStores {
            saved_item_nbt: &saved_item_nbt,
            item_entities: &items,
            experience_orbs: &orbs,
            mob_entities: &mobs,
            loaded_entity_chunks: &loaded,
            entity_chunks_to_save: &dirty,
            preserved_entities: &preserved,
            raw_entity_tags: &raw,
        };
        let runtime = Mutex::new(runtime);
        let player_chunks = Mutex::new(HashMap::from([(1, chunk)]));
        reconcile_player_chunks_from_runtime(
            &runtime,
            &player_chunks,
            &stores,
            0,
            0,
            |_| None,
            |_| None,
        )
        .expect("install the minimal player's initial chunk ticket");

        let blocked_region = world_root.join("entities/r.0.0.mca");
        std::fs::create_dir_all(&blocked_region).expect("create deterministic region-path blocker");
        player_chunks
            .lock()
            .unwrap()
            .insert(1, ChunkPos::new(40, 0));

        let failed = reconcile_player_chunks_from_runtime(
            &runtime,
            &player_chunks,
            &stores,
            0,
            0,
            |_| None,
            |_| None,
        );
        assert!(failed.is_err(), "filesystem failure should be surfaced");
        assert_eq!(
            orbs.all().len(),
            1,
            "failed save must retain the runtime XP orb"
        );
        assert_eq!(
            items.all().len(),
            1,
            "failed save must retain the runtime item entity"
        );
        assert_eq!(
            preserved.lock().unwrap().get(&chunk),
            Some(&vec![opaque_entity.clone(), invalid_empty_item.clone()]),
            "failed save must retain opaque entity NBT for retry"
        );
        let retained_raw = raw.lock().unwrap();
        assert_eq!(
            retained_raw
                .get(&item_uuid)
                .and_then(|tag| tag.get("FixtureItem")),
            Some(&Tag::Int(7)),
            "failed save must retain the item raw-tag cache for retry"
        );
        assert_eq!(
            retained_raw
                .get(&uuid)
                .and_then(|tag| tag.get("FixtureOrb")),
            Some(&Tag::String("preserve".into())),
            "failed save must retain the orb raw-tag cache for retry"
        );
        drop(retained_raw);
        assert!(
            !runtime
                .lock()
                .unwrap()
                .dimension("minecraft:overworld")
                .expect("test Overworld is registered")
                .is_chunk_parked(chunk)
        );

        std::fs::remove_dir_all(&blocked_region).expect("remove region-path blocker");
        reconcile_player_chunks_from_runtime(
            &runtime,
            &player_chunks,
            &stores,
            0,
            0,
            |_| None,
            |_| None,
        )
        .expect("persist retiring entity chunk before retrying ticket reconciliation");
        assert!(
            runtime
                .lock()
                .unwrap()
                .dimension("minecraft:overworld")
                .expect("test Overworld is registered")
                .is_chunk_parked(chunk)
        );
        assert!(
            orbs.all().is_empty(),
            "XP orb store unload follows confirmed park"
        );
        assert!(
            items.all().is_empty(),
            "item entity store unload follows confirmed park"
        );
        assert!(!loaded.lock().unwrap().contains(&chunk));
        assert!(
            !preserved.lock().unwrap().contains_key(&chunk),
            "opaque entity memory is cleared only after confirmed park"
        );
        assert!(
            raw.lock().unwrap().is_empty(),
            "raw modeled-entity tags are cleared only after confirmed park"
        );
        runtime
            .lock()
            .unwrap()
            .dimension("minecraft:overworld")
            .expect("test Overworld is registered")
            .sync_regions()
            .expect("flush entity-region bytes before closing the runtime");
        drop(runtime);

        let mut reopened = LocalWorldRuntime::open(&world_root, &[])
            .expect("reopen the local world runtime after ticket-driven park");
        assert!(
            reopened
                .add_dimension(ResidentDimension::new(
                    "minecraft:overworld",
                    ResidentLevel::new(registry, -64, 384, 0)
                        .expect("create reopened test resident level"),
                    Ticks::new(0),
                ))
                .expect("register reopened test Overworld")
        );
        let mut runtime = reopened;
        let saved = runtime
            .dimension_mut("minecraft:overworld")
            .expect("reopened test Overworld is registered")
            .load_entity_chunk(chunk, Limits::saved())
            .expect("read EntityStorage record after close and reopen")
            .expect("saved entity record survives runtime reopen");
        assert_eq!(saved.len(), 4);
        assert!(
            saved.contains(&opaque_entity),
            "unsupported mob NBT stays opaque"
        );
        assert!(
            saved.contains(&invalid_empty_item),
            "invalid supported entity NBT stays opaque instead of being dropped"
        );
        assert_eq!(
            saved
                .iter()
                .filter(|tag| entity_persistence::decode(tag, &saved_item_nbt).is_some())
                .count(),
            2,
            "the reopened record contains both supported entity types"
        );
        load_runtime_entity_chunk(&mut runtime, &stores, chunk)
            .expect("restore persisted item and XP orb into the PLAY stores after reopen");
        let restored_item = items.all();
        assert_eq!(restored_item.len(), 1);
        assert_eq!(restored_item[0].uuid, item_uuid);
        assert_eq!(restored_item[0].stack, Stack::new(1, 3));
        assert_eq!(restored_item[0].position, [2.5, 64.0, 2.5]);
        assert_eq!(restored_item[0].velocity, [0.0, 0.1, 0.0]);
        assert_eq!(restored_item[0].age, -12);
        assert_eq!(restored_item[0].pickup_delay, -1);
        assert!(restored_item[0].on_ground);
        let restored_orbs = orbs.all();
        assert_eq!(restored_orbs.len(), 1);
        assert_eq!(restored_orbs[0].uuid, uuid);
        assert_eq!(restored_orbs[0].position, [1.5, 64.0, 1.5]);
        assert_eq!(restored_orbs[0].velocity, [0.25, 0.0, -0.125]);
        assert_eq!(restored_orbs[0].value, 13);
        assert_eq!(restored_orbs[0].count, 2);
        assert_eq!(restored_orbs[0].age, 0);
        assert!(restored_orbs[0].on_ground);
        let raw_tags = raw.lock().unwrap();
        assert_eq!(
            raw_tags
                .get(&item_uuid)
                .and_then(|tag| tag.get("FixtureItem")),
            Some(&Tag::Int(7)),
            "item's opaque NBT returns from EntityStorage"
        );
        assert_eq!(
            raw_tags.get(&uuid).and_then(|tag| tag.get("FixtureOrb")),
            Some(&Tag::String("preserve".into())),
            "orb's opaque NBT returns from EntityStorage"
        );
        drop(raw_tags);
        assert_eq!(
            preserved.lock().unwrap().get(&chunk),
            Some(&vec![opaque_entity.clone(), invalid_empty_item.clone()]),
            "unsupported and invalid entity NBT are preserved when the chunk is restored"
        );
        load_runtime_entity_chunk(&mut runtime, &stores, chunk)
            .expect("a second load of the reopened entity chunk is idempotent");
        assert_eq!(
            items.all().len(),
            1,
            "item UUID must not duplicate on reopen"
        );
        assert_eq!(orbs.all().len(), 1, "orb UUID must not duplicate on reopen");
        assert_eq!(
            preserved.lock().unwrap().get(&chunk),
            Some(&vec![opaque_entity.clone(), invalid_empty_item.clone()]),
            "repeated load does not duplicate the opaque entity"
        );

        assert!(items.remove(restored_item[0].id));
        assert_eq!(
            orbs.take_one_for_player([1.5, 64.0, 1.5]).unwrap().value,
            13,
            "a merged orb awards one orb's value per pickup"
        );
        assert_eq!(orbs.all().len(), 1);
        assert_eq!(orbs.all()[0].uuid, uuid);
        assert_eq!(orbs.all()[0].count, 1);
        save_runtime_entity_chunks_for(&mut runtime, &stores, None)
            .expect("save the remaining count after the first orb pickup");
        let partially_consumed = runtime
            .dimension_mut("minecraft:overworld")
            .expect("test Overworld remains registered")
            .load_entity_chunk(chunk, Limits::saved())
            .expect("read partially consumed orb record")
            .expect("remaining XP orb is still persisted");
        let saved_orb = partially_consumed
            .iter()
            .find(|tag| entity_persistence::decode(tag, &saved_item_nbt).is_some_and(|entity| {
                matches!(entity, RestoredEntity::ExperienceOrb { uuid: saved_uuid, count: 1, .. } if saved_uuid == uuid)
            }))
            .expect("remaining orb keeps UUID and Count=1 in NBT");
        assert_eq!(saved_orb.get("Count"), Some(&Tag::Int(1)));
        assert_eq!(
            orbs.take_one_for_player([1.5, 64.0, 1.5]).unwrap().value,
            13,
            "the final unit awards its own value"
        );
        assert!(orbs.all().is_empty());
        save_runtime_entity_chunks_for(&mut runtime, &stores, None)
            .expect("save entity removals after item/orb pickup");
        runtime
            .dimension_mut("minecraft:overworld")
            .expect("test Overworld remains registered")
            .sync_regions()
            .expect("flush entity removals before the next runtime reopen");
        drop(runtime);

        let mut reopened = LocalWorldRuntime::open(&world_root, &[])
            .expect("reopen after persisting collected item and XP orb");
        assert!(
            reopened
                .add_dimension(ResidentDimension::new(
                    "minecraft:overworld",
                    ResidentLevel::new(registry, -64, 384, 0)
                        .expect("create post-pickup test resident level"),
                    Ticks::new(0),
                ))
                .expect("register post-pickup test Overworld")
        );
        let remaining = reopened
            .dimension_mut("minecraft:overworld")
            .expect("post-pickup Overworld is registered")
            .load_entity_chunk(chunk, Limits::saved())
            .expect("read entity chunk after post-pickup reopen")
            .expect("opaque records remain after supported entities are collected");
        assert_eq!(remaining.len(), 2);
        assert!(remaining.contains(&opaque_entity));
        assert!(remaining.contains(&invalid_empty_item));
        assert!(
            remaining
                .iter()
                .all(|tag| entity_persistence::decode(tag, &saved_item_nbt).is_none())
        );
        load_runtime_entity_chunk(&mut reopened, &stores, chunk)
            .expect("restore only opaque records after the post-pickup reopen");
        assert!(items.all().is_empty(), "collected item does not respawn");
        assert!(orbs.all().is_empty(), "collected XP orb does not respawn");
        drop(reopened);
        std::fs::remove_dir_all(world_root).expect("remove temporary test world");
    }

    #[test]
    fn official_resources_build_complete_play_spawn_view() {
        let Some(resources_path) = std::env::var_os("BORIZON_SERVER_RESOURCES") else {
            eprintln!(
                "skipped: set BORIZON_SERVER_RESOURCES to run the official 26.3 PLAY bootstrap test"
            );
            return;
        };
        let resources = Arc::new(
            crate::resources::load(std::path::Path::new(&resources_path))
                .expect("load official 26.3 server resources"),
        );
        assert!(resources.mending_enchantment_id.is_some());
        assert!(resources.loot.max_damage("minecraft:diamond_pickaxe") > 0);
        let root = test_world_root();
        let world = PreparedPlayWorld::build(resources.clone(), 0, &root)
            .expect("build the complete official-resource PLAY world");
        let center = chunk_center(world.spawn);
        let expected = chunks_in_view(center);
        let target = {
            let runtime = world.runtime.lock().unwrap();
            let resident = runtime.dimension("minecraft:overworld").unwrap().resident();
            let air = resources.registry.default_state("minecraft:air").unwrap();
            let mut found = None;
            for y in -64..320 {
                let pos = BlockPos::new(center.x * 16 + 8, y, center.z * 16 + 8);
                let state = resident.level().block_state(pos);
                if state != air {
                    found = Some(pos);
                    break;
                }
            }
            found.expect("generated center column contains a non-air block")
        };
        {
            let cache = world.chunk_packet_cache.lock().unwrap();
            assert_eq!(world.chunk_packets.len(), CHUNK_COUNT);
            assert_eq!(cache.len(), CHUNK_COUNT);
            assert_eq!(cache.keys().copied().collect::<HashSet<_>>(), expected);
            assert!(cache.values().all(|packet| !packet.is_empty()));
        }
        {
            let runtime = world.runtime.lock().unwrap();
            let resident = runtime.dimension("minecraft:overworld").unwrap().resident();
            assert_eq!(resident.level().loaded_chunks().len(), CHUNK_COUNT);
            assert!(expected.iter().all(|chunk| {
                resident
                    .level()
                    .is_loaded(BlockPos::new(chunk.x * 16, 0, chunk.z * 16))
            }));
        }

        let air = resources.registry.default_state("minecraft:air").unwrap();
        {
            let mut runtime = world.runtime.lock().unwrap();
            runtime
                .dimension_mut("minecraft:overworld")
                .unwrap()
                .resident_mut()
                .level_mut()
                .set_raw(target, air)
                .expect("target belongs to a loaded generated chunk");
            save_runtime_dirty_chunks(&mut runtime, &resources).expect("save changed block state");
        }
        world
            .chunk_packet_cache
            .lock()
            .unwrap()
            .remove(&target.chunk());
        world
            .prepare_chunk(target.chunk())
            .expect("rebuild a missing packet snapshot for a resident chunk");
        let rebuilt = world
            .chunk_packet_cache
            .lock()
            .unwrap()
            .get(&target.chunk())
            .unwrap()
            .clone();
        assert_eq!(
            packet_block_state(&rebuilt, target),
            i32::try_from(air.0).unwrap()
        );
        drop(world);

        let reopened = PreparedPlayWorld::build(resources, 0, &root)
            .expect("reopen PLAY world from Anvil chunk data");
        let runtime = reopened.runtime.lock().unwrap();
        let resident = runtime.dimension("minecraft:overworld").unwrap().resident();
        assert_eq!(resident.level().block_state(target), air);
        let chunk = reopened
            .chunk_packet_cache
            .lock()
            .unwrap()
            .get(&target.chunk())
            .unwrap()
            .clone();
        assert_eq!(
            packet_block_state(&chunk, target),
            i32::try_from(air.0).unwrap()
        );
        drop(runtime);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn official_server_resources_drive_play_mining_and_contextual_movement() {
        let Some(resources_path) = std::env::var_os("BORIZON_SERVER_RESOURCES") else {
            eprintln!(
                "skipped: set BORIZON_SERVER_RESOURCES to run the official 26.3 server-resource smoke test"
            );
            return;
        };
        let resources = Arc::new(
            crate::resources::load(std::path::Path::new(&resources_path))
                .expect("load official 26.3 server resources"),
        );
        let air = resources
            .registry
            .default_state("minecraft:air")
            .expect("vanilla air state");
        let stone = resources
            .registry
            .default_state("minecraft:stone")
            .expect("vanilla stone state");
        let target = BlockPos::new(0, 64, 0);
        let spawn = [0.5, 65.0, 0.5];
        let resident = ResidentDimension::new(
            "minecraft:overworld",
            ResidentLevel::new(resources.registry, -64, 384, 0).expect("create resident level"),
            Ticks::new(0),
        );
        let mut generator_worker = OverworldGenerator::new(resources.worldgen.clone(), 0)
            .expect("create official Overworld generator")
            .worker();
        let proto = generator_worker
            .generate_proto(ChunkPos::new(0, 0))
            .expect("generate fixture chunk NBT");
        let mut data = generated_chunk_data(&proto, &resources, None, false)
            .expect("encode fixture chunk NBT");
        let air_tag = horizon_world::nbt::Tag::compound([(
            "id",
            horizon_world::nbt::Tag::String(horizon_world::nbt::JavaString::from("minecraft:air")),
        )]);
        let air_palette = horizon_world::chunk::PalettedContainer::uniform(
            air_tag,
            horizon_protocol::chunk::BLOCKS,
            4,
        )
        .unwrap()
        .to_nbt();
        data.set_section_block_states((-4..20).map(|section_y| (section_y, air_palette.clone())))
            .expect("make fixture section block palettes uniformly air");
        let (mut runtime, world_root) = runtime_with_resident(resident);
        let dimension = runtime.dimension_mut("minecraft:overworld").unwrap();
        for z in -1..=1 {
            for x in -1..=2 {
                let position = ChunkPos::new(x, z);
                dimension
                    .insert_generated_chunk(
                        chunk_data_at(&data, position),
                        0,
                        |name| resolve_block_tick(&resources, name),
                        resolve_fluid_tick,
                    )
                    .expect("load persistable movement fixture chunk");
            }
        }
        {
            let resident = runtime
                .dimension_mut("minecraft:overworld")
                .unwrap()
                .resident_mut();
            assert_eq!(resident.level_mut().set_raw(target, stone), Some(air));
            let wall = BlockPos::new(1, 65, 0);
            assert_eq!(resident.level_mut().set_raw(wall, stone), Some(air));
        }
        let entity_ids = EntityIdAllocator::default();
        let mut world = PreparedPlayWorld {
            world_root: world_root.clone(),
            world_seed: 0,
            resources,
            dimension_type: 0,
            spawn,
            chunk_packets: Vec::new(),
            chunk_packet_cache: Mutex::new(HashMap::new()),
            chunk_generation: None,
            view_distance: DEFAULT_VIEW_DISTANCE,
            simulation_distance: DEFAULT_SIMULATION_DISTANCE,
            game_mode: AtomicI32::new(0),
            difficulty: AtomicI32::new(1),
            max_players: 20,
            hardcore: false,
            runtime: Mutex::new(runtime),
            player_chunks: Mutex::new(HashMap::new()),
            block_updates: Mutex::new(BlockUpdateLog::default()),
            level_events: Mutex::new(LevelEventLog::default()),
            entity_ids: entity_ids.clone(),
            item_entities: ItemEntityStore::with_allocator(entity_ids.clone()),
            experience_orbs: ExperienceOrbStore::with_allocator(entity_ids.clone()),
            mob_entities: MobEntityStore::with_allocator(entity_ids.clone()),
            projectile_entities: ProjectileEntityStore::with_allocator(entity_ids),
            loaded_entity_chunks: Mutex::new(HashSet::new()),
            entity_chunks_to_save: Mutex::new(HashSet::new()),
            preserved_entities: Mutex::new(HashMap::new()),
            raw_entity_tags: Mutex::new(HashMap::new()),
            experience_orb_targets: Mutex::new(HashMap::new()),
            loot_random: Mutex::new(LegacyRandom::new(0)),
            random_sequences: Mutex::new(
                horizon_world::random_sequences::RandomSequences::default(),
            ),
            player_broadcast: PlayerBroadcast::default(),
            ops: Mutex::new(Vec::new()),
            weather: Mutex::new(horizon_world::weather::Weather::default()),
            whitelist_enabled: AtomicBool::new(false),
            world_border: Mutex::new(WorldBorderState::default()),
            world_spawn_override: Mutex::new(None),
            scoreboard_objectives: Mutex::new(std::collections::HashMap::new()),
            scoreboard_scores: Mutex::new(std::collections::HashMap::new()),
            scoreboard_display: Mutex::new(std::collections::HashMap::new()),
            teams: Mutex::new(std::collections::HashMap::new()),
            bossbars: Mutex::new(std::collections::HashMap::new()),
            forced_chunks: Mutex::new(HashSet::new()),
        };
        PlayServer::tick_shared_world(&world, false)
            .expect("advance global and daylight clocks once through the server owner");
        let (updates, _) = world
            .block_updates_since(0)
            .expect("initial resident block changes are published");
        assert!(updates.iter().any(|update| update.pos == [0, 64, 0]));
        {
            let runtime = world.runtime.lock().unwrap();
            let dimension = runtime.dimension("minecraft:overworld").unwrap();
            assert_eq!(runtime.game_time(), 1);
            assert_eq!(dimension.day_time(), 1);
        }

        // A Java client uses UseItemOn for an empty-hand door interaction.
        // Exercise the real behaviour table through the PLAY packet path and
        // verify the resulting state reaches the session's block-update stream.
        let door_pos = BlockPos::new(0, 65, 1);
        let door = world
            .resources
            .registry
            .default_state("minecraft:oak_door")
            .expect("vanilla oak-door state");
        {
            let mut runtime = world.runtime.lock().unwrap();
            let resident = runtime
                .dimension_mut("minecraft:overworld")
                .unwrap()
                .resident_mut();
            assert_eq!(
                resident.level_mut().set_raw(BlockPos::new(0, 64, 1), stone),
                Some(air)
            );
            assert_eq!(resident.level_mut().set_raw(door_pos, door), Some(air));
        }
        let fixture_changes = world.runtime.lock().unwrap().take_block_changes();
        world
            .publish_block_changes(fixture_changes)
            .expect("publish test door fixture state");
        let (interaction_server_pipe, interaction_client_pipe) = Pipe::pair();
        let (_, mut interaction_writer) = Connection::local(interaction_server_pipe).split();
        let mut interaction_client = Connection::local(interaction_client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        interaction_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut interactor = PlayerSession::new(spawn, 4, 12);
        interactor.loaded = true;
        interactor.awaiting_teleport = None;
        interactor.sent_chunks.insert(ChunkPos::new(0, 0));
        interactor.world_update_cursor = world.latest_block_update();
        interactor.level_event_cursor = world.latest_level_event_sequence();
        process_use_item_on(
            &mut interaction_writer,
            &mut interactor,
            play::UseItemOn {
                hand: 0,
                pos: [door_pos.x, door_pos.y, door_pos.z],
                face: 1,
                cursor: [0.5, 0.5, 0.5],
                inside: false,
                world_border: false,
                sequence: 42,
            },
            Some(&world),
        )
        .expect("process an empty-hand door interaction");
        let (ack_id, ack_payload) = interaction_client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(ack_id, &ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 42 })
        );
        send_pending_block_updates(&mut interaction_writer, &mut interactor, &world)
            .expect("publish the changed door state to its viewer");
        let (update_id, update_payload) = interaction_client.recv().unwrap();
        let opened_door = match play::Clientbound::decode(update_id, &update_payload).unwrap() {
            play::Clientbound::BlockUpdate(update) => update,
            packet => panic!("expected the door block update, got {packet:?}"),
        };
        assert_eq!(opened_door.pos, [door_pos.x, door_pos.y, door_pos.z]);
        assert_ne!(opened_door.state, i32::try_from(door.0).unwrap());
        let (sound_id, sound_payload) = interaction_client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(sound_id, &sound_payload).unwrap(),
            play::Clientbound::Sound(play::Sound {
                sound: (-1, Some((ref sound, None))),
                source: 4,
                ..
            }) if sound == "minecraft:block.wooden_door.open"
        ));

        PlayServer::tick_shared_world(&world, true)
            .expect("autosave chunks and SavedData through the server owner");
        let (movement_server_pipe, movement_client_pipe) = Pipe::pair();
        let (_, mut movement_writer) = Connection::local(movement_server_pipe).split();
        let mut movement_client = Connection::local(movement_client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        movement_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut mover = PlayerSession::new(spawn, 1, 9);
        mover.loaded = true;
        mover.awaiting_teleport = None;
        update_player_movement(
            &mut movement_writer,
            &mut mover,
            Some([2.5, 65.0, 0.5]),
            None,
            0,
            Some(&world),
        )
        .expect("process real PLAY movement packet against official stone shape");
        assert!(
            (0.69..=0.71).contains(&mover.position[0]),
            "player body must stop at the face of the stone wall: {:?}",
            mover.position
        );
        assert!(mover.awaiting_teleport.is_some());
        let (correction_id, correction_payload) = movement_client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(correction_id, &correction_payload).unwrap(),
            play::Clientbound::PlayerPosition(play::PlayerPosition { position, .. })
                if (0.69..=0.71).contains(&position[0])
        ));
        assert!(
            world
                .resolve_player_move(
                    9,
                    [47.5, 65.0, 0.5],
                    [48.5, 65.0, 0.5],
                    0.0,
                    false,
                    1.8,
                    false,
                    false,
                )
                .is_err(),
            "the collision resolver must still fail closed before the streaming owner loads a chunk"
        );

        let mut streamer = PlayerSession::new([31.5, 65.0, 0.5], 2, 10);
        streamer.loaded = true;
        streamer.awaiting_teleport = None;
        update_player_movement(
            &mut movement_writer,
            &mut streamer,
            Some([32.5, 65.0, 0.5]),
            None,
            0,
            Some(&world),
        )
        .expect("accept movement into the next chunk view");
        assert_eq!(streamer.position, [32.5, 65.0, 0.5]);
        // Movement only moves the view center and queues the new column;
        // chunk packets are sent by the session tick's streaming step, as in
        // vanilla, not synchronously from the movement packet.
        let (id, payload) = movement_client.recv().unwrap();
        match play::Clientbound::decode(id, &payload).unwrap() {
            play::Clientbound::SetChunkCacheCenter(center) => {
                assert_eq!((center.x, center.z), (2, 0));
            }
            packet => panic!("expected the chunk view center update, got {packet:?}"),
        }
        assert_eq!(streamer.chunk_center, ChunkPos::new(2, 0));
        for z in -1..=1 {
            assert!(
                streamer.chunk_queue.contains(&ChunkPos::new(3, z)),
                "crossing into chunk x=2 must queue the x=3 column"
            );
        }
        // Drive one streaming tick with the new column's packets cached (the
        // generation pipeline that fills the cache is covered by the spawn
        // view test and the protocol probe).
        streamer
            .chunk_queue
            .retain(|chunk| chunk.x == 3 && (-1..=1).contains(&chunk.z));
        streamer.unacknowledged_batches = 0;
        for z in -1..=1 {
            let position = ChunkPos::new(3, z);
            let proto = generator_worker
                .generate_proto(position)
                .expect("generate streamed column chunk");
            let (packet, _) = encode_center_chunk(
                &proto,
                horizon_protocol::chunk::LightData {
                    sky_mask: Vec::new(),
                    block_mask: Vec::new(),
                    empty_sky_mask: Vec::new(),
                    empty_block_mask: Vec::new(),
                    sky: Vec::new(),
                    block: Vec::new(),
                },
                &world.resources,
            )
            .expect("encode streamed column chunk packet");
            world
                .chunk_packet_cache
                .lock()
                .unwrap()
                .insert(position, packet);
        }
        world
            .stream_chunks(&mut movement_writer, &mut streamer)
            .expect("stream the queued chunk column on the session tick");
        let mut streamed_chunks = Vec::new();
        let mut finished = false;
        while !finished {
            let (id, payload) = movement_client.recv().unwrap();
            match play::Clientbound::decode(id, &payload).unwrap() {
                play::Clientbound::LevelChunkWithLight(chunk) => {
                    streamed_chunks.push((chunk.x, chunk.z));
                }
                play::Clientbound::ChunkBatchFinished(batch) => {
                    assert_eq!(batch.size, 3);
                    finished = true;
                }
                play::Clientbound::ChunkBatchStart(_) => {}
                packet => panic!("unexpected packet during chunk streaming: {packet:?}"),
            }
        }
        streamed_chunks.sort_unstable();
        assert_eq!(streamed_chunks, vec![(3, -1), (3, 0), (3, 1)]);
        assert!(
            (-1..=1).all(|z| streamer.sent_chunks.contains(&ChunkPos::new(3, z))),
            "streamed chunks must be marked sent"
        );

        let mut blocked_streamer = PlayerSession::new([47.5, 65.0, 0.5], 3, 11);
        blocked_streamer.loaded = true;
        blocked_streamer.awaiting_teleport = None;
        drop(world.chunk_generation.take());
        update_player_movement(
            &mut movement_writer,
            &mut blocked_streamer,
            Some([48.5, 65.0, 0.5]),
            None,
            0,
            Some(&world),
        )
        .expect("a streaming failure must reject movement without closing the session");
        assert_eq!(blocked_streamer.position, [47.5, 65.0, 0.5]);
        let (id, payload) = movement_client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(id, &payload).unwrap(),
            play::Clientbound::PlayerPosition(play::PlayerPosition { position, .. })
                if position == [47.5, 65.0, 0.5]
        ));

        let water = world
            .resources
            .registry
            .default_state("minecraft:water")
            .expect("vanilla water state");
        let powder_snow = world
            .resources
            .registry
            .default_state("minecraft:powder_snow")
            .expect("vanilla powder-snow state");
        assert_eq!(
            set_world_block_state(&world, BlockPos::new(0, 65, 2), water),
            Some(air)
        );
        assert_eq!(
            set_world_block_state(&world, BlockPos::new(0, 65, 3), powder_snow),
            Some(air)
        );
        let (through_water, _) = world
            .resolve_player_move(
                9,
                [0.5, 65.0, 2.5],
                [2.5, 65.0, 2.5],
                0.0,
                false,
                1.8,
                false,
                false,
            )
            .expect("resolve player-context water movement");
        assert!(
            through_water[0] > 2.49,
            "water must not block a player: {through_water:?}"
        );
        let (through_powder_snow, _) = world
            .resolve_player_move(
                9,
                [0.5, 65.0, 3.5],
                [2.5, 65.0, 3.5],
                0.0,
                false,
                1.8,
                false,
                false,
            )
            .expect("resolve player-context powder-snow movement");
        assert!(
            through_powder_snow[0] > 2.49,
            "an empty-handed player without leather boots must not stand on powder snow: {through_powder_snow:?}"
        );
        world.runtime.lock().unwrap().take_block_changes(); // fixture-only fluid placement, already present in the client view
        let facts = world.resources.behaviours.facts(stone);
        let correct_tool = facts.flags & state_flags::REQUIRES_TOOL == 0;
        let per_tick = player_mining::destroy_progress(
            facts.hardness,
            correct_tool,
            player_mining::destroy_speed(1.0, &DestroySpeedModifiers::default()),
        );
        assert!((0.0..1.0).contains(&per_tick));

        // The main's STOP path asks the player for destroy progress again,
        // using the currently held tool. A pickaxe switched to after START
        // must therefore count for STOP's 70% decision even when the elapsed
        // bare-hand progress is still below that threshold.
        let (tool_server_pipe, tool_client_pipe) = Pipe::pair();
        let (_, mut tool_writer) = Connection::local(tool_server_pipe).split();
        let mut tool_client = Connection::local(tool_client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        tool_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let preexisting_item_ids = world
            .item_entities
            .all()
            .into_iter()
            .map(|item| item.id)
            .collect::<HashSet<_>>();
        let mut tool_player = PlayerSession::new(spawn, 5, 13);
        tool_player.loaded = true;
        tool_player.awaiting_teleport = None;
        tool_player.on_ground = true;
        tool_player.world_update_cursor = world.latest_block_update();
        tool_player.level_event_cursor = world.latest_level_event_sequence();
        let (viewer_server_pipe, viewer_client_pipe) = Pipe::pair();
        let (_, mut viewer_writer) = Connection::local(viewer_server_pipe).split();
        let mut viewer_client = Connection::local(viewer_client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        viewer_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut nearby_viewer = PlayerSession::new(spawn, 6, 14);
        nearby_viewer.loaded = true;
        nearby_viewer.awaiting_teleport = None;
        nearby_viewer.sent_chunks.insert(ChunkPos::new(0, 0));
        nearby_viewer.level_event_cursor = world.latest_level_event_sequence();
        process_player_action(
            &mut tool_writer,
            &mut tool_player,
            play::PlayerAction {
                action: 0,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 40,
            },
            Some(&world),
        )
        .unwrap();
        assert!(matches!(
            receive_clientbound(&mut tool_client),
            play::Clientbound::BlockChangedAck(_)
        ));
        send_pending_level_events(&mut viewer_writer, &mut nearby_viewer, &world).unwrap();
        assert!(matches!(
            receive_clientbound(&mut viewer_client),
            play::Clientbound::BlockDestruction(play::BlockDestruction {
                id: 13,
                pos,
                progress: 0,
            }) if pos == [target.x, target.y, target.z]
        ));
        let elapsed_ticks = (0.2 / per_tick).ceil() as usize;
        let first_stage_ticks = (0.11 / per_tick).ceil() as usize;
        for _ in 0..first_stage_ticks {
            advance_player_mining(&mut tool_writer, &mut tool_player, Some(&world)).unwrap();
        }
        send_pending_level_events(&mut viewer_writer, &mut nearby_viewer, &world).unwrap();
        assert!(matches!(
            receive_clientbound(&mut viewer_client),
            play::Clientbound::BlockDestruction(play::BlockDestruction {
                id: 13,
                pos,
                progress: 1,
            }) if pos == [target.x, target.y, target.z]
        ));
        for _ in first_stage_ticks..elapsed_ticks {
            advance_player_mining(&mut tool_writer, &mut tool_player, Some(&world)).unwrap();
        }
        let pickaxe = world
            .resources
            .item_ids
            .id("minecraft:diamond_pickaxe")
            .expect("vanilla diamond pickaxe item ID");
        assert!(
            tool_player
                .inventory
                .set_creative_slot(36, Some(horizon_protocol::item::Stack::new(pickaxe, 1)))
        );
        let held_progress =
            player_destroy_progress(&mut tool_player, &world, stone, facts.hardness, facts.flags);
        let elapsed = (tool_player.server_tick + 1) as f32;
        assert!(
            per_tick * elapsed < 0.7,
            "bare-hand progress must remain below STOP threshold"
        );
        assert!(
            held_progress * elapsed >= 0.7,
            "the real pickaxe must cross STOP threshold"
        );
        process_player_action(
            &mut tool_writer,
            &mut tool_player,
            play::PlayerAction {
                action: 3,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 41,
            },
            Some(&world),
        )
        .unwrap();
        assert!(matches!(
            receive_clientbound(&mut tool_client),
            play::Clientbound::BlockChangedAck(_)
        ));
        assert_eq!(
            world_block_state(&world, target),
            air,
            "STOP must use the held diamond pickaxe"
        );
        for item in world.item_entities.all() {
            if !preexisting_item_ids.contains(&item.id) {
                world.item_entities.remove(item.id);
            }
        }
        assert_eq!(set_world_block_state(&world, target, stone), Some(air));
        world.runtime.lock().unwrap().take_block_changes(); // reset test-only mining mutation

        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut player = PlayerSession::new(spawn, 1, 9);
        player.world_update_cursor = world.latest_block_update();
        player.level_event_cursor = world.latest_level_event_sequence();
        player.loaded = true;
        player.on_ground = true;
        player.awaiting_teleport = None;
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 0,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 41,
            },
            Some(&world),
        )
        .unwrap();
        let (ack_id, ack_payload) = client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(ack_id, &ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 41 })
        );
        let tick_count = (0.8 / per_tick).ceil() as usize + 1;
        for _ in 0..tick_count {
            advance_player_mining(&mut writer, &mut player, Some(&world)).unwrap();
        }
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 3,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 42,
            },
            Some(&world),
        )
        .unwrap();
        let (ack_id, ack_payload) = client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(ack_id, &ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 42 })
        );
        let (stage_id, stage_payload) = client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(stage_id, &stage_payload).unwrap(),
            play::Clientbound::BlockDestruction(play::BlockDestruction { progress: 255, .. })
        ));
        advance_player_mining(&mut writer, &mut player, Some(&world)).unwrap();
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockUpdate(_)
        ));
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::LevelEvent(play::LevelEvent { kind: 2001, .. })
        ));
        let after = world_block_state(&world, target);
        assert_eq!(after, air, "the PlayerAction flow must destroy the block");
        assert_ne!(stone, after);

        assert_eq!(set_world_block_state(&world, target, stone), Some(air));
        world.runtime.lock().unwrap().take_block_changes(); // fixture reset before the next simulated client action
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 0,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 43,
            },
            Some(&world),
        )
        .unwrap();
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockChangedAck(_)
        ));
        advance_player_mining(&mut writer, &mut player, Some(&world)).unwrap();
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 2,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 44,
            },
            Some(&world),
        )
        .unwrap();
        let (abort_ack_id, abort_ack_payload) = client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(abort_ack_id, &abort_ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 44 })
        );
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockUpdate(_)
        ));
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockDestruction(play::BlockDestruction { progress: 255, .. })
        ));
        assert!(player.digging.is_none());
        assert_eq!(world_block_state(&world, target), stone);

        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 0,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 45,
            },
            Some(&world),
        )
        .unwrap();
        let (start_ack_id, start_ack_payload) = client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(start_ack_id, &start_ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 45 })
        ));
        advance_player_mining(&mut writer, &mut player, Some(&world)).unwrap();
        let preserved_clock = player.dig_clock;
        player.position = [100.5, 65.0, 100.5];
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 3,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 46,
            },
            Some(&world),
        )
        .unwrap();
        let (far_stop_ack_id, far_stop_ack_payload) = client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(far_stop_ack_id, &far_stop_ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 46 })
        ));
        assert!(
            player.digging.is_none(),
            "out-of-reach STOP ends the active dig"
        );
        assert_eq!(
            player.dig_clock, preserved_clock,
            "START clock remains for the same block"
        );

        player.position = spawn;
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 3,
                pos: [target.x, target.y, target.z],
                direction: 1,
                sequence: 47,
            },
            Some(&world),
        )
        .unwrap();
        let (stop_ack_id, stop_ack_payload) = client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(stop_ack_id, &stop_ack_payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 47 })
        ));
        assert!(
            player.delayed_dig.is_some(),
            "sub-70% STOP should be delayed"
        );
        for _ in 0..=(1.0 / per_tick).ceil() as usize {
            if world_block_state(&world, target) == air {
                break;
            }
            advance_player_mining(&mut writer, &mut player, Some(&world)).unwrap();
        }
        assert_eq!(world_block_state(&world, target), air);
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockDestruction(play::BlockDestruction { progress: 255, .. })
        ));
        assert!(matches!(
            receive_clientbound(&mut client),
            play::Clientbound::BlockUpdate(_)
        ));

        // A block with an ordinary loot table must create a server-owned item
        // entity and replicate both its spawn and item stack to a loaded viewer.
        let dirt = world
            .resources
            .registry
            .default_state("minecraft:dirt")
            .expect("vanilla dirt state");
        // The loot pop has a randomized position and velocity, so the floor
        // must be a platform: a single block lets the item fly past it and
        // fall out of the fixture.
        for x in -2..=2 {
            for z in -2..=2 {
                assert_eq!(
                    set_world_block_state(&world, BlockPos::new(x, 63, z), stone),
                    Some(air)
                );
            }
        }
        assert_eq!(set_world_block_state(&world, target, dirt), Some(air));
        world.runtime.lock().unwrap().take_block_changes();
        let (drop_server_pipe, drop_client_pipe) = Pipe::pair();
        let (_, mut drop_writer) = Connection::local(drop_server_pipe).split();
        let mut drop_client = Connection::local(drop_client_pipe);
        // Fail fast instead of hanging the suite if a packet never arrives.
        drop_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut drop_viewer = PlayerSession::new(spawn, 5, 13);
        drop_viewer.loaded = true;
        drop_viewer.awaiting_teleport = None;
        drop_viewer.world_update_cursor = world.latest_block_update();
        drop_viewer.level_event_cursor = world.latest_level_event_sequence();
        destroy_player_block(
            &mut drop_writer,
            &mut drop_viewer,
            &world,
            DiggingState {
                pos: [target.x, target.y, target.z],
                started_at: 0,
                per_tick: 1.0,
                progress: 1.0,
                last_stage: -1,
            },
        )
        .expect("destroy dirt through the server loot path");
        assert_eq!(world_block_state(&world, target), air);
        assert_eq!(world.item_entities.all().len(), 1);
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::BlockDestruction(play::BlockDestruction { progress: 255, .. })
        ));
        sync_item_entities(&mut drop_writer, &mut drop_viewer, &world)
            .expect("replicate dropped item to its loaded viewer");
        let item_id = match receive_clientbound(&mut drop_client) {
            play::Clientbound::AddEntity(packet) => packet.id,
            packet => panic!("expected dropped item spawn, got {packet:?}"),
        };
        let item_stack_id = match receive_clientbound(&mut drop_client) {
            play::Clientbound::SetEntityData(packet) if packet.id == item_id => {
                match &packet.values[0].2 {
                    EntityDataValue::Item(Some(stack)) => stack.item,
                    value => panic!("expected item stack metadata, got {value:?}"),
                }
            }
            packet => panic!("expected dropped item metadata, got {packet:?}"),
        };
        assert_eq!(
            item_stack_id,
            world.resources.item_ids.id("minecraft:dirt").unwrap()
        );
        // A second viewer who knows the item must see the take animation
        // when the first viewer collects it, without collecting it itself.
        let (observer_server_pipe, observer_client_pipe) = Pipe::pair();
        let (_, mut observer_writer) = Connection::local(observer_server_pipe).split();
        let mut observer_client = Connection::local(observer_client_pipe);
        observer_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut observer = PlayerSession::new(spawn, 6, 14);
        observer.loaded = true;
        observer.awaiting_teleport = None;
        observer.level_event_cursor = world.latest_level_event_sequence();
        sync_item_entities(&mut observer_writer, &mut observer, &world)
            .expect("replicate dropped item to the observer");
        assert!(matches!(
            receive_clientbound(&mut observer_client),
            play::Clientbound::AddEntity(packet) if packet.id == item_id
        ));
        assert!(matches!(
            receive_clientbound(&mut observer_client),
            play::Clientbound::SetEntityData(packet) if packet.id == item_id
        ));

        for _ in 0..40 {
            let runtime = world.runtime.lock().unwrap();
            let resident = runtime.dimension("minecraft:overworld").unwrap().resident();
            world
                .item_entities
                .tick(|item, wanted| {
                    if !resident.level().is_loaded(BlockPos::new(
                        item.position[0].floor() as i32,
                        item.position[1].floor() as i32,
                        item.position[2].floor() as i32,
                    )) {
                        return Ok(None);
                    }
                    match crate::play_collision::resolve_item_move(
                        resident.level(),
                        runtime
                            .dimension("minecraft:overworld")
                            .unwrap()
                            .border()
                            .geometry(),
                        &world.resources,
                        item.id,
                        item.position,
                        wanted,
                        item.on_ground,
                    ) {
                        Ok(moved) => Ok(Some(moved)),
                        Err(error) if error.contains("unloaded chunk") => Ok(None),
                        Err(error) => Err(error),
                    }
                })
                .expect("simulate a dropped item using official block collisions");
        }
        assert!(
            world.item_entities.all()[0].on_ground,
            "dropped item must land on the stone floor: {:?}",
            world.item_entities.all()[0]
        );
        // Stand next to wherever the randomized pop landed before collecting.
        drop_viewer.level_event_cursor = world.latest_level_event_sequence();
        observer.level_event_cursor = world.latest_level_event_sequence();
        let landed = world.item_entities.all()[0].position;
        drop_viewer.position = [landed[0], landed[1] + 1.0, landed[2]];
        sync_item_entities(&mut drop_writer, &mut drop_viewer, &world)
            .expect("collect the grounded item and synchronize inventory");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::TakeItemEntity(play::TakeItemEntity {
                item,
                player: 13,
                amount: 1,
            }) if item == item_id
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent { items, .. })
                if items[9].as_ref().is_some_and(|stack| {
                    stack.item == item_stack_id && stack.count == 1
                })
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::RemoveEntities(play::RemoveEntities { ids })
                if ids == vec![item_id]
        ));
        send_pending_level_events(&mut observer_writer, &mut observer, &world)
            .expect("deliver the take animation to the observer");
        assert!(matches!(
            receive_clientbound(&mut observer_client),
            play::Clientbound::TakeItemEntity(play::TakeItemEntity {
                item,
                player: 13,
                amount: 1,
            }) if item == item_id
        ));
        // The collector already got the animation directly; the shared
        // event must not replay it.
        send_pending_level_events(&mut drop_writer, &mut drop_viewer, &world)
            .expect("collector consumes its own take event");
        drop_client
            .reader
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        assert!(
            drop_client.recv().is_err(),
            "collector must not receive the take animation twice"
        );
        drop_client
            .reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut click_keepalive = None;
        let mut click_last_keepalive = Instant::now();
        process_play_packet(
            &mut drop_writer,
            play::Serverbound::ContainerClick(play::ContainerClick {
                container: 0,
                state: drop_viewer.inventory.state_id(),
                slot: 9,
                button: 0,
                input: 0,
                changed: Vec::new(),
                carried: None,
            }),
            &mut drop_viewer,
            &mut click_keepalive,
            &mut click_last_keepalive,
            Some(&world),
        )
        .expect("pick up the collected block stack from storage");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent {
                items,
                carried: Some(stack),
                ..
            }) if items[9].is_none() && stack.item == item_stack_id
        ));
        process_play_packet(
            &mut drop_writer,
            play::Serverbound::ContainerClick(play::ContainerClick {
                container: 0,
                state: drop_viewer.inventory.state_id(),
                slot: 36,
                button: 0,
                input: 0,
                changed: Vec::new(),
                carried: None,
            }),
            &mut drop_viewer,
            &mut click_keepalive,
            &mut click_last_keepalive,
            Some(&world),
        )
        .expect("move the block stack to the selected hotbar slot");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent {
                items,
                carried: None,
                ..
            }) if items[36].as_ref().is_some_and(|stack| stack.item == item_stack_id)
        ));
        process_use_item_on(
            &mut drop_writer,
            &mut drop_viewer,
            play::UseItemOn {
                hand: 0,
                pos: [0, 63, 0],
                // Up face: the east neighbour is part of the loot floor now.
                face: 1,
                cursor: [0.5, 0.5, 0.5],
                inside: false,
                world_border: false,
                sequence: 43,
            },
            Some(&world),
        )
        .expect("place the collected vanilla block item");
        assert_eq!(
            world_block_state(&world, BlockPos::new(0, 64, 0)),
            dirt,
            "BlockItem placement must use the vanilla behaviour table"
        );
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 43 })
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent { items, .. })
                if items[36].is_none()
        ));
        assert!(world.item_entities.all().is_empty());

        // Mob vertical slice: a server-owned zombie replicates to a loaded
        // viewer, takes a charged melee hit through the attack packet path,
        // and leaves the view when the second hit kills it.
        let zombie_id = world
            .mob_entities
            .spawn(crate::mob_entity::ZOMBIE, [1.5, 64.0, 0.5], 90.0, 2.0)
            .expect("spawn fixture zombie");
        drop_viewer.position = spawn;
        drop_viewer.health_state = Some(
            crate::survival::PlayerHealth::new(
                world.resources.player_attributes.clone(),
                world.resources.player_float_ids,
                20.0,
            )
            .expect("initialize attacker health state"),
        );
        drop_viewer.health = 20.0;
        drop_viewer.level_event_cursor = world.latest_level_event_sequence();
        sync_mob_entities(&mut drop_writer, &mut drop_viewer, &world)
            .expect("replicate zombie to its loaded viewer");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::AddEntity(packet)
                if packet.id == zombie_id
                    && packet.kind
                        == world
                            .resources
                            .builtin_registries
                            .get("minecraft:entity_type")
                            .and_then(|ids| ids.id("minecraft:zombie"))
                            .unwrap()
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SetEntityData(packet) if packet.id == zombie_id
        ));
        process_player_attack(&mut drop_viewer, zombie_id, Some(&world))
            .expect("attack the zombie through the melee path");
        assert_eq!(
            world.mob_entities.get(zombie_id).map(|mob| mob.health),
            Some(1.0),
            "one charged fist hit deals the player attack_damage default"
        );
        send_pending_level_events(&mut drop_writer, &mut drop_viewer, &world)
            .expect("deliver the zombie hurt status");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::EntityEvent(play::EntityEvent { id, event: 2 })
                if id == zombie_id
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::Sound(_)
        ));
        sync_mob_entities(&mut drop_writer, &mut drop_viewer, &world)
            .expect("sync zombie knockback and health");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SetEntityMotion(packet) if packet.id == zombie_id
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SetEntityData(packet) if packet.id == zombie_id
        ));
        // Let the hurt cooldown decay and recharge the attack strength.
        for _ in 0..11 {
            world
                .mob_entities
                .tick(|_| None, |mob, _| Ok(Some((mob.position, true))))
                .expect("decay zombie hurt cooldown");
        }
        drop_viewer.server_tick += 10;
        process_player_attack(&mut drop_viewer, zombie_id, Some(&world))
            .expect("land the killing hit");
        assert!(world.mob_entities.get(zombie_id).is_none());
        send_pending_level_events(&mut drop_writer, &mut drop_viewer, &world)
            .expect("deliver the zombie death status");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::EntityEvent(play::EntityEvent { id, event: 3 })
                if id == zombie_id
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::Sound(_)
        ));
        sync_mob_entities(&mut drop_writer, &mut drop_viewer, &world)
            .expect("remove the dead zombie from the viewer");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::RemoveEntities(play::RemoveEntities { ids })
                if ids == vec![zombie_id]
        ));

        // Death drops: 5 XP as orbs and only zombie-table items.
        let xp_total: i32 = world
            .experience_orbs
            .all()
            .iter()
            .map(|orb| orb.value * orb.count as i32)
            .sum();
        assert_eq!(xp_total, 5, "zombie experience reward");
        for item in world.item_entities.all() {
            let name = world.resources.item_ids.name(item.stack.item).unwrap();
            assert!(
                matches!(
                    name,
                    "minecraft:rotten_flesh"
                        | "minecraft:iron_ingot"
                        | "minecraft:carrot"
                        | "minecraft:potato"
                ),
                "unexpected zombie drop {name}"
            );
        }
        world.item_entities.remove_chunks(&HashSet::from([(0, 0)]));
        world
            .experience_orbs
            .remove_chunks(&HashSet::from([(0, 0)]));

        // Spawn egg: a zombie egg used on the stone floor spawns a full
        // health zombie (max health from attributes.json) and is consumed.
        let egg_id = world
            .resources
            .item_ids
            .id("minecraft:zombie_spawn_egg")
            .expect("vanilla zombie spawn egg");
        assert!(
            drop_viewer
                .inventory
                .set_creative_slot(36, Some(Stack::new(egg_id, 1)))
        );
        process_use_item_on(
            &mut drop_writer,
            &mut drop_viewer,
            play::UseItemOn {
                hand: 0,
                pos: [0, 63, 0],
                face: 1,
                cursor: [0.5, 0.5, 0.5],
                inside: false,
                world_border: false,
                sequence: 48,
            },
            Some(&world),
        )
        .expect("use the zombie spawn egg on the floor");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 48 })
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent { items, .. })
                if items[36].is_none()
        ));
        let egg_zombie = world.mob_entities.all();
        assert_eq!(egg_zombie.len(), 1);
        assert_eq!(egg_zombie[0].position, [0.5, 64.0, 0.5]);
        assert_eq!(egg_zombie[0].health, 20.0);
        assert_eq!(egg_zombie[0].max_health, 20.0);
        assert!(world.mob_entities.remove(egg_zombie[0].id));

        // Mob AI slice: a zombie two blocks away steers toward the player
        // on the shared tick and lands a melee hit through the pending
        // attack queue (applied by the victim's own session).
        drop_viewer.position = [0.5, 64.0, 0.5];
        world.player_broadcast.publish(BroadcastedPlayer {
            entity_id: drop_viewer.entity_id,
            uuid: 13,
            name: "viewer".into(),
            position: drop_viewer.position,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: true,
            game_mode: 0,
            shared_flags: 0,
            frozen_ticks: 0,
            pose: PlayerPose::Standing,
            effects: Vec::new(),
            equipment: Vec::new(),
            using_hand: None,
            sleeping: false,
        });
        world
            .set_player_chunk(drop_viewer.entity_id, ChunkPos::new(0, 0))
            .expect("install the viewer chunk ticket for entity ticking");
        let hunter_id = world
            .mob_entities
            .spawn(crate::mob_entity::ZOMBIE, [2.5, 64.0, 0.5], 0.0, 20.0)
            .expect("spawn hunting zombie");
        for _ in 0..10 {
            PlayServer::tick_shared_world(&world, false).expect("tick the shared world");
        }
        let hunter = world.mob_entities.get(hunter_id).expect("zombie alive");
        assert!(
            hunter.position[0] < 2.5,
            "zombie must steer toward the player: {:?}",
            hunter.position
        );
        let health_before = drop_viewer.health;
        apply_pending_player_attacks(&mut drop_writer, &mut drop_viewer, Some(&world))
            .expect("apply the zombie melee hit");
        assert!(
            drop_viewer.health < health_before,
            "zombie attack_damage must hurt the player"
        );
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::HurtAnimation(packet) if packet.id == drop_viewer.entity_id
        ));
        assert!(world.mob_entities.remove(hunter_id));
        world.player_broadcast.remove(drop_viewer.entity_id);
        world
            .remove_player_chunk(drop_viewer.entity_id)
            .expect("release the viewer chunk ticket");

        // Passive family + daylight burning: a cow wanders without ever
        // attacking, and a zombie left in bright daylight ignites.
        world
            .set_player_chunk(drop_viewer.entity_id, ChunkPos::new(0, 0))
            .expect("reinstall the viewer chunk ticket");
        let cow_id = world
            .mob_entities
            .spawn(crate::mob_entity::COW, [0.5, 64.0, 2.5], 0.0, 10.0)
            .expect("spawn fixture cow");
        let cow_start = world.mob_entities.get(cow_id).unwrap().position;
        for _ in 0..240 {
            PlayServer::tick_shared_world(&world, false).expect("tick cow wander");
        }
        let cow = world.mob_entities.get(cow_id).expect("cow alive");
        assert_ne!(cow.position, cow_start, "cow must wander");
        assert_eq!(cow.health, 10.0, "cow does not burn or fight");
        assert!(world.mob_entities.remove(cow_id));

        let burner_id = world
            .mob_entities
            .spawn(crate::mob_entity::ZOMBIE, [0.5, 64.0, 0.5], 0.0, 20.0)
            .expect("spawn daylight zombie");
        for _ in 0..25 {
            PlayServer::tick_shared_world(&world, false).expect("tick daylight burning");
        }
        let burner = world.mob_entities.get(burner_id).expect("zombie alive");
        assert!(
            burner.fire_ticks > 0 || burner.health < 20.0,
            "zombie must ignite in bright daylight: {burner:?}"
        );
        assert!(world.mob_entities.remove(burner_id));

        // Despawn: a non-persistent hostile beyond 128 blocks vanishes on
        // the shared tick; a persistent one (spawn egg) stays.
        world.player_broadcast.publish(BroadcastedPlayer {
            entity_id: drop_viewer.entity_id,
            uuid: 13,
            name: "viewer".into(),
            position: [0.5, 64.0, 0.5],
            yaw: 0.0,
            pitch: 0.0,
            on_ground: true,
            game_mode: 0,
            shared_flags: 0,
            frozen_ticks: 0,
            pose: PlayerPose::Standing,
            effects: Vec::new(),
            equipment: Vec::new(),
            using_hand: None,
            sleeping: false,
        });
        let far_id = world
            .mob_entities
            .spawn(crate::mob_entity::ZOMBIE, [200.5, 64.0, 0.5], 0.0, 20.0)
            .expect("spawn far zombie");
        let kept_id = world
            .mob_entities
            .spawn(crate::mob_entity::ZOMBIE, [210.5, 64.0, 0.5], 0.0, 20.0)
            .expect("spawn persistent far zombie");
        world.mob_entities.set_persistent(kept_id);
        PlayServer::tick_shared_world(&world, false).expect("tick despawn");
        assert!(world.mob_entities.get(far_id).is_none());
        assert!(world.mob_entities.get(kept_id).is_some());
        assert!(world.mob_entities.remove(kept_id));
        world.player_broadcast.remove(drop_viewer.entity_id);
        world
            .remove_player_chunk(drop_viewer.entity_id)
            .expect("release the viewer chunk ticket again");

        // Ranged hostile: a skeleton ten blocks away shoots an arrow that
        // flies on the shared tick and hurts the player on impact.
        // The fixture viewer's hand-picked entity id can collide with the
        // allocator's next id; burn one spawn so the arrow's owner check
        // does not mistake the viewer for the shooter.
        let mut skeleton_id = world
            .mob_entities
            .spawn(crate::mob_entity::SKELETON, [10.5, 64.0, 4.5], 0.0, 20.0)
            .expect("spawn skeleton");
        if skeleton_id == drop_viewer.entity_id {
            assert!(world.mob_entities.remove(skeleton_id));
            skeleton_id = world
                .mob_entities
                .spawn(crate::mob_entity::SKELETON, [10.5, 64.0, 4.5], 0.0, 20.0)
                .expect("respawn skeleton with a fresh id");
        }
        world.player_broadcast.publish(BroadcastedPlayer {
            entity_id: drop_viewer.entity_id,
            uuid: 13,
            name: "viewer".into(),
            position: [0.5, 64.0, 4.5],
            yaw: 0.0,
            pitch: 0.0,
            on_ground: true,
            game_mode: 0,
            shared_flags: 0,
            frozen_ticks: 0,
            pose: PlayerPose::Standing,
            effects: Vec::new(),
            equipment: Vec::new(),
            using_hand: None,
            sleeping: false,
        });
        world
            .set_player_chunk(drop_viewer.entity_id, ChunkPos::new(0, 0))
            .expect("install the viewer chunk ticket for the skeleton");
        // Decay the zombie hit's hurt cooldown as session ticks would.
        if let Some(health) = drop_viewer.health_state.as_mut() {
            for _ in 0..20 {
                health.tick_hurt_cooldown();
            }
        }
        let health_before = drop_viewer.health;
        let mut arrow_seen = false;
        for _ in 0..60 {
            PlayServer::tick_shared_world(&world, false).expect("tick skeleton shot");
            if !world.projectile_entities.all().is_empty() {
                arrow_seen = true;
            }
            apply_pending_player_attacks(&mut drop_writer, &mut drop_viewer, Some(&world))
                .expect("apply arrow hit");
            if drop_viewer.health < health_before {
                break;
            }
        }
        assert!(arrow_seen, "skeleton must shoot an arrow");
        assert!(
            drop_viewer.health < health_before,
            "arrow must hurt the player"
        );
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::HurtAnimation(packet) if packet.id == drop_viewer.entity_id
        ));
        assert!(world.mob_entities.remove(skeleton_id));
        for projectile in world.projectile_entities.all() {
            world.projectile_entities.remove(projectile.id);
        }
        world.player_broadcast.remove(drop_viewer.entity_id);
        world
            .remove_player_chunk(drop_viewer.entity_id)
            .expect("release the viewer chunk ticket after the skeleton");

        // Operator commands: an ops.json entry unlocks /summon.
        world.ops.lock().unwrap().push((0, "viewer".into(), 4));
        drop_viewer.name = "viewer".into();
        handle_chat_command(
            &mut drop_writer,
            "summon cow 0.5 64 0.5",
            &mut drop_viewer,
            Some(&world),
        )
        .expect("summon a cow as operator");
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SystemChat(play::SystemChat { content, .. })
                if content == horizon_world::nbt::Tag::String("Summoned new minecraft:cow".into())
        ));
        let summoned = world.mob_entities.all();
        assert_eq!(summoned.len(), 1);
        assert_eq!(summoned[0].kind, "minecraft:cow");
        assert!(world.mob_entities.remove(summoned[0].id));
        handle_chat_command(
            &mut drop_writer,
            "gamemode creative",
            &mut drop_viewer,
            Some(&world),
        )
        .expect("switch gamemode as operator");
        assert_eq!(drop_viewer.game_mode, 1);
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::GameEvent(play::GameEvent { event: 3, param })
                if param == 1.0
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SystemChat(_)
        ));
        drop_viewer.game_mode = 0;
        handle_chat_command(
            &mut drop_writer,
            "tp 1.5 65 2.5",
            &mut drop_viewer,
            Some(&world),
        )
        .expect("teleport as operator");
        assert_eq!(drop_viewer.position, [1.5, 65.0, 2.5]);
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::PlayerPosition(play::PlayerPosition { position, .. })
                if position == [1.5, 65.0, 2.5]
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SystemChat(_)
        ));
        handle_chat_command(
            &mut drop_writer,
            "difficulty hard",
            &mut drop_viewer,
            Some(&world),
        )
        .expect("set difficulty as operator");
        assert_eq!(world.difficulty(), 3);
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::ChangeDifficulty(play::ChangeDifficulty {
                difficulty: 3,
                locked: false
            })
        ));
        assert!(matches!(
            receive_clientbound(&mut drop_client),
            play::Clientbound::SystemChat(_)
        ));
        world.set_difficulty(1);
        world.ops.lock().unwrap().clear();

        // The fixture used several independent PlayerSession owners. Release
        // their ticket sources before the lifecycle assertions below.
        world
            .remove_player_chunk(9)
            .expect("release the first synthetic player's ticket");
        world
            .remove_player_chunk(10)
            .expect("release the streamed synthetic player's ticket");
        world
            .set_player_chunk(9, ChunkPos::new(0, 0))
            .expect("install the first vanilla player ticket");
        let owned_chunk_count = {
            let mut runtime = world.runtime.lock().unwrap();
            save_runtime_dirty_chunks(&mut runtime, &world.resources)
                .expect("persist all chunks before ticket-driven parking");
            runtime
                .dimension("minecraft:overworld")
                .unwrap()
                .resident()
                .level()
                .loaded_chunk_count()
        };
        world
            .set_player_chunk(9, ChunkPos::new(40, 0))
            .expect("reconcile after the player leaves the fixture chunks");
        {
            let runtime = world.runtime.lock().unwrap();
            let dimension = runtime.dimension("minecraft:overworld").unwrap();
            assert_eq!(dimension.resident().level().loaded_chunk_count(), 0);
            assert_eq!(dimension.parked_chunk_count(), owned_chunk_count);
        }
        world
            .set_player_chunk(9, ChunkPos::new(0, 0))
            .expect("reactivate the saved fixture chunks when ticketed again");
        {
            let runtime = world.runtime.lock().unwrap();
            let dimension = runtime.dimension("minecraft:overworld").unwrap();
            assert_eq!(
                dimension.resident().level().loaded_chunk_count(),
                owned_chunk_count
            );
            assert_eq!(dimension.parked_chunk_count(), 0);
            // The dirt placed above the loot floor survives park/reactivate.
            assert_eq!(dimension.resident().level().block_state(target), dirt);
        }
        world
            .finish_player_session(9)
            .expect("release tickets and checkpoint the world on logout");
        {
            let runtime = world.runtime.lock().unwrap();
            let dimension = runtime.dimension("minecraft:overworld").unwrap();
            assert_eq!(dimension.resident().level().loaded_chunk_count(), 0);
            assert_eq!(dimension.parked_chunk_count(), owned_chunk_count);
        }
        assert!(world_root.join("level.dat").is_file());
        let level_data = world_root.join("level.dat");
        std::fs::remove_file(&level_data).unwrap();
        std::fs::create_dir(&level_data).unwrap();
        let world = Arc::new(world);
        let play_server = Arc::new(PlayServer::new(Arc::clone(&world)));
        let mut tick_loop = play_server
            .start_world_tick_loop()
            .expect("start the listener-owned world tick thread");
        thread::sleep(Duration::from_millis(125));
        let save_error = tick_loop
            .stop_and_join()
            .expect_err("a directory at level.dat must fail the final save");
        assert!(save_error.contains("save final PLAY world data"));
        let stopped_time = world.runtime.lock().unwrap().game_time();
        thread::sleep(Duration::from_millis(125));
        assert_eq!(
            world.runtime.lock().unwrap().game_time(),
            stopped_time,
            "dropping the listener's tick-loop guard must join and stop world time"
        );
        drop(play_server);
        drop(world);
        std::fs::remove_dir_all(world_root).unwrap();
    }

    #[test]
    fn player_action_start_ack_precedes_loaded_and_world_validation() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 9);
        // Not loaded and still awaiting its spawn teleport: vanilla still ACKs
        // the sequence before rejecting the action for gameplay.
        process_player_action(
            &mut writer,
            &mut player,
            play::PlayerAction {
                action: 0,
                pos: [1, 64, 1],
                direction: 1,
                sequence: 42,
            },
            None,
        )
        .unwrap();
        let (id, payload) = client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(id, &payload).unwrap(),
            play::Clientbound::BlockChangedAck(play::BlockChangedAck { sequence: 42 })
        );
        assert!(player.digging.is_none());
    }

    #[test]
    fn movement_resolver_stops_at_wall_and_marks_ground_contact() {
        let wall = VoxelShape::block().moved(Vec3::new(2.0, 1.0, 0.0));
        let (stopped, grounded) =
            resolve_movement_with_shapes([0.5, 1.0, 0.5], [2.5, 1.0, 0.5], false, |_| {
                Ok::<_, String>(vec![wall.clone()])
            })
            .unwrap();
        assert!((stopped[0] - 1.7).abs() < 1.0e-8, "{stopped:?}");
        assert_eq!(stopped[1], 1.0);
        assert!(!grounded);

        let floor = VoxelShape::block();
        let (landed, grounded) =
            resolve_movement_with_shapes([0.5, 2.0, 0.5], [0.5, 0.25, 0.5], false, |_| {
                Ok::<_, String>(vec![floor.clone()])
            })
            .unwrap();
        assert_eq!(landed, [0.5, 1.0, 0.5]);
        assert!(grounded);
    }

    #[test]
    fn movement_correction_waits_for_matching_teleport_ack() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut writer) = Connection::local(server_pipe).split();
        let mut client = Connection::local(client_pipe);
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 1);
        player.awaiting_teleport = None;
        player.loaded = true;
        player
            .send_correction(&mut writer, [1.5, 65.0, 0.5])
            .unwrap();
        let (id, payload) = client.recv().unwrap();
        let packet = play::Clientbound::decode(id, &payload).unwrap();
        assert_eq!(
            packet,
            play::Clientbound::PlayerPosition(play::PlayerPosition {
                teleport: 2,
                position: [1.5, 65.0, 0.5],
                delta: [0.0; 3],
                yaw: 0.0,
                pitch: 0.0,
                relatives: 0,
            })
        );
        player
            .accept_teleport(&play::AcceptTeleportation {
                id: 2,
                x: 1.5,
                y: 65.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
            })
            .unwrap();
        assert_eq!(player.position, [1.5, 65.0, 0.5]);
        assert!(player.awaiting_teleport.is_none());
    }

    #[test]
    fn movement_limit_matches_reference_base_distance_threshold() {
        assert!(!exceeds_base_movement_limit([0.0; 3], [10.0, 0.0, 0.0]));
        assert!(exceeds_base_movement_limit([0.0; 3], [10.01, 0.0, 0.0]));
        assert!(exceeds_base_movement_limit([0.0; 3], [8.0, 6.1, 0.0]));
    }

    #[test]
    fn fall_distance_resets_in_water_and_restarts_after_leaving_it() {
        assert_eq!(next_fall_distance(7.0, 20.0, 19.0, true, false), 0.0);
        assert_eq!(next_fall_distance(7.0, 20.0, 19.0, false, true), 0.0);
        assert_eq!(next_fall_distance(0.0, 19.0, 18.25, false, false), 0.75);
        assert_eq!(next_fall_distance(2.0, 18.0, 19.0, false, false), 2.0);
    }

    #[test]
    fn fall_distance_narrows_each_step_to_vanilla_float_precision() {
        let step = 0.1_f64;
        assert_eq!(
            next_fall_distance(0.0, step, 0.0, false, false),
            f64::from(step as f32)
        );
    }

    #[test]
    fn landing_reduces_fall_distance_before_adding_callback_distance() {
        assert_eq!(player_landing_fall_distance(8.0, 0.25, 2.5), 8.5);
        assert_eq!(player_landing_fall_distance(8.0, 0.0, 2.5), 10.5);
    }

    #[test]
    fn movement_waits_for_loaded_client_and_accepted_teleport() {
        let spawn = [4.5, 64.0, -2.5];
        let mut player = PlayerSession::new(spawn, 1, 1);
        player
            .update_movement(Some([7.5, 64.0, -2.5]), None, 1)
            .unwrap();
        assert_eq!(player.position, spawn);
        player
            .accept_teleport(&play::AcceptTeleportation {
                id: 1,
                x: spawn[0],
                y: spawn[1],
                z: spawn[2],
                yaw: 0.0,
                pitch: 0.0,
            })
            .unwrap();
        player.loaded = true;
        player.end_tick();
        player
            .update_movement(Some([7.5, 65.0, -2.5]), Some((190.0, 10.0)), 1)
            .unwrap();
        assert_eq!(player.position, [7.5, 65.0, -2.5]);
        assert_eq!(player.yaw, -170.0);
        assert!(player.on_ground);
    }

    #[test]
    fn movement_rejects_non_finite_values_and_duplicate_position_in_one_tick() {
        let mut player = PlayerSession::new([0.5, 64.0, 0.5], 1, 1);
        player.awaiting_teleport = None;
        player.loaded = true;
        assert!(
            player
                .update_movement(Some([f64::NAN, 64.0, 0.5]), None, 0)
                .is_err()
        );
        player
            .update_movement(Some([1.5, 64.0, 0.5]), None, 0)
            .unwrap();
        assert!(
            player
                .update_movement(Some([2.5, 64.0, 0.5]), None, 0)
                .is_err()
        );
        player.end_tick();
        player
            .update_movement(Some([2.5, 64.0, 0.5]), None, 0)
            .unwrap();
    }

    #[test]
    fn play_reader_hands_packets_to_tick_session_and_replies() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let server = thread::spawn(move || {
            serve_until_disconnect(
                ConfiguredConnection {
                    connection: Connection::local(server_pipe),
                    profile: OfflineProfile {
                        name: "TickClient".into(),
                        uuid: 2,
                    },
                    client_information: None,
                },
                [0.5, 64.0, 0.5],
                1,
                "TickClient".into(),
                None,
                DEFAULT_VIEW_DISTANCE,
                DEFAULT_SIMULATION_DISTANCE,
                ChunkPos::new(0, 0),
            )
        });
        let mut client = Connection::local(client_pipe);
        client
            .reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .send(
                &play::Serverbound::PingRequest(horizon_protocol::packets::status::Ping {
                    time: 42,
                })
                .encode(),
            )
            .unwrap();
        let (id, payload) = client.recv().unwrap();
        assert!(matches!(
            play::Clientbound::decode(id, &payload).unwrap(),
            play::Clientbound::ContainerSetContent(play::ContainerSetContent {
                container: 0,
                items,
                carried: None,
                ..
            }) if items.len() == crate::inventory::PLAYER_MENU_SLOTS
        ));
        let (id, payload) = client.recv().unwrap();
        assert_eq!(
            play::Clientbound::decode(id, &payload).unwrap(),
            play::Clientbound::PongResponse(horizon_protocol::packets::status::Ping { time: 42 })
        );
        drop(client);
        assert!(
            server
                .join()
                .unwrap()
                .unwrap_err()
                .contains("Connection closed")
        );
    }

    #[test]
    fn pending_play_packets_are_bounded_by_count() {
        let mut pending = PendingPackets::default();
        for id in 0..INBOX_LIMIT as i32 {
            pending.push((id, Vec::new())).unwrap();
        }
        let error = pending.push((INBOX_LIMIT as i32, Vec::new())).unwrap_err();
        assert!(error.contains("inbox limit"));
        assert_eq!(pending.packets.len(), INBOX_LIMIT);
    }

    #[test]
    fn play_server_tracks_unique_player_admissions_and_release() {
        let entity_ids = EntityIdAllocator::default();
        let players = Mutex::new(PlayerRegistry::default());
        let first_id = players
            .lock()
            .unwrap()
            .register(11, "First", &entity_ids)
            .unwrap();
        let permit = PlayerPermit {
            players: &players,
            uuid: 11,
        };
        assert_eq!(players.lock().unwrap().online(), 1);
        assert!(
            players
                .lock()
                .unwrap()
                .register(11, "First", &entity_ids)
                .is_err()
        );
        assert_eq!(
            players
                .lock()
                .unwrap()
                .register(12, "Second", &entity_ids)
                .unwrap(),
            first_id + 1
        );
        drop(permit);
        assert_eq!(players.lock().unwrap().online(), 1);
        assert!(!players.lock().unwrap().by_uuid.contains_key(&11));
    }

    #[test]
    fn play_server_enforces_capacity() {
        let mut players = PlayerRegistry::default();
        let entity_ids = EntityIdAllocator::default();
        for uuid in 0..20 {
            players.register(uuid, "Player", &entity_ids).unwrap();
        }
        assert_eq!(players.online(), 20);
        assert_eq!(
            players.register(99, "Full", &entity_ids).unwrap_err(),
            "server is full"
        );
    }

    #[test]
    fn players_items_and_experience_orbs_share_global_entity_ids() {
        let entity_ids = EntityIdAllocator::default();
        let player_id = PlayerRegistry::default()
            .register(1, "Player", &entity_ids)
            .unwrap();
        let item_id = ItemEntityStore::with_allocator(entity_ids.clone())
            .spawn(horizon_protocol::item::Stack::new(1, 1), [0.0; 3], [0.0; 3])
            .unwrap();
        let orb_id = ExperienceOrbStore::with_allocator(entity_ids)
            .spawn_reward(1, [0.0; 3], &mut horizon_core::random::LegacyRandom::new(1))
            .unwrap()[0];
        assert_eq!([player_id, item_id, orb_id], [1, 2, 3]);
    }

    #[test]
    fn idle_play_read_timeout_is_a_poll_not_a_disconnect() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let server = std::thread::spawn(move || {
            serve_until_disconnect(
                ConfiguredConnection {
                    connection: Connection::local(server_pipe),
                    profile: OfflineProfile {
                        name: "IdleClient".into(),
                        uuid: 1,
                    },
                    client_information: None,
                },
                [0.5, 64.0, 0.5],
                1,
                "IdleClient".into(),
                None,
                DEFAULT_VIEW_DISTANCE,
                DEFAULT_SIMULATION_DISTANCE,
                ChunkPos::new(0, 0),
            )
        });
        std::thread::sleep(Duration::from_millis(1200));
        drop(client_pipe);
        let error = server.join().unwrap().unwrap_err();
        assert!(error.contains("Connection closed"), "{error}");
    }

    #[test]
    fn play_keepalive_is_scheduled_when_packets_are_arriving() {
        let (server_pipe, client_pipe) = Pipe::pair();
        let (_, mut server) = Connection::local(server_pipe).split();
        let mut last = Instant::now();
        let mut pending = None;
        let mut next_id = 7;
        let now = last + Duration::from_secs(11);
        maintain_keepalive(
            &mut server,
            now,
            Duration::from_secs(10),
            Duration::from_secs(30),
            &mut last,
            &mut pending,
            &mut next_id,
        )
        .unwrap();
        let mut client = Connection::local(client_pipe);
        let (id, payload) = client.recv().unwrap();
        assert_eq!(id, play::Clientbound::KeepAlive(KeepAlive { id: 7 }).id());
        assert_eq!(
            play::Clientbound::decode(id, &payload).unwrap(),
            play::Clientbound::KeepAlive(KeepAlive { id: 7 })
        );
        assert_eq!(pending, Some((7, now)));
        assert_eq!(next_id, 8);
    }
}
