//! Vanilla 26.3 NBT for the entity kinds currently simulated by PLAY.
//!
//! Entity-region ownership is in `horizon-world`; this module only translates
//! the modeled item/orb state to and from vanilla entity compounds. Other entity
//! kinds remain opaque compounds owned by the PLAY world.

use crate::{
    experience_orb::ExperienceOrb, frame_entity::ItemFrameEntity, item_entity::DroppedItem,
    mob_entity::MobEntity, painting_entity::PaintingEntity, projectile_entity::ProjectileEntity,
};
use horizon_protocol::item::SavedNbtContext;
use horizon_world::nbt::Tag;

pub(crate) enum RestoredEntity {
    Item {
        uuid: u128,
        stack: horizon_protocol::item::Stack,
        position: [f64; 3],
        velocity: [f64; 3],
        age: i32,
        pickup_delay: i64,
        on_ground: bool,
    },
    ExperienceOrb {
        uuid: u128,
        position: [f64; 3],
        velocity: [f64; 3],
        value: i32,
        count: u32,
        age: i32,
        on_ground: bool,
    },
    /// An item frame or glow item frame (`ItemFrame`).
    Frame {
        uuid: u128,
        pos: [i32; 3],
        facing: u8,
        glow: bool,
        item: Option<horizon_protocol::item::Stack>,
        rotation: i8,
        drop_chance: f32,
        fixed: bool,
        invisible: bool,
        custom_name: Option<String>,
    },
    /// A painting (`Painting`): 2D facing and variant id; the size
    /// is resolved from the variant registry by the caller.
    Painting {
        uuid: u128,
        pos: [i32; 3],
        facing: u8,
        variant: Option<String>,
        custom_name: Option<String>,
    },
    /// A simulated projectile (`AbstractArrow` / thrown / hurting
    /// families the PLAY tick models). Bobbers, fangs, fireworks and
    /// thrown potions are not restored: their live state (hooked
    /// entity, warmup, flight life, potion contents) is not carried
    /// by the projectile model, so a saved one stays opaque.
    Projectile {
        kind: String,
        uuid: u128,
        position: [f64; 3],
        velocity: [f64; 3],
        yaw: f32,
        pitch: f32,
        damage: f32,
        in_ground: bool,
        pickup_allowed: bool,
        age_ticks: u64,
        owner_uuid: Option<u128>,
        item: Option<horizon_protocol::item::Stack>,
        dealt_damage: bool,
    },
    /// A living kind with a definition in `mob_entity`; every other living
    /// kind stays an opaque preserved compound until its slice lands.
    Mob {
        kind: String,
        uuid: u128,
        position: [f64; 3],
        velocity: [f64; 3],
        yaw: f32,
        pitch: f32,
        health: f32,
        max_health: f32,
        on_ground: bool,
        persistent: bool,
        player_created: bool,
        sheared: bool,
        owner: Option<String>,
        sitting: bool,
        wool_color: u8,
        rabbit_variant: u8,
        panda_main_gene: u8,
        panda_hidden_gene: u8,
        llama_variant: u8,
        llama_strength: u8,
        sulfur_content: Option<String>,
        custom_name: Option<String>,
        villager_profession: Option<String>,
        villager_type: Option<String>,
        villager_level: u8,
        villager_xp: i32,
        trade_uses: Vec<i32>,
        trade_demand: Vec<i32>,
        attribute_bases: Vec<(String, f64)>,
        attribute_modifiers: Vec<(String, String, f64, String)>,
        gossips: Vec<(String, [i32; 5])>,
        villager_inventory: Vec<(String, i32)>,
        villager_food_level: i32,
        saddled: bool,
        has_chest: bool,
        chest_items: Vec<Option<horizon_protocol::item::Stack>>,
        body_armor: Option<String>,
        /// Fox `Trusted` UUIDs, slot-folded (`addTrustedEntity`).
        trusted: [Option<u128>; 2],
        fox_variant: u8,
        /// Wither `Invul` charge ticks remaining.
        wither_invuln_ticks: i32,
        /// Vanilla entity tags (`Tags` string list).
        tags: Vec<String>,
        /// `AgeableMob.age`: negative while a baby, counting up to 0.
        age: i32,
        /// `IsBaby` for the never-growing baby kinds (zombie family,
        /// piglin, zoglin), which have no `Age`.
        is_baby: bool,
        /// `SkeletonHorse` trap state (`SkeletonTrap` /
        /// `SkeletonTrapTime`) and `AbstractHorse` `Tame`.
        skeleton_trap: bool,
        skeleton_trap_time: i32,
        tamed: bool,
    },
}

fn number(tag: Option<&Tag>) -> Option<i64> {
    match tag? {
        Tag::Byte(value) => Some(i64::from(*value)),
        Tag::Short(value) => Some(i64::from(*value)),
        Tag::Int(value) => Some(i64::from(*value)),
        Tag::Long(value) => Some(*value),
        Tag::Float(value) => Some(f32::from_bits(*value).floor() as i64),
        Tag::Double(value) => Some(f64::from_bits(*value).floor() as i64),
        _ => None,
    }
}

fn text(tag: Option<&Tag>) -> Option<String> {
    match tag? {
        Tag::String(value) => Some(value.to_string_lossy()),
        _ => None,
    }
}

fn real_number(tag: Option<&Tag>) -> Option<f64> {
    match tag? {
        Tag::Byte(value) => Some(f64::from(*value)),
        Tag::Short(value) => Some(f64::from(*value)),
        Tag::Int(value) => Some(f64::from(*value)),
        Tag::Long(value) => Some(*value as f64),
        Tag::Float(value) => Some(f64::from(f32::from_bits(*value))),
        Tag::Double(value) => Some(f64::from_bits(*value)),
        _ => None,
    }
}

fn doubles(tag: Option<&Tag>) -> Option<[f64; 3]> {
    let Tag::List(values) = tag? else {
        return None;
    };
    let [Tag::Double(x), Tag::Double(y), Tag::Double(z)] = values.as_slice() else {
        return None;
    };
    let values = [f64::from_bits(*x), f64::from_bits(*y), f64::from_bits(*z)];
    values
        .iter()
        .all(|value| value.is_finite())
        .then_some(values)
}

pub(crate) fn uuid_from_tag(tag: Option<&Tag>) -> Option<u128> {
    let Tag::IntArray(values) = tag? else {
        return None;
    };
    let [a, b, c, d] = values.as_slice() else {
        return None;
    };
    Some(u128::from_be_bytes([
        (*a as u32 >> 24) as u8,
        (*a as u32 >> 16) as u8,
        (*a as u32 >> 8) as u8,
        *a as u8,
        (*b as u32 >> 24) as u8,
        (*b as u32 >> 16) as u8,
        (*b as u32 >> 8) as u8,
        *b as u8,
        (*c as u32 >> 24) as u8,
        (*c as u32 >> 16) as u8,
        (*c as u32 >> 8) as u8,
        *c as u8,
        (*d as u32 >> 24) as u8,
        (*d as u32 >> 16) as u8,
        (*d as u32 >> 8) as u8,
        *d as u8,
    ]))
}

fn uuid_tag(uuid: u128) -> Tag {
    let bytes = uuid.to_be_bytes();
    Tag::IntArray(
        bytes
            .chunks_exact(4)
            .map(|part| i32::from_be_bytes(part.try_into().expect("UUID word is four bytes")))
            .collect(),
    )
}

fn tag_string(tag: Option<&Tag>) -> Option<String> {
    match tag? {
        Tag::String(value) => value.to_string().ok(),
        _ => None,
    }
}

fn put(tag: &mut Tag, key: &str, value: Tag) {
    if let Tag::Compound(fields) = tag {
        fields.insert(key.into(), value);
    }
}

