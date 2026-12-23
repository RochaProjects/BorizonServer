//! Dedicated-player hunger hooks backed by the server-safe world contracts.

use horizon_core::{geometry::Vec3, position::BlockPos};
use horizon_world::{
    attributes::entity::{Catalog, EntityAttributes},
    combat_rules::ArmorWorld,
    damage_immunity::{self, DamageRule, ImmunityTag, ImmunityWorld},
    damage_reduction::Bypass,
    damage_source::{DamageSource, DamageTypeId, Scaling},
    food::{Difficulty, FoodData, FoodWorld},
    living_damage::DamageStat,
    living_hurt::{HurtState, HurtTag, HurtWorld},
    movement_statistics::{self, MovementStat, MovementStatisticsWorld},
    player_health::{PlayerAttributeHealth, PlayerFloatIds},
    player_hurt::{CausingEntity, PlayerHurtWorld, ServerPlayerHurtWorld},
    server_player_combat::{CombatEnvironment, ServerPlayerCombat},
    server_player_damage::ServerDamageEnvironment,
    synced_floats::{FloatValue, Observer, SyncedFloats},
};
use std::{convert::Infallible, sync::Arc};

#[derive(Clone, Debug)]
pub(crate) struct PlayerHealth {
    attributes: EntityAttributes,
    equipment_modifiers: Vec<(horizon_world::attributes::entity::AttributeId, String)>,
    data: SyncedFloats,
    ids: PlayerFloatIds,
    hurt: HurtState<DamageTypeId>,
    dead: bool,
    death_message: Option<String>,
}

impl PlayerHealth {
    pub(crate) fn new(
        catalog: Arc<Catalog>,
        ids: PlayerFloatIds,
        initial_health: f32,
    ) -> Result<Self, String> {
        let attributes = catalog
            .create("minecraft:player")
            .ok_or("attributes.json has no minecraft:player defaults")?;
        let data = SyncedFloats::new(&[
            FloatValue {
                id: ids.health,
                value: initial_health,
            },
            FloatValue {
                id: ids.absorption,
                value: 0.0,
            },
        ])
        .map_err(|error| format!("initialize player health data: {error}"))?;
        let mut player = Self {
            attributes,
            equipment_modifiers: Vec::new(),
            data,
            ids,
            hurt: HurtState {
                no_action_time: 0,
                cooldown: 0,
                last_hurt: 0.0,
                hurt_duration: 0,
                hurt_time: 0,
                last_source: None,
                last_stamp: 0,
            },
            dead: initial_health <= 0.0,
            death_message: None,
        };
        player.set_health(initial_health)?;
        Ok(player)
    }

    pub(crate) fn health(&self) -> f32 {
        self.data
            .get(self.ids.health)
            .expect("validated player health data ID")
    }

    pub(crate) fn fall_damage(&mut self, distance: f64, block_multiplier: f32) -> f32 {
        let attribute_value = |attributes: &mut EntityAttributes, name: &str, fallback| {
            attributes
                .catalog()
                .id(name)
                .filter(|id| attributes.has(*id))
                .and_then(|id| attributes.value(id).ok())
                .filter(|value| value.is_finite())
                .unwrap_or(fallback)
        };
        let safe_distance =
            attribute_value(&mut self.attributes, "minecraft:safe_fall_distance", 3.0);
        let multiplier = attribute_value(
            &mut self.attributes,
            "minecraft:fall_damage_multiplier",
            1.0,
        );
        let damage = ((distance + 1.0e-6 - safe_distance).max(0.0)
            * multiplier
            * f64::from(block_multiplier))
        .floor()
        .clamp(0.0, f64::from(f32::MAX));
        damage as f32
    }

