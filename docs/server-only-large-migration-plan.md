# Plano de migração técnica server-only — Minecraft 26.3

## 1. Objetivo, referência e regra de trabalho

Este plano transforma a comparação entre `main` e `BorizonV26.3` em tarefas implementáveis. A meta é migrar o comportamento vanilla server-side necessário para um servidor dedicado 26.3, reaproveitando código e dados que já existem na `main` e nos crates server-safe de `BorizonV26.3`. Não é uma reescrita do Minecraft nem uma cópia integral da `main`.

- **Branch de implementação:** `BorizonV26.3`, base sincronizada por fast-forward em `0cff59537e83d7de348fb8b914193dc34ac14c20` (`Integrate entity storage with chunk lifecycle`); incrementos subsequentes descritos neste plano ficam nessa branch. `main` permanece somente leitura.
- **Referência de comportamento:** `main`, commit auditado `f2e5556cbcb8060313f513d1871ccf3e7fb6e6ec`; leitura somente. Não alterar, fazer merge ou usar essa branch como destino de commits.
- **Roadmap normativo:** [`server-only-migration-roadmap.md`](server-only-migration-roadmap.md). Ele define escopo, estado e critério de conclusão; este documento o detalha em tarefas.
- **Auditoria de fronteiras e histórico:** [`server-only-extraction-audit.md`](server-only-extraction-audit.md). Algumas afirmações nele são históricas; prevalece o estado mais recente no roadmap e neste plano.
- **Estimativa atual registrada:** aproximadamente **40% ±5 pontos** de cobertura de gameplay, conforme o roadmap. Não é percentual de código migrado. Este plano não recalcula o número por quantidade de tarefas ou linhas.
- **Estado operacional deste plano (2026-12-03):** B5 segue parcial e B4 foi ligado a ele. Os helpers compartilhados pelos wrappers PLAY cobrem coleta de `player_chunks`, mudança de ticket, seleção de chunks aposentados, save-before-park, falha/retry, park e cleanup. A regressão persiste item entity e XP-orb, preserva um compound `minecraft:zombie` injetado como opaco, sincroniza e fecha `LocalWorldRuntime`, reabre o mesmo world root e restaura os dois tipos suportados e o registro opaco pelo helper usado por `ensure_entity_chunk_loaded`, com UUID/campos (incluindo todos os campos persistidos do orb) e idempotência verificados; falha de I/O mantém o mapa opaco e os caches NBT brutos de item/orb disponíveis para retry; o mapa e os raw tags de item/orb são removidos da memória após park confirmado e reconstruídos do registro persistido; isto não implementa simulação nem estado ativo de mob. O teste revelou que o bridge SavedNbt ignorava o campo vanilla legado `Count` na leitura e usava 1; a leitura agora aceita `Count` e `count`, com a verificação lossless intacta; teste unitário do protocolo cobre ambos os formatos diretamente. As suítes `horizon-engine` (112 aprovados) e `horizon-protocol` (454 aprovados, 1 ignorado), testes world focados, fmt e gate server-only passaram. Ainda faltam `PreparedPlayWorld` com resources oficiais, jornada Java, mob entities e shutdown/flush/restart integral; a estimativa global (~40% ±5) não foi recalculada.

- **Atualização técnica em 2026-12-03:** a comparação com o parser `item_entity_from_nbt` e o fluxo `playerTouch` da `main` mostrou que `PickupDelay` é short assinado e que a coleta exige valor exatamente zero. O store local agora mantém `i64`, preserva delays negativos no round-trip, deixa o sentinela vanilla `32767` mapeado ao sentinela runtime existente, decrementa apenas valores positivos e recusa coleta enquanto o valor não for zero. Além do teste de coleta negativa e do codec normal/negativo/sentinela, a regressão vertical conserva `PickupDelay=-1` por save-before-park e close/reopen; a suíte completa de `horizon-engine` passou com 113 testes. O gate server-only verificou 105 nomes, `fmt --check` e `git diff --check` passaram. Isso não prova sessão Java, resources oficiais ou shutdown/restart integral; B4/B5 permanecem parciais e a estimativa global não mudou.

- **Atualização de persistência vertical em 2026-12-03:** o teste `play_entity_chunk_save_precedes_park_and_retries_after_io_failure` grava e reabre quatro registros: item válido, XP-orb, zombie opaco e item com `Count=0`. O item inválido não entra no store suportado, mas seu NBT permanece opaco após park/reopen e load idempotente. Em seguida, remove o item e consome o orb pelos stores, salva e sincroniza novamente, fecha/reabre pela segunda vez e confirma que nenhum tipo suportado ressuscita, enquanto os dois compounds opacos permanecem. O teste focal e os 113 testes do engine passaram, assim como `fmt --check`, gate server-only (105 nomes) e `git diff --check`. A remoção não é simulada por pacote PLAY; isto não corrige NBT inválido nem prova sessão Java/resources oficiais; B4/B5 permanecem parciais.

- **Complemento de `PickupDelay` em 2026-12-03:** codec testa `0`, valor positivo, `-1`, `i16::MIN` e sentinela `32767`; teste runtime avança um tick com delay `-1` e confirma que continua negativo e não coletável, conforme o oráculo de `main/.../item_entities/ahead.rs`. Quatro testes filtrados e os 113 testes do engine passaram; `fmt --check`, gate server-only (105 nomes) e `git diff --check` também. Isto não substitui validação de coleta/rede com cliente Java; estimativa e estado parcial de B4/B5 não mudam.

- **Fronteira de delay positivo em 2026-12-03:** teste runtime restaura item com delay 1; coleta antes do tick é recusada, callback `None` (entidade fora da área ativa) não reduz o temporizador, e um tick elegível o reduz a zero e permite coleta. Teste focal, suíte `horizon-engine` (114 aprovados), `fmt --check`, gate server-only (105 nomes) e `git diff --check` passaram. O callback é sintético e não prova ticketing/PLAY real ou sessão Java; B4/B5 seguem parciais.

- **Normalização de idade de XP-orb em 2026-12-03:** `main/crates/horizon-client/src/entity_nbt/orb.rs::orbs_from_nbt` aplica `max(0)` ao `Age` carregado. O destino antes preservava valores negativos; agora normaliza a zero e limita ao intervalo positivo representável no campo short. Teste cobre `i16::MIN`, `-1`, zero e `i16::MAX`, e a fixture vertical restaura `Age=-25` como zero sem alterar os demais campos suportados. A primeira suíte mostrou duas expectativas antigas; ambas foram ajustadas. Na repetição, teste focal e suíte (`horizon-engine`: 115 aprovados), fmt, gate 105 nomes e `git diff --check` passaram. Sem prova Java ou shutdown/restart integral; B4/B5 continuam parciais.

- **Pickup de XP-orb merged em 2026-12-03:** a referência `main` decrementa `Count` um por `playerTouch` e dá `ExperienceOrb.points()` por unidade; o destino removia o orb inteiro e entregava `value × count`. Store agora mantém a identidade e count restante até o último pickup. Testes verificam dois pickups de valor 3 para um orb merged `Count=2`; a fixture vertical salva o `Count=1` intermediário de orb valor 13, consome a unidade final e comprova ausência de ressurgimento após reopen. Testes focados, 115 testes engine, fmt, gate de 105 nomes e `git diff --check` passaram. Sincronização por protocolo/cliente Java não é provada; B4/B5 seguem parciais.

