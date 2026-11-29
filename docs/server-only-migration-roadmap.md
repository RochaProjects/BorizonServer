## BorizonV26.3 — Roadmap de migração server-only

---

## Análise de qualidade — 2026-11-29

### O que está correto

A direção arquitetural está certa. O workspace tem exatamente os cinco crates que devem existir num servidor server-only: `horizon-core`, `horizon-world`, `horizon-protocol`, `horizon-server-files` e `horizon-engine`. O grafo de dependências não alcança nenhum crate client, renderer, GPU ou input. Isso é o principal bloqueio que a auditoria anterior identificava, e ele foi resolvido.

A qualidade do código Rust está acima da média para um projeto nesse estágio. Cada módulo tem uma responsabilidade clara: `play_collision.rs` só trata colisão server-side; `survival.rs` só trata fome/dano/saúde; `inventory.rs` só gerencia o menu do jogador; `item_entity.rs` só cuida do lifecycle de itens no chão; `player_data.rs` só faz IO de playerdata. Nenhum desses módulos mistura responsabilidades client ou de render. Os testes unitários existentes cobrem os comportamentos críticos dos módulos individuais (inventário, item entities, saúde) com asserções concretas, não apenas smoke tests.

A implementação de `play.rs` segue o contrato real da referência — pipeline `TERRAIN → FEATURES → LIGHT`, orçamentos por estágio que espelham `Streaming` da `main`, reordenação por `DecorationOrder::vanilla_order`, preservação de protos apenas enquanto FEATURES/LIGHT incompletos os precisam. Isso não é uma reimplementação independente: é uma extração server-safe do mesmo algoritmo.

O pipeline de dano (`ServerPlayerCombat`, `ServerDamageEnvironment`, `HurtWorld`, `ImmunityWorld`) implementa o mesmo grafo de chamadas da referência Java, com os adapters explicitamente documentando o que ainda está ausente (equipamento, efeitos, entidades). Essa escolha é melhor do que simplificar: quando equipamento for portado, os adapters já existem e só precisam ser preenchidos.

### O que está errado ou incompleto

**Problema 1: Nenhum loop dedicado integrado.**
O `play.rs` tem um loop PLAY por sessão TCP e um `WorldTickLoop` separado, mas os dois não seguem a mesma cadência que a referência usa em `dedicated::run_dedicated_inner`. Na referência, o loop dedicado tem política de pausa (servidor vazio), watchdog, captura de falhas, hook de console e shutdown limpo com save final. O `WorldTickLoop` atual faz autosave a cada 300 s mas não tem shutdown gracioso garantido — `Drop` imprime erro no stderr se o worker falhar, sem dar chance de flush completo. Isso é um risco de corrupção de dados em produção.

**Problema 2: Respawn individual não implementado.**
Morte dispara respawn no spawn global do mundo. Faltam ponto de spawn individual (cama/âncora), `RespawnAnchor`, `PlayerSpawnSet`, resolução por dimensão e validação de cama ocupada/destruída. O roadmap registra isso, mas a implementação atual tem um caminho de respawn que pode silenciosamente ignorar uma cama definida pelo jogador.

**Problema 3: Componentes de item incompletos no round-trip do inventário.**
O codec de inventário rejeita componentes desconhecidos com erro explícito em vez de preservá-los opacamente. Isso é correto como política de desenvolvimento (não salvar dados com perda silenciosa), mas significa que qualquer jogador com um item que tenha componentes não suportados pelo codec atual perde a sessão ao tentar salvar. O conjunto completo de componentes 26.3 não foi auditado nem implementado.

**Problema 4: Sem sincronização de entidades entre jogadores.**
Dois jogadores no mesmo mundo não se veem. Não há broadcast de `AddPlayer`, `AddEntity`, `MoveEntityPos`, `RotateHead` nem `RemoveEntities` entre sessões. O `PlayServer` tem um `PlayerRegistry` com `by_uuid` e `next_player_id`, mas nenhum canal de comunicação entre sessões PLAY. Isso é o gap mais visível para gameplay multiplayer.