    pub(crate) fn burning_time(&mut self) -> f64 {
        self.attributes
            .catalog()
            .id("minecraft:burning_time")
            .filter(|id| self.attributes.has(*id))
            .and_then(|id| self.attributes.value(id).ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(1.0)
    }

    pub(crate) fn oxygen_bonus(&mut self) -> f64 {
        self.attributes
            .catalog()
            .id("minecraft:oxygen_bonus")
            .filter(|id| self.attributes.has(*id))
            .and_then(|id| self.attributes.value(id).ok())
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
    }

    /// Read an already-instantiated player attribute for gameplay formulas
    /// whose vanilla owner shares the same attribute set (for example mining).
    pub(crate) fn attribute_value(&mut self, name: &str, fallback: f64) -> f64 {
        self.attributes
            .catalog()
            .id(name)
            .filter(|id| self.attributes.has(*id))
            .and_then(|id| self.attributes.value(id).ok())
            .filter(|value| value.is_finite())
            .unwrap_or(fallback)
    }

    pub(crate) fn apply_equipment_modifiers(
        &mut self,
        modifiers: &[(String, String, f64, horizon_world::attributes::Operation)],
    ) -> Result<(), String> {
        self.clear_equipment_modifiers()?;
        for (attribute, name, amount, operation) in modifiers {
            let Some(id) = self.attributes.catalog().id(attribute) else {
                continue;
            };
            if !self.attributes.has(id) {
                continue;
            }
            let modifier = horizon_world::attributes::Modifier::new(name, *amount, *operation)
                .map_err(|error| format!("build equipped modifier {name}: {error}"))?;
            self.attributes
                .edit(id, |instance, dirty| {
                    instance.add_or_update_transient(modifier, dirty)
                })
                .ok_or_else(|| format!("player has no attribute instance for {attribute}"))?
                .map_err(|error| format!("apply equipped modifier {name}: {error:?}"))?;
            self.equipment_modifiers.push((id, name.clone()));
        }
        Ok(())
    }

    pub(crate) fn clear_equipment_modifiers(&mut self) -> Result<(), String> {
        for (id, name) in self.equipment_modifiers.drain(..).rev() {
            self.attributes
                .edit(id, |instance, dirty| instance.remove(&name, dirty))
                .ok_or_else(|| format!("player has no attribute instance for {name}"))?
                .map_err(|error| format!("remove equipped modifier {name}: {error:?}"))?;
        }
        Ok(())
    }

    fn set_health(&mut self, value: f32) -> Result<(), String> {
        let mut observer = NoopHealthObserver;
        let mut health = PlayerAttributeHealth::new(
            &mut self.attributes,
            &mut self.data,
            self.ids,
            self.dead,
            &mut observer,
        )
        .map_err(|error| format!("bind player health: {error}"))?;
        health
            .set_health(value)
            .map_err(|error| format!("set player health: {error}"))
    }

    pub(crate) fn heal(&mut self, amount: f32) -> Result<(), String> {
        let mut observer = NoopHealthObserver;
        let mut health = PlayerAttributeHealth::new(
            &mut self.attributes,
            &mut self.data,
            self.ids,
            self.dead,
            &mut observer,
        )
        .map_err(|error| format!("bind player health: {error}"))?;
        health
            .heal(amount)
            .map_err(|error| format!("heal player: {error}"))
    }

    fn is_hurt(&mut self) -> Result<bool, String> {
        let mut observer = NoopHealthObserver;
        let mut health = PlayerAttributeHealth::new(
            &mut self.attributes,
            &mut self.data,
            self.ids,
            self.dead,
            &mut observer,
        )
        .map_err(|error| format!("bind player health: {error}"))?;
        health
            .is_hurt()
            .map_err(|error| format!("read player health: {error}"))
    }

    /// Vanilla living tick: the hurt cooldown (`invulnerableTime`) and
    /// hurt animation timers decay once per server tick.
    pub(crate) fn tick_hurt_cooldown(&mut self) {
        self.hurt.cooldown = (self.hurt.cooldown - 1).max(0);
        self.hurt.hurt_time = (self.hurt.hurt_time - 1).max(0);
        self.hurt.no_action_time = self.hurt.no_action_time.saturating_add(1);
    }

    pub(crate) fn is_dead(&self) -> bool {
        self.dead
    }

    pub(crate) fn death_message(&self) -> &str {
        self.death_message
            .as_deref()
            .unwrap_or("death.attack.generic")
    }

    pub(crate) fn respawn(&mut self, health: f32) -> Result<(), String> {
        self.dead = false;
        self.death_message = None;
        self.hurt = HurtState {
            no_action_time: 0,
            cooldown: 0,
            last_hurt: 0.0,
            hurt_duration: 0,
            hurt_time: 0,
            last_source: None,
            last_stamp: 0,
        };
        self.set_health(health)
    }
}

struct NoopHealthObserver;

impl Observer for NoopHealthObserver {
    type Error = Infallible;

    fn updated(&mut self, _: &mut SyncedFloats, _: u8) -> Result<(), Self::Error> {
        Ok(())
    }
}

struct FoodTick<'a> {
    health: &'a mut PlayerHealth,
    damage_types: &'a horizon_world::damage_source::Catalog,
    difficulty: Difficulty,
    natural_regeneration: bool,
    invulnerable: bool,
    game_time: i64,
    resistance_amplifier: Option<i32>,
}

