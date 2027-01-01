//! Server-side loading of the prepared vanilla data used by world simulation.

use crate::registry_sync::RegistryBundle;
use horizon_protocol::registry::{Builtin, Ids};
use horizon_world::{
    block_collision::BlockCollisionRegistry,
    block_landing::BlockLandingRegistry,
    collision::CachedCollisionRegistry,
    level::{Behaviours, data::load_registry},
    loot::{LootData, PackOverlay},
    movement_properties::MovementProperties,
    nbt::{self, Limits},
    registry::BlockRegistry,
    suffocation::{SuffocationDefinition, SuffocationRegistry},
    worldgen::{generator::GeneratorData, live::LiveFeatures},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::Path,
    sync::Arc,
};

#[derive(Clone, Debug)]
pub(crate) struct ConsumableItem {
    pub(crate) nutrition: Option<i32>,
    pub(crate) saturation: Option<f32>,
    pub(crate) can_always_eat: bool,
    pub(crate) consume_ticks: i32,
    pub(crate) is_drink: bool,
    pub(crate) sound: SoundEventRef,
    pub(crate) has_consume_particles: bool,
    pub(crate) remainder: Option<(i32, i32)>,
    pub(crate) effects: Vec<ConsumeEffect>,
}

#[derive(Clone, Debug)]
pub(crate) enum ConsumeEffect {
    ApplyStatus {
        effects: Vec<StatusEffectSpec>,
        probability: f32,
    },
    RemoveStatus(StatusEffectSet),
    ClearStatus,
    PlaySound(SoundEventRef),
    TeleportRandomly {
        diameter: f32,
        directional_particles: bool,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum StatusEffectSet {
    Ids(Vec<i32>),
    Tag(String),
}

#[derive(Clone, Debug)]
pub(crate) enum SoundEventRef {
    Registry(i32),
    Direct {
        name: String,
        fixed_range: Option<f32>,
    },
}

#[derive(Clone, Debug)]
pub(crate) struct StatusEffectSpec {
    pub(crate) id: i32,
    pub(crate) name: String,
    pub(crate) duration: i32,
    pub(crate) amplifier: i32,
    pub(crate) ambient: bool,
    pub(crate) show_particles: bool,
    pub(crate) show_icon: bool,
    pub(crate) hidden: Option<Box<StatusEffectSpec>>,
}

/// Immutable vanilla data shared by dimensions and chunk-generation workers.
///
/// The worldgen API currently requires a process-lifetime registry reference;
/// the dedicated engine loads this once during startup and retains it until exit.
pub(crate) struct ServerResources {
    pub(crate) registry: &'static BlockRegistry,
    pub(crate) behaviours: Arc<Behaviours>,
    pub(crate) landing: BlockLandingRegistry,
    pub(crate) collisions: Arc<BlockCollisionRegistry<'static>>,
    pub(crate) suffocation: SuffocationRegistry<'static>,
    pub(crate) worldgen: Arc<GeneratorData>,
    pub(crate) synchronized_registries: RegistryBundle,
    pub(crate) builtin_registries: Builtin,
    pub(crate) item_ids: Ids,
    /// Saved item component defaults exported from the version-matched
    /// vanilla item registry. PLAY uses these for equipped attribute modifiers.
    pub(crate) item_defaults: serde_json::Value,
    pub(crate) mob_effect_ids: Ids,
    pub(crate) dynamic_registries: horizon_protocol::registry::Dynamic,
    pub(crate) consumable_items: HashMap<i32, ConsumableItem>,
    pub(crate) mending_enchantment_id: Option<i32>,
    pub(crate) unbreaking_enchantment_id: Option<i32>,
    pub(crate) respiration_enchantment_id: Option<i32>,
    pub(crate) protection_enchantment_id: Option<i32>,
    pub(crate) fire_protection_enchantment_id: Option<i32>,
    pub(crate) blast_protection_enchantment_id: Option<i32>,
    pub(crate) projectile_protection_enchantment_id: Option<i32>,
    pub(crate) feather_falling_enchantment_id: Option<i32>,
    pub(crate) frost_walker_enchantment_id: Option<i32>,
    pub(crate) efficiency_enchantment_id: Option<i32>,
    pub(crate) aqua_affinity_enchantment_id: Option<i32>,
    pub(crate) infinity_enchantment_id: Option<i32>,
    pub(crate) loyalty_enchantment_id: Option<i32>,
    pub(crate) quick_charge_enchantment_id: Option<i32>,
    pub(crate) multishot_enchantment_id: Option<i32>,
    pub(crate) channeling_enchantment_id: Option<i32>,
    pub(crate) density_enchantment_id: Option<i32>,
    pub(crate) wind_burst_enchantment_id: Option<i32>,
    pub(crate) player_max_health: f32,
    pub(crate) player_attributes: Arc<horizon_world::attributes::entity::Catalog>,
    pub(crate) player_float_ids: horizon_world::player_health::PlayerFloatIds,
    pub(crate) damage_sources: horizon_world::damage_source::Catalog,
    pub(crate) saved_item_nbt: horizon_protocol::item::SavedNbtContext,
    pub(crate) loot: LootData,
    pub(crate) light_occlusion: crate::light::LightOcclusion,
    pub(crate) light_tables: crate::light::LightTables,
    pub(crate) painting_variants: Vec<crate::painting_entity::PaintingVariant>,
    /// Exact vanilla natural-spawn lists per biome/category from
    /// `worldgen/biomes.json` (`natural_mob_spawns` attribute); empty
    /// when the bundle predates the attribute, and callers fall back
    /// to their built-in pools then.
    pub(crate) biome_spawns: HashMap<String, HashMap<String, Vec<BiomeSpawn>>>,
    /// Datapack `spawn_costs` per biome/kind (`MobSpawnCost`): the
    /// potential-energy gate vanilla applies in soul sand valley and
    /// warped forest.
    pub(crate) biome_spawn_costs: HashMap<String, HashMap<String, SpawnCost>>,
    /// Datapack `spawn_overrides` per structure/category from
    /// `worldgen/structures.json`; an override replaces the biome
    /// list inside the structure (empty list spawns nothing).
    pub(crate) structure_spawn_overrides: HashMap<String, HashMap<String, StructureSpawnOverride>>,
    /// Datapack sulfur cube archetype definitions
    /// (`data/<namespace>/sulfur_cube_archetype/<name>.json`), keyed by
    /// full id; empty when the bundle predates the export.
    pub(crate) sulfur_archetypes: HashMap<String, SulfurArchetype>,
}

/// One `sulfur_cube_archetype` definition: attribute modifiers,
/// buoyancy, optional explosion/contact damage, knockback powers and
/// hit/push sounds, exactly as the datapack declares them.
// Fields beyond explosion/contact are parsed from the datapack but
// not applied to movement/sound yet (see coverage matrix).
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub(crate) struct SulfurArchetype {
    pub(crate) attribute_modifiers: Vec<(String, f64, String)>,
    pub(crate) buoyant: bool,
    pub(crate) explosion: Option<SulfurExplosion>,
    pub(crate) contact_damage: Option<SulfurContactDamage>,
    pub(crate) knockback_horizontal: f64,
    pub(crate) knockback_vertical: f64,
    pub(crate) hit_sound: Option<String>,
    pub(crate) push_sound: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct SulfurExplosion {
    pub(crate) fuse: i32,
    pub(crate) power: f64,
    pub(crate) causes_fire: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct SulfurContactDamage {
    pub(crate) amount: f32,
    pub(crate) damage_type: String,
    pub(crate) attribute_to_source: bool,
}

/// Parse one archetype definition JSON value.
fn parse_sulfur_archetype(value: &serde_json::Value) -> SulfurArchetype {
    let attribute_modifiers = value["attribute_modifiers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some((
                entry["attribute"].as_str()?.to_owned(),
                entry["amount"].as_f64()?,
                entry["operation"]
                    .as_str()
                    .unwrap_or("add_value")
                    .to_owned(),
            ))
        })
        .collect();
    let explosion = value
        .get("explosion")
        .filter(|v| v.is_object())
        .map(|v| SulfurExplosion {
            fuse: v["fuse"].as_i64().unwrap_or(120) as i32,
            power: v["power"].as_f64().unwrap_or(3.0),
            causes_fire: v["causes_fire"].as_bool().unwrap_or(false),
        });
    let contact_damage = value
        .get("contact_damage")
        .filter(|v| v.is_object())
        .and_then(|v| {
            // `amount` is a FloatProvider: a bare number in vanilla.
            let amount = v["amount"].as_f64().or_else(|| {
                let min = v["amount"]["min_inclusive"].as_f64()?;
                let max = v["amount"]["max_inclusive"].as_f64()?;
                Some((min + max) / 2.0)
            })?;
            Some(SulfurContactDamage {
                amount: amount as f32,
                damage_type: v["damage_type"].as_str()?.to_owned(),
                attribute_to_source: v["attribute_to_source"].as_bool().unwrap_or(false),
            })
        });
    SulfurArchetype {
        attribute_modifiers,
        buoyant: value["buoyant"].as_bool().unwrap_or(false),
        explosion,
        contact_damage,
        knockback_horizontal: value["knockback_modifiers"]["horizontal_power"]
            .as_f64()
            .unwrap_or(0.4125),
        knockback_vertical: value["knockback_modifiers"]["vertical_power"]
            .as_f64()
            .unwrap_or(0.09),
        hit_sound: value["sound_settings"]["hit_sound"]
            .as_str()
            .map(str::to_owned),
        push_sound: value["sound_settings"]["push_sound"]
            .as_str()
            .map(str::to_owned),
    }
}

/// Load every `data/<namespace>/sulfur_cube_archetype/<name>.json`
/// in the bundle, keyed by `<namespace>:<name>`.
fn load_sulfur_archetypes(root: &Path) -> HashMap<String, SulfurArchetype> {
    let mut archetypes = HashMap::new();
    let Ok(namespaces) = fs::read_dir(root.join("data")) else {
        return archetypes;
    };
    for namespace in namespaces.flatten() {
        let dir = namespace.path().join("sulfur_cube_archetype");
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let namespace = namespace.file_name().to_string_lossy().into_owned();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if let Ok(value) = horizon_world::json_file::read(&path) {
                archetypes.insert(
                    format!("{namespace}:{name}"),
                    parse_sulfur_archetype(&value),
                );
            }
        }
    }
    archetypes
}

