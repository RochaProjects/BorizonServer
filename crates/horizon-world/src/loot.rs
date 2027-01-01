//! Loot tables: `LootTable.fill` for chest-style loot tables (pools,
//! weighted entries, nested tables, item modifiers and conditions, the
//! stack splitter and the slot shuffle) and `LootTable.getRandomItems` for
//! entity loot (the victim, its killer, the damage source and the last
//! player to hurt it), with vanilla's random draw order.
//!
//! Items keep their id, count, damage, enchantments and potion. Exploration
//! maps are kept as found (structure search is not run); conditions that
//! need an entity, tool or damage source fail when the context has none, as
//! they do for containers.
use crate::{lazy_json::LazyJson, nbt::Tag};
use horizon_core::random::{LegacyRandom, RandomSource};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, Weak},
};

/// Raw files a world's data packs add over the game's own data, by
/// `<kind>/<ns>:<path>` (a `recipe/minecraft:stick` key names the file
/// `data/minecraft/recipe/stick.json`), each id's files in pack order.
/// `datapack::DataStore.files` is the source; the content tables merge these
/// over what they read from the resource root, the way
/// `SimpleJsonResourceReloadListener` and `TagLoader` layer a pack stack.
#[derive(Clone, Copy, Default)]
pub struct PackOverlay<'a> {
    pub files: &'a [(String, Vec<Vec<u8>>)],
}
impl PackOverlay<'static> {
    /// No packs: the tables are the resource root's alone.
    pub const NONE: Self = Self { files: &[] };
}
impl PackOverlay<'_> {
    /// The overlay's files under `<kind>/`, with the prefix stripped.
    pub fn kind(&self, kind: &str) -> impl Iterator<Item = (&str, &Vec<Vec<u8>>)> {
        let prefix = format!("{kind}/");
        self.files
            .iter()
            .filter_map(move |(key, files)| Some((key.strip_prefix(&prefix)?, files)))
    }
    /// The overlay's tag files of one registry, over every namespace: the
    /// keys are `tags/<ns>:<registry>/<path>`, and the yielded id is the
    /// tag id `<ns>:<path>` the game's own tags are keyed by
    /// (`TagLoader`'s ids).
    pub fn tag_kind(&self, registry: &str) -> impl Iterator<Item = (String, &Vec<Vec<u8>>)> {
        let prefix = format!("{registry}/");
        self.files.iter().filter_map(move |(key, files)| {
            let rest = key.strip_prefix("tags/")?;
            let (ns, path) = rest.split_once(':')?;
            let path = path.strip_prefix(&prefix)?;
            Some((format!("{ns}:{path}"), files))
        })
    }
    /// The last pack's file for an id, which is the one
    /// `ResourceManager.listMatchingResources` hands out.
    pub fn top(files: &[Vec<u8>]) -> &[u8] {
        files.last().map(Vec::as_slice).unwrap_or_default()
    }
}

/// One generated item stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LootStack {
    pub item: String,
    pub count: i32,
    pub damage: i32,
    pub enchantments: Vec<(String, i32)>,
    pub potion: Option<String>,
    /// Set by exploration_map (the map_id component of a found map).
    pub map: bool,
    /// The search an exploration_map function asked for, left to the game
    /// (it needs the level's structures and maps).
    pub exploration: Option<Box<ExplorationMap>>,
    /// Set by set_ominous_bottle_amplifier.
    pub ominous_amplifier: Option<i32>,
    /// Added by set_stew_effect (the `suspicious_stew_effects` component):
    /// (effect id, duration in ticks).
    pub stew_effects: Vec<(String, i32)>,
    /// Set by set_name: (`custom_name` or `item_name`, the text component).
    pub names: Vec<(String, Value)>,
    /// Components copied from block-entity NBT without lossy JSON conversion.
    pub nbt_components: Vec<(String, Tag)>,
    /// Set by set_components: (component id, its JSON value; null removes
    /// it), a later patch of the same id replacing an earlier one.
    pub components: Vec<(String, Value)>,
}
/// `ExplorationMapFunction`'s settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorationMap {
    /// A structure tag, without `#`.
    pub destination: String,
    pub decoration: String,
    pub zoom: u8,
    pub search_radius: i32,
    pub skip_existing_chunks: bool,
}
impl ExplorationMap {
    /// The function's fields with their codec defaults (`DEFAULT_DESTINATION`
    /// on_treasure_maps, `DEFAULT_DECORATION` mansion, zoom 2, radius 50,
    /// skipping known structures).
    pub fn from_json(f: &Value) -> Self {
        Self {
            destination: f["destination"]
                .as_str()
                .unwrap_or("#minecraft:on_treasure_maps")
                .trim_start_matches('#')
                .to_owned(),
            decoration: f["decoration"]
                .as_str()
                .unwrap_or("minecraft:mansion")
                .to_owned(),
            zoom: f["zoom"].as_u64().unwrap_or(2) as u8,
            search_radius: f["search_radius"].as_i64().unwrap_or(50) as i32,
            skip_existing_chunks: f["skip_existing_chunks"].as_bool().unwrap_or(true),
        }
    }
}
impl LootStack {
    /// A plain stack used as a tool context by server gameplay owners.
    pub fn new(item: &str) -> Self {
        Self {
            item: item.to_owned(),
            count: 1,
            damage: 0,
            enchantments: Vec::new(),
            potion: None,
            map: false,
            exploration: None,
            ominous_amplifier: None,
            stew_effects: Vec::new(),
            names: Vec::new(),
            nbt_components: Vec::new(),
            components: Vec::new(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.count <= 0 || self.item == "minecraft:air"
    }
    /// `ItemStack.getCount`: 0 for an empty stack.
    pub fn get_count(&self) -> i32 {
        if self.is_empty() { 0 } else { self.count }
    }
}

#[derive(Clone, Debug, Default)]
struct ItemFacts {
    max_stack: i32,
    max_damage: i32,
    enchantable: Option<i32>,
    crafting_remainder: Option<String>,
    trim_material: Option<String>,
    tool: Option<ToolFacts>,
}

/// Vanilla `Item.Properties.craftRemainder` values, which are not represented
/// in the item default-component report.
const CRAFTING_REMAINDERS: [(&str, &str); 5] = [
    ("minecraft:water_bucket", "minecraft:bucket"),
    ("minecraft:lava_bucket", "minecraft:bucket"),
    ("minecraft:milk_bucket", "minecraft:bucket"),
    ("minecraft:dragon_breath", "minecraft:glass_bottle"),
    ("minecraft:honey_bottle", "minecraft:glass_bottle"),
];
#[derive(Clone, Debug, Default)]
struct ToolFacts {
    rules: Vec<ToolRule>,
    default_mining_speed: f32,
    damage_per_block: i32,
}
#[derive(Clone, Debug)]
struct ToolRule {
    blocks: Vec<String>,
    speed: Option<f32>,
    correct_for_drops: Option<bool>,
}
impl ToolFacts {
    fn matching_rule<'a>(&'a self, data: &LootData, block: &str) -> Option<&'a ToolRule> {
        self.rules.iter().find(|rule| {
            rule.blocks.iter().any(|spec| match spec.strip_prefix('#') {
                Some(tag) => data.in_tag("block", tag, block),
                None => spec == block,
            })
        })
    }
}
#[derive(Debug)]
struct Enchantment {
    name: String,
    supported: Value,
    primary: Option<Value>,
    exclusive: Value,
    max_level: i32,
    weight: i32,
    min_cost: (i32, i32),
    max_cost: (i32, i32),
    /// `slots`: the equipment slot groups the enchantment works in.
    slots: Vec<String>,
    /// `effects` (equipment_drops and others).
    effects: Value,
}
impl Enchantment {
    fn min_cost(&self, level: i32) -> i32 {
        self.min_cost.0 + self.min_cost.1 * (level - 1)
    }
    fn max_cost(&self, level: i32) -> i32 {
        self.max_cost.0 + self.max_cost.1 * (level - 1)
    }
}

/// Loot tables, items, enchantments and the tags they reference.
pub struct LootData {
    tables: Arc<LootTables>,
    modifiers: HashMap<String, Value>,
    predicates: HashMap<String, Value>,
    items: HashMap<String, ItemFacts>,
    /// Enchantments in registry (identifier) order.
    enchantments: Vec<Enchantment>,
    /// Raw tag files by (registry, tag id).
    tags: HashMap<(String, String), Vec<Value>>,
    /// Expanded tag members, computed once per (registry, tag):
    /// expansion is recursive with dedup, and `in_tag` sits on hot
    /// paths (boot suffocation binding called it per block name,
    /// re-expanding an ~800-member tag every time).
    tag_cache: Mutex<HashMap<(String, String), Arc<Vec<String>>>>,
    /// Smelting recipes in recipe id order: (ingredient, result, result count).
    smelting: Vec<(Value, String, i32)>,
    /// Native crafting recipes retained in deterministic identifier order.
    crafting: Vec<(String, Value)>,
    /// Station recipes (cooking + stonecutting) in identifier order.
    /// Kept apart from `crafting`: recipe-book display ids are
    /// positional over the crafting list, and cooking/stonecutting
    /// lookups over that list never matched (it filters crafting_*).
    station: Vec<(String, Value)>,
    /// Smithing recipes (transform + trim) in identifier order.
    smithing: Vec<(String, Value)>,
    /// Advancement data used by server triggers (not UI/rendering data).
    advancements: Vec<(String, Value)>,
}