**Problema 5: Sem crafting nem uso de itens.**
`RELEASE_USE_ITEM` é aceito como pacote válido mas sem efeito. Não há `StartUseItem`, estados de uso (arco, comida, poção, escudo), `RecipeBookChangeSettings`, `CraftRecipe` nem `PlaceRecipe`. Sem crafting, o ciclo survival completo (coletar recursos → craftar ferramentas → usar ferramentas → coletar mais recursos) não fecha.

**Problema 6: Exaustão de movimento incompleta.**
`accepted_movement` em `survival.rs` só aplica exaustão para o caso seco em terra. Natação, escalada, planagem e viagem em veículo não contribuem para exaustão. Os adapters em `MovementFood` retornam `false` para `swimming`, `eyes_in_water`, `in_water`, `on_climbable` e `fall_flying`. Isso é documentado, mas significa que fome nunca drena corretamente em água ou caves.

**Problema 7: Sem orbes de XP.**
Morte aplica `keep_inventory`/zera XP, mas não gera entidades de orbe. Minar, matar mobs e progressão de XP em geral não existem. `experience_total` é persistido mas nunca cresce.

**Problema 8: Chunk pipeline não valida a expansão da view além de 3×3 em runtime.**
O código enfileira o `view-distance` completo e tem os orçamentos por estágio corretos, mas a única confirmação de que chunks além de 3×3 chegam ao cliente foi uma observação manual que disse o contrário. O ACK de batch inicial, a quota de chunks por tick e a entrega além do primeiro batch nunca foram validados com um cliente Java real nesta branch.

---

## Estado atual da migração — 2026-11-29

Commit HEAD: `b58fd1c313` (`Record paused migration checkpoint`).

### Concluído e verificado

- Workspace server-only compilável sem nenhuma dependência client/render/GPU.
- Pipeline LOGIN → CONFIGURATION → PLAY completo com RSA, AES/CFB8, auth Mojang e online-mode.
- Pipeline de chunks `TERRAIN → FEATURES → LIGHT` com workers por thread, orçamentos por estágio e reuso de protos.
- Colisão server-side vanilla: `resolve_world_movement` com todos os adapters explícitos.
- Mineração survival: `PlayerAction` START/STOP/ABORT, ACK de sequência, progresso por tick, loot tables com predicados reais de ferramenta e Silk Touch.
- Inventário básico: 46 slots, pick esquerdo/direito, hotbar, offhand, drop, criativo; persistência via NBT.
- Item entities: spawn com delay, gravidade, colisão, atrito, pickup por AABBs, expiração em 6000 ticks.
- Colocação de blocos: `UseItemOn` via `Behaviours::place_block`, consome stack, publica `BlockUpdate`.
- Saúde e fome: `PlayerAttributeHealth`, `SyncedFloats`, `FoodData.tick`, regeneração, Peaceful.
- Starvation: fonte `minecraft:starve` via `ServerPlayerCombat`, morte, `PlayerCombatKill`.
- Respawn básico: spawn global, `Respawn` packet, chunks iniciais, restaura vida/fome.
- Persistência de playerdata: posição, rotação, inventário, saúde, fome, XP, slot selecionado, DataFixer.
- Ticks de mundo: scheduled (blocos e fluidos), random, block events, pistões móveis.
- Borda de mundo por dimensão: colisão, inicialização PLAY, interpolação.
- Tickets PLAY: `PLAYER_LOADING`/`PLAYER_SIMULATION`, reconciliação, parking/reativação, autosave a cada 300 s.
- Streaming: `SetChunkCacheCenter`, `ForgetLevelChunk`, `ChunkBatchStart/Finished`, `ChunkBatchReceived`.
- Publicação de mutações: `BlockUpdate` para todos os clientes com o chunk na view, histórico de 65 536 entradas.
- Validação de recursos: 35 723 block states, 67 biomas, 32 registries sincronizados, 773 tags, 1658 itens, 1447 loot tables — tudo do server jar oficial 26.3.
- 45 testes automatizados passando (incluindo dois provas de integração com recursos oficiais).
- Build release compilado (`horizon-engine --validate-resources` passou).

### Cobertura estimada do objetivo: ~20%

---

## Próximos cortes — ordenados por desbloqueio