`main` é o servidor funcional de onde se extraem owners, regras, dados e protocolos que já existem. Em cada tarefa, primeiro localizar o comportamento real na `main`, depois portar/adaptar sua unidade server-side para o owner de `BorizonV26.3`. Só escrever outra implementação quando a unidade não puder ser isolada sem carregar o client, ou quando o runtime atual tiver contrato diferente. Mesmo nessas situações, usar a implementação da `main` como especificação e comparar resultados. Não substituir uma implementação ampla da `main` por uma versão simplificada só para avançar mais rápido.

## 2. Como portar blocos grandes com cuidado

### 2.1 Classificação obrigatória por unidade

Antes de mover cada módulo, função ou conjunto de dados, registrar no PR/tarefa:

1. **Comportamento vanilla** que será entregue, owner e callsites concretos na `main`.
2. **Estado na branch alvo:** owner equivalente, ponto de entrada atual, lacuna e consumidores em `BorizonV26.3`.
3. **Classificação do material da referência:**
   - `REUSE`: lógica/data neutra já compatível; portar com alterações mínimas e testes.
   - `ADAPT`: lógica server-side válida, mas ligada a tipos, RNG, acesso ao mundo, eventos ou persistência diferentes.
   - `EXTRACT`: código útil dentro de módulo/crate misto; separar a unidade pura e suas dependências antes de integrá-la.
   - `REIMPLEMENT-CONTRACT`: somente quando a fronteira não puder ser extraída com segurança; seguir o comportamento e os fixtures da `main`.
   - `EXCLUDE-CLIENT`: renderer, GPU, janela, input local/prediction, UI, playback de áudio, câmera, mesh, animação puramente visual, launcher e façades que dependem do `Game` misto.
4. Imports transitivos, tipos compartilhados, features e crates afetados. Nomes/pastas não provam que algo seja client-only ou server-safe.
5. Tradução para os contratos locais: dimensão/chunk/ticket, autoridade serializada, ordem de tick/callback, RNG e seed, evento, codec, persistência, erro e shutdown.
6. Fixtures/oráculo, testes unitários e de integração necessários antes e depois de ligar o código ao runtime.

### 2.2 Regras de adaptação

- Manter uma única fonte de verdade para cada estado mutável. Não manter duas versões paralelas da mesma regra vanilla.
- Reutilizar `horizon-world`, `horizon-protocol`, `horizon-server-files` e `horizon-core` quando forem o owner adequado; ampliar ou dividir esses crates só para criar fronteira server-safe clara.
- Se o código da `main` importar `Game`, `WorldRenderer`, streaming de mesh ou outro agregado misto, não copiar a fachada. Extrair a menor unidade server-side e substituir os serviços client por interfaces do engine.
- Preservar identidade e ordem: seed/RNG, dimensão, coordenadas negativas, ordem de eventos, IDs, state IDs, components e campos NBT desconhecidos.
- Toda operação de gameplay deve respeitar o owner do tick e os tickets. Não carregar chunk implicitamente para satisfazer colisão, AI, callback ou interação.
- Persistência, protocolo e runtime fazem parte da mesma tarefa vertical quando a regra altera estado que precisa sobreviver a desconexão ou ser observado pelo cliente.
- Uma rotina isolada ou API existente não conta como recurso migrado enquanto não estiver chamada pelo owner real do runtime.
- Não aumentar `DataVersion`, anunciar um componente ou aceitar uma ação do cliente quando o engine ainda não consegue preservar/aplicar sua semântica.

### 2.3 Estrutura sugerida para cada tarefa de código

Cada tarefa deve ser pequena o suficiente para revisão, mas terminar numa fatia verificável:

`referência main → fixture/oráculo → owner server-safe local → ligação ao tick/sessão → persistência e pacotes aplicáveis → teste de regressão → gate server-only`.

Para tarefas que portam código grande, dividir por owner e família de comportamento, não por arquivo copiado. Fazer cópias grandes somente quando todos os imports do arquivo já forem server-safe e a comparação provar que aquela unidade é realmente autônoma.

### 2.4 Procedimento para reaproveitar áreas grandes da `main`

O objetivo é **transportar o máximo possível do comportamento que já funciona**, não reconstruir sistemas do zero. A unidade de migração pode ser um conjunto grande de módulos, desde que sua fronteira seja comprovada. Para cada bloco escolhido, o agente deve executar esta sequência e deixar os resultados no próprio PR/roadmap:

1. **Escolher um owner funcional completo**, por exemplo `horizon-world/src/level`, movimento/colisão ou persistência. Registrar o caminho da implementação na `main`, os testes próximos e os callsites que a alcançam. Não começar por um arquivo isolado sem saber quem o chama.
2. **Comparar fonte e destino antes de editar.** Para cada arquivo/módulo candidato, registrar `idêntico`, `ausente`, `divergente` ou `misto`. Arquivo idêntico não é reescrito. Arquivo server-safe ausente/divergente é o principal candidato a porte. Módulo misto vira uma lista de símbolos e imports a separar.
3. **Traçar o fecho de dependências do bloco.** Seguir tipos, traits, dados gerados, features e chamadas até seus owners. Se a cadeia termina em crates neutros (`horizon-world`, `horizon-protocol`, `horizon-core`, `horizon-server-files`), portar o conjunto inteiro pode ser mais seguro que reimplementar. Se chega a `Game`, renderer, input, UI, GPU ou estado visual, desenhar primeiro uma interface server-owned e portar o núcleo por trás dela.
4. **Preservar o algoritmo e adaptar somente as bordas.** Manter fórmulas, ordem dos callbacks, seleção/RNG, validações, semântica de erro e fixtures da `main`. Adaptar os acessos externos para os owners de `BorizonV26.3`: `ResidentDimension`/`LevelAccess`, tickets, tick serializado, stores, DataFixer, persistência e codecs 26.3. Não substituir um algoritmo real por aproximação para fazer o build passar.
5. **Mover o bloco de modo rastreável.** Quando o módulo inteiro for puro/server-safe e sua dependência também couber no engine, copiar/adaptar o conjunto relacionado e seus testes é preferível a traduzir trechos manualmente. Quando houver mistura, extrair os tipos/funções server-side para o crate apropriado e deixar fachadas client fora do grafo. Não copiar `Game`, `dedicated.rs`, `Hub` ou `streaming` inteiros só porque contêm a chamada necessária.
6. **Ligar pelo owner real e provar a jornada vertical.** Adicionar chamada a partir do tick/sessão/mundo real, atualizar protocolo e save quando aplicável, testar antes/depois e rodar o gate de dependências. Um clone de módulo sem callsite não conta como migração.

O artefato mínimo por bloco é uma ficha `origem → destino` com: arquivos reutilizados; arquivos novos/alterados; dependências mantidas/excluídas; adaptação de contrato; testes/fixtures; resultado de `fmt/check/test/gate`; limitações. Isso permite que outro agente retome o próximo bloco sem repetir a auditoria ou adivinhar a intenção.

