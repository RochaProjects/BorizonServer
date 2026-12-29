# BorizonLoader

Jar leve (Java puro, sem dependências) para rodar o BorizonServer sem
compilar nada. Pensado para teste local e para Egg do Pterodactyl.

## Uso

Requer JDK 25 e Linux x86_64.

```sh
mkdir borizon && cd borizon
# baixe o BorizonLoader.jar do release mais novo
java -jar BorizonLoader.jar
```

Na primeira vez ele:

1. baixa o binário do BorizonServer e as ferramentas de exportação do
   release público (`RochaProjects/BorizonServer`), conferindo sha256;
2. baixa o **server jar oficial 26.3 da Mojang** e gera os resources em `.borizon/resources/` (cache)
   localmente com os exportadores do repo — dado Mojang não é
   redistribuído no release;
3. cria `eula.txt` e `server.properties` se faltarem
   (`online-mode=false`, porta 25565);
4. sobe o servidor repassando console e sinais. Console aceita
   `op`, `deop`, `give <jogador> <item>`, `gamemode`, `list`, `say`,
   `help` e `stop`, como no vanilla.

Nas próximas vezes, se já estiver atualizado, sobe direto sem baixar nada.
Se o GitHub estiver fora do ar e já houver instalação, sobe a existente.

## Configuração

| Env | Padrão | O quê |
|---|---|---|
| `BORIZON_VERSION` | `latest` | tag do release ou `latest` |
| `BORIZON_FORCE_UPDATE` | `0` | `1` baixa e regenera tudo |
| `SERVER_PORT` | `25565` | porta (o Egg/Pterodactyl injeta) |
| `BORIZON_ONLINE_MODE` | `false` | `true` exige conta Microsoft |
| `BORIZON_EULA` | `true` | aceita a EULA da Mojang ao criar o `eula.txt` |
| `BORIZON_MC_VERSION` | `26.3` | versão vanilla dos resources |
| `BORIZON_GITHUB_REPO` | `RochaProjects/BorizonServer` | repo dos releases |
| `BORIZON_ASSET_BASE` | — | URL base alternativa dos assets (espelho/teste) |

Args: `--version=<tag>`, `--port=<porta>`, `--force-update` e, depois de
`--`, args direto para o binário do servidor.

## Host com proxy de hibernação (msh e similares)

Padrão é vanilla: o servidor escuta na porta do `SERVER_PORT`/
`server.properties`, como qualquer servidor Minecraft.

Algumas hosts seguram a porta pública com um proxy de hibernação e
esperam o servidor numa porta interna **alocada no painel**. Nesse caso,
crie uma segunda alocação no painel e ponha a porta dela em
`borizon-loader.properties` (arquivo criado pelo loader na raiz; o
painel não reescreve esse arquivo, diferente do `server.properties`):

```properties
internal-port=<porta da segunda alocação>
```

O loader aplica essa porta a cada boot. Sem isso, se a porta pública já
estiver ocupada pelo proxy, ele sobe em 25565 e avisa no log.

Download que falha ou checksum que não bate **não apaga** a instalação boa
anterior: a troca só acontece depois de baixar, verificar e extrair.

## Egg do Pterodactyl

Importe `egg/egg-borizon.json` (também vai anexado em cada release).
Imagem Java 25, porta automática do painel, variáveis mínimas
(versão, forçar atualização, online mode, EULA).

## Publicar um release

Push de tag `v*` ou Actions → `release` → Run workflow informando a tag.
O workflow compila o servidor, empacota binário + ferramentas + loader +
egg + checksums, roda um smoke em pasta limpa (só o loader: baixa, gera
resources, STATUS 26.3, `stop` limpo) e só então publica o release.