impl FoodWorld for FoodTick<'_> {
    type Error = String;
    type Level = ();

    fn level(&mut self, _: &mut FoodData) -> Result<Self::Level, Self::Error> {
        Ok(())
    }

    fn difficulty(&mut self, _: Self::Level, _: &mut FoodData) -> Result<Difficulty, Self::Error> {
        Ok(self.difficulty)
    }

    fn natural_regeneration(
        &mut self,
        _: Self::Level,
        _: &mut FoodData,
    ) -> Result<bool, Self::Error> {
        Ok(self.natural_regeneration)
    }

    fn is_hurt(&mut self, _: &mut FoodData) -> Result<bool, Self::Error> {
        self.health.is_hurt()
    }

    fn heal(&mut self, _: &mut FoodData, amount: f32) -> Result<(), Self::Error> {
        self.health.heal(amount)
    }

    fn health(&mut self, _: &mut FoodData) -> Result<f32, Self::Error> {
        Ok(self.health.health())
    }

    fn hurt_starvation(
        &mut self,
        _: Self::Level,
        food: &mut FoodData,
        amount: f32,
    ) -> Result<(), Self::Error> {
        if self.invulnerable || self.health.dead {
            return Ok(());
        }
        let id = self
            .damage_types
            .id("minecraft:starve")
            .ok_or("damage catalog has no minecraft:starve")?;
        let source = self
            .damage_types
            .source::<()>(id, None, None, None)
            .ok_or("damage catalog cannot construct minecraft:starve")?;
        let PlayerHealth {
            attributes,
            data,
            ids,
            hurt,
            dead,
            death_message,
            ..
        } = &mut *self.health;
        let mut env = StarvationDamage {
            source,
            dead,
            death_message,
            invulnerable: false,
            difficulty: self.difficulty,
            game_time: self.game_time,
            damage_protection: 0.0,
            resistance_amplifier: self.resistance_amplifier,
        };
        let mut combat = ServerPlayerCombat::new(attributes, data, food, *ids, &mut env)
            .map_err(|error| format!("initialize starvation combat: {error}"))?;
        combat
            .hurt(hurt, amount)
            .map(|_| ())
            .map_err(|error| format!("apply starvation damage: {error}"))?;
        Ok(())
    }
}

/// The starvation hit uses the same server-player hurt pipeline as other
/// vanilla damage. Equipment/effects/entities are absent from this runtime
/// slice, so their adapters report the empty-world values explicitly.
struct StarvationDamage<'a> {
    source: DamageSource<'a, ()>,
    dead: &'a mut bool,
    death_message: &'a mut Option<String>,
    invulnerable: bool,
    difficulty: Difficulty,
    game_time: i64,
    damage_protection: f32,
    resistance_amplifier: Option<i32>,
}

impl Observer for StarvationDamage<'_> {
    type Error = Infallible;
    fn updated(&mut self, _: &mut SyncedFloats, _: u8) -> Result<(), Self::Error> {
        Ok(())
    }
}
impl ArmorWorld for StarvationDamage<'_> {
    type Error = Infallible;
    type Weapon = ();
    type ServerLevel = ();
    fn weapon(&mut self) -> Result<Option<()>, Self::Error> {
        Ok(None)
    }
    fn server_level(&mut self) -> Result<Option<()>, Self::Error> {
        Ok(Some(()))
    }
    fn modify_armor_effectiveness(&mut self, _: (), _: (), value: f32) -> Result<f32, Self::Error> {
        Ok(value)
    }
}
impl ServerDamageEnvironment for StarvationDamage<'_> {
    type Attacker = ();
    fn invulnerable(&mut self) -> Result<bool, Infallible> {
        Ok(damage_immunity::server_player_immunity(self).unwrap_or(true))
    }
    fn bypasses(&mut self, kind: Bypass) -> Result<bool, Infallible> {
        Ok(self.source.bypasses(kind))
    }
    fn hurt_armor(&mut self, _: &mut EntityAttributes, _: f32) -> Result<(), Infallible> {
        Ok(())
    }
    fn has_resistance(&mut self) -> Result<bool, Infallible> {
        Ok(self.resistance_amplifier.is_some())
    }
    fn resistance_amplifier(&mut self) -> Result<i32, Infallible> {
        Ok(self.resistance_amplifier.unwrap_or(0))
    }
    fn award_resisted(&mut self, _: i32) -> Result<(), Infallible> {
        Ok(())
    }
    fn attacker(&mut self) -> Result<Option<()>, Infallible> {
        Ok(None)
    }
    fn award_dealt_resisted(&mut self, _: i32) -> Result<(), Infallible> {
        Ok(())
    }
    fn damage_protection(&mut self, _: ()) -> Result<f32, Infallible> {
        Ok(self.damage_protection)
    }
    fn award_self(&mut self, _: DamageStat, _: i32) -> Result<(), Infallible> {
        Ok(())
    }
    fn award_attacker(&mut self, _: (), _: DamageStat, _: i32) -> Result<(), Infallible> {
        Ok(())
    }
    fn source_food_exhaustion(&mut self) -> Result<f32, Infallible> {
        Ok(self.source.definition().exhaustion)
    }
    fn ability_invulnerable(&self) -> bool {
        self.invulnerable
    }
    fn level_is_client(&mut self) -> Result<bool, Infallible> {
        Ok(false)
    }
    fn record_damage(&mut self, _: f32) -> Result<(), Infallible> {
        Ok(())
    }
    fn damage_event(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}
