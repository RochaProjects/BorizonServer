# Matriz de cobertura server-only (A1)

Estado por sistema do gameplay vanilla 26.3 server-side na branch
`BorizonV26.3`, com origem na `main` (somente leitura), destino/owner local,
classificação de porte e evidência. Regras:

- Estado é `pass`, `partial`, `unsupported` ou `unverified`. Presença de
  arquivo/módulo não é evidência; só sai de `partial` com regra autoritativa,
  estado/salvamento, pacotes observáveis e casos-limite cobertos por teste e,
  quando há rede, por prova de protocolo/cliente.
- O port ledger da `main` (`tools/port_ledger.py`, skill vanilla-parity) é
  pista para achar owner/callsite e lacunas, não veredito: conferir o método
  vanilla e a fn Rust antes de mudar qualquer coisa.
- Atualizar esta tabela junto com a evidência de cada fatia; a estimativa
  global (~40% ±5, 2026-12-03) só muda com recalibração registrada no roadmap.

Atualizado em 2026-12-23 com as provas do bloco da manhã (base compilando,
resources oficiais, servidor release subindo e restart sem jogador).

| Sistema | Origem/callsite na `main` | Destino/owner na 26.3 | Classificação | Contrato a adaptar | Dependências | Testes/evidência | Estado |
|---|---|---|---|---|---|---|---|
| Fronteira server-only (gate/CI) | workflow e `tools/check-server-only-deps.py` da referência | `tools/check-server-only-deps.py`, `.github/workflows/server-only.yml` | REUSE | grafo transitivo sem client/render/GPU/UI | — | gate verde local e na fila da CI em 2026-12-23 | partial |
| STATUS + LOGIN offline + CONFIGURATION | `horizon-client/src/lan/` (hub/conn) como referência | `horizon-engine/src/{status,login,registry_sync}.rs`, codecs em `horizon-protocol` | REUSE/EXTRACT | admission, registries sincronizados, perfil offline | resources oficiais | teste de login/configuration sobre conexão local; STATUS 26.3 respondido em release | partial |
| LOGIN online (Mojang) | referência dedicada da `main` | `horizon-engine/src/login.rs` (`OnlineAuthenticator`) | ADAPT | RSA, hash de sessão, `hasJoined`, criptografia | rede externa | sem prova com conta real; offline basta para o marco jogável | unverified |
| Sessão PLAY e tick do jogador | `lan/hub.rs`, `game/dedicated.rs` | `horizon-engine/src/play.rs` | EXTRACT | owner por jogador, inbox, ordem de tick, shutdown | B1/B3 | probe protocolar offline em 2026-12-23: LOGIN + CONFIGURATION (32 registries) + PLAY com login, posição e chunks; rejoin imediato após desconexão abrupta reproduzido travando na preparação de chunks (cache de pacotes limpo na saída do último jogador, pipeline marcando os chunks como entregues) e corrigido reemitindo o payload retido, com teste de regressão; depois da correção: entrar → sair → reentrar no mesmo servidor, `stop` limpo com sessão ativa e restart com rejoin e playerdata salvo, tudo provado por probe em release | partial |
| Worldgen Overworld e preparação de chunks | `crates/horizon-world/src/worldgen/` | `horizon-world/src/worldgen/`, `PreparedPlayWorld` no engine | REUSE/ADAPT | tickets, readiness, luz, streaming headless | resources oficiais | bundle oficial gerado/validado; mundo gerado e salvo em release; testes oficiais de spawn view e de mineração/movimento verdes em release em 2026-12-23 (antes: spawn view estourando o timeout de preparação nesta VM e mineração/movimento travando sem falhar — poll de preparação mais espaçado, teste alinhado ao streaming por tick da sessão, piso do fixture de loot ampliado e timeouts de leitura nos clientes pipe para travar virar falha rápida); streaming em mundo novo com view-distance 10 reproduzido travando em ~100 chunks (regeneração infinita de protos de chunks prontos consumindo o orçamento de terreno) e corrigido restringindo o trabalho de terreno aos protos que a fronteira ainda lê, com teste de regressão e diagnóstico `BORIZON_CHUNK_DEBUG=1`; depois da correção a view completa foi entregue e o pipeline zerou (probe protocolar em release nesta VM); streaming seguindo o movimento provado em 2026-12-23 com probe andando para leste por ~320 blocos: centro de cache acompanhou chunk a chunk, chunks novos entregues continuamente e chunks atrás esquecidos, sem correções de movimento | partial |
| Persistência de chunk/player e DataFixer | `horizon-world/src/{region.rs,datafix/,world_runtime.rs}` | `horizon-world`, `horizon-engine/src/player_data.rs` | REUSE/ADAPT | round-trip sem perda, dirty tracking, flush/unload | B2/B3/B4 | restart sem jogador provado; `datafix-tables.json` passou a ser exportado no bundle em 2026-12-23 (exporter portado da `main`, bundle de teste regenerado e testes de datafix verdes com as tabelas presentes), destravando upgrade pré-1.13; round-trip completo com jogador pendente | partial |
| EntityStorage (item/XP-orb) | `horizon-client/src/{save.rs,entity_nbt.rs}` como oráculo | `horizon-engine/src/{entity_persistence,item_entity,experience_orb}.rs` | ADAPT | save-before-park, retry, restore idempotente, `PickupDelay` assinado | tickets | testes de store/fixture vertical; sync do pickup parcial fechado para o coletor em 2026-12-23 | partial |
| Animação de coleta para observadores | broadcast na `main` | evento `TakeItem` na fila compartilhada de eventos de nível (`play.rs`) | EXTRACT | evento `TakeItemEntity` para observadores que conhecem a entidade; coletor recebe direto e não repete | sessão PLAY | teste oficial em 2026-12-23: observador recebe `TakeItemEntity` do item coletado por outro e o coletor não recebe duplicado; orb usa o mesmo evento | partial |
| Movimento e colisão do jogador | `horizon-world/src/{world_movement,entity_move,block_collision*}.rs` | `horizon-world`, `horizon-engine/src/play_collision.rs` | REUSE/ADAPT/EXTRACT | física autoritativa, pose, fluidos, queda/aterrissagem | chunks residentes | fatias com testes; validação completa por modo/regra pendente | partial |
| Sobrevivência (dano/fome/efeitos) | `horizon-world/src/{living_*,player_food,active_effects}.rs` | `horizon-world`, `horizon-engine/src/survival.rs` | REUSE/ADAPT | atributos, equipamento, morte/respawn, pacotes | movimento | fatias básicas; famílias completas pendentes | partial |
| Inventário, itens e componentes | `horizon-world/src/{player_inventory,player_equipment,item_use*}.rs` | `horizon-engine/src/inventory.rs`, `horizon-world` | REUSE/ADAPT | codec de stack lossless, componentes 26.3, transações | menus | inventário básico e drops; uso por família incompleto | partial |
| Crafting, receitas e estações | regras em `horizon-world`, menus na referência | `horizon-engine/src/crafting.rs` | ADAPT | receitas/remainders, smithing/brewing/cooking/anvil etc. | block entities, menus | crafting base; estações em geral ausentes | partial |
| Blocos, ticks, redstone e block entities | `horizon-world/src/level/{update,redstone,tick,pistons,place,interact}.rs` | `horizon-world/src/level/`, dispatcher em `play.rs` | REUSE/ADAPT | ordem transacional, tickers, block events, drops | mutações | mining/place, loot, baús e pistões; demais tickers/redstone incompletos | partial |
| Entidades gerais e combate | owners de spawn/sync na `main`; `entity_move/living_*` em `horizon-world` | padrões em `horizon-engine/src/{entity_ids,item_entity,experience_orb}.rs` | ADAPT/EXTRACT | lifecycle genérico, replicação, persistência, dano/atribuição | EntityStorage, tickets | só item/XP-orb e PvP inicial | partial |
| Mobs, spawning e IA | `horizon-client/src/mobs/ai/`, `game/creatures/` | módulos server-safe novos (a criar) | EXTRACT | goals/brain/pathfinding sem `Game`/renderer; spawn natural/estruturas/spawners | entidades, combate | ausente como sistema geral | unsupported |
| Projéteis, veículos e montarias | gameplay misto na `main` | owner de entidades (a criar) | EXTRACT | movimento/colisão/replicação/persistência | entidades | ausente | unsupported |
| Dimensões Nether/End, portais e travel | `horizon-world/src/{dimension_type.rs,level/portal*.rs,worldgen/}`; orquestração no client | owner multi-level novo no engine (a criar) | REUSE/ADAPT/EXTRACT | transação de viagem/respawn, tickets e dados por dimensão | persistência, worldgen | registro de dimensões existe; gameplay integrado ausente | unsupported |
| Progresso e dados globais | advancements/estatísticas/scoreboard na referência | módulos parciais em `horizon-world` (ex.: `scoreboard.rs`) | ADAPT | persistência por escopo e sincronização de deltas | sessão PLAY | sem prova end-to-end | unverified |
| Comandos, chat e console | `horizon-client/src/game/commands/` | dispatcher parcial em `play.rs`/console do engine | EXTRACT | command tree, sugestões, permissões, execução no server | sessão PLAY | sem árvore vanilla completa; chat offline ecoado e superfície mínima de comandos (`/help`, `/list` com roster do broadcast compartilhado, `/time query`, `/seed`, `/difficulty` e `/gamerule <regra>` somente leitura + erro de desconhecido sem derrubar a sessão) provados por teste em 2026-12-23 | partial |
| Plugins `.so` (API estilo Paper) | `server-plugins/` da `main` (api/loader/sdk, ABI v2/v3) | fora do marco vanilla; portar depois | ADAPT | ABI estável, callbacks na thread do servidor, superfície equivalente à do Paper em Rust | vanilla fechado | base existe só na `main`; nada na 26.3 | unsupported |

## Como usar

1. Antes de cada fatia, localizar a linha do sistema e confirmar owner e
   callsite na `main` (port ledger como pista) e a lacuna demonstrável aqui.
2. Classificar cada trecho como regra autoritativa, dado/codec neutro, saída
   protocolar, client-only ou misto; código misto só entra isolado e provado.
3. Ao fechar a fatia, atualizar estado e evidência nesta tabela no mesmo
   commit da mudança.
