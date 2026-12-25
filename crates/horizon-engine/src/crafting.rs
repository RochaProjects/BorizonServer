//! Server-authoritative shaped and shapeless crafting from vanilla recipes.

use horizon_protocol::{
    buf::Writer,
    item::{Component, Stack, component},
    packets::recipes::{HolderSet, RecipeBookEntry, RecipeDisplay, SlotDisplay},
    registry::{Builtin, Ids},
};
use horizon_world::loot::{LootData, recipe_result_id};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

/// Build the server's crafting recipe-book entries from the same prepared
/// recipe data used by the authoritative crafting matcher. Display ids are
/// deterministic for one resource pack and intentionally independent of
/// namespaced recipe ids, as required by the 26.3 wire protocol.
pub(crate) fn recipe_book_entries(
    recipes: &[(String, Value)],
    item_ids: &Ids,
    builtin: &Builtin,
    known_recipes: &BTreeSet<String>,
    to_be_displayed: &BTreeSet<String>,
) -> Vec<RecipeBookEntry> {
    let Some(categories) = builtin.get("minecraft:recipe_book_category") else {
        return Vec::new();
    };
    let Some(station_id) = item_ids.id("minecraft:crafting_table") else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (id, recipe) in recipes {
        if !known_recipes.contains(id) {
            continue;
        }
        if recipe.get("neoforge:conditions").is_some() {
            continue;
        }
        let result = if recipe["type"].as_str() == Some("minecraft:crafting_decorated_pot") {
            let Some(pot) = item_ids.id("minecraft:decorated_pot") else {
                continue;
            };
            Stack::new(pot, 1)
        } else {
            let Some(result) = recipe_stack(&recipe["result"], item_ids) else {
                continue;
            };
            result
        };
        let (display, category) = match recipe["type"].as_str() {
            Some("minecraft:crafting_shaped") => {
                let Some(pattern) = pattern(recipe) else {
                    continue;
                };
                let mut ingredients = Vec::with_capacity(pattern.len() * pattern[0].len());
                let mut valid = true;
                for row in &pattern {
                    for symbol in row {
                        if *symbol == ' ' {
                            ingredients.push(SlotDisplay::Empty);
                        } else if let Some(display) =
                            ingredient_display(&recipe["key"][symbol.to_string()], item_ids)
                        {
                            ingredients.push(display);
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if !valid {
                        break;
                    }
                }
                if !valid {
                    continue;
                }
                let category = crafting_category_id(recipe, categories);
                (
                    RecipeDisplay::Shaped {
                        width: pattern[0].len() as i32,
                        height: pattern.len() as i32,
                        ingredients,
                        result: SlotDisplay::ItemStack(result),
                        station: SlotDisplay::Item(station_id),
                    },
                    category,
                )
            }
            Some("minecraft:crafting_shapeless") => {
                let Some(raw) = recipe["ingredients"].as_array() else {
                    continue;
                };
                let Some(ingredients) = raw
                    .iter()
                    .map(|ingredient| ingredient_display(ingredient, item_ids))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                if ingredients.is_empty() || ingredients.len() > 9 {
                    continue;
                }
                (
                    RecipeDisplay::Shapeless {
                        ingredients,
                        result: SlotDisplay::ItemStack(result),
                        station: SlotDisplay::Item(station_id),
                    },
                    crafting_category_id(recipe, categories),
                )
            }
            Some("minecraft:crafting_decorated_pot") => {
                let Some(brick) = item_ids.id("minecraft:brick") else {
                    continue;
                };
                let side = SlotDisplay::Composite(vec![
                    SlotDisplay::Tag(HolderSet::Tag("minecraft:decorated_pot_sherds".to_owned())),
                    SlotDisplay::Item(brick),
                ]);
                let mut ingredients = vec![SlotDisplay::Empty; 9];
                for slot in [1, 3, 5, 7] {
                    ingredients[slot] = side.clone();
                }
                (
                    RecipeDisplay::Shaped {
                        width: 3,
                        height: 3,
                        ingredients,
                        result: SlotDisplay::ItemStack(result),
                        station: SlotDisplay::Item(station_id),
                    },
                    crafting_category_id(recipe, categories),
                )
            }
            _ => continue,
        };
        entries.push(RecipeBookEntry {
            id: entries.len() as i32,
            display,
            group: 0,
            category,
            requirements: None,
            flags: if to_be_displayed.contains(id) { 2 } else { 0 },
        });
    }
    entries
}

/// Resolve a recipe-book display id back to an authoritative crafting grid.
/// A `None` cell is empty; each occupied cell lists equivalent server item
/// ids, expanded from item tags using the loaded data pack.
pub(crate) fn placement_for_display(
    recipes: &[(String, Value)],
    display_id: i32,
    width: usize,
    height: usize,
    item_ids: &Ids,
    builtin: &Builtin,
    loot: &LootData,
    known_recipes: &BTreeSet<String>,
) -> Option<Vec<Option<Vec<i32>>>> {
    if display_id < 0 || width == 0 || height == 0 || width > 3 || height > 3 {
        return None;
    }
    let book = recipe_book_entries(recipes, item_ids, builtin, known_recipes, &BTreeSet::new());
    let entry = book.get(display_id as usize)?;
    let recipe = recipes
        .iter()
        .filter(|(id, recipe)| {
            known_recipes.contains(id) && recipe_book_supported(recipe, item_ids)
        })
        .nth(entry.id as usize)?
        .1
        .clone();
    let mut grid = vec![None; width * height];
    match recipe["type"].as_str()? {
        "minecraft:crafting_shaped" => {
            let pattern = pattern(&recipe)?;
            let recipe_width = pattern[0].len();
            let recipe_height = pattern.len();
            if recipe_width > width || recipe_height > height {
                return None;
            }
            let start_x = (width - recipe_width) / 2;
            let start_y = (height - recipe_height) / 2;
            for (y, row) in pattern.iter().enumerate() {
                for (x, symbol) in row.iter().enumerate() {
                    if *symbol == ' ' {
                        continue;
                    }
                    grid[(start_y + y) * width + start_x + x] = Some(ingredient_ids(
                        &recipe["key"][symbol.to_string()],
                        item_ids,
                        loot,
                    )?);
                }
            }
        }
        "minecraft:crafting_shapeless" => {
            let ingredients = recipe["ingredients"].as_array()?;
            if ingredients.is_empty() || ingredients.len() > grid.len() {
                return None;
            }
            for (slot, ingredient) in ingredients.iter().enumerate() {
                grid[slot] = Some(ingredient_ids(ingredient, item_ids, loot)?);
            }
        }
        "minecraft:crafting_decorated_pot" => {
            if width != 3 || height != 3 {
                return None;
            }
            let side = ingredient_ids(
                &serde_json::json!(["#minecraft:decorated_pot_sherds", "minecraft:brick"]),
                item_ids,
                loot,
            )?;
            for slot in [1, 3, 5, 7] {
                grid[slot] = Some(side.clone());
            }
        }
        _ => return None,
    }
    Some(grid)
}

pub(crate) fn recipe_id_for_display<'a>(
    recipes: &'a [(String, Value)],
    display_id: i32,
    known_recipes: &BTreeSet<String>,
    item_ids: &Ids,
) -> Option<&'a str> {
    if display_id < 0 {
        return None;
    }
    recipes
        .iter()
        .filter(|(id, recipe)| {
            known_recipes.contains(id) && recipe_book_supported(recipe, item_ids)
        })
        .nth(display_id as usize)
        .map(|(id, _)| id.as_str())
}