fn base_tag(
    kind: &str,
    uuid: u128,
    position: [f64; 3],
    velocity: [f64; 3],
    on_ground: bool,
    raw: Option<&Tag>,
) -> Tag {
    let mut tag = raw
        .filter(|tag| matches!(tag, Tag::Compound(_)))
        .cloned()
        .unwrap_or_else(|| Tag::Compound(Default::default()));
    for (key, value) in [
        ("id", Tag::String(kind.into())),
        ("UUID", uuid_tag(uuid)),
        (
            "Pos",
            Tag::List(
                position
                    .into_iter()
                    .map(|v| Tag::Double(v.to_bits()))
                    .collect(),
            ),
        ),
        (
            "Motion",
            Tag::List(
                velocity
                    .into_iter()
                    .map(|v| Tag::Double(v.to_bits()))
                    .collect(),
            ),
        ),
        ("OnGround", Tag::Byte(i8::from(on_ground))),
    ] {
        put(&mut tag, key, value);
    }
    if let Tag::Compound(fields) = &mut tag {
        for (key, value) in [
            (
                "Rotation",
                Tag::List(vec![
                    Tag::Float(0.0f32.to_bits()),
                    Tag::Float(0.0f32.to_bits()),
                ]),
            ),
            ("fall_distance", Tag::Double(0.0f64.to_bits())),
            ("Fire", Tag::Short(0)),
            ("Air", Tag::Short(300)),
            ("Invulnerable", Tag::Byte(0)),
            ("PortalCooldown", Tag::Int(0)),
            ("Health", Tag::Short(5)),
        ] {
            fields.entry(key.into()).or_insert(value);
        }
    }
    tag
}

fn float_value(tag: Option<&Tag>) -> Option<f32> {
    match tag? {
        Tag::Float(value) => Some(f32::from_bits(*value)),
        Tag::Double(value) => Some(f64::from_bits(*value) as f32),
        other => number(Some(other)).map(|value| value as f32),
    }
    .filter(|value| value.is_finite())
}

fn rotation(tag: Option<&Tag>) -> (f32, f32) {
    let Some(Tag::List(values)) = tag else {
        return (0.0, 0.0);
    };
    let [yaw, pitch] = values.as_slice() else {
        return (0.0, 0.0);
    };
    (
        float_value(Some(yaw)).unwrap_or(0.0),
        float_value(Some(pitch)).unwrap_or(0.0),
    )
}

/// Saved `attributes` list: `[{id: "minecraft:max_health", base: 20.0}]`.
/// Modifiers are preserved opaquely in the raw compound; only the base is
/// read, matching what the owner currently models.
fn saved_max_health(tag: &Tag) -> Option<f32> {
    let Tag::List(entries) = tag.get("attributes")? else {
        return None;
    };
    entries.iter().find_map(|entry| {
        (tag_string(entry.get("id")).as_deref() == Some("minecraft:max_health"))
            .then(|| float_value(entry.get("base")))
            .flatten()
    })
}