**Regra de decisão:** se a unidade e todo seu fecho forem server-safe, portar a área funcional em bloco; se apenas parte for server-safe, extrair sua fronteira e então portar em bloco; só reimplementar quando a separação for insegura ou os contratos forem incompatíveis, sempre mantendo a `main` como oráculo. A palavra “client” no caminho não decide a classificação; o grafo e os callsites decidem.

## 3. Mapa de reaproveitamento e fronteiras

| Área | Referência principal em `main` | Base/destino em `BorizonV26.3` | Ação prevista e fronteira |
|---|---|---|---|
| NBT, Anvil, DataFixer, saved data | `crates/horizon-world/src/{region.rs,datafix/,world_saved_data.rs,world_runtime.rs}` | `crates/horizon-world/src/` e `horizon-engine/src/world_runtime.rs`, `player_data.rs` | **REUSE/ADAPT** codecs e transforms existentes; migrar a orquestração de abertura, dirty tracking, unload e flush. Não criar outro backend de região. |
| Mutações, ticks e blocos | `crates/horizon-world/src/level/{update,redstone,tick,ticks,pistons,place,interact}.rs`, `block_entities.rs` | `horizon-world/src/level/` e dispatcher de `horizon-engine/src/play.rs` | **REUSE/ADAPT** `LevelAccess`/`Behaviours`; concluir ordem transacional e conectar tickers/efeitos. Não portar visualização de bloco. |
| Movimento e colisão | `crates/horizon-world/src/{world_movement.rs,entity_move.rs,movement_properties.rs,block_collision*,entity_fluid*,block_landing.rs}` | `horizon-world/src/` e `horizon-engine/src/{play_collision.rs,play.rs}` | **REUSE/ADAPT/EXTRACT** matemática e contratos; adaptar `CollisionWorld`, chunks residentes, contextos e resposta protocolar. Excluir prediction/input do cliente. |
| Saúde, dano e comida | `crates/horizon-world/src/{living_health.rs,living_hurt.rs,living_damage.rs,damage_source.rs,player_food.rs,active_effects.rs}` | `horizon-world/src/` e `horizon-engine/src/{survival.rs,status.rs,play.rs}` | **REUSE/ADAPT** regras e fórmulas, integrando atributos/equipamento, tick, death/respawn e pacotes. Não manter cálculo paralelo simplificado. |
| Inventário, equipamento, itens e loot | `crates/horizon-world/src/{player_inventory.rs,player_equipment.rs,item_use*,item_durability.rs,simple_container.rs,loot.rs}` | `horizon-engine/src/{inventory.rs,crafting.rs,play.rs}` e APIs de `horizon-world` | **REUSE/ADAPT** transações e regras por família; preservar componentes 26.3 e estado de menu. UI visual de inventário fica no cliente; o protocolo de container permanece no server. |
| Entidades e orbes | `crates/horizon-world/src/{entity_move.rs,entity_collision.rs,living_motion.rs,living_health.rs}`; owners de spawn/sync na `main` | padrões existentes `horizon-engine/src/{entity_ids.rs,item_entity.rs,experience_orb.rs,play.rs}` | **ADAPT/EXTRACT** allocator, index e replicação como padrão, não como MobStore pronto. Criar lifecycle genérico server-owned e conectar persistência/tickets. |
| Mobs e IA | Semântica em `crates/horizon-client/src/mobs/ai/`, `game/creatures/` e módulos de gameplay relacionados | Novos módulos server-safe em `horizon-world` ou crate de simulação server-only | **EXTRACT** regras puras, sensores, goals/brain, navegação e decisões; substituir consultas a `Game`/renderer por contexto server. Não importar crate client nem migrar animações. |
| Dimensões, tickets e portais | `crates/horizon-world/src/{dimension_type.rs,level/portal.rs,level/portal_travel.rs,ticket_levels.rs,worldgen/}`; orquestração em `horizon-client` | `horizon-world/src/` e owner multi-level novo no `horizon-engine` | **REUSE/ADAPT** registries, worldgen, tickets e semântica de travel; extrair transação da viagem/respawn sem trazer streaming gráfico. |
| Rede e sessões | codecs em `crates/horizon-protocol`; `crates/horizon-client/src/lan/{conn,hub,chunks,playerdata}.rs` como referência | `horizon-protocol` e `horizon-engine/src/{status.rs,login.rs,play.rs}` | **REUSE** codecs existentes; **EXTRACT/ADAPT** admission, inbox, owner por jogador, encoding de chunks e envio. Não duplicar framing nem importar hub agregado. |
| Streaming e iluminação | `crates/horizon-client-render/src/streaming/` e chamadas dedicadas na `main` | `horizon-world` (worldgen/luz/tickets) e workers headless do engine | Extrair geração, iluminação, readiness e lifecycle de chunk. **EXCLUDE-CLIENT** meshing, LOD, upload GPU e scheduler visual. |
| Recursos e registries | Exporters server-side e reports de `horizon-prepare`; loaders usados por `horizon-world` | `tools/server-data/`, `horizon-engine/src/resources.rs` | Reproduzir bundle somente com dados necessários ao gameplay/worldgen/datafix. Diferenciar dados enviados ao cliente de dependência client do engine. |

### 3.1 Inventário de cobertura para o aceite final

Este inventário impede que a migração seja considerada pronta só porque login, movimento básico e quebra/colocação funcionam. A UI que desenha estes sistemas pertence ao cliente; estado autoritativo, persistência e pacotes pertencem ao servidor.

| Família | Conteúdo server-side a cobrir | Contrato principal |
|---|---|---|
| Ciclo de mundo | tick global, dia/noite, weather, gamerules, dificuldade, spawn, world border, spawn chunks, random/scheduled ticks, POI e estado por dimensão | Owner por dimensão; ordem determinística; chunks sem ticket não simulam; salvar e reabrir estado. |
| Blocos e redstone | updates/vizinhos, fluids, redstone, pistons, block entities/tickers, explosões, fogo, crescimento/random tick, drops e callbacks | `LevelAccess`/`Behaviours`; mutações transacionais pelo tick; replicar depois do commit. |
| Jogador e sobrevivência | movimento, colisão, modos, atributos, dano, comida, efeitos, morte/respawn, interação, combate e regras vanilla | Pacote do cliente é intenção; persistir playerdata e sincronizar correções/eventos. |
| Itens e menus | stacks/componentes 26.3, inventário/equipamento, uso, durabilidade, loot, crafting, receitas/unlocks, menus e transações de clique | Codec de stack único; state-id/cursor server-owned; preservar componentes desconhecidos. |
| Entidades | itens/orbes, mobs, spawn natural/spawner/estrutura, AI, colisão/dano/loot, projéteis, veículos/montarias e entidades interativas com comportamento vanilla | Owner por dimensão/chunk/UUID; tick sob ticket; tracking por observador; EntityStorage vanilla. |
| Dimensões e worldgen | Overworld/Nether/End, biomas/estruturas, seed, portais/gateway, troca de dimensão, respawn e regras/ticks independentes | Dimension key preservada; transição atômica entre owners; dados e tickets separados. |
| Progresso e dados globais | advancements, estatísticas, recipe book, scoreboard/teams, maps, raids, boss events e POI que afetem gameplay | Escopo de persistência identificado (jogador/mundo/dimensão), formato vanilla e sincronização de deltas. |
| Protocolo e comandos | status/login/configuration/play, chat e comandos, command tree/sugestões, console/admin vanilla incluídos no escopo | `horizon-protocol` como fonte dos codecs; validação/execução no server; sem UI ou fachada `Game` mista. |

