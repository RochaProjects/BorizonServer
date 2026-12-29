//! Beehive occupants (`BeehiveBlockEntity`), values from the main
//! reference (`game/beehives.rs` + `beehive.rs` + `mobs/bee.rs`):
//! up to three bees stored in the block entity's `bees` list, a bee
//! with nectar stays 2400 ticks, one without 600, and a ready bee
//! only comes out when bees do not stay in the hive (night
//! 12542..23460 or rain) and the front is not blocked, unless the
//! hive is emptied in an emergency. Honey is delivered on the way
//! out (`HoneyDelivered`), not on the way in.

use horizon_world::nbt::{Compound, JavaString, Tag};

pub(crate) const MAX_OCCUPANTS: usize = 3;
pub(crate) const MIN_TICKS_WITH_NECTAR: i32 = 2400;
pub(crate) const MIN_TICKS_WITHOUT_NECTAR: i32 = 600;
/// `Bee.setStayOutOfHiveCountdown`.
pub(crate) const STAY_OUT_TICKS: u64 = 400;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Occupant {
    pub(crate) nectar: bool,
    pub(crate) health: f32,
    pub(crate) baby: bool,
    pub(crate) custom_name: Option<String>,
    pub(crate) ticks_in_hive: i32,
    pub(crate) min_ticks_in_hive: i32,
}

impl Occupant {
    pub(crate) fn new(nectar: bool, health: f32, baby: bool, custom_name: Option<String>) -> Self {
        Self {
            nectar,
            health,
            baby,
            custom_name,
            ticks_in_hive: 0,
            min_ticks_in_hive: if nectar {
                MIN_TICKS_WITH_NECTAR
            } else {
                MIN_TICKS_WITHOUT_NECTAR
            },
        }
    }

    /// `BeeData.tick`: time is up once ticks pass the minimum.
    pub(crate) fn ready(&self) -> bool {
        self.ticks_in_hive > self.min_ticks_in_hive
    }

    pub(crate) fn to_nbt(&self) -> Tag {
        let mut entity = Compound::new();
        let mut insert = |key: &str, value: Tag| {
            entity.insert(JavaString::from(key), value);
        };
        insert("id", Tag::String(JavaString::from("minecraft:bee")));
        if self.nectar {
            insert("HasNectar", Tag::Byte(1));
        }
        insert("Health", Tag::Float(self.health.to_bits()));
        if self.baby {
            // AgeableMob baby age, as saved entity NBT carries it.
            insert("Age", Tag::Int(-24000));
        }
        if let Some(name) = &self.custom_name {
            insert("CustomName", Tag::String(JavaString::from(name.as_str())));
        }
        Tag::compound([
            ("entity_data", Tag::Compound(entity)),
            ("ticks_in_hive", Tag::Int(self.ticks_in_hive)),
            ("min_ticks_in_hive", Tag::Int(self.min_ticks_in_hive)),
        ])
    }

    pub(crate) fn from_nbt(tag: &Tag) -> Option<Self> {
        let data = tag.get("entity_data")?;
        if !matches!(data, Tag::Compound(_)) {
            return None;
        }
        let id = match data.get("id") {
            Some(Tag::String(id)) => id.to_string_lossy(),
            _ => return None,
        };
        if id != "minecraft:bee" {
            return None;
        }
        let nectar = match data.get("HasNectar") {
            Some(Tag::Byte(v)) => *v != 0,
            Some(Tag::Int(v)) => *v != 0,
            _ => false,
        };
        let health = match data.get("Health") {
            Some(Tag::Float(bits)) => f32::from_bits(*bits),
            Some(Tag::Double(bits)) => f64::from_bits(*bits) as f32,
            _ => 10.0,
        };
        let baby = matches!(data.get("Age"), Some(Tag::Int(age)) if *age < 0);
        let custom_name = match data.get("CustomName") {
            Some(Tag::String(name)) => Some(name.to_string_lossy()),
            _ => None,
        };
        Some(Self {
            nectar,
            health,
            baby,
            custom_name,
            ticks_in_hive: int(tag.get("ticks_in_hive"))?,
            min_ticks_in_hive: int(tag.get("min_ticks_in_hive"))?,
        })
    }
}

fn int(tag: Option<&Tag>) -> Option<i32> {
    match tag {
        Some(Tag::Byte(v)) => Some(i32::from(*v)),
        Some(Tag::Short(v)) => Some(i32::from(*v)),
        Some(Tag::Int(v)) => Some(*v),
        _ => None,
    }
}