/// An entity a loot context names (`this`, `attacker`, `direct_attacker`,
/// `attacking_player`): the facts entity predicates read.
#[derive(Clone, Debug, Default)]
pub struct LootEntity {
    /// Entity type id (`minecraft:zombie`).
    pub kind: String,
    /// A `LivingEntity` (has equipment and enchantment levels).
    pub living: bool,
    /// `Entity.isOnFire` (fire-immune entities never are).
    pub on_fire: bool,
    pub baby: bool,
    /// The entity it rides (`getVehicle`).
    pub vehicle: Option<Box<LootEntity>>,
    /// `AbstractCubeMob.getSize`.
    pub cube_size: Option<i32>,
    /// A sheep's colour name and whether it is sheared.
    pub sheep: Option<(String, bool)>,
    /// A raider: whether it is a captain (wears the ominous banner).
    pub captain: Option<bool>,
    /// A frog's variant id (`minecraft:warm`).
    pub frog_variant: Option<String>,
    /// A chicken's variant id (`minecraft:warm`).
    pub chicken_variant: Option<String>,
    /// A charged creeper (`Creeper.isPowered`).
    pub powered: bool,
    /// Worn and held items by `EquipmentSlot` name (mainhand, offhand,
    /// feet, legs, chest, head, body, saddle).
    pub equipment: Vec<(String, LootStack)>,
}
impl LootEntity {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            living: true,
            ..Self::default()
        }
    }
    pub fn item(&self, slot: &str) -> Option<&LootStack> {
        self.equipment
            .iter()
            .find(|(s, i)| s == slot && !i.is_empty())
            .map(|(_, i)| i)
    }
}
/// A `DamageSource`: its damage type and the entities behind it.
#[derive(Clone, Debug, Default)]
pub struct LootDamage {
    /// Damage type id (`minecraft:player_attack`).
    pub kind: String,
    /// `getEntity`: the attacker (the shooter of a projectile).
    pub source: Option<LootEntity>,
    /// `getDirectEntity`: the projectile, or the attacker itself.
    pub direct: Option<LootEntity>,
}
/// Server context for a block loot table, sourced from the authoritative
/// block state, biome, held stack and optional explosion.
#[derive(Clone, Debug, Default)]
pub struct BlockLootContext {
    pub block: String,
    pub properties: HashMap<String, String>,
    pub tool: Option<LootStack>,
    pub biome: Option<String>,
    /// `LootContextParams.THIS_ENTITY` is present when a player breaks the
    /// block. Vanilla block loot uses this for tables such as snow and chorus
    /// flower, even when no entity predicate fields are requested.
    pub this_entity: bool,
    /// The block entity captured before block destruction, if present.
    pub block_entity: Option<crate::nbt::Compound>,
    /// Nearby block-state snapshots used by `location_check` in block loot
    /// tables. Keys are offsets from the broken block.
    pub locations: HashMap<[i32; 3], LootBlockLocation>,
    /// `None` means the block was not destroyed by an explosion.
    pub explosion_radius: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct LootBlockLocation {
    pub block: String,
    pub properties: HashMap<String, String>,
    pub biome: Option<String>,
}

fn copy_block_entity_component(block: &BlockLootContext, component: &str) -> Option<Tag> {
    use crate::nbt::{Compound, JavaString};
    let entity = block.block_entity.as_ref()?;
    let get = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| entity.get(&JavaString::from(*name)))
    };
    if let Some(value) = entity
        .get(&JavaString::from("components"))
        .and_then(|components| components.get(component))
    {
        return Some(value.clone());
    }
    let integer = |tag: &Tag| match tag {
        Tag::Byte(value) => Some(i32::from(*value)),
        Tag::Short(value) => Some(i32::from(*value)),
        Tag::Int(value) => Some(*value),
        Tag::Long(value) => i32::try_from(*value).ok(),
        _ => None,
    };
    match component {
        "minecraft:custom_name" => get(&["CustomName", "custom_name"]).cloned(),
        "minecraft:item_name" => get(&["ItemName", "item_name"]).cloned(),
        "minecraft:lock" => get(&["Lock", "lock"]).cloned(),
        "minecraft:note_block_sound" => get(&["note_block_sound"]).cloned(),
        "minecraft:container_loot" => {
            let loot_table = get(&["LootTable", "loot_table"])?.clone();
            let mut value = Compound::from([(JavaString::from("loot_table"), loot_table)]);
            if let Some(seed) = get(&["LootTableSeed", "seed"]) {
                let seed = match seed {
                    Tag::Long(seed) => Some(*seed),
                    other => integer(other).map(i64::from),
                };
                if let Some(seed) = seed.filter(|seed| *seed != 0) {
                    value.insert(JavaString::from("seed"), Tag::Long(seed));
                }
            }
            Some(Tag::Compound(value))
        }
        "minecraft:container" => {
            if let Some(Tag::List(items)) = get(&["Items", "items"]) {
                let entries = items
                    .iter()
                    .filter_map(|item| {
                        let Tag::Compound(fields) = item else {
                            return None;
                        };
                        let slot = integer(fields.get(&JavaString::from("Slot"))?)? as u8;
                        let mut saved_item = fields.clone();
                        saved_item.remove(&JavaString::from("Slot"));
                        Some(Tag::compound([
                            ("slot", Tag::Int(i32::from(slot))),
                            ("item", Tag::Compound(saved_item)),
                        ]))
                    })
                    .collect::<Vec<_>>();
                return (!entries.is_empty()).then_some(Tag::List(entries));
            }
            if block.block == "minecraft:decorated_pot"
                && let Some(item) = get(&["item"])
            {
                return Some(Tag::List(vec![Tag::compound([
                    ("slot", Tag::Int(0)),
                    ("item", item.clone()),
                ])]));
            }
            None
        }
        "minecraft:bees" => {
            let Tag::List(bees) = get(&["bees", "Bees"])? else {
                return None;
            };
            Some(Tag::List(
                bees.iter()
                    .filter_map(|bee| {
                        let entity_data = bee
                            .get("EntityData")
                            .or_else(|| bee.get("entity_data"))?
                            .clone();
                        let read_ticks = |upper: &str, lower: &str| {
                            integer(bee.get(upper).or_else(|| bee.get(lower))?)
                        };
                        Some(Tag::compound([
                            ("entity_data", entity_data),
                            (
                                "ticks_in_hive",
                                Tag::Int(read_ticks("TicksInHive", "ticks_in_hive")?),
                            ),
                            (
                                "min_ticks_in_hive",
                                Tag::Int(read_ticks("MinOccupationTicks", "min_ticks_in_hive")?),
                            ),
                        ]))
                    })
                    .collect(),
            ))
        }
        "minecraft:banner_patterns" => {
            let Tag::List(patterns) = get(&["patterns", "Patterns"])? else {
                return None;
            };
            let colors = [
                "white",
                "orange",
                "magenta",
                "light_blue",
                "yellow",
                "lime",
                "pink",
                "gray",
                "light_gray",
                "cyan",
                "purple",
                "blue",
                "brown",
                "green",
                "red",
                "black",
            ];
            const PATTERN_IDS: [(&str, &str); 41] = [
                ("b", "minecraft:base"),
                ("bl", "minecraft:square_bottom_left"),
                ("br", "minecraft:square_bottom_right"),
                ("tl", "minecraft:square_top_left"),
                ("tr", "minecraft:square_top_right"),
                ("bs", "minecraft:stripe_bottom"),
                ("ts", "minecraft:stripe_top"),
                ("ls", "minecraft:stripe_left"),
                ("rs", "minecraft:stripe_right"),
                ("cs", "minecraft:stripe_center"),
                ("ms", "minecraft:stripe_middle"),
                ("drs", "minecraft:stripe_downright"),
                ("dls", "minecraft:stripe_downleft"),
                ("ss", "minecraft:small_stripes"),
                ("cr", "minecraft:cross"),
                ("sc", "minecraft:straight_cross"),
                ("bt", "minecraft:triangle_bottom"),
                ("tt", "minecraft:triangle_top"),
                ("bts", "minecraft:triangles_bottom"),
                ("tts", "minecraft:triangles_top"),
                ("ld", "minecraft:diagonal_left"),
                ("rd", "minecraft:diagonal_up_right"),
                ("lud", "minecraft:diagonal_up_left"),
                ("rud", "minecraft:diagonal_right"),
                ("mc", "minecraft:circle"),
                ("mr", "minecraft:rhombus"),
                ("vh", "minecraft:half_vertical"),
                ("hh", "minecraft:half_horizontal"),
                ("vhr", "minecraft:half_vertical_right"),
                ("hhb", "minecraft:half_horizontal_bottom"),
                ("bo", "minecraft:border"),
                ("cbo", "minecraft:curly_border"),
                ("gra", "minecraft:gradient"),
                ("gru", "minecraft:gradient_up"),
                ("bri", "minecraft:bricks"),
                ("glb", "minecraft:globe"),
                ("cre", "minecraft:creeper"),
                ("sku", "minecraft:skull"),
                ("flo", "minecraft:flower"),
                ("moj", "minecraft:mojang"),
                ("pig", "minecraft:piglin"),
            ];
            Some(Tag::List(
                patterns
                    .iter()
                    .filter_map(|pattern| {
                        let name = pattern.get("pattern").or_else(|| pattern.get("Pattern"))?;
                        let name = match name {
                            Tag::String(name) => name.to_string_lossy(),
                            _ => return None,
                        };
                        let color = pattern.get("color").or_else(|| pattern.get("Color"))?;
                        let color = match color {
                            Tag::String(name) => name.to_string_lossy(),
                            value => colors.get(integer(value)? as usize)?.to_string(),
                        };
                        let name = PATTERN_IDS
                            .iter()
                            .find(|(short, _)| *short == name)
                            .map_or_else(
                                || {
                                    if name.contains(':') {
                                        name.clone()
                                    } else {
                                        format!("minecraft:{name}")
                                    }
                                },
                                |(_, id)| (*id).to_owned(),
                            );
                        Some(Tag::compound([
                            ("pattern", Tag::String(name.as_str().into())),
                            ("color", Tag::String(color.as_str().into())),
                        ]))
                    })
                    .collect(),
            ))
        }
        "minecraft:base_color" => {
            let base = get(&["Base", "base_color"])?;
            let color = match base {
                Tag::String(name) => name.to_string_lossy(),
                value => [
                    "white",
                    "orange",
                    "magenta",
                    "light_blue",
                    "yellow",
                    "lime",
                    "pink",
                    "gray",
                    "light_gray",
                    "cyan",
                    "purple",
                    "blue",
                    "brown",
                    "green",
                    "red",
                    "black",
                ]
                .get(integer(value)? as usize)?
                .to_string(),
            };
            Some(Tag::String(color.as_str().into()))
        }
        "minecraft:pot_decorations" => {
            let sherds = get(&["sherds", "pot_decorations"])?;
            let Tag::List(items) = sherds else {
                return Some(sherds.clone());
            };
            let mut sides = Compound::new();
            for (i, side) in ["back", "left", "right", "front"].iter().enumerate() {
                let item = items
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| Tag::String("minecraft:brick".into()));
                let item = match item {
                    Tag::String(id) => Tag::compound([("id", Tag::String(id))]),
                    other => other,
                };
                sides.insert(JavaString::from(*side), item);
            }
            Some(Tag::Compound(sides))
        }
        "minecraft:profile" => {
            let profile = get(&["profile", "SkullOwner", "ExtraType"])?;
            if profile.get("name").is_some() {
                return Some(profile.clone());
            }
            let mut normalized = Compound::new();
            if let Some(name) = profile.get("Name").cloned() {
                normalized.insert(JavaString::from("name"), name);
            } else if let Tag::String(name) = profile {
                normalized.insert(JavaString::from("name"), Tag::String(name.clone()));
            }
            if let Some(id) = profile.get("Id").cloned() {
                normalized.insert(JavaString::from("id"), id);
            }
            if let Some(Tag::Compound(properties)) = profile.get("Properties") {
                let flattened = properties
                    .iter()
                    .flat_map(|(name, values)| match values {
                        Tag::List(values) => values
                            .iter()
                            .filter_map(|property| {
                                let mut normalized = Tag::compound([
                                    ("name", Tag::String(name.clone())),
                                    ("value", property.get("Value")?.clone()),
                                ]);
                                if let Some(signature) = property.get("Signature") {
                                    if let Tag::Compound(fields) = &mut normalized {
                                        fields.insert(
                                            JavaString::from("signature"),
                                            signature.clone(),
                                        );
                                    }
                                }
                                Some(normalized)
                            })
                            .collect::<Vec<_>>(),
                        _ => Vec::new(),
                    })
                    .collect::<Vec<_>>();
                if !flattened.is_empty() {
                    normalized.insert(JavaString::from("properties"), Tag::List(flattened));
                }
            }
            Some(Tag::Compound(normalized))
        }
        _ => None,
    }
}
/// The parameters of `LivingEntity.dropFromLootTable`.
#[derive(Clone, Debug, Default)]
pub struct EntityLootParams {
    pub this: LootEntity,
    pub damage: Option<LootDamage>,
    /// `LAST_DAMAGE_PLAYER`: set when a player killed the entity.
    pub player: Option<LootEntity>,
    /// The killing player's luck.
    pub luck: f32,
}
/// `EquipmentSlot.VALUES` order.
pub const EQUIPMENT_SLOTS: [&str; 8] = [
    "mainhand", "offhand", "feet", "legs", "chest", "head", "body", "saddle",
];
/// `EquipmentSlotGroup.test`.
fn slot_in_group(slot: &str, group: &str) -> bool {
    match group {
        "any" => true,
        "hand" => slot == "mainhand" || slot == "offhand",
        "armor" => matches!(slot, "feet" | "legs" | "chest" | "head" | "body"),
        _ => slot == group,
    }
}
/// The item a recipe's `result` names. `ItemStackTemplate.CODEC` and `TransmuteResult.CODEC`
/// read a stack's fields (`id`, `count`, `components`) or, as their alternative, a bare item id
/// (`Item.CODEC`): `"result": {"id": "mod:item"}` and `"result": "mod:item"` are the same item.
/// None for a stack without an `id` and for anything else, such as the `item` key of older
/// versions.
pub fn recipe_result_id(result: &Value) -> Option<&str> {
    match result {
        Value::String(id) => Some(id),
        Value::Object(fields) => fields.get("id")?.as_str(),
        _ => None,
    }
}
/// `LevelBasedValue.calculate`.
pub fn level_value(v: &Value, level: i32) -> f32 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.) as f32,
        Value::Object(_) => match v["type"].as_str().unwrap_or("") {
            "minecraft:linear" => {
                level_value(&v["base"], level)
                    + level_value(&v["per_level_above_first"], level) * (level - 1) as f32
            }
            "minecraft:constant" => level_value(&v["value"], level),
            "minecraft:clamped" => {
                let value = level_value(&v["value"], level);
                let min = v["min"].as_f64().unwrap_or(0.) as f32;
                let max = v["max"].as_f64().unwrap_or(0.) as f32;
                value.clamp(min, max)
            }
            "minecraft:fraction" => {
                level_value(&v["numerator"], level) / level_value(&v["denominator"], level)
            }
            "minecraft:levels_squared" => {
                (level * level) as f32 + v["added"].as_f64().unwrap_or(0.) as f32
            }
            "minecraft:lookup" => {
                let values = v["values"].as_array().map_or(&[][..], Vec::as_slice);
                match values.get((level - 1).max(0) as usize) {
                    Some(x) if level >= 1 => x.as_f64().unwrap_or(0.) as f32,
                    _ => level_value(&v["fallback"], level),
                }
            }
            _ => 0.,
        },
        _ => 0.,
    }
}
/// `MinMaxBounds.Ints.matches` (a number or `{min, max}`).
/// `CustomDataPredicate` (`NbtPredicate.matches`): `pattern` is a typed
/// subset of the stack's custom data (`CustomData.matchedBy`,
/// `NbtUtils.compareNbt(pattern, data, true)`), and a stack without custom
/// data has `{}`. The pattern is SNBT, as data packs write it, or a JSON
/// object (`TagParser.LENIENT_CODEC`); one that is not a compound matches
/// nothing, where vanilla refuses to load the table.
pub fn custom_data_matches(pattern: &Value, data: Option<&crate::nbt::Compound>) -> bool {
    let Some(Tag::Compound(pattern)) = nbt_predicate_tag(pattern) else {
        return false;
    };
    let empty = crate::nbt::Compound::new();
    let data = data.unwrap_or(&empty);
    pattern
        .iter()
        .all(|(k, v)| crate::nbt::compare_nbt(v, data.get(k)))
}
/// A tag written in a data pack's JSON: SNBT text read whole, or JSON as
/// DataFixerUpper's `JsonOps.convertTo(NbtOps)` turns it into NBT (whole
/// numbers in the smallest of byte, short, int and long; others a float
/// when exact, else a double; booleans as bytes).
pub fn nbt_predicate_tag(value: &Value) -> Option<Tag> {
    match value {
        Value::String(text) => {
            let (tag, used) = crate::nbt::parse_snbt(text).ok()?;
            text[used..].trim().is_empty().then_some(tag)
        }
        _ => json_tag(value),
    }
}
pub fn json_tag(value: &Value) -> Option<Tag> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(b) => Tag::Byte(i8::from(*b)),
        Value::String(s) => Tag::String(s.as_str().into()),
        Value::Number(n) => {
            let whole = n.as_i64().or_else(|| {
                let d = n.as_f64()?;
                (d.fract() == 0.0 && d >= i64::MIN as f64 && d < i64::MAX as f64)
                    .then_some(d as i64)
            });
            match whole {
                Some(l) if i8::try_from(l).is_ok() => Tag::Byte(l as i8),
                Some(l) if i16::try_from(l).is_ok() => Tag::Short(l as i16),
                Some(l) if i32::try_from(l).is_ok() => Tag::Int(l as i32),
                Some(l) => Tag::Long(l),
                None => {
                    let d = n.as_f64()?;
                    if f64::from(d as f32) == d {
                        Tag::Float((d as f32).to_bits())
                    } else {
                        Tag::Double(d.to_bits())
                    }
                }
            }
        }
        Value::Array(items) => Tag::List(items.iter().map(json_tag).collect::<Option<_>>()?),
        Value::Object(map) => Tag::Compound(
            map.iter()
                .map(|(k, v)| Some((k.as_str().into(), json_tag(v)?)))
                .collect::<Option<_>>()?,
        ),
    })
}
fn int_bounds(v: &Value, value: i32) -> bool {
    match v {
        Value::Null => true,
        Value::Number(n) => n.as_i64() == Some(i64::from(value)),
        Value::Object(o) => {
            o.get("min")
                .and_then(Value::as_i64)
                .is_none_or(|m| i64::from(value) >= m)
                && o.get("max")
                    .and_then(Value::as_i64)
                    .is_none_or(|m| i64::from(value) <= m)
        }
        _ => false,
    }
}

/// `ListOperation`: the list a `set_*` function's `values` and `mode` ask
/// for over the list the component already had - `replace_all`,
/// `replace_section` (`offset` and an optional `size`, default the new
/// values'), `insert` at `offset`, or `append`. An offset past the end is
/// logged and changes nothing in vanilla; it does the same here.
fn list_operation<T: Clone>(
    spec: &Value,
    existing: Vec<T>,
    mut draw: impl FnMut(&Value) -> T,
) -> Vec<T> {
    let values: Vec<T> = (spec["values"].as_array().into_iter().flatten())
        .map(&mut draw)
        .collect();
    let offset = spec["offset"].as_i64().unwrap_or(0).max(0) as usize;
    // A section replacement or an insertion past the end is logged and ignored.
    let fits = offset <= existing.len();
    match spec["mode"].as_str().unwrap_or("replace_all") {
        "append" => existing.into_iter().chain(values).collect(),
        "insert" if fits => {
            let mut out = existing;
            let tail = out.split_off(offset);
            out.extend(values);
            out.extend(tail);
            out
        }
        "replace_section" if fits => {
            let mut out = existing;
            let size = (spec["size"].as_i64()).map_or(values.len(), |s| s.max(0) as usize);
            let tail = out.split_off((offset + size).min(out.len()));
            out.truncate(offset);
            out.extend(values);
            out.extend(tail);
            out
        }
        "insert" | "replace_section" => existing,
        // `replace_all`, and a mode the codec refuses
        _ => values,
    }
}

/// `CompoundTag.merge`: a nested compound on both sides merges key by key,
/// any other value replaces the one the target had.
/// A compound as `TagParser.LENIENT_CODEC` reads it: a JSON object, or the
/// SNBT text of a compound. `None` for anything else.
fn compound_json(v: &Value) -> Option<Value> {
    match v {
        Value::Object(_) => Some(v.clone()),
        Value::String(text) => match crate::nbt::parse_snbt(text) {
            Ok((tag @ crate::nbt::Tag::Compound(_), _)) => Some(crate::worldgen::tag_json(&tag)),
            _ => None,
        },
        _ => None,
    }
}

fn merge_json(into: &mut Value, from: &Value) {
    let (Value::Object(target), Value::Object(source)) = (into, from) else {
        return;
    };
    for (key, value) in source {
        if matches!(value, Value::Object(_))
            && matches!(target.get(key), Some(Value::Object(_)))
            && let Some(existing) = target.get_mut(key)
        {
            merge_json(existing, value);
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// A JSON number read by an int codec (`Number.intValue`): `3.0`, which
/// 1.21.1 mods write for rolls and counts, is 3.
fn int_value(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
}

/// `data/<ns>/<kind>/` of every namespace, as `ns:path`, including vanilla
/// data-pack namespaces whose tables are referenced by world data.
/// A kind's overlay files over what the resource root provided: the top
/// pack's file for each id replaces the rest (`SimpleJsonResourceReloadListener`
/// sees one resource per id).
fn overlay_map(overlay: &PackOverlay, kind: &str, out: &mut HashMap<String, Value>) {
    for (id, files) in overlay.kind(kind) {
        let Ok(v) = serde_json::from_slice::<Value>(PackOverlay::top(files)) else {
            continue;
        };
        out.insert(id.to_owned(), v);
    }
}

/// Loot tables by id. Each is kept as its JSON text and read into a [`Value`]
/// the first time it is rolled: of vanilla's ~1,450 tables a game rolls a
/// few, and as `Value`s they took ~7 MB for 0.6 MB of JSON. Every table was
/// read whole when it loaded, so reading it again cannot fail.
#[derive(Debug, Default)]
pub struct LootTables(HashMap<String, LazyJson>);
impl LootTables {
    /// The table `id`.
    pub fn get(&self, id: &str) -> Option<&Value> {
        self.0.get(id).map(LazyJson::get)
    }
    pub fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }
    /// The tables' ids, in no order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
/// Each table kept as its JSON, the last of an id winning as in a map.
impl FromIterator<(String, Value)> for LootTables {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(tables: I) -> Self {
        Self(
            tables
                .into_iter()
                .map(|(id, table)| (id, LazyJson::new(&table)))
                .collect(),
        )
    }
}
impl std::ops::Index<&str> for LootTables {
    type Output = Value;
    /// As a map indexes: panics on a missing table.
    fn index(&self, id: &str) -> &Value {
        self.get(id).unwrap_or_else(|| panic!("no loot table {id}"))
    }
}

/// The loot tables of every namespace in `root`'s `data/`, with `overlay`'s
/// over them. Shared while one is alive: `Items` and [`LootData`] of the
/// same root and packs hold one map, not a copy each (7 MB). The key holds
/// the packs' bytes and each root file's size and modification time, so a
/// table changed on disk is read again rather than taken from a held map.
pub fn shared_tables(root: &Path, overlay: &PackOverlay) -> io::Result<Arc<LootTables>> {
    static LOADED: Mutex<Vec<(u64, Weak<LootTables>)>> = Mutex::new(Vec::new());
    let key = {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        root.hash(&mut hasher);
        let data = root.join("data");
        let mut namespaces: Vec<_> = fs::read_dir(&data)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        namespaces.sort();
        for namespace in namespaces {
            hash_files(&namespace.join("loot_table"), &mut hasher);
        }
        overlay
            .kind("loot_table")
            .for_each(|file| file.hash(&mut hasher));
        hasher.finish()
    };
    let held = |loaded: &mut Vec<(u64, Weak<LootTables>)>| {
        loaded.retain(|(_, tables)| tables.strong_count() > 0);
        loaded
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, tables)| tables.upgrade())
    };
    if let Some(tables) = held(&mut LOADED.lock().unwrap_or_else(|e| e.into_inner())) {
        return Ok(tables);
    }
    let mut tables = HashMap::new();
    load_kind(&root.join("data"), "loot_table", &mut tables)?;
    overlay_map(overlay, "loot_table", &mut tables);
    let mut each: Vec<_> = tables.into_iter().collect();
    each.sort_by(|a, b| a.0.cmp(&b.0));
    let tables: LootTables = each.into_iter().map(|(id, table)| (id, table)).collect();
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    // Another thread may have loaded the same tables meanwhile: keep one.
    if let Some(tables) = held(&mut loaded) {
        return Ok(tables);
    }
    let tables = Arc::new(tables);
    loaded.push((key, Arc::downgrade(&tables)));
    Ok(tables)
}

fn load_kind(data: &Path, kind: &str, out: &mut HashMap<String, Value>) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(data) else {
        return Ok(());
    };
    let mut namespaces: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .collect();
    namespaces.sort();
    for ns in namespaces {
        load_dir(&data.join(&ns).join(kind), &ns, "", out)?;
    }
    Ok(())
}

