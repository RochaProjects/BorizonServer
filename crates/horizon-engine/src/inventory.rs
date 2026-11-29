//! Server-owned player inventory menu state for PLAY.
//!
//! Slot order follows vanilla `InventoryMenu`: result, 2x2 crafting grid,
//! armor, main inventory, hotbar, and offhand. This owner intentionally lives
//! in the dedicated engine; it has no renderer or client-game dependency.

use horizon_core::random::RandomSource;
use horizon_protocol::{
    item::{Component, SavedNbtContext, Stack, component},
    packets::play,
};
use horizon_world::nbt::Tag;

pub(crate) const PLAYER_MENU_SLOTS: usize = 46;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlayerInventory {
    slots: Vec<Option<Stack>>,
    carried: Option<Stack>,
    state_id: i32,
}

impl Default for PlayerInventory {
    fn default() -> Self {
        Self {
            slots: vec![None; PLAYER_MENU_SLOTS],
            carried: None,
            state_id: 0,
        }
    }
}

impl PlayerInventory {
    /// Restore vanilla `Inventory` slots from a DataFixed player compound.
    pub(crate) fn load_saved(&mut self, player: &Tag, nbt: &SavedNbtContext) -> Result<(), String> {
        self.slots.fill(None);
        let Some(Tag::List(items)) = player.get("Inventory") else {
            return Ok(());
        };
        for item in items {
            let saved_slot = match item.get("Slot") {
                Some(Tag::Byte(slot)) => i16::from(*slot),
                Some(Tag::Int(slot)) => i16::try_from(*slot).unwrap_or(i16::MIN),
                _ => continue,
            };
            let Some(slot) = menu_slot(saved_slot) else {
                continue;
            };
            let stack = nbt
                .read(item)
                .map_err(|error| format!("decode player inventory slot {saved_slot}: {error}"))?;
            self.slots[slot] = (stack.count > 0).then_some(stack);
        }
        Ok(())
    }

    /// Encode the server-owned inventory using vanilla's player NBT slot
    /// numbers and current `ItemStack.CODEC` shape.
    pub(crate) fn save_nbt(&self, nbt: &SavedNbtContext) -> Result<Tag, String> {
        let mut items = Vec::new();
        // Vanilla's PlayerInventory saves main storage, armor, then offhand.
        for saved_slot in 0_i16..36 {
            let slot = if saved_slot < 9 {
                36 + usize::try_from(saved_slot).expect("hotbar slot is nonnegative")
            } else {
                usize::try_from(saved_slot).expect("inventory slot is nonnegative")
            };
            save_slot(&self.slots, &mut items, slot, saved_slot, nbt)?;
        }
        for (saved_slot, menu_slot) in [(100, 8), (101, 7), (102, 6), (103, 5)] {
            save_slot(&self.slots, &mut items, menu_slot, saved_slot, nbt)?;
        }
        save_slot(&self.slots, &mut items, 45, -106, nbt)?;
        Ok(Tag::List(items))
    }

    /// Builds the authoritative `InventoryMenu` snapshot sent when entering
    /// PLAY and when rejecting a client prediction that the server cannot
    /// apply yet. The monotonically changing state id follows the menu's
    /// 15-bit revision counter.
    pub(crate) fn content_packet(&mut self) -> play::ContainerSetContent {
        self.state_id = self.state_id.wrapping_add(1) & 0x7fff;
        play::ContainerSetContent {
            container: 0,
            state: self.state_id,
            items: self.slots.clone(),
            carried: self.carried.clone(),
        }
    }

    pub(crate) fn hotbar(&self, selected: i16) -> Option<&Stack> {
        let slot = usize::try_from(selected).ok()?;
        (slot < 9).then_some(())?;
        self.slots[36 + slot].as_ref()
    }

    pub(crate) fn feet_are_leather_boots(
        &self,
        item_ids: &horizon_protocol::registry::Ids,
    ) -> bool {
        self.slots
            .get(5)
            .and_then(Option::as_ref)
            .and_then(|stack| item_ids.name(stack.item))
            == Some("minecraft:leather_boots")
    }

    pub(crate) fn hand(&self, hand: i32, selected: i16) -> Option<&Stack> {
        match hand {
            0 => self.hotbar(selected),
            1 => self.slots[45].as_ref(),
            _ => None,
        }
    }