/// One structure `spawn_overrides` entry: `bounding_box` is `full`
/// (whole structure box) or `piece` (inside one piece).
#[derive(Clone, Debug)]
pub(crate) struct StructureSpawnOverride {
    pub(crate) full_box: bool,
    pub(crate) spawns: Vec<BiomeSpawn>,
}

/// One `spawn_costs` entry: point charge and the energy budget a new
/// spawn's potential change must stay under.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpawnCost {
    pub(crate) charge: f64,
    pub(crate) energy_budget: f64,
}

/// One `spawns_by_category` entry: weighted kind with a pack count
/// (fixed or uniform range in the datapack).
#[derive(Clone, Debug)]
pub(crate) struct BiomeSpawn {
    pub(crate) kind: String,
    pub(crate) weight: u32,
    pub(crate) min_count: u32,
    pub(crate) max_count: u32,
}

/// One weighted spawn entry (`type`/`weight`/`count`), shared by
/// biome lists and structure overrides. Count is a bare number or a
/// uniform range object.
fn parse_spawn_entry(entry: &serde_json::Value) -> Option<BiomeSpawn> {
    let kind = entry["type"].as_str()?;
    let weight = entry["weight"].as_u64().unwrap_or(0) as u32;
    if weight == 0 {
        return None;
    }
    let (min_count, max_count) = match &entry["count"] {
        serde_json::Value::Number(count) => {
            let count = count.as_u64().unwrap_or(1) as u32;
            (count, count)
        }
        count => (
            count["min_inclusive"].as_u64().unwrap_or(1) as u32,
            count["max_inclusive"].as_u64().unwrap_or(1) as u32,
        ),
    };
    Some(BiomeSpawn {
        kind: kind.to_owned(),
        weight,
        min_count: min_count.max(1),
        max_count: max_count.max(min_count.max(1)),
    })
}