/// Every file's path, size and modification time under `dir`, in name order.
fn hash_files(dir: &Path, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            hash_files(&path, hasher);
        } else {
            path.hash(hasher);
            meta.len().hash(hasher);
            meta.modified().ok().hash(hasher);
        }
    }
}

fn load_dir(
    dir: &Path,
    namespace: &str,
    prefix: &str,
    out: &mut HashMap<String, Value>,
) -> io::Result<()> {
    // Through `json_folder`: a load holding the folder (the recipes, read by
    // the item tables, the recipe book and the server's sync too) shares one
    // read of it.
    let Ok(folder) = crate::json_folder::read(dir) else {
        return Ok(());
    };
    for file in &folder.files {
        let value = serde_json::from_slice(file.bytes()?)?;
        out.insert(format!("{namespace}:{prefix}{}", file.name), value);
    }
    Ok(())
}
fn cost(v: &Value) -> (i32, i32) {
    (
        v["base"].as_i64().unwrap_or(0) as i32,
        v["per_level_above_first"].as_i64().unwrap_or(0) as i32,
    )
}

impl LootData {
    /// Load from a resource root holding `items.json` and `data/`: loot
    /// tables, item modifiers, predicates, tags and recipes of every
    /// namespace, vanilla's enchantments. `overlay` adds a world's data
    /// packs over it.
    pub fn load(root: &Path, overlay: &PackOverlay) -> io::Result<Self> {
        let all = root.join("data");
        let data = all.join("minecraft");
        let tables = shared_tables(root, overlay)?;
        let mut modifiers = HashMap::new();
        load_kind(&all, "item_modifier", &mut modifiers)?;
        overlay_map(overlay, "item_modifier", &mut modifiers);
        let mut predicates = HashMap::new();
        load_kind(&all, "predicate", &mut predicates)?;
        overlay_map(overlay, "predicate", &mut predicates);
        let raw = crate::item_defaults::shared(root)?;
        let items = raw
            .iter()
            .map(|(name, c)| {
                (
                    name.clone(),
                    ItemFacts {
                        max_stack: c["minecraft:max_stack_size"].as_i64().unwrap_or(64) as i32,
                        max_damage: c["minecraft:max_damage"].as_i64().unwrap_or(0) as i32,
                        enchantable: c["minecraft:enchantable"]["value"]
                            .as_i64()
                            .map(|v| v as i32),
                        crafting_remainder: CRAFTING_REMAINDERS
                            .iter()
                            .find(|(item, _)| *item == name)
                            .map(|(_, remainder)| (*remainder).to_owned())
                            .or_else(|| {
                                c["minecraft:crafting_remainder"]["id"]
                                    .as_str()
                                    .or(c["minecraft:crafting_remainder"].as_str())
                                    .map(str::to_owned)
                            }),
                        // `provides_trim_material`: the named trim
                        // material this item applies at a smithing table.
                        trim_material: c["minecraft:provides_trim_material"]
                            .as_str()
                            .map(str::to_owned),
                        tool: c.get("minecraft:tool").map(|tool| ToolFacts {
                            rules: tool["rules"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|rule| ToolRule {
                                    blocks: match &rule["blocks"] {
                                        Value::String(block) => vec![block.clone()],
                                        Value::Array(blocks) => blocks
                                            .iter()
                                            .filter_map(Value::as_str)
                                            .map(str::to_owned)
                                            .collect(),
                                        _ => Vec::new(),
                                    },
                                    speed: rule["speed"].as_f64().map(|speed| speed as f32),
                                    correct_for_drops: rule["correct_for_drops"].as_bool(),
                                })
                                .collect(),
                            default_mining_speed: tool["default_mining_speed"]
                                .as_f64()
                                .unwrap_or(1.0)
                                as f32,
                            damage_per_block: tool["damage_per_block"].as_i64().unwrap_or(1) as i32,
                        }),
                    },
                )
            })
            .collect();
        let mut raw_enchantments = HashMap::new();
        load_dir(
            &data.join("enchantment"),
            "minecraft",
            "",
            &mut raw_enchantments,
        )?;
        let mut names: Vec<&String> = raw_enchantments.keys().collect();
        names.sort();
        let enchantments = names
            .into_iter()
            .map(|name| {
                let e = &raw_enchantments[name];
                Enchantment {
                    name: name.clone(),
                    supported: e["supported_items"].clone(),
                    primary: e.get("primary_items").cloned(),
                    exclusive: e.get("exclusive_set").cloned().unwrap_or(Value::Null),
                    max_level: e["max_level"].as_i64().unwrap_or(1) as i32,
                    weight: e["weight"].as_i64().unwrap_or(1) as i32,
                    min_cost: cost(&e["min_cost"]),
                    max_cost: cost(&e["max_cost"]),
                    slots: e["slots"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                    effects: e["effects"].clone(),
                }
            })
            .collect();
        let mut tags = HashMap::new();
        for registry in [
            "item",
            "block",
            "enchantment",
            "instrument",
            "entity_type",
            "damage_type",
            // What `location_check`'s `biomes` names.
            "worldgen/biome",
            // What an exploration map's `destination` names.
            "worldgen/structure",
        ] {
            let mut raw = HashMap::new();
            load_kind(&all, &format!("tags/{registry}"), &mut raw)?;
            for (name, value) in raw {
                let values = value["values"].as_array().cloned().unwrap_or_default();
                tags.insert((registry.to_owned(), name), values);
            }
            // The packs' entries join the game's own, in pack order; a
            // `replace` file drops what the lower sources put in
            // (`TagLoader.load` walks the resource stack the same way).
            for (id, files) in overlay.tag_kind(registry) {
                let slot = tags
                    .entry((registry.to_owned(), id.to_owned()))
                    .or_default();
                for bytes in files {
                    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
                        continue;
                    };
                    if v["replace"].as_bool() == Some(true) {
                        slot.clear();
                    }
                    slot.extend(v["values"].as_array().cloned().unwrap_or_default());
                }
            }
        }
        let mut recipes = HashMap::new();
        load_kind(&all, "recipe", &mut recipes)?;
        overlay_map(overlay, "recipe", &mut recipes);
        let mut ids: Vec<&String> = recipes.keys().collect();
        ids.sort();
        let crafting = ids
            .iter()
            .filter_map(|id| {
                let recipe = &recipes[*id];
                matches!(
                    recipe["type"].as_str().unwrap_or_default(),
                    "minecraft:crafting_shaped"
                        | "minecraft:crafting_shapeless"
                        | "minecraft:crafting_decorated_pot"
                )
                .then(|| ((*id).clone(), recipe.clone()))
            })
            .collect();
        let station = ids
            .iter()
            .filter_map(|id| {
                let recipe = &recipes[*id];
                matches!(
                    recipe["type"].as_str().unwrap_or_default(),
                    "minecraft:smelting"
                        | "minecraft:blasting"
                        | "minecraft:smoking"
                        | "minecraft:campfire_cooking"
                        | "minecraft:stonecutting"
                )
                .then(|| ((*id).clone(), recipe.clone()))
            })
            .collect();
        let mut advancements = HashMap::new();
        load_kind(&all, "advancement", &mut advancements)?;
        overlay_map(overlay, "advancement", &mut advancements);
        let mut advancement_ids: Vec<_> = advancements.keys().cloned().collect();
        advancement_ids.sort();
        let advancements = advancement_ids
            .into_iter()
            .map(|id| {
                let advancement = advancements.remove(&id).expect("id came from map keys");
                (id, advancement)
            })
            .collect();
        let smithing = ids
            .iter()
            .filter_map(|id| {
                let recipe = &recipes[*id];
                matches!(
                    recipe["type"].as_str().unwrap_or_default(),
                    "minecraft:smithing_transform" | "minecraft:smithing_trim"
                )
                .then(|| ((*id).clone(), recipe.clone()))
            })
            .collect();
        let smelting = ids
            .into_iter()
            .map(|id| &recipes[id])
            .filter(|r| r["type"] == "minecraft:smelting")
            .filter_map(|r| {
                let result = recipe_result_id(&r["result"])?.to_owned();
                let count = r["result"]["count"].as_i64().unwrap_or(1) as i32;
                Some((r["ingredient"].clone(), result, count))
            })
            .collect();
        Ok(Self {
            tables,
            modifiers,
            predicates,
            items,
            enchantments,
            tags,
            tag_cache: Mutex::new(HashMap::new()),
            smelting,
            crafting,
            station,
            smithing,
            advancements,
        })
    }
    /// Server-side shaped and shapeless crafting recipes, including overlays.
    pub fn crafting_recipes(&self) -> &[(String, Value)] {
        &self.crafting
    }
    /// Cooking (smelting/blasting/smoking/campfire) and stonecutting
    /// recipes for station lookups.
    pub fn station_recipes(&self) -> &[(String, Value)] {
        &self.station
    }
    /// Smithing transform/trim recipes from the datapack.
    pub fn smithing_recipes(&self) -> &[(String, Value)] {
        &self.smithing
    }
    /// Advancement definitions in deterministic resource-id order.
    pub fn advancements(&self) -> &[(String, Value)] {
        &self.advancements
    }
    pub fn has_table(&self, table: &str) -> bool {
        self.tables.contains_key(table)
    }
    /// Number of vanilla/data-pack loot tables loaded from the resource stack.
    pub fn table_count(&self) -> usize {
        self.tables.len()
    }
    /// The table's `random_sequence` (where `getRandomItems` draws from).
    pub fn random_sequence(&self, table: &str) -> Option<&str> {
        self.tables.get(table)?["random_sequence"].as_str()
    }
    pub fn max_stack(&self, item: &str) -> i32 {
        self.facts(item).max_stack
    }
    /// Item left in the crafting grid when this item is consumed by a recipe.
    pub fn crafting_remainder(&self, item: &str) -> Option<&str> {
        self.items
            .get(item)
            .and_then(|facts| facts.crafting_remainder.as_deref())
            .or_else(|| {
                CRAFTING_REMAINDERS
                    .iter()
                    .find(|(source, _)| *source == item)
                    .map(|(_, remainder)| *remainder)
            })
    }
    /// The `minecraft:trim_material` entry this item provides as a
    /// smithing trim addition, if any.
    pub fn trim_material(&self, item: &str) -> Option<&str> {
        self.items.get(item)?.trim_material.as_deref()
    }
    pub fn max_damage(&self, item: &str) -> i32 {
        self.facts(item).max_damage
    }
    /// The default `Tool.getMiningSpeed` behavior for this item's vanilla
    /// component, resolving item rules against the loaded vanilla block tags.
    /// Stack-level component overrides are applied by the player inventory
    /// layer when it is connected to PLAY.
    pub fn mining_speed(&self, item: Option<&str>, block: &str) -> f32 {
        let Some(tool) = item.and_then(|item| self.facts(item).tool) else {
            return 1.0;
        };
        tool.matching_rule(self, block)
            .and_then(|rule| rule.speed)
            .unwrap_or(tool.default_mining_speed)
    }
    /// `Tool.isCorrectForDrops` for the item's vanilla default component.
    pub fn correct_tool_for_drops(&self, item: Option<&str>, block: &str) -> bool {
        item.and_then(|item| self.facts(item).tool)
            .and_then(|tool| {
                tool.matching_rule(self, block)
                    .and_then(|rule| rule.correct_for_drops)
            })
            .unwrap_or(false)
    }
    /// `Tool.damage_per_block`, defaulting to one for tool components.
    pub fn tool_damage_per_block(&self, item: &str) -> Option<i32> {
        self.facts(item)
            .tool
            .map(|tool| tool.damage_per_block.max(0))
    }
    /// Whether a datapack predicate (`data/<ns>/predicate/<id>.json`)
    /// matches an entity as the `this` parameter, for the selector
    /// `predicate=` argument. Unknown ids match nothing.
    pub fn predicate_matches<R: RandomSource + Clone>(
        &self,
        id: &str,
        entity: &LootEntity,
        random: &mut R,
    ) -> bool {
        if !self.predicates.contains_key(id) {
            return false;
        }
        let params = EntityLootParams {
            this: entity.clone(),
            damage: None,
            player: None,
            luck: 0.0,
        };
        let mut context = Context {
            data: self,
            random: random.clone(),
            biome: None,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: Some(&params),
            block: None,
        };
        let result = context.condition(&Value::String(id.to_string()));
        *random = context.random;
        result
    }

    /// Like `predicate_matches`, for a predicate condition value the
    /// caller loaded itself (a datapack file the bundle overlay does
    /// not carry).
    pub fn predicate_value_matches<R: RandomSource + Clone>(
        &self,
        value: &Value,
        entity: &LootEntity,
        random: &mut R,
    ) -> bool {
        let params = EntityLootParams {
            this: entity.clone(),
            damage: None,
            player: None,
            luck: 0.0,
        };
        let mut context = Context {
            data: self,
            random: random.clone(),
            biome: None,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: Some(&params),
            block: None,
        };
        let result = context.condition(value);
        *random = context.random;
        result
    }

    /// Whether a registry tag (`entity_type`, `damage_type`, `item`...) holds `id`.
    /// Whether a datapack item modifier id exists (`/item modify`).
    pub fn has_item_modifier(&self, id: &str) -> bool {
        self.modifiers.contains_key(id)
    }

    /// Apply one item modifier (registry id string, inline object or
    /// list) outside a loot table, for `/item modify`. Context-bound
    /// functions (copy_state, exploration_map...) see no block/entity
    /// and mostly no-op, as their conditions fail.
    pub fn apply_item_modifier<R: RandomSource + Clone>(
        &self,
        modifier: &Value,
        stack: LootStack,
        random: &mut R,
    ) -> LootStack {
        let mut context = Context {
            data: self,
            random: random.clone(),
            biome: None,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: None,
            block: None,
        };
        let result = context.modify(modifier, stack);
        *random = context.random;
        result
    }

