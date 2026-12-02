# Plano de migração técnica server-only — 26.3

## Propósito e regra de evidência

Este documento converte as auditorias comparativas de `/home/ubuntu/BorizonServer/main` (referência, estritamente somente leitura) e `/home/ubuntu/BorizonServer/BorizonV26.3` em um programa incremental de migração para um servidor dedicado Java 26.3. O alvo é gameplay autoritativo executado sem dependências de cliente. Presença de módulo, tipo ou codec não prova integração, cobertura semântica nem paridade. Nenhum sistema será declarado completo antes de passar seus critérios de saída, testes end-to-end e gates deste plano.

As estimativas são relativas: **M** (contratos/harness delimitado), **L** (subsis­tema ou integração substancial), **XL** (vertical ampla, dependências múltiplas/paridade). Não são previsões de prazo ou de volume de código. A priorização favorece cobertura efetiva de gameplay e desbloqueio de dependências, não a quantidade de linhas a portar.

## Estado comparado por sistema

| Sistema | Estado observado em V26.3 | Evidência e comparação com `main` | Lacuna de cobertura real |
|---|---|---|---|
| Runtime/protocolo e persistência | Engine dedicado em `crates/horizon-engine`; `play.rs` tem sessão/PLAY parcial, salvamento de chunks e shutdown com sinais/join/save final. `player_data.rs` atualiza e salva subconjunto de playerdata com `.dat_old`, temporário, sync/rename. DataFixer existe em `horizon-world`, mas a integração viva de chunk não está comprovada. | `horizon-engine/src/play.rs` (incluindo `save_runtime_dirty_chunks`, `save_final_world`); `player_data.rs::{load,save}`; `world_runtime.rs::load_chunk_from_region`; `horizon-world/src/datafix/{mod.rs,files.rs}`. `main` oferece `region.rs`, `datafix/*`, modelos de `world_runtime.rs`/`world_saved_data.rs` e codecs PLAY em `horizon-protocol`. | Persistência de entidades dinâmicas e ciclo unload/ticket; upgrade efetivo de todos os formatos; campos vanilla desconhecidos/player globais; validação de shutdown, crash/recovery e PLAY Java real. Shutdown tem implementação positiva, mas falta prova processual. |
| Blocos, ticks, redstone e block entities | Base ampla em `horizon-world/src/level`: APIs `LevelAccess`, `Behaviours`, flags, updates, ticks, redstone, pistons, place/interact/removal; `play.rs` dirige parte dos dispatchers. ProtoBlockEntities guarda payloads pending/active, mas não instancia/ticka sozinho. | `level/{mod,update,redstone,tick,ticks,pistons,place,interact}.rs`, `block_entities.rs`, `block_entity_nbt.rs`, `piston_{shape,push,movement}.rs`, `engine/crafting.rs`. Correspondentes server-safe em `main/crates/horizon-world/src/level/*`, `block_entities.rs`, `block_entity_nbt.rs`. | Cobertura semântica e ordem de callbacks precisam ser inventariadas. Integração transacional com luz/heightmap, ciclo ativo de block entity, efeitos de gameplay e estações não está demonstrada de ponta a ponta. Não confundir presença de APIs com paridade. |
| Movimento e sobrevivência | Colisão/movimento de jogador, correção de pacotes, queda/landing, pose parcial, água/escalada parcial, saúde/fome/status existem. A própria documentação/código não alega travel vanilla completo. | `horizon-engine/src/play_collision.rs`, `play.rs`, `survival.rs`, `status.rs`, `resources.rs`; APIs reutilizáveis na referência em `world_movement.rs`, `entity_move.rs`, `movement_properties.rs`, `block_collision*`, `entity_fluid*`, `block_landing.rs`, `player_travel.rs`, `player_food.rs`, `living_health.rs`, `active_effects.rs`. | Movimento atual aceita posição de pacote dentro de política própria; movimento vanilla, fluidos, climbing, poses especiais, efeitos/atributos ligados à física/dano e colisão dinâmica permanecem parciais. Equipamento/efeitos faltam no contexto de dano observado. |
| Itens, menus e crafting | Inventário, crafting shaped/shapeless, recipe book parcial, chest simples/duplo, uso de alguns consumables, equipamento e PvP básico implementados no engine. | `horizon-engine/src/{inventory.rs,crafting.rs,play.rs}`. `main/horizon-world/src/{player_inventory.rs,player_equipment.rs,item_use*.rs,item_durability.rs,simple_container.rs,server_player_combat.rs,loot.rs}` traz regras server-safe candidatas. Referências de crafting/menu também existem em `horizon-client`, não são dependências para portar. | Componentes 26.3 lossless/predicates, famílias de uso e desgaste, transações completas de menus, receitas especiais/unlocks, estações/processamento e combate itemizado incompletos. PvE depende do runtime de mobs. |
| Entidades vivas, mobs e IA | IDs globais existem; item entities/orbs têm stores/tick/replication por chunks autorizados. Não há MobStore, registry/factory genérico, AI/pathfinding/spawn natural de mobs ou PvE autoritativo identificados. | `horizon-engine/src/entity_ids.rs`, `item_entity.rs`, `experience_orb.rs`, `play.rs::tick_shared_world`, `sync_item_entities`, `sync_experience_orbs`. Algoritmos de movimento/saúde server-safe em `main/horizon-world/src/{entity_move.rs,entity_collision.rs,living_motion.rs,living_health.rs,living_hurt.rs,living_damage.rs,damage_source.rs}`. AI observada em `main/horizon-client/src/...` é fonte de semântica, não código presumidamente server-safe. | Falta subsistema vivo integrado: lifecycle, store, persistência, tick, física, dano/loot, AI, navegação, spawn/despawn e replicação. Roadmap nomeia cinco mobs iniciais; isso não equivale à cobertura do catálogo 26.3. |
| Dimensões, worldgen e travel | Runtime/gameplay integrado é Overworld-cêntrico. Há estruturas/tipos parciais, mas Nether/End sem geradores integrados confirmados, travel e respawn multidimensional ausentes. | `horizon-engine/src/play.rs` contém hardcodes Overworld; `player_data.rs` persiste parte de dimensão/respawn. Referência server-safe em `main/horizon-world/src/{dimension_type.rs,level/portal.rs,level/portal_travel.rs,ticket_levels.rs,worldgen/*}`; orquestração multi-level/portal de `horizon-client` requer extração seletiva. | Owner de runtime multi-dimensão, persistência isolada, worldgen 26.3, tickets/transição transacional, portais, respawn/cama/âncora e validação de protocolo. A referência também declara lacunas de entidades em portais e PLACE_PORTAL_TICKET. |

