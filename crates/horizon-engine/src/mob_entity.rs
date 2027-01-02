//! Server-owned living (mob) entities replicated to PLAY clients.
//!
//! This is the E1 generic owner the item/XP-orb stores were patterns for:
//! one lifecycle (spawn/restore/remove), one tick driven by the shared
//! server tick with the same freeze-outside-entity-ticking rule, and one
//! hurt path following the reference cooldown semantics. Per-kind behaviour
//! (AI, spawning, loot) layers on top; kinds without a definition here stay
//! opaque preserved compounds in the entity chunks, exactly as before.

use crate::entity_ids::EntityIdAllocator;
use horizon_protocol::item::Stack;
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::SystemTime,
};

/// Static per-kind facts the owner needs before the resource bundle grows an
/// entity-types export. Attribute defaults (health, speed, gravity, ...)
/// already come from `attributes.json`; only geometry lives here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MobDefinition {
    pub(crate) kind: &'static str,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) step_height: f64,
    /// Fallback when a saved compound carries no max_health attribute;
    /// fresh spawns take the value from `attributes.json` instead.
    pub(crate) max_health: f32,
    /// Experience range dropped when a player lands the killing blow.
    pub(crate) xp_reward: (u32, u32),
    /// Hostile mobs chase and melee players; passive mobs wander.
    pub(crate) hostile: bool,
    /// Undead that ignite in daylight (`burn_in_daylight` entity tag).
    pub(crate) burns_in_daylight: bool,
    /// Ranged hostiles keep their distance and shoot projectiles instead
    /// of meleeing (skeleton family).
    pub(crate) ranged: bool,
    /// Creeper family: swells near a target and explodes instead of melee.
    pub(crate) explodes: bool,
    /// Spider family: neutral while the sky is bright, hostile in darkness.
    pub(crate) neutral_in_daylight: bool,
    /// Enderman family: neutral until provoked (hurt or stared at),
    /// teleports when hurt.
    pub(crate) neutral_until_provoked: bool,
    /// Slime family: hops instead of walking, splits on death.
    pub(crate) hops_and_splits: bool,
    /// Iron golem: hunts hostile mobs (never creepers, per the reference).
    pub(crate) attacks_hostiles: bool,
    /// Projectile kind for ranged families (arrow, small fireball, potion).
    pub(crate) projectile: &'static str,
    /// Flying families: no gravity in the owner tick, steering holds
    /// altitude toward the target/wander heading.
    pub(crate) flies: bool,
    /// Guardian family: charges a beam instead of meleeing.
    pub(crate) beam: bool,
}

/// Boat/raft vehicle kinds (2 seats, chest variants 1).
pub(crate) fn is_boat(kind: &str) -> bool {
    kind.ends_with("_boat") || kind.ends_with("_raft")
}

/// Minecart vehicle kinds (only the plain cart takes a passenger).
pub(crate) fn is_minecart(kind: &str) -> bool {
    kind == "minecraft:minecart" || kind.ends_with("_minecart")
}

/// Kinds that swim instead of walking when in water.
pub(crate) fn is_aquatic(kind: &str) -> bool {
    matches!(
        kind,
        "minecraft:cod"
            | "minecraft:salmon"
            | "minecraft:tropical_fish"
            | "minecraft:pufferfish"
            | "minecraft:squid"
            | "minecraft:glow_squid"
            | "minecraft:dolphin"
            | "minecraft:turtle"
            | "minecraft:axolotl"
            | "minecraft:tadpole"
            | "minecraft:guardian"
            | "minecraft:elder_guardian"
            | "minecraft:drowned"
    )
}

/// FloatGoal kinds: land mobs swim up instead of sinking. Aquatic
/// kinds own their depth, flyers hold altitude, vehicles float by
/// their own steering, and a sulfur cube sinks unless its archetype
/// is buoyant (steering sets that vertical velocity in play.rs).
pub(crate) fn floats_in_water(kind: &str) -> bool {
    !is_aquatic(kind)
        && !is_boat(kind)
        && !is_minecart(kind)
        && kind != "minecraft:sulfur_cube"
        && !definition(kind).is_some_and(|definition| definition.flies)
}