/// Parse `worldgen/structures.json` (structure name -> JSON string)
/// into the `spawn_overrides` table. Structures without overrides
/// are absent; a category present with an empty spawn list is kept,
/// because vanilla spawns nothing of that category inside.
fn parse_structure_spawn_overrides(
    value: &serde_json::Value,
) -> HashMap<String, HashMap<String, StructureSpawnOverride>> {
    let mut structures = HashMap::new();
    let Some(entries) = value.as_object() else {
        return structures;
    };
    for (structure, encoded) in entries {
        let Some(text) = encoded.as_str() else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let Some(categories) = parsed["spawn_overrides"].as_object() else {
            continue;
        };
        if categories.is_empty() {
            continue;
        }
        let mut by_category = HashMap::new();
        for (category, override_entry) in categories {
            by_category.insert(
                category.clone(),
                StructureSpawnOverride {
                    full_box: override_entry["bounding_box"].as_str() == Some("full"),
                    spawns: override_entry["spawns"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(parse_spawn_entry)
                        .collect(),
                },
            );
        }
        structures.insert(structure.clone(), by_category);
    }
    structures
}

/// Parse `worldgen/biomes.json` (biome name -> JSON string) into the
/// natural-spawn lists. Biomes without the attribute (or with empty
/// categories, like deep_dark) keep an empty list: vanilla spawns
/// nothing there, which callers must not confuse with "no data" —
/// `None` from `biome_spawn_list` means no data, `Some(&[])` means
/// the datapack list is really empty.
fn parse_biome_spawns(
    value: &serde_json::Value,
) -> (
    HashMap<String, HashMap<String, Vec<BiomeSpawn>>>,
    HashMap<String, HashMap<String, SpawnCost>>,
) {
    let mut biomes = HashMap::new();
    let mut all_costs = HashMap::new();
    let Some(entries) = value.as_object() else {
        return (biomes, all_costs);
    };
    for (biome, encoded) in entries {
        let Some(text) = encoded.as_str() else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let Some(categories) = parsed["attributes"]["minecraft:gameplay/natural_mob_spawns"]
            ["argument"]["spawns_by_category"]
            .as_object()
        else {
            continue;
        };
        let mut costs = HashMap::new();
        if let Some(entries) =
            parsed["attributes"]["minecraft:gameplay/natural_mob_spawns"]["argument"]["spawn_costs"]
                .as_object()
        {
            for (kind, cost) in entries {
                if let (Some(charge), Some(energy_budget)) =
                    (cost["charge"].as_f64(), cost["energy_budget"].as_f64())
                {
                    costs.insert(
                        kind.clone(),
                        SpawnCost {
                            charge,
                            energy_budget,
                        },
                    );
                }
            }
        }
        if !costs.is_empty() {
            all_costs.insert(biome.clone(), costs);
        }
        let mut by_category = HashMap::new();
        for (category, list) in categories {
            let spawns = list
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(parse_spawn_entry)
                .collect();
            by_category.insert(category.clone(), spawns);
        }
        biomes.insert(biome.clone(), by_category);
    }
    (biomes, all_costs)
}

/// The world's data packs as a [`PackOverlay`]: every JSON file under
/// `<world>/datapacks/*/data/<ns>/` for the kinds the content tables merge
/// (loot tables, item modifiers, predicates, recipes, advancements,
/// damage types and tags), keyed `<kind>/<ns>:<path>` with each id's files
/// in pack order. Packs sort by folder name, the same order the function
/// reader uses (vanilla orders by the enabled pack list; pack metadata is
/// not modelled). Zip packs are not read, matching the function reader.
fn world_datapack_overlay(world_root: &Path) -> Vec<(String, Vec<Vec<u8>>)> {
    const KINDS: [&str; 6] = [
        "loot_table",
        "item_modifier",
        "predicate",
        "recipe",
        "advancement",
        "damage_type",
    ];
    fn collect(dir: &Path, prefix: &str, key_prefix: &str, out: &mut Vec<(String, Vec<Vec<u8>>)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if path.is_dir() {
                collect(&path, &format!("{prefix}{name}/"), key_prefix, out);
            } else if let Some(stem) = name.strip_suffix(".json") {
                if let Ok(bytes) = fs::read(&path) {
                    let key = format!("{key_prefix}{prefix}{stem}");
                    match out.iter_mut().find(|(existing, _)| *existing == key) {
                        Some((_, files)) => files.push(bytes),
                        None => out.push((key, vec![bytes])),
                    }
                }
            }
        }
    }
    let mut packs: Vec<_> = fs::read_dir(world_root.join("datapacks"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default();
    packs.sort();
    let mut overlay = Vec::new();
    for pack in &packs {
        let data = pack.join("data");
        let Ok(namespaces) = fs::read_dir(&data) else {
            continue;
        };
        let mut namespaces: Vec<_> = namespaces
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .collect();
        namespaces.sort_by_key(|entry| entry.file_name());
        for namespace in namespaces {
            let Some(ns) = namespace.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            for kind in KINDS {
                collect(
                    &namespace.path().join(kind),
                    "",
                    &format!("{kind}/{ns}:"),
                    &mut overlay,
                );
            }
            // Tag files key as `tags/<ns>:<registry>/<path>`, the shape
            // `PackOverlay::tag_kind` reads back.
            collect(
                &namespace.path().join("tags"),
                "",
                &format!("tags/{ns}:"),
                &mut overlay,
            );
        }
    }
    overlay
}

/// Load only gameplay resources. Client model bindings, textures, fonts, audio,
/// shaders and other presentation assets are deliberately not read here.
pub(crate) fn load(root: &Path) -> Result<ServerResources, String> {
    load_with_world(root, None)
}

/// [`load`] with the world's data packs layered over the bundle's data
/// (loot tables, predicates, tags, recipes, advancements, damage types),
/// as vanilla's pack stack does. Without a world the bundle stands alone.
pub(crate) fn load_with_world(
    root: &Path,
    world_root: Option<&Path>,
) -> Result<ServerResources, String> {
    let overlay_files = world_root.map(world_datapack_overlay).unwrap_or_default();
    let overlay = PackOverlay {
        files: &overlay_files,
    };
    // The legacy datafix tables live in the prepared bundle; without this the
    // fixer falls back to a checkout-relative path that a deployed server
    // does not have.
    horizon_world::datafix::set_resources(root);
    if !root.is_dir() {
        return Err(format!(
            "server resource directory does not exist: {}",
            root.display()
        ));
    }

    let registry: &'static BlockRegistry = Box::leak(Box::new(
        load_registry(root).map_err(|error| format!("load block registry: {error}"))?,
    ));
    crate::status::boot_phase("resources: block registry");
    let light_occlusion = crate::light::LightOcclusion::load(root)?;
    if light_occlusion.state_count() != registry.len() {
        return Err(format!(
            "light-occlusion.json has {} states but facts.json has {}",
            light_occlusion.state_count(),
            registry.len()
        ));
    }
    crate::status::boot_phase("resources: light occlusion");
    // The three heavy independent loads (behaviours, worldgen data,
    // loot) run in parallel: measured 2026-12-30 they were ~1.8s,
    // ~3.2s and ~1.3s of a ~6.7s resources load on the saved-world
    // boot. Each only reads the bundle and the leaked registry.
    let (behaviours, worldgen, loot, biome_spawns, biome_spawn_costs, structure_spawn_overrides) =
        std::thread::scope(|scope| {
            // One behaviours load for both consumers: worldgen used to load
            // its own copy, parsing gameplay-facts.json twice in parallel
            // (~3s each, measured 2026-12-30). The behaviours thread sends
            // the shared Arc over; worldgen's other reads run meanwhile.
            let (behaviours_tx, behaviours_rx) = std::sync::mpsc::channel();
            let behaviours = scope.spawn(move || {
                let loaded = Behaviours::load(registry, root)
                    .map(Arc::new)
                    .map_err(|error| format!("load vanilla block behaviours: {error}"));
                let _ = behaviours_tx.send(loaded.as_ref().ok().cloned());
                crate::status::boot_phase("resources: behaviours thread done");
                loaded
            });
            let worldgen = scope.spawn(move || {
                let loaded = GeneratorData::load_with_shared_behaviours(
                    &root.join("worldgen"),
                    registry,
                    behaviours_rx,
                )
                .map_err(|error| format!("load vanilla worldgen resources: {error}"));
                crate::status::boot_phase("resources: worldgen thread done");
                loaded
            });
            let loot = scope.spawn(|| {
                let loaded = LootData::load(root, &overlay)
                    .map_err(|error| format!("load vanilla item defaults and loot data: {error}"));
                crate::status::boot_phase("resources: loot thread done");
                loaded
            });
            // Spawn tables re-parse worldgen JSON the generator also reads;
            // they are independent, so they ride the same parallel scope
            // instead of adding their parse time after loot.
            let biome_spawns = scope.spawn(|| {
                let loaded = horizon_world::json_file::read(&root.join("worldgen/biomes.json"))
                    .map(|value| parse_biome_spawns(&value))
                    .unwrap_or_default();
                crate::status::boot_phase("resources: biome spawns thread done");
                loaded
            });
            let structure_spawn_overrides = scope.spawn(|| {
                let loaded = horizon_world::json_file::read(&root.join("worldgen/structures.json"))
                    .map(|value| parse_structure_spawn_overrides(&value))
                    .unwrap_or_default();
                crate::status::boot_phase("resources: structure spawns thread done");
                loaded
            });
            fn join<T>(
                handle: std::thread::ScopedJoinHandle<'_, Result<T, String>>,
            ) -> Result<T, String> {
                handle
                    .join()
                    .map_err(|_| "resource load thread panicked".to_owned())?
            }
            let (biome_spawns, biome_spawn_costs) = biome_spawns
                .join()
                .map_err(|_| "resource load thread panicked".to_owned())?;
            let structure_spawn_overrides = structure_spawn_overrides
                .join()
                .map_err(|_| "resource load thread panicked".to_owned())?;
            Ok::<_, String>((
                join(behaviours)?,
                join(worldgen)?,
                join(loot)?,
                biome_spawns,
                biome_spawn_costs,
                structure_spawn_overrides,
            ))
        })?;
    crate::status::boot_phase("resources: behaviours+worldgen+loot (parallel)");
    // Live configured/placed features for block behaviour (sapling and
    // fungus growth, bone meal) and `/place feature`: decoded lazily by
    // name from the same worldgen bundle, as the reference installs them.
    // A bundle without feature resources leaves them unavailable instead
    // of failing the boot.
    match LiveFeatures::new(&worldgen) {
        Ok(Some(features)) => {
            behaviours.set_live_features(Arc::new(features));
        }
        Ok(None) => {}
        Err(error) => {
            return Err(format!("load live features: {error}"));
        }
    }
    crate::status::boot_phase("resources: live features");
    let movement_path = root.join("movement-properties.nbt");
    let movement_bytes = fs::read(&movement_path)
        .map_err(|error| format!("read {}: {error}", movement_path.display()))?;
    let (movement_tag, consumed) = nbt::read_named(&movement_bytes, Limits::default())
        .map_err(|error| format!("decode movement properties: {error}"))?;
    if consumed != movement_bytes.len() {
        return Err(format!(
            "movement properties have {} trailing bytes",
            movement_bytes.len() - consumed
        ));
    }
    let movement = MovementProperties::from_nbt(&movement_tag.tag, registry)
        .map_err(|error| format!("load vanilla movement properties: {error}"))?;
    let landing_path = root.join("landing-definitions.json");
    let landing_json = horizon_world::json_file::read(&landing_path)
        .map_err(|error| format!("read {}: {error}", landing_path.display()))?;
    let landing_definitions = parse_landing_definitions(&landing_json)?;
    let landing = BlockLandingRegistry::new(&movement, &landing_definitions)
        .map_err(|error| format!("load vanilla block landing callbacks: {error}"))?;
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
    let collisions = Arc::new(
        BlockCollisionRegistry::new(Arc::new(cached_collisions))
            .map_err(|error| format!("prepare contextual block collision registry: {error}"))?,
    );
    crate::status::boot_phase("resources: movement/landing/collision");
    let synchronized_registries = RegistryBundle::load(root)?;
    crate::status::boot_phase("resources: synchronized registries");
    let builtin_registries = Builtin::load(&root.join("registries.json"))
        .map_err(|error| format!("load vanilla built-in registries: {error}"))?;
    let item_ids = builtin_registries
        .get("minecraft:item")
        .filter(|ids| !ids.names.is_empty())
        .cloned()
        .ok_or("registries.json has no built-in minecraft:item IDs")?;
    let mob_effect_ids = builtin_registries
        .get("minecraft:mob_effect")
        .filter(|ids| !ids.names.is_empty())
        .cloned()
        .ok_or("registries.json has no built-in minecraft:mob_effect IDs")?;
    let sound_event_ids = builtin_registries
        .get("minecraft:sound_event")
        .filter(|ids| !ids.names.is_empty())
        .cloned()
        .ok_or("registries.json has no built-in minecraft:sound_event IDs")?;
    for name in [
        "minecraft:block.honey_block.slide",
        "minecraft:block.honey_block.fall",
        "minecraft:entity.generic.small_fall",
        "minecraft:entity.generic.big_fall",
    ] {
        if sound_event_ids.id(name).is_none() {
            return Err(format!(
                "registries.json has no required sound event {name}"
            ));
        }
    }
    let item_defaults: serde_json::Value = horizon_world::json_file::read(&root.join("items.json"))
        .map_err(|error| format!("load item default components: {error}"))?;
    let mut consumable_items = HashMap::new();
    let defaults = item_defaults
        .as_object()
        .ok_or("items.json must contain an item component object")?;
    for (name, components) in defaults {
        // Some items are consumable without being food (milk buckets), while
        // food components can exist for breeding without a player consumable.
        let Some(consumable) = components.get("minecraft:consumable") else {
            continue;
        };
        let item_id = item_ids
            .id(name)
            .ok_or_else(|| format!("food item {name} has no built-in item ID"))?;
        let food = components.get("minecraft:food");
        let nutrition = food
            .map(|food| {
                food["nutrition"]
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .ok_or_else(|| format!("food item {name} has invalid nutrition"))
            })
            .transpose()?;
        let saturation = food
            .map(|food| {
                food["saturation"]
                    .as_f64()
                    .map(|value| value as f32)
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| format!("food item {name} has invalid saturation"))
            })
            .transpose()?;
        let can_always_eat = food
            .and_then(|food| food["can_always_eat"].as_bool())
            .unwrap_or(true);
        let consume_seconds = consumable["consume_seconds"].as_f64().unwrap_or(1.6) as f32;
        if !consume_seconds.is_finite() {
            return Err(format!("food item {name} has invalid consumable duration"));
        }
        let consume_ticks = (consume_seconds * 20.0) as i32;
        let is_drink = consumable["animation"].as_str() == Some("drink");
        let default_sound = if is_drink {
            "minecraft:entity.generic.drink"
        } else {
            "minecraft:entity.generic.eat"
        };
        let sound_value = consumable
            .get("sound")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let sound = parse_sound_event(&sound_value, default_sound, &sound_event_ids, name)?;
        let has_consume_particles = consumable["has_consume_particles"]
            .as_bool()
            .unwrap_or(true);
        let remainder = components
            .get("minecraft:use_remainder")
            .and_then(|remainder| remainder["id"].as_str())
            .map(|remainder| {
                let item_id = item_ids.id(remainder).ok_or_else(|| {
                    format!("food item {name} has unknown remainder item {remainder}")
                })?;
                let count = components["minecraft:use_remainder"]["count"]
                    .as_i64()
                    .map(i32::try_from)
                    .transpose()
                    .map_err(|_| format!("food item {name} has invalid remainder count"))?
                    .unwrap_or(1);
                if count <= 0 {
                    return Err(format!("food item {name} has nonpositive remainder count"));
                }
                Ok((item_id, count))
            })
            .transpose()?;
        let effects = parse_consume_effects(
            consumable.get("on_consume_effects"),
            &mob_effect_ids,
            &sound_event_ids,
            name,
        )?;
        consumable_items.insert(
            item_id,
            ConsumableItem {
                nutrition,
                saturation,
                can_always_eat,
                consume_ticks,
                is_drink,
                sound,
                has_consume_particles,
                remainder,
                effects,
            },
        );
    }
    let dynamic_registries = synchronized_registries.dynamic_registries();
    let mending_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:mending");
    let unbreaking_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:unbreaking");
    let respiration_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:respiration");
    let protection_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:protection");
    let fire_protection_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:fire_protection");
    let blast_protection_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:blast_protection");
    let projectile_protection_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:projectile_protection");
    let feather_falling_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:feather_falling");
    let frost_walker_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:frost_walker");
    let efficiency_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:efficiency");
    let aqua_affinity_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:aqua_affinity");
    let infinity_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:infinity");
    let loyalty_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:loyalty");
    let quick_charge_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:quick_charge");
    let multishot_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:multishot");
    let channeling_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:channeling");
    let density_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:density");
    let wind_burst_enchantment_id =
        dynamic_registries.id("minecraft:enchantment", "minecraft:wind_burst");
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
    let damage_sources = horizon_world::damage_source::Catalog::load(root, &overlay)
        .map_err(|error| format!("load vanilla damage types and tags: {error}"))?;
    for name in [
        "minecraft:fall",
        "minecraft:stalagmite",
        "minecraft:starve",
        "minecraft:in_wall",
        "minecraft:out_of_world",
        "minecraft:in_fire",
        "minecraft:on_fire",
        "minecraft:lava",
        "minecraft:drown",
        "minecraft:cactus",
        "minecraft:campfire",
        "minecraft:hot_floor",
        "minecraft:sweet_berry_bush",
        "minecraft:freeze",
    ] {
        if damage_sources.id(name).is_none() {
            return Err(format!("damage resources have no required type {name}"));
        }
    }
    crate::status::boot_phase("resources: items/attributes/damage");
    let suffocation = bind_suffocation(&collisions, registry, &loot)?;
    if !loot.has_table("minecraft:blocks/stone") {
        return Err(
            "server data bundle is missing the vanilla minecraft:blocks/stone loot table".into(),
        );
    }

    crate::status::boot_phase("resources: loot/suffocation/spawns");
    let light_tables = crate::light::LightTables::build(registry, &behaviours);
    let painting_variants = synchronized_registries.painting_variants();
    Ok(ServerResources {
        registry,
        behaviours,
        landing,
        collisions,
        suffocation,
        worldgen,
        synchronized_registries,
        builtin_registries,
        item_ids,
        item_defaults,
        mob_effect_ids,
        dynamic_registries,
        consumable_items,
        mending_enchantment_id,
        unbreaking_enchantment_id,
        respiration_enchantment_id,
        protection_enchantment_id,
        fire_protection_enchantment_id,
        blast_protection_enchantment_id,
        projectile_protection_enchantment_id,
        feather_falling_enchantment_id,
        frost_walker_enchantment_id,
        efficiency_enchantment_id,
        aqua_affinity_enchantment_id,
        infinity_enchantment_id,
        loyalty_enchantment_id,
        quick_charge_enchantment_id,
        multishot_enchantment_id,
        channeling_enchantment_id,
        density_enchantment_id,
        wind_burst_enchantment_id,
        player_max_health,
        player_attributes,
        player_float_ids,
        damage_sources,
        saved_item_nbt,
        loot,
        light_occlusion,
        light_tables,
        painting_variants,
        biome_spawns,
        biome_spawn_costs,
        structure_spawn_overrides,
        sulfur_archetypes: load_sulfur_archetypes(root),
    })
}