/// The occupants of a hive block entity; a bad entry drops the
/// whole list, as the reference codec reads it.
pub(crate) fn occupants(block_entity: &Compound) -> Vec<Occupant> {
    match block_entity.get(&JavaString::from("bees")) {
        Some(Tag::List(list)) => list
            .iter()
            .map(Occupant::from_nbt)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub(crate) fn flower_pos(block_entity: &Compound) -> Option<[i32; 3]> {
    match block_entity.get(&JavaString::from("flower_pos")) {
        Some(Tag::IntArray(pos)) if pos.len() == 3 => Some([pos[0], pos[1], pos[2]]),
        _ => None,
    }
}

/// `EnvironmentAttributes.BEES_STAY_IN_HIVE`: night or rain.
pub(crate) fn bees_stay_in_hive(daytime: i64, raining: bool) -> bool {
    (12_542..23_460).contains(&daytime.rem_euclid(24_000)) || raining
}

/// `Bee.wantsToEnterHive` (pollinating is the caller's state).
pub(crate) fn wants_to_enter(
    nectar: bool,
    ticks_without_nectar: u32,
    stay: bool,
    stung: bool,
    aggro: bool,
    stay_out: bool,
) -> bool {
    !stay_out && !stung && !aggro && (nectar || ticks_without_nectar > 3600 || stay)
}

/// `HorizontalDirectionalBlock.FACING` as an x/z step.
pub(crate) fn facing_step(facing: Option<&str>) -> [i32; 2] {
    match facing {
        Some("south") => [0, 1],
        Some("west") => [-1, 0],
        Some("east") => [1, 0],
        _ => [0, -1],
    }
}

/// Honey delivered by a bee coming out with nectar: +1, rarely
/// (1 in 100) +2, never past 5; `None` when already full.
pub(crate) fn honey_after_delivery(level: i32, rare_roll: u64) -> Option<i32> {
    if level >= 5 {
        return None;
    }
    let mut increase = if rare_roll % 100 == 0 { 2 } else { 1 };
    if level + increase > 5 {
        increase -= 1;
    }
    Some(level + increase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupant_stay_depends_on_nectar() {
        assert_eq!(
            Occupant::new(true, 10.0, false, None).min_ticks_in_hive,
            2400
        );
        assert_eq!(
            Occupant::new(false, 10.0, false, None).min_ticks_in_hive,
            600
        );
    }

    #[test]
    fn occupant_nbt_round_trips() {
        let bee = Occupant {
            ticks_in_hive: 601,
            ..Occupant::new(true, 7.5, true, Some("Zumbido".into()))
        };
        assert_eq!(Occupant::from_nbt(&bee.to_nbt()), Some(bee));
    }

    #[test]
    fn a_bad_occupant_drops_the_whole_list() {
        let mut hive = Compound::new();
        hive.insert(
            JavaString::from("bees"),
            Tag::List(vec![
                Occupant::new(false, 10.0, false, None).to_nbt(),
                Tag::compound([("ticks_in_hive", Tag::Int(3))]),
            ]),
        );
        assert!(occupants(&hive).is_empty());
    }

    #[test]
    fn bees_stay_in_at_night_and_in_rain() {
        assert!(!bees_stay_in_hive(1_000, false));
        assert!(bees_stay_in_hive(13_000, false));
        assert!(bees_stay_in_hive(1_000, true));
        assert!(!bees_stay_in_hive(23_460, false));
    }

    #[test]
    fn wants_to_enter_rules() {
        assert!(wants_to_enter(true, 0, false, false, false, false));
        assert!(wants_to_enter(false, 3601, false, false, false, false));
        assert!(wants_to_enter(false, 0, true, false, false, false));
        assert!(!wants_to_enter(false, 3600, false, false, false, false));
        assert!(!wants_to_enter(true, 0, false, true, false, false));
        assert!(!wants_to_enter(true, 0, false, false, true, false));
        assert!(!wants_to_enter(true, 0, false, false, false, true));
    }

    #[test]
    fn honey_delivery_caps_at_five() {
        assert_eq!(honey_after_delivery(0, 1), Some(1));
        assert_eq!(honey_after_delivery(0, 100), Some(2));
        assert_eq!(honey_after_delivery(4, 100), Some(5));
        assert_eq!(honey_after_delivery(5, 100), None);
    }
}