    /// Vanilla enchantment damage reduction comes from the four equipped
    /// armor slots. Resolve applicability by the damage type tags exported
    /// from the running Minecraft registry rather than a hard-coded ID list.
    pub(crate) fn damage_protection(
        &self,
        damage_name: &str,
        damage_types: &horizon_world::damage_source::Catalog,
        protection_id: Option<i32>,
        fire_protection_id: Option<i32>,
        blast_protection_id: Option<i32>,
        projectile_protection_id: Option<i32>,
        feather_falling_id: Option<i32>,
    ) -> f32 {
        let Some(damage_type) = damage_types.id(damage_name) else {
            return 0.0;
        };
        let is_fire = damage_types.in_tag(damage_type, "minecraft:is_fire");
        let is_explosion = damage_types.in_tag(damage_type, "minecraft:is_explosion");
        let is_projectile = damage_types.in_tag(damage_type, "minecraft:is_projectile");
        let is_fall = damage_name == "minecraft:fall";
        let mut protection = 0_i32;
        for slot in 5..=8 {
            let Some(stack) = self.slots[slot].as_ref() else {
                continue;
            };
            let Some(Component::Enchantments(enchantments)) =
                stack.component(component::ENCHANTMENTS)
            else {
                continue;
            };
            for (id, level) in enchantments {
                if *level <= 0 {
                    continue;
                }
                if Some(*id) == protection_id {
                    protection = protection.saturating_add(*level);
                }
                if is_fire && Some(*id) == fire_protection_id {
                    protection = protection.saturating_add(level.saturating_mul(2));
                }
                if is_explosion && Some(*id) == blast_protection_id {
                    protection = protection.saturating_add(level.saturating_mul(2));
                }
                if is_projectile && Some(*id) == projectile_protection_id {
                    protection = protection.saturating_add(level.saturating_mul(2));
                }
                if is_fall && Some(*id) == feather_falling_id {
                    protection = protection.saturating_add(level.saturating_mul(3));
                }
            }
        }
        protection.clamp(0, 20) as f32
    }

    /// Equipment slots in the entity protocol's ordinal order.
    pub(crate) fn equipment_snapshot(&self, selected: i16) -> Vec<(u8, Option<Stack>)> {
        [
            (0, self.hotbar(selected)),
            (1, self.slots[45].as_ref()),
            (2, self.slots[8].as_ref()),
            (3, self.slots[7].as_ref()),
            (4, self.slots[6].as_ref()),
            (5, self.slots[5].as_ref()),
        ]
        .into_iter()
        .map(|(slot, stack)| (slot, stack.cloned()))
        .collect()
    }

    pub(crate) fn set_creative_slot(&mut self, slot: i16, item: Option<Stack>) -> bool {
        let Ok(slot) = usize::try_from(slot) else {
            return false;
        };
        let Some(target) = self.slots.get_mut(slot) else {
            return false;
        };
        *target = item.filter(|stack| stack.count > 0);
        true
    }

    pub(crate) fn consume_hand(&mut self, hand: i32, selected: i16) -> bool {
        let slot = match hand {
            0 => match usize::try_from(selected) {
                Ok(slot) if slot < 9 => slot + 36,
                _ => return false,
            },
            1 => 45,
            _ => return false,
        };
        let Some(stack) = self.slots[slot].as_mut() else {
            return false;
        };
        stack.count -= 1;
        if stack.count <= 0 {
            self.slots[slot] = None;
        }
        true
    }

    pub(crate) fn set_hand_if_empty(&mut self, hand: i32, selected: i16, stack: Stack) -> bool {
        let slot = match hand {
            0 => match usize::try_from(selected) {
                Ok(slot) if slot < 9 => slot + 36,
                _ => return false,
            },
            1 => 45,
            _ => return false,
        };
        if self.slots[slot].is_some() || stack.count <= 0 {
            return false;
        }
        self.slots[slot] = Some(stack);
        true
    }

