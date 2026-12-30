//! Vanilla player position storage (`players/data/<uuid>.dat`).

use crate::inventory::PlayerInventory;
use horizon_protocol::item::SavedNbtContext;
use horizon_protocol::item::Stack;
use horizon_world::{
    datafix::files::{read_dat, write_dat},
    food::FoodData,
    nbt::{JavaString, Tag},
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct SavedPlayer {
    pub(crate) position: [f64; 3],
    pub(crate) fall_distance: f64,
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) selected_slot: i16,
    pub(crate) inventory: PlayerInventory,
    pub(crate) health: f32,
    pub(crate) food: FoodData,
    pub(crate) fire_ticks: i32,
    pub(crate) air: i32,
    pub(crate) frozen_ticks: i32,
    pub(crate) experience_progress: f32,
    pub(crate) experience_level: i32,
    pub(crate) experience_total: i32,
    pub(crate) active_effects: Vec<SavedStatusEffect>,
    pub(crate) respawn_point: Option<RespawnPoint>,
    pub(crate) recipe_book_settings: [(bool, bool); 4],
    pub(crate) known_recipes: BTreeSet<String>,
    pub(crate) recipes_to_display: BTreeSet<String>,
    pub(crate) advancements_done: std::collections::HashMap<String, Vec<String>>,
    pub(crate) ender_items: Vec<Option<Stack>>,
    /// Vanilla entity tags (`Tags` string list).
    pub(crate) tags: Vec<String>,
    /// Vanilla `attributes` list: base overrides and modifiers set by
    /// `/attribute`, as (attribute, base) and
    /// (attribute, modifier id, amount, operation).
    pub(crate) attribute_bases: Vec<(String, f64)>,
    pub(crate) attribute_modifiers: Vec<(String, String, f64, String)>,
}