## Estratégia de extração de `main` sem portar o cliente

`main` é uma fonte de contratos, dados, algoritmos e fixtures — não um pacote a copiar integralmente. O método de migração será **por contrato, dado e owner**, integrado em fatias verticais:

1. Identificar uma regra de gameplay e seu owner server-side (por exemplo, resolver de colisão, stack transaction, callback de bloco); definir entradas/saídas, identidade, dimensão/chunk, RNG, efeitos e erro antes de transplantar.
2. Inspecionar imports e dependências transitivas da unidade exata em `main`. Copiar/adaptar somente lógica pura e dados de registry/codec necessários; não importar façades `Game`, input/prediction, UI, renderer, áudio, animação ou serviços do client.
3. Substituir abstrações de referência por interfaces explícitas de V26.3: acesso ao mundo/chunk/tickets, RNG com seed/owner definido, filas de eventos server-side e codecs/network sender do servidor. RNG e ordem de iteração devem ser determinísticos e não depender de `HashMap` ou threads concorrentes.
4. Construir fixtures NBT/protocolo/estado com resultado esperado e testes determinísticos antes da integração; quando possível comparar com oracle vanilla 26.3 e traços capturados. Repetir os testes após conectar a regra ao owner real.
5. Integrar uma vertical slice executável (por exemplo: spawn → tick → dano → remoção → save/load → replication), compilar e executar gates de dependências em cada PR. Só então ampliar a família de tipos/casos.

