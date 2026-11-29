## BorizonV26.3 — Roadmap de migração server-only

---

## Histórico de commits desta branch (após checkpoint b58fd1c313)

| Commit | O que entregou |
|---|---|
| `1b401eac65` | Sincronização de jogadores: `PlayerBroadcast`, `AddEntity`, `MoveEntityPosRot`, `RemoveEntities` |
| `08e8265cb1` | Shutdown gracioso: `stop` no console para o servidor, save final garantido |
| `5972ba1a82` | Persistência de spawn point individual no playerdata (NBT SpawnX/Y/Z) |
| `7afb16e065` | Corte 3b: spawn point usado no respawn + handler de cama via `PlayerEffect::Sleep` |
| próximo | xp_orb.rs criado (store, spawn com merge, tick, collect_near) — falta ligar no play.rs |

---

## Estado atual — 2026-11-29

### Checklist por sistema

| Sistema | Estado |
|---|---|
| Protocolo LOGIN/CONFIGURATION/PLAY | ✅ |
| Autenticação online Mojang | ✅ |
| Geração de chunks (Overworld) | ✅ |
| Colisão server-side | ✅ |
| Mineração survival | ✅ |
| Inventário básico | ✅ |
| Item entities (spawn, gravidade, pickup) | ✅ |
| Colocação de blocos | ✅ |
| Saúde e fome | ✅ |
| Morte e respawn global | ✅ |
| Shutdown gracioso (`stop` no console) | ✅ |
| Sincronização de posição entre jogadores | ✅ |
| Persistência de playerdata completa | ✅ |
| Ticks de mundo (bloco/fluido/random/pistões) | ✅ |
| Borda de mundo | ✅ |
| Tickets e streaming de chunks | ✅ |
| Publicação de block updates para todos | ✅ |
| Spawn point individual (cama) — persistência + respawn + handler | ✅ |
| XpOrbStore criado (spawn/merge/tick/collect) | 🔶 módulo pronto, não ligado ao play.rs |
| Orbes de XP replicados para clientes | ❌ |
| Exaustão de movimento (água/escada/planagem) | 🔶 só terra seca |
| Uso de itens (comida/arco/escudo) | ❌ |
| Crafting (2×2 e mesa) | ❌ |
| Durabilidade de ferramentas | ❌ |
| Menus (baú/fornalha/etc.) | ❌ |
| Block entities com tick (fornalha/spawner) | 🔶 só pistões |
| Combate PvP/PvE | ❌ |
| Mobs | ❌ |
| Dimensões Nether e End | ❌ |
| Persistência de item/mob entities no chunk | ❌ |

Cobertura estimada: **~26%**

---

## Próximos cortes — ordem e detalhes

### Corte 4 — Ligar XpOrbStore no play.rs ← PRÓXIMO

O módulo `xp_orb.rs` já existe e compila. O que falta:

**4a — Adicionar store ao mundo e ao tick:**
- Em `PreparedPlayWorld`: adicionar campo `xp_orbs: XpOrbStore` (igual ao `item_entities`).
- Em `tick_shared_world`: chamar `world.xp_orbs.tick(|orb, wanted| ...)` usando `resolve_item_move` para colisão (mesma assinatura do item_entity).

**4b — Spawnar orbes ao quebrar bloco:**
- Em `spawn_block_loot` (`play.rs`): verificar se a loot table retornou XP (`drop.xp > 0`) e chamar `world.xp_orbs.spawn(drop.xp, position)`.
- Referência: `horizon-world/src/loot.rs` — ver se `LootStack` já tem campo `xp`.

**4c — Replicar para clientes:**
- Criar `sync_xp_orbs` análogo a `sync_item_entities`:
  - Novo → `AddEntity` (kind = `minecraft:experience_orb`) + `SetEntityData` com valor do orbe.
  - Moveu → `EntityPositionSync`.
  - Sumiu → `RemoveEntities`.
- Adicionar `known_xp_orbs: HashMap<i32, XpOrb>` em `PlayerSession`.

**4d — Pickup:**
- Em `sync_xp_orbs` ou numa função separada: chamar `world.xp_orbs.collect_near(player.position)`, acumular XP no player, enviar `SetExperience`.
- Referência: `horizon-world/src/level/` — `xp_orb` ou similar para a fórmula de nível.

---

### Corte 5 — Exaustão de movimento completa

**Arquivo:** `crates/horizon-engine/src/survival.rs`, struct `MovementFood`

Os métodos `swimming`, `eyes_in_water`, `in_water`, `on_climbable`, `fall_flying` retornam `false` fixo. Para ligar:
- `accepted_movement` precisa receber uma referência ao `ResidentLevel` e `ServerResources`.
- Consultar o bloco/fluido na posição do player para determinar estado de natação/escalada.
- Referência: `horizon-world/src/movement_statistics.rs`.

---

### Corte 6 — Uso de itens: comida

**Arquivo:** `crates/horizon-engine/src/play.rs`, `PlayerSession`

