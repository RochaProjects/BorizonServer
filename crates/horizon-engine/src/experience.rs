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

/// Add experience points while preserving the normalized progress fraction
/// across level thresholds, as `Experience::give` does.
pub(crate) fn give_points(level: &mut i32, progress: &mut f32, total: &mut i32, points: u32) {
    fn needed(level: i32) -> i32 {
        if level >= 30 {
            112 + (level - 30) * 9
        } else if level >= 15 {
            37 + (level - 15) * 5
        } else {
            7 + level * 2
        }
    }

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