    pub fn in_tag(&self, registry: &str, tag: &str, id: &str) -> bool {
        self.tag(registry, tag).iter().any(|m| m == id)
    }
    /// `EnchantmentHelper.getEnchantmentLevel(enchantment, entity)`: the best
    /// level on the items in the enchantment's slots.
    pub fn enchantment_level(&self, enchantment: &str, entity: &LootEntity) -> i32 {
        let Some(e) = self.enchantments.iter().find(|e| e.name == enchantment) else {
            return 0;
        };
        if !entity.living {
            return 0;
        }
        EQUIPMENT_SLOTS
            .iter()
            .filter(|slot| e.slots.iter().any(|g| slot_in_group(slot, g)))
            .filter_map(|slot| entity.item(slot))
            .map(|stack| item_level(stack, enchantment))
            .max()
            .unwrap_or(0)
    }
    /// Whether an item carries an enchantment with `prevent_equipment_drop`.
    pub fn prevents_equipment_drop(&self, stack: &LootStack) -> bool {
        stack.enchantments.iter().any(|(name, _)| {
            self.enchantments.iter().any(|e| {
                &e.name == name && !e.effects["minecraft:prevent_equipment_drop"].is_null()
            })
        })
    }
    /// `EnchantmentHelper.processEquipmentDropChance`: the victim's and the
    /// attacker's `equipment_drops` effects (Looting) applied to `chance`.
    pub fn equipment_drop_chance(&self, params: &EntityLootParams, chance: f32) -> f32 {
        // Enchantment.damageContext: no luck and no killing player.
        let damage_params = EntityLootParams {
            this: params.this.clone(),
            damage: params.damage.clone(),
            player: None,
            luck: 0.0,
        };
        let mut c = Context {
            data: self,
            random: LegacyRandom::new(0),
            biome: None,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: Some(&damage_params),
            block: None,
        };
        let mut chance = chance;
        c.equipment_drops(&params.this, "victim", &mut chance);
        if let Some(attacker) = params
            .damage
            .as_ref()
            .and_then(|d| d.source.as_ref())
            .filter(|a| a.living)
        {
            c.equipment_drops(attacker, "attacker", &mut chance);
        }
        chance
    }
    /// The members of a registry tag, nested tags expanded in place.
    pub fn tag_entries(&self, registry: &str, name: &str) -> Vec<String> {
        self.tag(registry, name)
    }
    /// Tag members in tag order (nested tags expanded in place, duplicates
    /// dropped).
    fn tag(&self, registry: &str, name: &str) -> Vec<String> {
        let key = (registry.to_owned(), name.to_owned());
        if let Some(cached) = self
            .tag_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&key)
        {
            return cached.as_ref().clone();
        }
        let expanded = self.expand_tag(registry, name);
        self.tag_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key, Arc::new(expanded.clone()));
        expanded
    }

    fn expand_tag(&self, registry: &str, name: &str) -> Vec<String> {
        fn visit(data: &LootData, registry: &str, name: &str, out: &mut Vec<String>, depth: u32) {
            if depth > 16 {
                return;
            }
            let Some(values) = data.tags.get(&(registry.to_owned(), name.to_owned())) else {
                return;
            };
            for v in values {
                let id = match v {
                    Value::String(s) => s.as_str(),
                    Value::Object(o) => o.get("id").and_then(Value::as_str).unwrap_or(""),
                    _ => continue,
                };
                match id.strip_prefix('#') {
                    Some(tag) => visit(data, registry, tag, out, depth + 1),
                    None if !out.iter().any(|x| x == id) => out.push(id.to_owned()),
                    None => {}
                }
            }
        }
        let mut out = Vec::new();
        visit(self, registry, name, &mut out, 0);
        out
    }
    /// A HolderSet: "#tag", "id" or a list of ids.
    fn holder_set(&self, registry: &str, v: &Value) -> Vec<String> {
        match v {
            Value::String(s) => match s.strip_prefix('#') {
                Some(tag) => self.tag(registry, tag),
                None => vec![s.clone()],
            },
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    }
    fn item_in(&self, item: &str, set: &Value) -> bool {
        self.holder_set("item", set).iter().any(|i| i == item)
    }
    fn facts(&self, item: &str) -> ItemFacts {
        self.items.get(item).cloned().unwrap_or(ItemFacts {
            max_stack: 64,
            ..ItemFacts::default()
        })
    }

    /// LootTable.getRandomItems with the given random (its state is
    /// advanced), luck and, for fishing, whether the hook is in open water.
    pub fn roll<R: RandomSource + Clone>(
        &self,
        table: &str,
        random: &mut R,
        luck: f32,
        biome: Option<&str>,
        open_water: Option<bool>,
    ) -> Vec<LootStack> {
        let Some(json) = self.tables.get(table) else {
            return Vec::new();
        };
        let mut c = Context {
            data: self,
            random: random.clone(),
            biome,
            visited: Vec::new(),
            luck,
            open_water,
            entity: None,
            block: None,
        };
        let mut items = Vec::new();
        c.table_raw(table, json, &mut |c, stack| c.data.split(stack, &mut items));
        *random = c.random;
        items
    }
    /// LootTable.getRandomItems for an entity context: the generated stacks
    /// after the stack splitter, in order. `random` is the table's random
    /// sequence (or the level random) and is advanced.
    pub fn roll_entity<R: RandomSource + Clone>(
        &self,
        table: &str,
        random: &mut R,
        params: &EntityLootParams,
    ) -> Vec<LootStack> {
        let Some(json) = self.tables.get(table) else {
            return Vec::new();
        };
        let mut c = Context {
            data: self,
            random: random.clone(),
            biome: None,
            visited: Vec::new(),
            luck: params.luck,
            open_water: None,
            entity: Some(params),
            block: None,
        };
        let mut items = Vec::new();
        c.table_raw(table, json, &mut |c, stack| c.data.split(stack, &mut items));
        *random = c.random;
        items
    }
    /// LootTable.getRandomItems with an empty context (a trial spawner's
    /// reward): the stacks after the stack splitter. `random` is the table's
    /// random sequence (or the level random) and is advanced.
    pub fn roll_split<R: RandomSource + Clone>(
        &self,
        table: &str,
        random: &mut R,
    ) -> Vec<LootStack> {
        let Some(json) = self.tables.get(table) else {
            return Vec::new();
        };
        let mut c = Context {
            data: self,
            random: random.clone(),
            biome: None,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: None,
            block: None,
        };
        let mut items = Vec::new();
        c.table_raw(table, json, &mut |c, stack| c.data.split(stack, &mut items));
        *random = c.random;
        items
    }
    /// `Block.getDrops`: evaluate a block loot table with its live state and
    /// tool instead of the empty context used by generic table rolls.
    pub fn roll_block<R: RandomSource + Clone>(
        &self,
        table: &str,
        random: &mut R,
        block: &BlockLootContext,
    ) -> Vec<LootStack> {
        let Some(json) = self.tables.get(table) else {
            return Vec::new();
        };
        let mut c = Context {
            data: self,
            random: random.clone(),
            biome: block.biome.as_deref(),
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: None,
            block: Some(block),
        };
        let mut items = Vec::new();
        c.table_raw(table, json, &mut |c, stack| c.data.split(stack, &mut items));
        *random = c.random;
        items
    }
    /// LootTable.createStackSplitter (every item is enabled).
    fn split(&self, stack: LootStack, items: &mut Vec<LootStack>) {
        let max = self.facts(&stack.item).max_stack.max(1);
        if stack.count < max {
            items.push(stack);
        } else {
            let mut count = stack.count;
            while count > 0 {
                let mut copy = stack.clone();
                copy.count = max.min(count);
                count -= copy.count;
                items.push(copy);
            }
        }
    }
    /// LootTable.fill into an empty container of `slots` slots with
    /// `RandomSource.create(seed)`; `biome` is the container's biome for
    /// location checks (None: no origin, checks fail).
    pub fn fill(
        &self,
        table: &str,
        seed: i64,
        slots: usize,
        biome: Option<&str>,
    ) -> Vec<Option<LootStack>> {
        self.fill_with(table, &mut LegacyRandom::new(seed), slots, biome)
    }
    /// LootTable.fill drawing from `random` (a seeded random or the table's
    /// random sequence), which is advanced.
    pub fn fill_with<R: RandomSource + Clone>(
        &self,
        table: &str,
        random: &mut R,
        slots: usize,
        biome: Option<&str>,
    ) -> Vec<Option<LootStack>> {
        let mut out = vec![None; slots];
        let Some(json) = self.tables.get(table) else {
            return out;
        };
        let mut c = Context {
            data: self,
            random: random.clone(),
            biome,
            visited: Vec::new(),
            luck: 0.0,
            open_water: None,
            entity: None,
            block: None,
        };
        let mut items = Vec::new();
        c.table_raw(table, json, &mut |c, stack| c.data.split(stack, &mut items));
        *random = c.random;
        let mut available: Vec<usize> = (0..slots).collect();
        shuffle(&mut available, random);
        shuffle_and_split(&mut items, available.len(), random);
        for stack in items {
            let Some(slot) = available.pop() else { break };
            out[slot] = (!stack.is_empty()).then_some(stack);
        }
        out
    }
}

/// `MobEffect.isInstantaneous`.
fn is_instantaneous(effect: &str) -> bool {
    matches!(
        effect,
        "minecraft:saturation" | "minecraft:instant_health" | "minecraft:instant_damage"
    )
}
/// The level of one enchantment on a stack (its `enchantments` component).
fn item_level(stack: &LootStack, enchantment: &str) -> i32 {
    stack
        .enchantments
        .iter()
        .find(|(n, _)| n == enchantment)
        .map_or(0, |(_, l)| *l)
}
/// Util.shuffle.
fn shuffle<T>(list: &mut [T], random: &mut impl RandomSource) {
    for i in (2..=list.len()).rev() {
        let j = random.next_int_bound(i as i32).unwrap_or(0) as usize;
        list.swap(i - 1, j);
    }
}
/// Mth.nextInt.
fn next_int(random: &mut impl RandomSource, min: i32, max: i32) -> i32 {
    if min >= max {
        min
    } else {
        random.next_int_bound(max - min + 1).unwrap_or(0) + min
    }
}
/// LootTable.shuffleAndSplitItems.
fn shuffle_and_split(result: &mut Vec<LootStack>, slots: usize, random: &mut impl RandomSource) {
    let mut splittable = Vec::new();
    result.retain(|s| {
        if s.is_empty() {
            false
        } else if s.count > 1 {
            splittable.push(s.clone());
            false
        } else {
            true
        }
    });
    while slots as i64 - result.len() as i64 - splittable.len() as i64 > 0 && !splittable.is_empty()
    {
        let index = next_int(random, 0, splittable.len() as i32 - 1) as usize;
        let mut stack = splittable.remove(index);
        let remove = next_int(random, 1, stack.count / 2).min(stack.count);
        let mut copy = stack.clone();
        copy.count = remove;
        stack.count -= remove;
        if stack.count > 1 && random.next_boolean() {
            splittable.push(stack);
        } else {
            result.push(stack);
        }
        if copy.count > 1 && random.next_boolean() {
            splittable.push(copy);
        } else {
            result.push(copy);
        }
    }
    result.append(&mut splittable);
    shuffle(result, random);
}

struct Context<'a, R> {
    data: &'a LootData,
    random: R,
    biome: Option<&'a str>,
    visited: Vec<String>,
    /// LootContext.getLuck.
    luck: f32,
    /// A fishing hook's `is_open_water` for `entity_properties` (None: no entity).
    open_water: Option<bool>,
    /// The entity, damage source and killer parameters.
    entity: Option<&'a EntityLootParams>,
    block: Option<&'a BlockLootContext>,
}
type Sink<'s, R> = dyn FnMut(&mut Context<'_, R>, LootStack) + 's;