1. Adicionar `use_item_state: Option<(u64, Stack, i32)>` — (tick_inicio, stack, mão).
2. Tratar `play::Serverbound::UseItem` com componente `minecraft:food`: iniciar estado, enviar `SetEntityData` com `USE_ITEM_TICKS_REMAINING`.
3. `RELEASE_USE_ITEM` já é aceito — completar: se `server_tick - tick_inicio >= 32`, aplicar `consumable`.
4. Referência: `horizon-world/src/item_use_lifecycle.rs`, `consumable.rs`, `consume_effect.rs`, `food_properties.rs`.

---

### Corte 7 — Crafting (2×2 e mesa)

**Arquivo novo:** `crates/horizon-engine/src/crafting.rs`

1. Carregar receitas do bundle (`recipes/`): shaped e shapeless via `horizon-world`.
2. Slots 1–4 do inventário = grade 2×2; slot 0 = resultado.
3. Tratar `CraftRecipe` / `PlaceRecipe`: resolver grid, colocar no slot 0, enviar `ContainerSetContent`.
4. `ContainerClose` com grade não vazia: devolver itens ao inventário.
5. Referência: `horizon-world/src/recipe_result_tests.rs`, `horizon-world/src/loot.rs`.

---

### Corte 8 — Durabilidade de ferramentas

**Arquivo:** `crates/horizon-engine/src/play.rs`, `destroy_player_block`

- `horizon-world/src/component_durability.rs` e `item_durability.rs` já existem.
- Em `destroy_player_block`: após quebrar, decrementar `damage` no componente do stack selecionado, respeitar `minecraft:unbreakable`, remover ferramenta quando `damage >= max_damage`.
- Enviar `ContainerSetContent` atualizado após mudança de durabilidade.

---

### Corte 9 — Menus: baú

**Arquivo:** `crates/horizon-engine/src/play.rs`, `process_use_item_on`

- `horizon-world/src/simple_container.rs` já existe.
- Detectar `PlayerEffect::OpenMenu` em `use_without_item` para blocos de baú.
- Enviar `OpenScreen` (id=2) + `ContainerSetContent` com itens da block entity.
- Rotear `ContainerClick` com `container != 0` para o container aberto.
- `ContainerClose`: salvar de volta no NBT, fechar.

---

### Corte 10 — Combate PvP básico

**Arquivo:** `crates/horizon-engine/src/play.rs`, `process_play_packet`

- Pacote `Interact` (action=attack) já é descartado — implementar:
  1. Validar alcance (4.5 survival / 5.0 creative).
  2. Aplicar dano via `ServerPlayerCombat` (já existe em `survival.rs`).
  3. Broadcast do dano para o alvo via canal de eventos entre sessões (ainda inexistente — estender `PlayerBroadcast` ou criar `EventBroadcast`).
  4. Alvo recebe `EntityEvent` (animação de dano) e `SetHealth` atualizado.

---

### Corte 11 — Block entities com tick: fornalha

**Arquivo:** `crates/horizon-world/src/level/mod.rs`, `Behaviours::tick_block_entities`

- Atualmente só avança pistões.
- Estender para fornalha: ler NBT, aplicar smelting progress, gravar de volta.
- Publicar `BlockUpdate` quando output muda.

---

### Corte 12 — Dimensões Nether e End

- `LocalWorldRuntime` já registra 3 dimensões mas só o Overworld tem gerador.
- Adicionar geradores de Nether e End.
- `horizon-world/src/level/portal_travel.rs` já existe — ligar ao `UseItemOn` em portal.
- Enviar `Respawn` com nova dimensão + reenviar chunks ao atravessar portal.

---

### Corte 13 — Mobs básicos

Depende dos Cortes 10 (combate) e 11 (ticking) estarem completos.
- Criar `MobStore` análogo ao `ItemEntityStore`.
- Tipos mínimos: Zombie, Skeleton, Creeper, Cow, Sheep.
- Pathfinding simples, tick de AI, despawn por distância.

---

### Corte 14 — Lifecycle completo de save/shutdown

- Chunks fora de tickets descarregados completamente da memória.
- Item entities e mob entities persistidos no NBT do chunk.
- Flush completo de todas as regiões Anvil abertas no shutdown.

---

## Notas de ambiente para retomar

- Rust 1.100.1 stable: `%USERPROFILE%\.cargo\bin`
- MSVC: `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64`
- SDK: `C:\Program Files (x86)\Windows Kits\10\bin\<versao>\x64`
- Repos: `C:\dev\BorizonServer-BorizonV26.3` (trabalho) e `C:\dev\BorizonServer-main` (referência, só leitura)
- PR aberto: https://github.com/RochaProjects/BorizonServer/pull/3 (fork: anonimo8080)
- Para buildar, adicionar os 3 caminhos acima ao PATH antes de `cargo check`
- Push vai para o fork: `git push fork BorizonV26.3`