Maiores blocos de reuso/adaptação: pipeline Anvil/NBT/DataFixer e worldgen de `horizon-world`; contratos de `LevelAccess`/ticks/updates e geometria/colisão; algoritmos puros de movimento, dano e saúde; inventário/equipamento/uso/loot; dimension/ticket/portal. Stores de item/orb servem como padrões de allocator/index/sync, não como lifecycle genérico de mob. Em cada caso, adaptar para API, dados e versão 26.3 local e provar integração; não assumir paridade pela correspondência de nomes. A AI em `main/horizon-client/src/mobs/ai/` e `game/creatures/` deve ser decomposta em regras puras, sensores e contratos antes de qualquer extração. Código de `horizon-client-render`, `horizon-client-input` e equivalentes fica fora do grafo do servidor.

## Épicos priorizados, dependências e critérios de saída

A ordenação dá precedência a fundações que destravam várias verticais e ao maior ganho de gameplay autoritativo. Há trabalho em paralelo possível apenas depois de contratos e owners estabilizados; dependências explícitas não devem ser contornadas.

### 0. Baseline, contratos e prova de alvo dedicado — M

**Trabalho:** inventário função a função de cobertura e owners; congelar protocolo/registries/dados 26.3, políticas de escopo e fixtures; documentar ordem de tick, RNG, lifecycle e erro; adicionar guard automatizado do grafo de dependências proibidas e build release limpo.

**Dependências:** nenhuma. Pré-requisito de execução dos demais épicos.

**Saída:** comandos reproduzíveis de `cargo test`/build/check para crates afetados; teste CI falha se `horizon-engine` alcançar crate client/render/input/audio/UI/GPU; matriz por sistema com evidência e incertezas; fixtures baseline de protocolo, dados e worldgen; política explícita de testes Java. Probes não contam como teste de gameplay.

**Execução parcial registrada (2026-12-02):** `tools/check-server-only-deps.py` examina dependências transitivas `normal,build`, todas as features e todos os alvos de `horizon-engine`, com correspondência por nome/prefixo e fixtures internas contra falso positivo (`xxhash-rust`). `.github/workflows/server-only.yml` agenda formatação, esse gate, testes do workspace, build release e smoke headless de `--preflight` em push/PR de `BorizonV26.3`. Localmente, o gate, `cargo +stable fmt --all -- --check`, `cargo +stable test --locked --workspace` e `cargo +stable build --locked --release -p horizon-engine` passaram. Também passou `target/release/horizon-engine --preflight` num diretório temporário, com `DISPLAY`/`WAYLAND_DISPLAY` ausentes e EULA aceita; isso testa apenas o bootstrap CLI, não a inicialização do runtime PLAY. A workflow hospedada ainda não foi executada/observada; faltam bundle oficial, teste de runtime headless e teste com cliente Java. O Épico 0 permanece parcial.

### 1. Owner de mundo, persistência e lifecycle recuperável — XL

**Trabalho:** completar save/load/upgrade de chunks, block entities, player/global data e futuras entidades; ciclo resident/parked/unloaded orientado a tickets; integração real DataFixer por tipo; flush ordenado, backup e recovery. Preservar tags desconhecidas e não avançar DataVersion sem transformação válida.

**Dependências:** Épico 0; contratos de entidade/dimensão definidos conjuntamente com épicos 2 e 6.

**Saída:** round-trip semântico em fixtures atuais e antigas para cada tipo declarado; unload/reload repetido sem perda/clone; injeção de falha de escrita e teste `.dat_old`/região; shutdown stop/SIGINT/SIGTERM com sessões ativas, deadline e erro reportado; restart Java cliente/servidor. Nenhum dado é declarado persistido sem teste do caminho de runtime que o possui.