fn bind_suffocation(
    collisions: &Arc<BlockCollisionRegistry<'static>>,
    registry: &'static BlockRegistry,
    loot: &LootData,
) -> Result<SuffocationRegistry<'static>, String> {
    use SuffocationDefinition::*;

    let mut definitions = BTreeMap::new();
    let mut causes_suffocation = BTreeSet::new();
    for index in 0..registry.len() {
        let state = registry
            .state(horizon_world::registry::BlockStateId(index as u32))
            .ok_or("block registry has a gap while binding suffocation")?;
        if definitions.contains_key(&state.name) {
            continue;
        }
        if loot.in_tag("block", "minecraft:causes_suffocation", &state.name) {
            causes_suffocation.insert(state.name.clone());
        }
        let definition = match state.name.strip_prefix("minecraft:") {
            Some("dirt_path" | "farmland" | "mud" | "soul_sand") => Always,
            Some("piston" | "sticky_piston") => NotExtendedPiston,
            Some("mangrove_roots" | "moving_piston") => Never,
            Some(name)
                if name.ends_with("_leaves")
                    || name == "glass"
                    || name == "tinted_glass"
                    || name.ends_with("_stained_glass")
                    || name == "copper_grate"
                    || name.ends_with("_copper_grate") =>
            {
                Never
            }
            Some(name) if name == "shulker_box" || name.ends_with("_shulker_box") => ClosedShulker,
            _ => TaggedFullCollision,
        };
        definitions.insert(state.name.clone(), definition);
    }
    SuffocationRegistry::new(collisions.clone(), &definitions, &causes_suffocation)
        .map_err(|error| format!("bind vanilla block suffocation rules: {error}"))
}