impl CombatEnvironment for StarvationDamage<'_> {
    fn dead_flag(&self) -> bool {
        *self.dead
    }
}
impl ImmunityWorld for StarvationDamage<'_> {
    type Error = Infallible;
    fn removed(&self) -> bool {
        false
    }
    fn permanently_invulnerable(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn temporarily_invulnerable(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn tag(&mut self, tag: ImmunityTag) -> Result<bool, Self::Error> {
        Ok(self.source.immunity_tag(tag))
    }
    fn creative_source(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn fire_immune(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn fall_immune(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn enchantment_immunity(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn damage_rule(&mut self, rule: DamageRule) -> Result<bool, Self::Error> {
        Ok(match rule {
            DamageRule::Drowning | DamageRule::Fall | DamageRule::Fire | DamageRule::Freeze => true,
        })
    }
    fn changing_dimension(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn ender_pearl(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn client_loaded(&mut self) -> Result<bool, Self::Error> {
        Ok(true)
    }
}
impl HurtWorld for StarvationDamage<'_> {
    type Error = Infallible;
    type Source = DamageTypeId;
    type UseItem = ();
    type Blocking = ();
    type Sound = ();
    fn source(&self) -> DamageTypeId {
        self.source.type_id()
    }
    fn is_server_player(&self) -> bool {
        true
    }
    fn invulnerable(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(damage_immunity::server_player_immunity(self).unwrap_or(true))
    }
    fn dead_or_dying(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(*self.dead)
    }
    fn tag(&mut self, _: &mut HurtState<DamageTypeId>, tag: HurtTag) -> Result<bool, Self::Error> {
        Ok(self.source.hurt_tag(tag))
    }
    fn fire_resistance(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn sleeping(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn stop_sleeping(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn use_item(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn apply_blocking(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
    ) -> Result<f32, Self::Error> {
        Ok(0.0)
    }
    fn freeze_hurts_extra(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn helmet_empty(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(true)
    }
    fn hurt_helmet(&mut self, _: &mut HurtState<DamageTypeId>, _: f32) -> Result<(), Self::Error> {
        Ok(())
    }
    fn actually_hurt(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
    ) -> Result<(), Self::Error> {
        unreachable!("ServerPlayerCombat owns inner damage")
    }
    fn resolve_mob(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn resolve_player(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn blocking_component(&mut self, _: ()) -> Option<()> {
        None
    }
    fn on_blocked(&mut self, _: &mut HurtState<DamageTypeId>, _: ()) -> Result<(), Self::Error> {
        Ok(())
    }
    fn broadcast_damage(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn mark_hurt(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn knockback(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
        _: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn death_protection(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn death_sound(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn make_sound(&mut self, _: &mut HurtState<DamageTypeId>, _: ()) -> Result<(), Self::Error> {
        Ok(())
    }
    fn secondary_sound(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn die(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        *self.dead = true;
        *self.death_message = Some(format!(
            "death.attack.{}",
            self.source.definition().message_id
        ));
        Ok(())
    }
    fn hurt_sound(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn game_time(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<i64, Self::Error> {
        Ok(self.game_time)
    }
    fn effects_on_hurt(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn player_hurt_criterion(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
        _: f32,
        _: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn award_blocked(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: i32,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
    fn attacker_criterion(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: f32,
        _: f32,
        _: bool,
    ) -> Result<(), Self::Error> {
        Ok(())
    }
}
impl PlayerHurtWorld for StarvationDamage<'_> {
    fn ability_invulnerable(&self) -> bool {
        self.invulnerable
    }
    fn bypasses_invulnerability(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
    ) -> Result<bool, Self::Error> {
        Ok(self.source.in_tag("minecraft:bypasses_invulnerability"))
    }
    fn remove_shoulders(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<(), Self::Error> {
        Ok(())
    }
    fn scales_with_difficulty(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
    ) -> Result<bool, Self::Error> {
        Ok(!matches!(self.source.definition().scaling, Scaling::Never))
    }
    fn difficulty(&mut self, _: &mut HurtState<DamageTypeId>) -> Result<Difficulty, Self::Error> {
        Ok(self.difficulty)
    }
}
impl ServerPlayerHurtWorld for StarvationDamage<'_> {
    type Player = ();
    type Arrow = ();
    fn causing_entity(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
    ) -> Result<CausingEntity<(), ()>, Self::Error> {
        Ok(CausingEntity::Other)
    }
    fn arrow_player_owner(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: (),
    ) -> Result<Option<()>, Self::Error> {
        Ok(None)
    }
    fn can_harm_player(
        &mut self,
        _: &mut HurtState<DamageTypeId>,
        _: (),
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

pub(crate) fn tick_food(
    health: &mut PlayerHealth,
    damage_types: &horizon_world::damage_source::Catalog,
    food: &mut FoodData,
    difficulty: Difficulty,
    natural_regeneration: bool,
    invulnerable: bool,
    resistance_amplifier: Option<i32>,
    server_tick: u64,
) -> Result<(), String> {
    // ServerPlayer.tickRegeneration runs before the ordinary FoodData tick.
    if difficulty == Difficulty::Peaceful && natural_regeneration && server_tick.is_multiple_of(20)
    {
        if health.is_hurt()? {
            health.heal(1.0)?;
        }
        if food.saturation < 20.0 {
            food.saturation += 1.0;
        }
    }
    if server_tick.is_multiple_of(10) && food.needs_food() {
        food.food = food.food.wrapping_add(1);
    }

    let mut world = FoodTick {
        health,
        damage_types,
        difficulty,
        natural_regeneration,
        invulnerable,
        resistance_amplifier,
        game_time: server_tick as i64,
    };
    food.tick(&mut world)
}

pub(crate) fn hurt(
    health: &mut PlayerHealth,
    damage_types: &horizon_world::damage_source::Catalog,
    damage_name: &str,
    food: &mut FoodData,
    difficulty: Difficulty,
    invulnerable: bool,
    game_time: u64,
    damage_protection: f32,
    resistance_amplifier: Option<i32>,
    amount: f32,
) -> Result<(), String> {
    if invulnerable || health.dead || amount <= 0.0 || !amount.is_finite() {
        return Ok(());
    }
    let id = damage_types
        .id(damage_name)
        .ok_or_else(|| format!("damage catalog has no {damage_name}"))?;
    let source = damage_types
        .source::<()>(id, None, None, None)
        .ok_or_else(|| format!("damage catalog cannot construct {damage_name}"))?;
    let PlayerHealth {
        attributes,
        data,
        ids,
        hurt,
        dead,
        death_message,
        ..
    } = health;
    let mut env = StarvationDamage {
        source,
        dead,
        death_message,
        invulnerable: false,
        difficulty,
        game_time: game_time as i64,
        damage_protection,
        resistance_amplifier,
    };
    let mut combat = ServerPlayerCombat::new(attributes, data, food, *ids, &mut env)
        .map_err(|error| format!("initialize {damage_name} combat: {error}"))?;
    combat
        .hurt(hurt, amount)
        .map(|_| ())
        .map_err(|error| format!("apply {damage_name} damage: {error}"))
}

struct MovementFood<'a> {
    food: &'a mut FoodData,
    grounded: bool,
    swimming: bool,
    sprinting: bool,
    crouching: bool,
    in_water: bool,
    eyes_in_water: bool,
    climbable: bool,
}

impl MovementStatisticsWorld for MovementFood<'_> {
    type Error = Infallible;

    fn passenger(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn swimming(&mut self) -> Result<bool, Self::Error> {
        Ok(self.swimming)
    }
    fn eyes_in_water(&mut self) -> Result<bool, Self::Error> {
        Ok(self.eyes_in_water)
    }
    fn in_water(&mut self) -> Result<bool, Self::Error> {
        Ok(self.in_water)
    }
    fn on_climbable(&mut self) -> Result<bool, Self::Error> {
        Ok(self.climbable)
    }
    fn on_ground(&mut self) -> Result<bool, Self::Error> {
        Ok(self.grounded)
    }
    fn sprinting(&mut self) -> Result<bool, Self::Error> {
        Ok(self.sprinting)
    }
    fn crouching(&mut self) -> Result<bool, Self::Error> {
        Ok(self.crouching)
    }
    fn fall_flying(&mut self) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn award(&mut self, _: MovementStat, _: i32) -> Result<(), Self::Error> {
        Ok(())
    }
    fn exhaust(&mut self, amount: f32) -> Result<(), Self::Error> {
        self.food.add_exhaustion(amount);
        Ok(())
    }
}

pub(crate) fn accepted_movement(
    food: &mut FoodData,
    resources: &crate::resources::ServerResources,
    level: &impl horizon_world::level::LevelAccess,
    from: [f64; 3],
    to: [f64; 3],
    grounded: bool,
    swimming: bool,
    in_water: bool,
    eyes_in_water: bool,
    sprinting: bool,
    crouching: bool,
    invulnerable: bool,
) -> bool {
    if invulnerable {
        return false;
    }
    let climbable = player_on_climbable(resources, level, to);
    let mut world = MovementFood {
        food,
        grounded,
        swimming,
        sprinting,
        crouching,
        in_water,
        eyes_in_water,
        climbable,
    };
    let delta = Vec3::new(to[0] - from[0], to[1] - from[1], to[2] - from[2]);
    match movement_statistics::check(&mut world, delta) {
        Ok(()) => {}
        Err(never) => match never {},
    }
    in_water
}

/// Apply the shared vanilla `Entity.updateSwimming` state transition using
/// the accepted server position and the previous eye-in-water sample.
pub(crate) fn update_swimming(
    resources: &crate::resources::ServerResources,
    level: &impl horizon_world::level::LevelAccess,
    position: [f64; 3],
    crouching: bool,
    eye_height: f64,
    sprinting: bool,
    swimming: bool,
    was_eye_in_water: bool,
) -> (bool, bool, bool) {
    let (in_water, eyes_in_water) =
        player_water_contact(resources, level, position, crouching, eye_height);
    let under_water = was_eye_in_water && in_water;
    let block_position = BlockPos::new(
        position[0].floor() as i32,
        position[1].floor() as i32,
        position[2].floor() as i32,
    );
    let water_at_position = if level.is_loaded(block_position) {
        resources
            .behaviours
            .fluid(level.block_state(block_position))
            .kind()
            .mask()
            & resources.behaviours.fluid_tags.water
            != 0
    } else {
        false
    };
    let swimming = if swimming {
        sprinting && in_water
    } else {
        sprinting && under_water && water_at_position
    };
    (swimming, in_water, eyes_in_water)
}

pub(crate) fn player_on_climbable(
    resources: &crate::resources::ServerResources,
    level: &impl horizon_world::level::LevelAccess,
    position: [f64; 3],
) -> bool {
    use horizon_world::level::classes::Class;

    let pos = BlockPos::new(
        position[0].floor() as i32,
        position[1].floor() as i32,
        position[2].floor() as i32,
    );
    if !level.is_loaded(pos) {
        return false;
    }
    let state = level.block_state(pos);
    let block = resources.behaviours.block(state);
    if resources
        .behaviours
        .tag("minecraft:climbable")
        .is_some_and(|tag| tag.contains(block))
    {
        return true;
    }

    let trapdoor_data = resources.behaviours.data(state);
    if !trapdoor_data.is(Class::TrapDoor)
        || resources
            .registry
            .state(state)
            .and_then(|state| state.properties.get("open").map(String::as_str))
            != Some("true")
    {
        return false;
    }
    let Some(trapdoor_facing) = resources
        .registry
        .state(state)
        .and_then(|state| state.properties.get("facing"))
    else {
        return false;
    };
    let below = BlockPos::new(pos.x, pos.y.wrapping_sub(1), pos.z);
    if !level.is_loaded(below) {
        return false;
    }
    let ladder = level.block_state(below);
    resources.behaviours.data(ladder).is(Class::Ladder)
        && resources
            .registry
            .state(ladder)
            .and_then(|state| state.properties.get("facing"))
            == Some(trapdoor_facing)
}

fn player_water_contact(
    resources: &crate::resources::ServerResources,
    level: &impl horizon_world::level::LevelAccess,
    position: [f64; 3],
    crouching: bool,
    eye_height: f64,
) -> (bool, bool) {
    let width = 0.6_f64;
    let height = if crouching { 1.5 } else { 1.8 };
    let min_x = position[0] - width / 2.0 + 0.001;
    let max_x = position[0] + width / 2.0 - 0.001;
    let min_z = position[2] - width / 2.0 + 0.001;
    let max_z = position[2] + width / 2.0 - 0.001;
    let min_y = position[1] + 0.001;
    let max_y = position[1] + height - 0.001;
    let eye_y = position[1] + eye_height;
    let water_tag = resources.behaviours.fluid_tags.water;
    let mut in_water = false;
    let mut eyes_in_water = false;

    for y in (min_y.floor() as i32)..=(max_y.floor() as i32) {
        for z in (min_z.floor() as i32)..=(max_z.floor() as i32) {
            for x in (min_x.floor() as i32)..=(max_x.floor() as i32) {
                let pos = BlockPos::new(x, y, z);
                if !level.is_loaded(pos) {
                    continue;
                }
                let state = level.block_state(pos);
                let fluid = resources.behaviours.fluid(state);
                if fluid.kind().mask() & water_tag == 0 {
                    continue;
                }
                let above = level.block_state(BlockPos::new(x, y.wrapping_add(1), z));
                let above_fluid = resources.behaviours.fluid(above);
                let surface = if fluid.kind().same_family(above_fluid.kind()) {
                    1.0
                } else {
                    f64::from(fluid.own_height())
                };
                let surface_y = f64::from(y) + surface;
                in_water |= surface_y > min_y && f64::from(y) < max_y;
                eyes_in_water |= eye_y >= f64::from(y) && eye_y < surface_y;
            }
        }
    }
    (in_water, eyes_in_water)
}

pub(crate) struct PlayerEnvironmentalContact {
    pub(crate) touching_water: bool,
    pub(crate) eyes_in_drowning_water: bool,
    pub(crate) touching_lava: bool,
    pub(crate) fire_damage: f32,
    pub(crate) cactus: bool,
    pub(crate) campfire_damage: f32,
    pub(crate) magma_block_below: bool,
    pub(crate) sweet_berry_bush: bool,
    pub(crate) lava_cauldron: bool,
    pub(crate) extinguishes_fire: bool,
    pub(crate) in_powder_snow: bool,
}

pub(crate) fn player_environmental_contact(
    resources: &crate::resources::ServerResources,
    level: &impl horizon_world::level::LevelAccess,
    position: [f64; 3],
    crouching: bool,
    eye_height: f64,
    on_ground: bool,
    moved_horizontally: bool,
) -> PlayerEnvironmentalContact {
    let (touching_water, eyes_in_water) =
        player_water_contact(resources, level, position, crouching, eye_height);
    let eye_block = BlockPos::new(
        position[0].floor() as i32,
        (position[1] + eye_height).floor() as i32,
        position[2].floor() as i32,
    );
    let bubble_column = level.is_loaded(eye_block)
        && resources
            .registry
            .state(level.block_state(eye_block))
            .is_some_and(|state| state.name == "minecraft:bubble_column");
    let width = 0.6_f64;
    let height = if crouching { 1.5 } else { 1.8 };
    let min_x = position[0] - width / 2.0 + 0.001;
    let max_x = position[0] + width / 2.0 - 0.001;
    let min_z = position[2] - width / 2.0 + 0.001;
    let max_z = position[2] + width / 2.0 - 0.001;
    let min_y = position[1] + 0.001;
    let max_y = position[1] + height - 0.001;
    let lava_tag = resources.behaviours.fluid_tags.lava;
    let mut touching_lava = false;
    let mut fire_damage = 0.0_f32;
    let mut cactus = false;
    let mut campfire_damage = 0.0_f32;
    let mut sweet_berry_bush = false;
    let mut lava_cauldron = false;
    let mut extinguishes_fire = false;
    let mut in_powder_snow = false;

    for y in min_y.floor() as i32..=max_y.floor() as i32 {
        for z in min_z.floor() as i32..=max_z.floor() as i32 {
            for x in min_x.floor() as i32..=max_x.floor() as i32 {
                let pos = BlockPos::new(x, y, z);
                if !level.is_loaded(pos) {
                    continue;
                }
                let state = level.block_state(pos);
                let name = resources
                    .registry
                    .state(state)
                    .map(|state| state.name.as_str())
                    .unwrap_or("");
                fire_damage = fire_damage.max(match name {
                    "minecraft:fire" => 1.0,
                    "minecraft:soul_fire" => 2.0,
                    _ => 0.0,
                });
                cactus |= name == "minecraft:cactus";
                if name == "minecraft:campfire" || name == "minecraft:soul_campfire" {
                    let lit = resources
                        .registry
                        .state(state)
                        .and_then(|state| state.properties.get("lit"))
                        .is_some_and(|value| value == "true");
                    if lit {
                        campfire_damage = campfire_damage.max(if name == "minecraft:campfire" {
                            1.0
                        } else {
                            2.0
                        });
                    }
                }
                if name == "minecraft:sweet_berry_bush" && moved_horizontally {
                    sweet_berry_bush |= resources
                        .registry
                        .state(state)
                        .and_then(|state| state.properties.get("age"))
                        .and_then(|age| age.parse::<u8>().ok())
                        .is_some_and(|age| age > 0);
                }
                lava_cauldron |= name == "minecraft:lava_cauldron";
                extinguishes_fire |= matches!(
                    name,
                    "minecraft:water_cauldron" | "minecraft:powder_snow_cauldron"
                );
                in_powder_snow |= name == "minecraft:powder_snow";

                let fluid = resources.behaviours.fluid(state);
                if fluid.kind().mask() & lava_tag == 0 {
                    continue;
                }
                let above = level.block_state(BlockPos::new(x, y.wrapping_add(1), z));
                let above_fluid = resources.behaviours.fluid(above);
                let surface = if fluid.kind().same_family(above_fluid.kind()) {
                    1.0
                } else {
                    f64::from(fluid.own_height())
                };
                let surface_y = f64::from(y) + surface;
                touching_lava |= surface_y > min_y && f64::from(y) < max_y;
            }
        }
    }

    let magma_block_below = if on_ground && !crouching {
        let feet = BlockPos::new(
            position[0].floor() as i32,
            (position[1] - 0.2).floor() as i32,
            position[2].floor() as i32,
        );
        level.is_loaded(feet)
            && resources
                .registry
                .state(level.block_state(feet))
                .is_some_and(|state| state.name == "minecraft:magma_block")
    } else {
        false
    };

    PlayerEnvironmentalContact {
        touching_water,
        eyes_in_drowning_water: eyes_in_water && !bubble_column,
        touching_lava,
        fire_damage,
        cactus,
        campfire_damage,
        magma_block_below,
        sweet_berry_bush,
        lava_cauldron,
        extinguishes_fire,
        in_powder_snow,
    }
}

#[cfg(test)]
mod tests {
    use super::PlayerHealth;
    use horizon_world::{attributes::entity::Catalog, player_health::PlayerFloatIds};
    use serde_json::json;
    use std::sync::Arc;

    fn bits(value: f64) -> String {
        format!("{:016x}", value.to_bits())
    }

    fn catalog(max_health: f64) -> Arc<Catalog> {
        let attributes = ["minecraft:max_health", "minecraft:max_absorption"]
            .into_iter()
            .map(|id| {
                let default = if id == "minecraft:max_health" {
                    max_health
                } else {
                    0.0
                };
                json!({
                    "id": id,
                    "default": bits(default),
                    "syncable": true,
                    "min": bits(0.0),
                    "max": bits(1024.0)
                })
            })
            .collect::<Vec<_>>();
        let entity_attributes = json!({
            "minecraft:max_health": bits(max_health),
            "minecraft:max_absorption": bits(0.0)
        });
        Arc::new(
            Catalog::from_json(&json!({
                "data_version": horizon_world::DATA_VERSION,
                "attributes": attributes,
                "entities": { "minecraft:player": entity_attributes }
            }))
            .unwrap(),
        )
    }

    #[test]
    fn player_health_clamps_and_heals_through_registered_attributes() {
        let ids = PlayerFloatIds {
            health: 9,
            absorption: 17,
        };
        let mut player = PlayerHealth::new(catalog(40.0), ids, 60.0).unwrap();
        assert_eq!(player.health(), 40.0);

        player.set_health(38.0).unwrap();
        player.heal(10.0).unwrap();
        assert_eq!(player.health(), 40.0);
    }

    #[test]
    fn fall_damage_uses_distance_and_callback_multiplier() {
        let mut player = PlayerHealth::new(
            catalog(20.0),
            PlayerFloatIds {
                health: 9,
                absorption: 17,
            },
            20.0,
        )
        .unwrap();
        assert_eq!(player.fall_damage(9.0, 0.2), 1.0);
        assert_eq!(player.fall_damage(2.0 + 2.5, 2.0), 3.0);
        assert_eq!(player.fall_damage(9.0, 0.0), 0.0);
    }
}
