//! Server-side player experience arithmetic.

/// Experience dropped on death, matching the vanilla player reward rule.
pub(crate) fn death_reward(level: i32, keep: bool) -> u32 {
    if keep {
        0
    } else {
        level.wrapping_mul(7).clamp(0, 100) as u32
    }
}

/// Advance the per-player orb pickup delay once and report whether pickup is ready.
pub(crate) fn advance_pickup_delay(delay: &mut u8) -> bool {
    *delay = delay.saturating_sub(1);
    *delay == 0
}

/// XP from a player breaking an experience-bearing block. Draw the block's
/// vanilla range before applying Silk Touch/game-rule/mode suppressions,
/// matching `BlockBehaviour.spawnAfterBreak`'s random-stream ordering.
pub(crate) fn block_break_reward<R: horizon_core::random::RandomSource>(
    random: &mut R,
    block: &str,
    creative: bool,
    block_drops: bool,
    silk_touch: bool,
) -> Option<u32> {
    let reward = horizon_world::level::removal::break_experience(random, block)?;
    let is_spawner = block == "minecraft:spawner" || block == "spawner";
    (block_drops && !creative && (!silk_touch || is_spawner)).then_some(reward)
}

/// Points needed to advance from `level` to the next (vanilla
/// `Player.getXpNeededForNextLevel`).
pub(crate) fn needed(level: i32) -> i32 {
    if level >= 30 {
        112 + (level - 30) * 9
    } else if level >= 15 {
        37 + (level - 15) * 5
    } else {
        7 + level * 2
    }
}

/// Cumulative points at the start of `level`.
pub(crate) fn total_for_level(level: i32) -> i32 {
    let mut total = 0_i64;
    for current in 0..level.max(0) {
        total += i64::from(needed(current));
    }
    total.min(i64::from(i32::MAX)) as i32
}

/// Derive level/progress from a total point count (`/xp set ... points`
/// and negative `/xp add ... points`).
pub(crate) fn set_from_total(level: &mut i32, progress: &mut f32, total: &mut i32, points: i32) {
    *total = points.max(0);
    *level = 0;
    let mut remaining = *total;
    while remaining >= needed(*level) {
        remaining -= needed(*level);
        *level += 1;
    }
    *progress = remaining as f32 / needed(*level) as f32;
}

/// Apply a `/xp add|set <amount> [points|levels]` operation. Adding
/// levels below zero resets everything, as vanilla
/// `giveExperienceLevels` does; setting levels zeroes progress and
/// re-derives the total from the level.
pub(crate) fn apply(
    level: &mut i32,
    progress: &mut f32,
    total: &mut i32,
    amount: i32,
    levels: bool,
    set: bool,
) {
    if set {
        if levels {
            *level = amount.max(0);
            *progress = 0.0;
            *total = total_for_level(*level);
        } else {
            set_from_total(level, progress, total, amount);
        }
    } else if levels {
        *level += amount;
        if *level < 0 {
            *level = 0;
            *progress = 0.0;
            *total = 0;
        }
    } else if amount > 0 {
        give_points(level, progress, total, amount as u32);
    } else if amount < 0 {
        set_from_total(level, progress, total, *total + amount);
    }
}

/// Add experience points while preserving the normalized progress fraction
/// across level thresholds, as `Experience::give` does.
pub(crate) fn give_points(level: &mut i32, progress: &mut f32, total: &mut i32, points: u32) {
    let points = points.min(i32::MAX as u32) as i32;
    *progress += points as f32 / needed(*level) as f32;
    *total = total.saturating_add(points).max(0);
    while *progress >= 1.0 {
        *progress = (*progress - 1.0) * needed(*level) as f32;
        *level += 1;
        *progress /= needed(*level) as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn death_reward_matches_level_rule() {
        assert_eq!(death_reward(0, false), 0);
        assert_eq!(death_reward(1, false), 7);
        assert_eq!(death_reward(14, false), 98);
        assert_eq!(death_reward(15, false), 100);
        assert_eq!(death_reward(30, false), 100);
        assert_eq!(death_reward(30, true), 0);
    }

    #[test]
    fn give_adds_total_and_normalizes_progress_on_level_up() {
        let (mut level, mut progress, mut total) = (0, 0.0, 0);
        give_points(&mut level, &mut progress, &mut total, 7);
        assert_eq!(level, 1);
        assert!((progress - 0.0).abs() < f32::EPSILON);
        assert_eq!(total, 7);

        let (mut level, mut progress, mut total) = (1, 0.5, 4);
        give_points(&mut level, &mut progress, &mut total, 9);
        assert_eq!(level, 2);
        assert!((progress - (4.5_f32 / 11.0)).abs() < 1e-6);
        assert_eq!(total, 13);
    }

    #[test]
    fn xp_set_and_negative_add_derive_level_and_progress_from_total() {
        let (mut level, mut progress, mut total) = (0, 0.0, 0);
        apply(&mut level, &mut progress, &mut total, 100, false, true);
        // Levels 0..6 cost 7+9+11+13+15+17+19 = 91; 9 into level 7 (21).
        assert_eq!((level, total), (7, 100));
        assert!((progress - 9.0 / 21.0).abs() < 1e-6);

        apply(&mut level, &mut progress, &mut total, -100, false, false);
        assert_eq!((level, total), (0, 0));
        assert_eq!(progress, 0.0);

        apply(&mut level, &mut progress, &mut total, 30, true, true);
        assert_eq!((level, progress), (30, 0.0));
        assert_eq!(total, total_for_level(30));

        // Adding levels below zero resets, like vanilla.
        apply(&mut level, &mut progress, &mut total, -31, true, false);
        assert_eq!((level, progress, total), (0, 0.0, 0));
    }

    #[test]
    fn two_tick_pickup_delay_blocks_one_tick_between_collections() {
        let mut delay = 0;
        assert!(advance_pickup_delay(&mut delay));
        delay = 2;
        assert!(!advance_pickup_delay(&mut delay));
        assert_eq!(delay, 1);
        assert!(advance_pickup_delay(&mut delay));
        assert_eq!(delay, 0);
    }

    #[test]
    fn block_break_xp_respects_mode_rules_and_silk_touch() {
        use horizon_core::random::LegacyRandom;

        let mut random = LegacyRandom::new(42);
        assert_eq!(
            block_break_reward(&mut random, "minecraft:stone", false, true, false),
            None
        );

        let mut random = LegacyRandom::new(42);
        assert_eq!(
            block_break_reward(&mut random, "minecraft:diamond_ore", true, true, false),
            None
        );

        let mut random = LegacyRandom::new(42);
        assert_eq!(
            block_break_reward(&mut random, "minecraft:diamond_ore", false, false, false),
            None
        );

        let mut random = LegacyRandom::new(42);
        assert_eq!(
            block_break_reward(&mut random, "minecraft:diamond_ore", false, true, true),
            None
        );

        let mut random = LegacyRandom::new(42);
        let reward = block_break_reward(&mut random, "minecraft:spawner", false, true, true);
        assert!(reward.is_some_and(|xp| (15..=43).contains(&xp)));

        let mut random = LegacyRandom::new(42);
        let reward = block_break_reward(&mut random, "minecraft:diamond_ore", false, true, false);
        assert!(reward.is_some_and(|xp| (3..=7).contains(&xp)));
    }
}
