## BorizonV26.3 — Roadmap de migração server-only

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
| Persistência de item/mob entities no chunk | ❌ |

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
