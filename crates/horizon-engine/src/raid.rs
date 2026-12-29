//! Raid wave composition (`Raid` in the reference): the raider types,
//! their per-wave spawn counts and the bonus-wave rules. The game side
//! (spawning, boss bar, omen effects) lives in `play.rs`.

use horizon_core::random::{LegacyRandom, RandomSource};

/// `Raid.MAX_OMEN_LEVEL` clamp for `absorbRaidOmen`.
pub(crate) const MAX_OMEN_LEVEL: i32 = 5;
/// `Raid.PRE_RAID_TICKS`: the countdown before each wave.
pub(crate) const PRE_RAID_TICKS: i32 = 300;
/// `Raid.POST_RAID_TICKS` limit before victory is declared.
pub(crate) const POST_RAID_LIMIT: i32 = 40;
/// Celebration ticks the victory/defeat bar stays up.
pub(crate) const CELEBRATION_TICKS: i32 = 600;
/// `Raid.RAID_TIMEOUT_TICKS`.
pub(crate) const TIMEOUT_TICKS: i64 = 48_000;
/// `HERO_OF_THE_VILLAGE_DURATION`.
pub(crate) const HERO_DURATION: i32 = 48_000;
/// `Raids.getNearbyRaid(pos, 9216)`: within 96 blocks.
pub(crate) const VALID_RADIUS_SQR: f64 = 9216.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RaiderType {
    Vindicator,
    Evoker,
    Pillager,
    Witch,
    Ravager,
}

impl RaiderType {
    pub(crate) const ALL: [Self; 5] = [
        Self::Vindicator,
        Self::Evoker,
        Self::Pillager,
        Self::Witch,
        Self::Ravager,
    ];

    pub(crate) fn entity(self) -> &'static str {
        match self {
            Self::Vindicator => "minecraft:vindicator",
            Self::Evoker => "minecraft:evoker",
            Self::Pillager => "minecraft:pillager",
            Self::Witch => "minecraft:witch",
            Self::Ravager => "minecraft:ravager",
        }
    }

    pub(crate) fn can_be_leader(self) -> bool {
        !matches!(self, Self::Witch | Self::Ravager)
    }

    /// `spawnsPerWaveBeforeBonus`, by wave number.
    fn spawns(self) -> [i32; 8] {
        match self {
            Self::Vindicator => [0, 0, 2, 0, 1, 4, 2, 5],
            Self::Evoker => [0, 0, 0, 0, 0, 1, 1, 2],
            Self::Pillager => [0, 4, 3, 3, 4, 4, 4, 2],
            Self::Witch => [0, 0, 0, 0, 3, 0, 0, 1],
            Self::Ravager => [0, 0, 0, 1, 0, 1, 0, 2],
        }
    }
}

/// `Raid.getNumGroups`: waves per difficulty (0 peaceful to 3 hard).
pub(crate) fn num_groups(difficulty: i32) -> i32 {
    match difficulty {
        1 => 3,
        2 => 5,
        3 => 7,
        _ => 0,
    }
}

/// One raider of a wave, with the raider riding it (ravagers only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spawn {
    pub(crate) kind: RaiderType,
    pub(crate) leader: bool,
    pub(crate) rider: Option<RaiderType>,
}

/// `getDefaultNumSpawns` and `getPotentialBonusSpawns` for one type.
fn wave_count(
    random: &mut LegacyRandom,
    kind: RaiderType,
    wave: i32,
    difficulty: i32,
    groups: i32,
    bonus: bool,
) -> i32 {
    let index = if bonus { groups } else { wave } as usize;
    let base = kind.spawns()[index.min(7)];
    let easy = difficulty == 1;
    let normal = difficulty == 2;
    let extra = match kind {
        RaiderType::Vindicator | RaiderType::Pillager => {
            if easy {
                random.next_int_bound(2).unwrap_or(0)
            } else if normal {
                1
            } else {
                2
            }
        }
        RaiderType::Evoker => return base,
        RaiderType::Witch => {
            if easy || wave <= 2 || wave == 4 {
                return base;
            }
            1
        }
        RaiderType::Ravager => i32::from(!easy && bonus),
    };
    base + if extra > 0 {
        random.next_int_bound(extra + 1).unwrap_or(0)
    } else {
        0
    }
}

/// The raiders of wave `wave` (`spawnGroup`): per type the counted
/// spawns, the first able raider leading, and ravagers carrying a
/// pillager (wave 5) or an evoker then vindicators (wave 7 and later).
pub(crate) fn compose_wave(
    random: &mut LegacyRandom,
    wave: i32,
    difficulty: i32,
    groups: i32,
    bonus: bool,
) -> Vec<Spawn> {
    let mut out = Vec::new();
    let mut leader_set = false;
    for kind in RaiderType::ALL {
        let count = wave_count(random, kind, wave, difficulty, groups, bonus);
        let mut ravagers = 0;
        for _ in 0..count {
            let leader = !leader_set && kind.can_be_leader();
            leader_set |= leader;
            let mut rider = None;
            if kind == RaiderType::Ravager {
                if wave == num_groups(2) {
                    rider = Some(RaiderType::Pillager);
                } else if wave >= num_groups(3) {
                    rider = Some(if ravagers == 0 {
                        RaiderType::Evoker
                    } else {
                        RaiderType::Vindicator
                    });
                }
                ravagers += 1;
            }
            out.push(Spawn {
                kind,
                leader,
                rider,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_by_difficulty() {
        assert_eq!(num_groups(0), 0);
        assert_eq!(num_groups(1), 3);
        assert_eq!(num_groups(2), 5);
        assert_eq!(num_groups(3), 7);
    }

    #[test]
    fn first_wave_is_pillagers_with_a_leader() {
        let mut random = LegacyRandom::new(42);
        let wave = compose_wave(&mut random, 1, 2, num_groups(2), false);
        assert!(!wave.is_empty());
        assert_eq!(wave.iter().filter(|s| s.leader).count(), 1);
        // Pillager base 4 plus the normal extra roll of 0..=1; a
        // vindicator can also roll in on its extra.
        let pillagers = wave
            .iter()
            .filter(|s| s.kind == RaiderType::Pillager)
            .count();
        assert!((4..=5).contains(&(pillagers as i32)));
    }

    #[test]
    fn hard_final_wave_has_ravager_riders() {
        let mut random = LegacyRandom::new(7);
        let wave = compose_wave(&mut random, 7, 3, num_groups(3), false);
        let ravagers: Vec<_> = wave
            .iter()
            .filter(|s| s.kind == RaiderType::Ravager)
            .collect();
        assert_eq!(ravagers.len(), 2);
        assert_eq!(ravagers[0].rider, Some(RaiderType::Evoker));
        assert_eq!(ravagers[1].rider, Some(RaiderType::Vindicator));
        assert_eq!(wave.iter().filter(|s| s.leader).count(), 1);
    }
}