fn parse_landing_definitions(
    value: &serde_json::Value,
) -> Result<BTreeMap<String, horizon_world::block_landing::LandingDefinition>, String> {
    use horizon_world::block_landing::{FallDefinition, LandingDefinition};

    let blocks = value
        .as_object()
        .filter(|blocks| !blocks.is_empty())
        .ok_or("landing-definitions.json must be a non-empty block object")?;
    let mut definitions = BTreeMap::new();
    for (name, data) in blocks {
        let fall_name = data["fall"]
            .as_str()
            .ok_or_else(|| format!("landing definition for {name} has no fall owner"))?;
        let fall = match fall_name {
            "Block" => FallDefinition::Default,
            "HayBlock" => FallDefinition::Hay,
            "HoneyBlock" => FallDefinition::Honey {
                volume: parse_exported_float(&data["volume"], name, "volume")?,
                pitch: parse_exported_float(&data["pitch"], name, "pitch")?,
            },
            "SlimeBlock" => FallDefinition::Slime,
            "PowderSnowBlock" => FallDefinition::PowderSnow,
            "PointedDripstoneBlock" => FallDefinition::PointedDripstone,
            "FarmlandBlock" => FallDefinition::Farmland {
                base_block: data["base"]
                    .as_str()
                    .ok_or_else(|| format!("farmland landing definition for {name} has no base"))?
                    .to_owned(),
            },
            "TurtleEggBlock" => FallDefinition::TurtleEgg,
            _ => {
                return Err(format!(
                    "unsupported landing fall owner {fall_name} for {name}"
                ));
            }
        };
        let shelf_mushroom_bounce = data["bounce"]
            .as_bool()
            .ok_or_else(|| format!("landing definition for {name} has no bounce flag"))?;
        definitions.insert(
            name.clone(),
            LandingDefinition {
                fall,
                shelf_mushroom_bounce,
            },
        );
    }
    Ok(definitions)
}