const RECIPE_BOOK_SETTING_KEYS: [(&str, &str); 4] = [
    ("isGuiOpen", "isFilteringCraftable"),
    ("isFurnaceGuiOpen", "isFurnaceFilteringCraftable"),
    (
        "isBlastingFurnaceGuiOpen",
        "isBlastingFurnaceFilteringCraftable",
    ),
    ("isSmokerGuiOpen", "isSmokerFilteringCraftable"),
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedStatusEffect {
    pub(crate) name: String,
    pub(crate) duration: i32,
    pub(crate) amplifier: i32,
    pub(crate) ambient: bool,
    pub(crate) show_particles: bool,
    pub(crate) show_icon: bool,
    pub(crate) hidden: Option<Box<SavedStatusEffect>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RespawnPoint {
    pub(crate) dimension: String,
    pub(crate) pos: [i32; 3],
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) forced: bool,
}

fn path(world: &Path, uuid: u128) -> PathBuf {
    world.join("players/data").join(format!(
        "{}.dat",
        horizon_protocol::crypto::uuid_string(uuid)
    ))
}

pub(crate) fn load(
    world: &Path,
    uuid: u128,
    item_nbt: &SavedNbtContext,
) -> Result<Option<SavedPlayer>, String> {
    let file = path(world, uuid);
    let backup = file.with_extension("dat_old");
    let root = match read_dat(&file) {
        Ok(Some(root)) => Some(root),
        Ok(None) => read_dat(&backup)
            .map_err(|error| format!("read backup player data {}: {error}", backup.display()))?,
        Err(primary) => match read_dat(&backup) {
            Ok(Some(root)) => Some(root),
            Ok(None) => {
                return Err(format!("read player data {}: {primary}", file.display()));
            }
            Err(backup_error) => {
                return Err(format!(
                    "read player data {}: {primary}; backup {}: {backup_error}",
                    file.display(),
                    backup.display()
                ));
            }
        },
    };
    let Some(mut root) = root else {
        return Ok(None);
    };
    // Match PlayerDataStorage.load: convert the complete player payload using
    // the vanilla DataFixer before reading fields or handing it to a session.
    // In particular this upgrades legacy item stacks in Inventory to the
    // 26.3 item-component format instead of merely stamping a newer version
    // onto old NBT when the player next disconnects.
    horizon_world::datafix::update_player(&mut root);
    if let Some(Tag::String(dimension)) = root.get("Dimension")
        && dimension.to_string_lossy() != "minecraft:overworld"
    {
        return Ok(None);
    }
    let Some(Tag::List(position)) = root.get("Pos") else {
        return Ok(None);
    };
    let [Tag::Double(x), Tag::Double(y), Tag::Double(z)] = position.as_slice() else {
        return Ok(None);
    };
    let position = [f64::from_bits(*x), f64::from_bits(*y), f64::from_bits(*z)];
    if position.iter().any(|value| !value.is_finite())
        || position[0].abs() > 30_000_000.0
        || position[1].abs() > 20_000_000.0
        || position[2].abs() > 30_000_000.0
    {
        return Ok(None);
    }
    let (yaw, pitch) = match root.get("Rotation") {
        Some(Tag::List(rotation)) => match rotation.as_slice() {
            [Tag::Float(yaw), Tag::Float(pitch)] => (f32::from_bits(*yaw), f32::from_bits(*pitch)),
            _ => (0.0, 0.0),
        },
        _ => (0.0, 0.0),
    };
    if !yaw.is_finite() || !pitch.is_finite() {
        return Ok(None);
    }
    let mut inventory = PlayerInventory::default();
    inventory.load_saved(&root, item_nbt)?;
    let (health, food) = match &root {
        Tag::Compound(fields) => {
            let mut food = FoodData::default();
            food.read_nbt(fields);
            let health = match root.get("Health") {
                Some(Tag::Float(value)) => f32::from_bits(*value),
                _ => 20.0,
            };
            (if health.is_finite() { health } else { 20.0 }, food)
        }
        _ => (20.0, FoodData::default()),
    };
    let experience_progress = match root.get("XpP") {
        Some(Tag::Float(value)) => f32::from_bits(*value),
        _ => 0.0,
    };
    let mut ender_items = vec![None; 27];
    if let Some(Tag::List(items)) = root.get("EnderItems") {
        for item in items {
            let slot = match item.get("Slot") {
                Some(Tag::Byte(slot)) => usize::try_from(*slot).ok(),
                Some(Tag::Int(slot)) => usize::try_from(*slot).ok(),
                _ => None,
            };
            if let Some(slot) = slot.filter(|slot| *slot < 27)
                && let Ok(stack) = item_nbt.read(item)
                && stack.count > 0
            {
                ender_items[slot] = Some(stack);
            }
        }
    }
    Ok(Some(SavedPlayer {
        position,
        fall_distance: load_fall_distance(&root),
        yaw,
        pitch,
        selected_slot: match root.get("SelectedItemSlot") {
            Some(Tag::Int(slot)) if (0..=8).contains(slot) => *slot as i16,
            _ => 0,
        },
        inventory,
        health,
        food,
        fire_ticks: root
            .get("Fire")
            .and_then(nbt_short)
            .map(i32::from)
            .unwrap_or(0),
        air: root
            .get("Air")
            .and_then(nbt_short)
            .map(i32::from)
            .unwrap_or(300),
        frozen_ticks: root
            .get("TicksFrozen")
            .and_then(nbt_int_opt)
            .unwrap_or(0)
            .clamp(0, 140),
        experience_progress: if experience_progress.is_finite() {
            experience_progress
        } else {
            0.0
        },
        experience_level: nbt_int(&root, "XpLevel"),
        experience_total: nbt_int(&root, "XpTotal"),
        active_effects: load_active_effects(&root),
        respawn_point: load_respawn_point(&root),
        recipe_book_settings: load_recipe_book_settings(&root),
        known_recipes: load_known_recipes(&root),
        recipes_to_display: load_recipe_list(&root, "toBeDisplayed"),
        advancements_done: load_advancements(&root),
        ender_items,
        attribute_bases: load_attribute_bases(&root),
        attribute_modifiers: load_attribute_modifiers(&root),
        tags: match root.get("Tags") {
            Some(Tag::List(entries)) => entries
                .iter()
                .filter_map(|entry| match entry {
                    Tag::String(name) => name.to_string().ok(),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
    }))
}

fn nbt_text(tag: Option<&Tag>) -> Option<String> {
    match tag {
        Some(Tag::String(value)) => value.to_string().ok(),
        _ => None,
    }
}

fn nbt_real(tag: Option<&Tag>) -> Option<f64> {
    let value = match tag {
        Some(Tag::Double(value)) => f64::from_bits(*value),
        Some(Tag::Float(value)) => f64::from(f32::from_bits(*value)),
        Some(Tag::Int(value)) => f64::from(*value),
        Some(Tag::Long(value)) => *value as f64,
        _ => return None,
    };
    value.is_finite().then_some(value)
}

fn load_attribute_bases(root: &Tag) -> Vec<(String, f64)> {
    match root.get("attributes") {
        Some(Tag::List(entries)) => entries
            .iter()
            .filter_map(|entry| Some((nbt_text(entry.get("id"))?, nbt_real(entry.get("base"))?)))
            .collect(),
        _ => Vec::new(),
    }
}

fn load_attribute_modifiers(root: &Tag) -> Vec<(String, String, f64, String)> {
    match root.get("attributes") {
        Some(Tag::List(entries)) => entries
            .iter()
            .flat_map(|entry| {
                let attribute = nbt_text(entry.get("id")).unwrap_or_default();
                match entry.get("modifiers") {
                    Some(Tag::List(modifiers)) => modifiers
                        .iter()
                        .filter_map(|modifier| {
                            Some((
                                attribute.clone(),
                                nbt_text(modifier.get("id"))?,
                                nbt_real(modifier.get("amount"))?,
                                nbt_text(modifier.get("operation"))
                                    .unwrap_or_else(|| "add_value".to_owned()),
                            ))
                        })
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn load_recipe_book_settings(root: &Tag) -> [(bool, bool); 4] {
    let Some(book) = root.get("recipeBook") else {
        return [(false, false); 4];
    };
    RECIPE_BOOK_SETTING_KEYS.map(|(open, filtering)| {
        let read = |key: &str| matches!(book.get(key), Some(Tag::Byte(value)) if *value != 0);
        (read(open), read(filtering))
    })
}

fn load_advancements(root: &Tag) -> std::collections::HashMap<String, Vec<String>> {
    let Some(Tag::Compound(entries)) = root.get("borizon_advancements") else {
        return Default::default();
    };
    entries
        .iter()
        .map(|(id, criteria)| {
            let criteria = match criteria {
                Tag::List(list) => list
                    .iter()
                    .filter_map(|entry| match entry {
                        Tag::String(name) => Some(name.to_string_lossy()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            (id.to_string_lossy(), criteria)
        })
        .collect()
}

fn load_known_recipes(root: &Tag) -> BTreeSet<String> {
    load_recipe_list(root, "recipes")
}

fn load_recipe_list(root: &Tag, name: &str) -> BTreeSet<String> {
    root.get("recipeBook")
        .and_then(|book| book.get(name))
        .and_then(|recipes| match recipes {
            Tag::List(list) => Some(list),
            _ => None,
        })
        .into_iter()
        .flatten()
        .filter_map(|entry| match entry {
            Tag::String(id) => Some(id.to_string_lossy()),
            _ => None,
        })
        .map(|id| {
            if id.contains(':') {
                id
            } else {
                format!("minecraft:{id}")
            }
        })
        .collect()
}

fn load_active_effects(root: &Tag) -> Vec<SavedStatusEffect> {
    root.get("active_effects")
        .and_then(|tag| match tag {
            Tag::List(effects) => Some(effects),
            _ => None,
        })
        .into_iter()
        .flatten()
        .filter_map(|tag| read_status_effect(tag, 0))
        .collect()
}

fn read_status_effect(tag: &Tag, depth: usize) -> Option<SavedStatusEffect> {
    if depth >= 32 {
        return None;
    }
    let Tag::String(name) = tag.get("id")? else {
        return None;
    };
    let name = name.to_string_lossy();
    if name.is_empty() {
        return None;
    }
    let show_particles = nbt_bool(tag, "show_particles").unwrap_or(true);
    Some(SavedStatusEffect {
        name,
        duration: nbt_int(tag, "duration"),
        amplifier: nbt_byte(tag, "amplifier").unwrap_or(0),
        ambient: nbt_bool(tag, "ambient").unwrap_or(false),
        show_particles,
        show_icon: nbt_bool(tag, "show_icon").unwrap_or(show_particles),
        hidden: tag
            .get("hidden_effect")
            .and_then(|hidden| read_status_effect_fields(hidden, depth + 1))
            .map(Box::new),
    })
}

fn read_status_effect_fields(tag: &Tag, depth: usize) -> Option<SavedStatusEffect> {
    if depth >= 32 || !matches!(tag, Tag::Compound(_)) {
        return None;
    }
    let show_particles = nbt_bool(tag, "show_particles").unwrap_or(true);
    Some(SavedStatusEffect {
        name: String::new(),
        duration: nbt_int(tag, "duration"),
        amplifier: nbt_byte(tag, "amplifier").unwrap_or(0),
        ambient: nbt_bool(tag, "ambient").unwrap_or(false),
        show_particles,
        show_icon: nbt_bool(tag, "show_icon").unwrap_or(show_particles),
        hidden: tag
            .get("hidden_effect")
            .and_then(|hidden| read_status_effect_fields(hidden, depth + 1))
            .map(Box::new),
    })
}

fn nbt_byte(root: &Tag, name: &str) -> Option<i32> {
    match root.get(name)? {
        Tag::Byte(value) => Some(i32::from(*value as u8)),
        Tag::Short(value) => Some(i32::from(*value as u8)),
        Tag::Int(value) => Some(i32::from(*value as u8)),
        Tag::Long(value) => Some(*value as u8 as i32),
        _ => None,
    }
}

fn nbt_bool(root: &Tag, name: &str) -> Option<bool> {
    nbt_byte(root, name).map(|value| value != 0)
}

fn load_respawn_point(root: &Tag) -> Option<RespawnPoint> {
    if let Some(respawn) = root.get("respawn")
        && let Some(Tag::IntArray(pos)) = respawn.get("pos")
        && pos.len() == 3
    {
        let dimension = match respawn.get("dimension") {
            Some(Tag::String(value)) => value.to_string_lossy(),
            _ => "minecraft:overworld".to_owned(),
        };
        let pos = [pos[0], pos[1], pos[2]];
        let yaw = nbt_float(respawn, "yaw").unwrap_or(0.0);
        let pitch = nbt_float(respawn, "pitch").unwrap_or(0.0);
        if pos[0].unsigned_abs() > 30_000_000
            || pos[1].unsigned_abs() > 20_000_000
            || pos[2].unsigned_abs() > 30_000_000
            || !yaw.is_finite()
            || !pitch.is_finite()
        {
            return None;
        }
        let forced = matches!(respawn.get("forced"), Some(Tag::Byte(value)) if *value != 0);
        return Some(RespawnPoint {
            dimension,
            pos,
            yaw,
            pitch,
            forced,
        });
    }

    let dimension = match root.get("SpawnDimension") {
        Some(Tag::String(value)) => value.to_string_lossy(),
        _ => return None,
    };
    let saved_int = |name| match root.get(name) {
        Some(Tag::Int(value)) => Some(*value),
        _ => None,
    };
    let pos = [
        saved_int("SpawnX")?,
        saved_int("SpawnY")?,
        saved_int("SpawnZ")?,
    ];
    if pos[0].unsigned_abs() > 30_000_000
        || pos[1].unsigned_abs() > 20_000_000
        || pos[2].unsigned_abs() > 30_000_000
    {
        return None;
    }
    let yaw = match root.get("SpawnAngle") {
        Some(Tag::Float(value)) => f32::from_bits(*value),
        _ => 0.0,
    };
    if !yaw.is_finite() {
        return None;
    }
    let forced = matches!(root.get("SpawnForced"), Some(Tag::Byte(value)) if *value != 0);
    Some(RespawnPoint {
        dimension,
        pos,
        yaw,
        pitch: 0.0,
        forced,
    })
}

fn nbt_float(root: &Tag, name: &str) -> Option<f32> {
    match root.get(name) {
        Some(Tag::Float(value)) => Some(f32::from_bits(*value)),
        _ => None,
    }
}

fn save_respawn_point(root: &mut Tag, point: &RespawnPoint) {
    let mut respawn = Tag::Compound(Default::default());
    let Tag::Compound(fields) = &mut respawn else {
        unreachable!();
    };
    fields.insert(
        "dimension".into(),
        Tag::String(point.dimension.as_str().into()),
    );
    fields.insert("pos".into(), Tag::IntArray(point.pos.to_vec()));
    fields.insert("yaw".into(), Tag::Float(point.yaw.to_bits()));
    fields.insert("pitch".into(), Tag::Float(point.pitch.to_bits()));
    if point.forced {
        fields.insert("forced".into(), Tag::Byte(1));
    }
    let Tag::Compound(fields) = root else {
        unreachable!("player data root was checked as a compound");
    };
    fields.insert("respawn".into(), respawn);
}

fn nbt_int(root: &Tag, name: &str) -> i32 {
    match root.get(name) {
        Some(Tag::Int(value)) => *value,
        _ => 0,
    }
}

fn nbt_int_opt(tag: &Tag) -> Option<i32> {
    match tag {
        Tag::Int(value) => Some(*value),
        _ => None,
    }
}

fn load_fall_distance(root: &Tag) -> f64 {
    root.get("fall_distance")
        .and_then(|tag| match tag {
            Tag::Double(value) => Some(f64::from_bits(*value)),
            _ => None,
        })
        .filter(|distance| distance.is_finite() && *distance >= 0.0)
        .unwrap_or(0.0)
}

fn nbt_short(tag: &Tag) -> Option<i16> {
    match tag {
        Tag::Short(value) => Some(*value),
        _ => None,
    }
}

pub(crate) fn save(
    world: &Path,
    uuid: u128,
    position: [f64; 3],
    fall_distance: f64,
    yaw: f32,
    pitch: f32,
    selected_slot: i16,
    inventory: &PlayerInventory,
    item_nbt: &SavedNbtContext,
    health: f32,
    food: FoodData,
    fire_ticks: i32,
    air: i32,
    frozen_ticks: i32,
    experience_progress: f32,
    experience_level: i32,
    experience_total: i32,
    active_effects: &[SavedStatusEffect],
    respawn_point: Option<&RespawnPoint>,
    recipe_book_settings: [(bool, bool); 4],
    known_recipes: &BTreeSet<String>,
    recipes_to_display: &BTreeSet<String>,
    advancements_done: &std::collections::HashMap<String, Vec<String>>,
    ender_items: &[Option<Stack>],
    tags: &[String],
    attribute_bases: &[(String, f64)],
    attribute_modifiers: &[(String, String, f64, String)],
) -> Result<(), String> {
    if position.iter().any(|value| !value.is_finite())
        || !fall_distance.is_finite()
        || fall_distance < 0.0
        || !yaw.is_finite()
        || !pitch.is_finite()
        || !health.is_finite()
        || !experience_progress.is_finite()
    {
        return Err("refusing to save non-finite player state".into());
    }
    let file = path(world, uuid);
    let backup = file.with_extension("dat_old");
    let existing = match read_dat(&file) {
        Ok(Some(root)) => Some(root),
        Ok(None) => read_dat(&backup)
            .map_err(|error| format!("read backup player data {}: {error}", backup.display()))?,
        Err(primary) => match read_dat(&backup) {
            Ok(root) => root,
            Err(backup_error) => {
                return Err(format!(
                    "read existing player data {}: {primary}; backup {}: {backup_error}",
                    file.display(),
                    backup.display()
                ));
            }
        },
    };
    let is_new_player = existing.is_none();
    let mut root = existing.unwrap_or_else(|| Tag::Compound(Default::default()));
    // PlayerDataStorage applies this before mutating/saving player state. Keep
    // older player files structurally upgraded before writing DataVersion 26.3.
    // A brand-new player has no saved data to upgrade: running the fixer on an
    // empty compound would read the missing DataVersion as a pre-1.13 save and
    // demand the legacy datafix tables for a player who never existed.
    if !is_new_player {
        horizon_world::datafix::update_player(&mut root);
    }
    if let Some(point) = respawn_point {
        save_respawn_point(&mut root, point);
    }
    let Tag::Compound(fields) = &mut root else {
        return Err(format!("player data {} is not a compound", file.display()));
    };
    fields.insert("Inventory".into(), inventory.save_nbt(item_nbt)?);
    {
        let mut items = Vec::new();
        for (slot, stack) in ender_items.iter().enumerate().take(27) {
            let Some(stack) = stack.as_ref().filter(|stack| stack.count > 0) else {
                continue;
            };
            let mut saved = item_nbt.write(stack).map_err(|error| error.to_string())?;
            if let Tag::Compound(fields) = &mut saved {
                fields.insert(JavaString::from("Slot"), Tag::Byte(slot as i8));
            }
            items.push(saved);
        }
        fields.insert("EnderItems".into(), Tag::List(items));
    }
    fields.insert("Health".into(), Tag::Float(health.to_bits()));
    if attribute_bases.is_empty() && attribute_modifiers.is_empty() {
        fields.remove(&JavaString::from("attributes"));
    } else {
        let mut attributes: Vec<String> = attribute_bases
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        for (name, _, _, _) in attribute_modifiers {
            if !attributes.contains(name) {
                attributes.push(name.clone());
            }
        }
        let entries = attributes
            .iter()
            .map(|attribute| {
                let mut entry = vec![("id", Tag::String(attribute.as_str().into()))];
                if let Some((_, base)) = attribute_bases.iter().find(|(name, _)| name == attribute)
                {
                    entry.push(("base", Tag::Double(base.to_bits())));
                }
                let modifiers: Vec<Tag> = attribute_modifiers
                    .iter()
                    .filter(|(name, _, _, _)| name == attribute)
                    .map(|(_, id, amount, operation)| {
                        Tag::compound([
                            ("id", Tag::String(id.as_str().into())),
                            ("amount", Tag::Double(amount.to_bits())),
                            ("operation", Tag::String(operation.as_str().into())),
                        ])
                    })
                    .collect();
                if !modifiers.is_empty() {
                    entry.push(("modifiers", Tag::List(modifiers)));
                }
                Tag::compound(entry)
            })
            .collect();
        fields.insert("attributes".into(), Tag::List(entries));
    }
    if tags.is_empty() {
        fields.remove(&JavaString::from("Tags"));
    } else {
        fields.insert(
            "Tags".into(),
            Tag::List(
                tags.iter()
                    .map(|tag| Tag::String(tag.as_str().into()))
                    .collect(),
            ),
        );
    }
    fields.insert(
        "Fire".into(),
        Tag::Short(fire_ticks.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16),
    );
    fields.insert(
        "Air".into(),
        Tag::Short(air.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16),
    );
    fields.insert("TicksFrozen".into(), Tag::Int(frozen_ticks.clamp(0, 140)));
    food.write_nbt(fields);
    fields.insert("XpP".into(), Tag::Float(experience_progress.to_bits()));
    fields.insert("XpLevel".into(), Tag::Int(experience_level));
    fields.insert("XpTotal".into(), Tag::Int(experience_total));
    let mut recipe_book = match fields.remove(&JavaString::from("recipeBook")) {
        Some(Tag::Compound(book)) => Tag::Compound(book),
        _ => Tag::compound([
            ("recipes", Tag::List(Vec::new())),
            ("toBeDisplayed", Tag::List(Vec::new())),
        ]),
    };
    if let Tag::Compound(book) = &mut recipe_book {
        for (index, (open_key, filtering_key)) in RECIPE_BOOK_SETTING_KEYS.iter().enumerate() {
            for (key, value) in [
                (*open_key, recipe_book_settings[index].0),
                (*filtering_key, recipe_book_settings[index].1),
            ] {
                if value {
                    book.insert(key.into(), Tag::Byte(1));
                } else {
                    book.remove(&JavaString::from(key));
                }
            }
        }
        book.entry("recipes".into())
            .and_modify(|tag| {
                *tag = Tag::List(
                    known_recipes
                        .iter()
                        .map(|id| Tag::String(id.as_str().into()))
                        .collect(),
                );
            })
            .or_insert_with(|| {
                Tag::List(
                    known_recipes
                        .iter()
                        .map(|id| Tag::String(id.as_str().into()))
                        .collect(),
                )
            });
        book.entry("toBeDisplayed".into())
            .and_modify(|tag| {
                *tag = Tag::List(
                    recipes_to_display
                        .iter()
                        .map(|id| Tag::String(id.as_str().into()))
                        .collect(),
                );
            })
            .or_insert_with(|| {
                Tag::List(
                    recipes_to_display
                        .iter()
                        .map(|id| Tag::String(id.as_str().into()))
                        .collect(),
                )
            });
    }
    fields.insert("recipeBook".into(), recipe_book);
    if advancements_done.is_empty() {
        fields.remove(&JavaString::from("borizon_advancements"));
    } else {
        fields.insert(
            "borizon_advancements".into(),
            Tag::Compound(
                advancements_done
                    .iter()
                    .map(|(id, criteria)| {
                        (
                            JavaString::from(id.as_str()),
                            Tag::List(
                                criteria
                                    .iter()
                                    .map(|name| Tag::String(name.as_str().into()))
                                    .collect(),
                            ),
                        )
                    })
                    .collect(),
            ),
        );
    }
    if active_effects.is_empty() {
        fields.remove(&JavaString::from("active_effects"));
    } else {
        fields.insert(
            "active_effects".into(),
            Tag::List(active_effects.iter().map(write_status_effect).collect()),
        );
    }
    fields.insert(
        "UUID".into(),
        Tag::IntArray(
            (0..4)
                .map(|index| (uuid >> (96 - index * 32)) as i32)
                .collect(),
        ),
    );
    fields.insert(
        "DataVersion".into(),
        Tag::Int(horizon_world::datafix::CURRENT),
    );
    fields.insert(
        "Pos".into(),
        Tag::List(
            position
                .into_iter()
                .map(|value| Tag::Double(value.to_bits()))
                .collect(),
        ),
    );
    fields.insert("fall_distance".into(), Tag::Double(fall_distance.to_bits()));
    fields.insert(
        "Rotation".into(),
        Tag::List(vec![Tag::Float(yaw.to_bits()), Tag::Float(pitch.to_bits())]),
    );
    fields.insert(
        "Dimension".into(),
        Tag::String("minecraft:overworld".into()),
    );
    fields.insert(
        "SelectedItemSlot".into(),
        Tag::Int(i32::from(selected_slot.clamp(0, 8))),
    );
    let temporary = file.with_extension("dat.tmp");
    write_dat(&temporary, &root).map_err(|error| {
        format!(
            "write temporary player data {}: {error}",
            temporary.display()
        )
    })?;
    File::open(&temporary)
        .and_then(|file| file.sync_all())
        .map_err(|error| {
            format!(
                "sync temporary player data {}: {error}",
                temporary.display()
            )
        })?;
    if backup.exists() {
        fs::remove_file(&backup)
            .map_err(|error| format!("remove old player backup {}: {error}", backup.display()))?;
    }
    if file.exists() {
        fs::rename(&file, &backup)
            .map_err(|error| format!("rotate player data {} to backup: {error}", file.display()))?;
    }
    if let Err(error) = fs::rename(&temporary, &file) {
        if !file.exists() && backup.exists() {
            let _ = fs::rename(&backup, &file);
        }
        return Err(format!("replace player data {}: {error}", file.display()));
    }
    if let Some(parent) = file.parent() {
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("sync player data directory {}: {error}", parent.display()))?;
    }
    Ok(())
}

fn write_status_effect(effect: &SavedStatusEffect) -> Tag {
    let mut fields = vec![
        ("id", Tag::String(effect.name.as_str().into())),
        (
            "amplifier",
            Tag::Byte(effect.amplifier.clamp(0, 255) as u8 as i8),
        ),
        ("duration", Tag::Int(effect.duration)),
        ("ambient", Tag::Byte(i8::from(effect.ambient))),
        ("show_particles", Tag::Byte(i8::from(effect.show_particles))),
        ("show_icon", Tag::Byte(i8::from(effect.show_icon))),
    ];
    if let Some(hidden) = &effect.hidden {
        fields.push(("hidden_effect", write_hidden_status_effect(hidden)));
    }
    Tag::compound(fields)
}

fn write_hidden_status_effect(effect: &SavedStatusEffect) -> Tag {
    let mut fields = vec![
        (
            "amplifier",
            Tag::Byte(effect.amplifier.clamp(0, 255) as u8 as i8),
        ),
        ("duration", Tag::Int(effect.duration)),
        ("ambient", Tag::Byte(i8::from(effect.ambient))),
        ("show_particles", Tag::Byte(i8::from(effect.show_particles))),
        ("show_icon", Tag::Byte(i8::from(effect.show_icon))),
    ];
    if let Some(hidden) = &effect.hidden {
        fields.push(("hidden_effect", write_hidden_status_effect(hidden)));
    }
    Tag::compound(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fall_distance_uses_vanilla_double_and_invalid_values_default_to_zero() {
        let mut root = Tag::Compound(Default::default());
        let set_distance = |root: &mut Tag, tag| {
            let Tag::Compound(fields) = root else {
                unreachable!();
            };
            fields.insert("fall_distance".into(), tag);
        };
        set_distance(&mut root, Tag::Double(4.75_f64.to_bits()));
        assert_eq!(load_fall_distance(&root), 4.75);

        set_distance(&mut root, Tag::Double(f64::NAN.to_bits()));
        assert_eq!(load_fall_distance(&root), 0.0);
        set_distance(&mut root, Tag::Double((-1.0_f64).to_bits()));
        assert_eq!(load_fall_distance(&root), 0.0);
        set_distance(&mut root, Tag::Float(4.0_f32.to_bits()));
        assert_eq!(load_fall_distance(&root), 0.0);
    }

    #[test]
    fn fall_distance_round_trips_through_playerdata_file() {
        let world = std::env::temp_dir().join(format!(
            "borizon-playerdata-fall-distance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(world.join("players/data")).unwrap();
        let uuid = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        write_dat(
            &path(&world, uuid),
            &Tag::compound([("DataVersion", Tag::Int(horizon_world::datafix::CURRENT))]),
        )
        .unwrap();
        let builtin = horizon_protocol::registry::Builtin::default();
        let dynamic = horizon_protocol::registry::Dynamic::default();
        let item_nbt = SavedNbtContext::new(&builtin, &dynamic);
        save(
            &world,
            uuid,
            [1.5, 68.0, -2.5],
            4.75,
            12.0,
            -3.0,
            0,
            &PlayerInventory::default(),
            &item_nbt,
            20.0,
            FoodData::default(),
            0,
            300,
            0,
            0.0,
            0,
            0,
            &[],
            None,
            [(false, false); 4],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &Default::default(),
            &[],
            &["marked".to_owned()],
            &[("minecraft:max_health".to_owned(), 30.0)],
            &[(
                "minecraft:movement_speed".to_owned(),
                "test:boost".to_owned(),
                0.5,
                "add_multiplied_total".to_owned(),
            )],
        )
        .unwrap();

        let saved = read_dat(&path(&world, uuid)).unwrap().unwrap();
        assert_eq!(load_fall_distance(&saved), 4.75);
        assert_eq!(
            saved.get("Tags"),
            Some(&Tag::List(vec![Tag::String("marked".into())]))
        );
        let restored = load(&world, uuid, &item_nbt).unwrap().unwrap();
        assert_eq!(restored.fall_distance, 4.75);
        assert_eq!(restored.tags, ["marked"]);
        assert_eq!(
            restored.attribute_bases,
            [("minecraft:max_health".to_owned(), 30.0)]
        );
        assert_eq!(
            restored.attribute_modifiers,
            [(
                "minecraft:movement_speed".to_owned(),
                "test:boost".to_owned(),
                0.5,
                "add_multiplied_total".to_owned()
            )]
        );
        fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn saving_a_brand_new_player_does_not_run_the_legacy_datafixer() {
        // Regression: save() used to run update_player on an empty compound
        // for a player with no file yet, which reads the missing DataVersion
        // as a pre-1.13 save and panics without the legacy datafix tables.
        let world = std::env::temp_dir().join(format!(
            "borizon-playerdata-new-player-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(world.join("players/data")).unwrap();
        let uuid = 0x1112_1314_1516_1718_191a_1b1c_1d1e_1f20;
        let builtin = horizon_protocol::registry::Builtin::default();
        let dynamic = horizon_protocol::registry::Dynamic::default();
        let item_nbt = SavedNbtContext::new(&builtin, &dynamic);
        save(
            &world,
            uuid,
            [0.5, 80.0, 0.5],
            0.0,
            0.0,
            0.0,
            0,
            &PlayerInventory::default(),
            &item_nbt,
            20.0,
            FoodData::default(),
            0,
            300,
            0,
            0.0,
            0,
            0,
            &[],
            None,
            [(false, false); 4],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &Default::default(),
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap();

        let saved = read_dat(&path(&world, uuid)).unwrap().unwrap();
        assert_eq!(saved.get("Tags"), None);
        assert_eq!(saved.get("attributes"), None);
        assert_eq!(
            saved.get("DataVersion"),
            Some(&Tag::Int(horizon_world::datafix::CURRENT))
        );
        assert!(load(&world, uuid, &item_nbt).unwrap().is_some());
        fs::remove_dir_all(world).unwrap();
    }

    #[test]
    fn loads_complete_saved_respawn_point() {
        let mut root = Tag::Compound(Default::default());
        let Tag::Compound(fields) = &mut root else {
            unreachable!();
        };
        fields.insert(
            "SpawnDimension".into(),
            Tag::String("minecraft:the_nether".into()),
        );
        fields.insert("SpawnX".into(), Tag::Int(12));
        fields.insert("SpawnY".into(), Tag::Int(64));
        fields.insert("SpawnZ".into(), Tag::Int(-8));
        fields.insert("SpawnAngle".into(), Tag::Float(90.0_f32.to_bits()));
        fields.insert("SpawnForced".into(), Tag::Byte(1));

        assert_eq!(
            load_respawn_point(&root),
            Some(RespawnPoint {
                dimension: "minecraft:the_nether".into(),
                pos: [12, 64, -8],
                yaw: 90.0,
                pitch: 0.0,
                forced: true,
            })
        );
    }

    #[test]
    fn datafixed_respawn_compound_loads_yaw_pitch_dimension_and_forced() {
        let mut respawn = Tag::Compound(Default::default());
        let Tag::Compound(fields) = &mut respawn else {
            unreachable!();
        };
        fields.insert(
            "dimension".into(),
            Tag::String("minecraft:the_nether".into()),
        );
        fields.insert("pos".into(), Tag::IntArray(vec![12, 64, -8]));
        fields.insert("yaw".into(), Tag::Float(90.0_f32.to_bits()));
        fields.insert("pitch".into(), Tag::Float(12.5_f32.to_bits()));
        fields.insert("forced".into(), Tag::Byte(1));
        let mut root = Tag::Compound(Default::default());
        let Tag::Compound(fields) = &mut root else {
            unreachable!();
        };
        fields.insert("respawn".into(), respawn);

        assert_eq!(
            load_respawn_point(&root),
            Some(RespawnPoint {
                dimension: "minecraft:the_nether".into(),
                pos: [12, 64, -8],
                yaw: 90.0,
                pitch: 12.5,
                forced: true,
            })
        );
    }

    #[test]
    fn legacy_respawn_fields_migrate_and_load_from_current_compound() {
        let mut root = Tag::Compound(Default::default());
        let Tag::Compound(fields) = &mut root else {
            unreachable!();
        };
        fields.insert("DataVersion".into(), Tag::Int(4313));
        fields.insert(
            "SpawnDimension".into(),
            Tag::String("minecraft:overworld".into()),
        );
        fields.insert("SpawnX".into(), Tag::Int(12));
        fields.insert("SpawnY".into(), Tag::Int(64));
        fields.insert("SpawnZ".into(), Tag::Int(-8));
        fields.insert("SpawnAngle".into(), Tag::Float(37.0_f32.to_bits()));
        fields.insert("SpawnForced".into(), Tag::Byte(1));

        horizon_world::datafix::update_player(&mut root);

        assert!(root.get("respawn").is_some());
        assert_eq!(
            load_respawn_point(&root),
            Some(RespawnPoint {
                dimension: "minecraft:overworld".into(),
                pos: [12, 64, -8],
                yaw: 37.0,
                pitch: 0.0,
                forced: true,
            })
        );
    }

    #[test]
    fn saving_respawn_point_round_trips_complete_configuration() {
        let point = RespawnPoint {
            dimension: "minecraft:overworld".into(),
            pos: [12, 64, -8],
            yaw: 37.0,
            pitch: -6.5,
            forced: true,
        };
        let mut root = Tag::Compound(Default::default());

        save_respawn_point(&mut root, &point);

        assert_eq!(load_respawn_point(&root), Some(point));
    }

    #[test]
    fn rejects_incomplete_or_out_of_bounds_respawn_data() {
        let mut root = Tag::Compound(Default::default());
        {
            let Tag::Compound(fields) = &mut root else {
                unreachable!();
            };
            fields.insert(
                "SpawnDimension".into(),
                Tag::String("minecraft:overworld".into()),
            );
            fields.insert("SpawnX".into(), Tag::Int(30_000_001));
            fields.insert("SpawnY".into(), Tag::Int(64));
        }
        assert_eq!(load_respawn_point(&root), None);
        let Tag::Compound(fields) = &mut root else {
            unreachable!();
        };
        fields.insert("SpawnX".into(), Tag::Int(0));
        assert_eq!(load_respawn_point(&root), None);
    }
}
