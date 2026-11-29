## BorizonV26.3 — Roadmap de migração server-only

---

## O que foi feito nesta sessão

### Corte 1 — Sincronização de jogadores entre sessões ✅ commit `1b401eac65`

Dois jogadores agora se vêem no mesmo servidor.

- Adicionado `PlayerBroadcast` store em `PreparedPlayWorld`: `Mutex<HashMap<i32, BroadcastedPlayer>>` com posição, rotação, uuid, nome e game_mode de cada sessão.
- Ao entrar no PLAY: publica estado no store com uuid e nome reais.
- Por tick: `publish_player_state` atualiza posição/rotação; `sync_other_players` envia `MoveEntityPosRot`/`RotateHead` para jogadores já conhecidos e `AddEntity`+`PlayerInfoUpdate` para novos.
- Ao sair: `finish_player_session` remove do store; `sync_other_players` envia `RemoveEntities`+`PlayerInfoRemove`.

### Corte 2 — Shutdown gracioso via console ✅ commit `08e8265cb1`

- `listen_inner` agora usa `TcpListener` não-bloqueante + `AtomicBool` estático.
- Thread `borizon-console` lê stdin; digitar `stop` seta a flag.
- O loop de accept verifica a flag a cada 50 ms e retorna normalmente quando ativa.
- Ao retornar, `WorldTickLoop` é dropped → save final de chunks e world data é executado antes do processo sair.

### Corte 3 — Spawn point individual (parcialmente feito) ⚠️ commit `5972ba1a82`

**O que foi feito:**
- `SavedPlayer` agora tem `spawn_point: Option<([i32; 3], String)>`.
- `player_data::load` lê `SpawnX/Y/Z/SpawnDimension` do NBT vanilla via `read_spawn_point()`.
- `player_data::save` escreve ou limpa esses campos no NBT.
- `PlayerSession` carrega o `spawn_point` do `SavedPlayer` no login.

**O que FALTA para fechar o Corte 3:**
1. `respawn_player` em `play.rs` ainda usa `world.spawn` fixo — precisa verificar `player.spawn_point`, se for `minecraft:overworld` usá-lo como ponto de respawn, senão cair no spawn global.
2. Nenhum handler define `player.spawn_point` quando o jogador dorme numa cama — precisa tratar `USE_BED` / `SleepInBed` no loop de pacotes.
3. Sem validação do bloco de cama no respawn — vanilla verifica se a cama ainda existe antes de usá-la; se não existe, limpa o spawn point e usa o spawn global.

**Como continuar o Corte 3 — ponto exato:**

Em `play.rs`, função `respawn_player` (~linha 4906), substituir:

```rust
let spawn = world.spawn;
```

Por:

```rust
let spawn = if let Some(([sx, sy, sz], ref dim)) = player.spawn_point {
    if dim == "minecraft:overworld" {
        [f64::from(sx) + 0.5, f64::from(sy), f64::from(sz) + 0.5]
    } else {
        world.spawn
    }
} else {
    world.spawn
};
```

Depois em `process_play_packet`, adicionar handler para `play::Serverbound::SleepInBed` (ou o pacote equivalente no protocolo 26.3) que seta `player.spawn_point = Some(([x, y, z], "minecraft:overworld".into()))` e envia `SetDefaultSpawnPosition` ao cliente.

---

## Estado atual — 2026-11-29

Commits desta sessão:
- `1b401eac65` — sync de jogadores
- `08e8265cb1` — shutdown gracioso
- `5972ba1a82` — persistência de spawn point (parcial)

### Checklist por sistema