fn parse_exported_float(
    value: &serde_json::Value,
    block: &str,
    field: &str,
) -> Result<f32, String> {
    let bits = value
        .as_str()
        .ok_or_else(|| format!("landing {field} for {block} must be hexadecimal float bits"))?;
    if bits.len() != 8 || !bits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "landing {field} for {block} must contain exactly 8 hexadecimal digits"
        ));
    }
    let bits = u32::from_str_radix(bits, 16)
        .map_err(|_| format!("landing {field} for {block} has invalid float bits"))?;
    let parsed = f32::from_bits(bits);
    if !parsed.is_finite() {
        return Err(format!("landing {field} for {block} is not finite"));
    }
    Ok(parsed)
}

impl ServerResources {
    /// Datapack spawn list for a biome/category, or `None` when the
    /// bundle has no spawn data for that biome at all.
    pub(crate) fn biome_spawn_list(&self, biome: &str, category: &str) -> Option<&[BiomeSpawn]> {
        self.biome_spawns
            .get(biome)?
            .get(category)
            .map(Vec::as_slice)
    }

    /// Datapack spawn cost for a kind in a biome, if any.
    pub(crate) fn spawn_cost(&self, biome: &str, kind: &str) -> Option<SpawnCost> {
        self.biome_spawn_costs.get(biome)?.get(kind).copied()
    }

    /// Datapack spawn override for a structure/category, if any.
    pub(crate) fn structure_spawn_override(
        &self,
        structure: &str,
        category: &str,
    ) -> Option<&StructureSpawnOverride> {
        self.structure_spawn_overrides.get(structure)?.get(category)
    }

    /// Datapack sulfur cube archetype definition by short name
    /// (`hot`) or full id (`minecraft:hot`), if the bundle has it.
    pub(crate) fn sulfur_archetype(&self, name: &str) -> Option<&SulfurArchetype> {
        if name.contains(':') {
            self.sulfur_archetypes.get(name)
        } else {
            self.sulfur_archetypes.get(&format!("minecraft:{name}"))
        }
    }

    pub(crate) fn mob_effect_name(&self, id: i32) -> Option<&str> {
        self.mob_effect_ids.name(id)
    }

    /// Default attribute base for an entity kind from `attributes.json`
    /// (the official runtime export), e.g. a zombie's max health.
    pub(crate) fn entity_attribute_default(&self, kind: &str, attribute: &str) -> Option<f64> {
        let id = self.player_attributes.id(attribute)?;
        self.player_attributes.default_base(kind, id)
    }
}

fn parse_consume_effects(
    value: Option<&serde_json::Value>,
    mob_effect_ids: &Ids,
    sound_event_ids: &Ids,
    item_name: &str,
) -> Result<Vec<ConsumeEffect>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let effects = value
        .as_array()
        .ok_or_else(|| format!("consumable effects for {item_name} must be an array"))?;
    effects
        .iter()
        .map(|effect| {
            let kind = effect["type"]
                .as_str()
                .ok_or_else(|| format!("consumable effect for {item_name} has no type"))?;
            match kind {
                "minecraft:apply_effects" => {
                    let specs = effect["effects"].as_array().ok_or_else(|| {
                        format!("apply_effects for {item_name} has no effect list")
                    })?;
                    let effects = specs
                        .iter()
                        .map(|spec| {
                            let name = spec["id"].as_str().ok_or_else(|| {
                                format!("status effect for {item_name} has no ID")
                            })?;
                            let id = mob_effect_ids.id(name).ok_or_else(|| {
                                format!("status effect {name} for {item_name} is unknown")
                            })?;
                            parse_status_effect_spec(spec, id, name, item_name, 0)
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    let probability = effect["probability"].as_f64().unwrap_or(1.0) as f32;
                    if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
                        return Err(format!(
                            "apply_effects for {item_name} has invalid probability {probability}"
                        ));
                    }
                    Ok(ConsumeEffect::ApplyStatus {
                        effects,
                        probability,
                    })
                }
                "minecraft:remove_effects" => {
                    let names: Vec<&str> = match &effect["effects"] {
                        serde_json::Value::String(name) if name.starts_with('#') => {
                            return Ok(ConsumeEffect::RemoveStatus(StatusEffectSet::Tag(
                                normalize_tag_name(name),
                            )));
                        }
                        serde_json::Value::String(name) => vec![name],
                        serde_json::Value::Array(names) => names
                            .iter()
                            .map(|name| {
                                name.as_str().ok_or_else(|| {
                                    format!("remove_effects for {item_name} has an invalid ID")
                                })
                            })
                            .collect::<Result<_, _>>()?,
                        _ => {
                            return Err(format!(
                                "remove_effects for {item_name} has no effect ID(s)"
                            ));
                        }
                    };
                    let ids = names
                        .into_iter()
                        .map(|name| {
                            mob_effect_ids.id(name).ok_or_else(|| {
                                format!("status effect {name} for {item_name} is unknown")
                            })
                        })
                        .collect::<Result<_, _>>()?;
                    Ok(ConsumeEffect::RemoveStatus(StatusEffectSet::Ids(ids)))
                }
                "minecraft:clear_all_effects" => Ok(ConsumeEffect::ClearStatus),
                "minecraft:play_sound" => {
                    let name = effect["sound"]
                        .as_str()
                        .ok_or_else(|| format!("play_sound for {item_name} has no sound ID"))?;
                    let id = sound_event_ids
                        .id(name)
                        .ok_or_else(|| format!("sound event {name} for {item_name} is unknown"))?;
                    Ok(ConsumeEffect::PlaySound(SoundEventRef::Registry(id)))
                }
                "minecraft:teleport_randomly" => {
                    let diameter = effect["diameter"].as_f64().unwrap_or(16.0) as f32;
                    if !diameter.is_finite() || diameter < 0.0 {
                        return Err(format!(
                            "teleport_randomly for {item_name} has invalid diameter {diameter}"
                        ));
                    }
                    Ok(ConsumeEffect::TeleportRandomly {
                        diameter,
                        directional_particles: effect["directional_particles"]
                            .as_bool()
                            .unwrap_or(false),
                    })
                }
                _ => Err(format!(
                    "unsupported consumable effect {kind} on {item_name}"
                )),
            }
        })
        .collect()
}