/// Evaluate recipe rewards against current inventory and transient supported
/// triggers. Unsupported advancement trigger kinds cannot grant recipes here.
pub(crate) fn unlock_recipes_from_inventory(
    advancements: &[(String, Value)],
    inventory: &HashMap<String, i32>,
    occupied_slots: usize,
    entered_water: bool,
    known: &BTreeSet<String>,
    loot: &LootData,
) -> Vec<String> {
    let mut known_after = known.clone();
    loop {
        let before = known_after.len();
        for (_, advancement) in advancements {
            let Some(rewards) = advancement["rewards"]["recipes"].as_array() else {
                continue;
            };
            let Some(criteria) = advancement["criteria"].as_object() else {
                continue;
            };
            let requirements = advancement["requirements"].as_array();
            let groups = requirements.map(|groups| {
                groups
                    .iter()
                    .filter_map(Value::as_array)
                    .map(|group| group.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            });
            let groups =
                groups.unwrap_or_else(|| criteria.keys().map(|name| vec![name.as_str()]).collect());
            let complete = !groups.is_empty()
                && groups.iter().all(|group| {
                    group.iter().any(|criterion_name| {
                        let Some(criterion) = criteria.get(*criterion_name) else {
                            return false;
                        };
                        criterion_met(
                            criterion,
                            inventory,
                            occupied_slots,
                            entered_water,
                            &known_after,
                            loot,
                        )
                    })
                });
            if complete {
                for recipe in rewards.iter().filter_map(Value::as_str) {
                    known_after.insert(qualify_id(recipe));
                }
            }
        }
        if known_after.len() == before {
            break;
        }
    }
    known_after.difference(known).cloned().collect()
}

fn qualify_id(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

fn criterion_met(
    criterion: &Value,
    inventory: &HashMap<String, i32>,
    occupied_slots: usize,
    entered_water: bool,
    known_recipes: &BTreeSet<String>,
    loot: &LootData,
) -> bool {
    match criterion["trigger"].as_str() {
        Some("minecraft:inventory_changed") => {
            if let Some(slots) = criterion["conditions"]["slots"].as_object()
                && !count_matches(&slots["occupied"], occupied_slots as i32)
            {
                return false;
            }
            let Some(predicates) = criterion["conditions"]["items"].as_array() else {
                return !inventory.is_empty();
            };
            predicates.is_empty()
                || predicates.iter().any(|predicate| {
                    inventory.iter().any(|(item, count)| {
                        *count > 0 && item_predicate_matches(predicate, item, *count, loot)
                    })
                })
        }
        Some("minecraft:recipe_unlocked") => {
            let recipes = &criterion["conditions"]["recipes"];
            match recipes {
                Value::String(recipe) => known_recipes.contains(&qualify_id(recipe)),
                Value::Array(recipes) => recipes
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|recipe| known_recipes.contains(&qualify_id(recipe))),
                _ => false,
            }
        }
        // Recipe advancements with an unconditional tick requirement (the
        // crafting table recipe in vanilla 26.3) are granted at first
        // evaluation, including the initial PLAY synchronization.
        Some("minecraft:tick") => true,
        Some("minecraft:enter_block") => {
            entered_water
                && block_spec_matches(&criterion["conditions"]["blocks"], "minecraft:water", loot)
        }
        _ => false,
    }
}

fn block_spec_matches(spec: &Value, block: &str, loot: &LootData) -> bool {
    match spec {
        Value::String(spec) => spec
            .strip_prefix('#')
            .map_or(spec == block, |tag| loot.in_tag("block", tag, block)),
        Value::Array(specs) => specs
            .iter()
            .any(|spec| block_spec_matches(spec, block, loot)),
        _ => false,
    }
}

fn item_predicate_matches(predicate: &Value, item: &str, count: i32, loot: &LootData) -> bool {
    let Some(fields) = predicate.as_object() else {
        return false;
    };
    if fields
        .keys()
        .any(|key| !matches!(key.as_str(), "items" | "count"))
    {
        return false;
    }
    let item_match = match &predicate["items"] {
        Value::String(spec) => matches_item_spec(spec, item, loot),
        Value::Array(specs) => specs
            .iter()
            .filter_map(Value::as_str)
            .any(|spec| matches_item_spec(spec, item, loot)),
        Value::Null => true,
        _ => false,
    };
    item_match && count_matches(&predicate["count"], count)
}

fn matches_item_spec(spec: &str, item: &str, loot: &LootData) -> bool {
    spec.strip_prefix('#')
        .map_or(spec == item, |tag| loot.in_tag("item", tag, item))
}

fn count_matches(condition: &Value, count: i32) -> bool {
    match condition {
        Value::Null => true,
        Value::Object(bounds) => {
            let min = bounds.get("min").and_then(Value::as_i64).unwrap_or(0);
            let max = bounds
                .get("max")
                .and_then(Value::as_i64)
                .unwrap_or(i64::MAX);
            i64::from(count) >= min && i64::from(count) <= max
        }
        Value::Number(number) => number
            .as_i64()
            .is_some_and(|required| i64::from(count) == required),
        _ => false,
    }
}

fn recipe_book_supported(recipe: &Value, item_ids: &Ids) -> bool {
    if recipe.get("neoforge:conditions").is_some() {
        return false;
    }
    if recipe["type"].as_str() == Some("minecraft:crafting_decorated_pot") {
        return item_ids.id("minecraft:decorated_pot").is_some()
            && item_ids.id("minecraft:brick").is_some();
    }
    if recipe_stack(&recipe["result"], item_ids).is_none() {
        return false;
    }
    match recipe["type"].as_str() {
        Some("minecraft:crafting_shaped") => pattern(recipe).is_some_and(|pattern| {
            pattern.iter().flatten().all(|symbol| {
                *symbol == ' '
                    || ingredient_display(&recipe["key"][symbol.to_string()], item_ids).is_some()
            })
        }),
        Some("minecraft:crafting_shapeless") => {
            recipe["ingredients"].as_array().is_some_and(|ingredients| {
                !ingredients.is_empty()
                    && ingredients.len() <= 9
                    && ingredients
                        .iter()
                        .all(|ingredient| ingredient_display(ingredient, item_ids).is_some())
            })
        }
        _ => false,
    }
}

fn ingredient_ids(ingredient: &Value, item_ids: &Ids, loot: &LootData) -> Option<Vec<i32>> {
    let mut names = Vec::new();
    ingredient_names(ingredient, &mut names)?;
    let mut ids = Vec::new();
    for name in names {
        if let Some(tag) = name.strip_prefix('#') {
            ids.extend(item_ids.names.iter().filter_map(|item| {
                (!item.is_empty() && loot.in_tag("item", tag, item))
                    .then(|| item_ids.id(item))
                    .flatten()
            }));
        } else {
            ids.push(item_ids.id(&name)?);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    (!ids.is_empty()).then_some(ids)
}

fn ingredient_names<'a>(ingredient: &'a Value, names: &mut Vec<String>) -> Option<()> {
    match ingredient {
        Value::String(name) => names.push(name.clone()),
        Value::Array(values) => {
            for value in values {
                ingredient_names(value, names)?;
            }
        }
        Value::Object(fields) => {
            if let Some(name) = fields.get("item").and_then(Value::as_str) {
                names.push(name.to_owned());
            } else if let Some(tag) = fields.get("tag").and_then(Value::as_str) {
                names.push(format!("#{tag}"));
            } else if let Some(nested) = fields.get("items").or_else(|| fields.get("ingredient")) {
                ingredient_names(nested, names)?;
            } else {
                return None;
            }
        }
        _ => return None,
    }
    Some(())
}

fn crafting_category_id(recipe: &Value, categories: &Ids) -> i32 {
    let category = recipe["category"].as_str().unwrap_or("misc");
    let name = match category {
        "building" => "minecraft:crafting_building_blocks",
        "redstone" => "minecraft:crafting_redstone",
        "equipment" => "minecraft:crafting_equipment",
        _ => "minecraft:crafting_misc",
    };
    categories.id(name).unwrap_or(0)
}

fn ingredient_display(ingredient: &Value, item_ids: &Ids) -> Option<SlotDisplay> {
    match ingredient {
        Value::String(name) if name.starts_with('#') => {
            Some(SlotDisplay::Tag(HolderSet::Tag(name[1..].to_owned())))
        }
        Value::String(name) => Some(SlotDisplay::Item(item_ids.id(name)?)),
        Value::Array(values) => {
            let items = values
                .iter()
                .map(|value| ingredient_display(value, item_ids))
                .collect::<Option<Vec<_>>>()?;
            Some(if items.len() == 1 {
                items.into_iter().next()?
            } else {
                SlotDisplay::Composite(items)
            })
        }
        Value::Object(fields) if fields.len() == 1 => {
            if let Some(name) = fields.get("item").and_then(Value::as_str) {
                Some(SlotDisplay::Item(item_ids.id(name)?))
            } else if let Some(tag) = fields.get("tag").and_then(Value::as_str) {
                Some(SlotDisplay::Tag(HolderSet::Tag(tag.to_owned())))
            } else {
                ingredient_display(fields.values().next()?, item_ids)
            }
        }
        _ => None,
    }
}

/// The matching crafting recipe: its id (what `recipe_crafted`
/// criteria name), the result stack, consumed grid slots and remainders.
pub(crate) fn player_recipe(
    recipes: &[(String, Value)],
    grid: &[Option<Stack>],
    width: usize,
    height: usize,
    item_ids: &Ids,
    loot: &LootData,
) -> Option<(String, Stack, Vec<usize>, Vec<(usize, Stack)>)> {
    if width == 0 || height == 0 || width > 3 || height > 3 || grid.len() != width * height {
        return None;
    }
    recipes.iter().find_map(|(recipe_id, recipe)| {
        if recipe.get("neoforge:conditions").is_some() {
            return None;
        }
        if recipe["type"].as_str() == Some("minecraft:crafting_decorated_pot") {
            return decorated_pot_recipe(recipe_id, grid, width, height, item_ids, loot);
        }
        let result = recipe_stack(&recipe["result"], item_ids)?;
        match recipe["type"].as_str()? {
            "minecraft:crafting_shaped" => {
                let pattern = pattern(recipe)?;
                let (pattern_width, pattern_height) = (pattern[0].len(), pattern.len());
                if pattern_width > 3 || pattern_height > 3 {
                    return None;
                }
                if pattern_width > width || pattern_height > height {
                    return None;
                }
                for y in 0..=height - pattern_height {
                    for x in 0..=width - pattern_width {
                        for mirrored in [false, true] {
                            if shaped_matches(
                                recipe, &pattern, grid, width, height, item_ids, loot, x, y,
                                mirrored,
                            ) {
                                let consumed = occupied(grid);
                                return Some((
                                    recipe_id.clone(),
                                    result.clone(),
                                    consumed.clone(),
                                    remainders(grid, &consumed, item_ids, loot),
                                ));
                            }
                        }
                    }
                }
                None
            }
            "minecraft:crafting_shapeless" => {
                let ingredients = recipe["ingredients"].as_array()?;
                let slots = occupied(grid);
                if ingredients.is_empty() || ingredients.len() != slots.len() {
                    return None;
                }
                let names = slots
                    .iter()
                    .map(|slot| item_ids.name(grid[*slot].as_ref()?.item))
                    .collect::<Option<Vec<_>>>()?;
                let mut used = vec![false; slots.len()];
                if shapeless_match(ingredients, &names, loot, 0, &mut used) {
                    Some((
                        recipe_id.clone(),
                        result,
                        slots.clone(),
                        remainders(grid, &slots, item_ids, loot),
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    })
}

/// Vanilla `DecoratedPotRecipe`: a 3x3 cross of pottery sherds and/or
/// bricks (corners and centre empty) yields a decorated pot whose
/// `pot_decorations` sides are back (top), left, right and front
/// (bottom); a brick side is undecorated. An all-brick pot carries no
/// component. Sherd stack components are not preserved (sherds carry
/// none in vanilla).
fn decorated_pot_recipe(
    recipe_id: &str,
    grid: &[Option<Stack>],
    width: usize,
    height: usize,
    item_ids: &Ids,
    loot: &LootData,
) -> Option<(String, Stack, Vec<usize>, Vec<(usize, Stack)>)> {
    if width != 3 || height != 3 {
        return None;
    }
    if [0, 2, 4, 6, 8]
        .iter()
        .any(|slot| grid[*slot].as_ref().is_some_and(|stack| stack.count > 0))
    {
        return None;
    }
    let sides = [1, 3, 5, 7];
    let mut writer = Writer::new();
    let mut decorated = false;
    for slot in sides {
        let stack = grid[slot].as_ref().filter(|stack| stack.count > 0)?;
        let name = item_ids.name(stack.item)?;
        if name == "minecraft:brick" {
            writer.bool(false);
        } else if loot.in_tag("item", "minecraft:decorated_pot_sherds", name) {
            decorated = true;
            writer.bool(true);
            // ItemStackTemplate: item, count, added and removed counts.
            writer.varint(stack.item);
            writer.varint(1);
            writer.varint(0);
            writer.varint(0);
        } else {
            return None;
        }
    }
    let mut result = Stack::new(item_ids.id("minecraft:decorated_pot")?, 1);
    if decorated {
        result
            .added
            .push((component::POT_DECORATIONS, Component::Raw(writer.data)));
    }
    Some((recipe_id.to_owned(), result, sides.to_vec(), Vec::new()))
}

fn remainders(
    grid: &[Option<Stack>],
    consumed_slots: &[usize],
    item_ids: &Ids,
    loot: &LootData,
) -> Vec<(usize, Stack)> {
    consumed_slots
        .iter()
        .filter_map(|slot| {
            let input = grid.get(*slot)?.as_ref()?;
            let input_name = item_ids.name(input.item)?;
            let remainder = loot.crafting_remainder(input_name)?;
            Some((*slot, Stack::new(item_ids.id(remainder)?, 1)))
        })
        .collect()
}

fn occupied(grid: &[Option<Stack>]) -> Vec<usize> {
    grid.iter()
        .enumerate()
        .filter_map(|(index, stack)| {
            stack
                .as_ref()
                .filter(|stack| stack.count > 0)
                .map(|_| index)
        })
        .collect()
}

fn recipe_stack(result: &Value, item_ids: &Ids) -> Option<Stack> {
    if result.get("components").is_some() {
        return None;
    }
    let name = recipe_result_id(result)?;
    let count = result["count"].as_i64().unwrap_or(1);
    let count = i32::try_from(count).ok().filter(|count| *count > 0)?;
    Some(Stack::new(item_ids.id(name)?, count))
}

fn pattern(recipe: &Value) -> Option<Vec<Vec<char>>> {
    let rows = recipe["pattern"].as_array()?;
    let mut rows: Vec<Vec<char>> = rows
        .iter()
        .map(|row| row.as_str().map(|row| row.chars().collect()))
        .collect::<Option<_>>()?;
    while rows
        .first()
        .is_some_and(|row| row.iter().all(|cell| *cell == ' '))
    {
        rows.remove(0);
    }
    while rows
        .last()
        .is_some_and(|row| row.iter().all(|cell| *cell == ' '))
    {
        rows.pop();
    }
    if rows.is_empty() {
        return None;
    }
    if rows.iter().any(|row| row.len() != rows[0].len()) {
        return None;
    }
    let min_x = rows
        .iter()
        .flat_map(|row| row.iter().enumerate())
        .filter_map(|(x, cell)| (*cell != ' ').then_some(x))
        .min()?;
    let max_x = rows
        .iter()
        .flat_map(|row| row.iter().enumerate())
        .filter_map(|(x, cell)| (*cell != ' ').then_some(x))
        .max()?;
    for row in &mut rows {
        *row = row[min_x..=max_x].to_vec();
    }
    Some(rows)
}

fn shaped_matches(
    recipe: &Value,
    pattern: &[Vec<char>],
    grid: &[Option<Stack>],
    width: usize,
    height: usize,
    item_ids: &Ids,
    loot: &LootData,
    x: usize,
    y: usize,
    mirrored: bool,
) -> bool {
    for grid_y in 0..height {
        for grid_x in 0..width {
            let inside = grid_x >= x
                && grid_x < x + pattern[0].len()
                && grid_y >= y
                && grid_y < y + pattern.len();
            let ingredient = if inside {
                let px = if mirrored {
                    pattern[0].len() - 1 - (grid_x - x)
                } else {
                    grid_x - x
                };
                let symbol = pattern[grid_y - y][px];
                (symbol != ' ').then(|| &recipe["key"][symbol.to_string()])
            } else {
                None
            };
            let slot = &grid[grid_y * width + grid_x];
            match (ingredient, slot) {
                (None, None) => {}
                (Some(ingredient), Some(stack))
                    if item_matches(ingredient, stack.item, item_ids, loot) => {}
                _ => return false,
            }
        }
    }
    true
}

fn item_matches(ingredient: &Value, item: i32, item_ids: &Ids, loot: &LootData) -> bool {
    let item_name = item_ids.name(item);
    ingredient_matches_name(ingredient, item_name, loot)
}

fn ingredient_matches_name(ingredient: &Value, item: Option<&str>, loot: &LootData) -> bool {
    let Some(item) = item else { return false };
    match ingredient {
        Value::String(name) => named_match(name, item, loot),
        Value::Array(items) => items
            .iter()
            .any(|entry| ingredient_matches_name(entry, Some(item), loot)),
        Value::Object(fields) => {
            if let Some(name) = fields.get("item").and_then(Value::as_str) {
                return fields.len() == 1 && name == item;
            }
            if let Some(tag) = fields.get("tag").and_then(Value::as_str) {
                return fields.len() == 1 && loot.in_tag("item", tag, item);
            }
            fields
                .get("items")
                .or_else(|| fields.get("ingredient"))
                .is_some_and(|nested| {
                    fields.len() == 1 && ingredient_matches_name(nested, Some(item), loot)
                })
        }
        _ => false,
    }
}

fn named_match(name: &str, item: &str, loot: &LootData) -> bool {
    if let Some(tag) = name.strip_prefix('#') {
        loot.in_tag("item", tag, item)
    } else {
        name == item
    }
}

fn shapeless_match(
    ingredients: &[Value],
    items: &[&str],
    loot: &LootData,
    index: usize,
    used: &mut [bool],
) -> bool {
    if index == ingredients.len() {
        return true;
    }
    for item_index in 0..items.len() {
        if !used[item_index]
            && ingredient_matches_name(&ingredients[index], Some(items[item_index]), loot)
        {
            used[item_index] = true;
            if shapeless_match(ingredients, items, loot, index + 1, used) {
                return true;
            }
            used[item_index] = false;
        }
    }
    false
}

/// Cooking recipe (smelting/blasting/smoking/campfire) for one
/// ingredient item id: result stack, cooking time and experience.
pub(crate) fn cooking_recipe(
    recipes: &[(String, Value)],
    recipe_type: &str,
    ingredient: i32,
    item_ids: &Ids,
    loot: &LootData,
) -> Option<(Stack, i32, f32)> {
    for (_, recipe) in recipes {
        if recipe["type"].as_str() != Some(recipe_type) {
            continue;
        }
        let Some(ids) = ingredient_ids(&recipe["ingredient"], item_ids, loot) else {
            continue;
        };
        if !ids.contains(&ingredient) {
            continue;
        }
        let result = recipe_stack(&recipe["result"], item_ids)?;
        let cooking_time = recipe["cookingtime"].as_i64().unwrap_or(200) as i32;
        let experience = recipe["experience"].as_f64().unwrap_or(0.0) as f32;
        return Some((result, cooking_time.max(1), experience));
    }
    None
}

/// Stonecutting results for one ingredient item id, in recipe order.
pub(crate) fn stonecutting_results(
    recipes: &[(String, Value)],
    ingredient: i32,
    item_ids: &Ids,
    loot: &LootData,
) -> Vec<Stack> {
    let mut results = Vec::new();
    for (_, recipe) in recipes {
        if recipe["type"].as_str() != Some("minecraft:stonecutting") {
            continue;
        }
        let Some(ids) = ingredient_ids(&recipe["ingredient"], item_ids, loot) else {
            continue;
        };
        if !ids.contains(&ingredient) {
            continue;
        }
        if let Some(result) = recipe_stack(&recipe["result"], item_ids) {
            results.push(result);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loot() -> LootData {
        let root =
            std::env::temp_dir().join(format!("horizon-decorated-pot-loot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tag = root.join("data/minecraft/tags/item/decorated_pot_sherds.json");
        std::fs::create_dir_all(tag.parent().unwrap()).unwrap();
        std::fs::write(root.join("items.json"), "{}").unwrap();
        std::fs::write(
            tag,
            r#"{"values": ["minecraft:archer_pottery_sherd", "minecraft:arms_up_pottery_sherd", "minecraft:blade_pottery_sherd", "minecraft:brewer_pottery_sherd"]}"#,
        )
        .unwrap();
        let loot = LootData::load(&root, &horizon_world::loot::PackOverlay::NONE).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        loot
    }

    #[test]
    fn decorated_pot_cross_yields_pot_with_sides_in_order() {
        let names = [
            "minecraft:air",
            "minecraft:brick",
            "minecraft:archer_pottery_sherd",
            "minecraft:arms_up_pottery_sherd",
            "minecraft:blade_pottery_sherd",
            "minecraft:brewer_pottery_sherd",
            "minecraft:decorated_pot",
            "minecraft:stone",
        ];
        let item_ids = Ids::from_names(names.iter().map(|name| name.to_string()).collect());
        let recipes = vec![(
            "minecraft:decorated_pot".to_owned(),
            serde_json::json!({"type": "minecraft:crafting_decorated_pot", "category": "misc"}),
        )];
        let loot = loot();
        let stack = |name: &str| Some(Stack::new(item_ids.id(name).unwrap(), 1));
        // Back archer, left brick, right blade, front brewer.
        let grid = vec![
            None,
            stack("minecraft:archer_pottery_sherd"),
            None,
            stack("minecraft:brick"),
            None,
            stack("minecraft:blade_pottery_sherd"),
            None,
            stack("minecraft:brewer_pottery_sherd"),
            None,
        ];
        let (recipe_id, result, consumed, remainders) =
            player_recipe(&recipes, &grid, 3, 3, &item_ids, &loot).expect("decorated pot");
        // The id the vanilla recipe_crafted criterion names.
        assert_eq!(recipe_id, "minecraft:decorated_pot");
        assert_eq!(result.item, item_ids.id("minecraft:decorated_pot").unwrap());
        assert_eq!(consumed, [1, 3, 5, 7]);
        assert!(remainders.is_empty());
        // pot_decorations: back/left/right/front optional templates,
        // the brick side undecorated.
        let side = |name: &str| {
            let mut bytes = vec![1];
            bytes.push(item_ids.id(name).unwrap() as u8);
            bytes.extend([1, 0, 0]);
            bytes
        };
        let mut expected = side("minecraft:archer_pottery_sherd");
        expected.push(0);
        expected.extend(side("minecraft:blade_pottery_sherd"));
        expected.extend(side("minecraft:brewer_pottery_sherd"));
        assert_eq!(
            result.component(component::POT_DECORATIONS),
            Some(&Component::Raw(expected))
        );

        // Four sherds (the advancement shape) and four bricks both craft;
        // the all-brick pot carries no component.
        for name in ["minecraft:arms_up_pottery_sherd", "minecraft:brick"] {
            let mut grid = vec![None; 9];
            for slot in [1, 3, 5, 7] {
                grid[slot] = stack(name);
            }
            let (_, result, _, _) =
                player_recipe(&recipes, &grid, 3, 3, &item_ids, &loot).expect(name);
            assert_eq!(
                result.component(component::POT_DECORATIONS).is_some(),
                name != "minecraft:brick"
            );
        }

        // A filled corner or centre, a non-sherd side and the 2x2 grid
        // do not craft.
        let mut grid = vec![None; 9];
        for slot in [0, 1, 3, 5, 7] {
            grid[slot] = stack("minecraft:brick");
        }
        assert!(player_recipe(&recipes, &grid, 3, 3, &item_ids, &loot).is_none());
        let mut grid = vec![None; 9];
        for slot in [1, 3, 5] {
            grid[slot] = stack("minecraft:brick");
        }
        grid[7] = stack("minecraft:stone");
        assert!(player_recipe(&recipes, &grid, 3, 3, &item_ids, &loot).is_none());
        let grid = vec![stack("minecraft:brick"); 4];
        assert!(player_recipe(&recipes, &grid, 2, 2, &item_ids, &loot).is_none());
    }
}