**Execução parcial registrada (2026-12-02):** auditoria do owner local encontrou que `save_final_world` retornava `Result`, mas o listener descartava o guard do tick loop e dependia do `Drop`, que apenas logava falha; assim, erro de flush podia coexistir com retorno de sucesso. `listen_inner` agora chama `stop_and_join` após o accept loop e transforma falha do world save em erro de saída, preservando também falha simultânea do listener. O join checa se ainda há worker antes de enviar outro sinal, evitando deadlock no `Drop` depois do join explícito. Três regressões focadas passaram; `cargo +stable test --locked -p horizon-engine --lib` terminou com 106 aprovados, e também passaram a suíte workspace, build release, fmt `--check` e `git diff --check`. Foi adicionada uma injeção de falha de `level.dat` ao teste de recursos oficiais, mas `BORIZON_SERVER_RESOURCES` não está definido, então o cenário real não foi executado. Pendente: erro de filesystem end-to-end, flush/reopen e save/load; Épico 1 segue parcial.

### 2. Pipeline autoritativo de jogador: movimento e sobrevivência — XL

**Trabalho:** fonte única serializada do tick; tratar movimento do cliente como intenção validada, física/colisão/fluido/poses e callbacks; ligar saúde, dano, armor/effects/attributes, queda, FoodData e sincronização. Implementar primeiro terrestre/colisão segura, depois fluidos/escalada/locomoção especial e sobrevivência integrada.

**Dependências:** Épicos 0 e 1; mutação/ticks/colisões estáveis do Épico 3; contratos de atributos/itens do Épico 4.

**Saída:** traços multi-tick determinísticos contra fixture/oracle; testes de pacotes NaN/Inf/teleporte e fronteira descarregada; matriz de queda, água/lava, climb, pose, effects/equipment e game rules conforme escopo publicado; cliente Java observa posição/pose/health/food sem desync. Casos não suportados são rejeitados/documentados, nunca silenciosamente aceitos.

### 3. Semântica integrada de blocos, ticks, redstone e block entities — XL

**Trabalho:** auditar diferenças antes de alterar; unificar mutação transacional storage → block entity → heightmap/luz → callbacks → eventos/protocolo; validar ticks agendados/aleatórios, atualização de vizinhos, redstone, pistons e runtime ativo de block entities. Fechar estações por vertical slices conectadas a inventário/receitas.

**Dependências:** Épico 0; persistência do Épico 1; integrações de itens/menus do Épico 4 para estações.

**Saída:** fixtures de ordem/eventos para flags e ticks; circuitos redstone e pistons com save/reload; cada block entity declarada instancia, ticka se necessário, persiste, é removida/movida corretamente e sincroniza; cenários chunk boundary/unload não atualizam regiões não autorizadas. Lista de lacunas incertas resolvida por inventário ou explicitamente fora de escopo.

### 4. Itens, componentes, inventários, menus e receitas — XL

**Trabalho:** preservar stack/componentes; transações autoritativas state-id/cursor/rollback; menus e lifecycle; famílias de uso/durabilidade; recipe book, receitas especiais e estações. Priorizar perda/duplicação e workflows comuns antes de ampliar catálogo. Coordenar combate itemizado com Épicos 2 e 5.

**Dependências:** Épicos 0 e 1; block entity/tick do Épico 3 para estações; Épicos 2 e 5 para efeitos de combate e PvE.

**Saída:** round-trip de componentes suportados e rejeição explícita dos não suportados; property/fuzz tests de clicks sem dup/loss; conservação de contagem em matriz de operações; cada receita anunciada executa ou tem limitação explícita; Java 26.3 valida menus/recipe book/equipment/use. Nenhum menu de estação é considerado entregue só porque o pacote abre.

### 5. Entidades vivas, combate PvE, AI, spawn e replication — XL