impl<R: RandomSource> Context<'_, R> {
    /// A `LootContext.EntityTarget` parameter.
    fn target(&self, name: &str) -> Option<&LootEntity> {
        let p = self.entity?;
        match name {
            "this" => Some(&p.this),
            "attacker" => p.damage.as_ref()?.source.as_ref(),
            "direct_attacker" => p.damage.as_ref()?.direct.as_ref(),
            "attacking_player" => p.player.as_ref(),
            _ => None,
        }
    }
    /// The `ATTACKING_ENTITY` parameter when it is a living entity.
    fn living_attacker(&self) -> Option<&LootEntity> {
        self.target("attacker").filter(|a| a.living)
    }
    /// The `equipment_drops` effects on one entity's equipment
    /// (`runIterationOnEquipment`), for the given `enchanted` target.
    fn equipment_drops(&mut self, holder: &LootEntity, enchanted: &str, chance: &mut f32) {
        let data = self.data;
        for slot in EQUIPMENT_SLOTS {
            let Some(stack) = holder.item(slot) else {
                continue;
            };
            for (name, level) in &stack.enchantments {
                let Some(e) = data.enchantments.iter().find(|e| &e.name == name) else {
                    continue;
                };
                if !e.slots.iter().any(|g| slot_in_group(slot, g)) {
                    continue;
                }
                for effect in e.effects["minecraft:equipment_drops"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if effect["enchanted"].as_str() != Some(enchanted)
                        || effect["affected"].as_str().unwrap_or("victim") != "victim"
                    {
                        continue;
                    }
                    if !effect["requirements"].is_null() && !self.condition(&effect["requirements"])
                    {
                        continue;
                    }
                    let value = level_value(&effect["effect"]["value"], *level);
                    *chance = match effect["effect"]["type"].as_str().unwrap_or("") {
                        "minecraft:add" => *chance + value,
                        "minecraft:multiply" => *chance * value,
                        "minecraft:set" => value,
                        _ => *chance,
                    };
                }
            }
        }
    }
    /// EntityPredicate.matches (false without an entity).
    fn entity_matches(&self, p: &Value, e: Option<&LootEntity>) -> bool {
        self.data.entity_matches(p, e)
    }
    /// A number provider. An unknown type gives 0, as in items.rs `number`
    /// (a data pack's typo yields nothing rather than a full roll).
    fn int(&mut self, v: &Value) -> i32 {
        match v {
            Value::Number(_) => int_value(v).unwrap_or(0) as i32,
            Value::Object(_) => match v["type"].as_str().unwrap_or("") {
                "minecraft:constant" => self.int(&v["value"]),
                "minecraft:uniform" => {
                    let min = self.int(&v["min"]);
                    let max = self.int(&v["max"]);
                    next_int(&mut self.random, min, max)
                }
                "minecraft:binomial" => {
                    let n = self.int(&v["n"]);
                    let p = self.float(&v["p"]);
                    (0..n).filter(|_| self.random.next_float() < p).count() as i32
                }
                _ => 0,
            },
            _ => 0,
        }
    }
    fn float(&mut self, v: &Value) -> f32 {
        match v {
            Value::Number(n) => n.as_f64().unwrap_or(0.) as f32,
            Value::Object(_) => match v["type"].as_str().unwrap_or("") {
                "minecraft:constant" => self.float(&v["value"]),
                "minecraft:uniform" => {
                    let min = self.float(&v["min"]);
                    let max = self.float(&v["max"]);
                    if min >= max {
                        min
                    } else {
                        self.random.next_float() * (max - min) + min
                    }
                }
                _ => 0.,
            },
            _ => 0.,
        }
    }
    fn condition(&mut self, c: &Value) -> bool {
        let data = self.data;
        match c {
            Value::Null => true,
            Value::Array(list) => list.iter().all(|c| self.condition(c)),
            Value::String(id) => match data.predicates.get(id) {
                Some(p) => self.condition(p),
                None => false,
            },
            Value::Object(_) => match c["type"].as_str().unwrap_or("") {
                "minecraft:inverted" => !self.condition(&c["term"]),
                "minecraft:all_of" => c["terms"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|t| self.condition(t)),
                "minecraft:any_of" => c["terms"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| self.condition(t)),
                "minecraft:entity_properties" if self.entity.is_some() => {
                    let target = self.target(c["entity"].as_str().unwrap_or("this"));
                    c["predicate"].is_null() || self.entity_matches(&c["predicate"], target)
                }
                "minecraft:entity_properties"
                    if self.block.is_some_and(|block| block.this_entity)
                        && c["entity"].as_str() == Some("this")
                        && c["predicate"]
                            .as_object()
                            .is_none_or(|predicate| predicate.is_empty()) =>
                {
                    true
                }
                // FishingHookPredicate: the only entity property a hook has.
                "minecraft:entity_properties" => {
                    let predicate = &c["predicate"];
                    let fishing = &predicate["minecraft:type_specific/fishing_hook"];
                    let only_hook = predicate.as_object().is_some_and(|o| o.len() == 1);
                    match self.open_water {
                        Some(open) if only_hook && fishing.is_object() => fishing["in_open_water"]
                            .as_bool()
                            .is_none_or(|want| want == open),
                        _ => false,
                    }
                }
                "minecraft:killed_by_player" => self.entity.is_some_and(|p| p.player.is_some()),
                "minecraft:random_chance_with_enchanted_bonus" => {
                    let level = self.living_attacker().map_or(0, |a| {
                        data.enchantment_level(c["enchantment"].as_str().unwrap_or(""), a)
                    });
                    let chance = if level > 0 {
                        level_value(&c["enchanted_chance"], level)
                    } else {
                        c["unenchanted_chance"].as_f64().unwrap_or(0.) as f32
                    };
                    self.random.next_float() < chance
                }
                // DamageSourcePredicate (false without a damage source).
                "minecraft:damage_source_properties" => {
                    let Some(damage) = self.entity.and_then(|p| p.damage.as_ref()) else {
                        return false;
                    };
                    let p = &c["predicate"];
                    let tags_ok = p["tags"].as_array().into_iter().flatten().all(|t| {
                        let id = t["id"].as_str().unwrap_or("");
                        let has = match id.strip_prefix('#') {
                            Some(tag) => data.in_tag("damage_type", tag, &damage.kind),
                            None => id == damage.kind,
                        };
                        has == t["expected"].as_bool().unwrap_or(false)
                    });
                    tags_ok
                        && (p["direct_entity"].is_null()
                            || self.entity_matches(&p["direct_entity"], damage.direct.as_ref()))
                        && (p["source_entity"].is_null()
                            || self.entity_matches(&p["source_entity"], damage.source.as_ref()))
                        && p["is_direct"].as_bool().is_none_or(|want| {
                            let direct = match (&damage.source, &damage.direct) {
                                (Some(a), Some(b)) => a.kind == b.kind,
                                (None, None) => true,
                                _ => false,
                            };
                            direct == want
                        })
                }
                "minecraft:random_chance" => {
                    let chance = self.float(&c["chance"]);
                    self.random.next_float() < chance
                }
                "minecraft:table_bonus" => {
                    let Some(tool) = self.block.and_then(|block| block.tool.as_ref()) else {
                        return false;
                    };
                    let enchantment = c["enchantment"].as_str().unwrap_or_default();
                    let level = tool
                        .enchantments
                        .iter()
                        .find_map(|(name, level)| (name == enchantment).then_some(*level))
                        .unwrap_or(0)
                        .max(0) as usize;
                    let Some(chances) = c["chances"].as_array() else {
                        return false;
                    };
                    let Some(chance) = chances
                        .get(level.min(chances.len().saturating_sub(1)))
                        .and_then(Value::as_f64)
                    else {
                        return false;
                    };
                    self.random.next_float() < chance as f32
                }
                "minecraft:location_check" => self.block_location_matches(c),
                "minecraft:match_tool" => self
                    .block
                    .and_then(|block| block.tool.as_ref())
                    .is_some_and(|tool| data.item_matches(&c["predicate"], tool)),
                "minecraft:block_state_property" => {
                    let Some(block) = self.block else {
                        return false;
                    };
                    c["block"].as_str().is_none_or(|id| id == block.block)
                        && c["properties"].as_object().is_none_or(|properties| {
                            properties.iter().all(|(name, value)| {
                                value.as_str().is_some_and(|value| {
                                    block
                                        .properties
                                        .get(name)
                                        .is_some_and(|actual| actual == value)
                                })
                            })
                        })
                }
                "minecraft:match_block" => {
                    let Some(block) = self.block else {
                        return false;
                    };
                    data.holder_set("block", &c["blocks"])
                        .iter()
                        .any(|name| name == &block.block)
                        && c["state"].as_object().is_none_or(|properties| {
                            properties.iter().all(|(name, value)| {
                                value.as_str().is_some_and(|value| {
                                    block
                                        .properties
                                        .get(name)
                                        .is_some_and(|actual| actual == value)
                                })
                            })
                        })
                }
                "minecraft:survives_explosion" => {
                    let Some(radius) = self.block.and_then(|block| block.explosion_radius) else {
                        return true;
                    };
                    radius <= 1.0 || self.random.next_float() <= 1.0 / radius
                }
                // An unknown type fails, as in items.rs `condition`.
                _ => false,
            },
            _ => false,
        }
    }

    fn block_location_matches(&self, condition: &Value) -> bool {
        let Some(block_context) = self.block else {
            return false;
        };
        let offset = ["offsetX", "offsetY", "offsetZ"].map(|key| {
            condition[key]
                .as_i64()
                .and_then(|value| i32::try_from(value).ok())
                .unwrap_or(0)
        });
        let Some(location) = block_context.locations.get(&offset) else {
            return false;
        };
        let predicate = &condition["predicate"];
        let known_fields = ["block", "biomes"];
        if predicate.as_object().is_some_and(|fields| {
            fields
                .keys()
                .any(|key| !known_fields.contains(&key.as_str()))
        }) {
            return false;
        }
        let block_matches = if predicate["block"].is_null() {
            true
        } else {
            let block_predicate = &predicate["block"];
            let blocks_match = match &block_predicate["blocks"] {
                Value::Null => true,
                blocks => self
                    .data
                    .holder_set("block", blocks)
                    .iter()
                    .any(|id| id == &location.block),
            };
            blocks_match
                && block_predicate["state"]
                    .as_object()
                    .is_none_or(|properties| {
                        properties.iter().all(|(name, value)| {
                            value.as_str().is_some_and(|value| {
                                location
                                    .properties
                                    .get(name)
                                    .is_some_and(|actual| actual == value)
                            })
                        })
                    })
        };
        let biome_matches = match &predicate["biomes"] {
            Value::Null => true,
            set => location.biome.as_ref().is_some_and(|biome| {
                self.data
                    .holder_set("worldgen/biome", set)
                    .iter()
                    .any(|candidate| candidate == biome)
            }),
        };
        block_matches && biome_matches
    }
    /// An item modifier (typed object, inline list or registry reference).
    fn modify(&mut self, m: &Value, stack: LootStack) -> LootStack {
        let data = self.data;
        match m {
            Value::Null => stack,
            Value::Array(list) => list.iter().fold(stack, |s, f| self.modify(f, s)),
            Value::String(id) => match data.modifiers.get(id) {
                Some(f) => self.modify(f, stack),
                None => stack,
            },
            Value::Object(_) => {
                if !m["condition"].is_null() && !self.condition(&m["condition"]) {
                    return stack;
                }
                self.run(m, stack)
            }
            _ => stack,
        }
    }
    fn run(&mut self, f: &Value, mut stack: LootStack) -> LootStack {
        let data = self.data;
        match f["type"].as_str().unwrap_or("") {
            "minecraft:sequence" => {
                for function in f["functions"].as_array().into_iter().flatten() {
                    stack = self.modify(function, stack);
                }
            }
            "minecraft:set_count" => {
                let base = if f["add"].as_bool() == Some(true) {
                    stack.get_count()
                } else {
                    0
                };
                stack.count = base + self.int(&f["count"]);
            }
            "minecraft:copy_state" => {
                let Some(block) = self.block else {
                    return stack;
                };
                let id = "minecraft:block_state";
                let mut copied = stack
                    .components
                    .iter()
                    .find(|(component, _)| component == id)
                    .map(|(_, value)| value.clone())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                if let Value::Object(properties) = &mut copied {
                    for name in f["properties"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if let Some(value) = block.properties.get(name) {
                            properties.insert(name.to_owned(), Value::String(value.clone()));
                        }
                    }
                }
                if copied
                    .as_object()
                    .is_some_and(|properties| !properties.is_empty())
                {
                    stack.components.retain(|(component, _)| component != id);
                    stack.components.push((id.to_owned(), copied));
                }
            }
            "minecraft:copy_components" => {
                let Some(block) = self.block else {
                    return stack;
                };
                if f["source"].as_str() != Some("block_entity") {
                    return stack;
                }
                let included: Vec<&str> = f["include"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let excluded: Vec<&str> = f["exclude"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                for component in included {
                    if excluded.contains(&component) {
                        continue;
                    }
                    let Some(value) = copy_block_entity_component(block, component) else {
                        continue;
                    };
                    stack
                        .nbt_components
                        .retain(|(existing, _)| existing != component);
                    stack.nbt_components.push((component.to_owned(), value));
                }
            }
            "minecraft:apply_bonus" => {
                let enchantment = f["enchantment"].as_str().unwrap_or_default();
                let level = self
                    .block
                    .and_then(|block| block.tool.as_ref())
                    .and_then(|tool| {
                        tool.enchantments
                            .iter()
                            .find_map(|(name, level)| (name == enchantment).then_some(*level))
                    })
                    .unwrap_or(0)
                    .max(0);
                let count = stack.get_count();
                let bonus = match f["formula"].as_str().unwrap_or_default() {
                    "minecraft:ore_drops" if level > 0 => {
                        let multiplier = (next_int(&mut self.random, 0, level + 1) - 1).max(0) + 1;
                        count.saturating_mul(multiplier)
                    }
                    "minecraft:ore_drops" => count,
                    "minecraft:uniform_bonus_count" => {
                        let multiplier =
                            f["parameters"]["bonusMultiplier"].as_i64().unwrap_or(1) as i32;
                        count.saturating_add(next_int(
                            &mut self.random,
                            0,
                            level.saturating_mul(multiplier),
                        ))
                    }
                    "minecraft:binomial_with_bonus_count" => {
                        let extra = f["parameters"]["extra"].as_i64().unwrap_or(0) as i32;
                        let probability =
                            f["parameters"]["probability"].as_f64().unwrap_or(0.0) as f32;
                        let attempts = level.saturating_add(extra).max(0);
                        count.saturating_add(
                            (0..attempts)
                                .filter(|_| self.random.next_float() < probability)
                                .count() as i32,
                        )
                    }
                    _ => count,
                };
                stack.count = bonus;
            }
            "minecraft:explosion_decay" => {
                if let Some(radius) = self.block.and_then(|block| block.explosion_radius)
                    && radius > 1.0
                {
                    stack.count = (0..stack.get_count())
                        .filter(|_| self.random.next_float() <= 1.0 / radius)
                        .count() as i32;
                }
            }
            "minecraft:limit_count" => {
                let limit = &f["limit"];
                let mut count = stack.get_count();
                if let Some(min) = int_value(&limit["min"]) {
                    count = count.max(min as i32);
                }
                if let Some(max) = int_value(&limit["max"]) {
                    count = count.min(max as i32);
                }
                stack.count = count;
            }
            "minecraft:set_damage" => {
                let max = data.facts(&stack.item).max_damage;
                if max > 0 {
                    let base = if f["add"].as_bool() == Some(true) {
                        1. - stack.damage as f32 / max as f32
                    } else {
                        0.
                    };
                    let pct = 1. - (self.float(&f["damage"]) + base).clamp(0., 1.);
                    stack.damage = (pct * max as f32).floor() as i32;
                }
            }
            "minecraft:enchant_randomly" => {
                let book = stack.item == "minecraft:book";
                let check = !book && f["only_compatible"].as_bool().unwrap_or(true);
                let options: Vec<usize> = match f.get("options") {
                    Some(o) => data
                        .holder_set("enchantment", o)
                        .iter()
                        .filter_map(|n| data.enchantments.iter().position(|e| &e.name == n))
                        .collect(),
                    None => (0..data.enchantments.len()).collect(),
                };
                let options: Vec<usize> = options
                    .into_iter()
                    .filter(|&i| {
                        !check || data.item_in(&stack.item, &data.enchantments[i].supported)
                    })
                    .collect();
                if !options.is_empty() {
                    let pick = self
                        .random
                        .next_int_bound(options.len() as i32)
                        .unwrap_or(0) as usize;
                    let e = &data.enchantments[options[pick]];
                    let level = next_int(&mut self.random, 1, e.max_level);
                    if book {
                        stack.item = "minecraft:enchanted_book".into();
                    }
                    enchant(&mut stack, &e.name, level);
                }
            }
            "minecraft:enchant_with_levels" => {
                let cost = self.int(&f["levels"]);
                let source: Vec<usize> = match f.get("options") {
                    Some(o) => data
                        .holder_set("enchantment", o)
                        .iter()
                        .filter_map(|n| data.enchantments.iter().position(|e| &e.name == n))
                        .collect(),
                    None => (0..data.enchantments.len()).collect(),
                };
                let chosen = self.select_enchantments(&stack.item, cost, &source);
                if stack.item == "minecraft:book" {
                    stack.item = "minecraft:enchanted_book".into();
                }
                for (i, level) in chosen {
                    enchant(&mut stack, &data.enchantments[i].name, level);
                }
            }
            "minecraft:set_enchantments" => {
                if let Some(map) = f["enchantments"].as_object() {
                    set_enchantments(&mut stack, map, |value| self.int(value));
                }
            }
            "minecraft:set_potion" => stack.potion = f["id"].as_str().map(str::to_owned),
            "minecraft:set_stew_effect" => {
                let effects = f["effects"].as_array().cloned().unwrap_or_default();
                if stack.item == "minecraft:suspicious_stew" && !effects.is_empty() {
                    let pick = self
                        .random
                        .next_int_bound(effects.len() as i32)
                        .unwrap_or(0) as usize;
                    let effect = effects[pick]["type"].as_str().unwrap_or("");
                    let mut duration = self.int(&effects[pick]["duration"]);
                    // Seconds, unless the effect is instantaneous.
                    if !is_instantaneous(effect) {
                        duration *= 20;
                    }
                    // SuspiciousStewEffects.withEffectAdded
                    stack.stew_effects.push((effect.to_owned(), duration));
                }
            }
            "minecraft:set_ominous_bottle_amplifier" => {
                stack.ominous_amplifier = Some(self.int(&f["amplifier"]));
            }
            // SetInstrumentFunction: `options.getRandomElement(random)` becomes the item's
            // `instrument` component (a goat horn's tune).
            "minecraft:set_instrument" => {
                let options = data.holder_set("instrument", &f["options"]);
                if !options.is_empty() {
                    let pick = self
                        .random
                        .next_int_bound(options.len() as i32)
                        .unwrap_or(0) as usize;
                    stack
                        .components
                        .retain(|(k, _)| k != "minecraft:instrument");
                    stack.components.push((
                        "minecraft:instrument".to_owned(),
                        Value::String(options[pick].clone()),
                    ));
                }
            }
            // ToggleTooltips: each named component keeps or loses its tooltip
            // line; the `minecraft:tooltip_display` component carries the
            // hidden ids (and a `hide_tooltip` an earlier function set). The
            // item layer reads the component for its tooltip
            // (`item_tooltip::TooltipDisplay`), so the ids are kept as given.
            "minecraft:toggle_tooltips" => {
                let id = "minecraft:tooltip_display";
                let mut display = stack
                    .components
                    .iter()
                    .find(|(k, _)| k == id)
                    .map(|(_, v)| v.clone())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let mut hidden: Vec<Value> = display["hidden_components"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                for (component, shown) in f["toggles"].as_object().into_iter().flatten() {
                    hidden.retain(|h| h.as_str() != Some(component.as_str()));
                    if shown.as_bool() == Some(false) {
                        hidden.push(Value::String(component.clone()));
                    }
                }
                let Value::Object(map) = &mut display else {
                    unreachable!("an object above")
                };
                if hidden.is_empty() {
                    map.remove("hidden_components");
                } else {
                    map.insert("hidden_components".to_owned(), Value::Array(hidden));
                }
                stack.components.retain(|(k, _)| k != id);
                if display.as_object().is_none_or(|m| !m.is_empty()) {
                    stack.components.push((id.to_owned(), display));
                }
            }
            "minecraft:set_item" => {
                if let Some(item) = f["item"].as_str() {
                    stack.item = item.to_owned();
                }
            }
            // ExplorationMapFunction needs an origin; with one, the map is
            // taken as found here and the game runs the structure search
            // (it drops the map when nothing is found, as the filtered
            // map_id check after it would).
            "minecraft:exploration_map" => {
                stack.map = self.biome.is_some();
                if stack.map {
                    stack.exploration = Some(Box::new(ExplorationMap::from_json(f)));
                }
            }
            "minecraft:filtered" => {
                let pass = self.item_matches(&f["item_filter"], &stack);
                let branch = if pass { &f["on_pass"] } else { &f["on_fail"] };
                stack = self.modify(branch, stack);
            }
            "minecraft:discard" => stack.count = 0,
            // SetCustomDataFunction: the function's compound merges into the
            // `minecraft:custom_data` component the stack already has, a
            // nested compound key by key and any other value replaced. The
            // item layer keeps the component in `other`, where the spawn egg,
            // bucket and block entity code read it.
            "minecraft:set_custom_data" => {
                let id = "minecraft:custom_data";
                // `TagParser.LENIENT_CODEC`: the tag, and the component, may
                // be a compound or its SNBT text ("tag": "{a:1b}").
                let Some(tag) = compound_json(&f["tag"]) else {
                    return stack;
                };
                let mut data = stack
                    .components
                    .iter()
                    .find(|(k, _)| k == id)
                    .and_then(|(_, v)| compound_json(v))
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                merge_json(&mut data, &tag);
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), data));
            }
            "minecraft:enchanted_count_increase" => {
                if let Some(attacker) = self.living_attacker() {
                    let level =
                        data.enchantment_level(f["enchantment"].as_str().unwrap_or(""), attacker);
                    if level != 0 {
                        let addition = level as f32 * self.float(&f["count"]);
                        // ItemStack.grow(Math.round(addition)).
                        stack.count = stack.get_count() + (addition + 0.5).floor() as i32;
                        let limit = int_value(&f["limit"]).unwrap_or(0) as i32;
                        if limit > 0 && !stack.is_empty() && stack.count > limit {
                            stack.count = limit;
                        }
                    }
                }
            }
            "minecraft:furnace_smelt" => {
                if !stack.is_empty()
                    && let Some((_, result, count)) = data
                        .smelting
                        .iter()
                        .find(|(ingredient, _, _)| data.item_in(&stack.item, ingredient))
                {
                    let input = if f["use_input_count"].as_bool().unwrap_or(true) {
                        stack.count
                    } else {
                        1
                    };
                    let mut smelted = LootStack::new(result);
                    smelted.count = (input * count).min(data.facts(result).max_stack);
                    stack = smelted;
                }
            }
            // SetLoreFunction: the lines, each a text component, go through
            // the function's `ListOperation` over the `minecraft:lore`
            // component the stack already has. The item layer reads that
            // component back for the tooltip (`item_tooltip::lore_texts`), so
            // the lines are kept as written; the `resolutionContext` selectors
            // are not modelled.
            "minecraft:set_lore" => {
                let id = "minecraft:lore";
                let old = stack
                    .components
                    .iter()
                    .find(|(k, _)| k == id)
                    .and_then(|(_, v)| v.as_array().cloned())
                    .unwrap_or_default();
                let mut spec = f.clone();
                spec["values"] = f["lore"].clone();
                let lines = list_operation(&spec, old, Value::clone);
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), Value::Array(lines)));
            }
            // SetNameFunction: the component the target names (custom_name by
            // default). The entity-resolved selectors and scores are not
            // modelled; no table uses `entity`.
            "minecraft:set_name" if !f["name"].is_null() => {
                let target = f["target"].as_str().unwrap_or("custom_name");
                let id = format!("minecraft:{target}");
                stack.names.retain(|(k, _)| *k != id);
                stack.names.push((id, f["name"].clone()));
            }
            // SetCustomModelDataFunction: the model data's four lists, each
            // by a `ListOperation` over the component the stack already has.
            // Floats and colours come from number providers (drawn with the
            // loot random), flags and strings as they are written.
            "minecraft:set_custom_model_data" => {
                let id = "minecraft:custom_model_data";
                let content = stack.components.iter().find(|(k, _)| k == id);
                let mut content = content
                    .map(|(_, v)| v.clone())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let old = |key: &str| -> Vec<Value> {
                    content[key].as_array().cloned().unwrap_or_default()
                };
                let mut replaced: Vec<(&str, Vec<Value>)> = Vec::new();
                if f["floats"].is_object() {
                    let list =
                        list_operation(&f["floats"], old("floats"), |v| Value::from(self.float(v)));
                    replaced.push(("floats", list));
                }
                if f["flags"].is_object() {
                    let list = list_operation(&f["flags"], old("flags"), |v| {
                        Value::Bool(v.as_bool().unwrap_or(false))
                    });
                    replaced.push(("flags", list));
                }
                if f["strings"].is_object() {
                    let list = list_operation(&f["strings"], old("strings"), |v| {
                        Value::String(v.as_str().unwrap_or_default().to_owned())
                    });
                    replaced.push(("strings", list));
                }
                if f["colors"].is_object() {
                    let list =
                        list_operation(&f["colors"], old("colors"), |v| Value::from(self.int(v)));
                    replaced.push(("colors", list));
                }
                let Value::Object(map) = &mut content else {
                    unreachable!("an object above")
                };
                for (key, list) in replaced {
                    map.insert(key.to_owned(), Value::Array(list));
                }
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), content));
            }
            // SetBannerPatternFunction: the layers a banner or shield gets,
            // replacing the component's own list or added to its end
            // (`BannerPatternLayers.Builder.addAll` twice). A layer is a
            // pattern id and a dye name, so the list is kept as it came.
            "minecraft:set_banner_pattern" => {
                let id = "minecraft:banner_patterns";
                let layers = f["patterns"].as_array().cloned().unwrap_or_default();
                let layers = if f["append"].as_bool() == Some(true) {
                    stack
                        .components
                        .iter()
                        .find(|(k, _)| k == id)
                        .and_then(|(_, v)| v.as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .chain(layers)
                        .collect()
                } else {
                    layers
                };
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), Value::Array(layers)));
            }
            // SetBookCoverFunction: the written book's title, author and
            // generation, kept over the component the stack already carries (an
            // earlier function's) with its pages and resolved flag. The title is
            // a `Filterable` (raw text, filtered when a server filtered it), so
            // it is kept as it came; a non-book item takes the component too, as
            // any component may sit on any stack.
            "minecraft:set_book_cover" => {
                let id = "minecraft:written_book_content";
                let mut content = stack
                    .components
                    .iter()
                    .find(|(k, _)| k == id)
                    .map(|(_, v)| v.clone())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                if let Value::Object(map) = &mut content {
                    for field in ["title", "author"] {
                        if let Some(value) = f.get(field) {
                            map.insert(field.to_owned(), value.clone());
                        }
                    }
                    // `WrittenBookContent`'s generation is 0 to 3; the codec
                    // refuses the rest, so a table that asks for more is clamped
                    // as the item's own parse does.
                    if let Some(generation) = f["generation"].as_i64() {
                        map.insert("generation".to_owned(), Value::from(generation.clamp(0, 3)));
                    }
                }
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), content));
            }
            // SetWrittenBookPagesFunction: the pages go through the function's
            // `ListOperation` over the written book content the stack already
            // has, keeping its title, author and generation. The item layer
            // reads the content into the book's fields
            // (`item_data::written_book_from_tag`).
            "minecraft:set_written_book_pages" => {
                let id = "minecraft:written_book_content";
                let mut content = stack
                    .components
                    .iter()
                    .find(|(k, _)| k == id)
                    .map(|(_, v)| v.clone())
                    .filter(Value::is_object)
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let old = content["pages"].as_array().cloned().unwrap_or_default();
                let mut spec = f.clone();
                spec["values"] = f["pages"].clone();
                let pages = list_operation(&spec, old, Value::clone);
                if let Value::Object(map) = &mut content {
                    map.insert("pages".to_owned(), Value::Array(pages));
                }
                stack.components.retain(|(k, _)| k != id);
                stack.components.push((id.to_owned(), content));
            }
            // SetComponentsFunction: the patch's components, applied when the
            // stack becomes an item (trim on worn armour, see `mobs::finalize`).
            "minecraft:set_components" => {
                for (id, value) in f["components"].as_object().into_iter().flatten() {
                    stack.components.retain(|(k, _)| k != id);
                    stack.components.push((id.clone(), value.clone()));
                }
            }
            // Lore and other data without random draws.
            _ => {}
        }
        stack
    }
    /// ItemPredicate subset used by filtered modifiers and equipment.
    fn item_matches(&self, p: &Value, stack: &LootStack) -> bool {
        self.data.item_matches(p, stack)
    }
    /// EnchantmentHelper.selectEnchantment.
    fn select_enchantments(
        &mut self,
        item: &str,
        mut cost: i32,
        source: &[usize],
    ) -> Vec<(usize, i32)> {
        let data = self.data;
        let mut results = Vec::new();
        let Some(value) = data.facts(item).enchantable else {
            return results;
        };
        cost += 1
            + self.random.next_int_bound(value / 4 + 1).unwrap_or(0)
            + self.random.next_int_bound(value / 4 + 1).unwrap_or(0);
        let span = (self.random.next_float() + self.random.next_float() - 1.) * 0.15;
        cost = ((cost as f32 + cost as f32 * span + 0.5).floor() as i32).max(1);
        let book = item == "minecraft:book";
        let mut available: Vec<(usize, i32)> = Vec::new();
        for &i in source {
            let e = &data.enchantments[i];
            let primary = data.item_in(item, &e.supported)
                && e.primary.as_ref().is_none_or(|p| data.item_in(item, p));
            if !primary && !book {
                continue;
            }
            for level in (1..=e.max_level).rev() {
                if cost >= e.min_cost(level) && cost <= e.max_cost(level) {
                    available.push((i, level));
                    break;
                }
            }
        }
        if available.is_empty() {
            return results;
        }
        let pick = |random: &mut R, list: &[(usize, i32)]| -> Option<(usize, i32)> {
            let total: i32 = list.iter().map(|&(i, _)| data.enchantments[i].weight).sum();
            if total <= 0 {
                return None;
            }
            let mut selection = random.next_int_bound(total).unwrap_or(0);
            for &entry in list {
                selection -= data.enchantments[entry.0].weight;
                if selection < 0 {
                    return Some(entry);
                }
            }
            None
        };
        results.extend(pick(&mut self.random, &available));
        while self.random.next_int_bound(50).unwrap_or(0) <= cost {
            if let Some(&(last, _)) = results.last() {
                available.retain(|&(i, _)| self.compatible(last, i));
            }
            if available.is_empty() {
                break;
            }
            results.extend(pick(&mut self.random, &available));
            cost /= 2;
        }
        results
    }
    /// Enchantment.areCompatible.
    fn compatible(&self, a: usize, b: usize) -> bool {
        let data = self.data;
        let (ea, eb) = (&data.enchantments[a], &data.enchantments[b]);
        a != b
            && !data
                .holder_set("enchantment", &ea.exclusive)
                .contains(&eb.name)
            && !data
                .holder_set("enchantment", &eb.exclusive)
                .contains(&ea.name)
    }
    /// LootTable.getRandomItemsRaw.
    fn table_raw(&mut self, name: &str, table: &Value, sink: &mut Sink<'_, R>) {
        if self.visited.iter().any(|v| v == name) {
            return;
        }
        self.visited.push(name.to_owned());
        let table_modifier = &table["modifier"];
        for pool in table["pools"].as_array().into_iter().flatten() {
            if !pool["condition"].is_null() && !self.condition(&pool["condition"]) {
                continue;
            }
            let bonus = if pool["bonus_rolls"].is_null() {
                0.0
            } else {
                self.float(&pool["bonus_rolls"])
            };
            let rolls = self.int(&pool["rolls"]) + (bonus * self.luck).floor() as i32;
            for _ in 0..rolls {
                self.add_random_item(pool, &mut |c, stack| {
                    let stack = c.modify(&pool["modifier"], stack);
                    let stack = c.modify(table_modifier, stack);
                    sink(c, stack);
                });
            }
        }
        self.visited.pop();
    }
    /// LootPool.addRandomItem.
    fn add_random_item(&mut self, pool: &Value, sink: &mut Sink<'_, R>) {
        let mut valid: Vec<Choice<'_>> = Vec::new();
        for entry in pool["entries"].as_array().into_iter().flatten() {
            self.expand(entry, &mut valid);
        }
        // EntryBase.getWeight: max(floor(weight + quality * luck), 0).
        let luck = self.luck;
        let weight = |c: &Choice<'_>| {
            let e = c.entry;
            let w = int_value(&e["weight"]).unwrap_or(1) as f32
                + int_value(&e["quality"]).unwrap_or(0) as f32 * luck;
            w.floor().max(0.0) as i32
        };
        let total: i32 = valid.iter().map(&weight).sum();
        if total == 0 || valid.is_empty() {
            return;
        }
        let chosen = if valid.len() == 1 {
            valid.swap_remove(0)
        } else {
            let mut index = self.random.next_int_bound(total).unwrap_or(0);
            let Some(at) = valid.iter().position(|e| {
                index -= weight(e);
                index < 0
            }) else {
                return;
            };
            valid.swap_remove(at)
        };
        self.create(&chosen, sink);
    }
    /// LootPoolEntryContainer.expand: the singleton entries that can run.
    fn expand<'v>(&mut self, entry: &'v Value, out: &mut Vec<Choice<'v>>) -> bool {
        if !entry["condition"].is_null() && !self.condition(&entry["condition"]) {
            return false;
        }
        let children = || entry["children"].as_array().into_iter().flatten();
        match entry["type"].as_str().unwrap_or("") {
            "minecraft:alternatives" => children().any(|c| self.expand(c, out)),
            "minecraft:group" => {
                for c in children() {
                    self.expand(c, out);
                }
                true
            }
            "minecraft:sequence" => {
                for c in children() {
                    if !self.expand(c, out) {
                        return false;
                    }
                }
                true
            }
            "minecraft:item" | "minecraft:empty" | "minecraft:loot_table" => {
                if int_value(&entry["weight"]).unwrap_or(1) > 0 {
                    out.push(Choice { entry, item: None });
                }
                true
            }
            // TagEntry: one choice per item when expanded, else one for all.
            "minecraft:tag" => {
                if entry["expand"].as_bool().unwrap_or(false) {
                    let items = self.data.holder_set("item", &entry["items"]);
                    for item in items {
                        if int_value(&entry["weight"]).unwrap_or(1) > 0 {
                            out.push(Choice {
                                entry,
                                item: Some(item),
                            });
                        }
                    }
                    true
                } else {
                    if int_value(&entry["weight"]).unwrap_or(1) > 0 {
                        out.push(Choice { entry, item: None });
                    }
                    true
                }
            }
            _ => false,
        }
    }
    /// LootPoolEntry.createItemStack with the entry's modifier.
    fn create(&mut self, choice: &Choice<'_>, sink: &mut Sink<'_, R>) {
        let entry = choice.entry;
        let modifier = &entry["modifier"];
        let mut out = |c: &mut Context<'_, R>, stack: LootStack| {
            let stack = c.modify(modifier, stack);
            sink(c, stack);
        };
        match entry["type"].as_str().unwrap_or("") {
            "minecraft:item" => {
                let stack = LootStack::new(entry["name"].as_str().unwrap_or("minecraft:air"));
                out(self, stack);
            }
            "minecraft:tag" => match &choice.item {
                Some(item) => out(self, LootStack::new(item)),
                None => {
                    for item in self.data.holder_set("item", &entry["items"]) {
                        out(self, LootStack::new(&item));
                    }
                }
            },
            "minecraft:loot_table" => match &entry["value"] {
                Value::String(name) => {
                    if let Some(table) = self.data.tables.get(name) {
                        self.table_raw(name, table, &mut out);
                    }
                }
                inline @ Value::Object(_) => self.table_raw("<inline>", inline, &mut out),
                _ => {}
            },
            _ => {}
        }
    }
}
/// A pool entry that can be chosen (an expanded tag entry names its item).
struct Choice<'v> {
    entry: &'v Value,
    item: Option<String>,
}
/// `SetEnchantmentsFunction.run`: set each enchantment in `map` to its level
/// and keep the others (a book transmutes to an enchanted book first).
fn set_enchantments(
    stack: &mut LootStack,
    map: &serde_json::Map<String, serde_json::Value>,
    mut level: impl FnMut(&serde_json::Value) -> i32,
) {
    if stack.item == "minecraft:book" {
        stack.item = "minecraft:enchanted_book".into();
    }
    for (name, value) in map {
        enchant(stack, name, level(value).max(0));
    }
}