/// First vertical slice (E4 order): zombie, 0.6 × 1.95 as in the reference.
pub(crate) const ZOMBIE: MobDefinition = MobDefinition {
    kind: "minecraft:zombie",
    width: 0.6,
    height: 1.95,
    step_height: 0.6,
    max_health: 20.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: true,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

/// Second family, proving the owner is not zombie-shaped: passive, wider,
/// no daylight burning, variable XP.
pub(crate) const COW: MobDefinition = MobDefinition {
    kind: "minecraft:cow",
    width: 0.9,
    height: 1.4,
    step_height: 0.6,
    max_health: 10.0,
    xp_reward: (1, 3),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const PIG: MobDefinition = MobDefinition {
    kind: "minecraft:pig",
    width: 0.9,
    height: 0.9,
    step_height: 0.6,
    max_health: 10.0,
    xp_reward: (1, 3),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const SHEEP: MobDefinition = MobDefinition {
    kind: "minecraft:sheep",
    width: 0.9,
    height: 1.3,
    step_height: 0.6,
    max_health: 8.0,
    xp_reward: (1, 3),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const CHICKEN: MobDefinition = MobDefinition {
    kind: "minecraft:chicken",
    width: 0.4,
    height: 0.7,
    step_height: 0.6,
    max_health: 4.0,
    xp_reward: (1, 3),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const SKELETON: MobDefinition = MobDefinition {
    kind: "minecraft:skeleton",
    width: 0.6,
    height: 1.99,
    step_height: 0.6,
    max_health: 20.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: true,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const CREEPER: MobDefinition = MobDefinition {
    kind: "minecraft:creeper",
    width: 0.6,
    height: 1.7,
    step_height: 0.6,
    max_health: 20.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: true,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const SPIDER: MobDefinition = MobDefinition {
    kind: "minecraft:spider",
    width: 1.4,
    height: 0.9,
    step_height: 0.6,
    max_health: 16.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: true,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

macro_rules! variant {
    ($name:ident, $kind:literal, $w:expr, $h:expr, $hp:expr, $hostile:expr, $burns:expr, $ranged:expr) => {
        variant!($name, $kind, $w, $h, $hp, $hostile, $burns, $ranged, (5, 5));
    };
    ($name:ident, $kind:literal, $w:expr, $h:expr, $hp:expr, $hostile:expr, $burns:expr, $ranged:expr, $xp:expr) => {
        pub(crate) const $name: MobDefinition = MobDefinition {
            kind: $kind,
            width: $w,
            height: $h,
            step_height: 0.6,
            max_health: $hp,
            xp_reward: $xp,
            hostile: $hostile,
            burns_in_daylight: $burns,
            ranged: $ranged,
            explodes: false,
            neutral_in_daylight: false,
            neutral_until_provoked: false,
            hops_and_splits: false,
            attacks_hostiles: false,
            projectile: "minecraft:arrow",
            flies: false,
            beam: false,
        };
    };
}

// Zombie/skeleton/spider variants: same owner behaviour, own geometry,
// daylight rule and loot/attribute rows from the official bundle. Their
// signature effects live in `melee_signature_effect` /
// `ranged_signature_effect` below.
variant!(HUSK, "minecraft:husk", 0.6, 1.95, 20.0, true, false, false);
variant!(
    DROWNED,
    "minecraft:drowned",
    0.6,
    1.95,
    20.0,
    true,
    false,
    false
);
variant!(STRAY, "minecraft:stray", 0.6, 1.99, 20.0, true, true, true);
// Parched: desert skeleton variant (26.3). Not in the datapack
// `burn_in_daylight` tag, 16 health in attributes.json, weakness
// tipped arrows in its loot table (signature effect below).
variant!(
    PARCHED,
    "minecraft:parched",
    0.6,
    1.99,
    16.0,
    true,
    false,
    true
);
variant!(
    CAVE_SPIDER,
    "minecraft:cave_spider",
    0.7,
    0.5,
    12.0,
    true,
    false,
    false
);
variant!(
    WITHER_SKELETON,
    "minecraft:wither_skeleton",
    0.7,
    2.4,
    20.0,
    true,
    false,
    false
);

pub(crate) const ENDERMAN: MobDefinition = MobDefinition {
    kind: "minecraft:enderman",
    width: 0.6,
    height: 2.9,
    step_height: 0.6,
    max_health: 40.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: true,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

/// Medium slime (size 2): 1.04 × 1.04, health size². Death splits into
/// small (size 1) slimes; large (size 4) arrives with natural spawning
/// size rolls.
pub(crate) const SLIME: MobDefinition = MobDefinition {
    kind: "minecraft:slime",
    width: 1.04,
    height: 1.04,
    step_height: 0.6,
    max_health: 4.0,
    xp_reward: (2, 2),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: true,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const MAGMA_CUBE: MobDefinition = MobDefinition {
    kind: "minecraft:magma_cube",
    width: 1.04,
    height: 1.04,
    step_height: 0.6,
    max_health: 4.0,
    xp_reward: (2, 2),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: true,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

/// Sulfur cube (26.3, sulfur caves): slime-family hopper.
/// Absorbed-block content, archetype resolution, contact damage,
/// explosion fuse and buoyancy are modelled from the datapack
/// definitions; attribute modifiers/knockback powers, bucket and
/// item search are not yet. Geometry mirrors the medium slime,
/// health fallback is its real attributes.json default (20).
pub(crate) const SULFUR_CUBE: MobDefinition = MobDefinition {
    kind: "minecraft:sulfur_cube",
    width: 1.04,
    height: 1.04,
    step_height: 0.6,
    max_health: 20.0,
    xp_reward: (2, 2),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: true,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const IRON_GOLEM: MobDefinition = MobDefinition {
    kind: "minecraft:iron_golem",
    width: 1.4,
    height: 2.7,
    step_height: 0.6,
    max_health: 100.0,
    xp_reward: (0, 0),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: true,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

variant!(
    VILLAGER,
    "minecraft:villager",
    0.6,
    1.95,
    20.0,
    false,
    false,
    false,
    (0, 0)
);
variant!(
    WOLF,
    "minecraft:wolf",
    0.6,
    0.85,
    8.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    CAT,
    "minecraft:cat",
    0.6,
    0.7,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    HORSE,
    "minecraft:horse",
    1.4,
    1.6,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    SQUID,
    "minecraft:squid",
    0.8,
    0.8,
    10.0,
    false,
    false,
    false,
    (1, 3)
);

pub(crate) const BLAZE: MobDefinition = MobDefinition {
    kind: "minecraft:blaze",
    width: 0.6,
    height: 1.8,
    step_height: 0.6,
    max_health: 20.0,
    xp_reward: (10, 10),
    hostile: true,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:small_fireball",
    flies: true,
    beam: false,
};

pub(crate) const WITCH: MobDefinition = MobDefinition {
    kind: "minecraft:witch",
    width: 0.6,
    height: 1.95,
    step_height: 0.6,
    max_health: 26.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:potion",
    flies: false,
    beam: false,
};

macro_rules! flyer {
    ($name:ident, $kind:literal, $w:expr, $h:expr, $hp:expr, $hostile:expr, $xp:expr) => {
        pub(crate) const $name: MobDefinition = MobDefinition {
            kind: $kind,
            width: $w,
            height: $h,
            step_height: 0.6,
            max_health: $hp,
            xp_reward: $xp,
            hostile: $hostile,
            burns_in_daylight: false,
            ranged: false,
            explodes: false,
            neutral_in_daylight: false,
            neutral_until_provoked: false,
            hops_and_splits: false,
            attacks_hostiles: false,
            projectile: "minecraft:arrow",
            flies: true,
            beam: false,
        };
    };
}

flyer!(PHANTOM, "minecraft:phantom", 0.9, 0.5, 20.0, true, (5, 5));
flyer!(BAT, "minecraft:bat", 0.5, 0.9, 6.0, false, (0, 0));
flyer!(BEE, "minecraft:bee", 0.7, 0.6, 10.0, false, (1, 3));
flyer!(PARROT, "minecraft:parrot", 0.5, 0.9, 6.0, false, (1, 3));
flyer!(ALLAY, "minecraft:allay", 0.35, 0.6, 20.0, false, (0, 0));

// Illager/raid and monument families on the same owner behaviour;
// signature systems (evoker fangs/vex summoning, shulker homing bullet
// and shell, ravager charge) are later slices; the guardian beam is
// modelled below.
variant!(
    PILLAGER,
    "minecraft:pillager",
    0.6,
    1.95,
    24.0,
    true,
    false,
    true,
    (5, 5)
);
variant!(
    VINDICATOR,
    "minecraft:vindicator",
    0.6,
    1.95,
    24.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    EVOKER,
    "minecraft:evoker",
    0.6,
    1.95,
    24.0,
    true,
    false,
    false,
    (10, 10)
);
variant!(
    RAVAGER,
    "minecraft:ravager",
    1.95,
    2.2,
    100.0,
    true,
    false,
    false,
    (20, 20)
);
pub(crate) const GUARDIAN: MobDefinition = MobDefinition {
    kind: "minecraft:guardian",
    width: 0.85,
    height: 0.85,
    step_height: 0.6,
    max_health: 30.0,
    xp_reward: (10, 10),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: true,
};

pub(crate) const ELDER_GUARDIAN: MobDefinition = MobDefinition {
    kind: "minecraft:elder_guardian",
    width: 1.9975,
    height: 1.9975,
    step_height: 0.6,
    max_health: 80.0,
    xp_reward: (10, 10),
    hostile: true,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:arrow",
    flies: false,
    beam: true,
};
pub(crate) const SHULKER: MobDefinition = MobDefinition {
    kind: "minecraft:shulker",
    width: 1.0,
    height: 1.0,
    step_height: 0.6,
    max_health: 30.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:shulker_bullet",
    flies: false,
    beam: false,
};
flyer!(VEX, "minecraft:vex", 0.4, 0.8, 14.0, true, (5, 5));
variant!(
    SILVERFISH,
    "minecraft:silverfish",
    0.4,
    0.3,
    8.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    ENDERMITE,
    "minecraft:endermite",
    0.4,
    0.3,
    8.0,
    true,
    false,
    false,
    (3, 3)
);
variant!(
    WARDEN,
    "minecraft:warden",
    0.9,
    2.9,
    500.0,
    true,
    false,
    false,
    (5, 5)
);

// Remaining vanilla families on the generic owner (wander/chase only;
// signature behaviours are later slices). Aquatic kinds still use land
// steering until swimming exists.
variant!(
    COD,
    "minecraft:cod",
    0.5,
    0.3,
    3.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    SALMON,
    "minecraft:salmon",
    0.7,
    0.4,
    3.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    PUFFERFISH,
    "minecraft:pufferfish",
    0.7,
    0.7,
    3.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    TROPICAL_FISH,
    "minecraft:tropical_fish",
    0.5,
    0.4,
    3.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    DOLPHIN,
    "minecraft:dolphin",
    0.9,
    0.6,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    TURTLE,
    "minecraft:turtle",
    1.2,
    0.4,
    30.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    AXOLOTL,
    "minecraft:axolotl",
    0.75,
    0.42,
    14.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    FROG,
    "minecraft:frog",
    0.5,
    0.5,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    GOAT,
    "minecraft:goat",
    0.9,
    1.3,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    LLAMA,
    "minecraft:llama",
    0.9,
    1.87,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    DONKEY,
    "minecraft:donkey",
    1.4,
    1.5,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    MULE,
    "minecraft:mule",
    1.4,
    1.6,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    CAMEL,
    "minecraft:camel",
    0.9,
    2.375,
    32.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    SNIFFER,
    "minecraft:sniffer",
    1.9,
    1.75,
    14.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    ARMADILLO,
    "minecraft:armadillo",
    0.7,
    0.65,
    12.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    OCELOT,
    "minecraft:ocelot",
    0.6,
    0.7,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    FOX,
    "minecraft:fox",
    0.6,
    0.7,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    PANDA,
    "minecraft:panda",
    1.3,
    1.25,
    20.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    POLAR_BEAR,
    "minecraft:polar_bear",
    1.4,
    1.4,
    30.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    RABBIT,
    "minecraft:rabbit",
    0.4,
    0.5,
    3.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    MOOSHROOM,
    "minecraft:mooshroom",
    0.9,
    1.4,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    GLOW_SQUID,
    "minecraft:glow_squid",
    0.8,
    0.8,
    10.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    STRIDER,
    "minecraft:strider",
    0.9,
    1.7,
    20.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    HOGLIN,
    "minecraft:hoglin",
    1.4,
    1.4,
    40.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    ZOGLIN,
    "minecraft:zoglin",
    1.4,
    1.4,
    40.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    PIGLIN,
    "minecraft:piglin",
    0.6,
    1.95,
    16.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    PIGLIN_BRUTE,
    "minecraft:piglin_brute",
    0.6,
    1.95,
    50.0,
    true,
    false,
    false,
    (5, 5)
);
pub(crate) const BREEZE: MobDefinition = MobDefinition {
    kind: "minecraft:breeze",
    width: 0.6,
    height: 1.77,
    step_height: 0.6,
    max_health: 30.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:wind_charge",
    flies: false,
    beam: false,
};
variant!(
    BOGGED,
    "minecraft:bogged",
    0.6,
    1.99,
    16.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    CREAKING,
    "minecraft:creaking",
    0.9,
    2.7,
    1.0,
    true,
    false,
    false,
    (5, 5)
);
flyer!(
    HAPPY_GHAST,
    "minecraft:happy_ghast",
    4.0,
    4.0,
    20.0,
    false,
    (1, 3)
);
// Nautili: 15 health from the attribute bundle; dimensions are
// the vanilla 0.875 x 0.95 (not in the server bundle, unverified).
variant!(
    NAUTILUS,
    "minecraft:nautilus",
    0.875,
    0.95,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    ZOMBIE_NAUTILUS,
    "minecraft:zombie_nautilus",
    0.875,
    0.95,
    15.0,
    false,
    true,
    false,
    (1, 3)
);

pub(crate) const GHAST: MobDefinition = MobDefinition {
    kind: "minecraft:ghast",
    width: 4.0,
    height: 4.0,
    step_height: 0.6,
    max_health: 10.0,
    xp_reward: (5, 5),
    hostile: true,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: false,
    projectile: "minecraft:fireball",
    flies: true,
    beam: false,
};

variant!(
    ZOMBIFIED_PIGLIN,
    "minecraft:zombified_piglin",
    0.6,
    1.95,
    20.0,
    true,
    false,
    false,
    (5, 5)
);

flyer!(
    ENDER_DRAGON,
    "minecraft:ender_dragon",
    16.0,
    8.0,
    200.0,
    true,
    (12000, 12000)
);
flyer!(WITHER, "minecraft:wither", 0.9, 3.5, 300.0, true, (50, 50));

variant!(
    ILLUSIONER,
    "minecraft:illusioner",
    0.6,
    1.95,
    32.0,
    true,
    false,
    true,
    (5, 5)
);
variant!(
    GIANT,
    "minecraft:giant",
    3.6,
    12.0,
    100.0,
    true,
    false,
    false,
    (5, 5)
);
variant!(
    ZOMBIE_VILLAGER,
    "minecraft:zombie_villager",
    0.6,
    1.95,
    20.0,
    true,
    true,
    false,
    (5, 5)
);
variant!(
    WANDERING_TRADER,
    "minecraft:wandering_trader",
    0.6,
    1.95,
    20.0,
    false,
    false,
    false,
    (0, 0)
);
variant!(
    TRADER_LLAMA,
    "minecraft:trader_llama",
    0.9,
    1.87,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    SKELETON_HORSE,
    "minecraft:skeleton_horse",
    1.4,
    1.6,
    15.0,
    false,
    false,
    false,
    (1, 3)
);
variant!(
    ZOMBIE_HORSE,
    "minecraft:zombie_horse",
    1.4,
    1.6,
    15.0,
    false,
    false,
    false,
    (1, 3)
);

pub(crate) const COPPER_GOLEM: MobDefinition = MobDefinition {
    kind: "minecraft:copper_golem",
    width: 0.49,
    height: 0.98,
    step_height: 0.6,
    max_health: 12.0,
    xp_reward: (1, 3),
    hostile: false,
    burns_in_daylight: false,
    ranged: false,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: true,
    projectile: "minecraft:arrow",
    flies: false,
    beam: false,
};

pub(crate) const SNOW_GOLEM: MobDefinition = MobDefinition {
    kind: "minecraft:snow_golem",
    width: 0.7,
    height: 1.9,
    step_height: 0.6,
    max_health: 4.0,
    xp_reward: (0, 0),
    hostile: false,
    burns_in_daylight: false,
    ranged: true,
    explodes: false,
    neutral_in_daylight: false,
    neutral_until_provoked: false,
    hops_and_splits: false,
    attacks_hostiles: true,
    projectile: "minecraft:snowball",
    flies: false,
    beam: false,
};

fn boat_definition(kind: &'static str) -> MobDefinition {
    MobDefinition {
        kind,
        width: 1.375,
        height: 0.5625,
        step_height: 0.0,
        max_health: 40.0,
        xp_reward: (0, 0),
        hostile: false,
        burns_in_daylight: false,
        ranged: false,
        explodes: false,
        neutral_in_daylight: false,
        neutral_until_provoked: false,
        hops_and_splits: false,
        attacks_hostiles: false,
        projectile: "minecraft:arrow",
        flies: false,
        beam: false,
    }
}

fn minecart_definition(kind: &'static str) -> MobDefinition {
    MobDefinition {
        kind,
        width: 0.98,
        height: 0.7,
        step_height: 0.0,
        max_health: 40.0,
        xp_reward: (0, 0),
        hostile: false,
        burns_in_daylight: false,
        ranged: false,
        explodes: false,
        neutral_in_daylight: false,
        neutral_until_provoked: false,
        hops_and_splits: false,
        attacks_hostiles: false,
        projectile: "minecraft:arrow",
        flies: false,
        beam: false,
    }
}

pub(crate) fn definition(kind: &str) -> Option<MobDefinition> {
    match kind {
        "minecraft:zombie" => Some(ZOMBIE),
        "minecraft:cow" => Some(COW),
        "minecraft:pig" => Some(PIG),
        "minecraft:sheep" => Some(SHEEP),
        "minecraft:skeleton" => Some(SKELETON),
        "minecraft:chicken" => Some(CHICKEN),
        "minecraft:creeper" => Some(CREEPER),
        "minecraft:spider" => Some(SPIDER),
        "minecraft:husk" => Some(HUSK),
        "minecraft:drowned" => Some(DROWNED),
        "minecraft:stray" => Some(STRAY),
        "minecraft:parched" => Some(PARCHED),
        "minecraft:cave_spider" => Some(CAVE_SPIDER),
        "minecraft:wither_skeleton" => Some(WITHER_SKELETON),
        "minecraft:enderman" => Some(ENDERMAN),
        "minecraft:slime" => Some(SLIME),
        "minecraft:magma_cube" => Some(MAGMA_CUBE),
        "minecraft:sulfur_cube" => Some(SULFUR_CUBE),
        "minecraft:iron_golem" => Some(IRON_GOLEM),
        "minecraft:villager" => Some(VILLAGER),
        "minecraft:wolf" => Some(WOLF),
        "minecraft:cat" => Some(CAT),
        "minecraft:horse" => Some(HORSE),
        "minecraft:squid" => Some(SQUID),
        "minecraft:blaze" => Some(BLAZE),
        "minecraft:witch" => Some(WITCH),
        "minecraft:phantom" => Some(PHANTOM),
        "minecraft:bat" => Some(BAT),
        "minecraft:bee" => Some(BEE),
        "minecraft:parrot" => Some(PARROT),
        "minecraft:allay" => Some(ALLAY),
        "minecraft:pillager" => Some(PILLAGER),
        "minecraft:vindicator" => Some(VINDICATOR),
        "minecraft:evoker" => Some(EVOKER),
        "minecraft:ravager" => Some(RAVAGER),
        "minecraft:guardian" => Some(GUARDIAN),
        "minecraft:elder_guardian" => Some(ELDER_GUARDIAN),
        "minecraft:shulker" => Some(SHULKER),
        "minecraft:vex" => Some(VEX),
        "minecraft:silverfish" => Some(SILVERFISH),
        "minecraft:endermite" => Some(ENDERMITE),
        "minecraft:warden" => Some(WARDEN),
        "minecraft:cod" => Some(COD),
        "minecraft:salmon" => Some(SALMON),
        "minecraft:pufferfish" => Some(PUFFERFISH),
        "minecraft:tropical_fish" => Some(TROPICAL_FISH),
        "minecraft:dolphin" => Some(DOLPHIN),
        "minecraft:turtle" => Some(TURTLE),
        "minecraft:axolotl" => Some(AXOLOTL),
        "minecraft:frog" => Some(FROG),
        "minecraft:goat" => Some(GOAT),
        "minecraft:llama" => Some(LLAMA),
        "minecraft:donkey" => Some(DONKEY),
        "minecraft:mule" => Some(MULE),
        "minecraft:camel" => Some(CAMEL),
        "minecraft:sniffer" => Some(SNIFFER),
        "minecraft:armadillo" => Some(ARMADILLO),
        "minecraft:ocelot" => Some(OCELOT),
        "minecraft:fox" => Some(FOX),
        "minecraft:panda" => Some(PANDA),
        "minecraft:polar_bear" => Some(POLAR_BEAR),
        "minecraft:rabbit" => Some(RABBIT),
        "minecraft:mooshroom" => Some(MOOSHROOM),
        "minecraft:glow_squid" => Some(GLOW_SQUID),
        "minecraft:strider" => Some(STRIDER),
        "minecraft:hoglin" => Some(HOGLIN),
        "minecraft:zoglin" => Some(ZOGLIN),
        "minecraft:piglin" => Some(PIGLIN),
        "minecraft:piglin_brute" => Some(PIGLIN_BRUTE),
        "minecraft:breeze" => Some(BREEZE),
        "minecraft:bogged" => Some(BOGGED),
        "minecraft:creaking" => Some(CREAKING),
        "minecraft:happy_ghast" => Some(HAPPY_GHAST),
        "minecraft:nautilus" => Some(NAUTILUS),
        "minecraft:zombie_nautilus" => Some(ZOMBIE_NAUTILUS),
        "minecraft:ghast" => Some(GHAST),
        "minecraft:zombified_piglin" => Some(ZOMBIFIED_PIGLIN),
        "minecraft:ender_dragon" => Some(ENDER_DRAGON),
        "minecraft:wither" => Some(WITHER),
        "minecraft:illusioner" => Some(ILLUSIONER),
        "minecraft:giant" => Some(GIANT),
        "minecraft:zombie_villager" => Some(ZOMBIE_VILLAGER),
        "minecraft:wandering_trader" => Some(WANDERING_TRADER),
        "minecraft:trader_llama" => Some(TRADER_LLAMA),
        "minecraft:skeleton_horse" => Some(SKELETON_HORSE),
        "minecraft:zombie_horse" => Some(ZOMBIE_HORSE),
        "minecraft:copper_golem" => Some(COPPER_GOLEM),
        "minecraft:snow_golem" => Some(SNOW_GOLEM),
        "minecraft:oak_boat" => Some(boat_definition("minecraft:oak_boat")),
        "minecraft:spruce_boat" => Some(boat_definition("minecraft:spruce_boat")),
        "minecraft:birch_boat" => Some(boat_definition("minecraft:birch_boat")),
        "minecraft:jungle_boat" => Some(boat_definition("minecraft:jungle_boat")),
        "minecraft:acacia_boat" => Some(boat_definition("minecraft:acacia_boat")),
        "minecraft:dark_oak_boat" => Some(boat_definition("minecraft:dark_oak_boat")),
        "minecraft:mangrove_boat" => Some(boat_definition("minecraft:mangrove_boat")),
        "minecraft:cherry_boat" => Some(boat_definition("minecraft:cherry_boat")),
        "minecraft:pale_oak_boat" => Some(boat_definition("minecraft:pale_oak_boat")),
        "minecraft:oak_chest_boat" => Some(boat_definition("minecraft:oak_chest_boat")),
        "minecraft:spruce_chest_boat" => Some(boat_definition("minecraft:spruce_chest_boat")),
        "minecraft:birch_chest_boat" => Some(boat_definition("minecraft:birch_chest_boat")),
        "minecraft:jungle_chest_boat" => Some(boat_definition("minecraft:jungle_chest_boat")),
        "minecraft:acacia_chest_boat" => Some(boat_definition("minecraft:acacia_chest_boat")),
        "minecraft:dark_oak_chest_boat" => Some(boat_definition("minecraft:dark_oak_chest_boat")),
        "minecraft:mangrove_chest_boat" => Some(boat_definition("minecraft:mangrove_chest_boat")),
        "minecraft:cherry_chest_boat" => Some(boat_definition("minecraft:cherry_chest_boat")),
        "minecraft:pale_oak_chest_boat" => Some(boat_definition("minecraft:pale_oak_chest_boat")),
        "minecraft:bamboo_raft" => Some(boat_definition("minecraft:bamboo_raft")),
        "minecraft:bamboo_chest_raft" => Some(boat_definition("minecraft:bamboo_chest_raft")),
        "minecraft:minecart" => Some(minecart_definition("minecraft:minecart")),
        "minecraft:chest_minecart" => Some(minecart_definition("minecraft:chest_minecart")),
        "minecraft:furnace_minecart" => Some(minecart_definition("minecraft:furnace_minecart")),
        "minecraft:tnt_minecart" => Some(minecart_definition("minecraft:tnt_minecart")),
        "minecraft:hopper_minecart" => Some(minecart_definition("minecraft:hopper_minecart")),
        "minecraft:spawner_minecart" => Some(minecart_definition("minecraft:spawner_minecart")),
        "minecraft:command_block_minecart" => {
            Some(minecart_definition("minecraft:command_block_minecart"))
        }
        _ => None,
    }
}

/// Signature status effect a melee hit carries, per the reference
/// `doHurtTarget` overrides: cave spider poisons on normal/hard, husk
/// hungers for 140 ticks per difficulty point (local difficulty is not
/// modelled yet, so the world difficulty stands in), wither skeleton
/// withers. Returns (effect name, duration ticks, amplifier).
/// `#minecraft:wither_friends`: the undead a wither takes no damage
/// from (`WitherBoss.hurtServer`), other withers included.
pub(crate) fn is_wither_friend(kind: &str) -> bool {
    matches!(
        kind,
        "minecraft:zombie"
            | "minecraft:husk"
            | "minecraft:drowned"
            | "minecraft:zombie_villager"
            | "minecraft:skeleton"
            | "minecraft:stray"
            | "minecraft:bogged"
            | "minecraft:parched"
            | "minecraft:wither_skeleton"
            | "minecraft:phantom"
            | "minecraft:zombified_piglin"
            | "minecraft:zoglin"
            | "minecraft:wither"
            | "minecraft:zombie_horse"
            | "minecraft:skeleton_horse"
    )
}

pub(crate) fn melee_signature_effect(
    kind: &str,
    difficulty: i32,
) -> Option<(&'static str, i32, i32)> {
    match kind {
        "minecraft:cave_spider" if difficulty >= 2 => Some((
            "minecraft:poison",
            if difficulty == 2 { 140 } else { 300 },
            0,
        )),
        "minecraft:husk" if difficulty > 0 => Some(("minecraft:hunger", 140 * difficulty, 0)),
        "minecraft:wither_skeleton" => Some(("minecraft:wither", 200, 0)),
        // Bee sting: poison 10s normal, 18s hard.
        "minecraft:bee" if difficulty >= 2 => Some((
            "minecraft:poison",
            if difficulty == 2 { 200 } else { 360 },
            0,
        )),
        _ => None,
    }
}

/// Witch potion choice (`Witch.performRangedAttack`): slowness at
/// range, poison on healthy targets, weakness up close (25% roll),
/// else harming. Splash durations are 3/4 of the bottled effect.
/// Returns (instant damage, carried effect).
pub(crate) fn witch_potion(
    distance: f64,
    target_health: f32,
    has_slowness: bool,
    has_poison: bool,
    has_weakness: bool,
    weakness_roll: f64,
) -> (f32, Option<(&'static str, i32, i32)>) {
    if distance >= 8.0 && !has_slowness {
        (0.0, Some(("minecraft:slowness", 1350, 0)))
    } else if target_health >= 8.0 && !has_poison {
        (0.0, Some(("minecraft:poison", 675, 0)))
    } else if distance <= 3.0 && !has_weakness && weakness_roll < 0.25 {
        (0.0, Some(("minecraft:weakness", 1350, 0)))
    } else {
        (6.0, None)
    }
}

/// Signature effect a ranged family's projectile carries on hit: stray
/// arrows slow, bogged arrows poison (reference `performRangedAttack`).
pub(crate) fn ranged_signature_effect(kind: &str) -> Option<(&'static str, i32, i32)> {
    match kind {
        "minecraft:stray" => Some(("minecraft:slowness", 600, 0)),
        "minecraft:bogged" => Some(("minecraft:poison", 100, 0)),
        // Weakness tipped arrows; duration confirmed against the
        // official 26.3 server jar (`Parched.getArrow`: weakness 600).
        "minecraft:parched" => Some(("minecraft:weakness", 600, 0)),
        "minecraft:shulker" => Some(("minecraft:levitation", 200, 0)),
        _ => None,
    }
}

/// Villager professions with a signature trade, in deterministic
/// assignment order (job-site assignment is a later slice).
pub(crate) const VILLAGER_PROFESSIONS: [&str; 13] = [
    "minecraft:farmer",
    "minecraft:librarian",
    "minecraft:cleric",
    "minecraft:armorer",
    "minecraft:butcher",
    "minecraft:fisherman",
    "minecraft:fletcher",
    "minecraft:leatherworker",
    "minecraft:mason",
    "minecraft:shepherd",
    "minecraft:toolsmith",
    "minecraft:weaponsmith",
    "minecraft:cartographer",
];

/// Deterministic profession for a fresh villager until job sites assign
/// one; stable for a given UUID so restarts do not reshuffle trades.
pub(crate) fn villager_profession_for(uuid: u128) -> &'static str {
    VILLAGER_PROFESSIONS[(uuid % 13) as usize]
}

/// `Panda.Gene.getRandom` over a 0..16 roll (main reference table).
pub(crate) fn panda_gene(roll: i32) -> u8 {
    match roll {
        0 => 1,
        1 => 2,
        2 => 3,
        4 => 6,
        r if r < 9 => 5,
        r if r < 11 => 4,
        _ => 0,
    }
}

/// `Panda.Gene.getSerializedName` by id, for `MainGene`/`HiddenGene` NBT.
pub(crate) fn panda_gene_name(gene: u8) -> &'static str {
    [
        "normal",
        "lazy",
        "worried",
        "playful",
        "brown",
        "weak",
        "aggressive",
    ][usize::from(gene.min(6))]
}

/// `Panda.Gene.getVariantFromGenes`: brown (4) and weak (5) are
/// recessive — they only show when both genes match, otherwise the
/// panda looks normal; every other main gene is dominant.
pub(crate) fn panda_variant(main: u8, hidden: u8) -> u8 {
    if matches!(main, 4 | 5) && main != hidden {
        0
    } else {
        main.min(6)
    }
}

pub(crate) fn panda_gene_from_name(name: &str) -> u8 {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    (0..=6)
        .find(|gene| panda_gene_name(*gene) == name)
        .unwrap_or(0)
}

/// Vanilla villager level thresholds (XP total to reach levels 1..=5).
pub(crate) const VILLAGER_LEVEL_XP: [i32; 5] = [0, 10, 70, 150, 250];

/// One merchant offer: costs and result by item name, the vanilla
/// `maxUses` before restock and the villager XP one trade earns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TradeOffer {
    pub(crate) cost_a: (&'static str, i32),
    pub(crate) cost_b: Option<(&'static str, i32)>,
    pub(crate) result: (&'static str, i32),
    pub(crate) max_uses: i32,
    pub(crate) xp: i32,
}

const fn offer(
    cost_a: (&'static str, i32),
    result: (&'static str, i32),
    max_uses: i32,
    xp: i32,
) -> TradeOffer {
    TradeOffer {
        cost_a,
        cost_b: None,
        result,
        max_uses,
        xp,
    }
}

/// Offers unlocked at `level` for a profession: two per level, in the
/// vanilla shape (buy the profession's goods for emeralds, sell its raw
/// material for emeralds). Deterministic per profession until the data
/// pack trade tables land; counts follow the vanilla tables' scale.
pub(crate) fn villager_offers(profession: &str, level: u8) -> Vec<TradeOffer> {
    use offer as o;
    let e = "minecraft:emerald";
    let all: [TradeOffer; 10] = match profession {
        "minecraft:farmer" => [
            o(("minecraft:wheat", 20), (e, 1), 16, 2),
            o((e, 1), ("minecraft:bread", 6), 16, 1),
            o(("minecraft:carrot", 22), (e, 1), 16, 5),
            o((e, 1), ("minecraft:pumpkin_pie", 4), 12, 5),
            o(("minecraft:potato", 26), (e, 1), 16, 10),
            o((e, 1), ("minecraft:apple", 4), 12, 10),
            o(("minecraft:beetroot", 15), (e, 1), 16, 15),
            o((e, 3), ("minecraft:cookie", 18), 12, 15),
            o(("minecraft:melon", 4), (e, 1), 16, 30),
            o((e, 3), ("minecraft:cake", 1), 12, 30),
        ],
        "minecraft:librarian" => [
            o(("minecraft:paper", 24), (e, 1), 16, 2),
            o((e, 9), ("minecraft:bookshelf", 1), 12, 1),
            o(("minecraft:book", 4), (e, 1), 16, 5),
            o((e, 1), ("minecraft:lantern", 1), 12, 5),
            o(("minecraft:ink_sac", 5), (e, 1), 16, 10),
            o((e, 1), ("minecraft:glass", 4), 12, 10),
            o(("minecraft:writable_book", 2), (e, 1), 16, 15),
            o((e, 5), ("minecraft:clock", 1), 12, 15),
            o(("minecraft:compass", 1), (e, 1), 16, 30),
            o((e, 20), ("minecraft:name_tag", 1), 12, 30),
        ],
        "minecraft:cleric" => [
            o(("minecraft:rotten_flesh", 32), (e, 1), 16, 2),
            o((e, 1), ("minecraft:redstone", 2), 12, 1),
            o(("minecraft:gold_ingot", 3), (e, 1), 16, 5),
            o((e, 1), ("minecraft:lapis_lazuli", 1), 12, 5),
            o(("minecraft:rabbit_foot", 2), (e, 1), 16, 10),
            o((e, 5), ("minecraft:glowstone", 1), 12, 10),
            o(("minecraft:scute", 4), (e, 1), 16, 15),
            o((e, 5), ("minecraft:ender_pearl", 1), 12, 15),
            o(("minecraft:nether_wart", 22), (e, 1), 16, 30),
            o((e, 3), ("minecraft:experience_bottle", 1), 12, 30),
        ],
        "minecraft:armorer" => [
            o(("minecraft:coal", 15), (e, 1), 16, 2),
            o((e, 5), ("minecraft:iron_helmet", 1), 12, 1),
            o(("minecraft:iron_ingot", 4), (e, 1), 16, 5),
            o((e, 9), ("minecraft:iron_chestplate", 1), 12, 5),
            o(("minecraft:lava_bucket", 1), (e, 1), 16, 10),
            o((e, 4), ("minecraft:chainmail_boots", 1), 12, 10),
            o(("minecraft:diamond", 1), (e, 1), 16, 15),
            o((e, 12), ("minecraft:diamond_leggings", 1), 12, 15),
            o(("minecraft:flint", 24), (e, 1), 16, 30),
            o((e, 16), ("minecraft:diamond_chestplate", 1), 12, 30),
        ],
        "minecraft:butcher" => [
            o(("minecraft:chicken", 14), (e, 1), 16, 2),
            o((e, 1), ("minecraft:cooked_porkchop", 5), 16, 1),
            o(("minecraft:rabbit", 4), (e, 1), 16, 5),
            o((e, 1), ("minecraft:cooked_chicken", 8), 16, 5),
            o(("minecraft:porkchop", 7), (e, 1), 16, 10),
            o((e, 1), ("minecraft:cooked_rabbit", 4), 16, 10),
            o(("minecraft:beef", 10), (e, 1), 16, 15),
            o((e, 1), ("minecraft:cooked_beef", 3), 16, 15),
            o(("minecraft:sweet_berries", 10), (e, 1), 16, 30),
            o((e, 1), ("minecraft:dried_kelp_block", 1), 16, 30),
        ],
        "minecraft:fisherman" => [
            o(("minecraft:string", 20), (e, 1), 16, 2),
            o((e, 1), ("minecraft:cooked_cod", 6), 16, 1),
            o(("minecraft:cod", 15), (e, 1), 16, 5),
            o((e, 1), ("minecraft:cooked_salmon", 6), 16, 5),
            o(("minecraft:salmon", 13), (e, 1), 16, 10),
            o((e, 3), ("minecraft:fishing_rod", 1), 12, 10),
            o(("minecraft:tropical_fish", 6), (e, 1), 16, 15),
            o((e, 4), ("minecraft:campfire", 1), 12, 15),
            o(("minecraft:pufferfish", 4), (e, 1), 16, 30),
            o((e, 1), ("minecraft:boat", 1), 12, 30),
        ],
        "minecraft:fletcher" => [
            o(("minecraft:stick", 32), (e, 1), 16, 2),
            o((e, 1), ("minecraft:arrow", 16), 16, 1),
            o(("minecraft:flint", 26), (e, 1), 16, 5),
            o((e, 2), ("minecraft:bow", 1), 12, 5),
            o(("minecraft:string", 14), (e, 1), 16, 10),
            o((e, 3), ("minecraft:crossbow", 1), 12, 10),
            o(("minecraft:feather", 24), (e, 1), 16, 15),
            o((e, 5), ("minecraft:tipped_arrow", 5), 12, 15),
            o(("minecraft:gravel", 10), (e, 1), 16, 30),
            o((e, 8), ("minecraft:spectral_arrow", 5), 12, 30),
        ],
        "minecraft:leatherworker" => [
            o(("minecraft:leather", 6), (e, 1), 16, 2),
            o((e, 3), ("minecraft:leather_leggings", 1), 12, 1),
            o(("minecraft:flint", 26), (e, 1), 16, 5),
            o((e, 5), ("minecraft:leather_chestplate", 1), 12, 5),
            o(("minecraft:rabbit_hide", 9), (e, 1), 16, 10),
            o((e, 4), ("minecraft:leather_helmet", 1), 12, 10),
            o(("minecraft:scute", 4), (e, 1), 16, 15),
            o((e, 6), ("minecraft:saddle", 1), 12, 15),
            o(("minecraft:leather", 6), (e, 1), 16, 30),
            o((e, 8), ("minecraft:leather_horse_armor", 1), 12, 30),
        ],
        "minecraft:mason" => [
            o(("minecraft:clay_ball", 10), (e, 1), 16, 2),
            o((e, 1), ("minecraft:brick", 10), 16, 1),
            o(("minecraft:stone", 20), (e, 1), 16, 5),
            o((e, 1), ("minecraft:chiseled_stone_bricks", 4), 16, 5),
            o(("minecraft:granite", 16), (e, 1), 16, 10),
            o((e, 1), ("minecraft:polished_andesite", 4), 16, 10),
            o(("minecraft:andesite", 16), (e, 1), 16, 15),
            o((e, 1), ("minecraft:dripstone_block", 4), 16, 15),
            o(("minecraft:quartz", 12), (e, 1), 16, 30),
            o((e, 1), ("minecraft:terracotta", 1), 16, 30),
        ],
        "minecraft:shepherd" => [
            o(("minecraft:white_wool", 18), (e, 1), 16, 2),
            o((e, 2), ("minecraft:shears", 1), 12, 1),
            o(("minecraft:white_dye", 12), (e, 1), 16, 5),
            o((e, 1), ("minecraft:white_wool", 1), 16, 5),
            o(("minecraft:orange_dye", 12), (e, 1), 16, 10),
            o((e, 1), ("minecraft:orange_carpet", 4), 16, 10),
            o(("minecraft:magenta_dye", 12), (e, 1), 16, 15),
            o((e, 3), ("minecraft:white_bed", 1), 12, 15),
            o(("minecraft:pink_dye", 12), (e, 1), 16, 30),
            o((e, 4), ("minecraft:painting", 3), 12, 30),
        ],
        "minecraft:toolsmith" => [
            o(("minecraft:coal", 15), (e, 1), 16, 2),
            o((e, 1), ("minecraft:stone_axe", 1), 12, 1),
            o(("minecraft:iron_ingot", 4), (e, 1), 16, 5),
            o((e, 4), ("minecraft:iron_pickaxe", 1), 12, 5),
            o(("minecraft:flint", 30), (e, 1), 16, 10),
            o((e, 5), ("minecraft:iron_shovel", 1), 12, 10),
            o(("minecraft:diamond", 1), (e, 1), 16, 15),
            o((e, 13), ("minecraft:diamond_pickaxe", 1), 12, 15),
            o(("minecraft:gold_ingot", 3), (e, 1), 16, 30),
            o((e, 14), ("minecraft:diamond_axe", 1), 12, 30),
        ],
        "minecraft:weaponsmith" => [
            o(("minecraft:coal", 15), (e, 1), 16, 2),
            o((e, 3), ("minecraft:iron_axe", 1), 12, 1),
            o(("minecraft:iron_ingot", 4), (e, 1), 16, 5),
            o((e, 7), ("minecraft:iron_sword", 1), 12, 5),
            o(("minecraft:flint", 24), (e, 1), 16, 10),
            o((e, 36), ("minecraft:bell", 1), 12, 10),
            o(("minecraft:diamond", 1), (e, 1), 16, 15),
            o((e, 13), ("minecraft:diamond_sword", 1), 12, 15),
            o(("minecraft:gold_ingot", 3), (e, 1), 16, 30),
            o((e, 12), ("minecraft:diamond_axe", 1), 12, 30),
        ],
        _ => [
            // cartographer and any unknown profession
            o(("minecraft:paper", 24), (e, 1), 16, 2),
            o((e, 7), ("minecraft:map", 1), 12, 1),
            o(("minecraft:glass_pane", 11), (e, 1), 16, 5),
            o((e, 3), ("minecraft:compass", 1), 12, 5),
            o(("minecraft:compass", 1), (e, 1), 16, 10),
            o((e, 14), ("minecraft:ocean_monument_map", 1), 12, 10),
            o(("minecraft:paper", 24), (e, 1), 16, 15),
            o((e, 14), ("minecraft:woodland_mansion_map", 1), 12, 15),
            o(("minecraft:glass_pane", 11), (e, 1), 16, 30),
            o((e, 8), ("minecraft:globe_banner_pattern", 1), 12, 30),
        ],
    };
    let unlocked = usize::from(level.clamp(1, 5)) * 2;
    all.into_iter().take(unlocked).collect()
}

/// Wandering trader offers (emerald for exotic goods, vanilla shape).
pub(crate) fn wandering_trader_offers() -> Vec<TradeOffer> {
    use offer as o;
    let e = "minecraft:emerald";
    vec![
        o((e, 1), ("minecraft:fern", 1), 12, 1),
        o((e, 1), ("minecraft:glowstone", 1), 12, 1),
        o((e, 1), ("minecraft:kelp", 1), 12, 1),
        o((e, 1), ("minecraft:sea_pickle", 1), 12, 1),
        o((e, 3), ("minecraft:nautilus_shell", 1), 12, 1),
        o((e, 5), ("minecraft:blue_ice", 1), 12, 1),
        o((e, 1), ("minecraft:pumpkin", 1), 4, 1),
        o((e, 1), ("minecraft:packed_ice", 1), 6, 1),
        o((e, 2), ("minecraft:podzol", 3), 12, 1),
        o((e, 1), ("minecraft:acacia_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:birch_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:dark_oak_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:jungle_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:oak_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:spruce_sapling", 1), 8, 1),
        o((e, 1), ("minecraft:allium", 1), 12, 1),
        o((e, 1), ("minecraft:azure_bluet", 1), 12, 1),
        o((e, 1), ("minecraft:cornflower", 1), 12, 1),
        o((e, 1), ("minecraft:lily_of_the_valley", 1), 12, 1),
        o((e, 1), ("minecraft:orange_tulip", 1), 12, 1),
        o((e, 1), ("minecraft:oxeye_daisy", 1), 12, 1),
        o((e, 1), ("minecraft:pink_tulip", 1), 12, 1),
        o((e, 1), ("minecraft:poppy", 1), 12, 1),
        o((e, 1), ("minecraft:red_tulip", 1), 12, 1),
        o((e, 1), ("minecraft:white_tulip", 1), 12, 1),
        o((e, 1), ("minecraft:dandelion", 1), 12, 1),
        o((e, 1), ("minecraft:pointed_dripstone", 1), 8, 1),
        o((e, 1), ("minecraft:rooted_dirt", 2), 12, 1),
        o((e, 1), ("minecraft:moss_block", 2), 12, 1),
        o((e, 2), ("minecraft:dripstone_block", 1), 12, 1),
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MobEntity {
    pub(crate) id: i32,
    pub(crate) uuid: u128,
    pub(crate) kind: String,
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) position: [f64; 3],
    pub(crate) velocity: [f64; 3],
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) health: f32,
    pub(crate) max_health: f32,
    pub(crate) on_ground: bool,
    pub(crate) age_ticks: u64,
    /// Vanilla hurt cooldown (`invulnerableTime`): a fresh hit sets it to
    /// 20; while it is above 10 only the excess over `last_hurt` applies.
    pub(crate) invulnerable_time: i32,
    pub(crate) last_hurt: f32,
    /// Ticks until the mob may melee again (vanilla attack cooldown 20).
    pub(crate) attack_cooldown: i32,
    /// Horizontal movement was clipped by collision last tick; the AI
    /// steers a jump from this, like a one-block step it cannot take.
    pub(crate) blocked_horizontal: bool,
    /// Remaining fire ticks; burning mobs take fire damage in the tick.
    pub(crate) fire_ticks: i32,
    /// `PersistenceRequired`: spawn-egg/named mobs never despawn.
    pub(crate) persistent: bool,
    /// `IronGolem.PlayerCreated`: built by a player from blocks; such a
    /// golem never attacks players (`IronGolem.canAttack`).
    pub(crate) player_created: bool,
    /// Creeper fuse progress (`swell`); explodes at `CREEPER_MAX_SWELL`.
    pub(crate) swell: i32,
    /// Current pathfinding waypoints (block cells, start first), refreshed
    /// by the shared tick's pre-pass; empty means straight-line steering.
    pub(crate) path: Vec<[i32; 3]>,
    /// Provoked neutral (enderman): hunts until death or despawn.
    pub(crate) aggro: bool,
    /// Age tick until which a hurt passive flees (panic goal).
    pub(crate) frightened_until: u64,
    /// Fox `SleepGoal` countdown after waking (age tick).
    pub(crate) sleep_cooldown_until: u64,
    /// Age tick until which a fed adult is in love mode (breeding).
    pub(crate) love_until: u64,
    pub(crate) love_caused_by: Option<i32>,
    pub(crate) leashed_to: Option<i32>,
    pub(crate) baby: bool,
    /// Feet in water this tick (set by the shared tick pre-pass).
    pub(crate) in_water: bool,
    /// Remaining air ticks before drowning damage (vanilla 300).
    pub(crate) air: i32,
    pub(crate) fall_distance: f64,
    /// Sheep sheared of its wool; regrows only by eating grass
    /// (`EatBlockGoal` -> `Sheep.ate`), as vanilla.
    pub(crate) sheared: bool,
    /// Age tick until which a sheep's `EatBlockGoal` runs (40 ticks,
    /// head down via entity event 10); 0 = not eating. Runtime only.
    pub(crate) eat_until: u64,
    /// Iron golem `OfferFlowerGoal` window end (age tick, 400 ticks)
    /// and the villager/copper golem being offered to. Runtime only.
    pub(crate) offer_until: u64,
    pub(crate) offer_target: Option<i32>,
    /// Rabbit `RaidGardenGoal`: farmland cell under the ripe carrots
    /// being raided, when the goal may search again, when the current
    /// raid started, and `moreCarrotTicks` as an age-tick deadline.
    /// Runtime only.
    pub(crate) raid_target: Option<[i32; 3]>,
    pub(crate) raid_next_start: u64,
    pub(crate) raid_since: u64,
    pub(crate) more_carrot_until: u64,
    /// Schooling fish (`FollowFlockLeaderGoal`): leader entity id,
    /// follower count when leading, and the next school-search age
    /// tick. Runtime only.
    pub(crate) school_leader: Option<i32>,
    pub(crate) school_followers: i32,
    pub(crate) school_next_start: u64,
    /// Wolf `DATA_INTERESTED_ID`: `BegGoal` head tilt while a nearby
    /// player holds a bone or wolf food. Runtime only.
    pub(crate) interested: bool,
    /// Silverfish wake-up countdown end (`SilverfishWakeUpFriendsGoal`
    /// fires 20 ticks after a hit); 0 = not counting. Runtime only.
    pub(crate) wake_at: u64,
    /// Fox `SLEEPING` flag (`Fox.SleepGoal` daytime nap in shelter).
    pub(crate) sleeping: bool,
    /// `FollowOwnerGoal` running (start/stop distance hysteresis).
    pub(crate) following_owner: bool,
    /// Cat poses: `IS_LYING` (21), `RELAX_STATE_ONE` (22) and the
    /// sit-on-block sitting pose (tamable flags bit, separate from
    /// the ordered sit). Runtime only.
    pub(crate) lying: bool,
    pub(crate) relax_one: bool,
    pub(crate) pose_sitting: bool,
    /// Cat lie/sit-on-block target (block pos, true = lie) and the
    /// age tick the relax-on-owner bed timer started.
    pub(crate) cat_block_target: Option<([i32; 3], bool)>,
    pub(crate) relax_since: u64,
    /// Bee state: nectar/stung flags (DATA_FLAGS_ID bits 8/4),
    /// crops grown since nectar (max 10), flower target and the
    /// pollinate start age tick. Runtime only.
    pub(crate) bee_nectar: bool,
    pub(crate) bee_stung: bool,
    pub(crate) bee_crops: u8,
    pub(crate) flower_target: Option<[i32; 3]>,
    pub(crate) pollinate_since: u64,
    /// Bee home hive (`Bee.hivePos`), the age tick until which it
    /// stays out (`CannotEnterHiveTicks`) and ticks without nectar
    /// (`TicksSincePollination`, tired past 3600). Runtime only.
    pub(crate) bee_hive: Option<[i32; 3]>,
    pub(crate) bee_stay_out_until: u64,
    pub(crate) bee_without_nectar: u32,
    /// Panda DATA_ID_FLAGS (sneeze 2, roll 4, sit 8, on-back 16)
    /// with rest/cooldown end age ticks. Runtime only.
    pub(crate) panda_flags: u8,
    pub(crate) panda_rest_until: u64,
    pub(crate) panda_cooldown_until: u64,
    /// Pufferfish puff state 0/1/2 and when it last changed;
    /// axolotl playing-dead end tick; armadillo state
    /// (0 idle, 1 rolling, 2 scared, 3 unrolling), its start tick
    /// and danger-memory end tick. Runtime only.
    pub(crate) puff_state: u8,
    pub(crate) puff_since: u64,
    pub(crate) playing_dead_until: u64,
    pub(crate) armadillo_state: u8,
    pub(crate) armadillo_since: u64,
    pub(crate) danger_until: u64,
    /// Goat ram: phase 0 idle, 1 prepare, 2 charge; phase end tick,
    /// cooldown end tick, ram target position. Runtime only.
    pub(crate) ram_phase: u8,
    pub(crate) ram_until: u64,
    pub(crate) ram_cooldown_until: u64,
    pub(crate) ram_target: [f64; 3],
    /// Camel sitting pose and the age it last changed. Runtime only.
    pub(crate) camel_sitting: bool,
    /// Horse rear (`standCounter` as an end age tick) and the
    /// RandomStandGoal counter; camel dash flag and cooldown end.
    /// Runtime only.
    pub(crate) stand_until: u64,
    pub(crate) stand_next: i32,
    pub(crate) dashing: bool,
    pub(crate) dash_cooldown_until: u64,
    pub(crate) pose_change_age: u64,
    /// Turtle home beach, carried egg, digging to lay it and when
    /// digging started. Runtime only.
    pub(crate) home_pos: Option<[i32; 3]>,
    /// Villager claimed bed (brain `HOME` memory). Runtime only;
    /// re-found each night, not persisted.
    pub(crate) bed_pos: Option<[i32; 3]>,
    /// Villager breeding (brain `BREED_TARGET` + `VillagerMakeLove`):
    /// partner entity ID, the initiator's birth age tick (0 = none)
    /// and the breeding cooldown end age tick (vanilla positive
    /// `Age` 6000 after a birth). Target/birth runtime only;
    /// cooldown persists through `Age`.
    /// Villager brain `LAST_SLEPT` (game time) and
    /// `GOLEM_DETECTED_RECENTLY` expiry (game time), for
    /// `spawnGolemIfNeeded`. Runtime only.
    pub(crate) last_slept_at: Option<i64>,
    pub(crate) golem_detected_until: i64,
    pub(crate) breed_target: Option<i32>,
    pub(crate) breed_birth_at: u64,
    pub(crate) breed_cooldown_until: u64,
    /// Villager workstation / meeting bell target (brain JOB_SITE /
    /// MEETING_POINT memories). Runtime only.
    pub(crate) work_pos: Option<[i32; 3]>,
    /// Dolphin `gotFish`: fed a fish, leads to its treasure
    /// (`home_pos` holds `treasurePos`). Runtime only.
    pub(crate) got_fish: bool,
    pub(crate) has_egg: bool,
    pub(crate) laying_egg: bool,
    pub(crate) lay_since: u64,
    /// Sniffer state (0 idle, 1 happy, 2 scenting, 3 sniffing,
    /// 4 searching, 5 digging, 6 rising), when it started, the dig
    /// target and sniff cooldown end. Runtime only.
    pub(crate) sniffer_state: u8,
    pub(crate) sniffer_since: u64,
    pub(crate) dig_target: Option<[i32; 3]>,
    pub(crate) sniff_cooldown_until: u64,
    /// Allay held item name and count (1 is the template it keeps).
    pub(crate) held_item: Option<String>,
    pub(crate) held_count: i32,
    /// Shulker raw peek amount 0/30/100 and idle peek end tick.
    pub(crate) peek: u8,
    pub(crate) peek_until: u64,
    /// Warden anger 0..=150 (angry at 80). Runtime only.
    pub(crate) anger: i32,
    /// Wither `invulnerableTicks` (`Invul`): the 220-tick charge after
    /// a pattern build, healing 10 every 10 ticks and ending in the
    /// spawn explosion. Persisted.
    pub(crate) wither_invuln_ticks: i32,
    /// Wither block-breaking clock (`counter2`): an accepted hit arms
    /// it at 20; at zero it breaks the blocks in its box. Runtime only.
    pub(crate) wither_break_ticks: i32,
    /// Witch drinking: kind (1 healing, 2 fire resistance,
    /// 3 water breathing) and finish tick. Runtime only.
    pub(crate) drink_kind: u8,
    pub(crate) drink_until: u64,
    /// Witch swiftness effect end (age tick); runtime only.
    pub(crate) speed_until: u64,
    pub(crate) fire_resistance_until: u64,
    pub(crate) water_breathing_until: u64,
    /// Guardian beam: target entity ID (0 = none) and charge ticks,
    /// starting at -10 (the reference goal's wind-up delay).
    pub(crate) beam_target: i32,
    pub(crate) beam_charge: i32,
    /// Evoker casting: spell ID (1 vexes, 2 fangs, 0 none), warmup
    /// ticks remaining, and the age tick the next spell may start.
    pub(crate) spell_id: u8,
    pub(crate) spell_warmup: i32,
    pub(crate) spell_next_at: u64,
    /// Age tick at which a summoned mob despawns (vex lifetime);
    /// 0 means no lifetime limit.
    pub(crate) despawn_at_age: u64,
    /// Blaze volley / ghast charge state machine (step + timer).
    pub(crate) attack_step: i32,
    pub(crate) attack_timer: i32,
    /// Has a target in follow range (Mob aggressive flag, metadata 15).
    pub(crate) aggressive: bool,
    /// Creeper charged by lightning (powered, double explosion).
    pub(crate) powered: bool,
    /// Tamed owner player name (wolf/cat), sitting toggle.
    pub(crate) owner: Option<String>,
    pub(crate) sitting: bool,
    /// Sheep wool colour nibble (0 white, 14 red after wololo).
    pub(crate) wool_color: u8,
    /// Rabbit variant id (`RabbitType`): 0-5 coats, 99 the killer
    /// bunny (`Rabbit.Variant.EVIL`, confirmed in the official jar).
    pub(crate) rabbit_variant: u8,
    /// Panda genes (`MainGene`/`HiddenGene` ids 0..=6: normal, lazy,
    /// worried, playful, brown, weak, aggressive).
    pub(crate) panda_main_gene: u8,
    pub(crate) panda_hidden_gene: u8,
    /// Llama coat (`Variant` 0..=3) and `Strength` 1..=5 (chest columns).
    pub(crate) llama_variant: u8,
    pub(crate) llama_strength: u8,
    /// Block item a sulfur cube has absorbed (its BODY equipment in
    /// vanilla); the archetype derives from the item's datapack tags.
    pub(crate) sulfur_content: Option<String>,
    /// Sulfur cube explosion fuse ticks remaining; 0 = not primed
    /// (vanilla `fuse`, set by `primeTime` from the archetype data).
    pub(crate) sulfur_fuse: i32,
    /// Creeper lit by flint and steel: fuse runs regardless of target.
    pub(crate) ignited: bool,
    /// Block an enderman is carrying, by registry name.
    pub(crate) carried_block: Option<String>,
    /// Consecutive ticks in water (zombie/husk conversion timer).
    pub(crate) water_ticks: u64,
    pub(crate) custom_name: Option<String>,
    /// Villager/zombie-villager profession (`VillagerData.profession`),
    /// level 1..=5 and trade XP; `None`/1/0 for other kinds.
    pub(crate) villager_profession: Option<String>,
    /// `VillagerData.type` (`minecraft:plains` default; biome type
    /// for villagers/zombie villagers).
    pub(crate) villager_type: String,
    pub(crate) villager_level: u8,
    pub(crate) villager_xp: i32,
    /// Per-offer trade uses (index-aligned with `villager_offers`) and
    /// the world day of the last restock; uses reset on a new day.
    pub(crate) trade_uses: Vec<i32>,
    pub(crate) trade_demand: Vec<i32>,
    /// `/attribute` base overrides and modifiers:
    /// (attribute, base) and (attribute, id, amount, operation).
    pub(crate) attribute_bases: Vec<(String, f64)>,
    pub(crate) attribute_modifiers: Vec<(String, String, f64, String)>,
    /// Villager gossip by player name: [major_negative,
    /// minor_negative, minor_positive, major_positive, trading].
    pub(crate) gossips: Vec<(String, [i32; 5])>,
    /// Villager eight-slot inventory (`InventoryCarrier`):
    /// (item id, count) stacks in slot order, persisted as the
    /// vanilla `Inventory` list. Components are not modelled.
    pub(crate) villager_inventory: Vec<(String, i32)>,
    /// `Villager.foodLevel`: eaten but not yet digested points.
    pub(crate) villager_food_level: i32,
    /// `lastRestockCheckDay` for `Villager.shouldRestock`.
    pub(crate) trade_restock_day: i64,
    /// `lastRestockGameTime`.
    pub(crate) last_restock_game_time: i64,
    /// `numberOfRestocksToday`.
    pub(crate) restocks_today: i32,
    /// Saddle equipped (mountable families); persisted.
    pub(crate) saddled: bool,
    /// Chest equipped (`AbstractChestedHorse.hasChest`: donkey, mule,
    /// llama); persisted as `ChestedHorse`.
    pub(crate) has_chest: bool,
    /// Chest contents (`AbstractChestedHorse` inventory past the saddle
    /// and body slots), up to 15 stacks; persisted as vanilla `Items`
    /// with `Slot` 0..=14. Only the first `mount_columns() * 3` slots
    /// are reachable in the menu; the rest ride along untouched, as
    /// vanilla keeps a stronger llama's overflow.
    pub(crate) chest_items: Vec<Option<Stack>>,
    /// BODY equipment item name (llama carpet, horse armor); persisted.
    pub(crate) body_armor: Option<String>,
    /// Player entity IDs riding this mob, driver first (runtime only).
    /// Camel carries two; every other mount one.
    pub(crate) passengers: Vec<i32>,
    /// Last position a hostile actually saw its target (senses memory);
    /// steering investigates it briefly after line of sight breaks.
    pub(crate) last_seen_pos: Option<[f64; 3]>,
    pub(crate) last_seen_tick: u64,
    /// Prey entity ID a hunting predator (cat/ocelot/fox/wild wolf)
    /// currently targets (`NearestAttackableTargetGoal`); runtime
    /// only, re-acquired after restart.
    pub(crate) prey_target: Option<i32>,
    /// Fox trusted UUIDs (`DATA_TRUSTED_ID_0/1`, persisted as the
    /// vanilla `Trusted` list); empty for other kinds.
    pub(crate) trusted: [Option<u128>; 2],
    /// Who last hurt this mob (`LivingEntity.getLastHurtByMob`):
    /// attacker entity ID, hurt sequence and this mob's age tick then;
    /// cleared after 100 ticks, as `LivingEntity.tick` keeps it.
    pub(crate) hurt_by: Option<(i32, u64, u64)>,
    /// Fox `DEFENDING` flag while its DefendTrusted goal runs; the
    /// defended attacker rides in `prey_target`.
    pub(crate) defending: bool,
    /// Hurt sequence the fox last defended (`DefendTrustedTargetGoal`
    /// `timestamp`): the same hurt never re-triggers the goal.
    pub(crate) defend_hurt_seq: u64,
    /// `PatrollingMonster.patrolLeader`: a raider captain wearing the
    /// ominous banner on its head (patrol leader or raid wave leader).
    pub(crate) patrol_leader: bool,
    /// `SkeletonHorse.isTrap` / `trapTime`: a trap horse waits up to
    /// 18000 ticks for a player within 10 blocks
    /// (`SkeletonTrapGoal`); persisted as `SkeletonTrap` /
    /// `SkeletonTrapTime`.
    pub(crate) skeleton_trap: bool,
    pub(crate) skeleton_trap_time: i32,
    /// Skeleton spawned by a sprung trap: always wears an iron
    /// helmet (`SkeletonTrapGoal.createSkeleton`). Runtime only;
    /// the helmet enchantment is not modelled (equipment here is
    /// cosmetic by kind, like the patrol leader's banner).
    pub(crate) trap_rider: bool,
    /// `AbstractHorse.isTamed` without an owner (a sprung trap only
    /// tames its horses); persisted as `Tame`. An owner also implies
    /// tamed, as before.
    pub(crate) tamed: bool,
    /// `BreakDoorGoal` progress: the wooden door being cracked and
    /// ticks spent on it (240 breaks it). Runtime only.
    pub(crate) door_break_target: Option<[i32; 3]>,
    pub(crate) door_break_time: i32,
    /// `ObtainRaidLeaderBannerGoal` target: the fallen ominous
    /// banner this raider walks to. Runtime only.
    pub(crate) banner_target: Option<[f64; 3]>,
    pub(crate) trading_with: Option<u128>,
    pub(crate) patrolling: bool,
    pub(crate) patrol_target: Option<[i32; 3]>,
    /// Copper golem transport (`TransportItemsBetweenContainers`):
    /// carried stack, target chest, visited chests, cooldown end age
    /// tick and interaction ticks at the chest. Runtime only.
    pub(crate) golem_held: Option<Stack>,
    pub(crate) golem_target: Option<[i32; 3]>,
    pub(crate) golem_visited: Vec<[i32; 3]>,
    pub(crate) golem_cooldown_until: u64,
    pub(crate) golem_interact_ticks: i32,
    /// Fox variant (`Fox.Type`): 0 red, 1 snow.
    pub(crate) fox_variant: u8,
    /// Copper golem waxed (honeycomb): oxidation stops.
    pub(crate) golem_waxed: bool,
    /// Fox stalk flags (DATA_FLAGS_ID crouching 4 / interested 8 /
    /// pouncing 16 / faceplanted 64) and crouch start age tick.
    pub(crate) fox_crouching: bool,
    pub(crate) fox_pouncing: bool,
    pub(crate) fox_faceplanted_until: u64,
    pub(crate) fox_crouch_since: u64,
    /// Fox `PerchAndSearchGoal` window end (age tick); sitting flag
    /// bit 1 while it runs. Runtime only.
    pub(crate) fox_perch_until: u64,
    /// Fox `FoxEatBerriesGoal` state: the ripe bush/vine cell being
    /// walked to, the next search age tick, and when the fox reached
    /// it (0 = not reached; picks after 40 ticks). Runtime only.
    pub(crate) berry_target: Option<[i32; 3]>,
    pub(crate) berry_next_search: u64,
    pub(crate) berry_reached_since: u64,
    /// Fox `ticksSinceEaten` as the age tick the mouth item was taken
    /// (food is eaten once it is more than 600 ticks old). Runtime only.
    pub(crate) fox_took_item_at: u64,
    /// Zombie `ZombieAttackTurtleEggGoal` state: the egg cell being
    /// walked to, the next search age tick, and when the zombie
    /// reached it (0 = not reached; tramples after 60 ticks).
    /// Runtime only.
    pub(crate) egg_target: Option<[i32; 3]>,
    pub(crate) egg_next_search: u64,
    pub(crate) egg_reached_since: u64,
    /// Strider `StriderGoToLavaGoal` state: the lava cell being
    /// walked to and the next search age tick. Runtime only.
    pub(crate) lava_target: Option<[i32; 3]>,
    pub(crate) lava_next_search: u64,
    /// Vanilla entity tags (`/tag`, saved as the `Tags` list).
    pub(crate) tags: Vec<String>,
}

/// `Fox.addTrustedEntity`: the first free slot, and once both are
/// taken a new one replaces the second.
pub(crate) fn fox_add_trusted(trusted: [Option<u128>; 2], uuid: u128) -> [Option<u128>; 2] {
    let mut trusted = trusted;
    let slot = usize::from(trusted[0].is_some());
    trusted[slot] = Some(uuid);
    trusted
}

/// `Fox.trusts`: the UUID is one of the trusted.
pub(crate) fn fox_trusts(trusted: [Option<u128>; 2], uuid: u128) -> bool {
    trusted.into_iter().flatten().any(|entry| entry == uuid)
}

/// A mob took fall damage this tick (caller publishes status/loot).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MobFallEvent {
    pub(crate) id: i32,
    pub(crate) kind: String,
    pub(crate) position: [f64; 3],
    pub(crate) width: f64,
    pub(crate) died: bool,
    pub(crate) equipment: Vec<String>,
    pub(crate) chest_items: Vec<Stack>,
}

impl MobEntity {
    /// Equipment that drops on death (vanilla `dropEquipment`):
    /// saddle, chest and BODY armor/carpet.
    pub(crate) fn equipment_drops(&self) -> Vec<String> {
        let mut drops = Vec::new();
        if self.saddled {
            drops.push("minecraft:saddle".to_owned());
        }
        if self.has_chest {
            drops.push("minecraft:chest".to_owned());
        }
        if let Some(body) = &self.body_armor {
            drops.push(body.clone());
        }
        if self.patrol_leader {
            // Head drop chance 2.0: the ominous banner always drops
            // (plain white banner here; patterns not modeled).
            drops.push("minecraft:white_banner".to_owned());
        }
        drops
    }
}

impl MobEntity {
    /// `AbstractHorse.getInventoryColumns`: five for a chested donkey
    /// or mule, a llama's strength for its chest (the menu opens with
    /// no chest slots until one is equipped, as vanilla's
    /// `getInventoryColumns` still reports the strength), else none.
    pub(crate) fn mount_columns(&self) -> usize {
        match self.kind.as_str() {
            "minecraft:llama" | "minecraft:trader_llama" => {
                if self.has_chest {
                    usize::from(self.llama_strength.clamp(1, 5))
                } else {
                    0
                }
            }
            "minecraft:donkey" | "minecraft:mule" if self.has_chest => 5,
            _ => 0,
        }
    }

    /// Whether this kind has a horse inventory
    /// (`AbstractHorse.openCustomInventoryScreen`).
    pub(crate) fn has_mount_menu(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "minecraft:horse"
                | "minecraft:donkey"
                | "minecraft:mule"
                | "minecraft:camel"
                | "minecraft:skeleton_horse"
                | "minecraft:zombie_horse"
                | "minecraft:llama"
                | "minecraft:trader_llama"
        )
    }

    /// Chest contents that drop on death (`dropEquipment` drops the
    /// whole inventory), stacks with their components intact.
    pub(crate) fn chest_item_drops(&self) -> Vec<Stack> {
        if self.has_chest {
            self.chest_items.iter().flatten().cloned().collect()
        } else {
            Vec::new()
        }
    }
}

/// Vanilla creeper fuse length (`maxSwell`, 1.5 seconds).
pub(crate) const CREEPER_MAX_SWELL: i32 = 30;
/// Vanilla creeper explosion radius (uncharged).
pub(crate) const CREEPER_EXPLOSION_RADIUS: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeamOutcome {
    Idle,
    /// Charge just became visible (entity event 21, beam metadata).
    Charging,
    /// Beam strikes this tick; target cleared.
    Strike,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlazeAction {
    Idle,
    Melee,
    Charging,
    Shoot,
    Rest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GhastAction {
    Idle,
    Warn,
    Shoot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FuseOutcome {
    Idle,
    /// Fuse just lit this tick (primed sound moment).
    Primed,
    Explode,
}

/// One tick of AI steering: desired horizontal velocity, optional jump
/// velocity, and the yaw the mob should face.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MobSteer {
    pub(crate) velocity: [f64; 2],
    pub(crate) jump_velocity: Option<f64>,
    pub(crate) yaw: f32,
    /// Vertical velocity for flyers; `None` keeps physics in charge.
    pub(crate) vertical_velocity: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MobHurt {
    pub(crate) health: f32,
    pub(crate) died: bool,
    pub(crate) position: [f64; 3],
}

#[derive(Default)]
struct Store {
    mobs: HashMap<i32, MobEntity>,
}

/// Server-owned mob lifecycle shared by PLAY sessions.
pub(crate) struct MobEntityStore {
    store: Mutex<Store>,
    entity_ids: EntityIdAllocator,
}

impl Default for MobEntityStore {
    fn default() -> Self {
        Self::with_allocator(EntityIdAllocator::default())
    }
}

impl MobEntity {
    /// The killer bunny (`Rabbit.Variant.EVIL`, id 99): hostile,
    /// flees nothing. Only reachable through saved NBT today, like
    /// vanilla (it never spawns naturally).
    pub(crate) fn is_killer_bunny(&self) -> bool {
        self.kind == "minecraft:rabbit" && self.rabbit_variant == 99
    }

    /// `Panda.isAggressive`: the expressed variant is the aggressive
    /// gene (dominant, so main gene 6).
    pub(crate) fn panda_is_aggressive(&self) -> bool {
        self.kind == "minecraft:panda"
            && panda_variant(self.panda_main_gene, self.panda_hidden_gene) == 6
    }
}

impl MobEntityStore {
    pub(crate) fn with_allocator(entity_ids: EntityIdAllocator) -> Self {
        Self {
            store: Mutex::new(Store::default()),
            entity_ids,
        }
    }

    pub(crate) fn spawn(
        &self,
        definition: MobDefinition,
        position: [f64; 3],
        yaw: f32,
        max_health: f32,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let id = self.entity_ids.allocate()?;
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let uuid = time.rotate_left(17) ^ (id as u128).wrapping_mul(0x9e3779b97f4a7c15);
        store.mobs.insert(
            id,
            MobEntity {
                id,
                uuid,
                kind: definition.kind.to_owned(),
                width: definition.width,
                height: definition.height,
                position,
                velocity: [0.0; 3],
                yaw,
                pitch: 0.0,
                health: max_health,
                max_health,
                on_ground: false,
                age_ticks: 0,
                invulnerable_time: 0,
                last_hurt: 0.0,
                attack_cooldown: 0,
                blocked_horizontal: false,
                fire_ticks: 0,
                persistent: false,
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
                air: if definition.kind == "minecraft:dolphin" {
                    4800
                } else {
                    300
                },
                fall_distance: 0.0,
                sheared: false,
                owner: None,
                sitting: false,
                wool_color: 0,
                // Coat spread until biome-based finalizeSpawn lands;
                // 99 (killer bunny) only from NBT/command.
                rabbit_variant: if definition.kind == "minecraft:rabbit" {
                    ((uuid >> 8) % 6) as u8
                } else {
                    0
                },
                panda_main_gene: if definition.kind == "minecraft:panda" {
                    panda_gene(((uuid >> 8) % 16) as i32)
                } else {
                    0
                },
                panda_hidden_gene: if definition.kind == "minecraft:panda" {
                    panda_gene(((uuid >> 24) % 16) as i32)
                } else {
                    0
                },
                llama_variant: if matches!(
                    definition.kind,
                    "minecraft:llama" | "minecraft:trader_llama"
                ) {
                    ((uuid >> 40) % 4) as u8
                } else {
                    0
                },
                llama_strength: if matches!(
                    definition.kind,
                    "minecraft:llama" | "minecraft:trader_llama"
                ) {
                    // `Llama.finalizeSpawn`: 4% roll strength up to 5,
                    // the rest up to 3.
                    let max = if uuid % 25 == 0 { 5 } else { 3 };
                    1 + ((uuid >> 48) % max) as u8
                } else {
                    0
                },
                sulfur_content: None,
                sulfur_fuse: 0,
                ignited: false,
                carried_block: None,
                water_ticks: 0,
                custom_name: None,
                villager_profession: matches!(
                    definition.kind,
                    "minecraft:villager" | "minecraft:zombie_villager"
                )
                .then(|| villager_profession_for(uuid).to_owned()),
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
                tags: Vec::new(),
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
            },
        );
        Ok(id)
    }

    /// Restore a saved mob under a fresh runtime ID with its persistent
    /// UUID. Restoring a UUID that is already live is idempotent: the
    /// existing entity wins and no duplicate is created (chunk reload and
    /// save-before-park races must never double a mob).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore(
        &self,
        definition: MobDefinition,
        uuid: u128,
        position: [f64; 3],
        velocity: [f64; 3],
        yaw: f32,
        pitch: f32,
        health: f32,
        max_health: f32,
        on_ground: bool,
        persistent: bool,
    ) -> Result<i32, String> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = store.mobs.values().find(|mob| mob.uuid == uuid) {
            return Ok(existing.id);
        }
        let id = self.entity_ids.allocate()?;
        store.mobs.insert(
            id,
            MobEntity {
                id,
                uuid,
                kind: definition.kind.to_owned(),
                width: definition.width,
                height: definition.height,
                position,
                velocity,
                yaw,
                pitch,
                health: health.clamp(0.0, max_health.max(0.0)),
                max_health,
                on_ground,
                age_ticks: 0,
                invulnerable_time: 0,
                last_hurt: 0.0,
                attack_cooldown: 0,
                blocked_horizontal: false,
                fire_ticks: 0,
                persistent,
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
                owner: None,
                sitting: false,
                wool_color: 0,
                rabbit_variant: 0,
                panda_main_gene: 0,
                panda_hidden_gene: 0,
                llama_variant: 0,
                llama_strength: 0,
                sulfur_content: None,
                sulfur_fuse: 0,
                ignited: false,
                carried_block: None,
                water_ticks: 0,
                custom_name: None,
                villager_profession: matches!(
                    definition.kind,
                    "minecraft:villager" | "minecraft:zombie_villager"
                )
                .then(|| villager_profession_for(uuid).to_owned()),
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
                tags: Vec::new(),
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
            },
        );
        Ok(id)
    }

    pub(crate) fn get(&self, id: i32) -> Option<MobEntity> {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mobs
            .get(&id)
            .cloned()
    }

    pub(crate) fn all(&self) -> Vec<MobEntity> {
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut result: Vec<_> = store.mobs.values().cloned().collect();
        result.sort_unstable_by_key(|mob| mob.id);
        result
    }

    /// Idempotent removal: removing a gone mob is not an error.
    pub(crate) fn remove(&self, id: i32) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mobs
            .remove(&id)
            .is_some()
    }

    /// Remove entities after their chunks were durably written and parked.
    pub(crate) fn remove_chunks(&self, chunks: &HashSet<(i32, i32)>) {
        if chunks.is_empty() {
            return;
        }
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mobs
            .retain(|_, mob| {
                let chunk = (
                    (mob.position[0].floor() as i32).div_euclid(16),
                    (mob.position[2].floor() as i32).div_euclid(16),
                );
                !chunks.contains(&chunk)
            });
    }

    /// Apply one hit with the reference cooldown rule. Returns `None` when
    /// the hit is refused (unknown/dead mob, or a weaker hit inside the
    /// cooldown window). A lethal hit removes the mob from the store; the
    /// caller owns death presentation (status event, drops, XP).
    pub(crate) fn hurt(&self, id: i32, damage: f32, knockback: [f64; 3]) -> Option<MobHurt> {
        if !damage.is_finite() || damage <= 0.0 {
            return None;
        }
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mob = store.mobs.get_mut(&id)?;
        if mob.health <= 0.0 {
            return None;
        }
        // `WitherBoss.hurtServer`: nothing lands while charging
        // (bypasses-invulnerability sources like /kill remove the mob
        // directly and never reach this path).
        if mob.kind == "minecraft:wither" && mob.wither_invuln_ticks > 0 {
            return None;
        }
        if mob.kind == "minecraft:wither" && mob.wither_break_ticks <= 0 {
            mob.wither_break_ticks = 20;
        }
        let applied = if mob.invulnerable_time > 10 {
            if damage <= mob.last_hurt {
                return None;
            }
            damage - mob.last_hurt
        } else {
            mob.last_hurt = damage;
            mob.invulnerable_time = 20;
            damage
        };
        mob.health = (mob.health - applied).max(0.0);
        mob.frightened_until = mob.age_ticks + 100;
        // AbstractHorse.hurtServer: one hit in three rears
        // (standIfPossible, 20 ticks); llamas/camels never rear.
        if matches!(
            mob.kind.as_str(),
            "minecraft:horse"
                | "minecraft:donkey"
                | "minecraft:mule"
                | "minecraft:skeleton_horse"
                | "minecraft:zombie_horse"
        ) && (mob.uuid as u64 ^ mob.age_ticks.wrapping_mul(0x9e3779b97f4a7c15)) % 3 == 0
        {
            mob.stand_until = mob.age_ticks + 20;
        }
        for axis in 0..3 {
            mob.velocity[axis] += knockback[axis];
        }
        let outcome = MobHurt {
            health: mob.health,
            died: mob.health <= 0.0,
            position: mob.position,
        };
        if outcome.died {
            store.mobs.remove(&id);
        }
        Some(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_golem_transport(
        &self,
        id: i32,
        held: Option<Stack>,
        target: Option<[i32; 3]>,
        visited: Vec<[i32; 3]>,
        cooldown_until: u64,
        interact_ticks: i32,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.golem_held = held;
            mob.golem_target = target;
            mob.golem_visited = visited;
            mob.golem_cooldown_until = cooldown_until;
            mob.golem_interact_ticks = interact_ticks;
        }
    }

    pub(crate) fn set_fox_stalk(
        &self,
        id: i32,
        crouching: bool,
        pouncing: bool,
        faceplanted_until: u64,
        crouch_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fox_crouching = crouching;
            mob.fox_pouncing = pouncing;
            mob.fox_faceplanted_until = faceplanted_until;
            mob.fox_crouch_since = crouch_since;
        }
    }

    pub(crate) fn set_fox_variant(&self, id: i32, variant: u8) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fox_variant = variant;
        }
    }

    pub(crate) fn set_golem_waxed(&self, id: i32, waxed: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.golem_waxed = waxed;
        }
    }

    pub(crate) fn set_patrol_leader(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.patrol_leader = true;
            mob.persistent = true;
        }
    }

    /// `SkeletonHorse.setTrap` plus the saved `trapTime` (summon NBT
    /// and persistence restore).
    pub(crate) fn set_skeleton_trap(&self, id: i32, trap: bool, trap_time: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.skeleton_trap = trap;
            mob.skeleton_trap_time = trap_time;
        }
    }

    /// One `SkeletonHorse.customServerAiStep` trap tick: a
    /// non-persistent trap ages and is removed past 18000 ticks
    /// (15 minutes). Returns true when it expired this tick.
    pub(crate) fn tick_skeleton_trap(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if !mob.skeleton_trap || mob.persistent {
            return false;
        }
        mob.skeleton_trap_time += 1;
        mob.skeleton_trap_time > 18_000
    }

    /// `SkeletonTrapGoal.tick` springing on the original horse:
    /// no longer a trap, tamed, adult.
    pub(crate) fn spring_skeleton_trap(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.skeleton_trap = false;
            mob.tamed = true;
            mob.baby = false;
        }
    }

    /// A trap's extra horse / rider starts with 60 ticks of
    /// invulnerability; the rider also keeps its iron helmet.
    pub(crate) fn set_trap_spawn(&self, id: i32, rider: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.invulnerable_time = 60;
            if rider {
                mob.trap_rider = true;
            } else {
                mob.tamed = true;
                mob.baby = false;
            }
        }
    }

    pub(crate) fn set_door_break(&self, id: i32, target: Option<[i32; 3]>, time: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.door_break_target = target;
            mob.door_break_time = time;
        }
    }

    pub(crate) fn set_patrol(&self, id: i32, target: Option<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.patrol_target = target;
            mob.patrolling = target.is_some();
        }
    }
    pub(crate) fn set_trading_with(&self, id: i32, player: Option<u128>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.trading_with = player;
        }
    }
    pub(crate) fn set_banner_target(&self, id: i32, target: Option<[f64; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.banner_target = target;
        }
    }

    pub(crate) fn set_tamed(&self, id: i32, tamed: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.tamed = tamed;
        }
    }

    /// Keep a mob passenger seated on its vehicle (the client
    /// renders it there from `SetPassengers`; the server position
    /// must agree for targeting and persistence).
    pub(crate) fn seat_passenger(&self, id: i32, position: [f64; 3]) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.position = position;
            mob.velocity = [0.0; 3];
            mob.fall_distance = 0.0;
        }
    }

    /// `WitherBoss.makeInvulnerable`: a third of its health, charging
    /// for 220 ticks. Only the block-pattern build calls this; a plain
    /// `/summon minecraft:wither` spawns charged-up, as vanilla.
    pub(crate) fn make_wither_invulnerable(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.wither_invuln_ticks = 220;
            mob.health = mob.max_health / 3.0;
        }
    }

    pub(crate) fn set_wither_invuln_ticks(&self, id: i32, ticks: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.wither_invuln_ticks = ticks.max(0);
        }
    }

    /// One charge tick: counts down, heals 10 every 10 age ticks, and
    /// reports the tick the charge ends (the caller explodes it).
    pub(crate) fn tick_wither_charge(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob.wither_invuln_ticks <= 0 {
            return false;
        }
        mob.wither_invuln_ticks -= 1;
        if mob.age_ticks % 10 == 0 {
            mob.health = (mob.health + 10.0).min(mob.max_health);
        }
        mob.wither_invuln_ticks == 0
    }

    /// One block-breaking clock tick; reports the tick it fires.
    pub(crate) fn tick_wither_break(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob.wither_break_ticks <= 0 {
            return false;
        }
        mob.wither_break_ticks -= 1;
        mob.wither_break_ticks == 0
    }

    pub(crate) fn set_player_created(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.player_created = true;
        }
    }

    pub(crate) fn set_persistent(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.persistent = true;
        }
    }

    /// Set the mob on fire for at least `ticks` (daylight burning).
    pub(crate) fn ignite(&self, id: i32, ticks: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fire_ticks = mob.fire_ticks.max(ticks);
        }
    }

    /// Claim a melee swing: succeeds only off cooldown and restarts the
    /// vanilla 20-tick attack cooldown.
    pub(crate) fn try_attack(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) if mob.attack_cooldown <= 0 && mob.health > 0.0 => {
                mob.attack_cooldown = 20;
                true
            }
            _ => false,
        }
    }

    /// Claim a ranged shot if the cooldown elapsed; vanilla skeletons
    /// shoot roughly every 2 seconds at this slice's fidelity.
    pub(crate) fn try_shoot(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) if mob.attack_cooldown <= 0 && mob.health > 0.0 => {
                mob.attack_cooldown = 40;
                true
            }
            _ => false,
        }
    }

    /// Resize a mob (slime split children) and reset its health pool.
    pub(crate) fn set_geometry_and_health(&self, id: i32, width: f64, height: f64, health: f32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.width = width;
            mob.height = height;
            mob.max_health = health;
            mob.health = health;
        }
    }

    /// Set a mob's max health base value, clamping current health.
    pub(crate) fn set_max_health(&self, id: i32, value: f32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.max_health = value.max(1.0);
            mob.health = mob.health.min(mob.max_health);
        }
    }

    /// Heal a mob up to its max (feeding); returns the new health.
    pub(crate) fn heal(&self, id: i32, amount: f32) -> Option<f32> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mob = store.mobs.get_mut(&id)?;
        mob.health = (mob.health + amount).min(mob.max_health);
        Some(mob.health)
    }

    pub(crate) fn set_love(&self, id: i32, caused_by: Option<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id)
            && !mob.baby
        {
            mob.love_until = mob.age_ticks + 600;
            mob.love_caused_by = caused_by;
        }
    }

    pub(crate) fn clear_love(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.love_until = 0;
            mob.love_caused_by = None;
        }
    }

    pub(crate) fn set_leashed_to(&self, id: i32, holder: Option<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.leashed_to = holder;
        }
    }

    /// Restore a saved `AgeableMob.age`: negative is a baby (growth
    /// left is `-age` ticks, mapped onto the `age_ticks` 24_000
    /// growth point), positive is the breeding cooldown left, and
    /// `IsBaby` marks the kinds that never grow.
    pub(crate) fn restore_baby(&self, id: i32, age: i32, is_baby: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            if age > 0 && !mob.baby {
                mob.breed_cooldown_until = mob.age_ticks + age as u64;
            } else if (age < 0 || is_baby) && !mob.baby {
                mob.baby = true;
                mob.width /= 2.0;
                mob.height /= 2.0;
                if age < 0 {
                    mob.age_ticks = (24_000 + i64::from(age)).clamp(0, 23_999) as u64;
                }
            }
        }
    }

    /// Pair two villagers for `VillagerMakeLove`: both remember each
    /// other (`lockGazeAndWalkToEachOther`); only the initiator
    /// carries the birth tick.
    pub(crate) fn set_breed_pair(&self, initiator: i32, partner: i32, birth_at: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&initiator) {
            mob.breed_target = Some(partner);
            mob.breed_birth_at = birth_at;
        }
        if let Some(mob) = store.mobs.get_mut(&partner) {
            mob.breed_target = Some(initiator);
            mob.breed_birth_at = 0;
        }
    }

    /// Forget a breeding pairing on one villager (MakeLove stop).
    pub(crate) fn clear_breed(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.breed_target = None;
            mob.breed_birth_at = 0;
        }
    }

    /// `age = 6000` after a birth: five minutes before the villager
    /// can breed again; also forgets the pairing.
    pub(crate) fn set_breed_cooldown(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.breed_cooldown_until = mob.age_ticks + 6_000;
            mob.breed_target = None;
            mob.breed_birth_at = 0;
        }
    }

    pub(crate) fn set_baby(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.baby = true;
            mob.width /= 2.0;
            mob.height /= 2.0;
        }
    }

    /// Grow a baby to adult geometry, preserving health fraction.
    pub(crate) fn grow_up(&self, id: i32, width: f64, height: f64, max_health: f32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id)
            && mob.baby
        {
            let fraction = if mob.max_health > 0.0 {
                mob.health / mob.max_health
            } else {
                1.0
            };
            mob.baby = false;
            mob.width = width;
            mob.height = height;
            mob.max_health = max_health;
            mob.health = (max_health * fraction).max(1.0);
        }
    }

    pub(crate) fn set_in_water(&self, id: i32, in_water: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.in_water = in_water;
        }
    }

    /// Tick air supply against a kind's maximum (dolphin 4800);
    /// returns true when drowning damage is due.
    pub(crate) fn tick_air_max(&self, id: i32, head_in_water: bool, max_air: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if head_in_water {
            mob.air -= 1;
            if mob.air <= -20 {
                mob.air = 0;
                return true;
            }
        } else {
            mob.air = max_air;
        }
        false
    }

    /// Tick air supply; returns true when drowning damage is due.
    pub(crate) fn tick_air(&self, id: i32, head_in_water: bool) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if head_in_water {
            mob.air -= 1;
            if mob.air <= -20 {
                mob.air = 0;
                return true;
            }
        } else {
            mob.air = 300;
        }
        false
    }

    pub(crate) fn set_aggro(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.aggro = true;
        }
    }

    pub(crate) fn clear_aggro(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.aggro = false;
        }
    }

    /// Shear a sheep: succeeds once until the wool regrows.
    pub(crate) fn try_shear(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) if !mob.sheared && mob.health > 0.0 => {
                mob.sheared = true;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn set_owner(&self, id: i32, owner: String) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.owner = Some(owner);
            mob.aggro = false;
            mob.sitting = false;
        }
    }

    pub(crate) fn toggle_sitting(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sitting = !mob.sitting;
        }
    }

    pub(crate) fn ignite_creeper(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.ignited = true;
        }
    }

    /// Restore saved entity tags (`Tags`).
    pub(crate) fn set_tags(&self, id: i32, tags: Vec<String>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.tags = tags;
        }
    }

    /// `/tag add|remove` on a mob; true when the list changed.
    pub(crate) fn modify_tag(&self, id: i32, tag: &str, add: bool) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if add {
            if mob.tags.iter().any(|existing| existing == tag) {
                false
            } else {
                mob.tags.push(tag.to_owned());
                true
            }
        } else if mob.tags.iter().any(|existing| existing == tag) {
            mob.tags.retain(|existing| existing != tag);
            true
        } else {
            false
        }
    }

    /// Add velocity outright (`Entity.push` from a fishing hook pull).
    pub(crate) fn add_velocity(&self, id: i32, delta: [f64; 3]) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            for axis in 0..3 {
                mob.velocity[axis] += delta[axis];
            }
        }
    }

    pub(crate) fn set_custom_name(&self, id: i32, name: String) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.custom_name = Some(name);
            mob.persistent = true;
        }
    }

    /// Restore modelled `VillagerData` from a saved compound.
    pub(crate) fn set_villager_data(
        &self,
        id: i32,
        profession: Option<String>,
        level: u8,
        xp: i32,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            if profession.is_some() {
                mob.villager_profession = profession;
            }
            mob.villager_level = level.clamp(1, 5);
            mob.villager_xp = xp.max(0);
        }
    }

    pub(crate) fn set_villager_type(&self, id: i32, villager_type: &str) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.villager_type = villager_type.to_owned();
        }
    }

    /// Claim a job-site profession (only before any trade locks it).
    pub(crate) fn set_villager_profession(&self, id: i32, profession: &str) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id)
            && mob.villager_xp == 0
        {
            mob.villager_profession = Some(profession.to_owned());
        }
    }

    /// Add trade XP; returns true when the villager levelled up.
    pub(crate) fn add_villager_xp(&self, id: i32, amount: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        mob.villager_xp = (mob.villager_xp + amount.max(0)).min(VILLAGER_LEVEL_XP[4]);
        let mut level = 1u8;
        for (index, threshold) in VILLAGER_LEVEL_XP.iter().enumerate() {
            if mob.villager_xp >= *threshold {
                level = index as u8 + 1;
            }
        }
        let levelled = level > mob.villager_level;
        mob.villager_level = mob.villager_level.max(level);
        levelled
    }

    /// Restore persisted per-offer uses (`Offers.Recipes[].uses`).
    pub(crate) fn set_trade_uses(&self, id: i32, uses: Vec<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.trade_uses = uses;
        }
    }

    pub(crate) fn set_trade_demand(&self, id: i32, demand: Vec<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.trade_demand = demand;
        }
    }

    /// Restock on a new world day: uses reset and demand updates
    /// (`MerchantOffer.updateDemand`: demand += uses - (maxUses -
    /// uses), floored at 0). Vanilla restocks at the job site up to
    /// twice a day; the day boundary is this slice's stand-in until
    /// POI scheduling lands.
    /// `Villager.shouldRestock` + `Villager.restock` at the job
    /// site (`WorkAtPoi.start`): a new day resets the count (and
    /// catches demand up for missed restocks, gossip decays once
    /// a day); restocking needs a used offer, at most twice a
    /// day and 2400 ticks after the first. Returns true when a
    /// restock happened.
    pub(crate) fn restock_if_due(
        &self,
        id: i32,
        game_time: i64,
        day: i64,
        max_uses: &[i32],
    ) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        let update_demand = |mob: &mut MobEntity| {
            if mob.trade_demand.len() < mob.trade_uses.len() {
                mob.trade_demand.resize(mob.trade_uses.len(), 0);
            }
            for (index, uses) in mob.trade_uses.iter().enumerate() {
                if *uses > 0 {
                    let max = max_uses.get(index).copied().unwrap_or(*uses);
                    mob.trade_demand[index] =
                        (mob.trade_demand[index] + uses - (max - uses)).max(0);
                }
            }
        };
        let mut new_day = game_time > mob.last_restock_game_time + 12_000;
        new_day |= mob.trade_restock_day > 0 && day > mob.trade_restock_day;
        mob.trade_restock_day = day;
        if new_day {
            mob.last_restock_game_time = game_time;
            let missed = 2 - mob.restocks_today;
            if missed > 0 {
                mob.trade_uses.clear();
            }
            for _ in 0..missed {
                update_demand(mob);
            }
            mob.restocks_today = 0;
            // GossipContainer.decay once per day.
            const DECAY: [i32; 5] = [10, 20, 1, 0, 2];
            for (_, values) in mob.gossips.iter_mut() {
                for (index, value) in values.iter_mut().enumerate() {
                    if *value != 0 {
                        let next = *value - DECAY[index];
                        *value = if next < 2 { 0 } else { next };
                    }
                }
            }
            mob.gossips
                .retain(|(_, values)| values.iter().any(|v| *v != 0));
        }
        let allowed = mob.restocks_today == 0
            || (mob.restocks_today < 2 && game_time > mob.last_restock_game_time + 2_400);
        if allowed && mob.trade_uses.iter().any(|uses| *uses > 0) {
            update_demand(mob);
            mob.trade_uses.clear();
            mob.last_restock_game_time = game_time;
            mob.restocks_today += 1;
            true
        } else {
            false
        }
    }

    /// Record one completed trade; fails when the offer is out of stock.
    pub(crate) fn record_trade(&self, id: i32, index: usize, max_uses: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob.trade_uses.len() <= index {
            mob.trade_uses.resize(index + 1, 0);
        }
        if mob.trade_uses[index] >= max_uses {
            return false;
        }
        mob.trade_uses[index] += 1;
        true
    }

    pub(crate) fn set_attribute_base(&self, id: i32, attribute: &str, value: f64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.attribute_bases.retain(|(name, _)| name != attribute);
            mob.attribute_bases.push((attribute.to_owned(), value));
        }
    }

    pub(crate) fn add_attribute_modifier(
        &self,
        id: i32,
        attribute: &str,
        modifier_id: &str,
        amount: f64,
        operation: &str,
    ) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob
            .attribute_modifiers
            .iter()
            .any(|(attr, mid, _, _)| attr == attribute && mid == modifier_id)
        {
            return false;
        }
        mob.attribute_modifiers.push((
            attribute.to_owned(),
            modifier_id.to_owned(),
            amount,
            operation.to_owned(),
        ));
        true
    }

    pub(crate) fn remove_attribute_modifier(
        &self,
        id: i32,
        attribute: &str,
        modifier_id: &str,
    ) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        let before = mob.attribute_modifiers.len();
        mob.attribute_modifiers
            .retain(|(attr, mid, _, _)| !(attr == attribute && mid == modifier_id));
        mob.attribute_modifiers.len() != before
    }

    pub(crate) fn set_attribute_state(
        &self,
        id: i32,
        bases: Vec<(String, f64)>,
        modifiers: Vec<(String, String, f64, String)>,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.attribute_bases = bases;
            mob.attribute_modifiers = modifiers;
        }
    }

    /// `GossipContainer.add` with the type maximum and discard
    /// threshold. Kind indexes: 0 major_negative, 1 minor_negative,
    /// 2 minor_positive, 3 major_positive, 4 trading.
    pub(crate) fn add_gossip(&self, id: i32, player: &str, kind: usize, amount: i32) {
        const MAX: [i32; 5] = [100, 200, 25, 20, 25];
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            let entry = match mob.gossips.iter_mut().find(|(name, _)| name == player) {
                Some(entry) => entry,
                None => {
                    mob.gossips.push((player.to_owned(), [0; 5]));
                    mob.gossips.last_mut().expect("just pushed")
                }
            };
            let old = entry.1[kind];
            entry.1[kind] = if old == 0 {
                amount.min(MAX[kind])
            } else {
                (old + amount).min(MAX[kind].max(old))
            };
            if entry.1[kind] < 2 {
                entry.1[kind] = 0;
            }
        }
    }

    /// `GossipContainer.transferFrom`: hear another villager's
    /// gossips weakened by the retelling (max wins).
    pub(crate) fn transfer_gossip(&self, id: i32, source: &[(String, [i32; 5])]) {
        const DECAY: [i32; 5] = [10, 20, 5, 20, 20];
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            for (player, values) in source {
                for (index, value) in values.iter().enumerate() {
                    let decayed = value - DECAY[index];
                    if decayed < 2 {
                        continue;
                    }
                    let entry = match mob.gossips.iter_mut().find(|(name, _)| name == player) {
                        Some(entry) => entry,
                        None => {
                            mob.gossips.push((player.clone(), [0; 5]));
                            mob.gossips.last_mut().expect("just pushed")
                        }
                    };
                    entry.1[index] = entry.1[index].max(decayed);
                }
            }
        }
    }

    pub(crate) fn set_gossips(&self, id: i32, gossips: Vec<(String, [i32; 5])>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.gossips = gossips;
        }
    }

    pub(crate) fn set_villager_food_level(&self, id: i32, level: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.villager_food_level = level;
        }
    }
    /// `Villager.eatAndDigestFood`: eat until foodLevel reaches
    /// 12, then digest 12 points.
    pub(crate) fn villager_eat_and_digest(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return;
        };
        let mut slot = 0;
        while slot < mob.villager_inventory.len() && mob.villager_food_level < 12 {
            let points = villager_food_points(&mob.villager_inventory[slot].0);
            if points > 0 {
                while mob.villager_inventory[slot].1 > 0 && mob.villager_food_level < 12 {
                    mob.villager_food_level += points;
                    mob.villager_inventory[slot].1 -= 1;
                }
                if mob.villager_inventory[slot].1 == 0 {
                    mob.villager_inventory.remove(slot);
                    continue;
                }
            }
            slot += 1;
        }
        mob.villager_food_level -= 12;
    }
    /// `takeHalfStack` for food sharing: half when over half a
    /// stack, the surplus over 24 otherwise; None when neither.
    pub(crate) fn villager_take_half_food(&self, id: i32) -> Option<(String, i32)> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mob = store.mobs.get_mut(&id)?;
        for index in 0..mob.villager_inventory.len() {
            let (item, count) = &mob.villager_inventory[index];
            if *count == 0 || villager_food_points(item) == 0 {
                continue;
            }
            let taken = if *count > 32 {
                *count / 2
            } else if *count > 24 {
                *count - 24
            } else {
                continue;
            };
            let item = (*item).to_owned();
            mob.villager_inventory[index].1 -= taken;
            if mob.villager_inventory[index].1 == 0 {
                mob.villager_inventory.remove(index);
            }
            return Some((item, taken));
        }
        None
    }
    pub(crate) fn set_villager_inventory(&self, id: i32, inventory: Vec<(String, i32)>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.villager_inventory = inventory;
        }
    }

    /// `SimpleContainer.addItem` over the villager's eight slots:
    /// fill same-item stacks below 64, then free slots; returns
    /// the count that did not fit.
    pub(crate) fn villager_add_item(&self, id: i32, item: &str, mut count: i32) -> i32 {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return count;
        };
        for (name, held) in &mut mob.villager_inventory {
            if count <= 0 {
                break;
            }
            if name == item && *held < 64 {
                let moved = (64 - *held).min(count);
                *held += moved;
                count -= moved;
            }
        }
        while count > 0 && mob.villager_inventory.len() < 8 {
            let moved = count.min(64);
            mob.villager_inventory.push((item.to_owned(), moved));
            count -= moved;
        }
        count
    }

    /// Take one of `item` from the villager inventory (sowing a
    /// seed); false when it holds none.
    pub(crate) fn villager_consume_item(&self, id: i32, item: &str) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        let Some(index) = mob
            .villager_inventory
            .iter()
            .position(|(name, count)| name == item && *count > 0)
        else {
            return false;
        };
        mob.villager_inventory[index].1 -= 1;
        if mob.villager_inventory[index].1 <= 0 {
            mob.villager_inventory.remove(index);
        }
        true
    }

    pub(crate) fn set_has_chest(&self, id: i32, has_chest: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.has_chest = has_chest;
        }
    }

    /// Write the mount menu's slots back (`HorseInventoryMenu` over
    /// the mount's inventory): saddle, BODY item (only when the kind
    /// has that slot) and chest contents. Slots past the menu's reach
    /// keep what they held.
    pub(crate) fn set_mount_contents(
        &self,
        id: i32,
        saddled: bool,
        body_armor: Option<Option<String>>,
        chest_items: Vec<Option<Stack>>,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.saddled = saddled;
            if saddled {
                mob.persistent = true;
            }
            if let Some(body_armor) = body_armor {
                mob.body_armor = body_armor;
            }
            // The caller merges overflow slots past the menu's reach
            // back in before calling, so this is a plain replace.
            let keep = mob.chest_items.len().max(chest_items.len());
            let mut items = chest_items;
            items.resize(keep, None);
            mob.chest_items = items;
        }
    }

    pub(crate) fn set_chest_items(&self, id: i32, chest_items: Vec<Option<Stack>>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.chest_items = chest_items;
        }
    }

    pub(crate) fn set_body_armor(&self, id: i32, body_armor: Option<String>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.body_armor = body_armor;
        }
    }

    pub(crate) fn set_saddled(&self, id: i32, saddled: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.saddled = saddled;
            mob.persistent = true;
        }
    }

    /// Seat capacity: camel two, other mounts one.
    pub(crate) fn seat_capacity(kind: &str) -> usize {
        if kind == "minecraft:happy_ghast" {
            4
        } else if matches!(kind, "minecraft:camel" | "minecraft:camel_husk")
            || (is_boat(kind) && !kind.contains("chest"))
        {
            2
        } else {
            1
        }
    }

    /// Claim a seat (driver first); fails when full or already aboard.
    pub(crate) fn add_passenger(&self, id: i32, rider: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob)
                if mob.passengers.len() < Self::seat_capacity(&mob.kind)
                    && !mob.passengers.contains(&rider) =>
            {
                mob.passengers.push(rider);
                mob.velocity = [0.0; 3];
                true
            }
            _ => false,
        }
    }

    pub(crate) fn remove_passenger(&self, id: i32, rider: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.passengers.retain(|passenger| *passenger != rider);
        }
    }

    /// Drop a disconnecting/dead rider from whatever it was riding.
    pub(crate) fn clear_rider(&self, rider: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        for mob in store.mobs.values_mut() {
            mob.passengers.retain(|passenger| *passenger != rider);
        }
    }

    /// Charged horse jump: vertical impulse scaled by the charge
    /// (0..=100) and the mount's jump strength; only from the ground.
    pub(crate) fn mount_jump(&self, id: i32, charge: i32, jump_strength: f64) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) if mob.on_ground && !mob.passengers.is_empty() => {
                let scale = f64::from(charge.clamp(0, 100)) / 100.0;
                // Vanilla jump velocity is jump_strength at full
                // charge, with a floor so a tap still hops.
                mob.velocity[1] = jump_strength * (0.4 + 0.6 * scale);
                mob.on_ground = false;
                true
            }
            _ => false,
        }
    }

    /// Rider-driven vehicle movement (MoveVehicle): position/yaw come
    /// from the controlling client, sanity-checked by the caller.
    pub(crate) fn move_vehicle(&self, id: i32, position: [f64; 3], yaw: f32, on_ground: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.position = position;
            mob.yaw = yaw;
            mob.on_ground = on_ground;
            mob.velocity = [0.0; 3];
            mob.fall_distance = 0.0;
        }
    }

    pub(crate) fn remember_target(&self, id: i32, position: [f64; 3], tick: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.last_seen_pos = Some(position);
            mob.last_seen_tick = tick;
        }
    }

    pub(crate) fn tick_water(&self, id: i32, in_water: bool) -> u64 {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) => {
                mob.water_ticks = if in_water { mob.water_ticks + 1 } else { 0 };
                mob.water_ticks
            }
            None => 0,
        }
    }

    pub(crate) fn set_carried_block(&self, id: i32, block: Option<String>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.carried_block = block;
        }
    }

    pub(crate) fn set_rabbit_variant(&self, id: i32, variant: u8) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.rabbit_variant = variant;
            if mob.is_killer_bunny() {
                // Vanilla `requiresCustomPersistence` for the evil variant.
                mob.persistent = true;
            }
        }
    }

    pub(crate) fn set_panda_genes(&self, id: i32, main: u8, hidden: u8) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.panda_main_gene = main.min(6);
            mob.panda_hidden_gene = hidden.min(6);
        }
    }

    pub(crate) fn set_llama_data(&self, id: i32, variant: u8, strength: u8) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.llama_variant = variant.min(3);
            mob.llama_strength = strength.clamp(1, 5);
        }
    }

    pub(crate) fn set_sulfur_content(&self, id: i32, content: Option<String>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sulfur_content = content;
            if mob.sulfur_content.is_none() {
                mob.sulfur_fuse = 0;
            }
        }
    }

    /// Vanilla `SulfurCube.primeTime`: start the explosion fuse
    /// unless already primed. Returns true when this call primed it.
    pub(crate) fn prime_sulfur(&self, id: i32, fuse: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob.sulfur_fuse > 0 || fuse <= 0 {
            return false;
        }
        mob.sulfur_fuse = fuse;
        true
    }

    /// Vanilla `SulfurCube.tickFuse`: count a primed fuse down one
    /// tick; true on the tick it reaches zero and must explode.
    pub(crate) fn tick_sulfur_fuse(&self, id: i32) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return false;
        };
        if mob.sulfur_fuse <= 0 {
            return false;
        }
        mob.sulfur_fuse -= 1;
        mob.sulfur_fuse == 0
    }

    pub(crate) fn set_wool_color(&self, id: i32, color: u8) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.wool_color = color;
            mob.sheared = false;
        }
    }

    /// Restore the sheared state from a saved compound.
    pub(crate) fn set_sheared(&self, id: i32, sheared: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sheared = sheared;
        }
    }

    /// Start/stop a sheep's `EatBlockGoal` window.
    pub(crate) fn set_eat_until(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.eat_until = until;
        }
    }

    /// Start/stop an iron golem's `OfferFlowerGoal` window.
    pub(crate) fn set_offer(&self, id: i32, until: u64, target: Option<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.offer_until = until;
            mob.offer_target = target;
        }
    }

    /// Rabbit `RaidGardenGoal` state.
    pub(crate) fn set_raid(
        &self,
        id: i32,
        target: Option<[i32; 3]>,
        next_start: u64,
        since: u64,
        more_carrot_until: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.raid_target = target;
            mob.raid_next_start = next_start;
            mob.raid_since = since;
            mob.more_carrot_until = more_carrot_until;
        }
    }

    /// Schooling fish state (`FollowFlockLeaderGoal`).
    pub(crate) fn set_school(&self, id: i32, leader: Option<i32>, followers: i32, next_start: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.school_leader = leader;
            mob.school_followers = followers;
            mob.school_next_start = next_start;
        }
    }

    pub(crate) fn add_school_followers(&self, id: i32, delta: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.school_followers = (mob.school_followers + delta).max(0);
        }
    }

    /// Fox `FoxEatBerriesGoal` state.
    pub(crate) fn set_berry(
        &self,
        id: i32,
        target: Option<[i32; 3]>,
        next_search: u64,
        reached_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.berry_target = target;
            mob.berry_next_search = next_search;
            mob.berry_reached_since = reached_since;
        }
    }

    /// Zombie `ZombieAttackTurtleEggGoal` state.
    pub(crate) fn set_egg(
        &self,
        id: i32,
        target: Option<[i32; 3]>,
        next_search: u64,
        reached_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.egg_target = target;
            mob.egg_next_search = next_search;
            mob.egg_reached_since = reached_since;
        }
    }

    /// Strider `StriderGoToLavaGoal` state.
    pub(crate) fn set_lava(&self, id: i32, target: Option<[i32; 3]>, next_search: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.lava_target = target;
            mob.lava_next_search = next_search;
        }
    }

    pub(crate) fn set_fox_took_item(&self, id: i32, at: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fox_took_item_at = at;
        }
    }

    pub(crate) fn set_fox_perch(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fox_perch_until = until;
        }
    }

    pub(crate) fn set_wake_at(&self, id: i32, wake_at: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            if wake_at == 0 || mob.wake_at == 0 {
                mob.wake_at = wake_at;
            }
        }
    }

    pub(crate) fn set_last_slept(&self, id: i32, game_time: i64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.last_slept_at = Some(game_time);
        }
    }

    pub(crate) fn set_golem_detected_until(&self, id: i32, until: i64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.golem_detected_until = until;
        }
    }

    pub(crate) fn set_bed_pos(&self, id: i32, bed_pos: Option<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.bed_pos = bed_pos;
        }
    }

    pub(crate) fn set_work_pos(&self, id: i32, work_pos: Option<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.work_pos = work_pos;
        }
    }

    pub(crate) fn set_sleeping(&self, id: i32, sleeping: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sleeping = sleeping;
        }
    }

    pub(crate) fn set_rotation(&self, id: i32, yaw: f32, pitch: f32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.yaw = yaw;
            mob.pitch = pitch;
        }
    }

    pub(crate) fn set_sleep_cooldown(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sleep_cooldown_until = until;
        }
    }

    pub(crate) fn set_following_owner(&self, id: i32, following: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.following_owner = following;
        }
    }

    pub(crate) fn set_cat_pose(
        &self,
        id: i32,
        lying: bool,
        relax_one: bool,
        pose_sitting: bool,
        target: Option<([i32; 3], bool)>,
        relax_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.lying = lying;
            mob.relax_one = relax_one;
            mob.pose_sitting = pose_sitting;
            mob.cat_block_target = target;
            mob.relax_since = relax_since;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_bee_state(
        &self,
        id: i32,
        nectar: bool,
        stung: bool,
        crops: u8,
        flower: Option<[i32; 3]>,
        pollinate_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.bee_nectar = nectar;
            mob.bee_stung = stung;
            mob.bee_crops = crops;
            mob.flower_target = flower;
            mob.pollinate_since = pollinate_since;
        }
    }

    pub(crate) fn set_bee_hive(&self, id: i32, hive: Option<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.bee_hive = hive;
        }
    }

    pub(crate) fn set_dolphin_treasure(&self, id: i32, got_fish: bool, treasure: Option<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.got_fish = got_fish;
            mob.home_pos = treasure;
        }
    }

    /// One shared tick of `TicksSincePollination` for a bee.
    pub(crate) fn age_bee_without_nectar(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            if mob.bee_nectar {
                mob.bee_without_nectar = 0;
            } else {
                mob.bee_without_nectar = mob.bee_without_nectar.saturating_add(1);
            }
        }
    }

    /// A bee let out of its hive: the occupant state it went in
    /// with, its home hive and any stay-out countdown.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_bee(
        &self,
        id: i32,
        health: f32,
        baby: bool,
        nectar: bool,
        flower: Option<[i32; 3]>,
        hive: [i32; 3],
        stay_out_until: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.health = health.clamp(1.0, mob.max_health);
            mob.baby = baby;
            mob.bee_nectar = nectar;
            mob.bee_crops = 0;
            mob.flower_target = flower;
            mob.pollinate_since = 0;
            mob.bee_hive = Some(hive);
            mob.bee_stay_out_until = stay_out_until;
            mob.bee_without_nectar = 0;
            mob.persistent = true;
        }
    }

    pub(crate) fn set_panda_rest(&self, id: i32, flags: u8, rest_until: u64, cooldown: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.panda_flags = flags;
            mob.panda_rest_until = rest_until;
            mob.panda_cooldown_until = cooldown;
        }
    }

    pub(crate) fn set_puff(&self, id: i32, state: u8, since: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.puff_state = state;
            mob.puff_since = since;
        }
    }

    pub(crate) fn set_playing_dead(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.playing_dead_until = until;
        }
    }

    pub(crate) fn set_armadillo(&self, id: i32, state: u8, since: u64, danger_until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.armadillo_state = state;
            mob.armadillo_since = since;
            mob.danger_until = danger_until;
        }
    }

    pub(crate) fn set_ram(
        &self,
        id: i32,
        phase: u8,
        until: u64,
        cooldown_until: u64,
        target: [f64; 3],
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.ram_phase = phase;
            mob.ram_until = until;
            mob.ram_cooldown_until = cooldown_until;
            mob.ram_target = target;
        }
    }

    pub(crate) fn set_camel_sitting(&self, id: i32, sitting: bool, age: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.camel_sitting = sitting;
            mob.pose_change_age = age;
        }
    }

    pub(crate) fn set_stand(&self, id: i32, stand_until: u64, stand_next: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.stand_until = stand_until;
            mob.stand_next = stand_next;
        }
    }

    pub(crate) fn set_dashing(&self, id: i32, dashing: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.dashing = dashing;
        }
    }

    /// `Camel.executeRidersJump`: dash along the look with the
    /// jump-bar scale, 55-tick cooldown. False while cooling down,
    /// sitting or airborne (the jump stays pending then).
    pub(crate) fn camel_dash(&self, id: i32, amount: f64, movement_speed: f64) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob)
                if mob.on_ground
                    && !mob.camel_sitting
                    && mob.age_ticks >= mob.dash_cooldown_until
                    && !mob.passengers.is_empty() =>
            {
                let yaw = f64::from(mob.yaw).to_radians();
                mob.velocity[0] += -yaw.sin() * 22.2222 * amount * movement_speed;
                mob.velocity[2] += yaw.cos() * 22.2222 * amount * movement_speed;
                mob.velocity[1] += 1.4285 * amount * 0.42;
                mob.dashing = true;
                mob.dash_cooldown_until = mob.age_ticks + 55;
                mob.on_ground = false;
                true
            }
            _ => false,
        }
    }

    /// `AbstractNautilus.executeRidersJump`: dash along the
    /// rider's look, 1.2 in water and 0.5 on land, 40-tick
    /// cooldown.
    pub(crate) fn nautilus_dash(
        &self,
        id: i32,
        amount: f64,
        movement_speed: f64,
        yaw: f32,
        pitch: f32,
    ) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob)
                if mob.saddled
                    && mob.age_ticks >= mob.dash_cooldown_until
                    && !mob.passengers.is_empty() =>
            {
                let (yaw, pitch) = (f64::from(yaw).to_radians(), f64::from(pitch).to_radians());
                let look = [
                    -yaw.sin() * pitch.cos(),
                    -pitch.sin(),
                    yaw.cos() * pitch.cos(),
                ];
                let power = if mob.in_water { 1.2 } else { 0.5 };
                let k = power * amount * movement_speed;
                for axis in 0..3 {
                    mob.velocity[axis] += look[axis] * k;
                }
                mob.dashing = true;
                mob.dash_cooldown_until = mob.age_ticks + 40;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn set_turtle(
        &self,
        id: i32,
        home_pos: Option<[i32; 3]>,
        has_egg: bool,
        laying_egg: bool,
        lay_since: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.home_pos = home_pos;
            mob.has_egg = has_egg;
            mob.laying_egg = laying_egg;
            mob.lay_since = lay_since;
        }
    }

    pub(crate) fn set_sniffer(
        &self,
        id: i32,
        state: u8,
        since: u64,
        dig_target: Option<[i32; 3]>,
        cooldown_until: u64,
    ) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.sniffer_state = state;
            mob.sniffer_since = since;
            mob.dig_target = dig_target;
            mob.sniff_cooldown_until = cooldown_until;
        }
    }

    pub(crate) fn set_held_item(&self, id: i32, item: Option<String>, count: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.held_item = item;
            mob.held_count = count;
        }
    }

    pub(crate) fn set_peek(&self, id: i32, peek: u8, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.peek = peek;
            mob.peek_until = until;
        }
    }

    pub(crate) fn set_anger(&self, id: i32, anger: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.anger = anger.clamp(0, 150);
        }
    }

    pub(crate) fn set_drink(&self, id: i32, kind: u8, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.drink_kind = kind;
            mob.drink_until = until;
        }
    }
    pub(crate) fn set_speed_until(&self, id: i32, until: u64) {
        if let Some(mob) = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mobs
            .get_mut(&id)
        {
            mob.speed_until = until;
        }
    }

    pub(crate) fn set_fire_resistance_until(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fire_resistance_until = until;
            mob.fire_ticks = 0;
        }
    }

    pub(crate) fn set_water_breathing_until(&self, id: i32, until: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.water_breathing_until = until;
            mob.air = 300;
        }
    }

    pub(crate) fn set_fire_ticks(&self, id: i32, ticks: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.fire_ticks = ticks;
        }
    }

    pub(crate) fn set_interested(&self, id: i32, interested: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.interested = interested;
        }
    }

    /// `AgeableMob.ageUp(seconds)`: advance a baby toward adulthood
    /// (growth itself lands in the shared tick at 24_000 age ticks).
    pub(crate) fn age_up(&self, id: i32, seconds: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            if mob.baby {
                mob.age_ticks = mob.age_ticks.saturating_add(seconds * 20);
            }
        }
    }

    /// Move a mob instantly (enderman teleport), clearing velocity/path.
    pub(crate) fn teleport(&self, id: i32, position: [f64; 3]) -> bool {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        match store.mobs.get_mut(&id) {
            Some(mob) => {
                mob.position = position;
                mob.velocity = [0.0; 3];
                mob.path.clear();
                true
            }
            None => false,
        }
    }

    pub(crate) fn set_path(&self, id: i32, path: Vec<[i32; 3]>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.path = path;
        }
    }

    pub(crate) fn set_prey_target(&self, id: i32, target: Option<i32>) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.prey_target = target;
            // `Fox.setTarget(null)`: dropping the target ends the defence.
            if target.is_none() {
                mob.defending = false;
            }
        }
    }

    /// `Fox.addTrustedEntity` on a live fox (breeding trust).
    pub(crate) fn add_trusted(&self, id: i32, uuid: u128) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.trusted = fox_add_trusted(mob.trusted, uuid);
        }
    }

    /// Restore the saved `Trusted` list (already slot-folded).
    pub(crate) fn set_trusted(&self, id: i32, trusted: [Option<u128>; 2]) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.trusted = trusted;
        }
    }

    /// Record `getLastHurtByMob` for a landed hit.
    pub(crate) fn record_hurt_by(&self, id: i32, attacker: i32, seq: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.hurt_by = Some((attacker, seq, mob.age_ticks));
        }
    }

    /// Start/stop the fox DefendTrusted goal: the attacker becomes
    /// the hunt target, `DEFENDING` follows, and the defended hurt
    /// sequence is remembered so it cannot re-trigger.
    pub(crate) fn set_defend_target(&self, id: i32, target: Option<i32>, seq: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.prey_target = target;
            mob.defending = target.is_some();
            if seq != 0 {
                mob.defend_hurt_seq = seq;
            }
        }
    }

    /// Advance a creeper fuse one tick. `target_close` is the swell-goal
    /// condition (target inside 3 blocks); without it the fuse winds down
    /// at the same rate, as in the reference.
    pub(crate) fn advance_fuse(&self, id: i32, target_close: bool) -> FuseOutcome {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return FuseOutcome::Idle;
        };
        if target_close || mob.ignited {
            let primed = mob.swell == 0;
            mob.swell += 1;
            if mob.swell >= CREEPER_MAX_SWELL {
                return FuseOutcome::Explode;
            }
            if primed {
                return FuseOutcome::Primed;
            }
        } else if mob.swell > 0 {
            mob.swell -= 1;
        }
        FuseOutcome::Idle
    }

    /// Advance a guardian beam one tick toward `target` (entity ID,
    /// 0 = no valid target). Charge runs -10..duration (80 guardian,
    /// 60 elder) like the reference `GuardianAttackGoal`; losing the
    /// target resets it.
    pub(crate) fn advance_beam(&self, id: i32, target: i32) -> BeamOutcome {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return BeamOutcome::Idle;
        };
        if target == 0 {
            mob.beam_target = 0;
            mob.beam_charge = 0;
            return BeamOutcome::Idle;
        }
        if mob.beam_target != target {
            mob.beam_target = target;
            mob.beam_charge = -10;
        }
        mob.beam_charge += 1;
        let duration = if mob.kind == "minecraft:elder_guardian" {
            60
        } else {
            80
        };
        if mob.beam_charge == 0 {
            return BeamOutcome::Charging;
        }
        if mob.beam_charge >= duration {
            mob.beam_target = 0;
            mob.beam_charge = 0;
            return BeamOutcome::Strike;
        }
        BeamOutcome::Idle
    }

    /// Begin an evoker cast: warmup ticks, then the spell performs.
    pub(crate) fn begin_cast(&self, id: i32, spell_id: u8, warmup: i32, next_at: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.spell_id = spell_id;
            mob.spell_warmup = warmup;
            mob.spell_next_at = next_at;
        }
    }

    /// Tick a cast down; returns the spell ID on the performing tick.
    pub(crate) fn tick_cast(&self, id: i32) -> Option<u8> {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mob = store.mobs.get_mut(&id)?;
        if mob.spell_id == 0 {
            return None;
        }
        mob.spell_warmup -= 1;
        if mob.spell_warmup <= 0 {
            let spell = mob.spell_id;
            mob.spell_id = 0;
            return Some(spell);
        }
        None
    }

    pub(crate) fn set_lifetime(&self, id: i32, ticks: u64) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.despawn_at_age = mob.age_ticks + ticks;
        }
    }

    /// Remove summoned mobs whose lifetime elapsed (vexes).
    pub(crate) fn expire_lifetimes(&self) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        store
            .mobs
            .retain(|_, mob| mob.despawn_at_age == 0 || mob.age_ticks < mob.despawn_at_age);
    }

    /// One tick of the blaze attack goal: melee inside 2 blocks, else
    /// a 60-tick charge, three fireballs 6 ticks apart, 100-tick rest.
    pub(crate) fn blaze_attack_tick(&self, id: i32, distance_squared: f64) -> BlazeAction {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return BlazeAction::Idle;
        };
        mob.attack_timer -= 1;
        if distance_squared < 4.0 {
            if mob.attack_timer <= 0 {
                mob.attack_timer = 20;
                return BlazeAction::Melee;
            }
            return BlazeAction::Idle;
        }
        if mob.attack_timer > 0 {
            return BlazeAction::Idle;
        }
        mob.attack_step += 1;
        match mob.attack_step {
            1 => {
                mob.attack_timer = 60;
                BlazeAction::Charging
            }
            2..=4 => {
                mob.attack_timer = 6;
                BlazeAction::Shoot
            }
            _ => {
                mob.attack_timer = 100;
                mob.attack_step = 0;
                BlazeAction::Rest
            }
        }
    }

    /// One tick of the ghast shoot goal: warn at 10, fire at 20, then
    /// the goal restarts (charge resets after the shot).
    pub(crate) fn ghast_attack_tick(&self, id: i32) -> GhastAction {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(mob) = store.mobs.get_mut(&id) else {
            return GhastAction::Idle;
        };
        mob.attack_timer += 1;
        match mob.attack_timer {
            10 => GhastAction::Warn,
            20 => {
                mob.attack_timer = -40;
                GhastAction::Shoot
            }
            _ => GhastAction::Idle,
        }
    }

    /// Reset blaze/ghast attack state when the target is lost.
    pub(crate) fn reset_attack_state(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.attack_step = 0;
            mob.attack_timer = 0;
        }
    }

    pub(crate) fn set_aggressive(&self, id: i32, aggressive: bool) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.aggressive = aggressive;
        }
    }

    pub(crate) fn set_attack_state(&self, id: i32, step: i32, timer: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.attack_step = step;
            mob.attack_timer = timer;
        }
    }

    pub(crate) fn set_attack_timer(&self, id: i32, timer: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.attack_timer = timer;
        }
    }

    pub(crate) fn set_powered(&self, id: i32) {
        let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(mob) = store.mobs.get_mut(&id) {
            mob.powered = true;
        }
    }

    /// Advance loaded mobs once on the shared server tick. Returning `None`
    /// from `move_mob` means the mob's collision chunks are not resident or
    /// not entity-ticking; vanilla freezes entities there, so age and the
    /// hurt cooldown do not advance either.
    pub(crate) fn tick(
        &self,
        mut steer: impl FnMut(&MobEntity) -> Option<MobSteer>,
        mut move_mob: impl FnMut(&MobEntity, [f64; 3]) -> Result<Option<([f64; 3], bool)>, String>,
    ) -> Result<Vec<MobFallEvent>, String> {
        // Steering runs without the store lock held: goal code in
        // the steering closure writes state back through the store
        // setters, which would deadlock on a held lock.
        let mut fall_events = Vec::new();
        let mut ids: Vec<_> = self
            .store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .mobs
            .keys()
            .copied()
            .collect();
        ids.sort_unstable();
        for id in ids {
            let Some(snapshot) = self
                .store
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .mobs
                .get(&id)
                .cloned()
            else {
                continue;
            };
            let mut velocity = snapshot.velocity;
            let mut yaw = snapshot.yaw;
            if let Some(steer) = steer(&snapshot) {
                velocity[0] = steer.velocity[0];
                velocity[2] = steer.velocity[1];
                if let Some(jump) = steer.jump_velocity
                    && snapshot.on_ground
                {
                    velocity[1] = jump;
                }
                if let Some(vertical) = steer.vertical_velocity {
                    velocity[1] = vertical;
                }
                yaw = steer.yaw;
            }
            // `WitherDoNothingGoal`: a charging wither does not move.
            if snapshot.kind == "minecraft:wither" && snapshot.wither_invuln_ticks > 0 {
                velocity = [0.0; 3];
            }
            // Witch drinking stands still (SPEED_MODIFIER_DRINKING
            // -0.25 on a 0.25 base); swiftness multiplies by 1.2.
            if snapshot.kind == "minecraft:witch" {
                if snapshot.drink_kind != 0 {
                    velocity[0] = 0.0;
                    velocity[2] = 0.0;
                } else if snapshot.age_ticks < snapshot.speed_until {
                    velocity[0] *= 1.2;
                    velocity[2] *= 1.2;
                }
            }
            // FloatGoal: a land mob whose feet are in water and that
            // is not standing on the bottom swims up (the same 0.04
            // buoyancy steering uses) instead of sinking to drown.
            // Standing in shallows keeps ground contact, like the
            // vanilla jump-threshold check.
            if snapshot.in_water && !snapshot.on_ground && floats_in_water(&snapshot.kind) {
                velocity[1] = velocity[1].max(0.04);
            }
            // Living gravity default (attributes.json carries the per-kind
            // value; the owner applies the shared 0.08 until attributes
            // are wired per mob) and vanilla air drag. Flyers hold
            // altitude instead; their steering sets vertical velocity.
            if !definition(&snapshot.kind).is_some_and(|definition| definition.flies)
                && !(snapshot.in_water && is_aquatic(&snapshot.kind))
            {
                // Water: slow sink instead of full gravity; steering
                // buoyancy (land mobs) layers on top via vertical velocity.
                // Aquatic kinds are neutrally buoyant; steering owns depth.
                velocity[1] -= if snapshot.in_water { 0.01 } else { 0.08 };
            }
            let wanted = std::array::from_fn(|axis| snapshot.position[axis] + velocity[axis]);
            let Some((position, on_ground)) = move_mob(&snapshot, wanted)? else {
                continue;
            };
            for axis in [0, 2] {
                if (position[axis] - wanted[axis]).abs() > 1.0e-7 {
                    velocity[axis] = 0.0;
                }
                velocity[axis] *= if on_ground { 0.546 } else { 0.91 };
            }
            if on_ground && wanted[1] != position[1] {
                velocity[1] = 0.0;
            } else {
                velocity[1] *= if snapshot.in_water { 0.8 } else { 0.98 };
            }
            if snapshot.in_water {
                velocity[0] *= 0.8;
                velocity[2] *= 0.8;
            }
            let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
            let Some(mob) = store.mobs.get_mut(&id) else {
                continue;
            };
            mob.blocked_horizontal = [0, 2]
                .iter()
                .any(|axis| (position[*axis] - wanted[*axis]).abs() > 1.0e-7);
            // Fall damage: accumulate descent while airborne (not in
            // water, not flying), apply vanilla (distance - 3) on landing.
            let flies = definition(&snapshot.kind).is_some_and(|definition| definition.flies);
            if on_ground {
                if !snapshot.on_ground && !snapshot.in_water && !flies && mob.fall_distance > 3.0 {
                    let damage = (mob.fall_distance - 3.0).floor() as f32;
                    if damage > 0.0 && mob.health > 0.0 {
                        mob.health = (mob.health - damage).max(0.0);
                        mob.frightened_until = mob.age_ticks + 100;
                        fall_events.push(MobFallEvent {
                            id,
                            kind: mob.kind.clone(),
                            position,
                            width: mob.width,
                            died: mob.health <= 0.0,
                            equipment: mob.equipment_drops(),
                            chest_items: mob.chest_item_drops(),
                        });
                    }
                }
                mob.fall_distance = 0.0;
            } else if position[1] < snapshot.position[1] {
                mob.fall_distance += snapshot.position[1] - position[1];
            } else if position[1] > snapshot.position[1] {
                mob.fall_distance = 0.0;
            }
            if snapshot.in_water {
                mob.fall_distance = 0.0;
            }
            mob.position = position;
            mob.velocity = velocity;
            mob.yaw = yaw;
            mob.on_ground = on_ground;
            mob.age_ticks = mob.age_ticks.saturating_add(1);
            // `LivingEntity.tick` forgets `lastHurtByMob` after 100 ticks.
            if mob
                .hurt_by
                .is_some_and(|(_, _, at)| mob.age_ticks.saturating_sub(at) > 100)
            {
                mob.hurt_by = None;
            }
            if mob.invulnerable_time > 0 {
                mob.invulnerable_time -= 1;
            }
            if mob.attack_cooldown > 0 {
                mob.attack_cooldown -= 1;
            }
            if mob.fire_ticks > 0 {
                mob.fire_ticks -= 1;
            }
        }
        if fall_events.iter().any(|event| event.died) {
            let mut store = self.store.lock().unwrap_or_else(|error| error.into_inner());
            for event in &fall_events {
                if event.died {
                    store.mobs.remove(&event.id);
                }
            }
        }
        Ok(fall_events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_zombie() -> (MobEntityStore, i32) {
        let store = MobEntityStore::default();
        let id = store
            .spawn(ZOMBIE, [0.5, 64.0, 0.5], 0.0, 20.0)
            .expect("spawn zombie");
        (store, id)
    }

    #[test]
    fn tick_steering_can_write_state_back_through_setters() {
        // Regression: goal steering writes state via store setters;
        // tick must not hold the store lock while steering.
        let (store, id) = store_with_zombie();
        let events = store
            .tick(
                |mob| {
                    store.set_peek(mob.id, 30, 0);
                    None
                },
                |_mob, wanted| Ok(Some((wanted, true))),
            )
            .expect("tick");
        assert!(events.is_empty());
        assert_eq!(store.get(id).map(|mob| mob.peek), Some(30));
    }

    #[test]
    fn panda_genes_follow_the_vanilla_table() {
        assert_eq!(panda_gene(0), 1);
        assert_eq!(panda_gene(3), 5);
        assert_eq!(panda_gene(4), 6);
        assert_eq!(panda_gene(9), 4);
        assert_eq!(panda_gene(15), 0);
        for gene in 0..=6 {
            assert_eq!(panda_gene_from_name(panda_gene_name(gene)), gene);
        }
        assert_eq!(panda_gene_from_name("minecraft:brown"), 4);
        assert_eq!(panda_gene_from_name("bogus"), 0);
    }

    #[test]
    fn panda_variant_recessive_genes_need_both_copies() {
        // Dominant main genes show regardless of the hidden gene.
        assert_eq!(panda_variant(6, 0), 6); // aggressive
        assert_eq!(panda_variant(2, 5), 2); // worried
        assert_eq!(panda_variant(0, 6), 0); // normal hides aggressive
        // Recessive brown/weak only show when both genes match.
        assert_eq!(panda_variant(4, 4), 4);
        assert_eq!(panda_variant(4, 0), 0);
        assert_eq!(panda_variant(5, 5), 5);
        assert_eq!(panda_variant(5, 4), 0);
    }

    #[test]
    fn spawn_allocates_positive_id_and_full_health() {
        let (store, id) = store_with_zombie();
        let mob = store.get(id).expect("mob present");
        assert!(id > 0);
        assert_eq!(mob.kind, "minecraft:zombie");
        assert_eq!(mob.health, 20.0);
        assert_eq!(store.all().len(), 1);
    }

    #[test]
    fn restore_same_uuid_is_idempotent() {
        let store = MobEntityStore::default();
        let first = store
            .restore(
                ZOMBIE,
                42,
                [0.0, 64.0, 0.0],
                [0.0; 3],
                0.0,
                0.0,
                12.0,
                20.0,
                true,
                false,
            )
            .unwrap();
        let second = store
            .restore(
                ZOMBIE,
                42,
                [9.0, 64.0, 9.0],
                [0.0; 3],
                0.0,
                0.0,
                12.0,
                20.0,
                true,
                false,
            )
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(store.all().len(), 1);
        assert_eq!(store.get(first).unwrap().position, [0.0, 64.0, 0.0]);
    }

    #[test]
    fn float_goal_kinds_swim_up_and_others_do_not() {
        assert!(floats_in_water("minecraft:cow"));
        assert!(floats_in_water("minecraft:zombie"));
        assert!(floats_in_water("minecraft:skeleton"));
        assert!(!floats_in_water("minecraft:drowned"));
        assert!(!floats_in_water("minecraft:cod"));
        assert!(!floats_in_water("minecraft:sulfur_cube"));
        assert!(!floats_in_water("minecraft:oak_boat"));
        assert!(!floats_in_water("minecraft:minecart"));
    }

    #[test]
    fn remove_is_idempotent_and_remove_chunks_parks_by_chunk() {
        let (store, id) = store_with_zombie();
        let far = store.spawn(ZOMBIE, [100.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        store.remove_chunks(&HashSet::from([(0, 0)]));
        assert!(store.get(id).is_none());
        assert!(store.get(far).is_some());
        assert!(store.remove(far));
        assert!(!store.remove(far));
    }

    #[test]
    fn hurt_cooldown_applies_only_the_excess() {
        let (store, id) = store_with_zombie();
        let first = store.hurt(id, 5.0, [0.0; 3]).expect("fresh hit");
        assert_eq!(first.health, 15.0);
        assert!(!first.died);
        // Weaker hit inside the window is refused entirely.
        assert!(store.hurt(id, 3.0, [0.0; 3]).is_none());
        // Stronger hit applies only the excess over the previous hit.
        let excess = store.hurt(id, 8.0, [0.0; 3]).expect("excess hit");
        assert_eq!(excess.health, 12.0);
    }

    #[test]
    fn wither_charge_heals_refuses_hits_and_ends_at_220() {
        let store = MobEntityStore::default();
        let id = store.spawn(WITHER, [0.5, 64.0, 0.5], 0.0, 300.0).unwrap();
        store.make_wither_invulnerable(id);
        let mob = store.get(id).expect("wither");
        assert_eq!(mob.health, 100.0);
        assert_eq!(mob.wither_invuln_ticks, 220);
        assert!(store.hurt(id, 50.0, [0.0; 3]).is_none());
        for _ in 0..219 {
            assert!(!store.tick_wither_charge(id));
        }
        assert!(store.tick_wither_charge(id));
        let mob = store.get(id).expect("wither");
        assert_eq!(mob.wither_invuln_ticks, 0);
        assert_eq!(mob.health, 300.0);
        assert!(store.hurt(id, 50.0, [0.0; 3]).is_some());
    }

    #[test]
    fn lethal_hit_removes_the_mob() {
        let (store, id) = store_with_zombie();
        let outcome = store.hurt(id, 25.0, [0.4, 0.4, 0.0]).expect("lethal hit");
        assert!(outcome.died);
        assert_eq!(outcome.health, 0.0);
        assert!(store.get(id).is_none());
        assert!(store.hurt(id, 1.0, [0.0; 3]).is_none());
    }

    #[test]
    fn creeper_fuse_primes_winds_down_and_explodes_at_max_swell() {
        let store = MobEntityStore::default();
        let id = store.spawn(CREEPER, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert_eq!(store.advance_fuse(id, true), FuseOutcome::Primed);
        for _ in 0..10 {
            assert_eq!(store.advance_fuse(id, true), FuseOutcome::Idle);
        }
        // Target left: fuse winds down instead of exploding.
        for _ in 0..11 {
            assert_eq!(store.advance_fuse(id, false), FuseOutcome::Idle);
        }
        assert_eq!(store.get(id).unwrap().swell, 0);
        assert_eq!(store.advance_fuse(id, true), FuseOutcome::Primed);
        let mut outcome = FuseOutcome::Idle;
        for _ in 1..CREEPER_MAX_SWELL {
            outcome = store.advance_fuse(id, true);
        }
        assert_eq!(outcome, FuseOutcome::Explode);
    }

    #[test]
    fn sulfur_fuse_primes_once_and_counts_down_to_explosion() {
        let store = MobEntityStore::default();
        let id = store
            .spawn(SULFUR_CUBE, [0.5, 64.0, 0.5], 0.0, 20.0)
            .unwrap();
        assert!(!store.tick_sulfur_fuse(id));
        assert!(store.prime_sulfur(id, 120));
        // Already primed: primeTime refuses to restart the fuse.
        assert!(!store.prime_sulfur(id, 120));
        for _ in 0..119 {
            assert!(!store.tick_sulfur_fuse(id));
        }
        assert!(store.tick_sulfur_fuse(id));
        // Ejecting the content disarms a primed cube.
        assert!(store.prime_sulfur(id, 120));
        store.set_sulfur_content(id, None);
        assert_eq!(store.get(id).unwrap().sulfur_fuse, 0);
    }

    #[test]
    fn signature_effects_follow_reference_durations() {
        assert_eq!(melee_signature_effect("minecraft:cave_spider", 1), None);
        assert_eq!(
            melee_signature_effect("minecraft:cave_spider", 2),
            Some(("minecraft:poison", 140, 0))
        );
        assert_eq!(
            melee_signature_effect("minecraft:cave_spider", 3),
            Some(("minecraft:poison", 300, 0))
        );
        assert_eq!(
            melee_signature_effect("minecraft:husk", 2),
            Some(("minecraft:hunger", 280, 0))
        );
        assert_eq!(melee_signature_effect("minecraft:husk", 0), None);
        assert_eq!(
            melee_signature_effect("minecraft:wither_skeleton", 1),
            Some(("minecraft:wither", 200, 0))
        );
        assert_eq!(melee_signature_effect("minecraft:zombie", 3), None);
        assert_eq!(
            melee_signature_effect("minecraft:bee", 3),
            Some(("minecraft:poison", 360, 0))
        );
        assert_eq!(
            ranged_signature_effect("minecraft:stray"),
            Some(("minecraft:slowness", 600, 0))
        );
        assert_eq!(
            ranged_signature_effect("minecraft:bogged"),
            Some(("minecraft:poison", 100, 0))
        );
        assert_eq!(
            ranged_signature_effect("minecraft:parched"),
            Some(("minecraft:weakness", 600, 0))
        );
        assert_eq!(ranged_signature_effect("minecraft:skeleton"), None);
    }

    #[test]
    fn spider_and_creeper_definitions_resolve() {
        assert!(definition("minecraft:spider").unwrap().neutral_in_daylight);
        assert!(definition("minecraft:creeper").unwrap().explodes);
        assert_eq!(definition("minecraft:spider").unwrap().max_health, 16.0);
    }

    #[test]
    fn shearing_works_once_until_wool_regrows() {
        let store = MobEntityStore::default();
        let id = store.spawn(SHEEP, [0.5, 64.0, 0.5], 0.0, 8.0).unwrap();
        assert!(store.try_shear(id));
        assert!(!store.try_shear(id));
        assert!(store.get(id).unwrap().sheared);
        // No timer: wool returns only when the sheep eats
        // (EatBlockGoal -> set_wool_color via Sheep.ate).
        assert!(store.get(id).unwrap().sheared, "still sheared");
        store.set_wool_color(id, 0);
        assert!(!store.get(id).unwrap().sheared, "ate and regrew");
        assert!(store.try_shear(id));
    }

    #[test]
    fn guardian_beam_charges_then_strikes_and_resets_without_target() {
        let store = MobEntityStore::default();
        let id = store.spawn(GUARDIAN, [0.5, 64.0, 0.5], 0.0, 30.0).unwrap();
        let mut charging_at = None;
        let mut strike_at = None;
        for tick in 0..200 {
            match store.advance_beam(id, 99) {
                BeamOutcome::Charging => charging_at = Some(tick),
                BeamOutcome::Strike => {
                    strike_at = Some(tick);
                    break;
                }
                BeamOutcome::Idle => {}
            }
        }
        assert_eq!(charging_at, Some(9));
        assert_eq!(strike_at, Some(89));
        assert_eq!(store.get(id).unwrap().beam_target, 0);
        // Losing the target mid-charge resets.
        store.advance_beam(id, 99);
        assert_eq!(store.advance_beam(id, 0), BeamOutcome::Idle);
        assert_eq!(store.get(id).unwrap().beam_target, 0);
        assert!(definition("minecraft:elder_guardian").unwrap().beam);
    }

    #[test]
    fn evoker_cast_performs_after_warmup_and_vex_lifetime_expires() {
        let store = MobEntityStore::default();
        let id = store.spawn(EVOKER, [0.5, 64.0, 0.5], 0.0, 24.0).unwrap();
        store.begin_cast(id, 2, 3, 100);
        assert_eq!(store.tick_cast(id), None);
        assert_eq!(store.tick_cast(id), None);
        assert_eq!(store.tick_cast(id), Some(2));
        assert_eq!(store.get(id).unwrap().spell_id, 0);
        let vex = store.spawn(VEX, [0.5, 66.0, 0.5], 0.0, 14.0).unwrap();
        store.set_lifetime(vex, 1);
        store.expire_lifetimes();
        assert!(store.get(vex).is_some(), "lifetime not elapsed yet");
        store
            .tick(|_| None, |_, wanted| Ok(Some((wanted, false))))
            .unwrap();
        store.expire_lifetimes();
        assert!(store.get(vex).is_none());
        assert!(store.get(id).is_some());
    }

    #[test]
    fn blaze_volley_charges_shoots_three_then_rests() {
        let store = MobEntityStore::default();
        let id = store.spawn(BLAZE, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert!(definition("minecraft:blaze").unwrap().flies);
        let mut actions = Vec::new();
        for tick in 0..200 {
            let action = store.blaze_attack_tick(id, 100.0);
            if action != BlazeAction::Idle {
                actions.push((tick, action));
            }
        }
        assert_eq!(
            actions,
            vec![
                (0, BlazeAction::Charging),
                (60, BlazeAction::Shoot),
                (66, BlazeAction::Shoot),
                (72, BlazeAction::Shoot),
                (78, BlazeAction::Rest),
                (178, BlazeAction::Charging),
            ]
        );
        // Melee up close on a 20-tick cadence.
        store.reset_attack_state(id);
        assert_eq!(store.blaze_attack_tick(id, 1.0), BlazeAction::Melee);
        assert_eq!(store.blaze_attack_tick(id, 1.0), BlazeAction::Idle);
    }

    #[test]
    fn ghast_warns_then_shoots() {
        let store = MobEntityStore::default();
        let id = store.spawn(GHAST, [0.5, 64.0, 0.5], 0.0, 10.0).unwrap();
        let mut actions = Vec::new();
        for tick in 0..25 {
            let action = store.ghast_attack_tick(id);
            if action != GhastAction::Idle {
                actions.push((tick, action));
            }
        }
        assert_eq!(
            actions,
            vec![(9, GhastAction::Warn), (19, GhastAction::Shoot)]
        );
    }

    #[test]
    fn witch_potion_choice_follows_reference_rules() {
        assert_eq!(
            witch_potion(10.0, 20.0, false, false, false, 0.9).1,
            Some(("minecraft:slowness", 1350, 0))
        );
        assert_eq!(
            witch_potion(10.0, 20.0, true, false, false, 0.9).1,
            Some(("minecraft:poison", 675, 0))
        );
        assert_eq!(
            witch_potion(2.0, 4.0, false, false, false, 0.1).1,
            Some(("minecraft:weakness", 1350, 0))
        );
        assert_eq!(
            witch_potion(2.0, 4.0, false, false, false, 0.9),
            (6.0, None)
        );
        assert_eq!(
            ranged_signature_effect("minecraft:shulker"),
            Some(("minecraft:levitation", 200, 0))
        );
        assert_eq!(
            definition("minecraft:shulker").unwrap().projectile,
            "minecraft:shulker_bullet"
        );
    }

    #[test]
    fn tick_freezes_when_chunks_are_not_entity_ticking() {
        let (store, id) = store_with_zombie();
        store.tick(|_| None, |_, _| Ok(None)).unwrap();
        let mob = store.get(id).unwrap();
        assert_eq!(mob.position, [0.5, 64.0, 0.5]);
        assert_eq!(mob.age_ticks, 0);
    }

    #[test]
    fn tick_applies_gravity_and_ground_drag() {
        let (store, id) = store_with_zombie();
        // Free fall: the mover accepts the wanted position.
        store
            .tick(|_| None, |_, wanted| Ok(Some((wanted, false))))
            .unwrap();
        let mob = store.get(id).unwrap();
        assert!(mob.position[1] < 64.0);
        assert_eq!(mob.age_ticks, 1);
        assert!(mob.velocity[1] < 0.0);
    }

    #[test]
    fn villager_profession_is_deterministic_and_levels_with_trade_xp() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        let mob = store.get(id).unwrap();
        assert_eq!(
            mob.villager_profession.as_deref(),
            Some(villager_profession_for(mob.uuid))
        );
        assert_eq!((mob.villager_level, mob.villager_xp), (1, 0));
        assert!(!store.add_villager_xp(id, 9));
        assert!(store.add_villager_xp(id, 1));
        assert_eq!(store.get(id).unwrap().villager_level, 2);
        assert!(store.add_villager_xp(id, 1000));
        let mob = store.get(id).unwrap();
        assert_eq!((mob.villager_level, mob.villager_xp), (5, 250));
        // Non-villagers carry no profession.
        let (store, zombie) = store_with_zombie();
        assert_eq!(store.get(zombie).unwrap().villager_profession, None);
    }

    #[test]
    fn villager_offers_unlock_by_level_and_restock_on_a_new_day() {
        assert_eq!(villager_offers("minecraft:farmer", 1).len(), 2);
        assert_eq!(villager_offers("minecraft:farmer", 5).len(), 10);
        assert_eq!(villager_offers("minecraft:unknown", 3).len(), 6);
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert!(store.record_trade(id, 0, 2));
        assert!(store.record_trade(id, 0, 2));
        assert!(!store.record_trade(id, 0, 2), "out of stock");
        assert!(store.restock_if_due(id, 3_000, 0, &[2]));
        assert!(store.get(id).unwrap().trade_uses.is_empty());
        assert_eq!(
            store.get(id).unwrap().trade_demand,
            vec![2],
            "sold out: demand rises by uses"
        );
        assert!(store.record_trade(id, 0, 2));
        assert!(!store.restock_if_due(id, 4_000, 0, &[2]));
        assert_eq!(
            store.get(id).unwrap().trade_uses,
            vec![1],
            "second restock needs 2400 ticks"
        );
    }

    #[test]
    fn villager_inventory_eight_slots_add_and_consume() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert_eq!(store.villager_add_item(id, "minecraft:wheat", 70), 0);
        assert_eq!(
            store.get(id).unwrap().villager_inventory,
            vec![
                ("minecraft:wheat".to_owned(), 64),
                ("minecraft:wheat".to_owned(), 6)
            ]
        );
        // Six free slots left: 6*64 fits, the rest is leftover.
        assert_eq!(
            store.villager_add_item(id, "minecraft:bread", 500),
            500 - 6 * 64
        );
        assert_eq!(store.get(id).unwrap().villager_inventory.len(), 8);
        assert!(store.villager_consume_item(id, "minecraft:wheat"));
        assert!(!store.villager_consume_item(id, "minecraft:carrot"));
    }

    #[test]
    fn villager_eat_digest_and_share_half_food() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        // 10 bread = 40 points: excess (>= 24), half stack shared.
        assert_eq!(store.villager_add_item(id, "minecraft:bread", 10), 0);
        let mob = store.get(id).unwrap();
        assert_eq!(villager_food_in_inventory(&mob), 40);
        assert_eq!(
            store.villager_take_half_food(id),
            None,
            "10 bread is under the takeHalfStack threshold"
        );
        assert_eq!(store.villager_add_item(id, "minecraft:bread", 30), 0);
        assert_eq!(
            store.villager_take_half_food(id),
            Some(("minecraft:bread".to_owned(), 20))
        );
        // Eat until 12 (3 bread), then digest 12: level back to 0,
        // 17 bread left.
        store.villager_eat_and_digest(id);
        let mob = store.get(id).unwrap();
        assert_eq!(mob.villager_food_level, 0);
        assert_eq!(
            mob.villager_inventory,
            vec![("minecraft:bread".to_owned(), 17)]
        );
        // Hungry with only carrots: eats all 5, digests to -7.
        let id2 = store.spawn(villager, [2.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert_eq!(store.villager_add_item(id2, "minecraft:carrot", 5), 0);
        store.villager_eat_and_digest(id2);
        let mob = store.get(id2).unwrap();
        assert_eq!(mob.villager_food_level, -7);
        assert!(mob.villager_inventory.is_empty());
    }

    #[test]
    fn villager_wants_golem_after_sleeping() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert!(!villager_wants_golem(&store.get(id).unwrap(), 1_000));
        store.set_last_slept(id, 1_000);
        assert!(villager_wants_golem(&store.get(id).unwrap(), 2_000));
        // A day later the sleep is stale; a detected golem also
        // suppresses wanting for its 600 ticks.
        assert!(!villager_wants_golem(&store.get(id).unwrap(), 25_000));
        store.set_golem_detected_until(id, 2_600);
        assert!(!villager_wants_golem(&store.get(id).unwrap(), 2_000));
        assert!(villager_wants_golem(&store.get(id).unwrap(), 2_600));
    }

    #[test]
    fn villager_type_by_biome_table() {
        assert_eq!(
            villager_type_for_biome("minecraft:desert"),
            "minecraft:desert"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:badlands"),
            "minecraft:desert"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:jungle"),
            "minecraft:jungle"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:savanna"),
            "minecraft:savanna"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:snowy_plains"),
            "minecraft:snow"
        );
        assert_eq!(villager_type_for_biome("minecraft:grove"), "minecraft:snow");
        assert_eq!(
            villager_type_for_biome("minecraft:swamp"),
            "minecraft:swamp"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:taiga"),
            "minecraft:taiga"
        );
        assert_eq!(
            villager_type_for_biome("minecraft:plains"),
            "minecraft:plains"
        );
        assert_eq!(villager_type_for_biome(""), "minecraft:plains");
    }

    #[test]
    fn villager_can_breed_food_cooldown_and_saved_age() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        // Hungry adult cannot breed; 3 bread = 12 points can.
        assert!(!villager_can_breed(&store.get(id).unwrap()));
        assert_eq!(store.villager_add_item(id, "minecraft:bread", 3), 0);
        assert!(villager_can_breed(&store.get(id).unwrap()));
        // Sleeping blocks it, as does the post-birth cooldown, which
        // persists as positive Age and restores as a cooldown.
        store.set_sleeping(id, true);
        assert!(!villager_can_breed(&store.get(id).unwrap()));
        store.set_sleeping(id, false);
        store.set_breed_cooldown(id);
        let mob = store.get(id).unwrap();
        assert!(!villager_can_breed(&mob));
        assert_eq!(saved_age(&mob), 6_000);
        let id2 = store.spawn(villager, [2.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        store.restore_baby(id2, 6_000, false);
        let mob2 = store.get(id2).unwrap();
        assert!(!mob2.baby);
        assert_eq!(saved_age(&mob2), 6_000);
        // Pairing remembers both sides; only the initiator has the
        // birth tick, and clearing forgets it.
        store.set_breed_pair(id, id2, 275);
        assert_eq!(store.get(id).unwrap().breed_target, Some(id2));
        assert_eq!(store.get(id).unwrap().breed_birth_at, 275);
        assert_eq!(store.get(id2).unwrap().breed_target, Some(id));
        assert_eq!(store.get(id2).unwrap().breed_birth_at, 0);
        store.clear_breed(id);
        assert_eq!(store.get(id).unwrap().breed_target, None);
    }

    #[test]
    fn villager_restock_twice_a_day_at_job_site() {
        let store = MobEntityStore::default();
        let villager = definition("minecraft:villager").expect("villager definition");
        let id = store.spawn(villager, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        let max_uses = [16, 16];
        // Nothing used: no restock.
        assert!(!store.restock_if_due(id, 2_000, 0, &max_uses));
        assert!(store.record_trade(id, 0, 16));
        // First restock of the day at the site.
        assert!(store.restock_if_due(id, 3_000, 0, &max_uses));
        assert!(store.get(id).unwrap().trade_uses.iter().all(|u| *u == 0));
        // Second needs 2400 ticks after the first.
        assert!(store.record_trade(id, 0, 16));
        assert!(!store.restock_if_due(id, 4_000, 0, &max_uses));
        assert!(store.restock_if_due(id, 5_401, 0, &max_uses));
        // Third the same day: refused.
        assert!(store.record_trade(id, 0, 16));
        assert!(!store.restock_if_due(id, 9_000, 0, &max_uses));
        // Next day: count resets (new day via check day).
        assert!(store.restock_if_due(id, 26_000, 1, &max_uses));
    }

    #[test]
    fn rider_seat_is_single_and_clears_on_disconnect() {
        let store = MobEntityStore::default();
        let horse = definition("minecraft:horse").expect("horse definition");
        let id = store.spawn(horse, [0.5, 64.0, 0.5], 0.0, 20.0).unwrap();
        assert!(store.add_passenger(id, 7));
        assert!(!store.add_passenger(id, 8));
        store.move_vehicle(id, [3.5, 64.0, 0.5], 90.0, true);
        let mob = store.get(id).unwrap();
        assert_eq!(mob.position, [3.5, 64.0, 0.5]);
        assert_eq!(mob.passengers, vec![7]);
        store.clear_rider(7);
        assert!(store.get(id).unwrap().passengers.is_empty());
        assert!(store.add_passenger(id, 8));
        // Camel takes a second passenger; charged jump needs ground.
        let camel = definition("minecraft:camel").expect("camel definition");
        let camel_id = store.spawn(camel, [0.5, 64.0, 0.5], 0.0, 32.0).unwrap();
        assert!(store.add_passenger(camel_id, 7));
        assert!(store.add_passenger(camel_id, 8));
        assert!(!store.add_passenger(camel_id, 9));
        store.remove_passenger(camel_id, 7);
        assert_eq!(store.get(camel_id).unwrap().passengers, vec![8]);
        assert!(!store.mount_jump(camel_id, 100, 0.5), "airborne spawn");
        store.move_vehicle(camel_id, [0.5, 64.0, 0.5], 0.0, true);
        assert!(store.mount_jump(camel_id, 100, 0.5));
        assert_eq!(store.get(camel_id).unwrap().velocity[1], 0.5);
    }
}

/// `VillagerFood` nutrition: bread 4, potato/carrot/beetroot 1.
pub(crate) fn villager_food_points(item: &str) -> i32 {
    match item {
        "minecraft:bread" => 4,
        "minecraft:potato" | "minecraft:carrot" | "minecraft:beetroot" => 1,
        _ => 0,
    }
}

/// `Villager.wantsToSpawnGolem`: slept within the last day and no
/// golem detected recently.
pub(crate) fn villager_wants_golem(mob: &MobEntity, now: i64) -> bool {
    mob.kind == "minecraft:villager"
        && mob.last_slept_at.is_some_and(|slept| now - slept < 24_000)
        && now >= mob.golem_detected_until
}

/// `VillagerType.byBiome`: the villager type a biome spawns.
pub(crate) fn villager_type_for_biome(biome: &str) -> &'static str {
    match biome.strip_prefix("minecraft:").unwrap_or(biome) {
        "badlands" | "desert" | "eroded_badlands" | "wooded_badlands" => "minecraft:desert",
        "bamboo_jungle" | "jungle" | "sparse_jungle" => "minecraft:jungle",
        "savanna_plateau" | "savanna" | "windswept_savanna" => "minecraft:savanna",
        "deep_frozen_ocean" | "frozen_ocean" | "frozen_river" | "ice_spikes" | "snowy_beach"
        | "snowy_taiga" | "snowy_plains" | "grove" | "snowy_slopes" | "frozen_peaks"
        | "jagged_peaks" => "minecraft:snow",
        "swamp" | "mangrove_swamp" => "minecraft:swamp",
        "old_growth_spruce_taiga"
        | "old_growth_pine_taiga"
        | "windswept_gravelly_hills"
        | "windswept_hills"
        | "taiga"
        | "windswept_forest" => "minecraft:taiga",
        _ => "minecraft:plains",
    }
}

/// `Villager.canBreed`: adult (no baby, no breeding cooldown),
/// awake, and `foodLevel + countFoodPointsInInventory() >= 12`.
pub(crate) fn villager_can_breed(mob: &MobEntity) -> bool {
    mob.kind == "minecraft:villager"
        && !mob.baby
        && mob.age_ticks >= mob.breed_cooldown_until
        && !mob.sleeping
        && mob.villager_food_level + villager_food_in_inventory(mob) >= 12
}

/// The vanilla `Age` value of a mob snapshot: negative growth left
/// for a baby, positive breeding cooldown left for an adult.
pub(crate) fn saved_age(mob: &MobEntity) -> i64 {
    if mob.baby {
        (mob.age_ticks as i64 - 24_000).clamp(-24_000, -1)
    } else {
        mob.breed_cooldown_until.saturating_sub(mob.age_ticks) as i64
    }
}

/// `countFoodPointsInInventory` for a villager snapshot.
pub(crate) fn villager_food_in_inventory(mob: &MobEntity) -> i32 {
    mob.villager_inventory
        .iter()
        .map(|(item, count)| villager_food_points(item) * count)
        .sum()
}