fn parse_sound_event(
    value: &serde_json::Value,
    default: &str,
    sound_ids: &Ids,
    item_name: &str,
) -> Result<SoundEventRef, String> {
    let (name, fixed_range, direct) = match value {
        serde_json::Value::String(name) => (name.as_str(), None, false),
        serde_json::Value::Object(sound) => {
            let name = sound
                .get("sound_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(default);
            let range = sound
                .get("range")
                .and_then(serde_json::Value::as_f64)
                .map(|value| value as f32);
            if range.is_some_and(|value| !value.is_finite() || value < 0.0) {
                return Err(format!("consumable sound range for {item_name} is invalid"));
            }
            (name, range, true)
        }
        _ => (default, None, false),
    };
    let id = sound_ids
        .id(name)
        .ok_or_else(|| format!("consumable sound {name} for {item_name} is unknown"))?;
    if direct {
        Ok(SoundEventRef::Direct {
            name: name.to_owned(),
            fixed_range,
        })
    } else {
        Ok(SoundEventRef::Registry(id))
    }
}

fn normalize_tag_name(name: &str) -> String {
    let name = name.strip_prefix('#').unwrap_or(name);
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

fn parse_status_effect_spec(
    spec: &serde_json::Value,
    id: i32,
    name: &str,
    item_name: &str,
    depth: usize,
) -> Result<StatusEffectSpec, String> {
    if depth > 64 {
        return Err(format!(
            "status effect {name} for {item_name} is nested too deeply"
        ));
    }
    let duration = spec["duration"]
        .as_i64()
        .map(i32::try_from)
        .transpose()
        .map_err(|_| format!("status effect {name} for {item_name} has invalid duration"))?
        .unwrap_or(-1);
    let amplifier = spec["amplifier"]
        .as_i64()
        .map(i32::try_from)
        .transpose()
        .map_err(|_| format!("status effect {name} for {item_name} has invalid amplifier"))?
        .unwrap_or(0)
        .clamp(0, 255);
    if duration == 0 || duration < -1 {
        return Err(format!(
            "status effect {name} for {item_name} has invalid duration {duration}"
        ));
    }
    let hidden = spec
        .get("hidden_effect")
        .filter(|value| !value.is_null())
        .map(|value| parse_status_effect_spec(value, id, name, item_name, depth + 1))
        .transpose()?
        .map(Box::new);
    Ok(StatusEffectSpec {
        id,
        name: name.to_owned(),
        duration,
        amplifier,
        ambient: spec["ambient"].as_bool().unwrap_or(false),
        show_particles: spec["show_particles"].as_bool().unwrap_or(true),
        show_icon: spec["show_icon"].as_bool().unwrap_or(true),
        hidden,
    })
}

#[cfg(test)]
mod landing_definition_tests {
    use super::*;
    use horizon_world::block_landing::FallDefinition;

    #[test]
    fn landing_definitions_decode_all_vanilla_owner_families() {
        let honey_volume = format!("{:08x}", 1.25f32.to_bits());
        let honey_pitch = format!("{:08x}", 0.8f32.to_bits());
        let json = serde_json::json!({
            "minecraft:stone": {"fall": "Block", "bounce": false},
            "minecraft:hay_block": {"fall": "HayBlock", "bounce": false},
            "minecraft:honey_block": {
                "fall": "HoneyBlock", "bounce": false,
                "volume": honey_volume, "pitch": honey_pitch
            },
            "minecraft:slime_block": {"fall": "SlimeBlock", "bounce": false},
            "minecraft:powder_snow": {"fall": "PowderSnowBlock", "bounce": false},
            "minecraft:pointed_dripstone": {"fall": "PointedDripstoneBlock", "bounce": false},
            "minecraft:farmland": {
                "fall": "FarmlandBlock", "bounce": false, "base": "minecraft:dirt"
            },
            "minecraft:turtle_egg": {"fall": "TurtleEggBlock", "bounce": false},
            "minecraft:shelf_mushroom": {"fall": "Block", "bounce": true}
        });
        let definitions = parse_landing_definitions(&json).unwrap();
        assert!(matches!(
            definitions["minecraft:stone"].fall,
            FallDefinition::Default
        ));
        assert!(matches!(
            definitions["minecraft:hay_block"].fall,
            FallDefinition::Hay
        ));
        assert!(matches!(
            definitions["minecraft:slime_block"].fall,
            FallDefinition::Slime
        ));
        assert!(matches!(
            definitions["minecraft:powder_snow"].fall,
            FallDefinition::PowderSnow
        ));
        assert!(matches!(
            definitions["minecraft:pointed_dripstone"].fall,
            FallDefinition::PointedDripstone
        ));
        assert!(matches!(
            definitions["minecraft:turtle_egg"].fall,
            FallDefinition::TurtleEgg
        ));
        assert!(definitions["minecraft:shelf_mushroom"].shelf_mushroom_bounce);
        assert!(matches!(
            definitions["minecraft:farmland"].fall,
            FallDefinition::Farmland { ref base_block } if base_block == "minecraft:dirt"
        ));
        assert!(matches!(
            definitions["minecraft:honey_block"].fall,
            FallDefinition::Honey { volume, pitch }
                if volume == 1.25 && (pitch - 0.8).abs() < 1.0e-6
        ));
    }

    #[test]
    fn landing_definitions_reject_unknown_owners_and_nonfinite_sound_values() {
        let missing_owner = serde_json::json!({
            "minecraft:stone": {"bounce": false}
        });
        assert!(
            parse_landing_definitions(&missing_owner)
                .unwrap_err()
                .contains("no fall owner")
        );

        let unknown = serde_json::json!({
            "minecraft:custom": {"fall": "UnexpectedBlock", "bounce": false}
        });
        assert!(
            parse_landing_definitions(&unknown)
                .unwrap_err()
                .contains("unsupported landing fall owner")
        );

        let nonfinite = serde_json::json!({
            "minecraft:honey_block": {
                "fall": "HoneyBlock", "bounce": false,
                "volume": "7f800000", "pitch": "3f800000"
            }
        });
        assert!(
            parse_landing_definitions(&nonfinite)
                .unwrap_err()
                .contains("not finite")
        );

        let malformed_bits = serde_json::json!({
            "minecraft:honey_block": {
                "fall": "HoneyBlock", "bounce": false,
                "volume": "3f80", "pitch": "3f800000"
            }
        });
        assert!(
            parse_landing_definitions(&malformed_bits)
                .unwrap_err()
                .contains("exactly 8 hexadecimal digits")
        );

        let missing_bounce = serde_json::json!({
            "minecraft:stone": {"fall": "Block"}
        });
        assert!(
            parse_landing_definitions(&missing_bounce)
                .unwrap_err()
                .contains("no bounce flag")
        );
    }

    #[test]
    fn biome_spawns_parse_datapack_categories_and_counts() {
        let plains = serde_json::json!({
            "attributes": {"minecraft:gameplay/natural_mob_spawns": {"argument": {
                "spawn_costs": {"minecraft:enderman": {"charge": 1.0, "energy_budget": 0.12}},
                "spawns_by_category": {
                    "monster": [
                        {"type": "minecraft:zombie", "weight": 90, "count": 4},
                        {"type": "minecraft:enderman", "weight": 10,
                         "count": {"type": "minecraft:uniform",
                                   "min_inclusive": 1, "max_inclusive": 4}}
                    ],
                    "creature": []
                }
            }}}
        })
        .to_string();
        let value = serde_json::json!({"minecraft:plains": plains, "minecraft:the_void": "{}"});
        let (spawns, costs) = parse_biome_spawns(&value);
        let cost = costs["minecraft:plains"]["minecraft:enderman"];
        assert_eq!((cost.charge, cost.energy_budget), (1.0, 0.12));
        let monster = &spawns["minecraft:plains"]["monster"];
        assert_eq!(monster.len(), 2);
        assert_eq!(
            (
                monster[0].kind.as_str(),
                monster[0].weight,
                monster[0].min_count,
                monster[0].max_count
            ),
            ("minecraft:zombie", 90, 4, 4)
        );
        assert_eq!((monster[1].min_count, monster[1].max_count), (1, 4));
        // Empty category stays present (really empty, e.g. deep_dark);
        // a biome without the attribute is absent entirely.
        assert!(spawns["minecraft:plains"]["creature"].is_empty());
        assert!(!spawns.contains_key("minecraft:the_void"));
    }

    #[test]
    fn structure_spawn_overrides_parse_bounding_box_and_empty_lists() {
        let monument = serde_json::json!({
            "spawn_overrides": {
                "monster": {"bounding_box": "full", "spawns": [
                    {"type": "minecraft:guardian", "weight": 1,
                     "count": {"type": "minecraft:uniform",
                               "min_inclusive": 2, "max_inclusive": 4}}
                ]},
                "axolotls": {"bounding_box": "full", "spawns": []}
            }
        })
        .to_string();
        let hut = serde_json::json!({
            "spawn_overrides": {
                "monster": {"bounding_box": "piece", "spawns": [
                    {"type": "minecraft:witch", "weight": 1, "count": 1}
                ]}
            }
        })
        .to_string();
        let value = serde_json::json!({
            "minecraft:monument": monument,
            "minecraft:swamp_hut": hut,
            "minecraft:igloo": "{\"spawn_overrides\": {}}",
        });
        let overrides = parse_structure_spawn_overrides(&value);
        let monster = &overrides["minecraft:monument"]["monster"];
        assert!(monster.full_box);
        assert_eq!(monster.spawns[0].kind, "minecraft:guardian");
        assert_eq!(
            (monster.spawns[0].min_count, monster.spawns[0].max_count),
            (2, 4)
        );
        // Empty override list is kept: nothing spawns inside.
        assert!(
            overrides["minecraft:monument"]["axolotls"]
                .spawns
                .is_empty()
        );
        assert!(!overrides["minecraft:swamp_hut"]["monster"].full_box);
        assert!(!overrides.contains_key("minecraft:igloo"));
    }

    #[test]
    fn sulfur_archetype_parses_explosion_contact_and_modifiers() {
        let explosive = parse_sulfur_archetype(&serde_json::json!({
            "attribute_modifiers": [
                {"amount": 0.5, "attribute": "minecraft:bounciness",
                 "id": "minecraft:explosive_add_bounciness", "operation": "add_value"}
            ],
            "buoyant": true,
            "explosion": {"causes_fire": false, "fuse": 120, "power": 3},
            "items": "#minecraft:sulfur_cube_archetype/explosive",
            "knockback_modifiers": {"horizontal_power": 0.4125, "vertical_power": 0.09},
            "sound_settings": {"hit_sound": "minecraft:entity.sulfur_cube.explosive.hit"}
        }));
        assert!(explosive.buoyant);
        let explosion = explosive.explosion.expect("explosion data");
        assert_eq!((explosion.fuse, explosion.power), (120, 3.0));
        assert!(!explosion.causes_fire);
        assert_eq!(explosive.attribute_modifiers.len(), 1);
        assert_eq!(explosive.knockback_horizontal, 0.4125);
        let hot = parse_sulfur_archetype(&serde_json::json!({
            "contact_damage": {"amount": 1.0, "attribute_to_source": false,
                               "damage_type": "minecraft:sulfur_cube_hot"}
        }));
        let contact = hot.contact_damage.expect("contact damage");
        assert_eq!(contact.amount, 1.0);
        assert_eq!(contact.damage_type, "minecraft:sulfur_cube_hot");
        assert!(hot.explosion.is_none());
    }
}