**Trabalho:** criar modelo Entity/LivingEntity e registry, MobStore/index espacial, IDs/UUID e lifecycle; tick por ticket, movimento/colisão/fluido; health/damage/loot; AI modular com scheduler determinístico, navegação; regras spawn/despawn; tracking por viewer e ciclo protocolar spawn/update/event/remove. Começar por uma fatia vertical com um tipo e adicionar os cinco perfis do escopo em sequência: Zombie, Skeleton, Creeper, Cow, Sheep. Declarar tipos e comportamentos deliberadamente adiados, sem afirmar catálogo completo.

**Dependências:** Épicos 0–4 (contratos, persistência, colisão/tick, dano/itens); integração com Épico 6 para identidade/dimensão.

**Saída:** IDs únicos e remoção idempotente; teste de tick dentro/fora de entity-ticking sem chunk load; save/unload/reload sem clone; combate PvE com mitigação/drops e PvP regressivo; sequência AI determinística com seed/tick/world iguais; spawning/caps/despawn estáveis; dois viewers validam spawn inicial, updates, remoção e retorno; teste Java 26.3 dedicado e build server-only. Cinco mobs suportados não significam todos os mobs 26.3.

### 6. Owner multidimensional, worldgen e travel — XL

**Trabalho:** runtime keyed por dimensão com estado e persistência isolados; integrar geradores Nether/End e fixtures; tickets/streaming headless; travel de jogador por portal/gateway transacional (destino preparado e Respawn/chunks antes de liberar origem); respawn, cama/âncora e safe position. Definir explicitamente travel de entidades não-player e PLACE_PORTAL_TICKET.

**Dependências:** Épicos 0–1; contratos de entity/dimension com Épico 5; protocolo/streaming e worldgen server-only. Pode preparar fixtures após Épico 0, mas não fechar gameplay sem owner/persistência.

**Saída:** comparação de geração nas três dimensões; dois jogadores em dimensões isoladas; fluxo Overworld→Nether→Overworld e End/gateway com ordem protocolar/tickets confirmada; respawn por dimensão e persistência logout/restart; unload/liberação de tickets após transição; build/e2e headless sem jobs de mesh/render. Entidades por portal e portal tickets têm decisão de escopo explícita e teste ou limitação documentada.

### 7. Fechamento de paridade delimitada e operação — XL

**Trabalho:** regressão cruzada de sistemas, perfis definidos de carga/CPU/memória, fuzz/abuso protocolar, restart/crash, traces de dois clientes e matriz pública de cobertura por tipo/feature. Resolver discrepâncias que afetam gameplay; manter adiamentos honestos.

**Dependências:** todos os épicos incluídos na declaração de cobertura. Pode iniciar harness durante o programa, mas aceite final exige épicos aplicáveis aprovados.

**Saída:** suite automatizada limpa, cliente Java 26.3 real em cenário multiplayer/restart, orçamento de carga documentado e atingido, artefato release headless sem dependências proibidas, limitações publicadas. Só afirmar suportado o subconjunto que passou gates; não declarar gameplay completo enquanto qualquer gate aplicável falhar.

## Estratégia de testes diferenciais e integração

- **Oráculo e fixtures:** fixar bundle/registries/dados oficiais 26.3 e versões de referência. Capturar estados NBT, block states, quart biomes, ticks, posição/velocity/flags, inventário/components e pacotes para cenários controlados. Comparar resultado semântico e sequência de eventos, não apenas snapshot final; documentar tolerância numérica onde aplicável.
- **Determinismo:** fixar seed, world/dimension ID, tick e ordem de entrada. Repetir com mudanças de ordem/hash e execução pausada; divergência deve apontar para owner/RNG, não ser normalizada como paridade.
- **Fixtures de persistência:** dados correntes, versões antigas, coordenadas negativas, região externa `.mcc`, campos desconhecidos, corrupções e falhas entre commit/rename. Verificar que segunda migração de dado já atual não muda conteúdo.
- **Integração protocolar:** cliente Java 26.3 dedicado em loopback, dois viewers onde aplicável, traces de login/configuration/PLAY, movimento, inventário, entidades, dimensão, desconexão, reconnect e restart. Analisar estado servidor e logs; probes `--probe-worldgen` e `--probe-chunk-packet` são auxiliares, não substituem E2E.
- **Property/fuzz e regressão:** especialmente ContainerClick/state-id, pacotes de movimento, IDs/lifecycle, ticks/callbacks e save/load. Falhas devem ser atômicas, sem duplicação, perda silenciosa, loop ou carga não autorizada de chunk.
- **Desempenho:** benchmark reproduzível por configuração publicada (número/tipo de entidades, chunks/tickets, redes de redstone e jogadores); medir orçamento de tick, CPU e memória antes de aumentar escopo de AI/spawn.