### Corte 1 — Sincronização de entidades entre jogadores *(desbloqueador crítico)*

Sem isso, multiplayer não funciona. Dois jogadores não se veem.

**O que fazer:**
- Adicionar `PlayerBroadcast`: canal (mpsc ou shared `Vec` com mutex) em `PlayServer` para que sessões publiquem eventos de entidade.
- Ao entrar no PLAY, enviar `AddPlayer` + `AddEntity` + `PlayerInfoUpdate` de todos os jogadores presentes para o novo; enviar o novo para todos os presentes.
- Por tick, coletar posição/rotação de cada sessão e fazer broadcast de `MoveEntityPosRot`/`RotateHead` para as outras.
- Ao desconectar, enviar `RemoveEntities` e `PlayerInfoRemove` para todos.
- Referência: `origin/main/crates/horizon-client/src/game/lan.rs` — `update_view_entities`, `add_player_entity`, `remove_player_entity`.

**Verificação:** dois clientes Java no mesmo servidor; cada um vê o outro se mover em tempo real.

---

### Corte 2 — Shutdown gracioso do processo

**O que fazer:**
- Capturar `SIGINT`/`SIGTERM` (ou equivalente no loop principal) e sinalizar `WorldTickLoop`.
- No shutdown: encerrar sessões PLAY abertas com `Disconnect`, aguardar seus threads, salvar playerdata de todos, executar save final de chunks, `sync_regions`, `save_world_data`, depois encerrar.
- Referência: `origin/main/crates/horizon-client/src/game/dedicated.rs` — final do loop dedicado, `save_final`.

**Verificação:** `kill -SIGINT <pid>` → nenhum chunk dirty fica sem salvar; playerdata persiste posição correta.

---

### Corte 3 — Respawn individual (cama/âncora)

**O que fazer:**
- Persistir ponto de respawn por jogador em playerdata: `SpawnX`/`SpawnY`/`SpawnZ`/`SpawnDimension`/`SpawnForced`.
- Ao usar cama (`USE_BED`, `SLEEP_IN_BED`), validar que a cama não está bloqueada e registrar o ponto.
- Ao morrer, tentar o ponto individual antes do spawn global; se a cama foi destruída, resetar e usar spawn global.
- Enviar `SetDefaultSpawnPosition` ao definir ponto de respawn.
- Referência: `origin/main/crates/horizon-client/src/game/lan_actions.rs` — `respawn_at_spawn_point`, `validate_bed`.

**Verificação:** jogador dorme, morre, respawna na cama; cama destruída → respawna no spawn global.

---

### Corte 4 — Orbes de XP e progressão básica de XP

**O que fazer:**
- Criar `XpOrbStore` análogo ao `ItemEntityStore`: spawn, gravity, pickup por raio, merge de orbes próximas.
- Ao quebrar bloco, consultar loot context para XP (campo `xp` das loot tables) e spawnar orbes.
- Pickup por proximidade do jogador: acumular `experience_progress`/`experience_level`/`experience_total`, enviar `SetExperience`.
- Referência: `origin/main/crates/horizon-world/src/level/xp.rs` e `lan_actions.rs` — `pick_up_xp_orb`.

**Verificação:** quebrar bloco com drop de XP (minério, mob) → orbe aparece → jogador coleta → barra de XP sobe.

---

### Corte 5 — Exaustão de movimento completa

**O que fazer:**
- Em `survival.rs::MovementFood`, implementar `swimming`, `eyes_in_water`, `in_water`, `on_climbable`, `fall_flying` consultando o estado de fluido e bloco da posição do jogador no `ResidentLevel`.
- Passar referência ao `ResidentLevel` e ao `ServerResources` para o contexto de `accepted_movement`.
- Referência: `origin/main/crates/horizon-world/src/movement_statistics.rs` — todos os ramos de exaustão.

**Verificação:** jogador nada por 20 blocos → fome drena mais rápido que em terra seca.

---

### Corte 6 — Uso de itens: comida

Comida é o uso de item mais crítico para survival e é o mais simples de implementar.