Converter cada linha para `pass / partial / unsupported / unverified` na matriz A1. O aceite final exige evidência em todas as famílias aplicáveis ou uma exclusão de escopo explícita; compilar, carregar chunks ou mostrar um comando não fecha uma família.

## 4. Backlog priorizado em tarefas

Estimativas M/L/XL descrevem tamanho/risco relativo, não duração. As tarefas formam dependências: não pular contrato/persistência para adicionar comportamento em `play.rs` diretamente.

### Fase A — Baseline e infraestrutura para extração

#### A1. Matriz de cobertura por owner e callsite — M

- **Referência:** `main` dedicada: `crates/horizon-client/src/game/{dedicated.rs,levels.rs,world_loading.rs,saving.rs,autosave.rs}`; regras correspondentes em `horizon-world`.
- **Destino:** roadmap e esta tabela de tarefas.
- **Fazer:** para cada sistema, registrar a jornada vanilla, callsite da `main`, símbolo/dado server-safe, owner local, status (ligado/isolado/ausente) e evidência. Registrar também diferenças conhecidas da própria `main`. A matriz deve comparar arquivos e símbolos compartilhados nos dois checkouts e apontar explicitamente quais áreas são iguais e devem ser aproveitadas sem retrabalho.
- **Entregável:** tabela versionada `sistema | origem/callsite | destino/owner | classificação | contrato a adaptar | dependências | testes | estado | evidência`. Uma linha por unidade de comportamento, não uma linha por crate.
- **Aceite:** nenhum sistema marcado concluído por presença de arquivo; cada lacuna das fases B–G aponta para uma entrada da matriz; cada porte amplo tem lista do fecho de dependências; `main` segue sem alterações.

#### A2. Gate repetível de fronteira server-only — S, concluído parcialmente

- **Referência/destino:** `.github/workflows/server-only.yml` e `tools/check-server-only-deps.py`.
- **Já existe:** gate transitivo com features/alvos e workflow de fmt, testes, build e preflight.
- **Falta:** observar execução hospedada; adicionar gate de bundle/recurso server-only quando o preparador reproduzível estiver pronto; garantir que novas dependências de build também sejam classificadas.
- **Aceite:** CI verde no commit atual e em mudanças posteriores; bundle e binário não incluem assets visuais sem consumidor server.

#### A3. Fixtures e harness de comparação 26.3 — L

- **Referência:** dados e comportamentos oficiais do servidor 26.3 e implementações em `main`.
- **Destino:** `crates/horizon-world/tests/`, `crates/horizon-engine/tests/` e `tools/server-data/`.
- **Fazer:** estabilizar fixtures de NBT, registries, chunks, pacotes, inventário e traces de tick; registrar versão/seed/config; definir diffs semânticos e tolerâncias numéricas.
- **Aceite:** uma fixture reproduzível por contrato portado, sem depender de arquivos temporários pessoais; comparação identifica divergência e não apenas sucesso de parse.

### Fase B — Owner único, sessão, mundo e persistência recuperável

#### B1. Consolidar o owner de mundo e o tick global — XL

- **Referência:** `main/crates/horizon-client/src/game/dedicated.rs`, `levels.rs`, `lan/hub.rs`, `lan/hub/guest.rs`, `lan/io_pool.rs`.
- **Destino:** runtime server-owned em `horizon-engine/src/` usando `LocalWorldRuntime`, `ResidentDimension`, `LevelAccess` e `Behaviours`.
- **Fazer:** consolidar estado mutável compartilhado, inbox bounded de rede, admissão e execução de eventos num tick global; remover dependência de tick privado por sessão onde ainda houver. Manter orçamento, ordem e timeout equivalentes à referência.
- **Aceite:** duas sessões alteram o mesmo mundo pelo mesmo owner/tick; pacote de uma sessão não muta estado fora do tick; shutdown encerra sessões e workers sem deadlock.

#### B2. Fechar load/save de chunks e DataFixer no caminho vivo — L

- **Referência:** `main/horizon-world/{region.rs,datafix/,world_runtime.rs,world_saved_data.rs}` e `main/horizon-client/src/game/{world_loading.rs,saving.rs}`.
- **Destino:** `horizon-world/src/{region.rs,datafix/,world_runtime.rs}` + `horizon-engine/src/{world_runtime.rs,play.rs}`.
- **Fazer:** rastrear um chunk de abrir região até carregar, gerar/alterar, marcar dirty, salvar, fechar/reabrir; aplicar DataFixer correto por tipo antes de declarar DataVersion atual. Preservar tags desconhecidas e suportar coordenadas negativas/`.mcc` conforme codec.
- **Aceite:** round-trip semântico de chunk atual/antigo e block states/ticks/heightmaps/luz cobertos; teste de restart reabre alterações; falha de escrita é visível ao processo e recuperável.

#### B3. Fechar persistência de player e sessão — L

- **Referência:** `main/crates/horizon-client/src/lan/playerdata.rs`, `game/native_player_state.rs`, `game/saving.rs`; codecs de player em `horizon-world`.
- **Destino:** `horizon-engine/src/player_data.rs`, `play.rs`, `inventory.rs` e owners server-safe.
- **Fazer:** auditar todos campos 26.3 usados no escopo (posição/dimensão, rotação, inventário/componentes, slot, health/food/XP, efeitos, respawn, abilities e dados globais necessários); portar leitura/escrita sem apagar desconhecidos.
- **Aceite:** desconectar/reconectar e restart mantêm estado declarado; migração antiga é idempotente; não salvar entidades/sessão em diretório improvisado distinto do formato vanilla sem decisão documentada.

#### B4. Tickets, atividade e unload/reload — XL

- **Referência:** `main/horizon-world/src/ticket_levels.rs`, `main` streaming e owners de chunk.
- **Destino:** `horizon-world` tickets/runtime residente e dispatcher headless em `horizon-engine`.
- **Fazer:** definir tickets de view/simulation/entity-ticking; gerar/carregar só áreas permitidas; parar ticks ao perder ticket; descarregar após flush sem perder estado; reabrir sem duplicar entidades.
- **Aceite:** jogador anda para fora da região inicial e recebe chunks continuamente; chunks fora do alcance deixam de tickar; ciclo load→ticket→unload→reload não duplica nem perde dados.

#### B5. EntityStorage vanilla e round-trip de entidades suportadas — XL

- **Referência:** `main/crates/horizon-client/src/save.rs::{load_entities,save_entities}` e `main/crates/horizon-client/src/game/{persist.rs,saving.rs}`; codificação vanilla em `main/crates/horizon-client/src/entity_nbt.rs` e `entity_nbt/orb.rs`.
- **Destino:** armazenamento genérico `entities/r.X.Z.mca` no `horizon-world::WorldDimension`; codecs server-only e lifecycle no `horizon-engine`.
- **Fazer:** salvar entidades por chunk em região Anvil separada dos blocos, aplicar `DataFixer` de `EntityChunk`, carregar no lifecycle de chunk e salvar ao autosave/shutdown/unload. Serializar item e XP-orb pelos campos vanilla 26.3 e stack codec existente. Reter sem alteração entidades cujo tipo ainda não é simulado, incluindo campos NBT não modelados, para não apagá-las ao salvar entidades que o engine entende.
- **Aceite:** fixture de região entity criada pela referência carrega e reabre no destino; item/orb preserva UUID, posição, velocidade, idade, pickup/value/count e stack/components; coleta/remoção apaga o registro quando o chunk fica vazio; entidades desconhecidas sobrevivem a load/save sem perda; unload/reload não duplica entidades nem runtime IDs.