    /// Remove one item, or the complete selected stack, for vanilla's drop key.
    /// Spectators cannot drop items; creative players can, matching the server
    /// player's `drop(boolean)` path.
    pub(crate) fn take_held_drop(
        &mut self,
        selected: i16,
        all: bool,
        spectator: bool,
    ) -> Option<Stack> {
        if spectator {
            return None;
        }
        let slot = 36 + usize::try_from(selected).ok()?;
        let stack = self.slots.get_mut(slot)?.as_mut()?;
        if stack.count <= 0 {
            return None;
        }
        let count = if all { stack.count } else { 1 };
        let mut dropped = stack.clone();
        dropped.count = count;
        stack.count -= count;
        if stack.count == 0 {
            self.slots[slot] = None;
        }
        Some(dropped)
    }

    /// Swap the selected hotbar stack with the offhand slot.
    pub(crate) fn swap_offhand(&mut self, selected: i16) -> bool {
        let Ok(selected) = usize::try_from(selected) else {
            return false;
        };
        if selected >= 9 {
            return false;
        }
        self.slots.swap(36 + selected, 45);
        true
    }

    /// Deterministic no-enchantment fixture helper. Gameplay uses
    /// `damage_hotbar_tool_with_unbreaking` and the level random source.
    #[cfg(test)]
    pub(crate) fn damage_hotbar_tool(
        &mut self,
        selected: i16,
        base_damage: i32,
        default_max_damage: i32,
    ) -> bool {
        let mut random = horizon_core::random::LegacyRandom::new(0);
        self.damage_hotbar_tool_with_unbreaking(
            selected,
            base_damage,
            default_max_damage,
            None,
            &mut random,
        )
    }

    /// Apply `ItemStack.hurtAndBreak` to a tool, evaluating the vanilla
    /// `minecraft:item_damage` Unbreaking effect over the captured stack.
    pub(crate) fn damage_hotbar_tool_with_unbreaking(
        &mut self,
        selected: i16,
        base_damage: i32,
        default_max_damage: i32,
        unbreaking_id: Option<i32>,
        random: &mut impl RandomSource,
    ) -> bool {
        let Ok(selected) = usize::try_from(selected) else {
            return false;
        };
        if selected >= 9 || base_damage <= 0 {
            return false;
        }
        let slot = 36 + selected;
        let Some(stack) = self.slots[slot].as_mut() else {
            return false;
        };
        if stack.component(component::UNBREAKABLE).is_some() {
            return false;
        }
        let has_damage = stack.component(component::DAMAGE).is_some()
            || (default_max_damage > 0 && !stack.removed.contains(&component::DAMAGE));
        if !has_damage || stack.removed.contains(&component::DAMAGE) {
            return false;
        }
        let max_damage = match stack.component(component::MAX_DAMAGE) {
            Some(Component::Int(value)) => *value,
            Some(_) => 0,
            None if stack.removed.contains(&component::MAX_DAMAGE) => 0,
            None => default_max_damage.max(0),
        };
        if max_damage <= 0 {
            return false;
        }
        let unbreaking_level = unbreaking_id
            .and_then(
                |unbreaking_id| match stack.component(component::ENCHANTMENTS) {
                    Some(Component::Enchantments(enchantments)) => enchantments
                        .iter()
                        .find(|(id, level)| *id == unbreaking_id && *level > 0)
                        .map(|(_, level)| *level),
                    _ => None,
                },
            )
            .unwrap_or(0);
        let mut damage = 0_i32;
        let wear_probability = if unbreaking_level > 0 {
            1.0 / (unbreaking_level as f32 + 1.0)
        } else {
            1.0
        };
        for _ in 0..base_damage {
            if unbreaking_level <= 0 || random.next_float() < wear_probability {
                damage = damage.saturating_add(1);
            }
        }
        if damage == 0 {
            return false;
        }
        let next_damage = stack.damage().max(0).saturating_add(damage);
        if next_damage >= max_damage {
            stack.count -= 1;
            if stack.count <= 0 {
                self.slots[slot] = None;
            } else {
                set_stack_damage(stack, 0);
            }
        } else {
            set_stack_damage(stack, next_damage);
        }
        true
    }

