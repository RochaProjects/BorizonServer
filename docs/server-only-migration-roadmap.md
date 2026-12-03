## BorizonV26.3 — Roadmap de migração server-only

---

## Plano mestre para 100% de gameplay vanilla server-side — atualizado em 2026-12-03

Esta seção é o plano ativo e prevalece sobre prioridades/checklists históricos abaixo. `BorizonV26.3` é a única branch de implementação. `main` é referência somente de leitura para comportamento e arquitetura; não fazer merge nem alterar arquivos nela. O alvo é um engine dedicado para Minecraft Java 26.3 que seja autoritativo para o gameplay vanilla suportado, sem código/dependências de cliente, renderização, GPU, janela, input de desktop, áudio de saída, UI, launcher ou fallback para cliente. Pacotes enviados a clientes continuam permitidos no protocolo; isso não autoriza dependências client-side no binário.

“100% server-side” significa que todos os sistemas vanilla de gameplay pertencentes ao escopo 26.3 estão implementados e validados no engine dedicado, não que os sistemas gráficos/client-side da `main` serão portados. Cada recurso só sai de “parcial” quando a regra autoritativa, estado/salvamento, pacotes observáveis e casos-limite aplicáveis forem cobertos por testes Rust e por teste de protocolo/cliente vanilla quando houver interação de rede. Ausência de teste é “não comprovado”, nunca “feito”.

### Baseline e medição

- Base sincronizada antes das fatias locais: `0cff59537e83d7de348fb8b914193dc34ac14c20` (`Integrate entity storage with chunk lifecycle`, 2026-12-03). A branch `BorizonV26.3` foi atualizada por fast-forward, sem divergência e sem alterar `main`; os incrementos descritos abaixo permanecem exclusivamente nessa branch.
- A estimativa antiga de 37% abaixo era datada de 2026-11-29; a estimativa anterior de 20–30% nesta conversa não foi calibrada contra esse checklist e não deve ser tratada como métrica de projeto. Para evitar saltos subjetivos, este plano passa a usar um índice de cobertura por sistema, não por linhas de código ou tempo gasto.
- Estimativa de engenharia no HEAD: **aproximadamente 40% de cobertura**, com incerteza de ±5 pontos. Há protocolo/worldgen/runtime e várias jornadas de jogador já presentes, mas áreas inteiras (mobs/IA, Nether/End, estações, entidades gerais) ainda estão ausentes; itens implementados sem validação end-to-end permanecem parciais. Atualizar essa estimativa somente junto com a tabela de estado e evidências de teste.
- Não se deve converter dias de trabalho em percentuais. O avanço será reportado por corte concluído, critérios de aceitação satisfeitos e lacunas que diminuíram; subtrabalho adicional dentro de um sistema parcial não equivale a concluir outro sistema.

### Plano comparativo para grandes fatias — 2026-12-02

- O documento [`server-only-large-migration-plan.md`](server-only-large-migration-plan.md) é o plano técnico detalhado derivado da leitura comparativa de `main` (somente leitura) e `BorizonV26.3`. Ele lista owners de origem/destino, contratos, dependências, critérios de aceite, inventário de cobertura vanilla e fila T0–T4 para o próximo agente. Os novos cortes D6/D7 (progresso/dados globais e comandos), E5/E6 (projéteis/veículos e spawning/ecologia) e F4/F5 (ciclo do nível e POI/maps/raids) fecham lacunas que não estavam explícitas. O plano não altera a tabela de cobertura nem declara recursos implementados.
- Resultado arquitetural: há algoritmos, contratos e dados de domínio potencialmente reutilizáveis, sobretudo em `main/crates/horizon-world`, mas a presença de uma API ou arquivo correspondente não prova integração nem paridade. A main não é um pacote server-ready que possa ser copiado em bloco: AI/mobs, travel e outras jornadas aparecem em crates agregados/client, e há lacunas conhecidas também na própria referência.
- **Gate obrigatório antes de cada extração/porte:** (1) nomear o comportamento vanilla, seu owner e callsites concretos em `main`; (2) localizar o equivalente e a lacuna demonstrável em `BorizonV26.3`; (3) ler o código e seus imports transitivos, flags/features e tipos, sem concluir apenas pelo caminho/nome; (4) classificar cada trecho como regra autoritativa server-side, dado/codec neutro, saída protocolar, client-only ou misto; (5) para código misto, isolar e provar uma unidade pura antes de reutilizar; sem evidência de isolamento, reimplementar o contrato no crate server-safe em vez de puxar a fachada inteira.
- **Excluir da árvore executável do servidor:** rendering/meshes/GPU/janela/câmera, input local/prediction, UI/menus visuais/tooltips, áudio de reprodução, animações/partículas puramente visuais, launcher e integrações dependentes de `Game`/cliente. Pacotes clientbound, sons/efeitos como eventos wire e dados necessários ao gameplay podem permanecer se produzidos pelo owner server-side; não transportar renderer/audio/UI para “tocar” esses eventos.
- **Antes de escrever a porta**, documentar a adaptação para contratos locais: acesso ao mundo/dimensão/chunk e tickets; autoridade serializada e ordem de tick/callback; owner e seed de RNG; armazenamento/persistência/DataFixer; mutações e eventos; codec/protocolo 26.3; tratamento de erro/fallback. Conferir diferenças de versão e comportamento em vez de confiar em nomes coincidentes. Mapear pré-requisitos (por exemplo, mobs dependem de entidade/persistência/combate; estações dependem de block entities, ticks, inventário e receitas; travel depende de owner multi-dimensão, persistência e tickets).
- **Plano por fatia vertical:** preparar fixture/oráculo e critérios de aceite; portar um comportamento pequeno até seu owner real; provar teste unitário + integração no runtime + save/load/replicação aplicáveis; executar `fmt`, `check`, testes focados e gate do grafo transitivo; só então expandir para famílias. Para cada épico grande, registrar o que será deliberadamente excluído, os riscos de perda/duplicação/desync, critérios pass/partial/unsupported/unverified e evidência de cliente Java quando houver interação de rede.
- **Sequência estratégica do plano detalhado:** baseline e guard de dependências → persistência/lifecycle recuperável → movimento/sobrevivência e semântica integrada de blocos → itens/menus/receitas → entidades vivas/mobs/IA → dimensões/worldgen/travel → regressão cruzada/paridade e operação. São épicos grandes, não um merge único; contratos comuns podem ser preparados em paralelo, mas implementação só começa após as dependências e análise client-side acima.
- Não houve merge, alteração ou escrita em `main`; as alterações e o documento comparativo ficam na worktree `BorizonV26.3`. A estimativa global permanece registrada como ~40% ±5, sem recalibração nesta atualização documental; nenhum corte é marcado como concluído por causa do plano.

### Fechamento do plano de porte amplo da `main` — 2026-12-03

- [x] O plano técnico agora define como portar **blocos funcionais grandes**: escolher owner/callsites, comparar origem e destino, fechar imports/features/dados transitivos, preservar algoritmo e adaptar apenas as bordas para os owners server, ligar ao runtime, validar e só então remover dependências client.
- [x] A matriz A1 exige diferenciar código equivalente já presente do que deve ser portado, extraído ou adaptado, com ação e dependências rastreáveis por jornada. Evita reescrever sistemas equivalentes e evita cópia cega de `Game`, `Hub` ou streaming misto.
- [x] Adicionada tarefa recorrente T5 para as ondas de porte: `horizon-world` server-safe; sessão/persistência da referência dedicada; gameplay que vive sob `horizon-client` (AI, mobs, comandos e travel) com adapters server-owned; remoção do client somente após prova de inalcançabilidade no grafo.
- [x] Ordem de dependências explicitada: fechar EntityStorage/tickets; matriz e harness; owner/persistência/unload; colisão/movimento/survival e mutações; itens/menus/progresso/comandos; entidades/AI; dimensões/worldgen/travel; regressão e release.
- [ ] Isto conclui o **planejamento**, não a migração. As regressões world-owner e engine-level cobrem park/reload/reopen, falha/retry, seleção de retiring entity chunks via `player_chunks`, limpeza pós-park, fechamento/reabertura de `LocalWorldRuntime` e restore idempotente de item entity e XP-orb após reopen. Ainda faltam `PreparedPlayWorld` com resources reais, jornada com cliente Java e shutdown/restart integral do servidor. `main` continua somente leitura; ~40% ±5 não foi recalculado.

### Ordem de execução e critérios de saída