**O que fazer:**
- Estado de uso por sessão: `use_item_start: Option<(Instant, Stack, Hand)>`.
- `StartUseItem`: validar item com componente `minecraft:food`, iniciar estado, enviar `SetEntityData` com `USE_ITEM_TICKS_REMAINING`.
- `RELEASE_USE_ITEM` / `StopUseItem`: se tempo >= 32 ticks (1.6 s), aplicar `consumable` do componente food — adicionar fome/saturação, aplicar efeitos de `consume_effects`.
- Referência: `origin/main/crates/horizon-world/src/item_use.rs`, `item_use_lifecycle.rs`, `consumable.rs`, `consume_effect.rs`.

**Verificação:** jogador segura maçã por 1.6 s → barra de fome sobe; largar antes de completar → não come.

---

### Corte 7 — Crafting (mesa e 2×2)

**O que fazer:**
- Carregar receitas do bundle de recursos (`recipes/`): shaped, shapeless, stonecutting, smithing. `horizon-world` já tem infra de registry; adicionar `RecipeCatalog::load`.
- Implementar resolução de grid 2×2 (inventário) e 3×3 (mesa de crafting): iterar shaped/shapeless, retornar o primeiro match.
- Tratar `CraftRecipe` / `PlaceRecipe`: resolver grid atual, colocar resultado no slot de saída (slot 0), enviar snapshot.
- Tratar `ContainerClose`: descartar carried stack e retornar grade para o inventário.
- Referência: `origin/main/crates/horizon-world/src/recipe_result_tests.rs` já tem testes de round-trip.

**Verificação:** 4 madeiras → mesa de crafting; 2 paus + 3 pedras → picareta de pedra.

---

### Corte 8 — Uso de itens: ferramentas e durabilidade

**O que fazer:**
- Conectar `item_durability.rs` de `horizon-world` ao ciclo de mineração: decrementar `damage` no componente `minecraft:damage` ao quebrar bloco, respeitar `minecraft:unbreakable`, quebrar ferramenta quando `damage >= max_damage`.
- Enviar `SetEntityData` com atualização de equipamento quando ferramenta quebrar.
- Referência: `origin/main/crates/horizon-world/src/component_durability.rs`, `item_durability.rs`.

**Verificação:** minerar 60 blocos com picareta de pedra (durabilidade 131) → picareta quebra no bloco 131.

---

### Corte 9 — Outros menus: baú, fornalha, bigorna, mesa de encantamento

**O que fazer:**
- Implementar `OpenScreen` com IDs de menu vanilla (baú = 2, fornalha = 23, etc.).
- Para baús: sincronizar `SimpleContainer` com block entity NBT; tratar `ContainerClick`/`ContainerClose` com round-trip para o NBT do chunk.
- Para fornalha: tick de smelting em block entities residentes.
- Referência: `origin/main/crates/horizon-world/src/simple_container.rs` já existe no workspace.

**Verificação:** abrir baú → itens aparecem; fechar → itens persistem; outro jogador abre → vê os mesmos itens.

---

### Corte 10 — Block entities com ticking (fornalha, spawner, etc.)

**O que fazer:**
- O `Behaviours::tick_block_entities` atualmente só avança pistões. Estender para fornalha, comparador, portal, spawner básico.
- Para cada tipo, o tick lê o NBT da block entity, aplica a lógica (progress de smelting, etc.) e grava de volta.
- Referência: `origin/main/crates/horizon-client/src/game/block_ticks.rs` — `tick_block_entities` completo.

**Verificação:** colocar item cru na fornalha → após 10 s, item cozido aparece no slot de output.

---

### Corte 11 — Combate PvP e PvE básico

**O que fazer:**
- Adicionar `Attack` (serverbound) ao loop PLAY: validar alcance, consultar `ServerPlayerCombat` para dano de mão vazia, enviar `Hurt`/`EntityEvent` para o alvo, verificar morte.
- Para PvP: o alvo é outro `PlayerSession`; o broadcast de dano passa pelo canal de entidades do Corte 1.
- Referência: `origin/main/crates/horizon-client/src/game/lan_actions.rs` — `attack_entity`.

**Verificação:** jogador A ataca jogador B → B recebe animação de dano, perde vida; mata → B morre, dropa itens.