| Sistema | Estado |
|---|---|
| Protocolo LOGIN/CONFIGURATION/PLAY | ✅ |
| Autenticação online Mojang | ✅ |
| Geração de chunks (Overworld) | ✅ |
| Colisão server-side | ✅ |
| Mineração survival | ✅ |
| Inventário básico | ✅ |
| Item entities | ✅ |
| Colocação de blocos | ✅ |
| Saúde e fome | ✅ |
| Morte e respawn global | ✅ |
| Shutdown gracioso (`stop` no console) | ✅ |
| Sincronização de posição entre jogadores | ✅ |
| Persistência de playerdata | ✅ |
| Ticks de mundo (bloco/fluido/random) | ✅ |
| Borda de mundo | ✅ |
| Tickets e streaming de chunks | ✅ |
| Publicação de block updates | ✅ |
| Persistência de spawn point (NBT) | ✅ |
| Respawn no spawn point individual | 🔶 estrutura pronta, falta ligar no respawn e handler de cama |
| Orbes de XP | ❌ |
| Exaustão de movimento completa (água/escala/planagem) | 🔶 só terra seca |
| Uso de itens (comida/arco/escudo) | ❌ |
| Crafting (2×2 e mesa) | ❌ |
| Durabilidade de ferramentas | ❌ |
| Menus (baú/fornalha/etc.) | ❌ |
| Block entities com tick (fornalha/spawner) | 🔶 só pistões |
| Combate PvP/PvE | ❌ |
| Mobs | ❌ |
| Dimensões Nether e End | ❌ |
| Persistência de item/mob entities | ❌ |

Cobertura estimada: **~24%**

---

## Próximos cortes — ordem sugerida

### Corte 3b — Fechar respawn individual (continuar de onde parou)

**Arquivo:** `crates/horizon-engine/src/play.rs`

1. Em `respawn_player` (~linha 4906): substituir `let spawn = world.spawn` pelo bloco com `player.spawn_point` descrito acima.
2. No `process_play_packet`: tratar o pacote de dormir em cama (verificar nome exato no protocolo 26.3 com `Select-String` em `horizon-protocol/src/packets/play.rs -Pattern "Bed|Sleep"`). Setar `player.spawn_point` e enviar `SetDefaultSpawnPosition`.
3. Validar cama no respawn: consultar `world.runtime` para verificar se o bloco em `spawn_point` ainda é uma cama antes de usar. Se não for, limpar `player.spawn_point`.

---

### Corte 4 — Orbes de XP

**Arquivos novos:** `crates/horizon-engine/src/xp_orb.rs`  
**Referência:** `horizon-world/src/level/` — campo `xp` nas loot tables

1. Criar `XpOrbStore` análogo ao `ItemEntityStore`: spawn, gravity, raio de pickup, merge de orbes próximas (vanilla faz merge em raio 0.5).
2. `spawn_block_loot` em `play.rs` já tem acesso ao contexto de loot — adicionar spawn de orbes quando `drop.xp > 0`.
3. Pickup por proximidade: acumular `experience_progress/level/total` no player, enviar `SetExperience`.
4. Replicar orbes para outros jogadores via o mesmo padrão do `sync_item_entities`.

---

### Corte 5 — Exaustão de movimento completa

**Arquivo:** `crates/horizon-engine/src/survival.rs`, struct `MovementFood`

Os métodos `swimming`, `eyes_in_water`, `in_water`, `on_climbable`, `fall_flying` retornam `false` fixo. Precisam consultar o estado de fluido e bloco da posição do player no `ResidentLevel`. A assinatura de `accepted_movement` precisa receber uma referência ao nível ou os estados já resolvidos.

Referência: `horizon-world/src/movement_statistics.rs` — todos os ramos de exaustão.

---

### Corte 6 — Uso de itens: comida

**Arquivo:** `crates/horizon-engine/src/play.rs`, `PlayerSession`

1. Adicionar estado `use_item: Option<(u64, Stack, i32)>` — tick de início, stack, mão.
2. `StartUseItem` (serverbound): verificar componente `minecraft:food` no stack, iniciar estado, enviar metadata `USE_ITEM_TICKS_REMAINING`.
3. `RELEASE_USE_ITEM` já é aceito — completar: se tempo >= 32 ticks, aplicar `consumable` do componente food.
4. Referência: `horizon-world/src/item_use_lifecycle.rs`, `consumable.rs`, `consume_effect.rs`.

---