### Fase C — Movimento e sobrevivência autoritativos

#### C1. Adaptador completo de colisão para o mundo residente — XL

- **Referência:** `main/horizon-world/src/{world_movement.rs,block_collision.rs,block_collision_scan.rs,entity_collision.rs,entity_fluid.rs,entity_fluid_state.rs}`.
- **Destino:** APIs server-safe em `horizon-world` e adapter em `horizon-engine/src/play_collision.rs`.
- **Fazer:** implementar contratos requeridos pelo resolver: chunks disponíveis, formas contextuais/dinâmicas, block entities quando pertinentes, líquidos, powder snow, fronteiras e política para chunks ausentes. Não trocar por adapter estático incompleto.
- **Aceite:** fixtures cobrem bordas, formas contextuais, líquido, chunk ausente e entidades; nenhuma consulta carrega região por efeito colateral; traces de deslocamento coincidem com a referência nas tolerâncias definidas.

#### C2. Portar física e política de movimento por tick — XL

- **Referência:** `main/horizon-world/src/{entity_move.rs,movement_properties.rs,world_movement.rs,player_travel.rs}` e callsites de jogador em `main/horizon-client/src/game/`.
- **Destino:** sessão/owner de jogador no engine e kernels puros em `horizon-world`.
- **Fazer:** tratar posição enviada como intenção; portar validação de velocidade, aceleração, gravidade, colisão, step, pose, sprint/crouch e correções/teleporte com ACK. Não aceitar posição livre dentro de uma esfera como substituto da física.
- **Fatia já integrada, ainda não comprovada em cliente:** a sessão agora detecta floating usando `noBlocksAround` da referência e aplica a tolerância de 80 ticks do gravity vanilla, com exceção para Levitation, Criativo e Espectador. Próximo: portar os contratos restantes, validar a exceção por gravity/flight permitidos e provar os casos de movimento com cliente vanilla.
- **Aceite:** traces multi-tick deterministicamente validam movimento normal, queda, obstáculo, packet NaN/Inf, teleporte e fronteira descarregada; clientes observadores recebem estado coerente.

#### C3. Fluidos, escalada, voo e reações de bloco — L/XL

- **Referência:** `entity_fluid*`, `player_travel.rs`, `block_landing.rs`, owners de travel na `main`.
- **Destino:** movement/survival server-side e `horizon-world`.
- **Fazer:** completar água/lava, escadas/vinhas, nado, planagem/elytra, voo e regras de movimento; executar callbacks de pouso/contato (honey/slime/powder snow/feno/estalagmite/farmland/ovos) com eventos e efeitos protocolarmente corretos.
- **Aceite:** matriz por modo/efeito/gamerule compara posição, velocidade, dano e eventos; colisão/landing não depende de renderer ou input client.

#### C4. Dano, saúde, atributos, efeitos e FoodData — XL

- **Referência:** `main/horizon-world/src/{living_health.rs,living_hurt.rs,living_damage.rs,damage_source.rs,active_effects.rs,player_food.rs,food_storage.rs}`.
- **Destino:** `horizon-world` owners puros + `horizon-engine/src/{survival.rs,status.rs,play.rs,inventory.rs}`.
- **Fazer:** portar ordem de mitigação, armor/toughness, resistência, efeitos, atributos/equipamento, dano ambiental, exaustão, fome, regeneração, morte/respawn e sincronização. Usar fórmulas e enums da referência em vez de duplicar simplificações.
- **Aceite:** casos de dano com fontes/armadura/efeitos, FoodData e morte passam fixtures e cliente 26.3; playerdata e pacotes mantêm o mesmo estado após reconexão.

### Fase D — Blocos, ticks, block entities e inventário

#### D1. Inventário lossless e componentes 26.3 — XL

- **Referência:** `player_inventory.rs`, `player_equipment.rs`, `item_durability.rs`, codecs de stack/recipe em `horizon-world` e `horizon-protocol`.
- **Destino:** `horizon-engine/src/inventory.rs`, `crafting.rs` e tipos neutros em `horizon-world`.
- **Fazer:** inventariar componentes efetivamente usados por 26.3; preservar os desconhecidos losslessly; implementar merge/split/equipamento/durabilidade sem conversão destrutiva.
- **Aceite:** round-trip NBT↔stack↔pacote preserva componente suportado; componente não suportado é preservado ou ação recusada com segurança, nunca removido silenciosamente.

#### D2. Transações de menus e ciclo de container — XL

- **Referência:** `simple_container.rs`, container/menu owners em `main/horizon-client/src/game/` apenas como semântica; protocolo em `horizon-protocol`.
- **Destino:** state machine server-side em `horizon-engine/src/` e containers em `horizon-world`.
- **Fazer:** portar state-id, cursor, drag, shift-click, close, confirmação/rollback e regras de cada menu; separar lógica de transação da tela visual.
- **Aceite:** property tests sem duplicação/perda para clicks inválidos e concorrentes; cliente vanilla abre, usa e fecha containers persistidos com pacotes coerentes.

#### D3. Ordem de mutação, ticks e atualizações de bloco — XL

- **Referência:** `main/horizon-world/src/level/{update,tick,ticks,redstone,pistons,place,interact}.rs`.
- **Destino:** `horizon-world/src/level/` + dispatcher do tick em `horizon-engine/src/play.rs`.
- **Fazer:** comparar flags e ordem de storage→block entity→heightmap/luz→neighbor updates→scheduled/random ticks→eventos→replicação. Fechar redstone, pistons, chunk boundaries e cancelamento por unload.
- **Aceite:** fixtures de ordem e circuitos/redstone/pistons persistem e replicam; nenhum tick executa fora do chunk autorizado; cliente observa resultado vanilla.

#### D4. Runtime de block entities — XL

- **Referência:** `main/horizon-world/src/{block_entities.rs,block_entity_nbt.rs,level/}` e handlers de mundo na `main`.
- **Destino:** `horizon-world/src/block_entities.rs` e owner/tick no engine.
- **Fazer:** evoluir payload proto para instância server-side com factory/type registry, load/save, tick, inventários, remoção/movimento e sync; priorizar chest, furnace, sign, hopper e spawner em famílias explícitas.
- **Aceite:** cada tipo anunciado instancia, persiste, ticka quando necessário e sincroniza; unload/reload e quebra/movimento não duplicam inventário nem deixam ticking órfão.

#### D5. Uso de itens, durabilidade e receitas/estações — XL