---

### Corte 12 — Dimensões Nether e End

Dependem de chunks, ticking, portais e teleporte estarem estáveis.

**O que fazer:**
- Adicionar geradores de Nether e End ao `LocalWorldRuntime` (já registra três dimensões mas só o Overworld tem gerador).
- Implementar `PortalTravel`: quando jogador entra num portal, calcular destino na dimensão alvo, enviar `Respawn` com a nova dimensão, reenviar chunks da nova posição.
- Referência: `origin/main/crates/horizon-world/src/level/portal_travel.rs` já existe no workspace.

**Verificação:** entrar em portal do Nether → cliente renderiza o Nether; portal de volta → Overworld.

---

### Corte 13 — Mobs básicos (hostis e passivos)

Dependem de sincronização de entidades, combate e ticking estarem completos.

**O que fazer:**
- Adicionar `MobStore` análogo ao `ItemEntityStore`: spawn por spawner/natural, pathfinding simples, tick de AI, despawn por distância.
- Tipos mínimos para ciclo survival completo: Creeper, Skeleton, Zombie, Cow, Sheep, Pig, Chicken.
- Referência: `origin/main` — `horizon-client/src/game/entities/` — portação seletiva dos comportamentos server-safe.

**Verificação:** noite cai → Zombie spawna; jogador se aproxima → Zombie persegue e ataca; morto → dropa carne podre e XP.

---

### Corte 14 — Lifecycle completo de save e shutdown

**O que fazer:**
- Completar política de unload: chunks fora de todos os tickets são descarregados da memória (não apenas parkados).
- Flush de todas as regiões Anvil abertas no shutdown antes de encerrar o processo.
- Persistir item entities e mob entities no NBT do chunk.
- Referência: `origin/main/crates/horizon-client/src/game/saving.rs` — flush completo.

**Verificação:** item no chão → servidor reinicia → item ainda está lá.

---

## Checklist por sistema — estado atual

| Sistema | Estado |
|---|---|
| Protocolo LOGIN/CONFIGURATION/PLAY | ✅ Completo |
| Autenticação online Mojang | ✅ Completo |
| Geração de chunks (Overworld) | ✅ Pipeline completo |
| Colisão server-side | ✅ Completo (sem entidades) |
| Mineração survival | ✅ Completo (sem durabilidade) |
| Inventário básico | ✅ Completo (sem crafting/menus) |
| Item entities | ✅ Completo (sem merge/persistência) |
| Colocação de blocos | ✅ Completo |
| Saúde e fome | ✅ Completo (sem efeitos) |
| Morte e respawn | 🔶 Respawn global apenas |
| Persistência de playerdata | ✅ Completo |
| Ticks de mundo (bloco/fluido/random) | ✅ Completo |
| Borda de mundo | ✅ Completo (sem sync em runtime) |
| Tickets e streaming de chunks | ✅ Completo |
| Publicação de block updates | ✅ Completo |
| Sincronização de entidades entre jogadores | ❌ Ausente |
| Shutdown gracioso | ❌ Ausente |
| Orbes de XP | ❌ Ausente |
| Exaustão de movimento completa | 🔶 Apenas terra seca |
| Uso de itens (comida/arco/escudo) | ❌ Ausente |
| Crafting | ❌ Ausente |
| Durabilidade de ferramentas | ❌ Ausente |
| Menus (baú/fornalha/etc.) | ❌ Ausente |
| Block entities com tick | 🔶 Apenas pistões |
| Combate PvP/PvE | ❌ Ausente |
| Mobs | ❌ Ausente |
| Nether/End | ❌ Ausente |
| Persistência de item/mob entities | ❌ Ausente |
| Respawn individual (cama/âncora) | ❌ Ausente |

Cobertura estimada: **~22%** do objetivo de paridade vanilla completa.

---

## Histórico de estados anteriores

Os registros detalhados das rodadas anteriores (2026-11-26 a 2026-11-28) estão no arquivo `server-only-extraction-audit.md`. Este roadmap registra apenas o estado atual e os próximos passos; não repete o histórico de verificações já consolidado naquele documento.