| Ordem | Corte ativo | Estado no HEAD | Critério objetivo para marcar concluído |
|---|---|---|---|
| 0 | Congelar escopo/linha de base e manter fronteira server-only | Parcial: `tools/check-server-only-deps.py` testa grafo transitivo normal/build de `horizon-engine` com todas as features/alvos; a workflow roda gate, testes, build release e smoke headless `--preflight`. Execução hospedada do commit `0cff5953` passou ([run 47186979344](https://github.com/RochaProjects/BorizonServer/actions/runs/47186979344)). Ainda falta inicialização headless do runtime PLAY com bundle oficial | Commit/escopo fixados; `cargo tree` do binário release sem client/render/input/GPU/UI/audio de saída/plugins proibidos; build limpa e artefato inicializam sem display. |
| 1 | Robustez do runtime, inbox, tick único, conexão e shutdown | Parcial: workers de conexão são retidos/juntados e `stop`/sinais coordenam shutdown. Nesta fatia, `listen_inner` passou a fazer join explícito e propagar falha do save final, preservando também falha do listener; regressões focadas e suíte workspace/build release passaram. Permanecem sessão PLAY ativa com flush/reabertura, limites/backpressure, leitor de console detached e encerramento multiplataforma | Sessões registradas/fechadas e aguardadas; encerramento por `stop` e sinais tratados sem perder flush; limite/backpressure da rede testados; conexão/reconexão/desconexão e tick global cobertos. |
| 2 | Movimento e sobrevivência de jogador | Parcial: colisão/pose/nado/dano ambiental têm fatias; distância de queda reseta na água/escalável e persiste; aterrissagem aplica regras e eventos de hay/honey/slime/powder snow/stalagmite. O PLAY agora detecta suspensão sem suporte em chunks carregados e desconecta após 80 ticks, com exceções de Criativo/Espectador/Levitation. Gravidade, bounce/impulso e várias transições vanilla ainda faltam | Física/validação autoritativa contra a referência; água/escada/planagem/queda/aterrissagem/voo/poses e danos testados por modo/regra/efeito; movimento inválido não altera estado; estado persistido/sincronizado. |
| 3 | Inventário, itens e uso por famílias | Parcial: inventário, drops, consumíveis e certos componentes existem | Cobrir uso/ataque/bloqueio de arco, escudo, tridente, spyglass, horn, crossbow, ferramentas/equipamento, durabilidade e todos os componentes 26.3 usados pelo escopo; nenhuma perda silenciosa em round-trip. |
| 4 | Blocos, receitas, menus e block entities | Parcial: mining/place, loot, crafting base e baús; pistões são o único ticker declarado | Receitas vanilla e remainders, crafting/smithing/brewing/cooking/anvil/grindstone/stonecutter/loom etc. conforme vanilla 26.3; menus transacionais; tickers/callbacks/redstone/block events, dados e drops validados. |
| 5 | Entidades gerais, combate e interação | Muito parcial: item/XP-orbs e PvP inicial; sem mobs vivos | Owner server-side determinístico, lifecycle/spawn/despawn/colisão/replicação/persistência de entidades; combate PvP/PvE com atributos, armas, efeitos, armadura, knockback, projéteis e atribuição de dano. |
| 6 | Mobs, spawning e IA | Ausente como sistema geral; catálogo mínimo antigo é somente uma proposta | Implementar todos os tipos vanilla 26.3 dentro do escopo, atributos, goals/brain/pathfinding, navegação, reprodução, drops, spawn natural/estruturas/spawners e regras/dificuldades; cobertura por famílias e testes de simulação. |
| 7 | Dimensões, portais e travel | Ausente como gameplay integrado; runtime menciona registro de três dimensões | Geradores e ciclos de mundo para Overworld/Nether/End, viagem/respawn/chunks/players/entities, regras/dificuldade/time e persistência independentes por dimensão, testados em fixture e cliente. |
| 8 | Persistência, tickets e recuperação | Parcial: EntityStorage de item/orb está ligado; testes cobrem seleção via `player_chunks`, save-before-park/falha/retry/remoção pós-park e close/reopen de `LocalWorldRuntime` com restore idempotente no store ativo. Ainda faltam instância `PreparedPlayWorld` com resources reais, sessão Java e shutdown/flush integral do servidor | Round-trip sem perda nos campos do escopo para chunks/light/heightmaps/block entities/ticks/POI/saved data/player/entidades; unload/reload fora de tickets; flush e reabertura após shutdown/falha. |
| 9 | Paridade cruzada e prova final | Pendente | Suíte de regressão diferencial dos contratos portados, teste vanilla 26.3 multi-jogador, ciclo completo start/join/gameplay/save/stop/reopen, recursos reproduzíveis e grafo/build release limpos; documentação enumera zero lacunas conhecidas dentro do escopo. |

Dependências de ordem: cortes 1 e 8 sustentam a segurança dos cortes 2–7; combate PvE depende do owner de entidades; travel depende do ciclo de dimensão e do lifecycle do jogador. Trabalho em cortes posteriores pode ocorrer quando não comprometer esses contratos, mas a sequência de saída e as provas não serão puladas. Ao terminar cada fatia: comparar callsite vanilla em `main` (leitura apenas), implementar no crate server-safe apropriado, adicionar teste de unidade/regressão, executar `fmt`, `check` e suíte focada, atualizar esta tabela com commit/evidência e só então iniciar a próxima fatia.

### Execução registrada — shutdown coordenado, 2026-12-01

- [x] `PlayServer` compartilha sinal atômico de shutdown com sessões; o laço PLAY consulta o sinal e sai cooperativamente, executando a limpeza normal da sessão.
- [x] Listener retém handles dos workers, recolhe workers concluídos e, ao receber `stop`, pede shutdown ao PLAY e junta os workers ainda ativos antes de retornar. O guard do tick-loop também encerra e junta sua thread ao sair do escopo.
- [x] Validação no workspace: `cargo +stable fmt --all`, `cargo +stable check --locked -p horizon-engine`, `cargo +stable test --locked -p horizon-engine --lib` (**89 aprovados**), `cargo +stable fmt --all -- --check` e `git diff --check` passaram.
- [ ] Este corte não está concluído: o leitor de console continua sendo thread detached; handlers de sinal são Unix-only; não há teste de integração disparando `stop` com sessão PLAY ativa, nem prova de flush/reabertura completa do mundo. Manter o estado 1 e 8 como parcial.

### Execução adicional — persistência de item entity e XP-orb, 2026-12-03

- [x] A regressão `play_entity_chunk_save_precedes_park_and_retries_after_io_failure` agora percorre item entity sintética e XP-orb e mantém um compound `minecraft:zombie` não suportado de forma opaca. Confirma save-before-park, retenção dos stores simulados, do mapa opaco e dos raw-tag caches de item/orb em falha de I/O para retry, limpeza dos stores, mapa opaco e raw-tag cache somente após park confirmado, persistência dos três registros no `EntityStorage` após close/reopen, restore de UUID e de posição/velocidade/valor/contagem/idade/OnGround do orb sem duplicação; raw tags adicionais de item/orb são descartadas do cache após park e recapturadas do disco no reopen; o codec também cobre atraso normal e sentinela `PickupDelay` e rejeita item persistido com contagem zero; preserva-se o compound opaco sem alegar simulação de mob.
- [x] A fixture usa IDs explícitos `minecraft:air` (0) e `minecraft:stone` (1). A prova descobriu e corrigiu um defeito no bridge SavedNbt: o leitor ignorava `Count` (formato legado salvo no NBT) e assumia count 1; agora aceita `count` e o `Count` vanilla sem relaxar a verificação de round-trip lossless; teste unitário cobre os dois formatos diretamente.
- [x] `cargo test -p horizon-engine --lib` (112 aprovados), `cargo test -p horizon-protocol --lib` (454 aprovados, 1 ignorado), filtros de `horizon-world` para `entity_region_` e `local_world_runtime_owns_region_chunk_load_save_and_reopen`, `cargo +stable fmt --all -- --check`, `tools/check-server-only-deps.py` (105 nomes) e `git diff --check` passaram.
- [ ] Esta evidência ainda usa fixture de runtime (inclusive para injetar o compound de mob opaco) e não equivale a simular mob, coleta/replicação real em cliente Java, `PreparedPlayWorld` com resources oficiais, persistência de estado ativo de mobs ou shutdown/flush/restart integral. B4/B5 e a estimativa global permanecem parciais (~40% ±5, sem recalibração).

### Continuação — semântica assinada de `PickupDelay`, 2026-12-03

- [x] Comparação somente leitura com `main/crates/horizon-client/src/entity_nbt.rs::item_entity_from_nbt` e `main/crates/horizon-client/src/game/item_entities.rs::playerTouch` confirmou que a referência lê `PickupDelay` como short assinado e só permite coleta quando o delay é exatamente zero. O destino convertia valores negativos a zero e permitia coleta de qualquer valor `<= 0`.
- [x] `DroppedItem` mantém o delay interno como `i64`; o codec round-tripa delays assinados, preserva `-1` e continua mapeando o sentinela vanilla `32767` ao sentinela runtime existente. O teste vertical também persiste `PickupDelay=-1` pelo save-before-park, close/reopen e restore. O tick reduz somente delays positivos, e a coleta exige zero; regressões cobrem round-trip normal/negativo/sentinela e bloqueio de coleta para `-1`.
- [x] `CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=1 cargo +stable test --locked -p horizon-engine --lib` (**113 aprovados**), `cargo +stable fmt --all -- --check`, `python3 tools/check-server-only-deps.py` (**105 nomes**) e `git diff --check` passaram; os quatro testes focados de delay também passaram.
- [ ] A referência e as fixtures locais não substituem sessão Java 26.3. A migração ainda não valida coleta real por rede nem o ciclo com resources oficiais; B4/B5 e ~40% ±5 seguem parciais, sem recalibração.

### Continuação — retenção e remoção persistente de item entities, 2026-12-03

- [x] A regressão vertical `play_entity_chunk_save_precedes_park_and_retries_after_io_failure` agora inclui em EntityStorage um `minecraft:item` com `Count=0`, além do `minecraft:zombie` opaco. Após park, sync e reabertura do `LocalWorldRuntime`, ambos os compounds persistem e são mantidos opacos no mapa preservado; somente item válido e XP-orb são restaurados nos stores, e um segundo load continua idempotente.
- [x] A mesma fixture agora remove o item e consome o orb pelos stores, salva e sincroniza os entity regions, fecha/reabre o runtime pela segunda vez e confirma que restam somente os dois registros opacos; item e orb suportados não ressurgem nem são reinstalados nos stores. O teste focal passou (**1 teste**) e a suíte completa do `horizon-engine` passou (**113 testes**), seguida de `fmt --check`, gate server-only (**105 nomes**) e `git diff --check`.
- [ ] A remoção é exercitada pelos stores/helpers locais, não por coleta de pacotes de cliente; a fixture também não corrige NBT inválido e não substitui sessão Java, resources oficiais ou shutdown/restart integral. B4/B5 e ~40% ±5 seguem parciais, sem recalibração.

### Continuação — limites signed-short e tick de `PickupDelay`, 2026-12-03

- [x] O teste do codec agora cobre `0`, delay positivo, `-1`, o limite `i16::MIN` e o sentinela vanilla `32767`, confirmando leitura/escrita compatível com o campo NBT short assinado.
- [x] A regressão de item restaurado com `PickupDelay=-1` avança um tick e confirma que o valor permanece `-1`; continua não coletável. A referência `main/.../item_entities/ahead.rs` serve de oráculo para delays negativos que não decrementam.
- [x] Quatro testes filtrados passaram, inclusive `item_pickup_delay_preserves_signed_values_and_vanilla_sentinel` e `restored_negative_pickup_delay_is_not_normalized_to_collectible_zero`; suíte completa `horizon-engine --lib`: 113 aprovados. `fmt --check`, gate server-only (105 nomes) e `git diff --check` passaram.
- [ ] Isto amplia somente a evidência local da regra `PickupDelay`; não valida pacotes de pickup, sessão Java, resources oficiais nem shutdown/restart integral. B4/B5 e ~40% ±5 seguem parciais, sem recalibração.

### Continuação — delay positivo e tick de entity chunk ativo, 2026-12-03

- [x] Novo teste restaura item com `PickupDelay=1`, confirma que não é coletável antes do tick, que um callback sem chunk ativo não avança idade nem delay, e que o tick elegível decrementa para zero e permite a coleta. Assim, a regressão cobre pausa do temporizador fora do entity-ticking, não só o caso de delay negativo.
- [x] O teste focal passou; suíte `horizon-engine --lib`: **114 aprovados**; `fmt --check`, gate server-only (105 nomes) e `git diff --check` passaram.
- [ ] É teste de store com callback sintético, não valida tickets/chunk pelo cliente Java ou pickup por pacote de rede. B4/B5 e ~40% ±5 permanecem parciais.

### Continuação — normalização de `Age` de XP-orb, 2026-12-03

- [x] Comparação com `main/crates/horizon-client/src/entity_nbt/orb.rs::orbs_from_nbt` encontrou que a referência carrega `Age` com `max(0)`, enquanto o destino mantinha o valor negativo. O codec agora normaliza idades negativas a zero, limita o campo ao short positivo e salva de volta esse estado normalizado.
- [x] Testes cobrem `i16::MIN`, `-1`, `0` e `i16::MAX`, além de NBT auxiliar não modelado; a fixture vertical com `Age=-25` agora verifica restore como zero e mantém UUID, posição, velocidade, valor, count e OnGround. Uma primeira execução expôs as duas expectativas antigas incompatíveis, ajustadas antes da validação final.
- [x] Teste focal passou; suíte `horizon-engine --lib`: **115 aprovados**; `fmt --check`, gate server-only (105 nomes) e `git diff --check` passaram.
- [ ] A correção é local aos campos NBT do orb e não prova simulação Java, pickup/replicação de rede ou shutdown/restart integral. B4/B5 e ~40% ±5 seguem parciais.

### Continuação — pickup unitário de XP-orb merged, 2026-12-03

- [x] Comparação com `main` (`tick_experience`/`ExperienceOrb.points`) confirmou que cada `playerTouch` consome um `Count` e dá o valor de um orb; o destino multiplicava `value × count` e apagava a entidade num só pickup. `take_one_for_player` agora decrementa `Count`, mantém ID/UUID até a última unidade e devolve XP por unidade.
- [x] Regressão de store: orb merged `Count=2` gera dois pickups do mesmo ID com valor 3 cada, primeiro conserva count 1 e segundo remove. A fixture vertical começa com orb valor 13/count 2, retém UUID/count 1 após o primeiro pickup, grava NBT com `Count=1`, depois consome a unidade final; após save/reopen não ressurgem item nem orb suportados.
- [x] Testes focados de merge e fixture vertical passaram; suíte `horizon-engine --lib`: **115 aprovados**; `fmt --check`, gate server-only (105 nomes) e `git diff --check` passaram.
- [ ] Ainda não há cliente Java nem prova de que dois eventos `TakeItemEntity` sejam observados numa sessão real; protocolo e sincronização PLAY continuam sem validação end-to-end. B4/B5 e ~40% ±5 permanecem parciais.

### Próximas ações

1. **Próximo corte local — verificar sync PLAY após pickup parcial de orb:** conferir que a sessão retém a entidade conhecida, envia a animação `TakeItemEntity` por unidade e só emite remoção ao esgotar `Count`, usando harness protocolar; cliente Java continua sendo gate separado.
2. **Gate externo pendente — reforçar o ciclo B4/B5 no PLAY com resources oficiais:** o teste de engine percorre os helpers chamados pelos wrappers reais, mas ainda não constrói `PreparedPlayWorld` com bundle oficial; quando disponível, testar a ligação real sem inflar fixture com `ServerResources` artificial. Não baixar JAR nem aceitar EULA sem autorização explícita.
3. **Fechar B5:** validar coleta/replicação e save/reopen em sessão real Java, além do shutdown/flush/restart integral do servidor. Mob entities e tipos não simulados continuam fora da prova.
4. **T1/A1 + T2/A3:** preencher a matriz por família do inventário vanilla e criar fixtures/oráculo antes das portas grandes. A matriz deve separar módulos equivalentes já disponíveis do que deve ser portado/adaptado, conforme o procedimento no plano detalhado.
5. **T3/B1–B4:** consolidar owner/tick, round-trip de chunk/player e tickets/unload; só então avançar a sequência C1–F5 por owners completos, reaproveitando áreas server-safe da `main` e adaptando as bordas documentadas.
6. Não alegar conclusão global: cortes de gameplay continuam parciais, e runtime headless completo/cliente Java exigem provas próprias. `main` permanece referência somente de leitura.

### Execução local — base de EntityStorage vanilla, 2026-12-02

- [x] Comparação direta com `main/crates/horizon-client/src/save.rs`: entidades modernas são records de `EntityStorage` em `entities/r.X.Z.mca`, com `DataVersion`, `Position` e `Entities`; não pertencem ao NBT do chunk de blocos (exceto chunks legados pré-1.17).
- [x] `horizon-world::WorldDimension` agora mantém cache/flush separado para entity regions, lê o record e aplica `DataFixer` `Ty::EntityChunk`, valida a coordenada e lista `Entities`, escreve no formato vanilla e remove o record quando a lista fica vazia. `sync_regions` também sincroniza os entity regions; o caminho é derivado da pasta da dimensão, cobrindo Overworld e dimensões namespaced.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-world` e `git diff --check` passaram.
- [ ] Atualização desta entrada em 2026-12-03: integração PLAY avançou e os checks/testes focados descritos abaixo passaram. Ela cobre item/orbe atuais, não todos os tipos de entidade; ausência de teste com cliente Java impede fechar B5.

### Atualização do plano por grandes áreas — 2026-12-03

- [x] Tornado explícito o inventário vanilla a cobrir no aceite: ciclo global de mundo, blocos/redstone, jogador, itens/menus, entidades/veículos, dimensões, progresso/dados globais, protocolo e comandos.
- [x] Acrescentadas tarefas D6/D7, E5/E6 e F4/F5 com referências `main`, destino, adaptação de contrato e aceite verificável; fila executável prioriza terminar B5 já em andamento, depois A1/A3 e fundamentos B1–B4.
- [x] A alteração de inventário/tarefas foi documental e não marca novos sistemas de gameplay como implementados; a execução posterior de B5 fica registrada separadamente abaixo. O índice de cobertura não foi recalculado.

### Execução local — ligação de EntityStorage ao PLAY, 2026-12-03

- [x] Entity chunks carregam antes de transmitir os chunks iniciais, respawn e batches streamed; item e XP-orb são restaurados com UUID persistente e runtime ID novo. Tipos não suportados ficam como NBT opaco.
- [x] Autosave e save final chamam EntityStorage junto ao save de chunks/world data. O estado dirty só é trocado após sucesso; chunks que ficaram vazios removem o record.
- [x] Entity root NBT é preservado ao atualizar `DataVersion`, `Position` e `Entities`; compounds de item/orbe também preservam campos não modelados. `Age` com sinal negativo é mantido como signed short.
- [x] Verificações: `cargo +stable fmt --all`; `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-world`; `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine`; `CARGO_BUILD_JOBS=1 cargo +stable test --locked -p horizon-world --lib entity_region_round_trips_unknown_entity_and_clears_empty_record` (1 passou); `CARGO_BUILD_JOBS=1 cargo +stable test --locked -p horizon-engine --lib experience_orb_round_trip_keeps_unmodeled_vanilla_fields` (1 passou).
- [ ] Ainda falta uma sessão Java para provar pickup/replicação e restart do servidor. O helper compartilhado pelo wrapper de `PlayServer` cobre mapa de tickets, lock, selection/reconcile e limpeza usando callbacks mínimos, e o teste fecha/reabre `LocalWorldRuntime`; não se constrói `PreparedPlayWorld` com resources oficiais nem se executa o shutdown do listener. B5/global migration permanece parcial; índice ~40% ±5 não recalculado.

### Execução local — entity region e lifecycle por tickets, 2026-12-03

- [x] Adicionada `level::tests::entity_region_survives_ticketed_chunk_park_reload_and_reopen`: o mesmo chunk é salvo, estacionado sem ticket, reativado após receber ticket e reaberto do disco junto com seu entity record desconhecido. A fixture não usa `BORIZON_SERVER_RESOURCES`.
- [x] `cargo +stable fmt --all -- --check`; `CARGO_BUILD_JOBS=1 cargo +stable test --locked -p horizon-world --lib entity_region_` (2 passaram); teste `local_world_runtime_owns_region_chunk_load_save_and_reopen` (1 passou); `python3 tools/check-server-only-deps.py` (105 nomes, passou); `git diff --check`.
- [ ] Esta entrada cobre somente `WorldDimension`/EntityStorage e ticket lifecycle; a prova engine-level de save-before-park/retry/remoção está registrada separadamente abaixo. B4/B5 continuam parciais.

### Execução local — coordenação engine save/park e restore de entity chunk, 2026-12-03

- [x] Extraída a view mínima `PlayEntityChunkStores` e o seam `save_before_entity_chunk_reconcile`, usado pelo fluxo de `PlayServer::reconcile_player_chunks` para salvar antes de reconciliar e devolver apenas os chunks efetivamente estacionados.
- [x] Extraído `reconcile_runtime_player_chunks`, que contém a seleção de candidates, update de tickets, descoberta de entity chunks cujo ticket `FULL` terminou, save-before-reconcile e apuração dos chunks realmente estacionados. O método real `PreparedPlayWorld::reconcile_player_chunks` delega a esse núcleo; o teste fornece resolvers mínimos.
- [x] `play::tests::play_entity_chunk_save_precedes_park_and_retries_after_io_failure` usa registry/resident mínimos, sem bundle oficial: instala ticket em (0,0), muda o centro sintético para (40,0) e o helper seleciona o chunk aposentado. Um diretório bloqueia `entities/r.0.0.mca`; a escrita falha e nenhum chunk é estacionado. Após remover o bloqueio, retry salva o XP-orb, o lifecycle por tickets estaciona o chunk, o store fica até a limpeza pós-park e o registro decodifica.
- [x] Extraído `load_runtime_entity_chunk`, chamado pelo `PreparedPlayWorld::ensure_entity_chunk_loaded`. Após sincronizar e fechar o runtime, a fixture reabre `LocalWorldRuntime` no mesmo world root, lê o entity record do disco e restaura o XP-orb no store PLAY; uma segunda chamada confirma idempotência (não duplica o UUID). O teste não exige bundle oficial.
- [x] Validação após ampliar o caminho: teste PLAY focado (**1 passou**); `cargo test -p horizon-engine --lib` (**110 passaram**); `cargo test -p horizon-world --lib entity_region_` (**2 passaram**); `cargo test -p horizon-world --lib local_world_runtime_owns_region_chunk_load_save_and_reopen` (**1 passou**); fmt `--check`; gate server-only (105 nomes); `git diff --check`.
- [ ] Limite: o helper produtivo compartilhado pelo wrapper é exercitado com mapa de tickets e callbacks de tick sintéticos; não se constrói `PreparedPlayWorld` com resources oficiais, não há coleta/replicação em cliente Java nem shutdown/flush/restart do listener. O reopen provado é do `LocalWorldRuntime` com entity region, não da sessão completa do servidor. B4/B5 permanecem parciais.

### Execução registrada — primeiro gate automatizado server-only, 2026-12-02

- [x] `tools/check-server-only-deps.py` executa `cargo +stable tree --locked -p horizon-engine --edges normal,build --all-features --target all --prefix none` e rejeita nomes/prefixos de crates de client, rendering, input, áudio, UI, GPU e launcher. Fixtures internos verificam que `xxhash-rust` não gera falso positivo e que famílias proibidas são recusadas.
- [x] Criada `.github/workflows/server-only.yml` para branch `BorizonV26.3` e pull requests: `cargo fmt --check`, gate do grafo, testes do workspace, build release e smoke headless do preflight CLI.
- [x] Validação local: gate server-only, `cargo +stable fmt --all -- --check`, `cargo +stable test --locked --workspace` e `cargo +stable build --locked --release -p horizon-engine` concluíram com código zero.
- [x] `target/release/horizon-engine --preflight` passou em diretório temporário com `DISPLAY`/`WAYLAND_DISPLAY` removidos e EULA aceita; o CLI inicializa sem recursos vanilla e não abre mundo/socket nem inicia gameplay.
- [ ] A workflow existe, mas ainda não há resultado de execução no GitHub. O smoke cobre apenas preflight CLI: faltam bundle oficial e prova de runtime PLAY headless; o corte 0 segue parcial e o índice global (~40% ±5) não muda.

### Execução local — detecção vanilla de jogador suspenso, 2026-12-02

- [x] Comparação direta com `main/crates/horizon-client/src/lan/hub.rs::{position_change,tick_floating,no_blocks_around}`: a referência conta ticks acima do solo e desconecta após `maximum_flying_ticks(0.08) == 80`; o teste de colisão olha a caixa do jogador expandida em 0.0625 e esticada 0.55 para baixo. `BorizonV26.3` só recusava deslocamentos grandes e não tinha esse estado/timeout.
- [x] `horizon-engine/src/play_collision.rs::no_blocks_around_player` agora consulta as flags vanilla `AIR` de cada bloco dentro dessa caixa. Chunk ainda não carregado é tratado como desconhecido, não como espaço vazio, evitando expulsão durante streaming.
- [x] `PlayerSession` mantém o estado de floating e o contador por tick; o PLAY envia o disconnect vanilla `multiplayer.disconnect.flying` após 80 ticks. Criativo, Espectador e Levitation são excluídos. Lógica de colisão e estado ficam no engine server-side; nenhum módulo da `main` client foi copiado.
- [x] Validação: `cargo +stable fmt --all`; `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine`; dois testes focados passaram (timeout de 80 ticks e exceção Criativo/Espectador); `git diff --check` passou.
- [ ] Sem sessão cliente Java para validar a tela de disconnect ou falsos positivos em movimento real; gravidade, voo/elytra e permissões de voo ainda são lacunas. O Épico 2 continua parcial e o índice global (~40% ±5) não foi recalibrado.

### Execução registrada — erro de persistência final visível no shutdown, 2026-12-02

- [x] Auditoria do owner local confirmou que `WorldTickLoop::save_final_world` devolvia `Result`, mas `listen_inner` mantinha o guard numa variável drop-only; `Drop` só registrava erro em stderr, permitindo que a saída do listener parecesse sucesso apesar de falha no save.
- [x] O listener agora encerra e junta explicitamente o worker após o accept loop e converte erro de persistência em erro do listener. Se accept e save falharem, a mensagem retém ambos. `WorldTickLoop::join_worker` agora verifica a existência do worker antes de enviar o sinal, evitando bloquear em `Drop` após um join explícito já consumado.
- [x] Regressões: erro do worker final chega ao `join`; saída do listener expõe falha de save; falhas simultâneas de listener/save preservam ambos. As três passaram; `cargo +stable test --locked --workspace`, build release, fmt `--check` e `git diff --check` terminaram com código zero.
- [ ] Foi adicionada ao smoke de recursos oficiais uma injeção de erro de escrita em `level.dat`, mas essa parte só executa com `BORIZON_SERVER_RESOURCES`; a variável/bundle não existe neste ambiente e o teste termina antes do cenário. Portanto, não há prova local de falha real de filesystem em PLAY nem de reopen/round-trip após stop. O corte 1 e a persistência do Épico 8 continuam parciais; nenhum subsistema de gameplay foi marcado completo.

### Execução contínua — runtime e queda na água, 2026-12-01

- [x] Qualquer falha operacional dentro do laço de accept (`accept`, modo do socket ou criação do worker) é agora guardada como resultado; o listener sempre propaga shutdown ao PLAY e junta os workers antes de retornar o erro. O token de shutdown pertence a cada listener, evitando estado global persistente que impediria reiniciar o servidor no mesmo processo.
- [x] A distância de queda do jogador é zerada quando movimento aceito confirma contato com água, evitando carregar distância de uma queda submersa para um pouso posterior; a retomada da acumulação fora d'água tem teste de regressão.
- [x] Um teste de integração em `status` inicia o listener real, abre um worker com frame incompleta, emite shutdown e comprova que o listener só retorna depois do timeout/encerramento do worker. Um teste direto em PLAY confirma que a sessão de gameplay sai quando observa o sinal compartilhado, após bootstrap; não há ainda sessão de rede PLAY ativa com flush/reabertura do mundo.
- [x] Em Unix, `SIGINT` e `SIGTERM` são capturados sem I/O/alocação no handler: este só escreve um `AtomicBool`; o laço de accept converte o sinal em shutdown cooperativo e usa o mesmo cleanup de `stop`. Teste dispara SIGINT com o accept loop ativo e comprova seu retorno; dispara SIGTERM e verifica a sinalização. Windows continua sem handler nativo nesta fatia.
- [x] Validação incremental: `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine`, `CARGO_BUILD_JOBS=1 cargo +stable test --locked -p horizon-engine --lib`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram.
- [x] Regressão `play::tests::active_play_loop_returns_on_shared_shutdown_signal`: o loop envia inventário inicial e retorna ao observar shutdown, sem depender de pacote de cliente; teste focado e check do engine passaram.
- [x] A primeira execução de `cargo +stable test --locked --workspace` expôs três fixtures de `location_check` que invocavam `roll` genérico sem `BlockLootContext`; os testes foram corrigidos para construir contexto de bloco/bioma e usar `roll_block`. As execuções completas posteriores de workspace terminaram com código zero e sem harness com falhas; incluem testes do listener com worker TCP ativo, handlers SIGINT/SIGTERM, shutdown do loop PLAY e persistência de fall distance. `shutdown_requested` sem uso foi removido; `cargo check --locked` está sem warnings.
- [x] `cargo +stable tree --locked -p horizon-engine --edges normal` verificado: busca por `winit`, `wgpu`, `glutin`, `glow`, `vulkano`, `ash`, `sdl2`, `bevy`, `egui`, `iced`, `rodio`, `cpal`, `gilrs`, `launcher`, `render` e `client` não encontrou correspondências. Esta é apenas prova do grafo normal atual, não substitui análise de build release/features/transitivas nem teste headless.
- [ ] Comportamento de gravidade/impulso, fall-flying, escalada completa, suporte de sinais em Windows e teste vanilla continuam pendentes; os resets de queda por água/escalável não declaram movimento/sobrevivência completos.

### Continuação: contato com escaláveis e distância de queda — 2026-12-01

- [x] Movimento aceito consulta o mesmo detector server-side de `minecraft:climbable` (incluindo a exceção de trapdoor aberta alinhada a ladder) já usado em estatísticas. O contato zera a distância de queda durante descida e suprime dano caso a aterrissagem ocorra nesse contato; isso evita carregar queda através da escalada.
- [x] Teste unitário cobre reset por água, reset por escalável e acumulação/preservação fora desses contatos; `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram antes da validação completa subsequente.
- [x] Validação subsequente concluída com código zero: `cargo +stable test --locked --workspace`, `CARGO_BUILD_JOBS=1 cargo +stable build --locked --release -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check`. `Cargo.lock` registra `libc` para a dependência condicionada a Unix; `main` permaneceu limpa.
- [ ] A posição da célula é o snapshot do movimento aceito, não o tracker vanilla de última posição escalável; não há movimento/gravity sim completo, queda em vines/scaffolding ou teste Java end-to-end. Manter o corte 2 parcial.

### Continuação: persistência de distância de queda — 2026-12-01

- [x] `playerdata` lê e escreve `fall_distance` no tipo vanilla `double`, restaura o valor à sessão PLAY e salva o acumulador atual ao desconectar. Valor ausente, tipo incorreto, negativo ou não finito resulta em zero; o salvamento recusa valores inválidos.
- [x] Testes cobrem leitura válida, defaults seguros para `NaN`, valor negativo/tipo incorreto e gravação real do `.dat`, leitura NBT e restauração via `playerdata::load`; o round-trip focado passou. O fixture usa `DataVersion` atual porque as tabelas de DataFixer para dados antigos não estão instaladas no ambiente de teste.
- [x] Após os testes de arquivo, carregamento `playerdata::load` e shutdown PLAY: `cargo +stable test --locked --workspace`, `CARGO_BUILD_JOBS=1 cargo +stable build --locked --release -p horizon-engine`, `cargo +stable fmt --all -- --check`, `git diff --check` e smoke `target/release/horizon-engine --help/--version` concluíram com código zero. As worktrees seguem separadas e `main` limpa.
- [ ] Crash-save durante shutdown, sessão Java com desconexão/reconexão e persistência end-to-end de gameplay ainda não foram provados. O corte 2 permanece parcial.

### Continuação: precisão Java na acumulação de queda — 2026-12-01

- [x] Cada deslocamento vertical para baixo agora é convertido a `f32` antes de ser promovido e acumulado em `f64`, seguindo a precisão de `Entity.checkFallDamage` indicada em `main/crates/horizon-client/src/game/armor_stands.rs` e `falling_blocks.rs` (referência somente leitura).
- [x] Regressão com passo `0.1` comprova o arredondamento de cada passo; os quatro testes filtrados de queda/playerdata e `cargo +stable check --locked -p horizon-engine` passaram.
- [x] Após esta alteração, `cargo +stable test --locked --workspace`, build release de `horizon-engine`, smoke `--help/--version`, fmt e `git diff --check` concluíram com código zero; `main` permaneceu limpa.
- [ ] Queda ainda é derivada de movimento aceito do cliente, sem gravidade/velocidade autoritativa completa. Não declarar paridade do corte 2.

### Continuação: callback de aterrissagem em feno — 2026-12-01

- [x] A referência server-safe `main/crates/horizon-world/src/block_landing.rs::BlockLandingRegistry::fall_on` confirma que `HayBlock.fallOn` chama `causeFallDamage(distance, 0.2F, source)`. O cálculo de dano do jogador agora incorpora o fator do bloco antes do arredondamento vanilla.
- [x] Ao confirmar aterrissagem por colisão do servidor, PLAY consulta o bloco de suporte carregado sob o centro do jogador e usa o multiplicador 0,2 somente para `minecraft:hay_block`; estados não identificados/sem chunk conservam o multiplicador base. A alteração permanece estritamente em `BorizonV26.3`.
- [x] Teste focado verifica o mapeamento de feno e o cálculo com esse multiplicador. Validações concluídas com código zero: `cargo +stable test --locked -p horizon-engine --lib hay_block_uses_vanilla_fall_damage_multiplier`, `cargo +stable check --locked -p horizon-engine`, `cargo +stable test --locked --workspace`, build release, smoke `--help/--version`, fmt e `git diff --check`.
- [ ] Sons/eventos honey, salto de slime, powder snow, farmland/turtle eggs e os demais callbacks de aterrissagem continuam sem integração no PLAY. Não declarar paridade de queda/movimento.

### Continuação: callback de aterrissagem em stalagmite — 2026-12-01

- [x] `PointedDripstone` só usa o callback especial quando a state property é `vertical_direction=up` e `thickness=tip`; a referência aplica `minecraft:stalagmite` com distância +2,5 e multiplicador 2. Outros estados de pointed dripstone permanecem na regra base.
- [x] PLAY seleciona o source de dano por regra do bloco carregado. O startup exige `minecraft:stalagmite`; Feather Falling agora reconhece o tag vanilla `minecraft:is_fall`, cobrindo também esse source, conforme o contrato de referência.
- [x] Testes focados cobrem hay/stalagmite, propriedades tip/direção, fórmulas e Feather Falling pelo tag. Depois da alteração: `cargo +stable test --locked --workspace`, build release de `horizon-engine`, smoke `--help/--version`, fmt, `git diff --check` e check do engine concluíram com código zero.
- [ ] Dano especial em stalagmite está conectado, mas callbacks de som/partículas de honey/powder snow, farmland/turtle eggs e bounce/impulso ainda não. Sem sessão Java; manter o corte 2 parcial.

### Continuação: supressão de dano no bloco de slime — 2026-12-01

- [x] `SlimeBlock.fallOn` na referência chama o caminho comum de dano com multiplicador `0.0`; PLAY agora suprime o dano ao pousar em `minecraft:slime_block`, coberto no teste que também valida hay e pointed dripstone.
- [x] A supressão do dano não implementa bounce nem velocidade vertical autoritativa; esses efeitos continuam pendentes e não devem ser inferidos do dano zero.
- [x] Após a alteração: testes focados, `cargo +stable test --locked --workspace`, build release, smoke `--help/--version`, fmt e `git diff --check` concluíram com código zero. Sem prova cliente Java; manter movimento/sobrevivência parcial.

### Continuação: multiplicador de dano do honey block — 2026-12-01

- [x] `HoneyBlock.fallOn` na referência usa `causeFallDamage(distance, 0.2F, source)`; PLAY aplica esse multiplicador ao dano de queda por meio da mesma regra testada para o feno.
- [x] O teste focado inclui honey junto com hay, slime, powder snow e dripstone; o feedback de entidade ainda era pendente e foi concluído na fatia abaixo.
- [x] Após a alteração: `cargo +stable test --locked --workspace`, build release, smoke `--help/--version`, fmt e `git diff --check` concluíram com código zero. Sem prova cliente Java, manter o corte 2 parcial.

### Continuação: supressão de dano ao pousar em powder snow — 2026-12-01

- [x] `PowderSnowBlock.fallOn` na referência retorna sem chamar `causeFallDamage`; PLAY agora aplica multiplicador zero ao pousar em `minecraft:powder_snow`.
- [x] A regressão focal inclui powder snow com hay, honey, slime e dripstone; a seleção do som de queda leve/grande foi concluída na fatia abaixo.
- [x] Após a alteração: `cargo +stable test --locked --workspace`, build release, smoke `--help/--version`, fmt e `git diff --check` concluíram com código zero. Sem prova Java, manter o corte 2 parcial.

### Continuação: efeitos sonoros/evento de honey e powder snow — 2026-12-01

- [x] Em aterrissagem autoritativa com distância positiva em honey, PLAY publica `block.honey_block.slide`, envia o evento de entidade 54 ao jogador que aterrissou e o publica no log para observadores próximos. `block.honey_block.fall` ocorre quando `causeFallDamage` retorna sucesso por dano calculado positivo, não quando o subsistema de combate aceita/reduz a vida.
- [x] Em powder snow, quedas de ao menos 4 blocos publicam `entity.generic.small_fall`; com ao menos 7, `entity.generic.big_fall`, conforme `LivingEntity.getFallSounds()` do oracle vanilla. Os sons seguem o canal existente `PlayerSound`/`SoundEvent` e respeitam a faixa de despacho por observador.
- [x] O startup agora exige os quatro IDs de som utilizados. Teste focado cobre distâncias 3,99/4/7, nomes e som de queda de honey condicionado a dano; validações passaram: teste focado, `cargo check`, `cargo +stable test --locked --workspace`, build release do `horizon-engine`, smoke `--help/--version`, fmt e `git diff --check`.
- [ ] Ainda sem prova com cliente Java vanilla. O corte 2 segue parcial: o evento honey depende do estado/fall distance disponível no movimento atual e comparar semântica completa ainda é necessário; bounce/impulso autoritativo, callbacks de farmland/turtle eggs, gravidade e as demais lacunas de movimento continuam abertos.

### Continuação: sons de dano por queda em blocos comuns — 2026-12-01

- [x] A chamada de `LivingEntity.causeFallDamage` publica agora o som genérico pequeno/grande quando o dano vanilla calculado é positivo; `big_fall` usa dano estritamente maior que 4, conforme o oracle `living_fall.rs`. A escolha ocorre antes do envio de dano, e o retorno de `causeFallDamage` para o som extra de honey segue o dano calculado positivo, independente do hit ser aceito pelo combate.
- [x] A regra especial de powder snow continua independente: não causa dano; seleciona som pequeno a partir de distância 4 e grande a partir de 7. Testes focados cobrem dano 0/4/5, distância 3,99/4/7 e o gate do som extra de honey.
- [ ] Desde esta anotação histórica, `playBlockFallSound()` foi integrado na seção abaixo. Contexto de impulso, propagação a passageiros e prova com cliente vanilla continuam faltando; manter movimento/sobrevivência parcial.

### Continuação: som de impacto do bloco de suporte — 2026-12-01

- [x] O exporter versionado de `gameplay-facts.json` fornece `SoundType` (`fall`, volume e pitch) por estado. `StateFacts` agora preserva esses campos por estado — sem colapsá-los no default do bloco — e o snapshot/cache também os serializa.
- [x] Em queda com dano calculado positivo, PLAY publica primeiro o som genérico da entidade e depois o som `fall` do estado de suporte, com volume `SoundType.volume * 0,5` e pitch `SoundType.pitch * 0,75`, antes de aplicar o dano, seguindo a ordem registrada em `living_fall.rs`. A emissão usa somente `PlayerSound`/registry do servidor e a distribuição existente a observadores.
- [x] Regressões focais dos multiplicadores de volume/pitch e da preservação de evento/volume/pitch no wire cache passaram; `cargo +stable test --locked --workspace` passou (0 falhas), `cargo +stable check --locked -p horizon-engine`, build release do `horizon-engine`, smoke `--help`/`--version`, fmt `--check` e `git diff --check` passaram.
- [ ] Não houve sessão cliente Java para comprovar o áudio no protocolo/runtime. Esta fatia não implementa bounce/velocidade autoritativa de slime/cama, callbacks de farmland/turtle eggs, gravidade, impulso ou outros sons/partículas; movimento/sobrevivência permanece parcial.

### Continuação: origem server-only dos fatos de movimento/aterrissagem

- [x] Criado `VanillaMovementLandingExporter.java` em `BorizonV26.3/tools/server-data`, para exportar coefficients de movimento em `movement-properties.nbt` e owners `fallOn`/`bounceOn` mais base de farmland e constantes de honey em `landing-definitions.json`, usando apenas classes/registry do servidor 26.3 e reflexão restrita aos campos vanilla já usados pelo oracle de referência.
- [x] `export-server-block-data.sh` invoca e instala os dois artefatos; `tools/server-data/README.md` documenta que gerar os arquivos ainda não ativa gameplay. `bash -n` dos scripts e `git diff --check` passaram.
- [x] `ServerResources::load` agora lê `movement-properties.nbt` sem bytes residuais, valida os estados contra o registry/data version, lê `landing-definitions.json`, valida owners e floats hexadecimais estritos e constrói `BlockLandingRegistry`. Testes focados cobrem todos os owners serializados, base de farmland, sons de honey, bounce da shelf mushroom, campos ausentes, owner desconhecido, bits hexadecimais malformados e float não finito; `MovementProperties` também rejeita coeficientes não finitos e o binder restringe `fallDistanceReduction` a `[0,1]`. `cargo +stable check --locked -p horizon-engine` e os testes focados passaram.
- [ ] O ambiente não tem `javac`, JAR/runtime 26.3 nem bundle de recursos; não foi possível compilar/executar o exporter nem inspecionar os artefatos emitidos. O schema foi comparado estaticamente com `BlockTable::check`/`MovementProperties::from_nbt`, mas isso não substitui teste do produtor oficial.
- [ ] `BlockLandingRegistry` está construído no startup e já fornece a redução genérica de distância de queda, mas callbacks completos ainda não são consumidos pelo PLAY. Próxima etapa: integrar callbacks em cortes pequenos apenas onde o runtime mantenha o estado necessário, RNG do nível e mutações/eventos autoritativos; gravidade/velocidade de entidade não existe hoje para bounce. Não substituir dados por regras inventadas nem marcar farmland/turtle eggs ou bounce como concluídos antes de testes diferenciais e de integração.

### Continuação: redução genérica de distância de queda via registry — 2026-12-01

- [x] O PLAY consulta a redução por estado de `BlockLandingRegistry` no bloco de suporte e aplica `distance * (1 - reduction)` antes da distância adicional do callback e do multiplicador de dano. O registry só expõe a redução nos caminhos comuns (`Block`, `FarmlandBlock`, `TurtleEggBlock`); owners especializados com retorno antecipado (hay, honey, slime, powder snow e tip de dripstone) retornam zero para não duplicar suas regras já conectadas.
- [x] Testes cobrem a ordem de redução/adição no cálculo de distância, a seleção das famílias de owner, rejeição de IDs de estado fora do registry e limites finitos `[0,1]`; `cargo +stable fmt --all`, testes focados e `cargo +stable check --locked -p horizon-engine` passaram. O loader de `MovementProperties` também rejeita coeficientes não finitos, com regressão NaN no fixture. A suíte workspace, build release, smoke `--help`/`--version`, `fmt --check` e `git diff --check` passaram antes da checagem do último limite; os testes focalizados/check posteriores passaram.
- [ ] O loader agora tem consumidor e não gera warning de campo não lido. Ainda não existe integração completa de `fall_on`, `step_on` ou `bounce_on`; em particular, farmland, ovos, som de honey e salto/impulso seguem sem execução dos callbacks pelo runtime. Para destruição de ovos por jogador, primeiro é preciso levar `spawn-protection`/autorizações ao contexto PLAY (a propriedade já é parseada, mas não é passada ao runtime); mob griefing e entidades gerais também não estão implementados. Sem exporter oficial executado ou cliente vanilla; movimento/sobrevivência continua parcial.

### Continuação: dispatch do dano de queda via owner do registry — 2026-12-01

- [x] PLAY obtém `FallDamageCallback` do `BlockLandingRegistry` para o estado de suporte carregado e usa os campos tipados de source (`fall`/`stalagmite`), distância adicional e multiplicador no pipeline comum de proteção/saúde. Suporte ausente ou não carregado conserva o callback-base seguro. Removida a tabela duplicada de nomes/propriedades em `survival.rs`; os sons específicos de honey/powder snow ainda usam o nome do bloco apenas para apresentação.
- [x] Testes do registry cobrem callbacks base/farmland/turtle egg, multiplicadores de hay/honey/slime/powder snow e source/distância de pointed dripstone; o teste de saúde continua cobrindo o cálculo genérico. `cargo +stable fmt --all`, testes filtrados de `block_landing` e `fall_damage_uses_distance_and_callback_multiplier`, e `cargo +stable check --locked -p horizon-engine` concluíram com código zero. `git diff --check` passou.
- [ ] Isto apenas conecta os argumentos do callback ao cálculo atual de dano; não executa o `fallOn` completo (eventos, bounce, callbacks por entidade/estado, som/partículas completos ou gravidade/velocidade autoritativa). Sem exporter oficial executado nem cliente vanilla; manter movimento/sobrevivência parcial e a estimativa global (~40% ±5) inalterada.

### Continuação: feedback e parâmetros de som pelo owner carregado — 2026-12-01

- [x] PLAY não escolhe mais feedback de honey/powder snow comparando nomes de bloco: `BlockLandingRegistry::feedback` retorna uma família tipada baseada no owner exportado. Isso direciona o evento/som de honey slide e a regra de som pequeno/grande de powder snow; bloco sem chunk ou fora do registry cai no comportamento genérico seguro.
- [x] O som de queda do honey agora também usa volume/pitch do `SoundType` exportado pelo owner, aplicando os multiplicadores vanilla `0,5` e `0,75`; o teste de registry confirma a retenção dos parâmetros, e os testes de feedback sonoro e registry passaram. `cargo +stable fmt --all`, testes focados de `horizon-world`/`horizon-engine`, `cargo +stable check --locked -p horizon-engine` e `git diff --check` concluíram com código zero.
- [ ] Ainda não há prova de som/evento em cliente Java nem execução completa do `fallOn`; os demais efeitos seguem limitados ao que PLAY mantém. Exporter Java/runtime oficial continua indisponível no ambiente. Movimento/sobrevivência permanece parcial; índice global mantido em ~40% ±5.

### Continuação: contrato de `HoneyBlock.fallOn` em mock server-world — 2026-12-01

- [x] O mock-world de `BlockLandingRegistry` agora registra a ordem do callback honey: som de slide, evento 54, dano com source `fall`/multiplicador 0,2 e som de queda somente quando o caminho comum retorna sucesso, com volume/pitch escalados por 0,5/0,75. A regressão `honey_fall_on_orders_effects_and_scales_fall_sound` passou junto dos testes de feedback e `cargo +stable check --locked -p horizon-engine`; fmt e `git diff --check` passaram.
- [ ] É cobertura unitária do callback server-side, não integração do PLAY. Honey ainda é executado parcialmente pelo handler de movimento atual e não há prova de cliente Java. Step-on de ovos e bounce/impulso não estão ligados ao PLAY; para ovos falta disponibilizar a checagem real de spawn protection no contexto da sessão. Manter corte 2 parcial e índice global ~40% ±5.

---

### Continuação: contexto espacial das loot tables — 2026-11-30

- [x] Antes de remover o bloco, PLAY captura os estados dos blocos carregados e o bioma disponível num cubo de 3×3×3 ao redor da posição quebrada e entrega o snapshot ao evaluator de loot. `minecraft:location_check` agora avalia offsets, bloco/tags, propriedades de estado e bioma.
- [x] Isso corrige as condições das loot tables vanilla 26.3 de `tall_grass` e `large_fern` (4 condições em 2 tabelas): a metade superior/inferior só solta drops quando a metade vizinha correspondente existe. Blocos não carregados não são inventados como ar; sem snapshot a condição falha.
- [x] `minecraft:table_bonus` usa o encantamento da ferramenta e a chance correspondente ao nível, limitado ao último índice da tabela. A condição aparece 20 vezes nas loot tables vanilla de folhas, alterando corretamente a chance de mudas/gravetos com Fortune.
- [x] O modificador `minecraft:apply_bonus` agora segue as fórmulas 26.3 `ore_drops`, `uniform_bonus_count` e `binomial_with_bonus_count`, usando o encantamento da ferramenta. Essas fórmulas aparecem 32 vezes nas loot tables de blocos, incluindo minérios, ametista, plantações e creaking heart; foram comparadas com `origin/main::LootContext::modifiers`.
- [x] `minecraft:copy_state` copia propriedades do bloco destruído para o componente de item `minecraft:block_state` e o PLAY serializa esse componente. Isso cobre 10 usos vanilla 26.3, incluindo honey level de bee nest/beehive e pose de copper golem statue.
- [x] O contexto de loot captura NBT do block entity antes da quebra. `copy_components` agora cobre custom/item name, lock, note block sound, conteúdo/loot table de containers, abelhas, padrões/base de banner, decorações/conteúdo de vaso e profile de cabeça. As conversões de block entity foram alinhadas às migrações 26.3 em `origin/main::datafix::fix_block_entity_tag`, `banner_patterns`, `player_head_profile` e `unpack_pot_decorations`.
- [x] PLAY materializa os drops no formato Saved ItemStack 26.3 e usa `SavedNbtContext` para obter os componentes wire tipados; isso aplica também `block_state`, componentes de `set_components`, dano e encantamentos sem duplicar codecs no engine.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Nenhum teste foi executado.
- [ ] `tooltip_display` e `rarity` ainda não têm origem/representação copiada do block entity neste contexto. Components fora dos codecs implementados em `SavedNbtContext` não são materializados. Campos de predicado de localização não suportados continuam falhando fechados. As sequências nomeadas seguem integradas apenas à mineração; faltam outras fontes de loot e validação Java.

### Continuação: callbacks de mineração e recipe unlocks — 2026-11-30

- [x] O fluxo PLAY chama `TurtleEggBlock.playerDestroy` após drops/XP e chama `IceBlock.playerDestroy` com a verificação de Silk Touch. O primeiro reduz a quantidade de ovos restantes e emite os eventos vanilla; o segundo converte gelo em água quando a dimensão/apoio permitem. Alterações e eventos resultantes são salvos e publicados.
- [x] As ferramentas passadas às loot tables agora incluem item, quantidade e encantamentos resolvidos pelo registry 26.3; o predicado vanilla `minecraft:tool/can_silk_touch` passa a reconhecer Silk Touch. Esse predicado é usado por 147 loot tables vanilla de blocos no bundle 26.3.
- [x] O contexto de mineração marca `THIS_ENTITY` para jogador quebrando o bloco, conforme `Items::block_drops_by_player` na referência. `entity_properties` vazio para `this` agora funciona; esse critério aparece nas duas tabelas vanilla que precisam dele: neve e chorus flower.
- [x] O evaluator de loot agora suporta `minecraft:match_block`, incluindo listas/tags de bloco e filtros de propriedades de estado (`state`). O critério aparece em 190 loot tables de blocos no bundle 26.3, cobrindo casos como slabs duplos, metade de portas, idade de crops, cabeças de camas e quantidade de velas.
- [x] Mineração usa `LootTable.random_sequence` em vez do RNG global para gerar os itens. As sequências nomeadas estão no novo módulo server-side `horizon-world::random_sequences`, são carregadas de `data/minecraft/random_sequences.dat` e persistidas após o roll.
- [x] Recipe unlocks cobrem os triggers `tick`, `inventory_changed` (itens, contagem e slots ocupados), `recipe_unlocked` e entrada do jogador na água (`enter_block` para os barcos).
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram; nenhum teste ou build release foi executado.
- [ ] Persistem lacunas: estados individuais de critérios de advancements não são salvos; callbacks especiais de outros blocos e o contexto completo de loot (predicados com campos de entidade, bioma e origens de localização) ainda não acompanham a referência. As sequências dedicadas estão ligadas apenas à mineração de blocos, não a todas as outras fontes de loot. O `block_entity` citado pela camada de loot nativa da `main` é específico à extensão de mods; ela não é necessária ao cálculo das tabelas vanilla que estamos portando agora.

### Continuação: modificadores da mineração survival — 2026-11-30

- [x] O cálculo de progresso de mineração agora inclui o atributo `minecraft:mining_efficiency`, o nível de Efficiency da ferramenta (`nível² + 1`), `minecraft:block_break_speed`, Haste, Conduit Power e Fadiga de Mineração.
- [x] Também aplica velocidade submersa com `minecraft:submerged_mining_speed` e Aqua Affinity no capacete; o estado de olhos submersos usa a amostra PLAY existente. Nomes de encantamento são resolvidos no registry dinâmico 26.3.
- [x] Comparado à ordem de `Game::destroy_progress` em `main/crates/horizon-client/src/game/hand.rs`, atributos em `game/enchant_effects.rs` e `PlayerEffects::mining_speed_factor` em `main/crates/horizon-sim-data/src/effects.rs`; Fadiga usa `horizon_core::jmath::pow` como a referência. `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram; sem testes ou dependências client-side.
- [ ] Ainda faltam atributos e efeitos vindos de equipamento/modificadores em geral, regras de ferramenta sobrescritas no stack, ordem exata de amostragem dos olhos no tick, validações de proteção de spawn/world border no início da mineração e conferência end-to-end com cliente Java.

### Continuação: baús simples e duplos com NBT autoritativo — 2026-11-30

- [x] O código de interação com baú vanilla, trapped chest e copper chest resolve metades pelo estado (`type`, `facing` e bloco igual), envia `minecraft:generic_9x3` ou `minecraft:generic_9x6` e mantém a ordem da `ChestMenu` (metade direita antes da esquerda).
- [x] Click esquerdo/direito e shift-click transferem stacks entre 27/54 slots do baú e o inventário do jogador. Cada metade persiste `Items` em seu chunk via `WorldDimension::update_block_entities`; funciona também se as metades estiverem em chunks diferentes. Fechar/desconectar devolve o cursor ao inventário ou o ejeta como item drop.
- [x] Antes de cada click e após movimento aceito, o servidor confirma que o menu ainda corresponde às mesmas metades do baú e que todas continuam no alcance vanilla de interação (`reach + 4`, medido da posição dos olhos até a caixa do bloco). Se inválido, fecha a tela, devolve o cursor e sincroniza o inventário sem escrever no baú.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram; não foram executados testes nem sessão Java para validar esses menus em runtime.
- [ ] Ainda falta validar pairing, NBT e fechamento com uma sessão Java. A checagem de alcance acompanha a referência, que usa alcance geométrico e não exige linha de visão. Também faltam trava `Lock`, openers/animação e sinal redstone do trapped chest. Shift-click não replica ainda toda a ordenação de slots do `ChestMenu`; crafting/furnace/etc. continuam sem menu.

### Continuação: perigos ambientais básicos do jogador — 2026-11-30

- [x] O carregamento server-side agora vincula o `SuffocationRegistry` compartilhado aos dados vanilla de colisão e ao tag `minecraft:causes_suffocation`; as exceções para farmland/path, pistões, folhas, vidro, copper grate e shulker seguem o mapeamento do owner da `main`.
- [x] O adapter de colisão deixou de rejeitar consultas de sufocamento. A cada tick de sobrevivência, PLAY verifica se a forma sufocante intersecta a caixa fina dos olhos (`width * 0,8`, altura `1e-6`) e aplica `minecraft:in_wall` pelo pipeline comum de dano. Criativo e Espectador são imunes conforme o modo; resistência e cooldown permanecem no pipeline compartilhado.
- [x] O pacote `damage_type` precisa conter `minecraft:in_wall`; ausência agora é detectada ao carregar os recursos, não no primeiro dano em jogo. `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Sem testes ou crates client-side.
- [x] O mesmo tick também aplica `minecraft:out_of_world` com 4 pontos por tick abaixo de `Level.getMinY() - 64`; Espectador é imune, mas Criativo continua recebendo dano do void conforme a referência. Os dois tipos de dano são validados durante o carregamento do bundle.
- [x] O tick consulta fogo normal/fogo das almas, acompanha `fire_ticks` e `burning_time`, aplica `in_fire`, `on_fire` a cada 20 ticks e lava a cada tick; o toque em água apaga o fogo, Espectador não queima e Resistência ao Fogo/encantamentos passam pelo tratamento server-side. O bit de fogo da metadata é atualizado no próprio cliente e nos snapshots dos outros jogadores.
- [x] Afogamento agora acompanha o ar (300 máximo, +4 ao respirar, Respiração/`oxygen_bonus`, Water Breathing, bubble column e gamerule `drowning_damage`), aplica `minecraft:drown` a cada ciclo de 20 ticks sem ar e envia metadata de ar ao jogador. `Air` e `Fire` também são lidos/salvos em `playerdata`.
- [x] Contato de survival também aplica dano de cactus, campfire/soul campfire acesa, magma ao pisar sem agachar e sweet berry bush madura enquanto o movimento horizontal do tick alcança o limite vanilla. Frost Walker nas botas protege de magma e campfire. Os tipos passam pelo pipeline comum de armadura, resistência e cooldown e são validados na inicialização.
- [x] O contato com lava cauldron aplica o mesmo dano/ignição de lava; water cauldron e powder snow cauldron apagam fogo. A interseção atual usa o bloco ocupado pelo jogador, não o volume de conteúdo da cauldron.
- [x] O jogador acumula 1 `TicksFrozen` por tick dentro de powder snow até 140, descongela 2 por tick fora/imerso por armadura imune, zera ao tocar fogo/lava e recebe dano `minecraft:freeze` a cada 40 ticks já totalmente congelado. A tag `freeze_immune_wearables` é consultada pelos slots de armadura; `TicksFrozen` persiste no playerdata e na metadata de si e dos outros jogadores (index 7).
- [ ] Ainda faltam congelamento por temperatura/chuva, callbacks completos de powder snow (afundar, movimento e partículas), tracker completo `EntityFluidInteraction`, fluidos customizados e troca de dimensão. O contato atual considera ocupação de células do corpo; cauldron ainda não testa o volume de conteúdo. A ordem combinada dos danos não foi validada tick a tick contra o owner dedicado da `main`; sem verificação end-to-end com cliente Java.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram após essa fatia. Sem testes ou crates client-side.

### Continuação: crafting 2×2 no inventário do jogador — 2026-11-30

- [x] `LootData` mantém as receitas `crafting_shaped` e `crafting_shapeless` em ordem determinística, incluindo o overlay de data packs já carregado no recurso server-side.
- [x] O matcher de receitas agora recebe grade e dimensões explicitamente, aceita grades vanilla de até 3×3 e mantém o uso atual da grade 2×2. Isso prepara a mesma implementação de receitas para a mesa, sem duplicar o parser.
- [x] A interação abre `minecraft:crafting`; cada sessão mantém sua grade 3×3, calcula resultado no servidor e trata clicks básicos nos ingredientes/inventário e retirada do resultado. A distância e a permanência do bloco são verificadas em movimento e a cada tick.
- [x] Ao fechar ou desconectar, a grade da mesa volta ao inventário e excesso vira item no mundo; na morte respeita `keep_inventory` e envia o fechamento do menu.
- [x] Shift-click da saída fabrica repetidamente enquanto a receita segue válida e o resultado inteiro cabe no inventário; shift-click de ingrediente/inventário move stacks entre grade e storage.
- [x] Quick-craft por arraste na mesa reconhece os estágios do protocolo e os modos vanilla de distribuição uniforme, um por slot e preenchimento no Criativo; slots duplicados/incompatíveis são recusados e uma ação comum interrompendo o arraste o cancela.
- [ ] Recipe book anuncia e coloca receitas shaped/shapeless suportadas em grades 2×2/3×3 e persiste as quatro opções vanilla de abrir/filtrar; ainda faltam `CraftRecipe`, unlocks de receitas por advancement, receitas especiais, resultados com componentes e suporte completo a predicados/componentes de ingrediente. Sem validação com sessão Java.
- [x] O grid 2×2 do inventário aceita clicks autoritativos nos slots 1–4. O servidor recalcula o resultado das receitas por item/tag e rejeita o slot de resultado enviado pelo cliente como fonte de verdade; click esquerdo retira o resultado, consome um item de cada slot usado e sincroniza de novo o conteúdo.
- [x] Itens que ficam no grid ao desconectar voltam ao inventário; o excedente vira item drop server-side em vez de desaparecer.
- [ ] O suporte atual cobre receitas shaped/shapeless com resultados sem componentes, incluindo placement do recipe book com tags de ingrediente expandidas contra os recursos carregados. Faltam componentes/predicados de ingrediente e saída e receitas especiais. Condições de mod não são avaliadas; receitas com `neoforge:conditions` são ignoradas.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Sem testes e sem crates client-side.

### Continuação: colisão entre jogadores no movimento PLAY — 2026-11-29

- [x] O resolver de movimento agora consome snapshots server-side de outros jogadores, converte cada pose em uma AABB vanilla e inclui esses volumes na consulta de colisão e no teste de espaço livre ao trocar de pose. Exclui a própria entidade e jogadores em Espectador; ordena por entity id para manter a resolução determinística.
- [x] Comparado com o contrato de `horizon-world::EntityMovementWorld` e a coleta de entidades usada por `origin/main`; a implementação cobre somente as entidades player que o runtime atual possui. Não adiciona dependências client-side.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Sem testes executados e sem validação multiplayer Java nesta etapa.
- [ ] Ainda faltam colisões com mobs, projéteis e outras entidades, empurrão recíproco ao colidir, índice espacial por chunk e sincronização por dimensão; os snapshots podem estar até um tick atrasados entre sessões. Não declarar colisão vanilla completa.

### Continuação: Unbreaking na durabilidade de ferramenta — 2026-11-29

- [x] O engine resolve `minecraft:unbreaking` pelo registry dinâmico 26.3 e aplica o efeito vanilla `minecraft:item_damage` no desgaste de ferramenta após mineração: para cada ponto, a probabilidade restante é `1 / (nível + 1)`, usando `next_float` do RNG de mundo do runtime. Unbreakable, componentes removidos, durabilidade máxima do stack e quebra da ferramenta mantêm o comportamento existente.
- [x] Comparado com `origin/main::horizon-items/src/enchant.rs`: o dado vanilla do efeito é `remove_binomial` com chance `nível / (nível + 1)` de remover cada ponto; o port mantém a distribuição e o número de draws para os níveis normais. Nenhum crate client-side foi adicionado.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram sem warnings após a integração.
- [ ] A avaliação ainda não consome payloads de efeitos de encantamento customizados/datapacks; não houve sessão Java para verificar desgaste, quebra e sincronização de inventário. Overrides de `minecraft:tool` recebidos no stack também não estão integrados.

### Continuação: pose e metadata de jogadores replicados — 2026-11-29

- [x] A caixa de colisão e a altura dos olhos server-side agora acompanham as poses em pé, agachada e nadando; a escolha valida espaço livre no mundo residente antes de assumir uma pose e recua para uma pose menor quando necessário.
- [x] O snapshot de jogadores transmite a pose vanilla (metadata index 6) e os flags de agachamento/corrida (index 0) a outros clientes Java ao entrar ou quando mudam. A restauração após respawn retorna a pose a `STANDING`.
- [x] A pose responde também ao pacote de input de agachamento, não depende de chegar outro pacote de posição; alcance de mineração/uso de bloco e posição vertical de item drop usam a altura dos olhos da pose atual.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Nenhum crate client-side foi compilado; sem teste end-to-end nesta etapa.
- [ ] A amostra de olhos/água e a escolha de pose ainda ocorrem ao receber movimento, não no tick e ordem exatos de `main`; fall-flying, spin attack, sono, escala, colisões com entidades além de players, efeitos de bloco ao aterrissar e movimentação de jogadores entre dimensões continuam pendentes. O movimento do jogador ainda não possui aceleração/gravididade autoritativa completa; não declarar paridade vanilla.

### Continuação: contexto de colisão de jogador — 2026-11-29

- [x] O provider de colisão agora recebe o estado de agachamento como `isDescending` (usado por scaffolding) em vez de inferi-lo da velocidade vertical. A armadura de pés é lida do inventário server-side e permite a colisão de topo de powder snow quando o jogador usa leather boots; distância de queda também chega ao cálculo contextual.
- [x] As chamadas de movimento e pose passam esse snapshot sem depender de client crates. `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram; sem testes executados.
- [ ] Continua faltando estado dinâmico de block entities (shulker aberto/pistão móvel), poses/efeitos que alteram colisão, stand-on-fluid por encantamento/efeito, colisão com entidades e callbacks de aterrissagem. A amostra de posição do pacote e o uso de estados mutáveis de inventário precisam de mais comparação/runtime Java.

### Continuação: estado de natação server-side — 2026-11-29

- [x] PLAY agora mantém `swimming` e a amostra anterior de olhos submersos. A transição usa a regra compartilhada `horizon_world::swimming::update`: sprint + água profunda + bloco de água sob os pés inicia nado; nado ativo exige sprint e contato com água para continuar. O estado alimenta o ramo de estatística/exaustão `swim_one_cm`.
- [x] A consulta usa posição já aceita, tag de fluidos de água e limites de chunk carregado; não lê renderer/input/client crates. `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram sem warnings após remover argumento obsoleto. Sem testes.
- [ ] A amostra anterior de olhos é atualizada na chegada de movimento, não no tick-base vanilla. A pose/caixa de colisão ainda não muda para swimming/crawling, a abilidade de voo não bloqueia o nado, entidades/passengers não existem e estatísticas continuam sem persistência. Não declarar natação vanilla completa.

### Continuação: dano de queda no PLAY — 2026-11-29

- [x] O acumulador de queda já existente agora é consumido quando a colisão server-side confirma aterrissagem. O dano usa `minecraft:safe_fall_distance` e `minecraft:fall_damage_multiplier` do catálogo de atributos, com defaults vanilla 3 e 1 apenas se o bundle não contiver essas entradas.
- [x] A regra global `fall_damage` desativa o dano; água e modos Criativo/Espectador também o suprimem. Dano restante passa por `ServerPlayerCombat` usando `minecraft:fall`, atualiza a saúde autoritativa e será sincronizado no ciclo PLAY.
- [x] `cargo +stable fmt --all` e `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` passaram. Não foram executados testes, builds release ou crates client-side.
- [x] A redução de encantamentos agora consulta os slots de armadura e os tags do tipo de dano: Protection soma nível, Fire/Blast/Projectile Protection somam 2 por nível quando o tipo pertence ao tag correspondente, e Feather Falling soma 3 por nível para `minecraft:fall`. O total é limitado a 20 e aplicado pelo redutor compartilhado `ServerPlayerCombat`; IDs vêm do registry dinâmico 26.3.
- [x] O efeito Resistência agora fornece seu amplificador ao redutor compartilhado. A regra `bypasses_resistance` do tipo de dano continua sendo respeitada pelo código comum; o dado ativo é usado em queda, dano mágico/veneno, wither e dano por fome.
- [x] A consulta de encantamentos foi conectada aos caminhos de dano já ativos: queda, dano mágico/veneno e wither. O adapter do tick de fome continua sem equipamento; os tipos de dano ainda ausentes do PLAY não são cobertos por esta conexão.
- [x] `cargo +stable fmt --all` e `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` passaram após esta integração; sem testes, build release ou crates client-side.
- [ ] Ainda falta usar o callback vanilla de aterrissagem por bloco: slime, feno, mel e neve fofa, além de sons/partículas e efeitos de bloco. Durabilidade da armadura e chamadas de dano de futuras famílias de gameplay ainda precisam ser ligadas ao equipamento. O acúmulo depende do movimento PLAY aceito e o fluxo não foi validado end-to-end com cliente Java. Não declarar dano de queda plenamente vanilla.

### Estado do checkout verificado — 2026-11-29

- Branch de trabalho `BorizonV26.3`; HEAD local verificado: `7af31c085f6a7230d1f10b2c2ba4383d0c99c267` (`Continue server-side PLAY survival gameplay`).
- `origin/main` permanece referência somente de leitura. Esta etapa alterou apenas `crates/horizon-engine/src/survival.rs`, `crates/horizon-engine/src/play.rs` e este roadmap; sem push.
- A continuação local ainda não foi commitada. Além dos módulos PLAY/saúde, esta etapa alterou `inventory.rs` e `resources.rs` para ler encantamentos dos slots e IDs dinâmicos. O snapshot/checklist histórico abaixo não representa por si só o estado atual completo; consulte entradas datadas e confirme código antes de estimar paridade.

### Continuação: exaustão de movimento na água — 2026-11-29

- [x] Movimento aceito consulta fluidos server-side na caixa do jogador e distingue contato do corpo de olhos submersos; isso seleciona os ramos `walk_on_water` e `walk_under_water` da API compartilhada de estatísticas/exaustão.
- [x] `on_climbable` usa a tag `minecraft:climbable` e reconhece a exceção vanilla de trapdoor aberta alinhada com ladder abaixo; o cálculo só lê recursos e estado do mundo server-side.
- [x] `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram; sem testes nem crates client-side.
- [ ] Snapshot histórico supersedido pela entrada “estado de natação server-side” acima: `swimming` já tem transição parcial. `fall_flying` e estatísticas persistentes continuam desconectados. A altura de fluido usa `FluidState` e fluido compatível acima, mas não consulta `camera_height_at`/face sturdy para fonte sobre bloco sólido; a consulta de climbable ainda não mantém a última posição escalável como o owner vanilla. Não declarar exaustão de movimento completa.

---

### Continuação: consumables e efeitos no PLAY — 2026-11-29

- [x] `RegistryBundleExporter` exporta `food`, `consumable` pelo `Consumable.CODEC` e `use_remainder` pelo codec oficial. O runtime agora carrega todos os itens consumíveis, inclusive os que não são comida (leite e garrafa ominosa); duração omitida usa o default vanilla de 1,6 s.
- [x] `UseItem` inicia e cancela uso por mão/slot, aplica fome e saturação quando houver `FoodProperties`, consome a pilha fora do Criativo e processa sobra na mão/inventário/drop.
- [x] Efeitos padrão de `items.json` agora reconhecem `apply_effects`, `remove_effects`, `clear_all_effects`, `play_sound` e `teleport_randomly`. Efeitos são sincronizados ao próprio jogador e replicados aos outros jogadores conectados; são removidos ao expirar e no respawn. Duração/amplificador alimentam regeneração, veneno, wither e fome; efeitos instantâneos de cura/dano/saturação também têm caminho server-side.
- [x] Componentes `consumable` recebidos como `Raw` agora são decodificados pelo formato de stream 26.3, incluindo efeitos `apply_effects`, `remove_effects`, `clear_all_effects`, `play_sound` (holder direto ou registrado) e `teleport_randomly`; IDs de efeito/som e tags são validados. A resolução de `remove_effects` por tag usa os IDs exportados em `registry-tags.nbt` quando presentes.
- [x] Cadeias `MobEffectInstance.Details.hidden_effect` agora são preservadas tanto no JSON padrão quanto no componente `Raw`. A sobreposição de efeitos delega à implementação compartilhada `horizon_world::status_effect::EffectInstance::update`; os nós ocultos perdem duração junto com o efeito ativo e são promovidos/sincronizados quando o ativo expira.
- [x] O componente mantém som configurado, animação comer/beber e `has_consume_particles` para defaults e patches `Raw`. Ao consumir, o servidor emite 16 partículas do stack com orientação/velocidade do jogador, o som e pitch de comer/beber e o burp de comida; a fila PLAY replica as partículas, sons e status de conclusão aos jogadores próximos.
- [x] O uso com duração permanece ativo até completar ou ser cancelado; a mão selecionada, troca de slot e item removido invalidam o estado. O servidor replica aos demais jogadores a flag vanilla de item em uso e qual mão está usando.
- [x] A replicação entre sessões inclui mão principal, mão secundária e os quatro slots de armadura; alterações de equipamento são enviadas por `SetEquipment`, tanto no primeiro spawn como nos ticks seguintes.
- [x] Efeitos ativos são persistidos em `players/data/<uuid>.dat` no formato vanilla `active_effects`, incluindo cadeia `hidden_effect`; no login, IDs são resolvidos pelos registries, os efeitos são restaurados e enviados ao próprio cliente. Efeitos já são replicados entre jogadores.
- [x] Chorus fruit agora respeita `diameter` e `directional_particles`, com tentativa de até 16 destinos, validação de chunk/volume e emissão do evento de partículas direcionais; a implementação foi comparada à API `TeleportConsume` da referência `main`.
- [x] Conferência contra `main`: os flags de `LivingEntity.DATA_LIVING_ENTITY_FLAGS` usam bit 0 para item em uso e bit 1 para mão secundária; metadata index 8 é enviado aos outros clientes quando o estado muda. Os efeitos seguem o codec NBT vanilla `active_effects` / `hidden_effect`. `cargo +stable fmt --all -- --check`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram após estas alterações. Não foram executados testes nem crates client-side.
- [ ] Limitações: o PLAY só inicia usos de consumables, ainda sem arco, escudo, tridente, spyglass, horn e crossbow; o tempo decorrido e o progresso de uso não são enviados como estado dedicado. Modificadores de atributos e absorção não estão completos, e faltam estatísticas/advancements. A busca do Chorus ainda não consulta a tag `consumable_does_not_teleport_to`, collision context completo, world border ou dimensão atual de cada jogador; o evento/som de teleporte ainda são enviados apenas ao jogador que comeu. Não declarar paridade vanilla.

---

## Histórico de commits desta branch (após checkpoint b58fd1c313)

### Continuação: reparo de equipamento por Mending — 2026-11-28

- [x] O pickup server-side de XP agora procura itens danificados com `minecraft:mending` na mão principal selecionada, mão secundária e slots de armadura; repara até dois pontos de durabilidade por ponto de XP e concede ao jogador somente o XP não consumido. A durabilidade padrão vem de `LootData`, `MAX_DAMAGE` do stack tem precedência, `DAMAGE` é atualizado sem remover componentes não relacionados e o menu completo é sincronizado após reparo.
- [x] O ID do encantamento é resolvido do registry dinâmico ao carregar `ServerResources`, sem reconstruir/clonar os registries durante o tick. A escolha aleatória mantém ordem `mainhand, offhand, feet, legs, chest, head` e usa RNG privado da sessão em vez do RNG global de XP/world.
- [x] Comparação somente de leitura com `origin/main::game/enchant_effects.rs` e `game/item_entities.rs`: a referência escolhe uma peça danificada em `EquipmentSlot.VALUES`, itera enquanto há XP e equipamento elegível, usa RNG da entidade, aplica o efeito `repair_with_xp` e concede apenas o restante. O comportamento vanilla padrão de reparo (2 durabilidade por XP) e a seleção/ordem dos slots foram portados; a implementação local não executa hooks de plugin nem avalia payloads de efeitos de enchantment de datapack.
- [x] Testes de inventário cobrem reparo parcial, XP restante após concluir reparo, preservação de componentes, exclusão de itens não equipados/não encantados e escolha determinística entre slots pelo RNG privado. `inventory::tests` — 12/12. Após a implementação seguinte de merge de items, a suíte consolidada passou 87/87 e `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. O teste com bundle oficial 26.3 também confirmou ID Mending e durabilidade de diamond pickaxe. Nenhum crate client-side foi compilado.
- [ ] Limitações: o RNG individual é semeado pelo UUID (não reproduz o seed interno efêmero de `Entity.random` vanilla); o cálculo usa a regra vanilla fixa de 2:1 e não interpreta efeitos `repair_with_xp` customizados nem dispatch de plugins. Pickup sound/animação e teste de coleta com cliente Java continuam pendentes.

### Continuação: fusão de dropped item entities — 2026-11-28

- [x] O tick de item entities agora tenta fusão a cada 2 ticks quando o item mudou de bloco no movimento e a cada 40 ticks quando permaneceu no mesmo bloco. Só combina stacks de mesmo item e componentes, dentro da caixa do item inflada horizontalmente por 0,5, quando ambos são mergeable (idade <6000, abaixo do max stack e sem pickup delay infinito). A transferência parcial respeita o limite de 64 do `ItemEntity.merge`, escolhe a pilha maior como receptora, propaga o maior pickup delay e a menor idade, e não decrementa os sentinelas de delay infinito. `MAX_STACK_SIZE` do stack tem precedência sobre os dados vanilla `LootData`.
- [x] Comparação somente de leitura com `origin/main::game/item_entities.rs` e `entities::merge_with_neighbours`: foram reproduzidas cadências 2/40, boxes, `same_item_same_components`, eligibility, merge parcial e limites de idade/pickup delay. O owner usa `tickCount` próprio separado da idade, pois merge atualiza idade sem reiniciar a cadência.
- [x] O índice espacial é construído lazy no primeiro scan efetivo do tick, ordenado por entity ID e atualizado/removido incrementalmente durante movimento/fusões; ticks sem merge não fazem comparação global de pares nem constroem o índice. Testes cobrem merge estacionário, merge móvel, transferência parcial quando o total excede 64, componentes equivalentes em ordem diferente, componentes distintos, delays infinitos em `i16::MAX`/`u32::MAX`, busca através de célula adjacente e rejeição de caixas que só se tocam.
- [x] Auditoria de contagens overstacked descobriu que `room.min(from_count)` podia ser negativo quando `MAX_STACK_SIZE` declarado excedia o limite efetivo de 64. A transferência agora tem piso zero e teste prova que pilhas 70/60 não têm suas contagens corrompidas nesse caso.
- [x] O tick deixou de clonar a entidade inteira (incluindo vetores de componentes do stack) antes de resolver movimento; usa referência imutável e captura somente posição/velocidade necessárias antes da mutação. É redução de cópia no caminho quente, sem benchmark ou alegação de ganho medido.
- [x] `item_entity::tests` — 7/7; validação consolidada `cargo +stable test --locked -p horizon-engine --lib` — 89/89; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Nenhum crate client-side foi compilado.
- [ ] Não houve teste com cliente Java; o índice spatial não foi benchmarked e nenhum ganho medido deve ser alegado. O lifecycle de item entities ainda não persiste itens por chunk, nem porta fluidos, dano de lava, bubble columns, sounds/particles ou todos os critérios de chunk unload. Não há integração com eventos/plugin API.

### Correção: formato 26.3 do respawn em playerdata — 2026-11-28

- [x] A comparação com `origin/main::save/respawn.rs` encontrou que o DataFixer transforma `SpawnX/Y/Z`, `SpawnAngle`, `SpawnDimension` e `SpawnForced` em `respawn:{pos,angle,dimension,forced}`, depois transforma `angle` em `yaw` e cria `pitch`. O parser local era executado após `update_player`, mas ainda lia somente as chaves antigas, perdendo o ponto individual migrado.
- [x] O parser agora lê o composto `respawn` 26.3, valida pos/yaw/pitch, carrega dimensão, forced, yaw e pitch; mantém fallback de leitura das chaves antigas. O save da sessão grava o ponto individual no mesmo composto, sem apagar dados existentes quando não há configuração carregada.
- [x] Testes cobrem o formato nested, round-trip completo de yaw/pitch/forced e migração DataFixer iniciada na versão 4313. Testes focados: `player_data::tests` — 5/5. Validação final desta retomada: `cargo +stable test --locked -p horizon-engine --lib` — 75/75; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Nenhum crate client-side foi compilado.
- [ ] Continua sem cama/âncora e sem set/clear de pontos via gameplay/comandos; ponto em dimensão não Overworld não é resolvido pelo runtime PLAY atual; não houve teste de desconexão/login via cliente Java.

### Continuação: desgaste de ferramentas ao minerar — 2026-11-28

- [x] `PlayerInventory::damage_hotbar_tool_with_unbreaking` aplica o efeito vanilla Unbreaking e então atualiza `DAMAGE`, usa durabilidade padrão ou `MAX_DAMAGE`, respeita `UNBREAKABLE`, preserva componentes não relacionados e remove o stack ao atingir o máximo. O caminho PLAY aplica `LootData::tool_damage_per_block` somente após quebra confirmada e sincroniza o inventário atualizado.
- [x] Comparação com `origin/main`: `ItemStack.mineBlock` só desgasta ferramentas em blocos que não quebram instantaneamente (`hardness != 0`); `ShearsItem` desgasta em qualquer bloco exceto fogo. A integração segue essas condições e usa a tag de fogo da tabela de loot server-side.
- [x] Testes focados do inventário: 8/8; a validação consolidada mais recente de `cargo +stable test --locked -p horizon-engine --lib` passou com 75/75 após merge e playerdata. `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Nenhum crate client-side foi compilado e não houve sessão Java.
- [ ] Limitações supersedidas em parte pela entrada “Unbreaking na durabilidade de ferramenta” acima: overrides de `minecraft:tool` no stack não são consultados por `LootData`, e não houve validação end-to-end com ferramentas/blocos no cliente. A regra de shears depende dos dados/tags carregados no bundle server-only.

### Continuação: entity-ticking de itens e XP-orbs — 2026-11-28

- [x] O tick compartilhado agora exige simultaneamente chunk residente e `entity_ticking_at` dos tickets da dimensão antes de mover/ticar item entities e XP-orbs; assim, entidades em chunks apenas carregados fora da simulation distance deixam de avançar, expirar ou iniciar scans de merge. Uma orbe ativa ainda pode encontrar outra entidade carregada como candidata no seu scan espacial.
- [x] Comparação com `origin/main`: o owner de entidades só agenda `Pending::Orb` quando `entity_ticking(at)` é verdadeiro; a dimensão local já mantém `ChunkTickets` com view/simulation distance dos jogadores, então o engine usa seus `Levels` server-safe em vez de portar o scheduler client-side.
- [x] Teste focado `play::tests::entity_simulation_uses_entity_ticking_ticket_range` passou (simulation distance 2, centro e borda interna ativos, chunk a distância 3 inativo). Validação consolidada após a alteração: suíte completa 79/79; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram.
- [ ] Não houve cliente Java. Forced tickets, portais e ticking de entidades de outras dimensões ainda não estão ligados ao runtime de gameplay.

### Continuação: atração de XP-orbs — 2026-11-28

- [x] O tick server-side agora seleciona o jogador vivo mais próximo a menos de 8 blocos medidos da posição dos pés da orbe; mantém o alvo anterior até ele morrer/desconectar ou exceder 8 blocos. A força aplicada segue `d=(alvo-orbe)/8`, `power=1-|d|` e `velocity += normalize(d) × power² × 0,1` quando `power>0`.
- [x] A posição usada para selecionar/reter alvo e o ponto de atração estão separados: o snapshot de jogador envia os pés e `y + eye_height/2`, usando a pose corrente suportada pela sessão. O owner compartilha snapshots por tick; o snapshot é removido no encerramento da sessão para evitar alvo desconectado retido.
- [x] Comparação direta com `origin/main::game/ordered_tick.rs`: a referência também mede distância aos pés, mantém o jogador em distância quadrada ≤64 e volta a escolher sob `<64`; a fórmula e o destino `eyeHeight/2` foram verificados na implementação vanilla consultada durante a auditoria. Nenhum crate client-side foi compilado.
- [x] Testes focados `experience_orb::tests` — 12/12 na validação mais recente, incluindo cadence invertida e separação de pés (seleção) versus destino de atração. Suíte completa `cargo +stable test --locked -p horizon-engine --lib` — 80/80; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram.
- [ ] Não houve teste end-to-end com cliente Java. O movimento/colisão de orbe continua subset server-side; ainda não porta fluido/lava/powder snow, sons, interação completa com mundo, nem persistência/lifecycle/tickets. O ponto `eye_height/2` depende das poses que a sessão atual representa.

### Continuação: fusão de XP-orbs — 2026-11-28

- [x] O `ExperienceOrbStore` agora executa o scan a cada 20 ticks ativos, antes de aplicar o movimento, e só funde orbes com valor igual e IDs separados por múltiplo de 40, dentro da caixa vanilla expandida por 0,5. A orb receptora agrega `count`, preserva a menor idade, e o pickup concede `value × count` sem perda de XP.
- [x] Auditoria adicional corrigiu a checagem de cadence para usar a diferença absoluta dos IDs. A subtração unsigned anterior funcionava na direção de ID crescente, mas falhava quando a orbe compatível tinha ID menor (por exemplo, por chunk inativo); teste cobre ambos os sentidos.
- [x] Comparação com `origin/main`: `ExperienceOrb.canMerge` exige valor igual e diferença de IDs múltipla de 40; `scanForMerges` roda antes do movimento, agrega count e mantém a menor idade. O port mantém essa política e não compila `horizon-client`.
- [x] Por prioridade de performance, o scan consulta um índice espacial por células de 1 bloco construído sob demanda quando a primeira orbe ativa do tick chega à cadência de merge e atualizado incrementalmente conforme as orbes se movem/removem; evita comparar cada orb com todas as demais a cada scan e evita construir/manter o índice nos ticks sem scan ativo. Orbes fora dos chunks entity-ticking não avançam nem iniciam seus próprios scans; entidades carregadas próximas ainda podem ser encontradas por uma orb ativa, como esperado do scan espacial.
- [x] Testes direcionados cobrem merge e conservação de recompensa, cadence (inclusive ordem invertida dos IDs), chunk inativo, gravidade e expiração. O índice spatial é lazy para não ser reconstruído nos ticks sem scan ativo. Testes focados passaram 11/11; suíte completa posterior passou 79/79, com check, fmt e diff check.
- [ ] Homing foi portado na seção seguinte. Ainda faltam Mending, sons/level-up, persistência/tickets de orbes e teste end-to-end. O índice espacial ainda não foi benchmarked em carga; não alegar ganho medido.

### Continuação: recompensa de morte e XP-orbs server-side — 2026-11-28

Esta atualização supersede a nota do snapshot abaixo que ainda listava orbes de XP como ausentes.

### Continuação: respawn em ponto forçado salvo — 2026-11-28

- [x] `player_data` lê o composto 26.3 `respawn` após DataFixer e mantém fallback de leitura das chaves antigas, rejeitando NBT incompleto, ângulos não finitos e coordenadas fora dos limites. Ao receber `ClientCommand(action=0)`, um ponto forçado no Overworld prepara primeiro os chunks do destino e só usa o spawn global como fallback; a verificação exige espaço nos blocos dos pés/cabeça e rejeita líquidos/sólidos, além de reservar camas e âncoras ao resolver específico.
- [x] O pacote `SetDefaultSpawnPosition` continua anunciando o spawn global do mundo, distinto do destino individual. Isso evita substituir a bússola/spawn mundial quando um jogador reaparece em ponto próprio. A preparação tenta o ponto pessoal antes do fallback para não gerar/carregar ambos os lotes quando o primeiro é válido.
- [x] Comparação com `origin/main`: `guest_respawn` considera o ponto individual e `RespawnConfig::find_respawn_and_use` aceita um forced point genérico somente se os dois blocos forem permitidos; cama e âncora passam por validação e busca de posição próprias. O port local cobre só forced points no Overworld; a equivalência exata das flags server-side `SOLID`/`LIQUID` com `legacy_solid` da referência e o comportamento em runtime continuam sem validação.
- [x] Foram adicionados testes de parsing/limites do NBT e da regra de blocos. Nenhum crate client-side foi compilado e não houve teste com cliente Java.
- [ ] Ainda faltam definir/limpar pontos ao usar camas, âncoras e comandos, buscar safe stand-up positions, consumir cargas de âncora, permitir respawn em outras dimensões e validar o fluxo completo em servidor/cliente Java. Pontos pessoais em cama/âncora atualmente caem para o spawn global.

### Continuação: XP de blocos minerados — 2026-11-28

- [x] A quebra bem-sucedida agora consulta `horizon_world::level::removal::break_experience` e cria XP-orbs na posição central para blocos com XP: minérios elegíveis, sculk, sensores/shriekers/catalyst e spawners. A regra `block_drops=false` e modo Criativo suprimem recompensa; Silk Touch suprime o XP desses blocos, com a exceção vanilla de spawner.
- [x] Comparação com `origin/main`: `spill.rs` amostra `break_experience` antes da supressão por Silk Touch, usa o centro do bloco e só gera orbs quando `block_drops` está ligado; os ranges/consumo de RNG estão na função compartilhada `horizon-world::level::removal::break_experience`. O port local reutiliza essa tabela e sua divisão de orbs; a consulta de Silk Touch lê o componente de enchantments da ferramenta selecionada.
- [x] A área de coleta de XP agora usa a caixa em pé do jogador expandida por (1, 0,5, 1), comparável ao `Player.aiStep` da referência, com interseção estrita nas bordas. Testes cobrem coleta a distância e o limite exato da caixa.
- [x] Teste unitário da política cobre bloco sem XP, Criativo, `block_drops=false`, Silk Touch em minério, exceção de spawner e faixa de XP de minério. Validação atual: `cargo +stable test --locked -p horizon-engine --lib` — 66 passaram, 0 falharam/ignorados/filtrados; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Nenhum crate client-side foi compilado e não houve sessão Java.
- [ ] Limites: a quebra ainda não tem verificação end-to-end de XP no cliente; o RNG é o `loot_random` da sessão, não o owner RNG de nível vanilla, portanto distribuição/faixa está correta, mas a sequência global aleatória pode divergir. A condição de consumo pelo sculk catalyst não está ligada ao contexto de morte/XP; permanecem atração, merge, Mending, outras fontes de XP, persistência e lifecycle de orbs.

- [x] `experience::death_reward` porta `Experience::death_reward` de `origin/main`: sem XP quando `keep_inventory` ou spectator; senão `level.wrapping_mul(7).clamp(0, 100)`. A morte PLAY cria orbes apenas no caminho sem keepInventory e fora de spectator, antes de zerar os três campos de XP.
- [x] `ExperienceOrbStore` é owner server-side independente do client: players, item entities e XP-orbs compartilham um `EntityIdAllocator` atômico iniciado em 1, evitando colisão entre namespaces e mantendo IDs VarInt compactos. Valores split por `horizon_world::level::removal::orb_value`, UUIDs distintos, posição/velocidade, gravidade 0,03, colisão por caixa 0,5×0,5 via resolver server-side, idade até 6.000 ticks e pickup autoritativo de uma orbe por chamada.
- [x] Pickup usa interseção estrita entre caixa da orbe e a caixa do jogador expandida por (1, 0,5, 1), cooldown local de 2 ticks, concede pontos com a fórmula `Experience::give`/`Experience::needed` de `origin/main` e atualiza cliente por `TakeItemEntity` e `SetExperience`. Replicação usa `AddEntity` do tipo `minecraft:experience_orb`, metadata índice 8/serializer INT e `RemoveEntities`; novos spawns/metadata são enviados antes da animação de coleta.
- [x] Comparação direta: `origin/main::guest_die` calcula reward com `keep_inventory || game_mode == SPECTATOR`, e só chama `spawn_orbs(at, reward)` quando o sculk catalyst não consumiu XP; a divisão é via `ExperienceOrb::split`; `Experience::give` usa os mesmos thresholds 7+2L, 37+5(L−15), 112+9(L−30) e mantém a fração normalizada ao subir nível. O subset local reproduz reward, split, pickup e atualização de XP; a condição de sculk catalyst ainda não está portada.
- [x] Verificação consolidada da retomada: `cargo +stable test --locked -p horizon-engine --lib` — 66 passed, 0 failed/ignored/filtered; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Os testes cobrem sequência global player=1, item=2, orb=3, alocações concorrentes sem colisão, esgotamento em `i32::MAX` sem wraparound, parsing/validação dos dados de respawn, política de XP de mineração e limites de pickup. Nenhum crate client-side foi compilado e não houve sessão Java.
- [ ] Limitações: sculk catalyst pode consumir XP sem suprimir o spawn local; faltam homing/atração, merge de orbes, Mending, sons/level-up e fontes de XP de mobs/itens, persistência e lifecycle/tickets de orbes, fluidos/física completa e validação end-to-end. A fonte RNG de XP de mineração não é ainda o RNG vanilla de nível. Não declarar paridade vanilla.

- Branch `BorizonV26.3`; HEAD sincronizado `53151e95f` (`Merge pull request #3 from borizonrust/BorizonV26.3`), igual a `origin/BorizonV26.3`. `origin/main` continua somente como referência de leitura. A continuação de consumables/status effects descrita no início está em alterações locais não commitadas.
- [x] Retomada: drops de inventário na morte agora surgem em `position + (0, eye_height - 0,3, 0)`, não perto dos pés. `origin/main::guest_die` usa `g.eye_height() - 0,3`; os valores vanilla de pose são 1,62 em pé e 1,27 agachado (`origin/main::Pose::dimensions`). A sessão atual só representa esses dois estados; natação/planagem e escala seguem pendentes. Teste focado: 1 passou; suíte `cargo +stable test --locked -p horizon-engine --lib`: 50 passaram, 0 falharam/ignorados/filtrados; `cargo +stable check --locked -p horizon-engine`, `cargo +stable fmt --all -- --check` e `git diff --check` passaram. Nenhum crate client-side nem cliente Java foram executados.
- Já integrados: persistência parcial de posição/rotação, inventário, saúde, FoodData e XP; envio dessas estatísticas no início do PLAY; DataFixer em playerdata; ticks programados, aleatórios, block events e pistões móveis; fases de mineração survival com ferramenta e sincronização de estágio; alcance vanilla padrão para survival/creative; soltar itens (um/todos) e trocar mão secundária. `FoodData.tick` agora roda por tick, usa dificuldade e `natural_health_regeneration`, aplica regeneração de paz e sincroniza a barra quando os valores visíveis mudam. `minecraft:max_health` vem do catálogo de atributos da versão, e playerdata é limitado por esse valor. Movimento aceito alimenta a exaustão vanilla para o caso seco em terra (sprint/crouch/caminhada); água, escalada, planagem e estatísticas ainda não estão ligados. O inventário usa uma ponte NBT que rejeita stacks não preserváveis exatamente; suporte a todos os componentes 26.3 ainda falta.
- Verificação: nesta rodada `cargo fmt --all`, `git diff --check` e `CARGO_BUILD_JOBS=1 cargo check --locked -p horizon-engine` passaram após integrar dano, notificação de morte e respawn básico. Os testes focados anteriores de catálogo de dano (6) e health (1) passaram; não foram reexecutados após a integração de morte/respawn. O exporter server-only foi compilado/executado no server jar oficial 26.3: IDs health=9/absorption=17 e 40 atributos exportados. `horizon-engine --validate-resources` passou com o bundle 26.3 completo. Não foi feito build release nem login/play Java nesta rodada.
- Estado continua incremental: não há paridade vanilla comprovada. Saúde e starvation agora passam por atributos/`ServerPlayerCombat`; respawn ainda tem suporte parcial a ponto forçado salvo, sem camas/âncoras ou validação Java. Há XP-orbs server-side em morte e mineração elegível, mas sculk catalyst, fontes de XP de mobs/itens e física/lifecycle completos seguem pendentes; também falta sincronização de morte com outros jogadores e validar keepInventory/drop em runtime. Permanecem uso/comida de itens, componentes completos, movimento/mineração com atributos/efeitos/água/ray trace, sincronização geral de entidades, ticking/dimensões e lifecycle de save/shutdown.

### Integração do PR #3 — 2026-11-29

- [x] A replicação entre sessões agora mantém snapshots dos jogadores conectados e envia spawn, movimento/rotação e remoção para os demais clientes PLAY. IDs vêm do allocator compartilhado com players, dropped items e XP-orbs.
- [x] O uso bem-sucedido de cama (`PlayerEffect::Sleep`) grava o ponto no modelo `RespawnPoint` 26.3 existente (`respawn:{pos,dimension,yaw,pitch,forced}`); no respawn, o servidor reutiliza a validação e preparação de chunks server-side já implementadas. O formato legado permanece coberto pelo DataFixer/parser.
- [x] O listener aceita `stop` pela entrada do console usando accept não bloqueante; ao sair, o guard do world tick para a thread e executa o flush final do mundo. O store `xp_orb.rs` do PR não foi mantido: `experience_orb.rs` já contém lifecycle integrado, IDs compartilhados, movimento, atração, merge e pickup.
- [ ] Limites: o leitor de console não instala handler Ctrl-C/SIGTERM; as threads de conexão continuam detached e não são encerradas/aguardadas antes do flush, então isso não é shutdown seguro com sessões PLAY ativas. O resolver de respawn não reproduz a busca vanilla de posição ao redor da cama/âncora, e não houve teste Java end-to-end.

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
| Parada por `stop` no console | 🔶 para de aceitar conexões e faz flush; não aguarda sessões PLAY nem trata Ctrl-C/SIGTERM |
| Sincronização de posição entre jogadores | ✅ |
| Persistência parcial de playerdata | 🔶 estado de jogador e respawn salvo; não é cobertura completa do formato vanilla |
| Ticks de mundo (bloco/fluido/random/pistões) | ✅ |
| Borda de mundo | ✅ |
| Tickets e streaming de chunks | ✅ |
| Publicação de block updates para todos | ✅ |
| Spawn point individual: cama, persistência e respawn | 🔶 persistido e usado; resolução não busca posições alternativas como vanilla |
| XP-orbs: spawn, tick, atração, merge, coleta e replicação PLAY | 🔶 lifecycle integrado; fontes e física vanilla ainda incompletas |
| Movimento e pose de jogador | 🔶 colisão autoritativa por bloco, queda, pose/caixa em pé-agachado-nado e replicação de metadata; gravidade/aceleração próprias, entidades, escalada, planagem e ciclo exato de água/pose ainda incompletos |
| Uso de itens (comida/arco/escudo) | 🔶 consumables default/`Raw`, efeitos e feedback de consumo; animação durante uso e famílias restantes pendentes |
| Crafting (2×2 e mesa) | 🔶 grades 2×2/3×3, clicks, shift-click, quick-craft, remainders, placement shaped/shapeless e unlock parcial por advancements; receitas especiais, critérios persistidos e componentes ainda pendentes |
| Durabilidade de ferramentas | 🔶 desgaste básico e Unbreaking integrados; overrides `minecraft:tool`, efeitos customizados e verificação Java pendentes |
| Menus (baú/fornalha/etc.) | 🔶 baú simples/duplo com inventário persistido; outros menus e lifecycle vanilla pendentes |
| Block entities com tick (fornalha/spawner) | 🔶 só pistões |
| Combate PvP/PvE | 🔶 dano PvP básico entre jogadores, `pvp`, alcance e cooldown; armas, armadura equipada, knockback, eventos para observadores e PvE pendentes |
| Mobs | ❌ |
| Dimensões Nether e End | ❌ |
| Persistência de item/mob entities no chunk | 🔶 item entity e XP-orb têm save-before-park/restore testados via EntityStorage após close/reopen; mobs e fluxo integrado de sessão/shutdown ainda não comprovados |

Progresso estimado para “servidor vanilla 26.3 jogável com paridade ampla com `main`”: **~37%** (estimativa de engenharia, não métrica automática). A base aceita cliente Java e cobre chunks, mineração, inventário, survival básico, crafting 2×2/mesa, baús persistidos e um primeiro caminho de dano PvP. Movimento, itens, loot, PvP completo e advancements seguem parciais. Mobs/IA, dimensões/portais, block entities, várias famílias de itens e o ciclo completo de persistência/shutdown ainda pesam bastante. Não é percentual de build nem de crates migrados, e não substitui validação end-to-end.

---

## Próximos cortes — ordem e detalhes

### Próximas prioridades

O lifecycle básico de XP-orbs, crafting 2×2/mesa, remainders e placement de receita pelo recipe book já estão integrados parcialmente; não reimplementar esses owners. Próximas fatias: terminar movimento de jogador (pose/caixa de natação, escalada e planagem) e reações de aterrissagem; completar uso de itens por família (arco/escudo/tridente/spyglass/horn/crossbow); integrar unlocks de receitas por advancement e tratar receitas especiais; portar entidades e combate; fechar shutdown aguardando sessões e salvamento. As limitações e validações de cada subsistema estão registradas nas entradas datadas acima.

---

### Corte 5 — Movimento de jogador e estados de pose completos

**Arquivo:** `crates/horizon-engine/src/survival.rs`, struct `MovementFood`

- `eyes_in_water`, `in_water`, a transição parcial `swimming` e a tag `climbable` consultam estado server-side na posição aceita.
- Concluído parcialmente: dimensões de standing/crouching/swimming e metadata de pose/flags são server-owned. Portar a ordem de tick vanilla, poses fall-flying/spin/sleep e transições por efeitos/veículos.
- Usar altura de câmera vanilla para fluidos de origem sobre faces sturdy; validar contato com água em limites de chunk.
- Implementar memória da última posição escalável e estado de planagem antes de ligar `fall_flying`/concluir `on_climbable`.
- Conectar os awards de estatística ao armazenamento e protocolo apropriados.
- Referência: `horizon-world/src/movement_statistics.rs` e `horizon-world/src/entity_fluid.rs`.

---

### Corte 6 — Uso de itens: consumables (fatia parcial integrada)

**Arquivo:** `crates/horizon-engine/src/play.rs`, `PlayerSession`

1. Concluído: `UseItem` inicia consumables pelo componente e relógio por ticks; `RELEASE_USE_ITEM`, troca de mão e slot cancelam o uso. A flag de uso e mão secundária é replicada aos demais clientes.
2. Concluído: `FoodData` recebe nutrição/saturação, pilha decrementa fora do Criativo, `use_remainder` substitui a unidade final ou entra no inventário/cai se cheio.
3. Concluído parcialmente: efeitos padrão e overrides `Raw` de consumables, incluindo cadeia de efeitos ocultos, emissão de sons/partículas, persistência e estado/tick de status para alguns efeitos comuns; pendem atributos, estatísticas/advancements e itens das outras famílias de uso. Equipamento (mãos/armadura) e flag de item em uso já são replicados entre jogadores.

---

### Corte 7 — Crafting (2×2 e mesa)

**Arquivo novo:** `crates/horizon-engine/src/crafting.rs`

1. **Parcial:** receitas shaped e shapeless do bundle em `LootData`; crafting 2×2 e mesa 3×3 básica no PLAY. A mesa tem menu/grade por sessão, resultado recalculado no servidor, validação do bloco/alcance e devolução no close/disconnect.
2. **Parcial, integrado:** remainders vanilla fixos (baldes e garrafas) e `minecraft:crafting_remainder` de componentes. O consumo do resultado e ingredientes usa snapshot transacional; remainders vão para o slot liberado, inventário e, se necessário, viram item drop server-side. A lista vanilla foi comparada a `CRAFT_REMAINDERS` em `horizon-items/src/items.rs` da referência.
3. Pendente: resultado de receita com componentes e condições de datapack/mod.
4. Recipe book anuncia e coloca receitas shaped/shapeless compatíveis. Os unlocks persistem em `recipeBook.recipes` e `recipeBook.toBeDisplayed`; critérios `inventory_changed` por itens/contagem, slots ocupados, `recipe_unlocked` e `tick` são avaliados a partir dos advancements vanilla 26.3 carregados em `LootData`.
5. Referência: `main/crates/horizon-client/src/crafting.rs`, `main/crates/horizon-client/src/lan/recipes.rs`, `horizon-items/src/items.rs`, `horizon-world/src/loot.rs`.

#### Atualização 2026-11-30 — recipe book de crafting

- Integrado envio de `RecipeBookSettings` e `RecipeBookAdd` durante o bootstrap PLAY. A lista é gerada de `LootData::crafting_recipes()` e anuncia receitas vanilla shaped/shapeless compatíveis, com IDs de display determinísticos por ordem do bundle, categorias de crafting, estações e displays de ingredientes/resultados.
- A lista anunciada e o crafting manual usam o mesmo conjunto de recursos do servidor; receitas condicionais, resultados com componentes não suportados e tipos especiais são omitidos em vez de aparecerem como receitas que o matcher não consegue concluir.
- `ServerboundPlaceRecipe` agora resolve o ID de exibição para os dados autoritativos do servidor, expande alternativas/tag de ingredientes, centraliza padrões shaped e coloca ingredientes existentes no inventário. `use_max` consome somente o número de receitas suportado pelos stacks concretos; falhas preservam o inventário/grade sem aplicação parcial e grades sem ingredientes recebem `PlaceGhostRecipe`.
- Desbloqueios do livro agora são calculados pelo conjunto de advancements de receitas do bundle 26.3, propagados até ponto fixo por `recipe_unlocked` e sincronizados incrementalmente. O primeiro `tick` libera a receita da mesa de trabalho; o gatilho de inventário considera itens, contagens e slots ocupados, incluindo o requisito de dez slots para a receita do baú.
- A transição server-side de fora para dentro da água dispara o trigger `enter_block` dos advancements de receita, liberando os barcos conforme os critérios do bundle. A detecção usa o contato corporal de fluido calculado na movimentação aceita e também vale para Criativo/Espectador.
- Conferência do bundle oficial 26.3: há 2.042 definições de receitas em 22 tipos; 827 são `crafting_shaped` e 375 `crafting_shapeless`. As duas famílias são a base atual do matcher; crafting especial/transmute/dye/imbue e as estações de fornalha, defumador, fogueira, pedra de corte, brewing e smithing continuam sem execução server-side.
- Verificação desta etapa: `cargo +stable fmt --all`, `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` e `git diff --check` passaram. Nenhum teste ou build release foi executado.
- [ ] Ainda pendem triggers de avanço que dependem de eventos/transições além da entrada na água, critérios de advancements não relacionados a receitas e persistência de progresso geral de advancements. Critérios de inventário com predicados de slots além de `occupied`, item predicates com componentes e triggers não implementados não devem ser tratados como suportados. O estado prévio de critérios individuais ainda não é persistido, então combinações AND que dependam de eventos passados precisam do armazenamento de advancement state. Sem paridade completa do recipe book.
- As quatro opções vanilla open/filter são lidas e salvas no compound `recipeBook` do playerdata. Ainda pendem unlocks de receitas por advancement, `CraftRecipe`, receitas especiais e ingredientes/resultados com componentes/predicados. O PLAY anuncia todas as receitas suportadas para todos os jogadores, ainda sem o unlock progressivo vanilla. Sem teste com cliente Java; a interação precisa de validação no runtime.
- Validação nesta etapa: `cargo +stable fmt --all` e `CARGO_BUILD_JOBS=1 cargo +stable check --locked -p horizon-engine` passaram; `git diff --check` passou. Nenhum teste ou cliente Java foi executado.

---

### Corte 8 — Durabilidade de ferramentas

**Arquivo:** `crates/horizon-engine/src/play.rs`, `destroy_player_block`

- **Implementado parcialmente** em `inventory.rs`/`play.rs`: mineração aplica desgaste por `minecraft:tool.damage_per_block`, `minecraft:unbreakable`, durabilidade padrão/override e Unbreaking; remove a ferramenta ao quebrar e sincroniza o inventário.
- Pendente: durabilidade por uso de item, combate e armadura; outros modificadores de durabilidade em encantamentos ainda não estão ligados ao owner PLAY.

---

### Corte 9 — Menus: baú

**Arquivo:** `crates/horizon-engine/src/play.rs`, `process_use_item_on`

- **Parcial, integrado:** baú simples/duplo abre e envia NBT; click e shift-click atualizam `Items` nos chunks; cursor volta ao inventário no close/disconnect. Ver limitações datadas acima.

---

### Corte 10 — Combate PvP básico

**Arquivo:** `crates/horizon-engine/src/play.rs`, `process_play_packet`

- **Implementado parcialmente (2026-11-30):** pacote `Attack` procura alvo entre jogadores conectados; respeita `pvp`, modos de jogo, auto-alvo, alcance baseado na caixa em pé e atributo `entity_interaction_range`, força parcial do cooldown baseada em `attack_speed` e dano definido pelo atributo `attack_damage`. Modificadores vanilla de atributos das armas e armaduras equipadas são lidos de `items.json` e aplicados transitoriamente ao owner de atributos; isso também habilita a redução armor/toughness existente no pipeline para os danos recebidos. O dano é enfileirado em `PlayerBroadcast` e aplicado pela thread dona da sessão vítima via `ServerPlayerCombat`; resistência, proteção por encantamento, animação de dano, atualização de vida e nome do último atacante em morte PvP seguem esse caminho. A atribuição expira após 100 ticks sem dano PvP.
- **Ainda incompleto:** armas e seus modificadores/encantamentos, curva de força parcial do ataque, crítico, sweep, escudo/bloqueio, desgaste do equipamento, modificadores customizados aplicados diretamente ao stack, encantamentos ofensivos, knockback, feedback/animação para todos os observadores e fonte completa de crédito/estatísticas do atacante. Também não há combate PvE porque ainda não há entidades vivas simuladas. O alcance usa AABB simplificada de jogador em pé e não faz raycast de obstrução; não declarar paridade vanilla.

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