- **Referência:** `item_use*`, `item_durability.rs`, `loot.rs`, recipe owners server-safe em `main/horizon-world`; menus de estação na main somente como contrato.
- **Destino:** `horizon-world` regras neutras + dispatch de ação no `horizon-engine`.
- **Fazer:** migrar famílias de uso (comida, ferramentas, arco/crossbow, escudo, tridente, spyglass/horn e demais itens escopados); recipe book/unlocks, remainders e receitas especiais; integrar crafting, furnace, brewing, smithing, anvil, grindstone, stonecutter e loom conforme inventário de 26.3.
- **Aceite:** cada ação anunciada produz consumo/durabilidade/drops/pacotes corretos; cada receita publicada pode ser executada ou explicitamente recusada; testes de conservação de stacks.

#### D6. Progresso e dados globais do jogador/mundo — XL

- **Referência:** `main/crates/horizon-client/src/game/{advancements.rs,scoreboard.rs,stats.rs,recipe_book.rs}` e owners de persistência/pacotes correspondentes; regras neutras em `main/crates/horizon-world/src/scoreboard.rs` e tipos de nível relacionados.
- **Destino:** regras neutras em `horizon-world`; owners/storage no engine; codecs em `horizon-protocol`.
- **Fazer:** classificar cada dado como por jogador, mundo ou dimensão e identificar seu arquivo vanilla; portar scoreboard/teams, advancement progress, stats e recipe book por família; ligar triggers aos eventos reais de gameplay, salvar/restaurar e sincronizar deltas. Não implementar apenas comandos que alteram estado sem lifecycle normal.
- **Aceite:** fixtures de load/save, trigger real, reconnect/restart e pacote de sincronização por família; progresso não duplica após reconexão e estado não é confundido entre jogador/mundo/dimensão.

#### D7. Árvore de comandos vanilla e console dedicado — L/XL

- **Referência:** `main/crates/horizon-client/src/game/commands/`, `game/dedicated/` e command tree/codecs em `horizon-protocol`.
- **Destino:** parser/dispatcher server-only no engine; definição/codec da árvore em `horizon-protocol`; execução usa os mesmos owners de mundo/jogador do gameplay.
- **Fazer:** inventariar comandos, permissões, argumentos e sugestões por grupo; separar parse/execução que dependem de `Game`; portar command tree, feedback e console. Cobrir comandos vanilla de administração que façam parte do escopo acordado. A UI do chat fica fora.
- **Aceite:** árvore enviada corresponde às permissões; argumentos e sugestões são testados; comando e console alteram o mesmo estado autoritativo e persistem normalmente. Listar explicitamente comandos fora do escopo.

### Fase E — Entidades, combate PvE e IA

#### E1. Owner genérico e lifecycle de entidades — XL

- **Referência:** semântica de IDs, movement, collision, tracking e persistência em `main/horizon-world` + `main` dedicated/hub.
- **Destino:** generalizar padrões de `horizon-engine/src/{entity_ids.rs,item_entity.rs,experience_orb.rs,play.rs}` sem os tratar como MobStore pronto.
- **Fazer:** owner por dimensão/chunk, UUID/ID, index espacial, spawn/remove idempotente, tick por ticket, save/load e viewer tracking.
- **Aceite:** entidades aparecem/atualizam/saem para dois clientes, sobrevivem unload/reload sem duplicação e não avançam fora do entity-ticking.

#### E2. Movimento, colisão, dano e drops de entidade — XL

- **Referência:** `main/horizon-world/src/{entity_move.rs,entity_collision.rs,living_motion.rs,living_health.rs,living_hurt.rs,living_damage.rs,damage_source.rs,loot.rs}`.
- **Destino:** kernels server-safe no world + `MobStore`/tick engine.
- **Fazer:** ligar geometria e atributos à física/dano existente; colisão mútua, knockback, dano, invulnerabilidade/cooldowns, morte e loot.
- **Aceite:** fixtures de colisão/dano/drops e cliente Java observador validam spawn→movimento→ataque→morte→remoção; PvP anterior continua correto.

#### E3. Extrair IA sem puxar o client — XL

- **Referência:** regras em `main/horizon-client/src/mobs/ai/` e `game/creatures/`; identificar cada import e callsite antes de copiar.
- **Destino:** módulos puros/server-safe em `horizon-world` ou crate de simulação dedicado.
- **Fazer:** decompor decisões em sensores, memória/brain/goals, navegação e ações; trocar consulta a `Game`, renderer, animação e input por `ServerWorldView`/comandos de entidade. Determinismo por seed/tick.
- **Aceite:** grafo não alcança client; cenário repetido com mesmo estado produz as mesmas decisões; movement/pathfinding respeita tickets, colisão e orçamento.

#### E4. Vertical slice de mob e expansão por família — XL por família

- **Ordem:** começar por Zombie (movimento/dano/target/queda/drops), depois Skeleton (ranged/projectile), Cow/Sheep (passivo/loot/breed conforme escopo), Creeper (fuse/explosion), e só então ampliar catálogo.
- **Fazer:** fechar para cada tipo definição/atributos, spawn, tick, AI, interação/dano, loot, persistência e replicação antes de iniciar o seguinte.
- **Aceite:** critérios de E1–E3 passam por tipo; publicar tabela de tipos/behaviors com `pass/partial/unsupported/unverified`. Cinco tipos não significam cobertura de todos os mobs 26.3.

#### E5. Projéteis, veículos e relações entre entidades — XL

- **Referência:** `main/crates/horizon-client/src/game/{creatures/projectile_world.rs,remote_vehicles.rs,lan_vehicles.rs,vehicle_teleport.rs}` e owners de movimento/colisão em `main/crates/horizon-world/src/`.
- **Destino:** lifecycle E1; regras de movimento/colisão em `horizon-world`; controle, tracking e persistência no engine.
- **Fazer:** portar por família o contrato completo de spawn, owner/atirador, física, colisão, dano, pickup/uso, mount/passengers, dismount, mudança de dimensão, save e tracking. Começar por projétil e barco/minecart somente após E1/E2; excluir modelo/animação/render do cliente.
- **Aceite:** fixtures validam colisão e atribuição de dano/loot; dois clientes observam spawn/movimento/remoção; restart e mudança de chunk/dimensão não perdem passageiro nem duplicam projétil.

#### E6. Spawn natural, spawners e ecologia — XL

- **Referência:** `main/crates/horizon-client/src/game/{natural_spawning.rs,spawner.rs,cat_spawner.rs,trial_spawner.rs}` e testes de phantom/drowned; dados e regras em `horizon-world`.
- **Destino:** sistema de spawning server-safe acionado pelo tick de dimensão; tickets e contagem no engine.
- **Fazer:** portar caps por categoria, dificuldade, luz/bioma/altura, distância de jogador, despawn, spawn chunks/tickets, spawners e spawns especiais; usar RNG do nível; não iterar nem carregar chunks sem ticket.
- **Aceite:** simulação seeded reproduzível por dimensão; caps globais seguem o contrato vanilla; spawn/despawn respeita dificuldade, gamerules, tickets e persistência; spawner acompanha redstone/progress/eventos.

### Fase F — Dimensões, worldgen, portais e respawn

#### F1. Owner multi-dimensional — XL

- **Referência:** `dimension_type.rs`, `ticket_levels.rs`, `worldgen/*`, `level/portal*`; orchestration de levels na main dedicada.
- **Destino:** owner multi-level em `horizon-engine`; reutilizar `ResidentDimension`/world runtime e registries de `horizon-world`.
- **Fazer:** estado, seed, regras, relógio, tickets, chunk storage e players por dimension key; remover hardcodes Overworld do fluxo PLAY.
- **Aceite:** dois jogadores em dimensões distintas; saves independentes; ticks/commands/respawn consultam dimensão correta; nenhum estado vaza entre worlds.