    /// Apply the Mending portion of one experience-orb pickup. Vanilla only
    /// considers currently equipped items (main hand, offhand, armor); the
    /// remaining XP is returned for ordinary player XP progression.
    pub(crate) fn mend_equipped<R: RandomSource>(
        &mut self,
        selected: i16,
        points: u32,
        mending_id: Option<i32>,
        mut default_max_damage: impl FnMut(i32) -> i32,
        random: &mut R,
    ) -> (u32, bool) {
        let Some(mending_id) = mending_id else {
            return (points, false);
        };
        let Ok(selected) = usize::try_from(selected) else {
            return (points, false);
        };
        if selected >= 9 || points == 0 {
            return (points, false);
        }
        let mut candidates = [36 + selected, 45, 8, 7, 6, 5]
            .into_iter()
            .filter(|slot| {
                let Some(stack) = self.slots[*slot].as_ref() else {
                    return false;
                };
                let has_mending = matches!(
                    stack.component(component::ENCHANTMENTS),
                    Some(Component::Enchantments(enchantments))
                        if enchantments.iter().any(|(id, level)| *id == mending_id && *level > 0)
                );
                let max_damage = match stack.component(component::MAX_DAMAGE) {
                    Some(Component::Int(value)) => *value,
                    Some(_) => 0,
                    None if stack.removed.contains(&component::MAX_DAMAGE) => 0,
                    None => default_max_damage(stack.item),
                };
                has_mending && max_damage > 0 && stack.damage() > 0
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return (points, false);
        }

        let mut remaining_points = points;
        let mut repaired_any = false;
        while remaining_points > 0 && !candidates.is_empty() {
            let choice = random.next_int_bound(candidates.len() as i32).unwrap_or(0) as usize;
            let slot = candidates[choice];
            let stack = self.slots[slot]
                .as_mut()
                .expect("Mending candidate remains present");
            let max_damage = match stack.component(component::MAX_DAMAGE) {
                Some(Component::Int(value)) => *value,
                Some(_) => 0,
                None if stack.removed.contains(&component::MAX_DAMAGE) => 0,
                None => default_max_damage(stack.item),
            };
            let damage = stack.damage().clamp(0, max_damage);
            let repair = damage.min(remaining_points.saturating_mul(2).min(i32::MAX as u32) as i32);
            set_stack_damage(stack, damage - repair);
            remaining_points = remaining_points.saturating_sub((repair / 2) as u32);
            repaired_any |= repair > 0;
            if damage == repair {
                candidates.remove(choice);
            }
        }
        (remaining_points, repaired_any)
    }

    /// Take every stored stack when vanilla death drops are enabled. The
    /// carried stack is included because closing the dead player's container
    /// returns/drops that cursor stack as part of the same lifecycle.
    pub(crate) fn take_death_drops(&mut self) -> Vec<Stack> {
        let mut drops = self.carried.take().into_iter().collect::<Vec<_>>();
        drops.extend(self.slots.iter_mut().filter_map(Option::take));
        drops
    }

    /// Insert as much of a server-authored stack as the vanilla player
    /// inventory can hold. Returns the amount accepted; the caller retains
    /// any remainder in its item entity.
    pub(crate) fn insert_stack(&mut self, stack: &Stack, max_stack: i32) -> i32 {
        let limit = max_stack.max(1);
        let mut remaining = stack.count.max(0);
        for slot in &mut self.slots[9..45] {
            let Some(existing) = slot else { continue };
            if existing.item != stack.item
                || existing.added != stack.added
                || existing.removed != stack.removed
            {
                continue;
            }
            let room = (limit - existing.count).max(0);
            let moved = room.min(remaining);
            existing.count += moved;
            remaining -= moved;
            if remaining == 0 {
                return stack.count.max(0);
            }
        }
        for slot in &mut self.slots[9..45] {
            if slot.is_some() {
                continue;
            }
            let moved = limit.min(remaining);
            let mut inserted = stack.clone();
            inserted.count = moved;
            *slot = Some(inserted);
            remaining -= moved;
            if remaining == 0 {
                break;
            }
        }
        stack.count.max(0) - remaining
    }

    /// Apply the ordinary left/right pickup input for player storage slots.
    /// The client-provided changed-slot list is never trusted; the owner
    /// produces a fresh full snapshot after the operation.
    pub(crate) fn click_storage(
        &mut self,
        slot: i16,
        button: i8,
        input: i32,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        if input != 0
            || !(0..=1).contains(&button)
            || !(9..PLAYER_MENU_SLOTS as i16).contains(&slot)
        {
            return false;
        }
        let slot = usize::try_from(slot).expect("validated storage slot");
        match (button, self.carried.take(), self.slots[slot].take()) {
            (0, None, Some(stack)) => self.carried = Some(stack),
            (0, Some(carried), None) => self.slots[slot] = Some(carried),
            (0, Some(mut carried), Some(mut existing))
                if carried.item == existing.item
                    && carried.added == existing.added
                    && carried.removed == existing.removed =>
            {
                let limit = max_stack(existing.item).max(1);
                let moved = (limit - existing.count).max(0).min(carried.count);
                existing.count += moved;
                carried.count -= moved;
                self.slots[slot] = Some(existing);
                self.carried = (carried.count > 0).then_some(carried);
            }
            (0, Some(carried), Some(existing)) => {
                self.carried = Some(existing);
                self.slots[slot] = Some(carried);
            }
            (1, None, Some(mut stack)) => {
                let take = (stack.count + 1) / 2;
                stack.count -= take;
                self.carried = Some(Stack {
                    count: take,
                    ..stack.clone()
                });
                self.slots[slot] = (stack.count > 0).then_some(stack);
            }
            (1, Some(mut carried), None) => {
                let mut placed = carried.clone();
                placed.count = 1;
                self.slots[slot] = Some(placed);
                carried.count -= 1;
                self.carried = (carried.count > 0).then_some(carried);
            }
            (1, Some(mut carried), Some(mut existing))
                if carried.item == existing.item
                    && carried.added == existing.added
                    && carried.removed == existing.removed =>
            {
                if existing.count < max_stack(existing.item).max(1) {
                    existing.count += 1;
                    carried.count -= 1;
                }
                self.slots[slot] = Some(existing);
                self.carried = (carried.count > 0).then_some(carried);
            }
            (1, Some(carried), Some(existing)) => {
                self.carried = Some(existing);
                self.slots[slot] = Some(carried);
            }
            (0 | 1, None, None) => {}
            _ => unreachable!("button was validated"),
        }
        true
    }

    pub(crate) fn state_id(&self) -> i32 {
        self.state_id
    }
}

fn menu_slot(saved_slot: i16) -> Option<usize> {
    match saved_slot {
        0..=8 => Some(36 + usize::try_from(saved_slot).ok()?),
        9..=35 => Some(usize::try_from(saved_slot).ok()?),
        100 => Some(8),
        101 => Some(7),
        102 => Some(6),
        103 => Some(5),
        -106 => Some(45),
        _ => None,
    }
}

fn set_stack_damage(stack: &mut Stack, damage: i32) {
    stack.added.retain(|(kind, _)| *kind != component::DAMAGE);
    stack
        .added
        .push((component::DAMAGE, Component::Int(damage)));
    stack.removed.retain(|kind| *kind != component::DAMAGE);
    stack.wire = Default::default();
}

fn save_slot(
    slots: &[Option<Stack>],
    items: &mut Vec<Tag>,
    menu_slot: usize,
    saved_slot: i16,
    nbt: &SavedNbtContext,
) -> Result<(), String> {
    let Some(stack) = slots.get(menu_slot) else {
        return Err(format!("invalid player inventory menu slot {menu_slot}"));
    };
    let Some(stack) = stack else {
        return Ok(());
    };
    let mut item = nbt
        .write(stack)
        .map_err(|error| format!("encode player inventory slot {saved_slot}: {error}"))?;
    let Tag::Compound(fields) = &mut item else {
        return Err("item stack encoder returned a non-compound NBT value".into());
    };
    fields.insert("Slot".into(), Tag::Byte(saved_slot as i8));
    items.push(item);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_core::random::LegacyRandom;

    #[test]
    fn inventory_menu_snapshot_has_vanilla_slot_count_and_revision() {
        let mut inventory = PlayerInventory::default();
        let first = inventory.content_packet();
        assert_eq!(first.container, 0);
        assert_eq!(first.state, 1);
        assert_eq!(first.items.len(), PLAYER_MENU_SLOTS);
        assert!(first.items.iter().all(Option::is_none));
        assert!(first.carried.is_none());

        let second = inventory.content_packet();
        assert_eq!(second.state, 2);
    }

    #[test]
    fn inventory_uses_vanilla_hotbar_menu_slots() {
        let mut inventory = PlayerInventory::default();
        let stack = Stack::new(1, 3);
        inventory.slots[36] = Some(stack.clone());
        assert_eq!(inventory.hotbar(0), Some(&stack));
        assert_eq!(inventory.hotbar(1), None);
    }

    #[test]
    fn pickup_insert_merges_matching_stacks_then_uses_empty_slots() {
        let mut inventory = PlayerInventory::default();
        inventory.slots[9] = Some(Stack::new(4, 60));
        let incoming = Stack::new(4, 8);
        assert_eq!(inventory.insert_stack(&incoming, 64), 8);
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 64);
        assert_eq!(inventory.slots[10].as_ref().unwrap().count, 4);

        let mut full = PlayerInventory::default();
        for slot in &mut full.slots[9..PLAYER_MENU_SLOTS] {
            *slot = Some(Stack::new(9, 64));
        }
        full.slots[9] = Some(Stack::new(4, 64));
        assert_eq!(full.insert_stack(&incoming, 64), 0);
    }