pub(crate) fn decode(tag: &Tag, nbt: &SavedNbtContext) -> Option<RestoredEntity> {
    let kind = tag_string(tag.get("id"))?;
    let uuid = uuid_from_tag(tag.get("UUID"))?;
    let position = doubles(tag.get("Pos"))?;
    let velocity = doubles(tag.get("Motion")).unwrap_or([0.0; 3]);
    let on_ground = number(tag.get("OnGround")).is_some_and(|value| value != 0);
    match kind.as_str() {
        "minecraft:item" => {
            let stack = nbt.read(tag.get("Item")?).ok()?;
            if stack.count <= 0 {
                return None;
            }
            let age = number(tag.get("Age"))
                .unwrap_or(0)
                .clamp(i16::MIN as i64, i16::MAX as i64) as i32;
            let pickup = number(tag.get("PickupDelay")).unwrap_or(0) as i16;
            let pickup_delay = if pickup == i16::MAX {
                i64::from(u32::MAX)
            } else {
                i64::from(pickup)
            };
            Some(RestoredEntity::Item {
                uuid,
                stack,
                position,
                velocity,
                age,
                pickup_delay,
                on_ground,
            })
        }
        "minecraft:experience_orb" => Some(RestoredEntity::ExperienceOrb {
            uuid,
            position,
            velocity,
            value: number(tag.get("Value")).unwrap_or(0) as i16 as i32,
            count: number(tag.get("Count"))
                .unwrap_or(1)
                .clamp(1, i32::MAX as i64) as u32,
            age: number(tag.get("Age"))
                .unwrap_or(0)
                .clamp(0, i16::MAX as i64) as i32,
            on_ground,
        }),
        "minecraft:item_frame" | "minecraft:glow_item_frame" => {
            // BlockAttachedEntity.readAdditionalSaveData: `block_pos` when
            // saved and closer than 16 blocks to the block holding `Pos`;
            // else (a summoned one has none) the frame sits at that block.
            let here = position.map(|v| v.floor() as i32);
            let stored = match tag.get("block_pos") {
                Some(Tag::IntArray(values)) if values.len() == 3 => {
                    Some([values[0], values[1], values[2]])
                }
                _ => None,
            };
            let pos = stored
                .filter(|stored| {
                    (0..3)
                        .map(|i| (f64::from(stored[i]) - f64::from(here[i])).powi(2))
                        .sum::<f64>()
                        < 256.0
                })
                .unwrap_or(here);
            // Direction.from3DDataValue wraps as abs(byte % 6); an absent
            // Facing defaults to DOWN.
            let facing = (number(tag.get("Facing")).unwrap_or(0) as i8 % 6).unsigned_abs();
            Some(RestoredEntity::Frame {
                uuid,
                pos,
                facing,
                glow: kind == "minecraft:glow_item_frame",
                item: tag
                    .get("Item")
                    .and_then(|item| nbt.read(item).ok())
                    .filter(|stack| stack.count > 0)
                    .map(|stack| horizon_protocol::item::Stack { count: 1, ..stack }),
                // getByteOr narrows before setRotation's remainder.
                rotation: (number(tag.get("ItemRotation")).unwrap_or(0) as i8) % 8,
                drop_chance: float_value(tag.get("ItemDropChance")).unwrap_or(1.0),
                fixed: number(tag.get("Fixed")).is_some_and(|value| value != 0),
                invisible: number(tag.get("Invisible")).is_some_and(|value| value != 0),
                custom_name: match tag.get("CustomName") {
                    Some(Tag::String(name)) => {
                        let text = name.to_string_lossy();
                        // Saved as a JSON component or plain text.
                        serde_json::from_str::<serde_json::Value>(&text)
                            .ok()
                            .and_then(|value| value["text"].as_str().map(str::to_owned))
                            .or(Some(text))
                    }
                    _ => None,
                },
            })
        }
        "minecraft:painting" => {
            // Same attached-block rule as the frame; `facing` is a
            // 2D direction wrapping as abs(byte % 4).
            let here = position.map(|v| v.floor() as i32);
            let stored = match tag.get("block_pos") {
                Some(Tag::IntArray(values)) if values.len() == 3 => {
                    Some([values[0], values[1], values[2]])
                }
                _ => None,
            };
            let pos = stored
                .filter(|stored| {
                    (0..3)
                        .map(|i| (f64::from(stored[i]) - f64::from(here[i])).powi(2))
                        .sum::<f64>()
                        < 256.0
                })
                .unwrap_or(here);
            Some(RestoredEntity::Painting {
                uuid,
                pos,
                facing: (number(tag.get("facing")).unwrap_or(0) as i8 % 4).unsigned_abs(),
                variant: text(tag.get("variant")),
                custom_name: match tag.get("CustomName") {
                    Some(Tag::String(name)) => {
                        let text = name.to_string_lossy();
                        serde_json::from_str::<serde_json::Value>(&text)
                            .ok()
                            .and_then(|value| value["text"].as_str().map(str::to_owned))
                            .or(Some(text))
                    }
                    _ => None,
                },
            })
        }
        "minecraft:arrow"
        | "minecraft:spectral_arrow"
        | "minecraft:trident"
        | "minecraft:snowball"
        | "minecraft:egg"
        | "minecraft:ender_pearl"
        | "minecraft:experience_bottle"
        | "minecraft:wind_charge"
        | "minecraft:small_fireball"
        | "minecraft:fireball"
        | "minecraft:wither_skull"
        | "minecraft:dragon_fireball"
        | "minecraft:shulker_bullet"
        | "minecraft:llama_spit" => {
            let (yaw, pitch) = rotation(tag.get("Rotation"));
            Some(RestoredEntity::Projectile {
                kind: kind.clone(),
                uuid,
                position,
                velocity,
                yaw,
                pitch,
                // `AbstractArrow.damage`; absent on thrown kinds,
                // whose hit damage the tick tables own. A vanilla
                // arrow's base damage (2.0) is not the live model's
                // flat hit damage, so a restored vanilla arrow hits
                // softer than a freshly shot one.
                damage: float_value(tag.get("damage")).unwrap_or(0.0),
                in_ground: number(tag.get("inGround")).is_some_and(|value| value != 0),
                // Pickup byte: 1 ALLOWED; 0 DISALLOWED and 2
                // CREATIVE_ONLY both read as not pickup-allowed.
                pickup_allowed: number(tag.get("pickup")).is_none_or(|value| value == 1),
                age_ticks: number(tag.get("life"))
                    .map(|value| value.clamp(0, i64::from(i16::MAX)) as u64)
                    .unwrap_or(0),
                owner_uuid: uuid_from_tag(tag.get("Owner")),
                item: tag
                    .get("item")
                    .and_then(|item| nbt.read(item).ok())
                    .filter(|stack| stack.count > 0),
                dealt_damage: number(tag.get("dealtDamage")).is_some_and(|value| value != 0),
            })
        }
        _ => {
            let definition = crate::mob_entity::definition(&kind)?;
            let (yaw, pitch) = rotation(tag.get("Rotation"));
            let max_health = saved_max_health(tag)
                .filter(|value| *value > 0.0)
                .unwrap_or(definition.max_health);
            let health = float_value(tag.get("Health"))
                .unwrap_or(max_health)
                .clamp(0.0, max_health);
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
                persistent: number(tag.get("PersistenceRequired")).is_some_and(|value| value != 0),
                skeleton_trap: number(tag.get("SkeletonTrap")).is_some_and(|value| value != 0),
                skeleton_trap_time: number(tag.get("SkeletonTrapTime"))
                    .map(|value| value.clamp(0, i64::from(i32::MAX)) as i32)
                    .unwrap_or(0),
                tamed: number(tag.get("Tame")).is_some_and(|value| value != 0),
                player_created: number(tag.get("PlayerCreated")).is_some_and(|value| value != 0),
                sheared: number(tag.get("Sheared")).is_some_and(|value| value != 0),
                owner: match tag.get("OwnerName") {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                sitting: number(tag.get("Sitting")).is_some_and(|value| value != 0),
                wool_color: number(tag.get("Color"))
                    .map(|value| value.clamp(0, 15) as u8)
                    .unwrap_or(0),
                rabbit_variant: number(tag.get("RabbitType"))
                    .map(|value| value.clamp(0, 255) as u8)
                    .unwrap_or(0),
                panda_main_gene: match tag.get("MainGene") {
                    Some(Tag::String(name)) => name
                        .to_string()
                        .map(|name| crate::mob_entity::panda_gene_from_name(&name))
                        .unwrap_or(0),
                    _ => 0,
                },
                panda_hidden_gene: match tag.get("HiddenGene") {
                    Some(Tag::String(name)) => name
                        .to_string()
                        .map(|name| crate::mob_entity::panda_gene_from_name(&name))
                        .unwrap_or(0),
                    _ => 0,
                },
                llama_variant: number(tag.get("Variant"))
                    .map(|value| value.clamp(0, 3) as u8)
                    .unwrap_or(0),
                llama_strength: number(tag.get("Strength"))
                    .map(|value| value.clamp(1, 5) as u8)
                    .unwrap_or(1),
                sulfur_content: match tag
                    .get("absorbedBlockItemStack")
                    .and_then(|stack| stack.get("id"))
                {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                custom_name: match tag.get("CustomName") {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                villager_profession: match tag
                    .get("VillagerData")
                    .and_then(|data| data.get("profession"))
                {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                villager_type: match tag.get("VillagerData").and_then(|data| data.get("type")) {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                villager_level: tag
                    .get("VillagerData")
                    .and_then(|data| number(data.get("level")))
                    .map(|value| value.clamp(1, 5) as u8)
                    .unwrap_or(1),
                villager_xp: number(tag.get("Xp"))
                    .map(|value| value.clamp(0, 250) as i32)
                    .unwrap_or(0),
                trade_uses: match tag.get("Offers").and_then(|offers| offers.get("Recipes")) {
                    Some(Tag::List(recipes)) => recipes
                        .iter()
                        .map(|recipe| {
                            number(recipe.get("uses"))
                                .map(|value| value.clamp(0, 1024) as i32)
                                .unwrap_or(0)
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                trade_demand: match tag.get("Offers").and_then(|offers| offers.get("Recipes")) {
                    Some(Tag::List(recipes)) => recipes
                        .iter()
                        .map(|recipe| {
                            number(recipe.get("demand"))
                                .map(|value| value.clamp(0, 1024) as i32)
                                .unwrap_or(0)
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                attribute_bases: match tag.get("attributes") {
                    Some(Tag::List(entries)) => entries
                        .iter()
                        .filter_map(|entry| {
                            let id = text(entry.get("id"))?;
                            let base = real_number(entry.get("base"))?;
                            Some((id, base))
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                attribute_modifiers: match tag.get("attributes") {
                    Some(Tag::List(entries)) => entries
                        .iter()
                        .flat_map(|entry| {
                            let attribute = text(entry.get("id")).unwrap_or_default();
                            match entry.get("modifiers") {
                                Some(Tag::List(modifiers)) => modifiers
                                    .iter()
                                    .filter_map(|modifier| {
                                        Some((
                                            attribute.clone(),
                                            text(modifier.get("id"))?,
                                            real_number(modifier.get("amount"))?,
                                            text(modifier.get("operation"))
                                                .unwrap_or_else(|| "add_value".to_owned()),
                                        ))
                                    })
                                    .collect::<Vec<_>>(),
                                _ => Vec::new(),
                            }
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                gossips: match tag.get("Gossips") {
                    Some(Tag::List(entries)) => {
                        const KINDS: [&str; 5] = [
                            "major_negative",
                            "minor_negative",
                            "minor_positive",
                            "major_positive",
                            "trading",
                        ];
                        let mut by_player: Vec<(String, [i32; 5])> = Vec::new();
                        for entry in entries {
                            let (Some(target), Some(kind), Some(value)) = (
                                text(entry.get("Target")),
                                text(entry.get("Type")),
                                number(entry.get("Value")),
                            ) else {
                                continue;
                            };
                            let Some(index) = KINDS.iter().position(|name| *name == kind) else {
                                continue;
                            };
                            let slot = match by_player.iter_mut().find(|(name, _)| *name == target)
                            {
                                Some(slot) => slot,
                                None => {
                                    by_player.push((target.clone(), [0; 5]));
                                    by_player.last_mut().expect("just pushed")
                                }
                            };
                            slot.1[index] = value.clamp(0, 200) as i32;
                        }
                        by_player
                    }
                    _ => Vec::new(),
                },
                villager_inventory: match tag.get("Inventory") {
                    Some(Tag::List(entries)) => entries
                        .iter()
                        .filter_map(|entry| {
                            let item = text(entry.get("id"))?;
                            let count = number(entry.get("count"))?.clamp(1, 64) as i32;
                            Some((item, count))
                        })
                        .take(8)
                        .collect(),
                    _ => Vec::new(),
                },
                villager_food_level: number(tag.get("FoodLevel"))
                    .map(|value| value.clamp(-128, 127) as i32)
                    .unwrap_or(0),
                saddled: number(tag.get("Saddled")).is_some_and(|value| value != 0),
                has_chest: number(tag.get("ChestedHorse")).is_some_and(|value| value != 0),
                // `AbstractChestedHorse` inventory: vanilla `Items`
                // with chest-relative `Slot` 0..=14 (the data fixer
                // already subtracted the old saddle/body offset).
                chest_items: {
                    let mut items: Vec<Option<horizon_protocol::item::Stack>> = Vec::new();
                    if let Some(Tag::List(saved)) = tag.get("Items") {
                        for entry in saved {
                            let Some(slot) = number(entry.get("Slot")) else {
                                continue;
                            };
                            if !(0..15).contains(&slot) {
                                continue;
                            }
                            let Ok(stack) = nbt.read(entry) else {
                                continue;
                            };
                            if stack.count <= 0 {
                                continue;
                            }
                            let slot = slot as usize;
                            if items.len() <= slot {
                                items.resize(slot + 1, None);
                            }
                            items[slot] = Some(stack);
                        }
                    }
                    items
                },
                // Vanilla equipment compound, BODY slot.
                // `Fox.readAdditionalSaveData`: clearTrusted, then
                // addTrustedEntity for each of `Trusted`.
                fox_variant: match tag.get("Type") {
                    Some(Tag::String(kind)) if kind.to_string().ok().as_deref() == Some("snow") => {
                        1
                    }
                    _ => 0,
                },
                trusted: {
                    let mut trusted = [None; 2];
                    if let Some(Tag::List(entries)) = tag.get("Trusted") {
                        for uuid in entries
                            .iter()
                            .filter_map(|entry| uuid_from_tag(Some(entry)))
                        {
                            trusted = crate::mob_entity::fox_add_trusted(trusted, uuid);
                        }
                    }
                    trusted
                },
                wither_invuln_ticks: number(tag.get("Invul"))
                    .map(|value| value.clamp(0, 220) as i32)
                    .unwrap_or(0),
                tags: match tag.get("Tags") {
                    Some(Tag::List(entries)) => entries
                        .iter()
                        .filter_map(|entry| match entry {
                            Tag::String(name) => name.to_string().ok(),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                body_armor: match tag
                    .get("equipment")
                    .and_then(|equipment| equipment.get("body"))
                    .and_then(|stack| stack.get("id"))
                {
                    Some(Tag::String(name)) => name.to_string().ok(),
                    _ => None,
                },
                age: number(tag.get("Age"))
                    .map(|value| value.clamp(-24_000, i64::from(i32::MAX)) as i32)
                    .unwrap_or(0),
                is_baby: number(tag.get("IsBaby")).is_some_and(|value| value != 0),
            })
        }
    }
}

pub(crate) fn encode_item(
    item: &DroppedItem,
    raw: Option<&Tag>,
    nbt: &SavedNbtContext,
) -> Result<Tag, String> {
    let mut tag = base_tag(
        "minecraft:item",
        item.uuid,
        item.position,
        item.velocity,
        item.on_ground,
        raw,
    );
    let stack = nbt
        .write(&item.stack)
        .map_err(|error| format!("encode saved item entity {} stack: {error}", item.id))?;
    for (key, value) in [
        ("Item", stack),
        (
            "Age",
            Tag::Short(item.age.clamp(i16::MIN as i32, i16::MAX as i32) as i16),
        ),
        (
            "PickupDelay",
            Tag::Short(
                if item.pickup_delay == i64::from(u32::MAX)
                    || item.pickup_delay == i64::from(i16::MAX)
                {
                    i16::MAX
                } else {
                    item.pickup_delay
                        .clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
                },
            ),
        ),
    ] {
        put(&mut tag, key, value);
    }
    Ok(tag)
}

pub(crate) fn encode_orb(orb: &ExperienceOrb, raw: Option<&Tag>) -> Tag {
    let mut tag = base_tag(
        "minecraft:experience_orb",
        orb.uuid,
        orb.position,
        orb.velocity,
        orb.on_ground,
        raw,
    );
    for (key, value) in [
        (
            "Age",
            Tag::Short(orb.age.clamp(i16::MIN as i32, i16::MAX as i32) as i16),
        ),
        ("Value", Tag::Short(orb.value as i16)),
        ("Count", Tag::Int(orb.count.min(i32::MAX as u32) as i32)),
    ] {
        put(&mut tag, key, value);
    }
    tag
}

/// `ItemFrame.addAdditionalSaveData` over `Entity.saveWithoutId`: Pos is
/// the bounds centre; Motion/OnGround/fall_distance keep whatever the raw
/// compound carried (BlockAttachedEntity.tick never moves the frame).
pub(crate) fn encode_frame(
    frame: &ItemFrameEntity,
    raw: Option<&Tag>,
    nbt: &SavedNbtContext,
) -> Result<Tag, String> {
    let velocity = raw
        .and_then(|raw| doubles(raw.get("Motion")))
        .unwrap_or([0.0; 3]);
    let on_ground = raw
        .and_then(|raw| number(raw.get("OnGround")))
        .is_some_and(|value| value != 0);
    let mut tag = base_tag(
        frame.kind(),
        frame.uuid,
        frame.center(),
        velocity,
        on_ground,
        raw,
    );
    for (key, value) in [
        ("Facing", Tag::Byte(frame.facing as i8)),
        ("block_pos", Tag::IntArray(frame.pos.to_vec())),
        ("ItemRotation", Tag::Byte(frame.rotation)),
        ("ItemDropChance", Tag::Float(frame.drop_chance.to_bits())),
        ("Invisible", Tag::Byte(i8::from(frame.invisible))),
        ("Fixed", Tag::Byte(i8::from(frame.fixed))),
    ] {
        put(&mut tag, key, value);
    }
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"Item".into());
    }
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"CustomName".into());
    }
    if let Some(name) = &frame.custom_name {
        put(&mut tag, "CustomName", Tag::String(name.as_str().into()));
    }
    if let Some(item) = &frame.item {
        let stack = nbt
            .write(item)
            .map_err(|error| format!("encode saved item frame {} stack: {error}", frame.id))?;
        put(&mut tag, "Item", stack);
    }
    Ok(tag)
}

/// `Painting.addAdditionalSaveData` over `Entity.saveWithoutId`:
/// Pos is the bounds centre, rotation yaw follows the 2D facing,
/// Motion/OnGround keep whatever the raw compound carried
/// (BlockAttachedEntity.tick never moves the painting).
pub(crate) fn encode_painting(painting: &PaintingEntity, raw: Option<&Tag>) -> Tag {
    let velocity = raw
        .and_then(|raw| doubles(raw.get("Motion")))
        .unwrap_or([0.0; 3]);
    let on_ground = raw
        .and_then(|raw| number(raw.get("OnGround")))
        .is_some_and(|value| value != 0);
    let mut tag = base_tag(
        "minecraft:painting",
        painting.uuid,
        painting.center(),
        velocity,
        on_ground,
        raw,
    );
    for (key, value) in [
        ("facing", Tag::Byte(painting.facing as i8)),
        ("variant", Tag::String(painting.variant.as_str().into())),
        ("block_pos", Tag::IntArray(painting.pos.to_vec())),
    ] {
        put(&mut tag, key, value);
    }
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"CustomName".into());
    }
    if let Some(name) = &painting.custom_name {
        put(&mut tag, "CustomName", Tag::String(name.as_str().into()));
    }
    tag
}

/// Whether the save sweep writes this projectile kind (the decode
/// set above); bobbers, fangs, fireworks and thrown potions stay
/// session-only, as their live state is not in the model.
pub(crate) fn projectile_persists(kind: &str) -> bool {
    matches!(
        kind,
        "minecraft:arrow"
            | "minecraft:spectral_arrow"
            | "minecraft:trident"
            | "minecraft:snowball"
            | "minecraft:egg"
            | "minecraft:ender_pearl"
            | "minecraft:experience_bottle"
            | "minecraft:wind_charge"
            | "minecraft:small_fireball"
            | "minecraft:fireball"
            | "minecraft:wither_skull"
            | "minecraft:dragon_fireball"
            | "minecraft:shulker_bullet"
            | "minecraft:llama_spit"
    )
}

/// `Projectile` + `AbstractArrow.addAdditionalSaveData` over the
/// preserved compound: modeled fields win, everything else the save
/// carried (weapon, SoundEvent, inBlockState, potion data) rides
/// along. `owner_uuid` is resolved by the caller from the live
/// owner entity; the trident's stack is its `item`.
pub(crate) fn encode_projectile(
    projectile: &ProjectileEntity,
    raw: Option<&Tag>,
    nbt: &SavedNbtContext,
    owner_uuid: Option<u128>,
) -> Result<Tag, String> {
    let mut tag = base_tag(
        &projectile.kind,
        projectile.uuid,
        projectile.position,
        projectile.velocity,
        projectile.in_ground,
        raw,
    );
    for (key, value) in [
        (
            "Rotation",
            Tag::List(vec![
                Tag::Float(projectile.yaw.to_bits()),
                Tag::Float(projectile.pitch.to_bits()),
            ]),
        ),
        (
            "life",
            Tag::Short(projectile.age_ticks.min(i16::MAX as u64) as i16),
        ),
        ("inGround", Tag::Byte(i8::from(projectile.in_ground))),
        (
            "pickup",
            Tag::Byte(if projectile.pickup_allowed { 1 } else { 0 }),
        ),
        (
            "damage",
            Tag::Double(f64::from(projectile.damage).to_bits()),
        ),
        ("dealtDamage", Tag::Byte(i8::from(projectile.dealt_damage))),
    ] {
        put(&mut tag, key, value);
    }
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"Owner".into());
        fields.remove(&"LeftOwner".into());
    }
    if let Some(owner) = owner_uuid.or(projectile.owner_uuid) {
        put(&mut tag, "Owner", uuid_tag(owner));
    }
    if let Some(stack) = &projectile.return_stack {
        let stack = nbt
            .write(stack)
            .map_err(|error| format!("encode saved projectile {} stack: {error}", projectile.id))?;
        put(&mut tag, "item", stack);
    }
    Ok(tag)
}

pub(crate) fn encode_mob(mob: &MobEntity, raw: Option<&Tag>, nbt: &SavedNbtContext) -> Tag {
    let mut tag = base_tag(
        &mob.kind,
        mob.uuid,
        mob.position,
        mob.velocity,
        mob.on_ground,
        raw,
    );
    // Modeled fields win over the preserved compound; everything else the
    // save carried (equipment, effects, custom data) rides along untouched
    // until its own slice models it.
    for (key, value) in [
        (
            "Rotation",
            Tag::List(vec![
                Tag::Float(mob.yaw.to_bits()),
                Tag::Float(mob.pitch.to_bits()),
            ]),
        ),
        ("Health", Tag::Float(mob.health.to_bits())),
        ("PersistenceRequired", Tag::Byte(i8::from(mob.persistent))),
    ] {
        put(&mut tag, key, value);
    }
    // `AgeableMob.age` / `IsBaby`: a baby must still be a baby after a
    // restart. Growth here is `age_ticks` reaching 24_000, so a baby's
    // saved age is the negative remainder; an adult's positive age is
    // the breeding cooldown left, and a stale raw `Age` is cleared.
    if matches!(
        mob.kind.as_str(),
        "minecraft:zombie"
            | "minecraft:husk"
            | "minecraft:drowned"
            | "minecraft:zombie_villager"
            | "minecraft:zombified_piglin"
            | "minecraft:piglin"
            | "minecraft:zoglin"
    ) {
        put(&mut tag, "IsBaby", Tag::Byte(i8::from(mob.baby)));
    } else if mob.baby || crate::mob_entity::saved_age(mob) > 0 {
        let age = crate::mob_entity::saved_age(mob) as i32;
        put(&mut tag, "Age", Tag::Int(age));
    } else if raw.is_some_and(|raw| raw.get("Age").is_some()) {
        put(&mut tag, "Age", Tag::Int(0));
    }
    if mob.kind == "minecraft:iron_golem" {
        put(
            &mut tag,
            "PlayerCreated",
            Tag::Byte(i8::from(mob.player_created)),
        );
    }
    if mob.kind == "minecraft:sheep" {
        put(&mut tag, "Sheared", Tag::Byte(i8::from(mob.sheared)));
        put(&mut tag, "Color", Tag::Byte(mob.wool_color as i8));
    }
    if mob.kind == "minecraft:skeleton_horse" {
        put(
            &mut tag,
            "SkeletonTrap",
            Tag::Byte(i8::from(mob.skeleton_trap)),
        );
        put(
            &mut tag,
            "SkeletonTrapTime",
            Tag::Int(mob.skeleton_trap_time),
        );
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
            | "minecraft:camel_husk"
    ) {
        // `AbstractHorse` tame flag; an owner implies it.
        put(
            &mut tag,
            "Tame",
            Tag::Byte(i8::from(mob.tamed || mob.owner.is_some())),
        );
    }
    if mob.kind == "minecraft:rabbit" {
        put(
            &mut tag,
            "RabbitType",
            Tag::Int(i32::from(mob.rabbit_variant)),
        );
    }
    if mob.kind == "minecraft:panda" {
        put(
            &mut tag,
            "MainGene",
            Tag::String(crate::mob_entity::panda_gene_name(mob.panda_main_gene).into()),
        );
        put(
            &mut tag,
            "HiddenGene",
            Tag::String(crate::mob_entity::panda_gene_name(mob.panda_hidden_gene).into()),
        );
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:llama" | "minecraft:trader_llama"
    ) {
        put(&mut tag, "Variant", Tag::Int(i32::from(mob.llama_variant)));
        put(
            &mut tag,
            "Strength",
            Tag::Int(i32::from(mob.llama_strength.clamp(1, 5))),
        );
    }
    if let Some(content) = &mob.sulfur_content {
        put(
            &mut tag,
            "absorbedBlockItemStack",
            Tag::compound([
                ("id", Tag::String(content.as_str().into())),
                ("count", Tag::Int(1)),
            ]),
        );
    }
    if let Some(name) = &mob.custom_name {
        put(&mut tag, "CustomName", Tag::String(name.as_str().into()));
    }
    // Modeled tags win over the preserved compound: a removed tag
    // must not resurrect from the raw `Tags`.
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"Tags".into());
    }
    if !mob.tags.is_empty() {
        put(
            &mut tag,
            "Tags",
            Tag::List(
                mob.tags
                    .iter()
                    .map(|tag| Tag::String(tag.as_str().into()))
                    .collect(),
            ),
        );
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:villager" | "minecraft:zombie_villager"
    ) {
        // Vanilla VillagerData with the modelled biome type.
        let profession = mob
            .villager_profession
            .clone()
            .unwrap_or_else(|| crate::mob_entity::villager_profession_for(mob.uuid).to_owned());
        put(
            &mut tag,
            "VillagerData",
            Tag::compound([
                ("type", Tag::String(mob.villager_type.as_str().into())),
                ("profession", Tag::String(profession.as_str().into())),
                ("level", Tag::Int(i32::from(mob.villager_level.clamp(1, 5)))),
            ]),
        );
        put(&mut tag, "Xp", Tag::Int(mob.villager_xp.clamp(0, 250)));
        put(
            &mut tag,
            "FoodLevel",
            Tag::Byte(mob.villager_food_level.clamp(-128, 127) as i8),
        );
        if !mob.villager_inventory.is_empty() {
            let entries = mob
                .villager_inventory
                .iter()
                .map(|(item, count)| {
                    Tag::compound([
                        ("id", Tag::String(item.as_str().into())),
                        ("count", Tag::Int((*count).clamp(1, 64))),
                    ])
                })
                .collect();
            put(&mut tag, "Inventory", Tag::List(entries));
        }
    }
    if matches!(
        mob.kind.as_str(),
        "minecraft:villager" | "minecraft:wandering_trader"
    ) && (!mob.trade_uses.is_empty() || !mob.trade_demand.is_empty())
    {
        // Vanilla Offers shape; uses/demand are modelled, the offer
        // list itself is rebuilt from profession/level on open.
        let count = mob.trade_uses.len().max(mob.trade_demand.len());
        let recipes = (0..count)
            .map(|index| {
                Tag::compound([
                    (
                        "uses",
                        Tag::Int(mob.trade_uses.get(index).copied().unwrap_or(0)),
                    ),
                    (
                        "demand",
                        Tag::Int(mob.trade_demand.get(index).copied().unwrap_or(0)),
                    ),
                ])
            })
            .collect();
        put(
            &mut tag,
            "Offers",
            Tag::compound([("Recipes", Tag::List(recipes))]),
        );
    }
    if !mob.attribute_bases.is_empty() || !mob.attribute_modifiers.is_empty() {
        let mut attributes: Vec<String> = mob
            .attribute_bases
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        for (name, _, _, _) in &mob.attribute_modifiers {
            if !attributes.contains(name) {
                attributes.push(name.clone());
            }
        }
        let entries = attributes
            .iter()
            .map(|attribute| {
                let mut fields = vec![("id", Tag::String(attribute.as_str().into()))];
                if let Some((_, base)) = mob
                    .attribute_bases
                    .iter()
                    .find(|(name, _)| name == attribute)
                {
                    fields.push(("base", Tag::Double(base.to_bits())));
                }
                let modifiers: Vec<Tag> = mob
                    .attribute_modifiers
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
                    fields.push(("modifiers", Tag::List(modifiers)));
                }
                Tag::compound(fields)
            })
            .collect();
        put(&mut tag, "attributes", Tag::List(entries));
    }
    if !mob.gossips.is_empty() {
        const KINDS: [&str; 5] = [
            "major_negative",
            "minor_negative",
            "minor_positive",
            "major_positive",
            "trading",
        ];
        let entries: Vec<Tag> = mob
            .gossips
            .iter()
            .flat_map(|(player, values)| {
                values
                    .iter()
                    .enumerate()
                    .filter(|(_, value)| **value != 0)
                    .map(|(index, value)| {
                        Tag::compound([
                            ("Target", Tag::String(player.as_str().into())),
                            ("Type", Tag::String(KINDS[index].into())),
                            ("Value", Tag::Int(*value)),
                        ])
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        put(&mut tag, "Gossips", Tag::List(entries));
    }
    if mob.saddled {
        put(&mut tag, "Saddled", Tag::Byte(1));
    }
    if mob.has_chest {
        put(&mut tag, "ChestedHorse", Tag::Byte(1));
    }
    // Modeled chest contents win over the preserved compound: an
    // emptied chest must not resurrect its old `Items`.
    if let Tag::Compound(fields) = &mut tag {
        fields.remove(&"Items".into());
    }
    let chest_items: Vec<Tag> = mob
        .chest_items
        .iter()
        .take(15)
        .enumerate()
        .filter_map(|(slot, stack)| {
            let stack = stack.as_ref().filter(|stack| stack.count > 0)?;
            let mut saved = nbt.write(stack).ok()?;
            if let Tag::Compound(fields) = &mut saved {
                fields.insert("Slot".into(), Tag::Byte(slot as i8));
            }
            Some(saved)
        })
        .collect();
    if !chest_items.is_empty() {
        put(&mut tag, "Items", Tag::List(chest_items));
    }
    if let Some(body_armor) = &mob.body_armor {
        put(
            &mut tag,
            "equipment",
            Tag::compound([(
                "body",
                Tag::compound([
                    ("id", Tag::String(body_armor.as_str().into())),
                    ("count", Tag::Int(1)),
                ]),
            )]),
        );
    }
    if let Some(owner) = &mob.owner {
        put(&mut tag, "OwnerName", Tag::String(owner.as_str().into()));
        put(&mut tag, "Sitting", Tag::Byte(i8::from(mob.sitting)));
    }
    if mob.kind == "minecraft:wither" {
        put(&mut tag, "Invul", Tag::Int(mob.wither_invuln_ticks));
    }
    if mob.kind == "minecraft:fox" {
        // `Fox.addAdditionalSaveData`: the trusted UUIDs as a list
        // of int arrays (`TRUSTED_LIST_CODEC`); modeled state wins
        // over the preserved compound.
        put(
            &mut tag,
            "Type",
            Tag::String(if mob.fox_variant == 1 { "snow" } else { "red" }.into()),
        );
        put(
            &mut tag,
            "Trusted",
            Tag::List(mob.trusted.into_iter().flatten().map(uuid_tag).collect()),
        );
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_protocol::{
        item::Stack,
        registry::{Builtin, Dynamic, Ids},
    };

    #[test]
    fn item_pickup_delay_preserves_signed_values_and_vanilla_sentinel() {
        let builtin = Builtin {
            registries: std::collections::HashMap::from([(
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:stone".into()]),
            )]),
        };
        let nbt = SavedNbtContext::new(&builtin, &Dynamic::default());
        let cases = [
            (0, Tag::Short(0), 0),
            (20, Tag::Short(20), 20),
            (-1, Tag::Short(-1), -1),
            (
                i64::from(i16::MIN),
                Tag::Short(i16::MIN),
                i64::from(i16::MIN),
            ),
            (
                i64::from(i16::MAX),
                Tag::Short(i16::MAX),
                i64::from(u32::MAX),
            ),
            (
                i64::from(u32::MAX),
                Tag::Short(i16::MAX),
                i64::from(u32::MAX),
            ),
        ];

        for (pickup_delay, expected_nbt, expected_restored) in cases {
            let item = DroppedItem {
                id: 5,
                uuid: 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10,
                stack: Stack::new(1, 3),
                position: [1.5, 64.0, -2.5],
                velocity: [0.0, 0.1, 0.0],
                age: -12,
                ticks: 0,
                pickup_delay,
                on_ground: true,
            };
            let saved = encode_item(&item, None, &nbt).expect("encode test item entity");
            assert_eq!(saved.get("PickupDelay"), Some(&expected_nbt));
            let Some(RestoredEntity::Item { pickup_delay, .. }) = decode(&saved, &nbt) else {
                panic!("expected a supported saved item entity");
            };
            assert_eq!(pickup_delay, expected_restored);
        }
    }

    #[test]
    fn item_entity_with_zero_count_is_not_restored() {
        let builtin = Builtin {
            registries: std::collections::HashMap::from([(
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:stone".into()]),
            )]),
        };
        let nbt = SavedNbtContext::new(&builtin, &Dynamic::default());
        let invalid = Tag::compound([
            ("id", Tag::String("minecraft:item".into())),
            ("UUID", uuid_tag(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10)),
            (
                "Pos",
                Tag::List(
                    [1.5f64, 64.0, -2.5]
                        .map(|v| Tag::Double(v.to_bits()))
                        .into(),
                ),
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

        assert!(decode(&invalid, &nbt).is_none());
    }

    #[test]
    fn experience_orb_age_matches_vanilla_nonnegative_short_load_and_save() {
        let nbt = SavedNbtContext::new(&Builtin::default(), &Dynamic::default());
        let uuid = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        for (input_age, restored_age) in [
            (i16::MIN, 0),
            (-1, 0),
            (0, 0),
            (i16::MAX, i32::from(i16::MAX)),
        ] {
            let raw = Tag::compound([
                ("id", Tag::String("minecraft:experience_orb".into())),
                ("UUID", uuid_tag(uuid)),
                (
                    "Pos",
                    Tag::List(
                        [0.5f64, 64.0, 0.5]
                            .map(|value| Tag::Double(value.to_bits()))
                            .into(),
                    ),
                ),
                (
                    "Motion",
                    Tag::List([0.0f64; 3].map(|value| Tag::Double(value.to_bits())).into()),
                ),
                ("Age", Tag::Short(input_age)),
                ("Value", Tag::Short(7)),
                ("Count", Tag::Int(1)),
            ]);
            let Some(RestoredEntity::ExperienceOrb {
                uuid: restored_uuid,
                age,
                value,
                count,
                position,
                velocity,
                on_ground,
            }) = decode(&raw, &nbt)
            else {
                panic!("expected a supported saved XP-orb");
            };
            assert_eq!(restored_uuid, uuid);
            assert_eq!(age, restored_age);
            assert_eq!(value, 7);
            assert_eq!(count, 1);
            let orb = ExperienceOrb {
                id: 1,
                uuid,
                position,
                velocity,
                value,
                count,
                age,
                on_ground,
                following: None,
            };
            assert_eq!(
                encode_orb(&orb, None).get("Age"),
                Some(&Tag::Short(restored_age as i16))
            );
        }
    }

    #[test]
    fn experience_orb_round_trip_normalizes_age_and_keeps_unmodeled_fields() {
        let uuid = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        let rotation = Tag::List(vec![
            Tag::Float(90.0f32.to_bits()),
            Tag::Float((-15.0f32).to_bits()),
        ]);
        let fall_distance = Tag::Double(3.25f64.to_bits());
        let health = Tag::Short(2);
        let custom = Tag::String("preserve".into());
        let raw = Tag::compound([
            ("id", Tag::String("minecraft:experience_orb".into())),
            ("UUID", uuid_tag(uuid)),
            (
                "Pos",
                Tag::List(
                    [1.5f64, 70.0, -2.5]
                        .map(|v| Tag::Double(v.to_bits()))
                        .into(),
                ),
            ),
            (
                "Motion",
                Tag::List([0.0f64, 0.1, 0.0].map(|v| Tag::Double(v.to_bits())).into()),
            ),
            ("Rotation", rotation.clone()),
            ("fall_distance", fall_distance.clone()),
            ("Health", health.clone()),
            ("Age", Tag::Short(-200)),
            ("Value", Tag::Short(7)),
            ("Count", Tag::Int(1)),
            ("custom_data", custom.clone()),
        ]);
        let nbt = SavedNbtContext::new(&Builtin::default(), &Dynamic::default());
        let Some(RestoredEntity::ExperienceOrb {
            uuid: decoded_uuid,
            age,
            value,
            ..
        }) = decode(&raw, &nbt)
        else {
            panic!("expected a supported saved orb");
        };
        assert_eq!(decoded_uuid, uuid);
        assert_eq!(age, 0);
        assert_eq!(value, 7);

        let orb = ExperienceOrb {
            id: 42,
            uuid,
            position: [1.5, 70.0, -2.5],
            velocity: [0.0, 0.1, 0.0],
            value,
            count: 1,
            age,
            on_ground: false,
            following: None,
        };
        let saved = encode_orb(&orb, Some(&raw));
        assert_eq!(saved.get("Rotation"), Some(&rotation));
        assert_eq!(saved.get("fall_distance"), Some(&fall_distance));
        assert_eq!(saved.get("Health"), Some(&health));
        assert_eq!(saved.get("Age"), Some(&Tag::Short(0)));
        assert_eq!(saved.get("custom_data"), Some(&custom));
    }
    #[test]
    fn zombie_round_trip_keeps_health_rotation_and_unmodeled_fields() {
        let nbt = SavedNbtContext::new(&Builtin::default(), &Dynamic::default());
        let uuid = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        let custom = Tag::String("preserve".into());
        let raw = Tag::compound([
            ("id", Tag::String("minecraft:zombie".into())),
            ("UUID", uuid_tag(uuid)),
            (
                "Pos",
                Tag::List(
                    [1.5f64, 64.0, -2.5]
                        .map(|v| Tag::Double(v.to_bits()))
                        .into(),
                ),
            ),
            (
                "Motion",
                Tag::List([0.0f64; 3].map(|v| Tag::Double(v.to_bits())).into()),
            ),
            (
                "Rotation",
                Tag::List(vec![
                    Tag::Float(90.0f32.to_bits()),
                    Tag::Float(10.0f32.to_bits()),
                ]),
            ),
            ("Health", Tag::Float(13.5f32.to_bits())),
            (
                "attributes",
                Tag::List(vec![Tag::compound([
                    ("id", Tag::String("minecraft:max_health".into())),
                    ("base", Tag::Double(24.0f64.to_bits())),
                ])]),
            ),
            ("custom_data", custom.clone()),
        ]);
        let Some(RestoredEntity::Mob {
            kind,
            health,
            max_health,
            yaw,
            pitch,
            ..
        }) = decode(&raw, &nbt)
        else {
            panic!("expected a supported saved zombie");
        };
        assert_eq!(kind, "minecraft:zombie");
        assert_eq!(health, 13.5);
        assert_eq!(max_health, 24.0);
        assert_eq!((yaw, pitch), (90.0, 10.0));

        let mob = MobEntity {
            id: 7,
            uuid,
            kind,
            width: 0.6,
            height: 1.95,
            position: [2.5, 64.0, -2.5],
            velocity: [0.0; 3],
            yaw: 45.0,
            pitch: 0.0,
            health: 9.0,
            max_health,
            on_ground: true,
            age_ticks: 0,
            invulnerable_time: 0,
            last_hurt: 0.0,
            attack_cooldown: 0,
            blocked_horizontal: false,
            fire_ticks: 0,
            persistent: true,
            player_created: false,
            swell: 0,
            path: Vec::new(),
            aggro: false,
            frightened_until: 0,
            sleep_cooldown_until: 0,
            love_until: 0,
            love_caused_by: None,
            leashed_to: None,
            baby: false,
            in_water: false,
            air: 300,
            fall_distance: 0.0,
            sheared: false,
            eat_until: 0,
            offer_until: 0,
            offer_target: None,
            raid_target: None,
            raid_next_start: 0,
            raid_since: 0,
            more_carrot_until: 0,
            school_leader: None,
            school_followers: 0,
            school_next_start: 0,
            interested: false,
            wake_at: 0,
            sleeping: false,
            following_owner: false,
            lying: false,
            relax_one: false,
            pose_sitting: false,
            cat_block_target: None,
            relax_since: 0,
            bee_nectar: false,
            bee_stung: false,
            bee_crops: 0,
            flower_target: None,
            pollinate_since: 0,
            bee_hive: None,
            bee_stay_out_until: 0,
            bee_without_nectar: 0,
            panda_flags: 0,
            panda_rest_until: 0,
            panda_cooldown_until: 0,
            puff_state: 0,
            puff_since: 0,
            playing_dead_until: 0,
            armadillo_state: 0,
            armadillo_since: 0,
            danger_until: 0,
            ram_phase: 0,
            ram_until: 0,
            ram_cooldown_until: 0,
            ram_target: [0.0; 3],
            camel_sitting: false,
            stand_until: 0,
            stand_next: -400,
            dashing: false,
            dash_cooldown_until: 0,
            pose_change_age: 0,
            home_pos: None,
            bed_pos: None,
            last_slept_at: None,
            golem_detected_until: 0,
            breed_target: None,
            breed_birth_at: 0,
            breed_cooldown_until: 0,
            work_pos: None,
            got_fish: false,
            has_egg: false,
            laying_egg: false,
            lay_since: 0,
            sniffer_state: 0,
            sniffer_since: 0,
            dig_target: None,
            sniff_cooldown_until: 0,
            held_item: None,
            held_count: 0,
            peek: 0,
            peek_until: 0,
            anger: 0,
            wither_invuln_ticks: 0,
            wither_break_ticks: 0,
            drink_kind: 0,
            drink_until: 0,
            speed_until: 0,
            fire_resistance_until: 0,
            water_breathing_until: 0,
            beam_target: 0,
            beam_charge: 0,
            spell_id: 0,
            spell_warmup: 0,
            spell_next_at: 0,
            despawn_at_age: 0,
            attack_step: 0,
            attack_timer: 0,
            aggressive: false,
            powered: false,
            owner: None,
            sitting: false,
            wool_color: 0,
            rabbit_variant: 0,
            panda_main_gene: 0,
            panda_hidden_gene: 0,
            llama_variant: 0,
            llama_strength: 1,
            sulfur_content: None,
            sulfur_fuse: 0,
            ignited: false,
            carried_block: None,
            water_ticks: 0,
            custom_name: None,
            villager_profession: None,
            villager_type: "minecraft:plains".to_owned(),
            villager_level: 1,
            villager_xp: 0,
            trade_uses: Vec::new(),
            trade_demand: Vec::new(),
            attribute_bases: Vec::new(),
            attribute_modifiers: Vec::new(),
            gossips: Vec::new(),
            villager_inventory: Vec::new(),
            villager_food_level: 0,
            trade_restock_day: 0,
            last_restock_game_time: 0,
            restocks_today: 0,
            saddled: false,
            has_chest: false,
            chest_items: Vec::new(),
            body_armor: None,
            passengers: Vec::new(),
            last_seen_pos: None,
            last_seen_tick: 0,
            prey_target: None,
            trusted: [None; 2],
            hurt_by: None,
            defending: false,
            defend_hurt_seq: 0,
            patrol_leader: false,
            skeleton_trap: false,
            skeleton_trap_time: 0,
            trap_rider: false,
            tamed: false,
            door_break_target: None,
            door_break_time: 0,
            banner_target: None,
            trading_with: None,
            patrolling: false,
            patrol_target: None,
            golem_held: None,
            golem_target: None,
            golem_visited: Vec::new(),
            golem_cooldown_until: 0,
            golem_interact_ticks: 0,
            fox_variant: 0,
            golem_waxed: false,
            fox_crouching: false,
            fox_pouncing: false,
            fox_faceplanted_until: 0,
            fox_crouch_since: 0,
            fox_perch_until: 0,
            berry_target: None,
            berry_next_search: 0,
            berry_reached_since: 0,
            fox_took_item_at: 0,
            egg_target: None,
            egg_next_search: 0,
            egg_reached_since: 0,
            lava_target: None,
            lava_next_search: 0,
            tags: vec!["marked".to_owned()],
        };
        let saved = encode_mob(&mob, Some(&raw), &nbt);
        assert_eq!(saved.get("Health"), Some(&Tag::Float(9.0f32.to_bits())));
        assert_eq!(saved.get("custom_data"), Some(&custom));
        assert_eq!(
            saved.get("Tags"),
            Some(&Tag::List(vec![Tag::String("marked".into())]))
        );
        assert!(matches!(
            decode(&saved, &nbt),
            Some(RestoredEntity::Mob { tags, .. }) if tags == ["marked"]
        ));
        assert!(matches!(
            decode(&saved, &nbt),
            Some(RestoredEntity::Mob { health, .. }) if health == 9.0
        ));
    }

    #[test]
    fn baby_age_and_is_baby_decode_from_saved_nbt() {
        let builtin = Builtin {
            registries: std::collections::HashMap::from([(
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:stone".into()]),
            )]),
        };
        let nbt = SavedNbtContext::new(&builtin, &Dynamic::default());
        let saved = |kind: &str, extra: (&str, Tag)| {
            Tag::compound([
                ("id", Tag::String(kind.into())),
                ("UUID", uuid_tag(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10)),
                (
                    "Pos",
                    Tag::List(
                        [1.5f64, 64.0, -2.5]
                            .map(|v| Tag::Double(v.to_bits()))
                            .into(),
                    ),
                ),
                extra,
            ])
        };
        assert!(matches!(
            decode(&saved("minecraft:cow", ("Age", Tag::Int(-12_000))), &nbt),
            Some(RestoredEntity::Mob { age: -12_000, .. })
        ));
        assert!(matches!(
            decode(&saved("minecraft:zombie", ("IsBaby", Tag::Byte(1))), &nbt),
            Some(RestoredEntity::Mob { is_baby: true, .. })
        ));
    }

    #[test]
    fn chested_donkey_roundtrips_chest_contents() {
        let builtin = Builtin {
            registries: std::collections::HashMap::from([(
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:stone".into()]),
            )]),
        };
        let nbt = SavedNbtContext::new(&builtin, &Dynamic::default());
        let raw = Tag::compound([
            ("id", Tag::String("minecraft:donkey".into())),
            ("UUID", uuid_tag(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10)),
            (
                "Pos",
                Tag::List(
                    [1.5f64, 64.0, -2.5]
                        .map(|v| Tag::Double(v.to_bits()))
                        .into(),
                ),
            ),
            ("ChestedHorse", Tag::Byte(1)),
            (
                "Items",
                Tag::List(vec![
                    Tag::compound([
                        ("Slot", Tag::Byte(0)),
                        ("id", Tag::String("minecraft:stone".into())),
                        ("count", Tag::Int(3)),
                    ]),
                    Tag::compound([
                        ("Slot", Tag::Byte(2)),
                        ("id", Tag::String("minecraft:stone".into())),
                        ("count", Tag::Int(2)),
                    ]),
                ]),
            ),
        ]);
        let Some(RestoredEntity::Mob {
            has_chest,
            chest_items,
            ..
        }) = decode(&raw, &nbt)
        else {
            panic!("expected a supported saved donkey");
        };
        assert!(has_chest);
        assert_eq!(chest_items.len(), 3);
        assert_eq!(chest_items[0].as_ref().map(|stack| stack.count), Some(3));
        assert!(chest_items[1].is_none());
        assert_eq!(chest_items[2].as_ref().map(|stack| stack.count), Some(2));
    }

    #[test]
    fn item_frame_roundtrips_through_vanilla_nbt() {
        let builtin = Builtin {
            registries: std::collections::HashMap::from([(
                "minecraft:item".into(),
                Ids::from_names(vec!["minecraft:air".into(), "minecraft:filled_map".into()]),
            )]),
        };
        let nbt = SavedNbtContext::new(&builtin, &Dynamic::default());
        let frame = ItemFrameEntity {
            id: 9,
            uuid: 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10,
            pos: [10, 64, -3],
            facing: 4,
            glow: true,
            item: Some({
                let mut stack = Stack::new(1, 1);
                stack.added.push((
                    horizon_protocol::item::component::MAP_ID,
                    horizon_protocol::item::Component::Int(0),
                ));
                stack
            }),
            rotation: -3,
            drop_chance: 0.5,
            fixed: true,
            invisible: true,
            check_interval: 0,
            custom_name: Some("Quadro".to_owned()),
        };
        let saved = encode_frame(&frame, None, &nbt).expect("encode frame");
        assert_eq!(
            saved.get("id"),
            Some(&Tag::String("minecraft:glow_item_frame".into()))
        );
        assert_eq!(saved.get("Facing"), Some(&Tag::Byte(4)));
        assert_eq!(
            saved.get("block_pos"),
            Some(&Tag::IntArray(vec![10, 64, -3]))
        );
        assert_eq!(saved.get("ItemRotation"), Some(&Tag::Byte(-3)));
        let Some(RestoredEntity::Frame {
            uuid,
            pos,
            facing,
            glow,
            item,
            rotation,
            drop_chance,
            fixed,
            invisible,
            custom_name,
        }) = decode(&saved, &nbt)
        else {
            panic!("expected a restored item frame");
        };
        assert_eq!(uuid, frame.uuid);
        assert_eq!(pos, frame.pos);
        assert_eq!(facing, 4);
        assert!(glow && fixed && invisible);
        let item = item.expect("framed filled map");
        assert_eq!((item.item, item.count), (1, 1));
        assert_eq!(
            item.component(horizon_protocol::item::component::MAP_ID),
            Some(&horizon_protocol::item::Component::Int(0))
        );
        assert_eq!(rotation, -3);
        assert_eq!(custom_name.as_deref(), Some("Quadro"));
        assert_eq!(drop_chance, 0.5);
        // A summoned frame with no block_pos sits at its Pos block, and a
        // Facing byte wraps like Direction.from3DDataValue (-1 -> up).
        let summoned = Tag::compound([
            ("id", Tag::String("minecraft:item_frame".into())),
            ("UUID", uuid_tag(7)),
            (
                "Pos",
                Tag::List([2.5f64, 65.0, 2.5].map(|v| Tag::Double(v.to_bits())).into()),
            ),
            ("Facing", Tag::Byte(-1)),
        ]);
        let Some(RestoredEntity::Frame { pos, facing, .. }) = decode(&summoned, &nbt) else {
            panic!("expected a restored summoned frame");
        };
        assert_eq!(pos, [2, 65, 2]);
        assert_eq!(facing, 1);
    }

    #[test]
    fn projectile_round_trips_through_saved_nbt() {
        let nbt = SavedNbtContext::new(&Builtin::default(), &Dynamic::default());
        let projectile = ProjectileEntity {
            id: 9,
            uuid: 42,
            kind: "minecraft:arrow".into(),
            position: [1.5, 64.25, -2.5],
            previous_position: [1.5, 64.25, -2.5],
            velocity: [0.1, -0.2, 0.3],
            yaw: 90.0,
            pitch: -45.0,
            damage: 9.0,
            effect: None,
            owner_id: 7,
            age_ticks: 55,
            in_ground: true,
            activate_at_age: 0,
            life_ticks: 1200,
            loyalty: 0,
            channeling: false,
            from_crossbow: false,
            return_stack: None,
            dealt_damage: false,
            in_ground_time: 10,
            no_physics: false,
            returning: false,
            hooked_id: None,
            pickup_allowed: false,
            owner_uuid: None,
        };
        let tag = encode_projectile(&projectile, None, &nbt, Some(1234)).unwrap();
        let Some(RestoredEntity::Projectile {
            kind,
            uuid,
            position,
            velocity,
            yaw,
            pitch,
            damage,
            in_ground,
            pickup_allowed,
            age_ticks,
            owner_uuid,
            ..
        }) = decode(&tag, &nbt)
        else {
            panic!("expected a restored projectile");
        };
        assert_eq!(kind, "minecraft:arrow");
        assert_eq!(uuid, 42);
        assert_eq!(position, projectile.position);
        assert_eq!(velocity, projectile.velocity);
        assert_eq!((yaw, pitch), (90.0, -45.0));
        assert_eq!(damage, 9.0);
        assert!(in_ground);
        assert!(!pickup_allowed);
        assert_eq!(age_ticks, 55);
        assert_eq!(owner_uuid, Some(1234));
        // Session-only kinds stay opaque on decode and out of the
        // save sweep.
        assert!(!projectile_persists("minecraft:fishing_bobber"));
        assert!(!projectile_persists("minecraft:splash_potion"));
        assert!(projectile_persists("minecraft:trident"));
    }

    #[test]
    fn living_kind_without_definition_stays_opaque() {
        let nbt = SavedNbtContext::new(&Builtin::default(), &Dynamic::default());
        let raw = Tag::compound([
            ("id", Tag::String("minecraft:unknown_future_mob".into())),
            ("UUID", uuid_tag(3)),
            (
                "Pos",
                Tag::List([0.5f64, 64.0, 0.5].map(|v| Tag::Double(v.to_bits())).into()),
            ),
        ]);
        assert!(decode(&raw, &nbt).is_none());
    }
}