#### F2. Geradores Overworld/Nether/End e preparação de dados — XL

- **Referência:** `main/horizon-world/src/worldgen/`, dimension registry e exportadores oficiais server-side.
- **Destino:** `horizon-world/src/worldgen/`, `tools/server-data/`, resources loader.
- **Fazer:** comparar presets/configs e worldgen data da versão 26.3; habilitar geração real para as três dimensões e fixtures de seed; manter export sem assets gráficos.
- **Aceite:** geração determinística e estrutura/bioma/chunk comparados por fixture em cada dimensão; bundle reproduzível sem client jar/assets.

#### F3. Travel, portais, gateway e respawn — XL

- **Referência:** `main/horizon-world/src/{player_travel.rs,level/portal.rs,level/portal_travel.rs}` e callsites de transição na `main`.
- **Destino:** transação no owner de jogador/mundo do engine; codecs `Respawn`/chunks em `horizon-protocol`.
- **Fazer:** preparar destino e ticket, calcular posição segura/escala, enviar sequência protocolar, só depois liberar origem; cama/âncora/End gateway; logout/restart no destino. Decidir escopo de entidades não-player e `PLACE_PORTAL_TICKET` com teste ou limitação explícita.
- **Aceite:** Overworld→Nether→Overworld e End/gateway passam com cliente 26.3; falha no meio não perde player nem duplica sessão; destino persiste após restart.

#### F4. Estado global e ciclo de nível por dimensão — L/XL

- **Referência:** `main/crates/horizon-client/src/game/{ordered_tick.rs,weather.rs,world_update.rs,native_world_border.rs,world_loading.rs}` e `main/crates/horizon-world/src/{level/weather.rs,weather.rs,world_border.rs,world_spawn.rs,tick_data.rs}`.
- **Destino:** owner multi-dimensional F1, tick B1 e saved data em `horizon-world`.
- **Fazer:** portar time/daylight/weather, difficulty/gamerules, spawn e world border; confirmar por evidência quais estados são globais ou por dimensão; migrar ordem de tick, persistência, efeitos de gamerule e pacotes. Ligar POI/raids quando dependerem do nível.
- **Aceite:** dimensões têm o estado independente/compartilhado correto; restart preserva; gamerule altera os sistemas consumidores, não apenas seu valor salvo.

#### F5. POI, mapas, raids e dados de world features — XL

- **Referência:** `main/crates/horizon-client/src/game/{maps.rs,raids.rs,world_loading.rs,persist.rs}` e estruturas server-safe de `horizon-world`.
- **Destino:** saved data/region owners em `horizon-world`; tick e pacote no engine.
- **Fazer:** inventariar POI/dados consumidos por villagers, raids, mapas e estruturas; portar formato, DataFixer, índice espacial e lifecycle. Só criar owner após determinar se o estado é global, por dimensão ou região.
- **Aceite:** fixture vanilla carrega/salva; entidade/sistema de gameplay observa dado correto; unload/reload e restart não deixam cache divergente.

### Fase G — Fechamento e declaração de compatibilidade

#### G1. Matriz de paridade e regressão cruzada — XL

- **Fazer:** executar fixtures/traces combinados de movimento, bloco, item, mob, dimensão, inventário e persistência; fuzz protocolar/menu; verificar crash/restart/reconnect e dois clientes.
- **Aceite:** cada feature dentro do escopo tem evidência, teste e status; divergências conhecidas têm issue explícita; execução não depende do client Rust.

#### G2. Perfil operacional do servidor — L

- **Fazer:** definir carga representativa e medir tick time, CPU, RAM, chunks/tickets, jogadores, entidades e redstone; revisar abuso protocolar e limites/backpressure.
- **Aceite:** limiares publicados; sem crescimento ilimitado de fila/cache/thread; desligamento e save em carga têm resultado verificável.

#### G3. Release server-only e documentação de suporte — L

- **Fazer:** build limpa/reprodutível; confirmar grafo, bundle, inicialização sem display/GPU, conexão Java 26.3, gameplay, save/stop/reopen; documentar configuração e limitações.
- **Aceite:** todos os gates aplicáveis passam. Só então chamar o subconjunto declarado de suportado; “100% gameplay vanilla” exige conclusão de todos os sistemas incluídos no escopo, não só um login jogável.

## 5. Fila executável para a próxima etapa

Começar pelo item marcado **AGORA**. A matriz completa vem em seguida; não reabrir a auditoria de todos os sistemas antes de concluir a fatia em curso. Cada tarefa gera uma unidade revisável e atualiza o roadmap.

### T0 — Fechar B5 já iniciado (AGORA)

1. **Feito localmente:** formatar e compilar `horizon-world`/`horizon-engine`; ligar leitura ao login/respawn e ao streaming antes de transmitir o chunk; ligar escrita ao autosave e save final.
2. **Feito localmente:** suportar item/orbe, preservar campos NBT não modelados e compounds de entidade desconhecida; `Age` negativo permanece signed; o root do entity chunk também retém tags desconhecidas; a ordem de gravação dos itens é determinística.
3. **Feito localmente:** fixture de região com coordenada negativa cobre entidade opaca, reopen, retenção de campo do root e remoção de registro vazio; teste focado do codec de orbe cobre rotação, health, fall distance, campo customizado e idade negativa.
4. **Falta para fechar B5:** helpers compartilhados pelos wrappers `reconcile_player_chunks`/`ensure_entity_chunk_loaded` são exercitados sem bundle com mapa de tickets e resolvers sintéticos; o teste fecha/reabre `LocalWorldRuntime` e restaura o XP-orb persistido. Ainda faltam uma instância `PreparedPlayWorld` com resources oficiais, sessão Java para salvar/reabrir e coletar entidade, e shutdown/flush/restart integral do servidor. As regressões engine/world cobrem falha/retry, save-before-park, remoção pós-park e reopen do entity record. B4/B5 seguem parciais: mobs e outros tipos ainda não são simulados.
5. Não alterar `main` nem publicar release.

### T1 — Fechar matriz A1 e dependências

1. Percorrer o inventário da seção 3.1 e preencher `pass / partial / unsupported / unverified` com callsites reais nas duas árvores.
2. Para cada linha parcial, apontar entrada no engine alvo, owner/regra correspondente em `main` e dependências em B1–F5.
3. Classificar unidades como `REUSE / ADAPT / EXTRACT / REIMPLEMENT-CONTRACT`; marcar módulos neutros já equivalentes para não os reescrever.
4. Atualizar a estimativa apenas com evidência nova e critérios do roadmap; se não houver calibração, manter a medição atual e declarar que não foi recalculada.

**Saída obrigatória de T1:** deixar um backlog rastreável em que cada unidade reutilizável da `main` tenha exatamente uma ação primária (`já equivalente`, `portar em bloco`, `extrair fronteira`, `adaptar contrato` ou `não usar`) e uma dependência explícita. Não gerar uma lista de milhares de arquivos sem owner/callsite; agrupar por jornada que possa ser validada.