fn enchant(stack: &mut LootStack, name: &str, level: i32) {
    match stack.enchantments.iter_mut().find(|(n, _)| n == name) {
        Some(slot) => slot.1 = level,
        None => stack.enchantments.push((name.to_owned(), level)),
    }
}

#[cfg(test)]
mod namespace_tests {
    use super::*;

    #[test]
    fn set_enchantments_replaces_the_levels() {
        let mut stack = LootStack::new("minecraft:book");
        stack.enchantments.push(("minecraft:sharpness".into(), 1));
        stack.enchantments.push(("minecraft:mending".into(), 1));
        let map = serde_json::json!({"minecraft:sharpness": 2, "minecraft:unbreaking": 3});
        set_enchantments(&mut stack, map.as_object().unwrap(), |value| {
            value.as_i64().unwrap_or(0) as i32
        });
        assert_eq!(&*stack.item, "minecraft:enchanted_book");
        assert_eq!(
            stack.enchantments,
            [
                ("minecraft:sharpness".to_owned(), 2),
                ("minecraft:mending".to_owned(), 1),
                ("minecraft:unbreaking".to_owned(), 3),
            ]
        );
    }

    /// The same root and packs share one map while it is held; other packs
    /// get their own.
    #[test]
    fn loot_tables_are_shared_per_root_and_packs() {
        let root = std::env::temp_dir().join(format!("horizon-loot-share-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("data/minecraft/loot_table/chests")).unwrap();
        fs::write(
            root.join("data/minecraft/loot_table/chests/a.json"),
            r#"{"pools": []}"#,
        )
        .unwrap();
        let first = shared_tables(&root, &PackOverlay::NONE).unwrap();
        let again = shared_tables(&root, &PackOverlay::NONE).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert!(first.contains_key("minecraft:chests/a"));
        let files = [(
            "loot_table/minecraft:chests/b".to_owned(),
            vec![br#"{"pools": []}"#.to_vec()],
        )];
        let packs = shared_tables(&root, &PackOverlay { files: &files }).unwrap();
        assert!(!Arc::ptr_eq(&first, &packs));
        assert!(packs.contains_key("minecraft:chests/b"));
        // A table changed at the same path while `first` is still held: the
        // new file is read, not the held map.
        fs::write(
            root.join("data/minecraft/loot_table/chests/a.json"),
            r#"{"pools": [], "random_sequence": "minecraft:chests/a"}"#,
        )
        .unwrap();
        let changed = shared_tables(&root, &PackOverlay::NONE).unwrap();
        assert!(!Arc::ptr_eq(&first, &changed));
        assert!(
            changed["minecraft:chests/a"]
                .get("random_sequence")
                .is_some()
        );
        assert!(first["minecraft:chests/a"].get("random_sequence").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    /// A table kept as its text reads back as the file's JSON (floats, big
    /// integers, nesting, key order); a file that is not JSON still fails
    /// the load.
    #[test]
    fn loot_tables_read_back_as_loaded() {
        let root = std::env::temp_dir().join(format!("horizon-loot-text-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("data/minecraft/loot_table/blocks");
        fs::create_dir_all(&dir).unwrap();
        let table = r#"{"type": "minecraft:block", "pools": [{"rolls": 1.5,
            "bonus_rolls": 0.1, "entries": [{"type": "minecraft:item", "name": "minecraft:stone",
            "weight": 9007199254740993, "functions": [{"function": "minecraft:set_count",
            "count": {"type": "minecraft:uniform", "min": -2.25e-7, "max": 1e300}}]}]}],
            "z": null, "a": [true, false, "\u00e9\n"]}"#;
        fs::write(dir.join("stone.json"), table).unwrap();
        let tables = shared_tables(&root, &PackOverlay::NONE).unwrap();
        let expected: Value = serde_json::from_str(table).unwrap();
        assert_eq!(tables.get("minecraft:blocks/stone"), Some(&expected));
        assert_eq!(tables.len(), 1);
        assert!(tables.get("minecraft:blocks/dirt").is_none());
        drop(tables);
        fs::write(dir.join("dirt.json"), r#"{"pools": [}"#).unwrap();
        assert!(shared_tables(&root, &PackOverlay::NONE).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    /// A content mods' root: the mods' loot tables and tags load beside
    /// vanilla's, under their own namespaces.
    #[test]
    fn loads_every_namespace() {
        let root = std::env::temp_dir().join(format!("horizon-loot-ns-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files = [
            ("items.json", r#"{"minecraft:bread": {}}"#),
            (
                "data/minecraft/loot_table/chests/village.json",
                r#"{"pools": []}"#,
            ),
            (
                "data/kaisyn/loot_table/village/forest/house.json",
                r#"{"pools": []}"#,
            ),
            (
                "data/kaisyn/tags/item/food.json",
                r#"{"values": ["minecraft:bread"]}"#,
            ),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        assert!(data.has_table("minecraft:chests/village"));
        assert!(data.has_table("kaisyn:village/forest/house"));
        assert!(!data.has_table("minecraft:village/forest/house"));
        assert!(data.in_tag("item", "kaisyn:food", "minecraft:bread"));
        // Rolls and weights written as floats (Towns and Towers' tables).
        let table = r#"{"pools": [{"rolls": {"type": "minecraft:uniform", "min": 3.0, "max": 3.0},
            "entries": [{"type": "minecraft:item", "name": "minecraft:bread", "weight": 2.0}]}]}"#;
        fs::write(
            root.join("data/kaisyn/loot_table/village/forest/house.json"),
            table,
        )
        .unwrap();
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("kaisyn:village/forest/house", 1, 27, None);
        let count: i32 = filled.iter().flatten().map(|s| s.count).sum();
        assert_eq!(count, 3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn block_loot_uses_tool_and_live_block_state_context() {
        let root = std::env::temp_dir().join(format!("horizon-block-loot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files = [
            (
                "items.json",
                r#"{"minecraft:air":{},"minecraft:stone":{"minecraft:max_stack_size":64},"minecraft:cobblestone":{"minecraft:max_stack_size":64},"minecraft:oak_log":{"minecraft:max_stack_size":64}}"#,
            ),
            (
                "data/minecraft/loot_table/blocks/stone.json",
                r#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:alternatives","children":[{"type":"minecraft:item","condition":"minecraft:tool/can_silk_touch","name":"minecraft:stone"},{"type":"minecraft:item","condition":{"type":"minecraft:survives_explosion"},"name":"minecraft:cobblestone"}]}]}]}"#,
            ),
            (
                "data/minecraft/loot_table/blocks/oak_log.json",
                r#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","condition":{"type":"minecraft:block_state_property","block":"minecraft:oak_log","properties":{"axis":"y"}},"name":"minecraft:oak_log"}]}]}"#,
            ),
            (
                "data/minecraft/predicate/tool/can_silk_touch.json",
                r#"{"type":"minecraft:match_tool","predicate":{"predicates":{"minecraft:enchantments":[{"enchantments":"minecraft:silk_touch","levels":{"min":1}}]}}}"#,
            ),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let mut random = LegacyRandom::new(41);
        let empty_hand = BlockLootContext {
            block: "minecraft:stone".into(),
            ..BlockLootContext::default()
        };
        assert_eq!(
            data.roll_block("minecraft:blocks/stone", &mut random, &empty_hand)[0].item,
            "minecraft:cobblestone"
        );

        let mut silk_tool = LootStack::new("minecraft:diamond_pickaxe");
        silk_tool
            .enchantments
            .push(("minecraft:silk_touch".into(), 1));
        let silk_hand = BlockLootContext {
            block: "minecraft:stone".into(),
            tool: Some(silk_tool),
            ..BlockLootContext::default()
        };
        assert_eq!(
            data.roll_block("minecraft:blocks/stone", &mut random, &silk_hand)[0].item,
            "minecraft:stone"
        );

        let log = BlockLootContext {
            block: "minecraft:oak_log".into(),
            properties: [("axis".into(), "y".into())].into(),
            ..BlockLootContext::default()
        };
        assert_eq!(
            data.roll_block("minecraft:blocks/oak_log", &mut random, &log)[0].item,
            "minecraft:oak_log"
        );
        let wrong_axis = BlockLootContext {
            properties: [("axis".into(), "x".into())].into(),
            ..log
        };
        assert!(
            data.roll_block("minecraft:blocks/oak_log", &mut random, &wrong_axis)
                .is_empty()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn official_26_3_stone_loot_uses_real_vanilla_predicates() {
        let Some(root) = std::env::var_os("BORIZON_SERVER_RESOURCES") else {
            return;
        };
        let data = LootData::load(&Path::new(&root), &PackOverlay::NONE).unwrap();
        assert_eq!(
            data.mining_speed(Some("minecraft:diamond_pickaxe"), "minecraft:stone"),
            8.0
        );
        assert!(data.correct_tool_for_drops(Some("minecraft:diamond_pickaxe"), "minecraft:stone"));
        assert_eq!(data.mining_speed(None, "minecraft:stone"), 1.0);
        assert!(!data.correct_tool_for_drops(None, "minecraft:stone"));
        let mut random = LegacyRandom::new(41);
        let hand = BlockLootContext {
            block: "minecraft:stone".into(),
            ..BlockLootContext::default()
        };
        assert_eq!(
            data.roll_block("minecraft:blocks/stone", &mut random, &hand)[0].item,
            "minecraft:cobblestone"
        );
        let mut silk = LootStack::new("minecraft:diamond_pickaxe");
        silk.enchantments.push(("minecraft:silk_touch".into(), 1));
        let hand = BlockLootContext {
            tool: Some(silk),
            ..hand
        };
        assert_eq!(
            data.roll_block("minecraft:blocks/stone", &mut random, &hand)[0].item,
            "minecraft:stone"
        );
    }

    /// `SetCustomModelDataFunction`: each of the model data's four lists goes
    /// through its `ListOperation` over the component the stack already has -
    /// floats appended, flags and strings replaced, a colour inserted first -
    /// and the lists no operation names are left as the earlier function wrote
    /// them.
    #[test]
    fn set_custom_model_data_applies_each_list_operation() {
        let root = std::env::temp_dir().join(format!("horizon-loot-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:stick",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:custom_model_data": {"floats": [1.0], "strings": ["old"]}}},
                {"type": "minecraft:set_custom_model_data",
                 "floats": {"mode": "append", "values": [{"type": "minecraft:constant", "value": 2.0}]},
                 "flags": {"mode": "replace_all", "values": [true]},
                 "strings": {"mode": "replace_all", "values": ["new"]},
                 "colors": {"mode": "insert", "offset": 0, "values": [{"type": "minecraft:constant", "value": 16711680}]}}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:stick": {}}"#),
            ("data/minecraft/loot_table/chests/model.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/model", 3, 27, None);
        let stack = filled.iter().flatten().next().expect("a stick");
        let component: Vec<_> = stack
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:custom_model_data")
            .collect();
        assert_eq!(component.len(), 1, "{:?}", stack.components);
        let component = &component[0].1;
        assert_eq!(component["floats"], serde_json::json!([1.0, 2.0]));
        assert_eq!(component["flags"], serde_json::json!([true]));
        assert_eq!(component["strings"], serde_json::json!(["new"]));
        assert_eq!(component["colors"], serde_json::json!([16711680]));
        let _ = fs::remove_dir_all(&root);
    }

    /// The edges `ListOperation` names but a table rarely reaches: a section
    /// replacement of a known size, and an offset past the end, which vanilla
    /// logs and ignores instead of failing the roll.
    #[test]
    fn list_operations_replace_a_section_and_ignore_a_far_offset() {
        let int = |v: &Value| v.as_i64().unwrap() as i32;
        let section = serde_json::json!({
            "mode": "replace_section", "offset": 1, "size": 1, "values": [9],
        });
        assert_eq!(list_operation(&section, vec![1, 2, 3], int), [1, 9, 3]);
        // No size: the new values' own length.
        let section = serde_json::json!({"mode": "replace_section", "offset": 0, "values": [7, 8]});
        assert_eq!(list_operation(&section, vec![1, 2, 3], int), [7, 8, 3]);
        // Past the end: nothing changes.
        let past = serde_json::json!({"mode": "insert", "offset": 9, "values": [4]});
        assert_eq!(list_operation(&past, vec![1, 2], int), [1, 2]);
        // A mode the codec would refuse reads as a replacement.
        let unknown = serde_json::json!({"mode": "sideways", "values": [5]});
        assert_eq!(list_operation(&unknown, vec![1, 2], int), [5]);
    }

    /// `SetLoreFunction`: a loot table's lines join the `minecraft:lore`
    /// component an earlier function wrote when the mode appends, and are the
    /// whole list when it does not; the item layer reads the component back
    /// for the tooltip.
    #[test]
    fn set_lore_appends_and_replaces_the_lore_lines() {
        let root = std::env::temp_dir().join(format!("horizon-loot-lore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:stick",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:lore": [{"text": "old"}]}},
                {"type": "minecraft:set_lore", "mode": "append", "lore": [{"text": "new"}]}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:stick": {}}"#),
            ("data/minecraft/loot_table/chests/lore.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/lore", 3, 27, None);
        let stack = filled.iter().flatten().next().expect("a stick");
        let component: Vec<_> = stack
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:lore")
            .collect();
        assert_eq!(component.len(), 1, "{:?}", stack.components);
        assert_eq!(
            component[0].1,
            serde_json::json!([{"text": "old"}, {"text": "new"}])
        );
        // `replace_all`: the function's lines are the whole list.
        fs::write(
            root.join("data/minecraft/loot_table/chests/lore.json"),
            table.replace(r#""mode": "append""#, r#""mode": "replace_all""#),
        )
        .unwrap();
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/lore", 3, 27, None);
        let stack = filled.iter().flatten().next().expect("a stick");
        let component: Vec<_> = stack
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:lore")
            .collect();
        assert_eq!(component[0].1, serde_json::json!([{"text": "new"}]));
        let _ = fs::remove_dir_all(&root);
    }

    /// `SetBannerPatternFunction`: a banner from a loot table gets the layers
    /// the table names - over the ones an earlier function wrote when the
    /// function appends, and alone when it does not.
    #[test]
    fn set_banner_pattern_writes_the_layers() {
        let root = std::env::temp_dir().join(format!("horizon-loot-banner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:white_banner",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:banner_patterns": [{"pattern": "minecraft:stripe_bottom", "color": "red"}]}},
                {"type": "minecraft:set_banner_pattern", "append": true,
                 "patterns": [{"pattern": "minecraft:border", "color": "blue"}]}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:white_banner": {}}"#),
            ("data/minecraft/loot_table/chests/banner.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/banner", 5, 27, None);
        let banner = filled.iter().flatten().next().expect("a banner");
        let component: Vec<_> = banner
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:banner_patterns")
            .collect();
        assert_eq!(component.len(), 1, "{:?}", banner.components);
        assert_eq!(
            component[0].1,
            serde_json::json!([
                {"pattern": "minecraft:stripe_bottom", "color": "red"},
                {"pattern": "minecraft:border", "color": "blue"},
            ])
        );
        // Without `append` the function's layers are the whole list.
        let table = table.replace(r#""append": true,"#, r#""append": false,"#);
        fs::write(
            root.join("data/minecraft/loot_table/chests/banner.json"),
            table,
        )
        .unwrap();
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/banner", 5, 27, None);
        let banner = filled.iter().flatten().next().expect("a banner");
        let component: Vec<_> = banner
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:banner_patterns")
            .collect();
        assert_eq!(
            component[0].1,
            serde_json::json!([{"pattern": "minecraft:border", "color": "blue"}])
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// `SetBookCoverFunction`: a written book from a loot table carries the
    /// title (raw text) and author the table names, over a component that is
    /// already there, keeping its pages.
    #[test]
    fn set_book_cover_titles_the_written_book() {
        let root = std::env::temp_dir().join(format!("horizon-loot-book-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:written_book",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:written_book_content": {"title": {"raw": "Old"}, "author": "Nobody", "pages": [{"raw": "page one"}]}}},
                {"type": "minecraft:set_book_cover", "title": {"raw": "A Guide"}, "author": "Cartographer", "generation": 2}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:written_book": {}}"#),
            ("data/minecraft/loot_table/chests/book.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/book", 7, 27, None);
        let book = filled.iter().flatten().next().expect("a book");
        let content: Vec<_> = book
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:written_book_content")
            .collect();
        assert_eq!(content.len(), 1, "{:?}", book.components);
        let content = &content[0].1;
        assert_eq!(content["title"]["raw"], "A Guide");
        assert_eq!(content["author"], "Cartographer");
        assert_eq!(content["generation"], 2);
        // The pages an earlier function wrote are still the book's.
        assert_eq!(content["pages"][0]["raw"], "page one");
        let _ = fs::remove_dir_all(&root);
    }

    /// `SetWrittenBookPagesFunction`: the function's pages go through its
    /// `ListOperation` over the written book content an earlier function
    /// wrote, keeping the title and author; the item layer reads the content
    /// into the book's fields.
    #[test]
    fn set_written_book_pages_applies_the_page_operation() {
        let root = std::env::temp_dir().join(format!("horizon-loot-pages-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:written_book",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:written_book_content": {"title": {"raw": "A Guide"}, "author": "Cartographer", "pages": [{"raw": "page one"}]}}},
                {"type": "minecraft:set_written_book_pages", "mode": "append", "pages": [{"raw": "page two"}]}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:written_book": {}}"#),
            ("data/minecraft/loot_table/chests/pages.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/pages", 11, 27, None);
        let book = filled.iter().flatten().next().expect("a book");
        let content: Vec<_> = book
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:written_book_content")
            .collect();
        assert_eq!(content.len(), 1, "{:?}", book.components);
        assert_eq!(
            content[0].1,
            serde_json::json!({
                "title": {"raw": "A Guide"},
                "author": "Cartographer",
                "pages": [{"raw": "page one"}, {"raw": "page two"}],
            })
        );
        // `replace_all`: the function's pages are the whole list.
        fs::write(
            root.join("data/minecraft/loot_table/chests/pages.json"),
            table.replace(r#""mode": "append""#, r#""mode": "replace_all""#),
        )
        .unwrap();
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/pages", 11, 27, None);
        let book = filled.iter().flatten().next().expect("a book");
        let content: Vec<_> = book
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:written_book_content")
            .collect();
        assert_eq!(
            content[0].1,
            serde_json::json!({
                "title": {"raw": "A Guide"},
                "author": "Cartographer",
                "pages": [{"raw": "page two"}],
            })
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// `SetInstrumentFunction`: a goat horn from a loot table gets one of the options as its instrument.
    #[test]
    fn set_instrument_picks_one_of_its_options() {
        let root = std::env::temp_dir().join(format!("horizon-loot-horn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r##"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:goat_horn",
            "modifier": [{"type": "minecraft:set_instrument", "options": ["minecraft:ponder_goat_horn", "minecraft:sing_goat_horn"]}]}]}]}"##;
        let files = [
            ("items.json", r#"{"minecraft:goat_horn": {}}"#),
            ("data/minecraft/loot_table/chests/horn.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for seed in (0..40).map(|n| n * 7_919) {
            let filled = data.fill("minecraft:chests/horn", seed, 27, None);
            let horn = filled.iter().flatten().next().expect("a horn");
            let instrument: Vec<_> = horn
                .components
                .iter()
                .filter(|(k, _)| k == "minecraft:instrument")
                .collect();
            assert_eq!(instrument.len(), 1, "{:?}", horn.components);
            seen.insert(instrument[0].1.as_str().unwrap().to_owned());
        }
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            ["minecraft:ponder_goat_horn", "minecraft:sing_goat_horn"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    // `content_id`'s tag key shape (`tags/<ns>:<registry>/<path>`) through
    // `tag_kind`: the id loses the registry segment, keeps the namespace.
    #[test]
    fn tag_kind_yields_tag_loader_ids_for_content_id_keys() {
        let overlay = PackOverlay {
            files: &[
                (
                    "tags/minecraft:item/food".to_owned(),
                    vec![br#"{"values": ["minecraft:bread"]}"#.to_vec()],
                ),
                (
                    "tags/minecraft:enchantment/trades/desert_common".to_owned(),
                    vec![br#"{"values": ["minecraft:infinity"]}"#.to_vec()],
                ),
            ],
        };
        let item: Vec<_> = overlay.tag_kind("item").map(|(id, _)| id).collect();
        assert_eq!(item, ["minecraft:food"]);
        let enchantment: Vec<_> = overlay.tag_kind("enchantment").map(|(id, _)| id).collect();
        assert_eq!(enchantment, ["minecraft:trades/desert_common"]);
        // Another registry's files stay out.
        assert_eq!(overlay.tag_kind("instrument").count(), 0);
    }

    /// A pack's tag file joins the game's own in `TagLoader` order, and its
    /// `replace` drops what the lower sources put in.
    #[test]
    fn pack_tags_join_and_replace_the_game_own() {
        let root = std::env::temp_dir().join(format!("horizon-loot-tag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("data/minecraft/tags/item")).unwrap();
        fs::write(root.join("items.json"), "{}").unwrap();
        fs::write(
            root.join("data/minecraft/tags/item/food.json"),
            r#"{"values": ["minecraft:bread", "minecraft:cookie"]}"#,
        )
        .unwrap();
        let overlay = PackOverlay {
            files: &[(
                "tags/minecraft:item/food".to_owned(),
                vec![
                    br#"{"values": ["minecraft:kelp"]}"#.to_vec(),
                    br#"{"replace": true, "values": ["minecraft:apple"]}"#.to_vec(),
                ],
            )],
        };
        let data = LootData::load(&root, &overlay).unwrap();
        assert!(data.in_tag("item", "minecraft:food", "minecraft:apple"));
        assert!(!data.in_tag("item", "minecraft:food", "minecraft:bread"));
        assert!(!data.in_tag("item", "minecraft:food", "minecraft:kelp"));
        let _ = fs::remove_dir_all(&root);
    }
    /// `ToggleTooltips`: a loot table's toggles show the components an earlier
    /// display hid and hide the ones it shows; the item layer reads the
    /// `minecraft:tooltip_display` component back for its tooltip.
    #[test]
    fn toggle_tooltips_rewrites_the_hidden_components() {
        let root =
            std::env::temp_dir().join(format!("horizon-loot-tooltip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:stick",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:tooltip_display": {"hidden_components": ["minecraft:enchantments"]}}},
                {"type": "minecraft:toggle_tooltips", "toggles": {"minecraft:enchantments": true, "minecraft:lore": false}}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:stick": {}}"#),
            ("data/minecraft/loot_table/chests/tooltip.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/tooltip", 13, 27, None);
        let stack = filled.iter().flatten().next().expect("a stick");
        let display: Vec<_> = stack
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:tooltip_display")
            .collect();
        assert_eq!(display.len(), 1, "{:?}", stack.components);
        assert_eq!(
            display[0].1,
            serde_json::json!({"hidden_components": ["minecraft:lore"]})
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// `SetCustomDataFunction`: a loot table's compound merges into the
    /// `minecraft:custom_data` component an earlier function wrote, a nested
    /// compound key by key and a plain value replaced, the tag given as an
    /// object or as SNBT text; the item layer reads the component from `other`.
    #[test]
    fn set_custom_data_merges_into_the_component() {
        let root = std::env::temp_dir().join(format!("horizon-loot-data-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let table = r#"{"pools": [{"rolls": 1, "entries": [{"type": "minecraft:item", "name": "minecraft:stick",
            "modifier": [
                {"type": "minecraft:set_components", "components": {"minecraft:custom_data": {"a": {"b": 1}, "c": 1}}},
                {"type": "minecraft:set_custom_data", "tag": {"a": {"d": 2}, "c": 2}},
                {"type": "minecraft:set_custom_data", "tag": "{a:{e:3b},f:\"x\"}"}
            ]}]}]}"#;
        let files = [
            ("items.json", r#"{"minecraft:stick": {}}"#),
            ("data/minecraft/loot_table/chests/data.json", table),
        ];
        for (name, text) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let filled = data.fill("minecraft:chests/data", 17, 27, None);
        let stack = filled.iter().flatten().next().expect("a stick");
        let component: Vec<_> = stack
            .components
            .iter()
            .filter(|(k, _)| k == "minecraft:custom_data")
            .collect();
        assert_eq!(component.len(), 1, "{:?}", stack.components);
        assert_eq!(
            component[0].1,
            serde_json::json!({"a": {"b": 1, "d": 2, "e": 3}, "c": 2, "f": "x"})
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod native_kinds_tests {
    use super::*;

    fn table(name: &str, json: &str) -> LootData {
        let root = std::env::temp_dir().join(format!("loot-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("data/minecraft/loot_table");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("test.json"), json).unwrap();
        // LootData::load reads items.json too.
        std::fs::write(root.join("items.json"), "{}").unwrap();
        let data = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        data
    }

    #[test]
    fn fishing_roll_can_advance_a_persistent_xoroshiro_sequence() {
        let data = table(
            "fishing_sequence",
            r#"{"pools":[{"rolls":{"type":"minecraft:uniform","min":1,"max":5},"entries":[{"type":"minecraft:item","name":"minecraft:cod"}]}]}"#,
        );
        let mut sequence = horizon_core::random::XoroshiroRandom::from_state(123, 456);
        let mut expected = sequence.clone();
        for _ in 0..2 {
            let count = 1 + expected.next_int_bound(5).unwrap();
            assert_eq!(
                data.roll("minecraft:test", &mut sequence, 0.0, None, Some(true))
                    .len(),
                count as usize
            );
        }
        assert_eq!(sequence.next_long(), expected.next_long());
    }

    #[test]
    fn fishing_roll_splits_oversized_stacks() {
        let data = table(
            "fishing_split",
            r#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:cod","modifier":[{"type":"minecraft:set_count","count":130}]}]}]}"#,
        );
        let mut random = LegacyRandom::new(1);
        let counts: Vec<_> = data
            .roll("minecraft:test", &mut random, 0.0, None, Some(true))
            .iter()
            .map(|stack| stack.count)
            .collect();
        assert_eq!(counts, [64, 64, 2]);
    }

    #[test]
    fn fishing_treasure_requires_open_water() {
        // Vanilla fishing table shape: treasure entry gated by the
        // hook's in_open_water, fish ungated.
        let data = table(
            "fishing_open_water",
            r#"{"pools":[{"rolls":1,"entries":[
                {"type":"minecraft:item","name":"minecraft:name_tag","weight":1,
                 "condition":{"type":"minecraft:entity_properties","entity":"this",
                  "predicate":{"minecraft:type_specific/fishing_hook":{"in_open_water":true}}}},
                {"type":"minecraft:item","name":"minecraft:cod","weight":1}]}]}"#,
        );
        for seed in 0..40 {
            let mut random = LegacyRandom::new(seed);
            let items = data.roll("minecraft:test", &mut random, 0.0, None, Some(false));
            assert!(
                items.iter().all(|stack| stack.item == "minecraft:cod"),
                "closed water rolled treasure at seed {seed}: {items:?}"
            );
        }
        let mut saw_treasure = false;
        let mut random = LegacyRandom::new(7);
        for _ in 0..40 {
            let items = data.roll("minecraft:test", &mut random, 0.0, None, Some(true));
            saw_treasure |= items.iter().any(|stack| stack.item == "minecraft:name_tag");
        }
        assert!(saw_treasure, "open water never rolled treasure");
    }

    #[test]
    fn an_unknown_minecraft_function_is_skipped() {
        let data = table(
            "vanilla",
            r#"{"pools":[{"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:stone"}],
                "modifier":[{"type":"minecraft:future_function"},{"type":"minecraft:set_count","count":5}]}]}"#,
        );
        let mut random = horizon_core::random::LegacyRandom::new(42);
        let items = data.roll("minecraft:test", &mut random, 0.0, None, None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].count, 5);
    }
}

#[cfg(test)]
#[path = "recipe_result_tests.rs"]
mod recipe_result_tests;

#[cfg(test)]
mod location_check_biome_tests {
    use super::*;

    /// A table that drops one stone where `biomes` matches, read with a
    /// jungle biome tag of the game's own and `packs` over it.
    fn table(name: &str, biomes: &str, packs: &[(String, Vec<Vec<u8>>)]) -> LootData {
        let root = std::env::temp_dir().join(format!("loot-biomes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("data/minecraft/loot_table");
        fs::create_dir_all(&dir).unwrap();
        let json = format!(
            r#"{{"pools":[{{"rolls":1,"entries":[{{"type":"minecraft:item","name":"minecraft:stone",
                "condition":{{"type":"minecraft:location_check","predicate":{{"biomes":{biomes}}}}}}}]}}]}}"#
        );
        fs::write(dir.join("test.json"), json).unwrap();
        let tags = root.join("data/minecraft/tags/worldgen/biome");
        fs::create_dir_all(&tags).unwrap();
        fs::write(
            tags.join("is_jungle.json"),
            r#"{"values": ["minecraft:jungle", "minecraft:bamboo_jungle"]}"#,
        )
        .unwrap();
        fs::write(root.join("items.json"), "{}").unwrap();
        let data = LootData::load(&root, &PackOverlay { files: packs }).unwrap();
        let _ = fs::remove_dir_all(&root);
        data
    }

    fn drops(data: &LootData, biome: Option<&str>) -> bool {
        let location = LootBlockLocation {
            block: "minecraft:stone".into(),
            biome: biome.map(str::to_owned),
            ..LootBlockLocation::default()
        };
        let block = BlockLootContext {
            block: "minecraft:stone".into(),
            biome: biome.map(str::to_owned),
            locations: HashMap::from([([0, 0, 0], location)]),
            ..BlockLootContext::default()
        };
        !data
            .roll_block("minecraft:test", &mut LegacyRandom::new(1), &block)
            .is_empty()
    }

    /// `LocationPredicate.biomes` is a HolderSet: a `#tag` names the biomes
    /// of the tag, which used to fail everywhere.
    #[test]
    fn a_biome_tag_matches_its_biomes() {
        let data = table("tag", r##""#minecraft:is_jungle""##, &[]);
        assert!(drops(&data, Some("minecraft:jungle")));
        assert!(drops(&data, Some("minecraft:bamboo_jungle")));
        assert!(!drops(&data, Some("minecraft:desert")));
        // `LocationCheck.test`: no origin, no match.
        assert!(!drops(&data, None));
        // An unknown tag is empty.
        let data = table("unknown", r##""#minecraft:is_nothing""##, &[]);
        assert!(!drops(&data, Some("minecraft:jungle")));
    }

    /// A single id and a list of ids keep matching as before.
    #[test]
    fn an_id_and_a_list_of_ids_still_match() {
        let data = table("id", r#""minecraft:desert""#, &[]);
        assert!(drops(&data, Some("minecraft:desert")));
        assert!(!drops(&data, Some("minecraft:jungle")));
        let data = table(
            "list",
            r#"["minecraft:jungle", "minecraft:sparse_jungle"]"#,
            &[],
        );
        assert!(drops(&data, Some("minecraft:sparse_jungle")));
        assert!(!drops(&data, Some("minecraft:bamboo_jungle")));
    }

    /// The world's packs' biome tags join the game's own, as
    /// `TagLoader.loadTagsForExistingRegistries` binds them.
    #[test]
    fn a_pack_biome_tag_counts() {
        let packs = vec![
            (
                "tags/minecraft:worldgen/biome/is_jungle".to_owned(),
                vec![br#"{"values":["minecraft:plains"]}"#.to_vec()],
            ),
            (
                "tags/mypack:worldgen/biome/warm".to_owned(),
                vec![br##"{"values":["#minecraft:is_jungle","minecraft:desert"]}"##.to_vec()],
            ),
        ];
        let data = table("pack", r##""#minecraft:is_jungle""##, &packs);
        assert!(drops(&data, Some("minecraft:plains")));
        assert!(drops(&data, Some("minecraft:jungle")));
        let data = table("packown", r##""#mypack:warm""##, &packs);
        assert!(drops(&data, Some("minecraft:bamboo_jungle")));
        assert!(drops(&data, Some("minecraft:desert")));
        assert!(!drops(&data, Some("minecraft:savanna")));
    }
}

impl LootData {
    /// `EntityPredicate.matches`: the existing pure matcher shared by loot contexts.
    pub fn entity_matches(&self, p: &Value, e: Option<&LootEntity>) -> bool {
        let Some(e) = e else { return false };
        let Some(parts) = p.as_object() else {
            return true;
        };
        let data = self;
        parts.iter().all(|(key, v)| match key.as_str() {
            "minecraft:entity_type" => match v.as_str() {
                Some(s) => match s.strip_prefix('#') {
                    Some(tag) => data.in_tag("entity_type", tag, &e.kind),
                    None => s == e.kind,
                },
                None => v
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(&e.kind))),
            },
            "minecraft:flags" => v.as_object().into_iter().flatten().all(|(flag, want)| {
                let want = want.as_bool().unwrap_or(false);
                match flag.as_str() {
                    "is_on_fire" => e.on_fire == want,
                    // EntityFlagsPredicate: only living entities have an age.
                    "is_baby" => !e.living || e.baby == want,
                    "is_fall_flying" => !e.living || !want,
                    _ => !want,
                }
            }),
            "minecraft:equipment" => {
                e.living
                    && v.as_object().into_iter().flatten().all(|(slot, item)| {
                        e.item(slot)
                            .is_some_and(|stack| self.item_matches(item, stack))
                    })
            }
            "minecraft:components" => v.as_object().into_iter().flatten().all(|(c, want)| match c
                .as_str()
            {
                "minecraft:sheep/color" => e
                    .sheep
                    .as_ref()
                    .is_some_and(|(color, _)| want.as_str() == Some(color)),
                "minecraft:frog/variant" => {
                    e.frog_variant.is_some() && want.as_str() == e.frog_variant.as_deref()
                }
                "minecraft:chicken/variant" => {
                    e.chicken_variant.is_some() && want.as_str() == e.chicken_variant.as_deref()
                }
                _ => false,
            }),
            "minecraft:type_specific/sheep" => e
                .sheep
                .as_ref()
                .is_some_and(|(_, sheared)| v["sheared"].as_bool().is_none_or(|w| w == *sheared)),
            "minecraft:type_specific/cube_mob" => {
                e.cube_size.is_some_and(|size| int_bounds(&v["size"], size))
            }
            // RaiderPredicate: no raid is running here.
            "minecraft:type_specific/raider" => e.captain.is_some_and(|captain| {
                !v["has_raid"].as_bool().unwrap_or(false)
                    && captain == v["is_captain"].as_bool().unwrap_or(false)
            }),
            "minecraft:vehicle" => self.entity_matches(v, e.vehicle.as_deref()),
            _ => false,
        })
    }
    fn item_matches(&self, p: &Value, stack: &LootStack) -> bool {
        if !p["items"].is_null() && !self.item_in(&stack.item, &p["items"]) {
            return false;
        }
        if !int_bounds(&p["count"], stack.count) {
            return false;
        }
        if p["predicates"].get("minecraft:map_id").is_some() && !stack.map {
            return false;
        }
        if let Some(pattern) = p["predicates"].get("minecraft:custom_data") {
            let data = stack
                .components
                .iter()
                .rev()
                .find(|(id, _)| id == "minecraft:custom_data")
                .and_then(|(_, value)| nbt_predicate_tag(value));
            let data = match &data {
                Some(Tag::Compound(c)) => Some(c),
                _ => None,
            };
            if !custom_data_matches(pattern, data) {
                return false;
            }
        }
        // EnchantmentsPredicate: every entry must hold.
        if let Some(list) = p["predicates"]["minecraft:enchantments"].as_array() {
            let data = self;
            let ok = list.iter().all(|e| {
                let levels = &e["levels"];
                match &e["enchantments"] {
                    Value::Null => stack
                        .enchantments
                        .iter()
                        .any(|(_, l)| int_bounds(levels, *l)),
                    set => data.holder_set("enchantment", set).iter().any(|name| {
                        let level = item_level(stack, name);
                        level != 0 && int_bounds(levels, level)
                    }),
                }
            });
            if !ok {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod custom_data_predicate_tests {
    use super::*;

    const PATTERNS: [(&str, &str); 10] = [
        ("white", r#""{h:1b}""#),
        ("orange", r#""{h:1}""#),
        ("magenta", r#""{nested:{k:7}}""#),
        ("light_blue", r#""{entries:[{k:2b}]}""#),
        ("yellow", r#""{entries:[{k:2b},{k:1b}]}""#),
        ("lime", r#""{entries:[]}""#),
        ("pink", r#""{wide:9007199254740993L}""#),
        ("gray", r#""{wide:9007199254740992L}""#),
        ("light_gray", r#""{}""#),
        ("cyan", r#"{"h":1}"#),
    ];

    /// One pool per pattern: its wool, given `data` by `set_components`,
    /// doubled by `filtered` when the pattern matches. The wools doubled.
    fn doubled(data: Option<&str>) -> Vec<&'static str> {
        let set = data.map_or(String::new(), |d| {
            let d = serde_json::to_string(d).unwrap();
            format!(r#"{{"type":"minecraft:set_components","components":{{"minecraft:custom_data":{d}}}}},"#)
        });
        let pools: Vec<String> = PATTERNS
            .iter()
            .map(|(wool, pattern)| {
                format!(
                    r#"{{"rolls":1,"entries":[{{"type":"minecraft:item","name":"minecraft:{wool}_wool","modifier":[{set}{{"type":"minecraft:filtered","item_filter":{{"items":"minecraft:{wool}_wool","predicates":{{"minecraft:custom_data":{pattern}}}}},"on_pass":{{"type":"minecraft:set_count","count":2}}}}]}}]}}"#
                )
            })
            .collect();
        let root = std::env::temp_dir().join(format!(
            "loot-custom-data-{}-{}",
            std::process::id(),
            data.map_or(0, str::len)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("data/minecraft/loot_table");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("test.json"),
            format!(r#"{{"pools":[{}]}}"#, pools.join(",")),
        )
        .unwrap();
        std::fs::write(root.join("items.json"), "{}").unwrap();
        let loot = LootData::load(&root, &PackOverlay::NONE).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let drops = loot.roll("minecraft:test", &mut LegacyRandom::new(1), 0.0, None, None);
        assert_eq!(drops.len(), PATTERNS.len());
        PATTERNS
            .iter()
            .zip(&drops)
            .filter(|(_, stack)| stack.count == 2)
            .map(|((wool, _), _)| *wool)
            .collect()
    }

    /// What vanilla 26.3 doubles for the same tables (an entity table rolled
    /// by `loot give @s kill`, VanillaCommandExecOracle, #12196): a typed NBT
    /// subset (`NbtUtils.compareNbt`), lists matched element by element, no
    /// custom data read as `{}`, and a JSON pattern's whole numbers as bytes.
    #[test]
    fn filtered_matches_custom_data_as_vanilla() {
        let rich = r#"{h:1b,nested:{k:7,extra:9},entries:[{k:1b,extra:2b},{k:2b}],wide:9007199254740993L,spare:"keep"}"#;
        assert_eq!(
            doubled(Some(rich)),
            [
                "white",
                "magenta",
                "light_blue",
                "yellow",
                "pink",
                "light_gray",
                "cyan"
            ]
        );
        assert_eq!(doubled(Some("{h:2b}")), ["light_gray"]);
        assert_eq!(doubled(Some("{h:1}")), ["orange", "light_gray"]);
        assert_eq!(doubled(Some("{entries:[]}")), ["lime", "light_gray"]);
        assert_eq!(doubled(None), ["light_gray"]);
    }
}
