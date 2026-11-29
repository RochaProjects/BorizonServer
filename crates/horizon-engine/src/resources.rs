//! Server-side loading of the prepared vanilla data used by world simulation.

use crate::registry_sync::RegistryBundle;
use horizon_protocol::registry::{Builtin, Ids};
use horizon_world::{
    block_collision::BlockCollisionRegistry,
    collision::CachedCollisionRegistry,
    level::{Behaviours, data::load_registry},
    loot::{LootData, PackOverlay},
    nbt::{self, Limits},
    registry::BlockRegistry,
    worldgen::generator::GeneratorData,
};
use std::{fs, path::Path, sync::Arc};

/// Immutable vanilla data shared by dimensions and chunk-generation workers.
///
/// The worldgen API currently requires a process-lifetime registry reference;
/// the dedicated engine loads this once during startup and retains it until exit.
pub(crate) struct ServerResources {
    pub(crate) registry: &'static BlockRegistry,
    pub(crate) behaviours: Behaviours,
    pub(crate) collisions: BlockCollisionRegistry<'static>,
    pub(crate) worldgen: Arc<GeneratorData>,
    pub(crate) synchronized_registries: RegistryBundle,
    pub(crate) builtin_registries: Builtin,
    pub(crate) item_ids: Ids,
    pub(crate) mending_enchantment_id: Option<i32>,
    pub(crate) player_max_health: f32,
    pub(crate) player_attributes: Arc<horizon_world::attributes::entity::Catalog>,
    pub(crate) player_float_ids: horizon_world::player_health::PlayerFloatIds,
    pub(crate) damage_sources: horizon_world::damage_source::Catalog,
    pub(crate) saved_item_nbt: horizon_protocol::item::SavedNbtContext,
    pub(crate) loot: LootData,
    pub(crate) light_occlusion: crate::light::LightOcclusion,
}

/// Load only gameplay resources. Client model bindings, textures, fonts, audio,
/// shaders and other presentation assets are deliberately not read here.
pub(crate) fn load(root: &Path) -> Result<ServerResources, String> {
    if !root.is_dir() {
        return Err(format!(
            "server resource directory does not exist: {}",
            root.display()
        ));
    }

    let registry = Box::leak(Box::new(
        load_registry(root).map_err(|error| format!("load block registry: {error}"))?,
    ));
    let light_occlusion = crate::light::LightOcclusion::load(root)?;
    if light_occlusion.state_count() != registry.len() {
        return Err(format!(
            "light-occlusion.json has {} states but facts.json has {}",
            light_occlusion.state_count(),
            registry.len()
        ));
    }
    let behaviours = Behaviours::load(registry, root)
        .map_err(|error| format!("load vanilla block behaviours: {error}"))?;
    let collision_path = root.join("cached-collision.nbt");
    let collision_bytes = fs::read(&collision_path)
        .map_err(|error| format!("read {}: {error}", collision_path.display()))?;
    let (collision_tag, consumed) = nbt::read_named(&collision_bytes, Limits::default())
        .map_err(|error| format!("decode cached collision registry: {error}"))?;
    if consumed != collision_bytes.len() {
        return Err(format!(
            "cached collision registry has {} trailing bytes",
            collision_bytes.len() - consumed
        ));
    }
    let cached_collisions = CachedCollisionRegistry::from_nbt(&collision_tag.tag, registry)
        .map_err(|error| format!("load cached collision registry: {error}"))?;
    let collisions = BlockCollisionRegistry::new(Arc::new(cached_collisions))
        .map_err(|error| format!("prepare contextual block collision registry: {error}"))?;
    let worldgen = GeneratorData::load(&root.join("worldgen"), registry)
        .map_err(|error| format!("load vanilla worldgen resources: {error}"))?;
    let synchronized_registries = RegistryBundle::load(root)?;
    let builtin_registries = Builtin::load(&root.join("registries.json"))
        .map_err(|error| format!("load vanilla built-in registries: {error}"))?;
    let item_ids = builtin_registries
        .get("minecraft:item")
        .filter(|ids| !ids.names.is_empty())
        .cloned()
        .ok_or("registries.json has no built-in minecraft:item IDs")?;
    let dynamic_registries = synchronized_registries.dynamic_registries();
    let mending_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:mending");
    let saved_item_nbt =
        horizon_protocol::item::SavedNbtContext::new(&builtin_registries, &dynamic_registries);
    let attribute_data: serde_json::Value =
        horizon_world::json_file::read(&root.join("attributes.json"))
            .map_err(|error| format!("load entity attributes: {error}"))?;
    let attribute_catalog = horizon_world::attributes::entity::Catalog::from_json(&attribute_data)
        .map_err(|error| format!("decode entity attributes: {error}"))?;
    let player_attributes = Arc::new(attribute_catalog);
    let mut player_defaults = player_attributes
        .create("minecraft:player")
        .ok_or("attributes.json has no minecraft:player defaults")?;
    let max_health_id = player_defaults
        .catalog()
        .id("minecraft:max_health")
        .ok_or("attributes.json has no minecraft:max_health")?;
    let player_max_health = player_defaults
        .value(max_health_id)
        .map_err(|error| format!("read player max health attribute: {error:?}"))?
        as f32;
    if !player_max_health.is_finite() || player_max_health <= 0.0 {
        return Err(format!(
            "invalid player max health value {player_max_health}"
        ));
    }
    let player_float_data: serde_json::Value =
        horizon_world::json_file::read(&root.join("player-float-ids.json"))
            .map_err(|error| format!("load player health data IDs: {error}"))?;
    let player_float_id = |name: &str| -> Result<u8, String> {
        let value = player_float_data[name]
            .as_u64()
            .ok_or_else(|| format!("player-float-ids.json has no valid {name} ID"))?;
        u8::try_from(value).map_err(|error| format!("invalid player {name} data ID: {error}"))
    };
    let player_float_ids = horizon_world::player_health::PlayerFloatIds {
        health: player_float_id("health")?,
        absorption: player_float_id("absorption")?,
    };
    if player_float_ids.health == player_float_ids.absorption
        || player_float_ids.health == u8::MAX
        || player_float_ids.absorption == u8::MAX
    {
        return Err("player health float IDs are aliased or reserved".into());
    }
    let damage_sources = horizon_world::damage_source::Catalog::load(root, &PackOverlay::NONE)
        .map_err(|error| format!("load vanilla damage types and tags: {error}"))?;
    for name in ["minecraft:fall", "minecraft:starve"] {
        if damage_sources.id(name).is_none() {
            return Err(format!("damage resources have no required type {name}"));
        }
    }
    let loot = LootData::load(root, &PackOverlay::NONE)
        .map_err(|error| format!("load vanilla item defaults and loot data: {error}"))?;
    if !loot.has_table("minecraft:blocks/stone") {
        return Err(
            "server data bundle is missing the vanilla minecraft:blocks/stone loot table".into(),
        );
    }

    Ok(ServerResources {
        registry,
        behaviours,
        collisions,
        worldgen,
        synchronized_registries,
        builtin_registries,
        item_ids,
        mending_enchantment_id,
        player_max_health,
        player_attributes,
        player_float_ids,
        damage_sources,
        saved_item_nbt,
        loot,
        light_occlusion,
    })
}