    #[test]
    fn storage_clicks_move_and_split_stacks_using_server_state() {
        let mut inventory = PlayerInventory::default();
        inventory.slots[9] = Some(Stack::new(4, 5));
        assert!(inventory.click_storage(9, 1, 0, |_| 64));
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 2);
        assert_eq!(inventory.carried.as_ref().unwrap().count, 3);
        assert!(inventory.click_storage(36, 0, 0, |_| 64));
        assert_eq!(inventory.slots[36].as_ref().unwrap().count, 3);
        assert!(inventory.carried.is_none());
        assert!(!inventory.click_storage(0, 0, 0, |_| 64));
    }

    #[test]
    fn empty_storage_slot_click_is_a_noop_instead_of_panicking() {
        let mut inventory = PlayerInventory::default();
        assert!(inventory.click_storage(9, 0, 0, |_| 64));
        assert!(inventory.click_storage(10, 1, 0, |_| 64));
        assert!(inventory.slots[9].is_none());
        assert!(inventory.slots[10].is_none());
        assert!(inventory.carried.is_none());
    }

    #[test]
    fn tool_damage_updates_component_and_preserves_unrelated_components() {
        let mut inventory = PlayerInventory::default();
        let mut tool = Stack::new(7, 1);
        tool.added.push((component::MAX_DAMAGE, Component::Int(5)));
        tool.added.push((component::RARITY, Component::Int(2)));
        inventory.slots[36] = Some(tool);

        assert!(inventory.damage_hotbar_tool(0, 1, 100));
        let damaged = inventory.hotbar(0).unwrap();
        assert_eq!(damaged.damage(), 1);
        assert_eq!(
            damaged.component(component::MAX_DAMAGE),
            Some(&Component::Int(5))
        );
        assert_eq!(
            damaged.component(component::RARITY),
            Some(&Component::Int(2))
        );
        assert!(damaged.wire.0.is_none());
    }

    #[test]
    fn tool_is_removed_when_base_wear_reaches_max_damage() {
        let mut inventory = PlayerInventory::default();
        let mut tool = Stack::new(7, 1);
        tool.added.push((component::MAX_DAMAGE, Component::Int(2)));
        tool.added.push((component::DAMAGE, Component::Int(1)));
        inventory.slots[36] = Some(tool);

        assert!(inventory.damage_hotbar_tool(0, 1, 2));
        assert!(inventory.hotbar(0).is_none());
    }

    #[test]
    fn unbreakable_and_removed_max_damage_components_do_not_wear() {
        let mut inventory = PlayerInventory::default();
        let mut unbreakable = Stack::new(7, 1);
        unbreakable
            .added
            .push((component::MAX_DAMAGE, Component::Int(10)));
        unbreakable
            .added
            .push((component::UNBREAKABLE, Component::Unit));
        inventory.slots[36] = Some(unbreakable);
        assert!(!inventory.damage_hotbar_tool(0, 1, 10));
        assert_eq!(inventory.hotbar(0).unwrap().damage(), 0);

        let mut custom_max_only = Stack::new(9, 1);
        custom_max_only
            .added
            .push((component::MAX_DAMAGE, Component::Int(10)));
        inventory.slots[36] = Some(custom_max_only);
        assert!(!inventory.damage_hotbar_tool(0, 1, 0));
        assert_eq!(inventory.hotbar(0).unwrap().damage(), 0);

        let mut removed = Stack::new(8, 1);
        removed.removed.push(component::MAX_DAMAGE);
        inventory.slots[36] = Some(removed);
        assert!(!inventory.damage_hotbar_tool(0, 1, 10));
        assert_eq!(inventory.hotbar(0).unwrap().damage(), 0);
    }

    #[test]
    fn mending_repairs_equipped_stack_and_consumes_one_xp_per_two_damage() {
        let mut inventory = PlayerInventory::default();
        let mut tool = Stack::new(7, 1);
        tool.added.push((component::MAX_DAMAGE, Component::Int(20)));
        tool.added.push((component::DAMAGE, Component::Int(9)));
        tool.added.push((component::RARITY, Component::Int(2)));
        tool.added.push((
            component::ENCHANTMENTS,
            Component::Enchantments(vec![(42, 1)]),
        ));
        inventory.slots[36] = Some(tool);

        let (remaining, repaired) =
            inventory.mend_equipped(0, 3, Some(42), |_| 0, &mut LegacyRandom::new(123));

        assert_eq!(remaining, 0);
        assert!(repaired);
        let tool = inventory.slots[36].as_ref().unwrap();
        assert_eq!(tool.damage(), 3);
        assert_eq!(tool.component(component::RARITY), Some(&Component::Int(2)));
        assert!(tool.wire.0.is_none());
    }

    #[test]
    fn mending_returns_unspent_xp_after_fully_repairing_equipped_item() {
        let mut inventory = PlayerInventory::default();
        let mut armor = Stack::new(8, 1);
        armor.added.push((component::DAMAGE, Component::Int(3)));
        armor.added.push((
            component::ENCHANTMENTS,
            Component::Enchantments(vec![(42, 1)]),
        ));
        inventory.slots[8] = Some(armor);

        let (remaining, repaired) = inventory.mend_equipped(
            0,
            4,
            Some(42),
            |item| if item == 8 { 10 } else { 0 },
            &mut LegacyRandom::new(456),
        );

        assert_eq!(remaining, 3);
        assert!(repaired);
        assert_eq!(inventory.slots[8].as_ref().unwrap().damage(), 0);
    }

    #[test]
    fn mending_ignores_unequipped_and_unenchanted_damaged_items() {
        let mut inventory = PlayerInventory::default();
        let mut backpack_tool = Stack::new(7, 1);
        backpack_tool
            .added
            .push((component::DAMAGE, Component::Int(4)));
        backpack_tool.added.push((
            component::ENCHANTMENTS,
            Component::Enchantments(vec![(42, 1)]),
        ));
        inventory.slots[9] = Some(backpack_tool);
        let mut held_tool = Stack::new(8, 1);
        held_tool.added.push((component::DAMAGE, Component::Int(4)));
        inventory.slots[36] = Some(held_tool);

        let (remaining, repaired) =
            inventory.mend_equipped(0, 2, Some(42), |_| 10, &mut LegacyRandom::new(789));

        assert_eq!(remaining, 2);
        assert!(!repaired);
        assert_eq!(inventory.slots[9].as_ref().unwrap().damage(), 4);
        assert_eq!(inventory.slots[36].as_ref().unwrap().damage(), 4);
    }

    #[test]
    fn mending_selects_one_damaged_equipment_slot_with_player_rng_order() {
        let mut inventory = PlayerInventory::default();
        let candidate_slots = [36, 45, 8, 5]; // mainhand, offhand, feet, head
        for (index, slot) in candidate_slots.into_iter().enumerate() {
            let mut stack = Stack::new(index as i32 + 1, 1);
            stack.added.push((component::DAMAGE, Component::Int(10)));
            stack.added.push((
                component::ENCHANTMENTS,
                Component::Enchantments(vec![(42, 1)]),
            ));
            inventory.slots[slot] = Some(stack);
        }
        let mut expected_random = LegacyRandom::new(20_002);
        let expected_slot = candidate_slots[expected_random
            .next_int_bound(candidate_slots.len() as i32)
            .unwrap() as usize];
        let mut player_random = LegacyRandom::new(20_002);

        let (remaining, repaired) =
            inventory.mend_equipped(0, 1, Some(42), |_| 100, &mut player_random);

        assert_eq!(remaining, 0);
        assert!(repaired);
        for slot in candidate_slots {
            assert_eq!(
                inventory.slots[slot].as_ref().unwrap().damage(),
                if slot == expected_slot { 8 } else { 10 }
            );
        }
        assert_eq!(player_random.next_long(), expected_random.next_long());
    }
}