### T2 — Criar harness diferencial A3

1. Preparar fixtures de chunk/entity chunk/playerdata, stack, movimento, bloco e pacote com versão 26.3, seed, registries e origem documentados.
2. Comparar estruturas semanticamente; normalizar somente campos variáveis justificados. Não normalizar IDs, ordem, RNG ou tags desconhecidas sem motivo registrado.
3. Tornar cada fixture executável por teste Cargo focado sem compilar cliente/renderer.

### T3 — Fechar fundamentos B1–B4

1. B1: mapear ownership/ordem atual do PLAY; mover mutações de pacote para inbox bounded e tick único sem alterar semântica de gameplay nesta primeira mudança.
2. B2/B3: completar round-trip de chunk/player, salvamento atômico, preservação de tags e propagação de erro.
3. B4: implementar tickets separados de view/simulation/entity-ticking e envio além do 3×3; unload/flush/reload sem perda nem duplicação.
4. Só depois testar fluxo contínuo com dois clientes Java e medir throughput/RAM.

### T4 — Completar gameplay segundo dependências

1. C1–C4: collision adapter → física/tick → fluidos/landing → dano/efeitos/FoodData.
2. D1–D7: stacks/componentes → transações de menu → ticks/mutações → block entities → uso/receitas → progresso/dados globais → command tree/console.
3. E1–E6: lifecycle → combate/colisão → extração de AI → vertical slices → projéteis/veículos → spawn/ecologia.
4. F1–F5: owner multi-dimensão → geradores → travel → ciclo/estado do nível → POI/mapas/raids.
5. G1–G3: regressão cruzada, carga e release somente após os owners estarem integrados.

Fixtures de fases posteriores podem ser preparadas em paralelo; gameplay só é marcado concluído após suas dependências e aceite. Não adicionar mobs, estações ou portais isoladamente direto em `play.rs`.

### T5 — Portar grandes áreas reutilizáveis sem reescrever — execução recorrente

Esta tarefa acompanha cada bloco B–F; não é uma nova camada de abstração nem uma autorização para copiar a árvore client.

1. **Primeira onda — `horizon-world` server-safe:** comparar por diretório as implementações de mundo já existentes nos dois checkouts. Aproveitar módulos iguais; portar famílias divergentes/ausentes de colisão, movimento, dano/efeitos, itens, mutações/ticks, loot e worldgen junto com testes e dados requeridos. Adaptar os pontos de acesso ao mundo residente e manter as interfaces públicas mínimas. Não manter duas fórmulas para a mesma regra.
2. **Segunda onda — sessão e persistência da `main`:** usar `game/dedicated`, `game/saving`, `game/world_loading`, `lan/hub` e `lan/playerdata` como especificação de fluxo; extrair em owners do engine os contratos de tick, login/admission, chunk encoding, save/autosave, playerdata e shutdown. O porte é do fluxo server, não das fachadas `Game`/UI.
3. **Terceira onda — sistemas sob `horizon-client` que são gameplay:** para IA/mobs, comandos e travel, começar pelos módulos puros/handlers de domínio e seguir seus callsites até `Game`. Substituir somente consultas e mutações da fachada por `ServerWorldView`/contexto server; manter as decisões e regras da referência. Cada família de mob/estação/portal só entra após os owners compartilhados de entidade, ticks, inventário e dimensão estarem prontos.
4. **Quarta onda — remoção física do client:** só depois que nenhum callsite server dependa do agregado original, verificar o grafo do binário e retirar crates/recursos. A remoção do crate não é pré-requisito para começar a portar uma unidade; a prova de inalcançabilidade é o critério para removê-lo.
5. **Para cada onda:** selecionar um corte independente que possa terminar em integração real; registrar exatamente o que foi copiado/adaptado, não apenas “analisado”; executar as verificações focadas e atualizar a matriz. Se o bloco for grande demais, dividi-lo por owner/contrato (ex.: persistência de entity chunk, depois codecs/tick de item, depois mobs), nunca por conveniência de arquivo.

**Critério de sucesso da abordagem:** mais lógica da `main` passa a ser chamada pelo runtime de `BorizonV26.3`, enquanto o grafo final continua sem dependências proibidas. Menos linhas novas não é por si só sucesso, e copiar muitos arquivos sem integração também não.

## 6. Ordem estratégica resumida

1. **T0/B5**: terminar a persistência de entidades já em andamento e fechar a integração com tickets/unload.
2. **T1/A1 + T2/A3**: produzir a matriz origem→destino e fixtures/oráculo, distinguindo código idêntico do que precisa ser portado.
3. **B1 → B2/B3 → B4**: owner/tick, persistência e tickets; sustentam os ports grandes seguintes.
4. **C1 → C4 + D3**: adaptar owners de colisão, movimento, survival e mutações a partir das áreas server-safe da `main`.
5. **D1 → D7**: fechar a lógica de inventário/menu/itens/progresso/comandos; portar por sistemas completos e preservar componentes 26.3.
6. **E1 → E6**: lifecycle comum e depois famílias de entidades, AI, mobs, veículos/projéteis e spawning.
7. **F1 → F5**: owner multi-dimensão, geração, travel e dados de nível.
8. **G1 → G3**: paridade, operação e suporte declarado.

Em cada etapa, a atividade padrão é procurar primeiro o owner existente na `main` e portar o bloco server-safe correspondente. Escrever uma segunda implementação só se a ficha origem→destino explicar por que o código não pode ser reaproveitado.

## 7. Critérios comuns de aceite por tarefa

Uma tarefa só fecha quando todos os itens aplicáveis forem registrados:

- [ ] Callsite e regra vanilla identificados na `main`; diferença da própria referência registrada.
- [ ] Imports/dependências da unidade examinados; nenhum crate/código client proibido alcançável pelo engine.
- [ ] Contrato local de estado, tick, ordem, RNG, tickets, erro e protocolo definido.
- [ ] Teste unitário determinístico e fixture cobrindo casos-limite relevantes.
- [ ] Integração ao owner real comprovada; teste de save/load e replicação quando aplicáveis.
- [ ] Não há regressão em jornada anterior; formatter/check/testes focados e gate server-only passam.
- [ ] Roadmap atualizado com commit, comandos executados, resultado e lacunas não resolvidas.
- [ ] Não foi alterada `main`; sem alegação de paridade apoiada apenas em compilação ou existência de símbolo.

## 8. Restrições explícitas e assuntos que precisam de evidência

- Não portar `horizon-client`, `horizon-client-render`, `horizon-client-input`, renderer, UI, GPU, mesh jobs, playback de áudio, camera, launcher, nem o agregado `Game` para o binário.
- Não tratar o sistema de mods/plugins antigo como dependência do servidor vanilla; plugin API é outro objetivo e não entra nesta migração do engine vanilla.
- Não descartar código/data só porque está em crate com “client” no nome. Extrair o consumidor server-side primeiro e provar o grafo depois.
- `main` é uma referência funcional, mas não se presume paridade total dela com vanilla em todo recurso. Casos conhecidos sem suporte também devem ser marcados.
- O estado detalhado, estimativa e sucesso de testes vêm do roadmap atualizado. Se o HEAD mudar, atualizar a linha de base deste plano; não deixar números de commits anteriores como se fossem atuais.
