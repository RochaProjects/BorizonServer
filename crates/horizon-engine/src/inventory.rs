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

#[derive(Clone, Debug, Default)]
pub(crate) struct QuickCraftState {
    status: u8,
    kind: u8,
    slots: Vec<i16>,
}

impl QuickCraftState {
    pub(crate) fn active(&self) -> bool {
        self.status != 0
    }

    pub(crate) fn reset(&mut self) {
        self.status = 0;
        self.slots.clear();
    }
}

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
    /// Resolve the data-driven `minecraft:attribute_modifiers` defaults for
    /// items currently equipped in player equipment slots. Explicit stack
    /// component patches are handled separately by item-stack decoding; this
    /// covers vanilla equipment defaults from the matched `items.json` bundle.
    pub(crate) fn equipped_attribute_modifiers(
        &self,
        selected: i16,
        item_ids: &horizon_protocol::registry::Ids,
        defaults: &serde_json::Value,
    ) -> Vec<(String, String, f64, horizon_world::attributes::Operation)> {
        let mut equipped = Vec::with_capacity(6);
        if let Ok(selected) = usize::try_from(selected)
            && selected < 9
        {
            equipped.push((36 + selected, "mainhand"));
        }
        equipped.extend([
            (45, "offhand"),
            (8, "feet"),
            (7, "legs"),
            (6, "chest"),
            (5, "head"),
        ]);

        let mut result = Vec::new();
        for (slot, slot_name) in equipped {
            let Some(stack) = self.slots.get(slot).and_then(Option::as_ref) else {
                continue;
            };
            let Some(item_name) = item_ids.name(stack.item) else {
                continue;
            };
            let Some(modifiers) = defaults
                .get(item_name)
                .and_then(|item| item.get("minecraft:attribute_modifiers"))
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            for modifier in modifiers {
                if modifier.get("slot").and_then(serde_json::Value::as_str) != Some(slot_name) {
                    continue;
                }
                let (Some(attribute), Some(id), Some(amount), Some(operation)) = (
                    modifier.get("type").and_then(serde_json::Value::as_str),
                    modifier.get("id").and_then(serde_json::Value::as_str),
                    modifier.get("amount").and_then(serde_json::Value::as_f64),
                    modifier
                        .get("operation")
                        .and_then(serde_json::Value::as_str),
                ) else {
                    continue;
                };
                let operation = match operation {
                    "add_value" => horizon_world::attributes::Operation::AddValue,
                    "add_multiplied_base" => {
                        horizon_world::attributes::Operation::AddMultipliedBase
                    }
                    "add_multiplied_total" => {
                        horizon_world::attributes::Operation::AddMultipliedTotal
                    }
                    _ => continue,
                };
                // Include the equipment slot so identical modifier IDs on
                // different slots remain independent in the attribute owner.
                let path = id.replace(':', "/");
                result.push((
                    attribute.to_owned(),
                    format!("borizon:equipment/{slot_name}/{path}"),
                    amount,
                    operation,
                ));
            }
        }
        result
    }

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

    pub(crate) fn carried_stack(&self) -> Option<&Stack> {
        self.carried.as_ref()
    }

    pub(crate) fn set_carried(&mut self, stack: Option<Stack>) {
        self.carried = stack;
    }

    pub(crate) fn chest_menu_packet(
        &self,
        container: i32,
        state: i32,
        chest: &[Option<Stack>],
    ) -> play::ContainerSetContent {
        let mut items = chest.to_vec();
        items.extend(self.slots[9..45].iter().cloned());
        play::ContainerSetContent {
            container,
            state,
            items,
            carried: self.carried.clone(),
        }
    }

    pub(crate) fn crafting_table_packet(
        &self,
        container: i32,
        state: i32,
        grid: &[Option<Stack>; 9],
        result: Option<Stack>,
    ) -> play::ContainerSetContent {
        let mut items = Vec::with_capacity(46);
        items.push(result);
        items.extend(grid.iter().cloned());
        items.extend(self.slots[9..45].iter().cloned());
        play::ContainerSetContent {
            container,
            state,
            items,
            carried: self.carried.clone(),
        }
    }

    pub(crate) fn click_crafting_table(
        &mut self,
        grid: &mut [Option<Stack>; 9],
        menu_slot: i16,
        button: i8,
        input: i32,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        if input != 0 || !(0..=1).contains(&button) {
            return false;
        }
        match menu_slot {
            1..=9 => click_menu_slot(
                &mut grid[usize::try_from(menu_slot - 1).expect("validated crafting slot")],
                &mut self.carried,
                button,
                &mut max_stack,
            ),
            10..=45 => {
                let inventory_slot = usize::try_from(menu_slot - 1).expect("valid menu slot");
                click_menu_slot(
                    &mut self.slots[inventory_slot],
                    &mut self.carried,
                    button,
                    &mut max_stack,
                )
            }
            _ => false,
        }
    }

    pub(crate) fn quick_move_crafting_table(
        &mut self,
        grid: &mut [Option<Stack>; 9],
        menu_slot: i16,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        let Ok(menu_slot) = usize::try_from(menu_slot) else {
            return false;
        };
        match menu_slot {
            1..=9 => {
                let grid_slot = menu_slot - 1;
                let Some(source) = grid[grid_slot].as_mut() else {
                    return false;
                };
                let inserted = self.insert_stack(source, max_stack(source.item));
                if inserted == 0 {
                    return false;
                }
                source.count -= inserted;
                if source.count <= 0 {
                    grid[grid_slot] = None;
                }
                true
            }
            10..=45 => {
                let inventory_slot = menu_slot - 1;
                let Some(source) = self.slots[inventory_slot].take() else {
                    return false;
                };
                let inserted =
                    insert_container_stack(&mut grid[..], &source, max_stack(source.item));
                if inserted == 0 {
                    self.slots[inventory_slot] = Some(source);
                    return false;
                }
                if inserted < source.count {
                    self.slots[inventory_slot] = Some(Stack {
                        count: source.count - inserted,
                        ..source
                    });
                }
                true
            }
            _ => false,
        }
    }

    /// Process one vanilla `ContainerInput::QuickCraft` stage for a crafting
    /// table. Button bits encode the drag stage and distribution kind.
    pub(crate) fn quick_craft_table(
        &mut self,
        grid: &mut [Option<Stack>; 9],
        state: &mut QuickCraftState,
        menu_slot: i16,
        button: i8,
        creative: bool,
        mut max_stack: impl FnMut(i32) -> i32,
    ) {
        let Ok(button) = u8::try_from(button) else {
            state.reset();
            return;
        };
        let expected = state.status;
        let stage = button & 3;
        state.status = stage;
        if ((expected != 1 || stage != 2) && expected != stage) || self.carried.is_none() {
            state.reset();
            return;
        }
        if stage == 0 {
            let kind = (button >> 2) & 3;
            if kind == 0 || kind == 1 || (kind == 2 && creative) {
                state.status = 1;
                state.kind = kind;
                state.slots.clear();
            } else {
                state.reset();
            }
            return;
        }
        if stage == 1 {
            let Some(carried) = self.carried.as_ref() else {
                state.reset();
                return;
            };
            if !(1..=45).contains(&menu_slot)
                || (state.kind != 2 && carried.count as usize <= state.slots.len())
                || state.slots.contains(&menu_slot)
            {
                return;
            }
            let Some(target) = crafting_table_slot(grid, &mut self.slots, menu_slot) else {
                return;
            };
            let same_stack = target.as_ref().is_none_or(|stack| {
                stack.item == carried.item
                    && stack.added == carried.added
                    && stack.removed == carried.removed
            });
            if same_stack {
                state.slots.push(menu_slot);
            }
            return;
        }
        if stage != 2 || state.slots.is_empty() {
            state.reset();
            return;
        }

        let Some(carried) = self.carried.clone() else {
            state.reset();
            return;
        };
        let stack_limit = max_stack(carried.item).clamp(1, 99);
        if state.slots.len() == 1 && state.kind != 2 {
            let slot = state.slots[0];
            let kind = state.kind as i8;
            state.reset();
            self.click_crafting_table(grid, slot, kind, 0, |item| max_stack(item));
            return;
        }
        if state.slots.len() == 1 {
            state.reset();
            return;
        }

        let kind = state.kind;
        let count = state.slots.len() as i32;
        let mut remaining = if kind == 2 {
            stack_limit
        } else {
            carried.count
        };
        for slot_index in state.slots.iter().copied() {
            let Some(slot) = crafting_table_slot(grid, &mut self.slots, slot_index) else {
                continue;
            };
            let existing = slot.as_ref().map_or(0, |stack| stack.count);
            let slot_limit = stack_limit;
            let each = match kind {
                0 => carried.count / count,
                1 => 1,
                2 => stack_limit,
                _ => 0,
            };
            let placed = (each + existing).min(slot_limit);
            let added = placed - existing;
            if added <= 0 {
                continue;
            }
            *slot = Some(Stack {
                count: placed,
                ..carried.clone()
            });
            if kind != 2 {
                remaining -= added;
            }
        }
        if kind != 2 {
            if let Some(carried) = self.carried.as_mut() {
                carried.count = remaining.max(0);
            }
            if self
                .carried
                .as_ref()
                .is_some_and(|carried| carried.count == 0)
            {
                self.carried = None;
            }
        }
        state.reset();
    }

    pub(crate) fn cancel_quick_craft(&self, state: &mut QuickCraftState) -> bool {
        let active = state.active();
        state.reset();
        active
    }

    pub(crate) fn take_external_crafting_result_to_inventory(
        &mut self,
        grid: &mut [Option<Stack>; 9],
        result: Stack,
        consumed_slots: &[usize],
        remainders: &[(usize, Stack, i32)],
        max_stack: i32,
    ) -> Option<Vec<Stack>> {
        let mut inventory_next = self.clone();
        let mut grid_next = grid.clone();
        if inventory_next.insert_stack(&result, max_stack) != result.count {
            return None;
        }
        if consumed_slots.iter().any(|&slot| {
            grid_next
                .get(slot)
                .and_then(Option::as_ref)
                .is_none_or(|stack| stack.count <= 0)
        }) {
            return None;
        }
        for &slot in consumed_slots {
            let stack = grid_next.get_mut(slot)?.as_mut()?;
            stack.count -= 1;
            if stack.count <= 0 {
                grid_next[slot] = None;
            }
        }
        let mut overflow = Vec::new();
        for (slot, remainder, limit) in remainders {
            let target = grid_next.get_mut(*slot)?;
            if target.is_none() {
                *target = Some(remainder.clone());
                continue;
            }
            let existing = target.as_mut().expect("target checked above");
            if existing.item == remainder.item
                && existing.added == remainder.added
                && existing.removed == remainder.removed
                && existing.count + remainder.count <= (*limit).clamp(1, 99)
            {
                existing.count += remainder.count;
                continue;
            }
            let inserted = inventory_next.add_stack(remainder, *limit);
            if inserted < remainder.count {
                overflow.push(Stack {
                    count: remainder.count - inserted,
                    ..remainder.clone()
                });
            }
        }
        *self = inventory_next;
        *grid = grid_next;
        Some(overflow)
    }

    pub(crate) fn take_external_crafting_result(
        &mut self,
        grid: &mut [Option<Stack>],
        result: Stack,
        consumed_slots: &[usize],
        max_stack: i32,
        remainders: &[(usize, Stack, i32)],
    ) -> Option<Vec<Stack>> {
        let mut inventory_next = self.clone();
        let mut grid_next = grid.to_vec();
        let overflow = inventory_next.take_external_crafting_result_inner(
            &mut grid_next,
            result,
            consumed_slots,
            max_stack,
            remainders,
        )?;
        *self = inventory_next;
        grid.clone_from_slice(&grid_next);
        Some(overflow)
    }

    fn take_external_crafting_result_inner(
        &mut self,
        grid: &mut [Option<Stack>],
        result: Stack,
        consumed_slots: &[usize],
        max_stack: i32,
        remainders: &[(usize, Stack, i32)],
    ) -> Option<Vec<Stack>> {
        let limit = max_stack.clamp(1, 99);
        if result.count <= 0
            || result.count > limit
            || consumed_slots.iter().any(|&slot| {
                grid.get(slot)
                    .and_then(Option::as_ref)
                    .is_none_or(|stack| stack.count <= 0)
            })
            || self.carried.as_ref().is_some_and(|carried| {
                carried.item != result.item
                    || carried.added != result.added
                    || carried.removed != result.removed
                    || carried.count.saturating_add(result.count) > limit
            })
        {
            return None;
        }
        if let Some(carried) = self.carried.as_mut() {
            carried.count += result.count;
        } else {
            self.carried = Some(result);
        }
        for &slot in consumed_slots {
            let stack = grid.get_mut(slot)?.as_mut()?;
            stack.count -= 1;
            if stack.count <= 0 {
                grid[slot] = None;
            }
        }
        let mut overflow = Vec::new();
        for (slot, remainder, remainder_limit) in remainders {
            let Some(target) = grid.get_mut(*slot) else {
                return None;
            };
            if target.is_none() {
                *target = Some(remainder.clone());
                continue;
            }
            let existing = target.as_mut().expect("target checked above");
            if existing.item == remainder.item
                && existing.added == remainder.added
                && existing.removed == remainder.removed
                && existing.count + remainder.count <= (*remainder_limit).clamp(1, 99)
            {
                existing.count += remainder.count;
                continue;
            }
            let inserted = self.add_stack(remainder, *remainder_limit);
            if inserted < remainder.count {
                overflow.push(Stack {
                    count: remainder.count - inserted,
                    ..remainder.clone()
                });
            }
        }
        Some(overflow)
    }

    /// Merchant menu snapshot: payment slots, result, then player
    /// storage/hotbar (vanilla `MerchantMenu` slot order, 39 slots).
    pub(crate) fn merchant_menu_packet(
        &self,
        container: i32,
        state: i32,
        costs: &[Option<Stack>; 2],
        result: Option<Stack>,
    ) -> play::ContainerSetContent {
        let mut items = Vec::with_capacity(39);
        items.extend(costs.iter().cloned());
        items.push(result);
        items.extend(self.slots[9..45].iter().cloned());
        play::ContainerSetContent {
            container,
            state,
            items,
            carried: self.carried.clone(),
        }
    }

    /// Ordinary click in the merchant menu (result slot is the caller's:
    /// taking it completes a trade, not a plain pickup).
    pub(crate) fn click_merchant_menu(
        &mut self,
        costs: &mut [Option<Stack>; 2],
        menu_slot: i16,
        button: i8,
        input: i32,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        if input != 0 || !(0..=1).contains(&button) {
            return false;
        }
        match menu_slot {
            0 | 1 => click_menu_slot(
                &mut costs[usize::try_from(menu_slot).expect("validated cost slot")],
                &mut self.carried,
                button,
                &mut max_stack,
            ),
            3..=38 => {
                let inventory_slot =
                    usize::try_from(menu_slot + 6).expect("valid merchant storage slot");
                click_menu_slot(
                    &mut self.slots[inventory_slot],
                    &mut self.carried,
                    button,
                    &mut max_stack,
                )
            }
            _ => false,
        }
    }

    /// Shift-click in the merchant menu: payment back to storage, or
    /// storage into the payment slots (matching stack first).
    pub(crate) fn quick_move_merchant_menu(
        &mut self,
        costs: &mut [Option<Stack>; 2],
        menu_slot: i16,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        match menu_slot {
            0 | 1 => {
                let index = usize::try_from(menu_slot).expect("validated cost slot");
                let Some(source) = costs[index].take() else {
                    return false;
                };
                let inserted = self.insert_stack(&source, max_stack(source.item));
                if inserted < source.count {
                    costs[index] = Some(Stack {
                        count: source.count - inserted,
                        ..source
                    });
                }
                inserted > 0
            }
            3..=38 => {
                let inventory_slot =
                    usize::try_from(menu_slot + 6).expect("valid merchant storage slot");
                let Some(mut source) = self.slots[inventory_slot].take() else {
                    return false;
                };
                let original = source.count;
                for cost in costs.iter_mut() {
                    if source.count <= 0 {
                        break;
                    }
                    match cost {
                        Some(existing)
                            if existing.item == source.item
                                && existing.added == source.added
                                && existing.removed == source.removed =>
                        {
                            let room = (max_stack(source.item).max(1) - existing.count).max(0);
                            let moved = room.min(source.count);
                            existing.count += moved;
                            source.count -= moved;
                        }
                        None => {
                            *cost = Some(source.clone());
                            source.count = 0;
                        }
                        _ => {}
                    }
                }
                let moved_any = source.count < original;
                self.slots[inventory_slot] = (source.count > 0).then_some(source);
                moved_any
            }
            _ => false,
        }
    }

    /// Return payment-slot stacks to storage; overflow is handed back
    /// for the caller to drop (menu close / trade switch).
    pub(crate) fn return_merchant_costs(
        &mut self,
        costs: &mut [Option<Stack>; 2],
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> Vec<Stack> {
        let mut overflow = Vec::new();
        for cost in costs.iter_mut() {
            if let Some(stack) = cost.take() {
                let inserted = self.add_stack(&stack, max_stack(stack.item));
                if inserted < stack.count {
                    overflow.push(Stack {
                        count: stack.count - inserted,
                        ..stack
                    });
                }
            }
        }
        overflow
    }

    /// `MerchantMenu.tryMoveItems`: fill the payment slots with the
    /// exact offer costs from storage, atomically (nothing moves when
    /// the player cannot pay in full).
    pub(crate) fn fill_trade_costs(
        &mut self,
        costs: &mut [Option<Stack>; 2],
        cost_a: &Stack,
        cost_b: Option<&Stack>,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        let mut overflow = self.return_merchant_costs(costs, &mut max_stack);
        if !overflow.is_empty() {
            // Storage is full; put back what could not return is not
            // possible here, so surface it via the payment slots.
            for stack in overflow.drain(..) {
                for cost in costs.iter_mut() {
                    if cost.is_none() {
                        *cost = Some(stack);
                        break;
                    }
                }
            }
            return false;
        }
        let needed = [Some(cost_a), cost_b];
        for want in needed.into_iter().flatten() {
            let available: i32 = self.slots[9..45]
                .iter()
                .flatten()
                .filter(|stack| {
                    stack.item == want.item
                        && stack.added == want.added
                        && stack.removed == want.removed
                })
                .map(|stack| stack.count)
                .sum();
            if available < want.count {
                return false;
            }
        }
        for (index, want) in needed.into_iter().enumerate() {
            let Some(want) = want else { continue };
            let mut remaining = want.count;
            for slot in &mut self.slots[9..45] {
                if remaining <= 0 {
                    break;
                }
                if let Some(stack) = slot.as_mut()
                    && stack.item == want.item
                    && stack.added == want.added
                    && stack.removed == want.removed
                {
                    let taken = stack.count.min(remaining);
                    stack.count -= taken;
                    remaining -= taken;
                    if stack.count <= 0 {
                        *slot = None;
                    }
                }
            }
            costs[index] = Some(want.clone());
        }
        true
    }

    /// Take a completed trade's result onto the cursor (merging with a
    /// matching carried stack), else into storage; overflow returned.
    pub(crate) fn take_trade_result(&mut self, result: Stack, max_stack: i32) -> Option<Stack> {
        match &mut self.carried {
            None => {
                self.carried = Some(result);
                None
            }
            Some(carried)
                if carried.item == result.item
                    && carried.added == result.added
                    && carried.removed == result.removed
                    && carried.count + result.count <= max_stack.max(1) =>
            {
                carried.count += result.count;
                None
            }
            _ => {
                let inserted = self.insert_stack(&result, max_stack);
                (inserted < result.count).then_some(Stack {
                    count: result.count - inserted,
                    ..result
                })
            }
        }
    }

    pub(crate) fn click_chest_menu(
        &mut self,
        chest: &mut [Option<Stack>],
        menu_slot: i16,
        button: i8,
        input: i32,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        if input != 0 || !(0..=1).contains(&button) || menu_slot < 0 {
            return false;
        }
        let menu_slot = usize::try_from(menu_slot).expect("validated nonnegative menu slot");
        let chest_size = chest.len();
        if menu_slot < chest_size {
            return click_menu_slot(
                &mut chest[menu_slot],
                &mut self.carried,
                button,
                &mut max_stack,
            );
        }
        let player_slot = menu_slot - chest_size;
        let inventory_slot = if player_slot < 27 {
            9 + player_slot
        } else if player_slot < 36 {
            36 + player_slot - 27
        } else {
            return false;
        };
        click_menu_slot(
            &mut self.slots[inventory_slot],
            &mut self.carried,
            button,
            &mut max_stack,
        )
    }

    pub(crate) fn quick_move_chest_menu(
        &mut self,
        chest: &mut [Option<Stack>],
        menu_slot: i16,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        let Ok(menu_slot) = usize::try_from(menu_slot) else {
            return false;
        };
        if menu_slot < chest.len() {
            let Some(source) = chest[menu_slot].as_mut() else {
                return false;
            };
            let inserted = self.insert_stack(source, max_stack(source.item));
            if inserted == 0 {
                return false;
            }
            source.count -= inserted;
            if source.count <= 0 {
                chest[menu_slot] = None;
            }
            return true;
        }

        let player_slot = menu_slot - chest.len();
        let inventory_slot = if player_slot < 27 {
            9 + player_slot
        } else if player_slot < 36 {
            36 + player_slot - 27
        } else {
            return false;
        };
        let Some(source) = self.slots[inventory_slot].take() else {
            return false;
        };
        let inserted = insert_container_stack(chest, &source, max_stack(source.item));
        if inserted == 0 {
            self.slots[inventory_slot] = Some(source);
            return false;
        }
        if inserted < source.count {
            self.slots[inventory_slot] = Some(Stack {
                count: source.count - inserted,
                ..source
            });
        }
        true
    }

    /// `HorseInventoryMenu` snapshot: saddle, body item, the chest
    /// (`columns * 3` slots), then main inventory and hotbar.
    pub(crate) fn mount_menu_packet(
        &self,
        container: i32,
        state: i32,
        mount: &[Option<Stack>],
    ) -> play::ContainerSetContent {
        let mut items = mount.to_vec();
        items.extend(self.slots[9..45].iter().cloned());
        play::ContainerSetContent {
            container,
            state,
            items,
            carried: self.carried.clone(),
        }
    }

    /// A pickup click in the mount menu. `mount` is the menu's own
    /// slots (saddle, body, chest); inactive saddle/body slots refuse
    /// clicks (`Slot.isActive`), and `may_place(menu_slot, item)`
    /// gates what the saddle/body slots accept (`ArmorSlot.mayPlace`),
    /// each holding at most one.
    pub(crate) fn click_mount_menu(
        &mut self,
        mount: &mut [Option<Stack>],
        show_saddle: bool,
        show_body: bool,
        menu_slot: i16,
        button: i8,
        mut max_stack: impl FnMut(i32) -> i32,
        mut may_place: impl FnMut(usize, i32) -> bool,
    ) -> bool {
        if !(0..=1).contains(&button) || menu_slot < 0 {
            return false;
        }
        let menu_slot = usize::try_from(menu_slot).expect("validated nonnegative menu slot");
        if menu_slot < mount.len() {
            if (menu_slot == 0 && !show_saddle) || (menu_slot == 1 && !show_body) {
                return false;
            }
            if menu_slot < 2
                && let Some(carried) = &self.carried
                && mount[menu_slot]
                    .as_ref()
                    .is_none_or(|existing| existing.item != carried.item)
                && !may_place(menu_slot, carried.item)
            {
                return false;
            }
            // Saddle/body slots hold one: placing a stack moves one
            // and keeps the rest on the cursor; swapping a stack in
            // is refused (`AbstractContainerMenu.doClick` pickup).
            let mut excess = None;
            if menu_slot < 2
                && let Some(carried) = &self.carried
            {
                let room = match &mount[menu_slot] {
                    None => 1,
                    Some(existing) if existing.item == carried.item => (1 - existing.count).max(0),
                    Some(_) => {
                        if carried.count > 1 {
                            return false;
                        }
                        1
                    }
                };
                if room == 0 {
                    return false;
                }
                if carried.count > room {
                    let mut held = self.carried.take().expect("carried checked");
                    excess = Some(Stack {
                        count: held.count - room,
                        ..held.clone()
                    });
                    held.count = room;
                    self.carried = Some(held);
                }
            }
            let limit = |item| {
                if menu_slot < 2 { 1 } else { max_stack(item) }
            };
            let mut limit = limit;
            let changed =
                click_menu_slot(&mut mount[menu_slot], &mut self.carried, button, &mut limit);
            if let Some(excess) = excess {
                match &mut self.carried {
                    None => self.carried = Some(excess),
                    Some(carried) if carried.item == excess.item => {
                        carried.count += excess.count;
                    }
                    Some(_) => {
                        // Unreachable: a swap with excess was refused.
                        self.carried = Some(excess);
                    }
                }
            }
            return changed;
        }
        let player_slot = menu_slot - mount.len();
        let inventory_slot = if player_slot < 27 {
            9 + player_slot
        } else if player_slot < 36 {
            36 + player_slot - 27
        } else {
            return false;
        };
        click_menu_slot(
            &mut self.slots[inventory_slot],
            &mut self.carried,
            button,
            &mut max_stack,
        )
    }

    /// `AbstractMountInventoryMenu.quickMoveStack`: mount slots go to
    /// the player; a player stack tries the body slot, then the
    /// saddle slot, then the chest, then the other player range.
    pub(crate) fn quick_move_mount_menu(
        &mut self,
        mount: &mut [Option<Stack>],
        show_saddle: bool,
        show_body: bool,
        menu_slot: i16,
        mut max_stack: impl FnMut(i32) -> i32,
        mut may_place: impl FnMut(usize, i32) -> bool,
    ) -> bool {
        let Ok(menu_slot) = usize::try_from(menu_slot) else {
            return false;
        };
        if menu_slot < mount.len() {
            if (menu_slot == 0 && !show_saddle) || (menu_slot == 1 && !show_body) {
                return false;
            }
            let Some(source) = mount[menu_slot].as_mut() else {
                return false;
            };
            let inserted = self.insert_stack(source, max_stack(source.item));
            if inserted == 0 {
                return false;
            }
            source.count -= inserted;
            if source.count <= 0 {
                mount[menu_slot] = None;
            }
            return true;
        }
        let player_slot = menu_slot - mount.len();
        let inventory_slot = if player_slot < 27 {
            9 + player_slot
        } else if player_slot < 36 {
            36 + player_slot - 27
        } else {
            return false;
        };
        let Some(mut source) = self.slots[inventory_slot].take() else {
            return false;
        };
        // Body first, then saddle (`quickMoveStack` order), one item.
        for (slot, shown) in [(1_usize, show_body), (0_usize, show_saddle)] {
            if shown && mount[slot].is_none() && may_place(slot, source.item) {
                let mut placed = source.clone();
                placed.count = 1;
                mount[slot] = Some(placed);
                source.count -= 1;
                if source.count > 0 {
                    self.slots[inventory_slot] = Some(source);
                }
                return true;
            }
        }
        if mount.len() > 2 {
            let inserted = insert_container_stack(&mut mount[2..], &source, max_stack(source.item));
            if inserted > 0 {
                if inserted < source.count {
                    self.slots[inventory_slot] = Some(Stack {
                        count: source.count - inserted,
                        ..source
                    });
                }
                return true;
            }
        }
        // Between the main inventory and the hotbar.
        let other: Vec<usize> = if inventory_slot < 36 {
            (36..45).collect()
        } else {
            (9..36).collect()
        };
        let limit = max_stack(source.item).clamp(1, 99);
        let mut remaining = source.count;
        for &index in &other {
            let Some(existing) = &mut self.slots[index] else {
                continue;
            };
            if existing.item != source.item
                || existing.added != source.added
                || existing.removed != source.removed
            {
                continue;
            }
            let moved = (limit - existing.count).max(0).min(remaining);
            existing.count += moved;
            remaining -= moved;
            if remaining == 0 {
                break;
            }
        }
        if remaining > 0 {
            for &index in &other {
                if self.slots[index].is_some() {
                    continue;
                }
                let moved = limit.min(remaining);
                let mut placed = source.clone();
                placed.count = moved;
                self.slots[index] = Some(placed);
                remaining -= moved;
                if remaining == 0 {
                    break;
                }
            }
        }
        if remaining == source.count {
            self.slots[inventory_slot] = Some(source);
            return false;
        }
        if remaining > 0 {
            self.slots[inventory_slot] = Some(Stack {
                count: remaining,
                ..source
            });
        }
        true
    }

    pub(crate) fn return_carried_to_storage(
        &mut self,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> Option<Stack> {
        let stack = self.carried.take()?;
        let limit = max_stack(stack.item);
        let moved = self.add_stack(&stack, limit);
        if moved >= stack.count {
            None
        } else {
            Some(Stack {
                count: stack.count - moved,
                ..stack
            })
        }
    }

    pub(crate) fn hotbar(&self, selected: i16) -> Option<&Stack> {
        let slot = usize::try_from(selected).ok()?;
        (slot < 9).then_some(())?;
        self.slots[36 + slot].as_ref()
    }

    pub(crate) fn crafting_grid(&self) -> [Option<Stack>; 4] {
        std::array::from_fn(|index| self.slots[index + 1].clone())
    }

    pub(crate) fn item_counts(
        &self,
        item_ids: &horizon_protocol::registry::Ids,
    ) -> std::collections::HashMap<String, i32> {
        let mut counts = std::collections::HashMap::new();
        for stack in self.slots.iter().flatten().filter(|stack| stack.count > 0) {
            if let Some(name) = item_ids.name(stack.item) {
                let count = counts.entry(name.to_owned()).or_insert(0_i32);
                *count = count.saturating_add(stack.count);
            }
        }
        if let Some(stack) = self.carried.as_ref().filter(|stack| stack.count > 0)
            && let Some(name) = item_ids.name(stack.item)
        {
            let count = counts.entry(name.to_owned()).or_insert(0_i32);
            *count = count.saturating_add(stack.count);
        }
        counts
    }

    /// Number of occupied player inventory slots, excluding the crafting
    /// input/result and carried cursor stack, as used by vanilla's
    /// `inventory_changed.slots.occupied` advancement predicate.
    pub(crate) fn occupied_inventory_slots(&self) -> usize {
        self.slots[5..]
            .iter()
            .filter(|stack| stack.is_some())
            .count()
    }

    /// Atomically place a recipe-book selection into the 2x2 player grid or
    /// an external crafting-table grid. Ingredient alternatives are supplied
    /// by the server's data-pack/tag resolver; the client never chooses the
    /// consumed stacks.
    pub(crate) fn place_crafting_recipe(
        &mut self,
        grid: Option<&mut [Option<Stack>]>,
        requirements: &[Option<Vec<i32>>],
        use_max: bool,
        mut max_stack: impl FnMut(i32) -> i32,
    ) -> bool {
        let target_len = grid.as_ref().map_or(4, |grid| grid.len());
        if target_len == 0 || requirements.len() != target_len {
            return false;
        }
        let mut next = self.clone();
        let mut external_grid = grid.as_ref().map(|grid| grid.to_vec());
        if let Some(grid) = external_grid.as_mut() {
            for stack in grid.iter_mut().filter_map(Option::take) {
                let inserted = next.insert_stack(&stack, max_stack(stack.item));
                if inserted < stack.count {
                    return false;
                }
            }
        } else {
            for slot in 1..=4 {
                if let Some(stack) = next.slots[slot].take() {
                    let inserted = next.insert_stack(&stack, max_stack(stack.item));
                    if inserted < stack.count {
                        return false;
                    }
                }
            }
            next.slots[0] = None;
        }

        // Pick one concrete item per occupied recipe cell, respecting overlap
        // between alternatives (e.g. two slots that both accept planks).
        let mut selected = vec![None; target_len];
        let mut reserved = std::collections::HashMap::<i32, i32>::new();
        let mut constrained_slots = requirements
            .iter()
            .enumerate()
            .filter_map(|(slot, candidates)| candidates.as_ref().map(|items| (slot, items)))
            .collect::<Vec<_>>();
        constrained_slots.sort_by_key(|(_, candidates)| candidates.len());
        for (slot, candidates) in constrained_slots {
            let item = candidates.iter().copied().find(|item| {
                let available = next.slots[9..45]
                    .iter()
                    .flatten()
                    .filter(|stack| stack.item == *item)
                    .map(|stack| stack.count)
                    .sum::<i32>();
                available > reserved.get(item).copied().unwrap_or(0)
            });
            let Some(item) = item else {
                return false;
            };
            *reserved.entry(item).or_default() += 1;
            let Some(prototype) = next.slots[9..45]
                .iter()
                .flatten()
                .find(|stack| stack.item == item)
                .cloned()
            else {
                return false;
            };
            selected[slot] = Some(prototype);
        }

        let mut repetitions = 1;
        if use_max {
            for (item, required) in &reserved {
                let available = next.slots[9..45]
                    .iter()
                    .flatten()
                    .filter(|stack| stack.item == *item)
                    .map(|stack| stack.count)
                    .sum::<i32>();
                repetitions = repetitions.min(available / required);
            }
        }
        if repetitions < 1 {
            return false;
        }
        for stack in selected.iter().flatten() {
            if repetitions > max_stack(stack.item).clamp(1, 99) {
                return false;
            }
        }

        // Consume from the player's storage only after the whole placement is
        // known to fit. Work on the clone so every failure leaves live state
        // untouched.
        for (item, required) in reserved {
            let mut remaining = required * repetitions;
            for slot in &mut next.slots[9..45] {
                let Some(stack) = slot.as_mut().filter(|stack| stack.item == item) else {
                    continue;
                };
                let taken = stack.count.min(remaining);
                stack.count -= taken;
                remaining -= taken;
                if stack.count == 0 {
                    *slot = None;
                }
                if remaining == 0 {
                    break;
                }
            }
            if remaining != 0 {
                return false;
            }
        }

        for (index, prototype) in selected.into_iter().enumerate() {
            let Some(prototype) = prototype else { continue };
            let stack = Some(Stack {
                count: repetitions,
                ..prototype
            });
            if let Some(grid) = external_grid.as_mut() {
                grid[index] = stack;
            } else {
                next.slots[index + 1] = stack;
            }
        }
        *self = next;
        if let (Some(target), Some(grid)) = (grid, external_grid) {
            target.clone_from_slice(&grid);
        }
        true
    }

    pub(crate) fn set_crafting_result(&mut self, result: Option<Stack>) {
        self.slots[0] = result.filter(|stack| stack.count > 0);
    }

    pub(crate) fn take_crafting_grid(&mut self) -> Vec<Stack> {
        self.slots[0] = None;
        self.slots[1..5]
            .iter_mut()
            .filter_map(Option::take)
            .collect()
    }

    pub(crate) fn take_crafting_result(
        &mut self,
        result: Stack,
        consumed_slots: &[usize],
        max_stack: i32,
        remainders: &[(usize, Stack, i32)],
    ) -> Option<Vec<Stack>> {
        // Work on a snapshot so the result and its remainders commit together.
        let mut next = self.clone();
        let overflow =
            next.take_crafting_result_inner(result, consumed_slots, max_stack, remainders)?;
        *self = next;
        Some(overflow)
    }

    fn take_crafting_result_inner(
        &mut self,
        result: Stack,
        consumed_slots: &[usize],
        max_stack: i32,
        remainders: &[(usize, Stack, i32)],
    ) -> Option<Vec<Stack>> {
        let mut overflow = Vec::new();
        let limit = max_stack.clamp(1, 99);
        if result.count <= 0 || result.count > limit {
            return None;
        }
        if consumed_slots.iter().any(|index| {
            *index >= 4
                || self.slots[*index + 1]
                    .as_ref()
                    .is_none_or(|stack| stack.count <= 0)
        }) {
            return None;
        }
        let carried_count = self.carried.as_ref().map_or(0, |carried| carried.count);
        let can_merge = self.carried.as_ref().is_none_or(|carried| {
            carried.item == result.item
                && carried.added == result.added
                && carried.removed == result.removed
                && carried_count.saturating_add(result.count) <= limit
        });
        if !can_merge {
            return None;
        }
        if let Some(carried) = self.carried.as_mut() {
            carried.count += result.count;
        } else {
            self.carried = Some(result);
        }
        for grid_index in consumed_slots {
            let Some(stack) = self.slots.get_mut(grid_index + 1).and_then(Option::as_mut) else {
                return None;
            };
            stack.count -= 1;
            if stack.count <= 0 {
                self.slots[grid_index + 1] = None;
            }
        }
        for (grid_index, remainder, max_stack) in remainders {
            let Some(slot) = self.slots.get_mut(*grid_index + 1) else {
                return None;
            };
            if slot.is_none() {
                *slot = Some(remainder.clone());
                continue;
            }
            let existing = slot.as_mut().expect("slot checked above");
            if existing.item == remainder.item
                && existing.added == remainder.added
                && existing.removed == remainder.removed
                && existing.count + remainder.count <= (*max_stack).clamp(1, 99)
            {
                existing.count += remainder.count;
                continue;
            }
            let inserted = self.add_stack(remainder, *max_stack);
            if inserted < remainder.count {
                let mut leftover = remainder.clone();
                leftover.count -= inserted;
                overflow.push(leftover);
            }
        }
        self.slots[0] = None;
        Some(overflow)
    }

    pub(crate) fn chest_is_elytra(&self, item_ids: &horizon_protocol::registry::Ids) -> bool {
        self.slots[6]
            .as_ref()
            .and_then(|stack| item_ids.name(stack.item))
            == Some("minecraft:elytra")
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

    pub(crate) fn helmet_enchantment_level(&self, enchantment_id: Option<i32>) -> i32 {
        self.enchantment_level_in_slot(5, enchantment_id)
    }

    pub(crate) fn boots_enchantment_level(&self, enchantment_id: Option<i32>) -> i32 {
        self.enchantment_level_in_slot(8, enchantment_id)
    }

    /// Custom name text of the held stack (name tags), if any.
    pub(crate) fn held_custom_name(&self, selected: i16) -> Option<String> {
        let stack = self.hotbar(selected)?;
        match stack.component(component::CUSTOM_NAME) {
            Some(Component::Text(tag)) => match tag {
                Tag::String(text) => text.to_string().ok(),
                Tag::Compound(_) => match tag.get("text") {
                    Some(Tag::String(text)) => text.to_string().ok(),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }

    /// `/enchant`: set one enchantment on the held stack.
    pub(crate) fn enchant_held(&mut self, selected: i16, enchantment_id: i32, level: i32) -> bool {
        let Ok(selected) = usize::try_from(selected) else {
            return false;
        };
        if selected >= 9 {
            return false;
        }
        let Some(stack) = self.slots[36 + selected].as_mut() else {
            return false;
        };
        let mut enchantments = match stack.component(component::ENCHANTMENTS) {
            Some(Component::Enchantments(existing)) => existing.clone(),
            _ => Vec::new(),
        };
        enchantments.retain(|(id, _)| *id != enchantment_id);
        enchantments.push((enchantment_id, level));
        stack
            .added
            .retain(|(kind, _)| *kind != component::ENCHANTMENTS);
        stack.added.push((
            component::ENCHANTMENTS,
            Component::Enchantments(enchantments),
        ));
        stack
            .removed
            .retain(|kind| *kind != component::ENCHANTMENTS);
        stack.wire = Default::default();
        true
    }

    pub(crate) fn held_enchantment_level(&self, selected: i16, enchantment_id: Option<i32>) -> i32 {
        let Ok(selected) = usize::try_from(selected) else {
            return 0;
        };
        if selected >= 9 {
            return 0;
        }
        self.enchantment_level_in_slot(36 + selected, enchantment_id)
    }

    pub(crate) fn has_freeze_immune_armor(
        &self,
        item_ids: &horizon_protocol::registry::Ids,
        loot: &horizon_world::loot::LootData,
    ) -> bool {
        self.slots
            .get(5..=8)
            .into_iter()
            .flatten()
            .filter_map(Option::as_ref)
            .filter_map(|stack| item_ids.name(stack.item))
            .any(|name| loot.in_tag("item", "minecraft:freeze_immune_wearables", name))
    }

    /// Whether any worn armor piece is in the vanilla
    /// `map_invisibility_equipment` item tag (mob heads and the like):
    /// the wearer's marker is hidden from other holders of a filled map.
    pub(crate) fn has_map_invisibility_equipment(
        &self,
        item_ids: &horizon_protocol::registry::Ids,
        loot: &horizon_world::loot::LootData,
    ) -> bool {
        self.slots
            .get(5..=8)
            .into_iter()
            .flatten()
            .filter_map(Option::as_ref)
            .filter_map(|stack| item_ids.name(stack.item))
            .any(|name| loot.in_tag("item", "minecraft:map_invisibility_equipment", name))
    }

    /// Enchantment level on one stack (`EnchantmentHelper.getItemEnchantmentLevel`).
    pub(crate) fn stack_enchantment_level(stack: &Stack, enchantment_id: Option<i32>) -> i32 {
        let Some(enchantment_id) = enchantment_id else {
            return 0;
        };
        match stack.component(component::ENCHANTMENTS) {
            Some(Component::Enchantments(enchantments)) => enchantments
                .iter()
                .find(|(id, level)| *id == enchantment_id && *level > 0)
                .map(|(_, level)| *level)
                .unwrap_or(0),
            _ => 0,
        }
    }

    fn enchantment_level_in_slot(&self, slot: usize, enchantment_id: Option<i32>) -> i32 {
        let Some(enchantment_id) = enchantment_id else {
            return 0;
        };
        self.slots
            .get(slot)
            .and_then(Option::as_ref)
            .and_then(|stack| match stack.component(component::ENCHANTMENTS) {
                Some(Component::Enchantments(enchantments)) => enchantments
                    .iter()
                    .find(|(id, level)| *id == enchantment_id && *level > 0)
                    .map(|(_, level)| *level),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// Every carried stack (main inventory, hotbar and offhand), as
    /// `Inventory.tick` walks them for item ticks like a filled map's.
    pub(crate) fn carried_stacks(&self) -> Vec<Stack> {
        self.slots[9..45]
            .iter()
            .chain(std::iter::once(&self.slots[45]))
            .flatten()
            .cloned()
            .collect()
    }

    pub(crate) fn hand(&self, hand: i32, selected: i16) -> Option<&Stack> {
        match hand {
            0 => self.hotbar(selected),
            1 => self.slots[45].as_ref(),
            _ => None,
        }
    }

    fn hand_slot(hand: i32, selected: i16) -> Option<usize> {
        match hand {
            0 => usize::try_from(selected)
                .ok()
                .filter(|slot| *slot < 9)
                .map(|slot| slot + 36),
            1 => Some(45),
            _ => None,
        }
    }

    /// `Player.getProjectile` for a crossbow: a held arrow or firework
    /// rocket (off hand, then main hand), else the first arrows in
    /// the inventory (hotbar before main, vanilla slot order).
    /// Returns the slot and a one-count template of the ammunition.
    pub(crate) fn crossbow_ammo(
        &self,
        selected: i16,
        item_ids: &horizon_protocol::registry::Ids,
    ) -> Option<(usize, Stack)> {
        let is_arrow = |stack: &Stack| {
            matches!(
                item_ids.name(stack.item),
                Some("minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:tipped_arrow")
            )
        };
        let held = |stack: &Stack| {
            is_arrow(stack) || item_ids.name(stack.item) == Some("minecraft:firework_rocket")
        };
        let main = Self::hand_slot(0, selected);
        for slot in [Some(45), main].into_iter().flatten() {
            if let Some(stack) = &self.slots[slot]
                && held(stack)
            {
                let mut template = stack.clone();
                template.count = 1;
                return Some((slot, template));
            }
        }
        for slot in (36..45).chain(9..36) {
            if let Some(stack) = &self.slots[slot]
                && is_arrow(stack)
            {
                let mut template = stack.clone();
                template.count = 1;
                return Some((slot, template));
            }
        }
        None
    }

    /// Consume one item from an inventory slot index.
    pub(crate) fn consume_slot(&mut self, slot: usize) -> bool {
        let Some(stack) = self.slots.get_mut(slot).and_then(Option::as_mut) else {
            return false;
        };
        stack.count -= 1;
        if stack.count <= 0 {
            self.slots[slot] = None;
        }
        true
    }

    /// A crossbow's loaded ammunition (`charged_projectiles`).
    pub(crate) fn crossbow_charged(&self, hand: i32, selected: i16) -> Vec<Stack> {
        let Some(slot) = Self::hand_slot(hand, selected) else {
            return Vec::new();
        };
        match self.slots[slot]
            .as_ref()
            .and_then(|stack| stack.component(component::CHARGED_PROJECTILES))
        {
            Some(Component::Stacks(stacks)) => stacks.clone(),
            _ => Vec::new(),
        }
    }

    /// Set a crossbow's loaded ammunition; empty clears the charge.
    pub(crate) fn set_crossbow_charged(
        &mut self,
        hand: i32,
        selected: i16,
        charged: Vec<Stack>,
    ) -> bool {
        let Some(slot) = Self::hand_slot(hand, selected) else {
            return false;
        };
        let Some(stack) = self.slots[slot].as_mut() else {
            return false;
        };
        stack
            .added
            .retain(|(kind, _)| *kind != component::CHARGED_PROJECTILES);
        stack
            .added
            .push((component::CHARGED_PROJECTILES, Component::Stacks(charged)));
        stack
            .removed
            .retain(|kind| *kind != component::CHARGED_PROJECTILES);
        stack.wire = Default::default();
        true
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
        let is_fall = damage_types.in_tag(damage_type, "minecraft:is_fall");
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

    /// Vanilla `Slot` name (`minecraft:item_slot`) to InventoryMenu index:
    /// weapon.mainhand is the selected hotbar slot, armor.* the armor
    /// slots, inventory.0-26 the main inventory and hotbar.0-8 the
    /// hotbar. `armor.body`/`saddle`/`enderchest.*` have no player slot
    /// here and resolve to None.
    pub(crate) fn slot_index_by_name(name: &str, selected: i16) -> Option<usize> {
        match name {
            "weapon.mainhand" => {
                let selected = usize::try_from(selected).ok()?;
                (selected < 9).then_some(36 + selected)
            }
            "weapon.offhand" => Some(45),
            "armor.head" => Some(5),
            "armor.chest" => Some(6),
            "armor.legs" => Some(7),
            "armor.feet" => Some(8),
            _ => {
                if let Some(index) = name
                    .strip_prefix("inventory.")
                    .and_then(|rest| rest.parse::<usize>().ok())
                {
                    return (index < 27).then_some(9 + index);
                }
                if let Some(index) = name
                    .strip_prefix("hotbar.")
                    .and_then(|rest| rest.parse::<usize>().ok())
                {
                    return (index < 9).then_some(36 + index);
                }
                None
            }
        }
    }

    pub(crate) fn stack_by_slot_name(&self, name: &str, selected: i16) -> Option<Stack> {
        let index = Self::slot_index_by_name(name, selected)?;
        self.slots.get(index).cloned().flatten()
    }

    pub(crate) fn set_by_slot_name(
        &mut self,
        name: &str,
        selected: i16,
        stack: Option<Stack>,
    ) -> bool {
        let Some(index) = Self::slot_index_by_name(name, selected) else {
            return false;
        };
        self.set_creative_slot(index as i16, stack)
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

    pub(crate) fn replace_hand(&mut self, hand: i32, selected: i16, stack: Stack) -> bool {
        let slot = match hand {
            0 => match usize::try_from(selected) {
                Ok(slot) if slot < 9 => slot + 36,
                _ => return false,
            },
            1 => 45,
            _ => return false,
        };
        self.slots[slot] = Some(stack).filter(|stack| stack.count > 0);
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
        if selected >= 9 {
            return false;
        }
        self.damage_slot_tool_with_unbreaking(
            36 + selected,
            base_damage,
            default_max_damage,
            unbreaking_id,
            random,
        )
    }

    /// Same `hurtAndBreak` for either hand (0 main hotbar slot,
    /// 1 offhand slot 45).
    pub(crate) fn damage_hand_tool_with_unbreaking(
        &mut self,
        hand: i32,
        selected: i16,
        base_damage: i32,
        default_max_damage: i32,
        unbreaking_id: Option<i32>,
        random: &mut impl RandomSource,
    ) -> bool {
        let slot = match hand {
            0 => match usize::try_from(selected) {
                Ok(selected) if selected < 9 => 36 + selected,
                _ => return false,
            },
            1 => 45,
            _ => return false,
        };
        self.damage_slot_tool_with_unbreaking(
            slot,
            base_damage,
            default_max_damage,
            unbreaking_id,
            random,
        )
    }

    fn damage_slot_tool_with_unbreaking(
        &mut self,
        slot: usize,
        base_damage: i32,
        default_max_damage: i32,
        unbreaking_id: Option<i32>,
        random: &mut impl RandomSource,
    ) -> bool {
        if base_damage <= 0 || slot >= self.slots.len() {
            return false;
        }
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
    /// `/clear`: remove every stack (menu, armor, offhand, carried) and
    /// report how many items were removed.
    pub(crate) fn clear_all(&mut self) -> i32 {
        let mut removed = self.carried.take().map_or(0, |stack| stack.count);
        for slot in &mut self.slots {
            if let Some(stack) = slot.take() {
                removed += stack.count;
            }
        }
        removed
    }

    /// `/clear <item> [maxCount]`: remove stacks of one item, up to
    /// `max_count` (negative = all, 0 = count only, vanilla). Returns
    /// how many items were removed (or counted, for 0).
    pub(crate) fn clear_item(&mut self, item: i32, max_count: i32) -> i32 {
        if max_count == 0 {
            let carried = self
                .carried
                .as_ref()
                .filter(|stack| stack.item == item)
                .map_or(0, |stack| stack.count);
            return carried
                + self
                    .slots
                    .iter()
                    .flatten()
                    .filter(|stack| stack.item == item)
                    .map(|stack| stack.count)
                    .sum::<i32>();
        }
        let mut removed = 0;
        let mut budget = if max_count < 0 { i32::MAX } else { max_count };
        if let Some(stack) = self.carried.as_mut()
            && stack.item == item
        {
            let taken = stack.count.min(budget);
            stack.count -= taken;
            removed += taken;
            budget -= taken;
            if stack.count <= 0 {
                self.carried = None;
            }
        }
        for slot in &mut self.slots {
            if budget <= 0 {
                break;
            }
            if let Some(stack) = slot.as_mut()
                && stack.item == item
            {
                let taken = stack.count.min(budget);
                stack.count -= taken;
                removed += taken;
                budget -= taken;
                if stack.count <= 0 {
                    *slot = None;
                }
            }
        }
        removed
    }

    /// Shift-click order (`AbstractContainerMenu.moveItemStackTo` into
    /// the player range): main inventory menu slots first, then hotbar.
    pub(crate) fn insert_stack(&mut self, stack: &Stack, max_stack: i32) -> i32 {
        self.insert_stack_ordered(stack, max_stack, false)
    }

    /// Vanilla `Inventory.add` order (give, item pickup,
    /// `placeItemBackInInventory` remainders/returns): storage order,
    /// hotbar menu slots first, then main inventory.
    pub(crate) fn add_stack(&mut self, stack: &Stack, max_stack: i32) -> i32 {
        self.insert_stack_ordered(stack, max_stack, true)
    }

    fn insert_stack_ordered(&mut self, stack: &Stack, max_stack: i32, storage: bool) -> i32 {
        let limit = max_stack.max(1);
        let mut remaining = stack.count.max(0);
        let order: Vec<usize> = if storage {
            (36..45).chain(9..36).collect()
        } else {
            (9..45).collect()
        };
        for &index in &order {
            let Some(existing) = &mut self.slots[index] else {
                continue;
            };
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
        for &index in &order {
            if self.slots[index].is_some() {
                continue;
            }
            let moved = limit.min(remaining);
            let mut inserted = stack.clone();
            inserted.count = moved;
            self.slots[index] = Some(inserted);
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
            || !(matches!(slot, 1..=4) || (9..PLAYER_MENU_SLOTS as i16).contains(&slot))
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

fn click_menu_slot(
    slot: &mut Option<Stack>,
    carried: &mut Option<Stack>,
    button: i8,
    max_stack: &mut impl FnMut(i32) -> i32,
) -> bool {
    match (button, carried.take(), slot.take()) {
        (0, None, Some(stack)) => *carried = Some(stack),
        (0, Some(stack), None) => *slot = Some(stack),
        (0, Some(mut held), Some(mut target))
            if held.item == target.item
                && held.added == target.added
                && held.removed == target.removed =>
        {
            let room = (max_stack(target.item).max(1) - target.count).max(0);
            let moved = room.min(held.count);
            target.count += moved;
            held.count -= moved;
            *slot = Some(target);
            *carried = (held.count > 0).then_some(held);
        }
        (0, Some(held), Some(target)) => {
            *carried = Some(target);
            *slot = Some(held);
        }
        (1, None, Some(mut stack)) => {
            let take = (stack.count + 1) / 2;
            stack.count -= take;
            *carried = Some(Stack {
                count: take,
                ..stack.clone()
            });
            *slot = (stack.count > 0).then_some(stack);
        }
        (1, Some(mut held), None) => {
            let mut placed = held.clone();
            placed.count = 1;
            *slot = Some(placed);
            held.count -= 1;
            *carried = (held.count > 0).then_some(held);
        }
        (1, Some(mut held), Some(mut target))
            if held.item == target.item
                && held.added == target.added
                && held.removed == target.removed =>
        {
            if target.count < max_stack(target.item).max(1) {
                target.count += 1;
                held.count -= 1;
            }
            *slot = Some(target);
            *carried = (held.count > 0).then_some(held);
        }
        (1, Some(held), Some(target)) => {
            *carried = Some(target);
            *slot = Some(held);
        }
        (0 | 1, None, None) => {}
        _ => unreachable!("button was validated before menu slot operation"),
    }
    true
}

fn insert_container_stack(slots: &mut [Option<Stack>], stack: &Stack, max_stack: i32) -> i32 {
    let limit = max_stack.clamp(1, 99);
    let mut remaining = stack.count.max(0);
    for slot in slots.iter_mut() {
        let Some(existing) = slot else { continue };
        if existing.item != stack.item
            || existing.added != stack.added
            || existing.removed != stack.removed
        {
            continue;
        }
        let moved = (limit - existing.count).max(0).min(remaining);
        existing.count += moved;
        remaining -= moved;
        if remaining == 0 {
            return stack.count.max(0);
        }
    }
    for slot in slots.iter_mut() {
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

fn crafting_table_slot<'a>(
    grid: &'a mut [Option<Stack>; 9],
    player_slots: &'a mut [Option<Stack>],
    menu_slot: i16,
) -> Option<&'a mut Option<Stack>> {
    match menu_slot {
        1..=9 => grid.get_mut(usize::try_from(menu_slot - 1).ok()?),
        10..=45 => player_slots.get_mut(usize::try_from(menu_slot - 1).ok()?),
        _ => None,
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
    use serde_json::json;

    #[test]
    fn mount_menu_clicks_gate_saddle_and_body_and_quick_move_to_chest() {
        // Item ids: 10 saddle, 11 carpet, 12 stone.
        let may_place = |slot: usize, item: i32| match slot {
            0 => item == 10,
            1 => item == 11,
            _ => true,
        };
        let mut inventory = PlayerInventory::default();
        let mut mount: Vec<Option<Stack>> = vec![None; 17];
        // Stone does not fit the saddle slot.
        inventory.set_carried(Some(Stack::new(12, 5)));
        assert!(!inventory.click_mount_menu(&mut mount, true, false, 0, 0, |_| 64, may_place));
        assert_eq!(inventory.carried_stack().map(|s| s.count), Some(5));
        // A stack of saddles places exactly one.
        inventory.set_carried(Some(Stack::new(10, 3)));
        assert!(inventory.click_mount_menu(&mut mount, true, false, 0, 0, |_| 64, may_place));
        assert_eq!(mount[0].as_ref().map(|s| s.count), Some(1));
        assert_eq!(inventory.carried_stack().map(|s| s.count), Some(2));
        // The donkey's body slot is inactive.
        inventory.set_carried(Some(Stack::new(11, 1)));
        assert!(!inventory.click_mount_menu(&mut mount, true, false, 1, 0, |_| 64, may_place));
        inventory.set_carried(None);
        // Quick move: carpet from the player range onto a llama's body,
        // stone into the chest, then back out of the chest.
        let mut llama: Vec<Option<Stack>> = vec![None; 8];
        inventory.slots[9] = Some(Stack::new(11, 2));
        assert!(inventory.quick_move_mount_menu(&mut llama, false, true, 8, |_| 64, may_place));
        assert_eq!(llama[1].as_ref().map(|s| (s.item, s.count)), Some((11, 1)));
        assert_eq!(inventory.slots[9].as_ref().map(|s| s.count), Some(1));
        inventory.slots[10] = Some(Stack::new(12, 40));
        assert!(inventory.quick_move_mount_menu(&mut llama, false, true, 9, |_| 64, may_place));
        assert_eq!(llama[2].as_ref().map(|s| (s.item, s.count)), Some((12, 40)));
        assert!(inventory.quick_move_mount_menu(&mut llama, false, true, 2, |_| 64, may_place));
        assert!(llama[2].is_none());
        assert_eq!(inventory.slots[9].as_ref().map(|s| s.item), Some(11));
        assert_eq!(
            inventory.slots[10].as_ref().map(|s| (s.item, s.count)),
            Some((12, 40))
        );
    }

    #[test]
    fn crossbow_ammo_prefers_held_rocket_and_charged_roundtrips() {
        let item_ids = horizon_protocol::registry::Ids::from_names(vec![
            "minecraft:air".into(),
            "minecraft:arrow".into(),
            "minecraft:firework_rocket".into(),
            "minecraft:crossbow".into(),
        ]);
        let mut inventory = PlayerInventory::default();
        inventory.slots[36] = Some(Stack::new(3, 1));
        inventory.slots[10] = Some(Stack::new(1, 5));
        // Inventory arrow found when nothing is held.
        let (slot, template) = inventory.crossbow_ammo(0, &item_ids).unwrap();
        assert_eq!((slot, template.item, template.count), (10, 1, 1));
        // A held rocket in the off hand wins over inventory arrows.
        inventory.slots[45] = Some(Stack::new(2, 4));
        let (slot, template) = inventory.crossbow_ammo(0, &item_ids).unwrap();
        assert_eq!((slot, template.item, template.count), (45, 2, 1));
        assert!(inventory.consume_slot(45));
        assert_eq!(inventory.slots[45].as_ref().map(|s| s.count), Some(3));
        // Charged projectiles set and clear on the held crossbow.
        assert!(inventory.crossbow_charged(0, 0).is_empty());
        assert!(inventory.set_crossbow_charged(0, 0, vec![Stack::new(1, 1); 3]));
        assert_eq!(inventory.crossbow_charged(0, 0).len(), 3);
        assert!(inventory.set_crossbow_charged(0, 0, Vec::new()));
        assert!(inventory.crossbow_charged(0, 0).is_empty());
    }

    #[test]
    fn feather_falling_applies_to_stalagmite_via_is_fall_tag() {
        let damage_types = horizon_world::damage_source::Catalog::from_json(
            &json!({
                "data_version": horizon_world::DATA_VERSION,
                "types": [{
                    "id": "minecraft:stalagmite",
                    "message_id": "stalagmite",
                    "exhaustion": "00000000",
                    "scaling": "never",
                    "effects": "hurt",
                    "death_message_type": "default"
                }]
            }),
            &json!({
                "minecraft:is_fall": "{\"replace\":true,\"values\":[\"minecraft:stalagmite\"]}"
            }),
        )
        .unwrap();
        let mut inventory = PlayerInventory::default();
        let mut boots = Stack::new(1, 1);
        boots.added.push((
            component::ENCHANTMENTS,
            Component::Enchantments(vec![(42, 2)]),
        ));
        inventory.slots[8] = Some(boots);

        assert_eq!(
            inventory.damage_protection(
                "minecraft:stalagmite",
                &damage_types,
                None,
                None,
                None,
                None,
                Some(42),
            ),
            6.0
        );
    }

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
        // Vanilla Inventory.add: merge scan and free-slot scan both run
        // in storage order (hotbar menu slots 36..45 before main 9..36),
        // so a fresh give/pickup lands in the hotbar, not main storage.
        let mut inventory = PlayerInventory::default();
        assert_eq!(inventory.add_stack(&Stack::new(4, 2), 64), 2);
        assert_eq!(inventory.slots[36].as_ref().unwrap().count, 2);
        assert!(inventory.slots[9].is_none());

        let mut inventory = PlayerInventory::default();
        inventory.slots[9] = Some(Stack::new(4, 60));
        let incoming = Stack::new(4, 8);
        assert_eq!(inventory.add_stack(&incoming, 64), 8);
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 64);
        assert_eq!(inventory.slots[36].as_ref().unwrap().count, 4);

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

    #[test]
    fn merchant_costs_fill_atomically_and_result_takes_to_cursor() {
        let mut inventory = PlayerInventory::default();
        inventory.slots[9] = Some(Stack::new(5, 30)); // wheat-ish
        inventory.slots[36] = Some(Stack::new(7, 1));
        let mut costs = [None, None];
        // Cannot pay 40: nothing moves.
        assert!(!inventory.fill_trade_costs(&mut costs, &Stack::new(5, 40), None, |_| 64));
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 30);
        assert!(costs[0].is_none());
        // Can pay 20 + 1 of the second cost.
        assert!(inventory.fill_trade_costs(
            &mut costs,
            &Stack::new(5, 20),
            Some(&Stack::new(7, 1)),
            |_| 64
        ));
        assert_eq!(costs[0].as_ref().unwrap().count, 20);
        assert_eq!(costs[1].as_ref().unwrap().count, 1);
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 10);
        // Switching trades returns the payment first.
        assert!(inventory.fill_trade_costs(&mut costs, &Stack::new(5, 20), None, |_| 64));
        assert!(costs[1].is_none());
        assert_eq!(
            inventory.slots[9..45]
                .iter()
                .flatten()
                .filter(|stack| stack.item == 7)
                .map(|stack| stack.count)
                .sum::<i32>(),
            1
        );
        // Result goes to the cursor, then merges.
        assert!(inventory.take_trade_result(Stack::new(9, 6), 64).is_none());
        assert!(inventory.take_trade_result(Stack::new(9, 6), 64).is_none());
        assert_eq!(inventory.carried.as_ref().unwrap().count, 12);
        // Closing returns payment and cursor to storage.
        let overflow = inventory.return_merchant_costs(&mut costs, |_| 64);
        assert!(overflow.is_empty());
        assert_eq!(inventory.slots[9].as_ref().unwrap().count, 30);
    }
}
