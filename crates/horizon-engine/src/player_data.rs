//! Vanilla player position storage (`players/data/<uuid>.dat`).

use crate::inventory::PlayerInventory;
use horizon_protocol::item::SavedNbtContext;
use horizon_world::{
    datafix::files::{read_dat, write_dat},
    food::FoodData,
    nbt::Tag,
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct SavedPlayer {
    pub(crate) position: [f64; 3],
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) selected_slot: i16,
    pub(crate) inventory: PlayerInventory,
    pub(crate) health: f32,
    pub(crate) food: FoodData,
    pub(crate) experience_progress: f32,
    pub(crate) experience_level: i32,
    pub(crate) experience_total: i32,
    /// Individual respawn point: position + dimension key. None means world spawn.
    pub(crate) spawn_point: Option<([i32; 3], String)>,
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
    Ok(Some(SavedPlayer {
        position,
        yaw,
        pitch,
        selected_slot: match root.get("SelectedItemSlot") {
            Some(Tag::Int(slot)) if (0..=8).contains(slot) => *slot as i16,
            _ => 0,
        },
        inventory,
        health,
        food,
        experience_progress: if experience_progress.is_finite() {
            experience_progress
        } else {
            0.0
        },
        experience_level: nbt_int(&root, "XpLevel"),
        experience_total: nbt_int(&root, "XpTotal"),
        spawn_point: read_spawn_point(&root),
    }))
}

fn nbt_int(root: &Tag, name: &str) -> i32 {
    match root.get(name) {
        Some(Tag::Int(value)) => *value,
        _ => 0,
    }
}

/// Read SpawnX/SpawnY/SpawnZ/SpawnDimension from vanilla playerdata.
/// Returns None when any required field is absent or out of range.
fn read_spawn_point(root: &Tag) -> Option<([i32; 3], String)> {
    let x = match root.get("SpawnX") {
        Some(Tag::Int(v)) => *v,
        _ => return None,
    };
    let y = match root.get("SpawnY") {
        Some(Tag::Int(v)) => *v,
        _ => return None,
    };
    let z = match root.get("SpawnZ") {
        Some(Tag::Int(v)) => *v,
        _ => return None,
    };
    let dimension = match root.get("SpawnDimension") {
        Some(Tag::String(s)) => s.to_string_lossy(),
        _ => "minecraft:overworld".to_owned(),
    };
    Some(([x, y, z], dimension))
}

pub(crate) fn save(
    world: &Path,
    uuid: u128,
    position: [f64; 3],
    yaw: f32,
    pitch: f32,
    selected_slot: i16,
    inventory: &PlayerInventory,
    item_nbt: &SavedNbtContext,
    health: f32,
    food: FoodData,
    experience_progress: f32,
    experience_level: i32,
    experience_total: i32,
    spawn_point: Option<([i32; 3], String)>,
) -> Result<(), String> {
    if position.iter().any(|value| !value.is_finite())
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
    let mut root = existing.unwrap_or_else(|| Tag::Compound(Default::default()));
    // PlayerDataStorage applies this before mutating/saving player state. Keep
    // older player files structurally upgraded before writing DataVersion 26.3.
    horizon_world::datafix::update_player(&mut root);
    let Tag::Compound(fields) = &mut root else {
        return Err(format!("player data {} is not a compound", file.display()));
    };
    fields.insert("Inventory".into(), inventory.save_nbt(item_nbt)?);
    fields.insert("Health".into(), Tag::Float(health.to_bits()));
    food.write_nbt(fields);
    fields.insert("XpP".into(), Tag::Float(experience_progress.to_bits()));
    fields.insert("XpLevel".into(), Tag::Int(experience_level));
    fields.insert("XpTotal".into(), Tag::Int(experience_total));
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
    fields.insert(
        "Rotation".into(),
        Tag::List(vec![Tag::Float(yaw.to_bits()), Tag::Float(pitch.to_bits())]),
    );
    fields.insert(
        "Dimension".into(),
        Tag::String("minecraft:overworld".into()),
    );
    // Individual respawn point (bed / anchor).
    if let Some(([sx, sy, sz], dimension)) = spawn_point {
        fields.insert("SpawnX".into(), Tag::Int(sx));
        fields.insert("SpawnY".into(), Tag::Int(sy));
        fields.insert("SpawnZ".into(), Tag::Int(sz));
        fields.insert(
            "SpawnDimension".into(),
            Tag::String(dimension.as_str().into()),
        );
        fields.insert("SpawnForced".into(), Tag::Byte(0));
    } else {
        // Clear any previous spawn point so the world spawn is used.
        fields.remove(&horizon_world::nbt::JavaString::from("SpawnX"));
        fields.remove(&horizon_world::nbt::JavaString::from("SpawnY"));
        fields.remove(&horizon_world::nbt::JavaString::from("SpawnZ"));
    }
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