### Corte 7 — Crafting (2×2 e mesa)

**Arquivos:** novo `crates/horizon-engine/src/crafting.rs`  
**Referência:** `horizon-world/src/recipe_result_tests.rs` já tem estrutura

1. Carregar receitas do bundle de recursos (`recipes/`): shaped, shapeless.
2. Resolver grid 2×2 do inventário (slots 1–4): resultado no slot 0.
3. Tratar `CraftRecipe`/`PlaceRecipe`: resolver, colocar resultado, enviar snapshot.
4. Tratar `ContainerClose`: devolver grade ao inventário.

---

### Corte 8 — Durabilidade de ferramentas

**Arquivo:** `crates/horizon-engine/src/play.rs`, `destroy_player_block`

`horizon-world/src/component_durability.rs` e `item_durability.rs` já existem. Conectar ao ciclo de mineração: decrementar `damage` no componente `minecraft:damage` ao quebrar bloco, respeitar `minecraft:unbreakable`, quebrar ferramenta quando `damage >= max_damage`.

---

### Corte 9 — Menus: baú

**Arquivo:** `crates/horizon-engine/src/play.rs`, `process_play_packet`

1. `UseItemOn` em bloco de baú: abrir `SimpleContainer` (já existe em `horizon-world/src/simple_container.rs`), enviar `OpenScreen` + `ContainerSetContent`.
2. `ContainerClick` com `container != 0`: rotear para o container aberto.
3. `ContainerClose`: salvar de volta no NBT da block entity, fechar.

---

### Corte 10 — Combate PvP básico

**Arquivo:** `crates/horizon-engine/src/play.rs`

Pacote `Interact` (serverbound, action=attack): já aceito mas descartado. Implementar:
1. Validar alcance (4.5 survival / 5.0 creative + buffer).
2. Consultar `ServerPlayerCombat` para dano de mão vazia.
3. Enviar dano ao alvo via `PlayerBroadcast` (canal de eventos ainda inexistente — precisará de um `EventBroadcast` separado ou extensão do broadcast existente).
4. Alvo recebe `EntityEvent` (animação de dano), perde vida.

---

### Corte 11 — Block entities com tick: fornalha

**Arquivo:** `crates/horizon-world/src/level/mod.rs`, `Behaviours::tick_block_entities`

Atualmente só avança pistões. Estender para fornalha: ler NBT da block entity, aplicar progresso de smelting, gravar de volta, publicar `BlockUpdate` quando output muda.

---

### Corte 12 — Dimensões Nether e End

Dependem de portais, teleporte entre dimensões e ticking estarem estáveis.

`LocalWorldRuntime` já registra três dimensões mas só o Overworld tem gerador. Adicionar geradores de Nether e End. Implementar `PortalTravel` (já existe em `horizon-world/src/level/portal_travel.rs`) para enviar `Respawn` com a nova dimensão e reenviar chunks.

---

### Corte 13 — Mobs básicos

Dependem dos cortes 10 (combate) e 11 (ticking) estarem completos. Tipos mínimos: Creeper, Zombie, Skeleton, Cow, Sheep. Criar `MobStore` análogo ao `ItemEntityStore`.

---

### Corte 14 — Lifecycle completo de save/shutdown

- Chunks fora de tickets descarregados da memória (não apenas parkados).
- Item entities e mob entities persistidos no NBT do chunk.
- Flush completo de todas as regiões Anvil abertas no shutdown.

---

## Notas para retomar

- O projeto compila limpo em `cargo check --locked -p horizon-engine`.
- Rust 1.100.1 stable instalado em `%USERPROFILE%\.cargo\bin`.
- MSVC Build Tools em `C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64`.
- Repositório clonado em `C:\dev\BorizonServer-BorizonV26.3` (branch `BorizonV26.3`) e `C:\dev\BorizonServer-main` (referência, somente leitura).
- Para buildar: adicionar os dois caminhos acima ao PATH antes de rodar `cargo`.
- Não commitar para o remoto sem autorização do usuário — só commits locais nesta sessão.