## Gates transversais server-only e qualidade

1. **Grafo Cargo:** `.github/workflows/server-only.yml` chama `tools/check-server-only-deps.py`, que inspeciona `cargo tree --locked -p horizon-engine --edges normal,build --all-features --target all` e falha diante de famílias de crates client/render/input/audio/UI/GPU/launcher. O matcher usa nomes/prefixos exatos para evitar falsos positivos por substring; estender a lista exige revisão explícita, sem exceções implícitas. Resultado local passou; aguardando primeira execução do CI hospedado.
2. **Build limpo:** build/check e testes release/headless em ambiente sem assets, display ou GPU; nenhuma janela, mesh job, câmera, input local ou playback de áudio é inicializado. Eventos sonoros/visuais são somente saída protocolar quando necessário.
3. **Revisão de extração:** cada patch importado de `main` registra contrato/owner, imports removidos/substituídos, fixtures e testes; diretório `main` permanece somente leitura. Nenhuma cópia integral de façades client.
4. **Autoridade e isolamento:** um owner serializado por estado de gameplay; RNG definido; ticks respeitam tickets/entity-ticking e não provocam chunk load; dados de dimensões/chunks isolados.
5. **Integridade:** sem clone/perda em spawn/remove/unload/reload, transações de inventário, travel ou shutdown; erros de migração/save visíveis e recuperáveis.
6. **Aceitação e alegações:** matriz publicada por feature/tipo/dimensão com estado `pass`, `partial`, `unsupported` ou `unverified`; “suportado” requer testes aplicáveis aprovados. “Gameplay completo” fica proibido até todos os gates de escopo declarado passarem.

## Blockers, limitações e perguntas abertas

As auditorias comparativas desta rodada não executaram build ou runtime Java; no entanto, o estado confirmado do workspace nesta sessão registra que o ambiente não tem `javac`, JAR/runtime oficial 26.3 nem bundle de recursos. Isso bloqueia compilar/executar o exporter e inspecionar os artefatos reais; a sessão com cliente Java 26.3 e testes E2E também não foi executada. Portanto, obtenção de ambiente/dados oficiais e harness de cliente é uma dependência explícita do Épico 0/7, não uma disponibilidade presumida. Até rodar esses testes, a paridade correspondente permanece `unverified`, não aprovada.

Perguntas que precisam de decisão antes de fechar escopo: (1) os cinco mobs do roadmap são a primeira entrega obrigatória ou há catálogo maior prioritário? Quais comportamentos vanilla 26.3 entram nela? (2) qual política de spawn, dificuldade, gamerules, caps, despawn e orçamento de tick/CPU/memória? (3) entidades não-player atravessam portais e PLACE_PORTAL_TICKET entra no corte multidimensional? (4) quais tipos de block entity/estações e famílias de receitas/componentes são requisito de lançamento? (5) qual conjunto de versões de mundo antigo/DataFixer é oficialmente suportado e qual política de backup/rollback? (6) qual política de movimento autoritativo e tolerância de comparação numérica contra vanilla? (7) quais elementos de playerdata desconhecidos devem ser preservados e quais dados de stats/advancements entram no escopo? (8) qual ambiente disponibilizará JDK/cliente Java 26.3, bundle/recursos vanilla e execução automatizada de E2E? (9) qual limiar de performance aceitável por configuração representativa? (10) travel/respawn e suporte de mobs precisam coexistir em uma mesma entrega ou podem ser publicadas como capacidades delimitadas independentes?
