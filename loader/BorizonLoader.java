import java.io.*;
import java.net.*;
import java.net.http.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.security.MessageDigest;
import java.time.Duration;
import java.util.*;
import java.util.jar.*;
import java.util.regex.*;
import java.util.zip.*;
import javax.tools.*;

/**
 * BorizonLoader — leve, Java puro, sem dependências.
 *
 * Baixa/atualiza o binário Linux do BorizonServer e as ferramentas de
 * exportação de um release público do GitHub, gera os resources do jogo
 * localmente a partir do server jar OFICIAL da Mojang (dado Mojang não é
 * redistribuído no release), gera server.properties/eula.txt se faltarem e
 * executa o servidor repassando stdin/stdout/stderr e sinais.
 *
 * Configuração (env ou args):
 *   BORIZON_VERSION      tag do release ou "latest" (padrão: latest)  [--version=]
 *   BORIZON_FORCE_UPDATE 1 = baixa e regenera tudo de novo            [--force-update]
 *   SERVER_PORT          porta do servidor (Egg/Pterodactyl injeta)   [--port=]
 *   BORIZON_ONLINE_MODE  true/false (padrão na criação: false)
 *   BORIZON_EULA         true/false (padrão: true)
 *   BORIZON_MC_VERSION   versão vanilla dos resources (padrão: 26.3)
 *   BORIZON_GITHUB_REPO  owner/repo (padrão: RochaProjects/BorizonServer)
 *   BORIZON_ASSET_BASE   URL base alternativa dos assets (espelho/teste);
 *                        aceita https://, http:// e file://
 * Arquivo borizon-loader.properties (criado na raiz, painéis não
 * reescrevem): internal-port=<porta> para host com proxy de hibernação
 * (msh e similares) que segura a porta pública e espera o servidor numa
 * porta interna alocada; vazio = comportamento vanilla padrão.
 * Args depois de "--" vão direto para o binário do servidor. Qualquer outro
 * arg desconhecido (ex.: "nogui", que painéis/hosts de Minecraft acrescentam
 * ao startup) é ignorado com aviso: o engine recusa arg desconhecido e a
 * porta vai pelo server.properties, nunca por argv.
 */
public final class BorizonLoader {
    static final String MC_DEFAULT = "26.3";
    static final String BINARY_ASSET = "borizon-linux-x86_64.tar.gz";
    static final String TOOLS_ASSET = "borizon-tools.tar.gz";
    static final String CHECKSUMS_ASSET = "checksums.txt";

    final Path root = Path.of("").toAbsolutePath();
    final Path cache = root.resolve(".borizon");
    // Direto primeiro; proxy do ambiente (https_proxy) como fallback.
    final List<HttpClient> httpClients = httpClients();

    static List<HttpClient> httpClients() {
        List<HttpClient> clients = new ArrayList<>();
        clients.add(HttpClient.newBuilder()
                .followRedirects(HttpClient.Redirect.ALWAYS)
                .connectTimeout(Duration.ofSeconds(30)).build());
        String proxy = env("https_proxy", env("HTTPS_PROXY",
                env("http_proxy", env("HTTP_PROXY", ""))));
        if (!proxy.isBlank()) {
            try {
                URI uri = URI.create(proxy.contains("://") ? proxy : "http://" + proxy);
                int port = uri.getPort() > 0 ? uri.getPort() : 3128;
                HttpClient.Builder builder = HttpClient.newBuilder()
                        .followRedirects(HttpClient.Redirect.ALWAYS)
                        .connectTimeout(Duration.ofSeconds(30))
                        .proxy(ProxySelector.of(new InetSocketAddress(uri.getHost(), port)));
                if (uri.getUserInfo() != null) {
                    String[] cred = uri.getUserInfo().split(":", 2);
                    Authenticator.setDefault(new Authenticator() {
                        @Override
                        protected PasswordAuthentication getPasswordAuthentication() {
                            if (getRequestorType() == RequestorType.PROXY)
                                return new PasswordAuthentication(cred[0],
                                        (cred.length > 1 ? cred[1] : "").toCharArray());
                            return null;
                        }
                    });
                }
                clients.add(builder.build());
            } catch (Exception ignored) {
                // proxy malformado: só o direto, erro de rede aparece claro
            }
        }
        return clients;
    }

    <T> HttpResponse<T> send(HttpRequest req, HttpResponse.BodyHandler<T> handler)
            throws Exception {
        Exception last = null;
        for (HttpClient client : httpClients) {
            try {
                return client.send(req, handler);
            } catch (IOException e) {
                last = e;
            }
        }
        throw last;
    }

    String version = env("BORIZON_VERSION", "latest");
    boolean force = truthy(env("BORIZON_FORCE_UPDATE", "0"));
    String port = env("SERVER_PORT", "");
    String repo = env("BORIZON_GITHUB_REPO", "RochaProjects/BorizonServer");
    String assetBase = env("BORIZON_ASSET_BASE", "");
    String mcVersion = env("BORIZON_MC_VERSION", MC_DEFAULT);
    List<String> serverArgs = new ArrayList<>();

    public static void main(String[] args) {
        // IPv6 quebrado em algumas redes trava o download; IPv4 resolve.
        System.setProperty("java.net.preferIPv4Stack", "true");
        int code;
        try {
            code = new BorizonLoader().run(args);
        } catch (Exception e) {
            System.err.println("[BorizonLoader] ERRO: " + e.getMessage());
            if (truthy(env("BORIZON_DEBUG", "0"))) e.printStackTrace();
            code = 1;
        }
        System.exit(code);
    }

    int run(String[] args) throws Exception {
        parseArgs(args);
        Files.createDirectories(cache);
        Properties state = loadState();

        Release release = null;
        try {
            release = resolveRelease();
        } catch (Exception e) {
            if (installedBinary(state) == null) throw e;
            log("sem acesso ao GitHub (" + e.getMessage() + "); usando instalação existente "
                    + state.getProperty("tag", "?"));
        }

        if (release != null) {
            boolean upToDate = !force
                    && release.tag.equals(state.getProperty("tag"))
                    && installedBinary(state) != null
                    && Files.isDirectory(toolsDir(state));
            if (upToDate) {
                log("BorizonServer " + release.tag + " já instalado e atualizado.");
            } else {
                install(release, state);
            }
        }

        Path binary = installedBinary(state);
        if (binary == null) throw new IOException("binário do BorizonServer não encontrado após instalação");
        ensureResources(state, binary);
        ensureConfig();
        return exec(binary);
    }

    // ---------- release / instalação ----------

    record Release(String tag, Map<String, String> assets) {}

    Release resolveRelease() throws Exception {
        if (!assetBase.isBlank()) {
            // Espelho/teste: assets direto na base, tag = versão pedida.
            String base = assetBase.endsWith("/") ? assetBase : assetBase + "/";
            Map<String, String> assets = new HashMap<>();
            for (String name : List.of(BINARY_ASSET, TOOLS_ASSET, CHECKSUMS_ASSET))
                assets.put(name, base + name);
            return new Release(version.equals("latest") ? "mirror" : version, assets);
        }
        String api = version.equals("latest")
                ? "https://api.github.com/repos/" + repo + "/releases/latest"
                : "https://api.github.com/repos/" + repo + "/releases/tags/" + version;
        String json = httpGetString(api);
        Object parsed = Json.parse(json);
        Map<String, Object> obj = asMap(parsed);
        String tag = String.valueOf(obj.get("tag_name"));
        Map<String, String> assets = new HashMap<>();
        for (Object a : asList(obj.get("assets"))) {
            Map<String, Object> asset = asMap(a);
            assets.put(String.valueOf(asset.get("name")),
                    String.valueOf(asset.get("browser_download_url")));
        }
        for (String needed : List.of(BINARY_ASSET, TOOLS_ASSET, CHECKSUMS_ASSET))
            if (!assets.containsKey(needed))
                throw new IOException("release " + tag + " sem asset " + needed);
        return new Release(tag, assets);
    }

    void install(Release release, Properties state) throws Exception {
        log("baixando BorizonServer " + release.tag + " de " + repo + " ...");
        Path tmp = Files.createTempDirectory(cache, "download-");
        try {
            Map<String, String> sums = parseChecksums(
                    httpGetString(release.assets.get(CHECKSUMS_ASSET)));
            Path binaryTar = downloadVerified(release, BINARY_ASSET, sums, tmp);
            Path toolsTar = downloadVerified(release, TOOLS_ASSET, sums, tmp);

            Path staging = tmp.resolve("staging");
            Files.createDirectories(staging);
            extractTarGz(binaryTar, staging.resolve("bin"));
            extractTarGz(toolsTar, staging.resolve("tools"));
            Path newBinary = findFile(staging.resolve("bin"), "horizon-engine");
            if (newBinary == null) throw new IOException("tar do binário sem horizon-engine");
            newBinary.toFile().setExecutable(true, false);

            // Só troca depois de baixar+verificar+extrair: instalação boa
            // anterior nunca é apagada por download que falhou.
            Path binDir = cache.resolve("bin-" + release.tag);
            Path toolsDir = cache.resolve("tools-" + release.tag);
            replaceDir(staging.resolve("bin"), binDir);
            replaceDir(staging.resolve("tools"), toolsDir);

            state.setProperty("tag", release.tag);
            // caminho relativo do binário dentro de bin-<tag>
            Path rel = staging.resolve("bin").relativize(newBinary);
            state.setProperty("binary", "bin-" + release.tag + "/" + rel.toString().replace('\\', '/'));
            state.setProperty("tools", "tools-" + release.tag);
            state.setProperty("toolsSha", sums.getOrDefault(TOOLS_ASSET, ""));
            saveState(state);
            log("instalado: " + release.tag);
        } finally {
            deleteTree(tmp);
        }
    }

    Path downloadVerified(Release release, String name, Map<String, String> sums, Path tmp)
            throws Exception {
        String expected = sums.get(name);
        if (expected == null) throw new IOException("checksums.txt sem entrada para " + name);
        Path out = tmp.resolve(name);
        download(release.assets.get(name), out);
        String actual = sha256(out);
        if (!actual.equalsIgnoreCase(expected))
            throw new IOException("checksum de " + name + " não bate (download corrompido?)");
        log(name + " ok (" + Files.size(out) / 1024 + " KiB, sha256 conferido)");
        return out;
    }

    Path installedBinary(Properties state) {
        String rel = state.getProperty("binary", "");
        if (rel.isBlank()) return null;
        Path p = cache.resolve(rel);
        return Files.isRegularFile(p) ? p : null;
    }

    Path toolsDir(Properties state) {
        return cache.resolve(state.getProperty("tools", "tools-none"));
    }

    // ---------- resources (gerados localmente do jar oficial) ----------

    Path resourcesDir() {
        return cache.resolve("resources");
    }

    void ensureResources(Properties state, Path binary) throws Exception {
        Path resources = resourcesDir();
        // Migração: resources antigos na raiz viram cache, sem regerar.
        Path legacy = root.resolve("resources");
        if (!Files.exists(resources) && Files.isDirectory(legacy)) {
            Files.createDirectories(cache);
            Files.move(legacy, resources);
            log("resources movidos da raiz para .borizon/resources (cache).");
        }
        String key = mcVersion + "+" + state.getProperty("toolsSha", "");
        // Resources já gerados para esta versão do Minecraft servem mesmo
        // se o tar de ferramentas mudou de sha num release novo: atualizar
        // o servidor não pode regerar os resources à toa. Regenerar só com
        // --force-update ou troca de versão do Minecraft.
        boolean ok = !force
                && state.getProperty("resourcesKey", "").startsWith(mcVersion + "+")
                && Files.isRegularFile(resources.resolve("facts.json"))
                && Files.isRegularFile(resources.resolve("worldgen/blocks/structure-blocks.json"));
        if (ok) {
            if (!key.equals(state.getProperty("resourcesKey", ""))) {
                state.setProperty("resourcesKey", key);
                saveState(state);
            }
            log("resources " + mcVersion + " já gerados.");
            linkLegacyResources(resources);
            return;
        }
        Path tools = toolsDir(state).resolve("server-data");
        if (!Files.isDirectory(tools))
            throw new IOException("ferramentas de exportação não encontradas em " + tools);

        log("gerando resources do Minecraft " + mcVersion
                + " a partir do server jar oficial da Mojang (só na primeira vez; "
                + "log completo em .borizon/generation.log)...");
        Path official = downloadOfficialServerJar();
        Path work = Files.createTempDirectory(cache, "resources-");
        try {
            Path runtimeJar = work.resolve("server-runtime.jar");
            Path libraries = work.resolve("libraries");
            extractBundler(official, runtimeJar, libraries);
            Path out = work.resolve("resources");
            Files.createDirectories(out);
            generateResources(tools, runtimeJar, libraries, out, work);

            // Valida com o próprio binário antes de trocar.
            genLogHeader("validação dos resources");
            ProcessBuilder vb = new ProcessBuilder(binary.toString(),
                    "--validate-resources", out.toString()).directory(root.toFile());
            if (debug()) vb.inheritIO();
            else vb.redirectErrorStream(true)
                    .redirectOutput(ProcessBuilder.Redirect.appendTo(genLog().toFile()));
            Process v = vb.start();
            if (v.waitFor() != 0) {
                if (!debug()) showGenLogTail("validação dos resources");
                throw new IOException("resources gerados não validaram; instalação anterior mantida");
            }

            Path backup = cache.resolve("resources-backup");
            deleteTree(backup);
            if (Files.exists(resources)) Files.move(resources, backup);
            try {
                Files.move(out, resources);
            } catch (IOException e) {
                if (Files.exists(backup)) Files.move(backup, resources);
                throw e;
            }
            deleteTree(backup);
            state.setProperty("resourcesKey", key);
            saveState(state);
            log("resources gerados e validados.");
            linkLegacyResources(resources);
        } finally {
            deleteTree(work);
        }
    }

    /** Engine antigo procura ./resources; symlink mantém compatível
     * enquanto o novo usa BORIZON_RESOURCES. Raiz fica limpa. */
    void linkLegacyResources(Path resources) {
        try {
            Path legacy = root.resolve("resources");
            if (!Files.exists(legacy) && Files.isDirectory(resources))
                Files.createSymbolicLink(legacy, Path.of(".borizon", "resources"));
        } catch (Exception ignored) {
            // sem symlink (ex.: FS sem suporte): engine novo usa a env
        }
    }

    Path downloadOfficialServerJar() throws Exception {
        Path dir = cache.resolve("official");
        Files.createDirectories(dir);
        Path jar = dir.resolve("server-" + mcVersion + ".jar");
        Path shaFile = dir.resolve("server-" + mcVersion + ".sha1");
        if (Files.isRegularFile(jar) && Files.isRegularFile(shaFile)
                && sha1(jar).equalsIgnoreCase(Files.readString(shaFile).trim())) {
            log("server jar oficial " + mcVersion + " já em cache.");
            return jar;
        }
        String manifest = httpGetString(
                "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json");
        String versionUrl = null;
        for (Object v : asList(asMap(Json.parse(manifest)).get("versions"))) {
            Map<String, Object> entry = asMap(v);
            if (mcVersion.equals(entry.get("id"))) versionUrl = String.valueOf(entry.get("url"));
        }
        if (versionUrl == null)
            throw new IOException("versão " + mcVersion + " não encontrada no manifesto da Mojang");
        Map<String, Object> versionJson = asMap(Json.parse(httpGetString(versionUrl)));
        Map<String, Object> server = asMap(asMap(versionJson.get("downloads")).get("server"));
        String url = String.valueOf(server.get("url"));
        String sha1 = String.valueOf(server.get("sha1"));
        log("baixando server jar oficial " + mcVersion + " da Mojang...");
        Path tmpJar = dir.resolve("server-" + mcVersion + ".jar.part");
        download(url, tmpJar);
        if (!sha1(tmpJar).equalsIgnoreCase(sha1)) {
            Files.deleteIfExists(tmpJar);
            throw new IOException("sha1 do server jar oficial não bate");
        }
        Files.move(tmpJar, jar, StandardCopyOption.REPLACE_EXISTING);
        Files.writeString(shaFile, sha1 + "\n");
        return jar;
    }

    void extractBundler(Path bundler, Path runtimeJar, Path libraries) throws IOException {
        try (ZipFile zip = new ZipFile(bundler.toFile())) {
            Enumeration<? extends ZipEntry> entries = zip.entries();
            boolean foundRuntime = false;
            while (entries.hasMoreElements()) {
                ZipEntry e = entries.nextElement();
                String name = e.getName();
                if (name.matches("META-INF/versions/[^/]+/server-[^/]+\\.jar")) {
                    copyEntry(zip, e, runtimeJar);
                    foundRuntime = true;
                } else if (name.startsWith("META-INF/libraries/") && name.endsWith(".jar")) {
                    copyEntry(zip, e, libraries.resolve(name.substring("META-INF/libraries/".length())));
                }
            }
            if (!foundRuntime) throw new IOException("server jar oficial sem runtime interno");
        }
    }

    void generateResources(Path tools, Path runtimeJar, Path libraries, Path out, Path work)
            throws Exception {
        // 1) bundles worldgen + templates (equivale a export-worldgen-bundles.py)
        log("[resources 1/7] bundles do worldgen...");
        worldgenBundles(runtimeJar, out);
        Files.copy(out.resolve("worldgen/block_tags.json"), out.resolve("block-tags.json"));
        expandFluidTags(out);

        // classpath = runtime + bibliotecas
        List<Path> jars = new ArrayList<>();
        jars.add(runtimeJar);
        try (var walk = Files.walk(libraries)) {
            walk.filter(p -> p.toString().endsWith(".jar")).sorted().forEach(jars::add);
        }
        String cp = joinCp(jars);

        // 2) relatórios de bioma/registries do gerador oficial
        log("[resources 2/7] relatórios do gerador oficial...");
        Path gen = work.resolve("generated");
        runJava(cp, "net.minecraft.data.Main",
                List.of("--server", "--reports", "--output", gen.toString()));
        copy(gen.resolve("reports/biome_parameters/minecraft/overworld.json"),
                out.resolve("worldgen/biome_parameters/overworld.json"));
        copy(gen.resolve("reports/biome_parameters/minecraft/nether.json"),
                out.resolve("worldgen/biome_parameters/nether.json"));
        copy(gen.resolve("reports/registries.json"), out.resolve("registries.json"));

        // 3) compila os exportadores do repo (uma vez)
        log("[resources 3/7] compilando exportadores...");
        Path classes = work.resolve("exporter-classes");
        compileExporters(tools, cp, classes);
        String ecp = classes + File.pathSeparator + cp;

        // 4) fatos de bloco/gameplay (export-server-block-data.sh)
        log("[resources 4/7] fatos de bloco e gameplay...");
        Path blockWork = work.resolve("block-work");
        Files.createDirectories(blockWork);
        runJava(ecp, "dev.horizonlab.parity.VanillaHeightmapOracle",
                List.of("export", blockWork.resolve("facts.json").toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaBlockBehaviourExporter",
                List.of(blockWork.resolve("block-behaviours.json").toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaGameplayFactsExporter",
                List.of(blockWork.resolve("gameplay-facts.json").toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaMovementLandingExporter",
                List.of(blockWork.toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaLightOcclusionExporter",
                List.of(blockWork.resolve("light-occlusion.json").toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaServerPlayerResourcesExporter",
                List.of(out.toString()));
        runJava(ecp, "dev.horizonlab.parity.VanillaDataFixTablesExporter",
                List.of(blockWork.resolve("datafix-tables.json").toString()));
        writeBlockFlags(blockWork.resolve("facts.json"), blockWork.resolve("block_flags.json"));
        for (String f : List.of("facts.json", "block-behaviours.json", "gameplay-facts.json",
                "light-occlusion.json", "datafix-tables.json", "movement-properties.nbt",
                "landing-definitions.json"))
            copyChecked(blockWork.resolve(f), out.resolve(f));
        copyChecked(blockWork.resolve("block_flags.json"), out.resolve("worldgen/block_flags.json"));

        // 5) registries sincronizados + itens (export-registry-sync.sh)
        log("[resources 5/7] registries e itens...");
        runJava(ecp, "RegistryBundleExporter", List.of(out.toString()));

        // 6) blocos do worldgen (export-worldgen-blocks.sh)
        log("[resources 6/7] blocos do worldgen...");
        Path wgWork = work.resolve("worldgen-work");
        Files.createDirectories(wgWork);
        Files.copy(out.resolve("facts.json"), wgWork.resolve("facts.json"));
        Files.copy(out.resolve("worldgen/block_tags.json"), wgWork.resolve("tags.json"));
        Files.copy(out.resolve("worldgen/fluid_tags.json"), wgWork.resolve("fluid-tags.json"));
        runJava(ecp, "dev.horizonlab.parity.VanillaSimpleBlockOracle",
                List.of("export", wgWork.toString()));
        bindSurvivalRules(wgWork);
        runJava(ecp, "dev.horizonlab.parity.VanillaStructureBlockExporter",
                List.of(wgWork.resolve("structure-blocks.json").toString()));
        for (String f : List.of("block-properties.nbt", "cached-collision.nbt", "cached-support.nbt",
                "survival-rules.json", "survival-extra-definitions.json", "structure-blocks.json",
                "placement-definitions.json"))
            copyChecked(wgWork.resolve(f), out.resolve("worldgen/blocks/" + f));

        // 7) loot/receitas/etc (export-gameplay-data.py)
        log("[resources 7/7] loot, receitas e dados de gameplay...");
        gameplayData(runtimeJar, out);
        Files.copy(out.resolve("worldgen/blocks/cached-collision.nbt"),
                out.resolve("cached-collision.nbt"));
    }

    void compileExporters(Path tools, String cp, Path classes) throws IOException {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        if (compiler == null)
            throw new IOException("javac não encontrado: rode com um JDK 25 (não só JRE) "
                    + "para gerar os resources na primeira vez");
        List<Path> sources = new ArrayList<>();
        sources.add(tools.resolve("RegistryBundleExporter.java"));
        try (var walk = Files.walk(tools.resolve("java"))) {
            walk.filter(p -> p.toString().endsWith(".java")).sorted().forEach(sources::add);
        }
        Files.createDirectories(classes);
        List<String> opts = new ArrayList<>(List.of("-cp", cp, "-d", classes.toString()));
        sources.forEach(s -> opts.add(s.toString()));
        genLogHeader("compilação dos exportadores");
        int rc;
        if (debug()) {
            rc = compiler.run(null, System.out, System.err, opts.toArray(new String[0]));
        } else {
            try (OutputStream logOut = Files.newOutputStream(genLog(),
                    StandardOpenOption.CREATE, StandardOpenOption.APPEND)) {
                rc = compiler.run(null, logOut, logOut, opts.toArray(new String[0]));
            }
        }
        if (rc != 0) {
            if (!debug()) showGenLogTail("compilação dos exportadores");
            throw new IOException("compilação dos exportadores falhou");
        }
    }

    void runJava(String cp, String mainClass, List<String> args) throws Exception {
        String java = Path.of(System.getProperty("java.home"), "bin", "java").toString();
        List<String> cmd = new ArrayList<>(List.of(java, "-cp", cp, mainClass));
        cmd.addAll(args);
        genLogHeader(mainClass);
        ProcessBuilder pb = new ProcessBuilder(cmd).directory(root.toFile());
        if (debug()) pb.inheritIO();
        else pb.redirectErrorStream(true)
                .redirectOutput(ProcessBuilder.Redirect.appendTo(genLog().toFile()));
        Process p = pb.start();
        if (p.waitFor() != 0) {
            if (!debug()) showGenLogTail(mainClass);
            throw new IOException("exportador " + mainClass + " falhou");
        }
    }

    // ----- portas dos scripts python (mesma saída) -----

    static final Map<String, String> JSON_BUNDLES = new LinkedHashMap<>(Map.ofEntries(
            Map.entry("noises", "worldgen/noise"),
            Map.entry("densities", "worldgen/density_function"),
            Map.entry("rules", "worldgen/material_rule"),
            Map.entry("conditions", "worldgen/material_condition"),
            Map.entry("settings", "worldgen/noise_settings"),
            Map.entry("carvers", "worldgen/carver"),
            Map.entry("biomes", "worldgen/biome"),
            Map.entry("world_presets", "worldgen/world_preset"),
            Map.entry("features", "worldgen/feature"),
            Map.entry("placed_features", "worldgen/placed_feature"),
            Map.entry("state_providers", "worldgen/block_state_provider"),
            Map.entry("biome_tags", "tags/worldgen/biome"),
            Map.entry("feature_tags", "tags/worldgen/feature"),
            Map.entry("block_tags", "tags/block"),
            Map.entry("fluid_tags", "tags/fluid"),
            Map.entry("processor_lists", "worldgen/processor_list"),
            Map.entry("template_pools", "worldgen/template_pool"),
            Map.entry("structures", "worldgen/structure"),
            Map.entry("structure_sets", "worldgen/structure_set")));

    void worldgenBundles(Path runtimeJar, Path out) throws IOException {
        try (ZipFile jar = new ZipFile(runtimeJar.toFile())) {
            for (var bundle : JSON_BUNDLES.entrySet()) {
                Map<String, String> entries = new TreeMap<>();
                String prefix = bundle.getValue() + "/";
                Enumeration<? extends ZipEntry> e = jar.entries();
                while (e.hasMoreElements()) {
                    ZipEntry entry = e.nextElement();
                    String name = entry.getName();
                    if (!name.startsWith("data/") || !name.endsWith(".json")) continue;
                    String[] parts = name.split("/", 3);
                    if (parts.length != 3 || !parts[2].startsWith(prefix)) continue;
                    String rel = parts[2].substring(prefix.length());
                    if (rel.isEmpty() || rel.startsWith("../")) continue;
                    entries.put(parts[1] + ":" + rel.substring(0, rel.length() - 5),
                            new String(jar.getInputStream(entry).readAllBytes(), StandardCharsets.UTF_8));
                }
                if (entries.isEmpty())
                    throw new IOException("sem dado do servidor para " + bundle.getKey());
                Path file = out.resolve("worldgen/" + bundle.getKey() + ".json");
                Files.createDirectories(file.getParent());
                Files.writeString(file, Json.write(entries) + "\n");
            }
            String structurePrefix = "data/minecraft/structure/";
            int templates = 0;
            Enumeration<? extends ZipEntry> e = jar.entries();
            while (e.hasMoreElements()) {
                ZipEntry entry = e.nextElement();
                String name = entry.getName();
                if (!name.startsWith(structurePrefix) || !name.endsWith(".nbt")) continue;
                String rel = name.substring(structurePrefix.length());
                if (rel.contains("..")) throw new IOException("caminho de estrutura inválido: " + name);
                copyEntry(jar, entry, out.resolve("worldgen/structure/minecraft/" + rel));
                templates++;
            }
            if (templates == 0) throw new IOException("jar oficial sem templates de estrutura");
        }
    }

    void expandFluidTags(Path out) throws IOException {
        Map<String, Object> bundles = asMap(Json.parse(
                Files.readString(out.resolve("worldgen/fluid_tags.json"))));
        for (var entry : bundles.entrySet()) {
            String[] id = entry.getKey().split(":", 2);
            Path file = out.resolve("data/" + id[0] + "/tags/fluid/" + id[1] + ".json");
            Files.createDirectories(file.getParent());
            Files.writeString(file, entry.getValue() + "\n");
        }
    }

    static final List<String> DATA_KINDS = List.of(
            "loot_table", "item_modifier", "predicate", "enchantment", "recipe", "advancement",
            "tags/item", "tags/block", "tags/enchantment", "tags/instrument", "tags/entity_type",
            "damage_type", "sulfur_cube_archetype", "tags/damage_type",
            "tags/worldgen/biome", "tags/worldgen/structure");

    void gameplayData(Path runtimeJar, Path out) throws IOException {
        int count = 0;
        try (ZipFile jar = new ZipFile(runtimeJar.toFile())) {
            List<String> names = new ArrayList<>();
            jar.entries().asIterator().forEachRemaining(e -> names.add(e.getName()));
            Collections.sort(names);
            for (String name : names) {
                if (!name.startsWith("data/") || !name.endsWith(".json")) continue;
                String[] parts = name.split("/", 3);
                if (parts.length != 3) continue;
                String resource = parts[2];
                if (resource.startsWith("datapacks/")) continue;
                if (DATA_KINDS.stream().noneMatch(k -> resource.startsWith(k + "/"))) continue;
                if (name.contains("..")) throw new IOException("caminho inválido no jar: " + name);
                copyEntry(jar, jar.getEntry(name),
                        out.resolve("data/" + parts[1] + "/" + resource));
                count++;
            }
        }
        if (count == 0) throw new IOException("jar oficial sem JSON de gameplay");
    }

    void writeBlockFlags(Path factsFile, Path outFile) throws IOException {
        Map<String, Object> facts = asMap(Json.parse(Files.readString(factsFile)));
        List<Object> states = asList(facts.get("states"));
        if (states.isEmpty()) throw new IOException("facts.json sem states");
        List<Object> flags = new ArrayList<>();
        for (Object s : states) {
            List<Object> state = asList(s);
            if (state.size() < 3) throw new IOException("facts.json malformado");
            flags.add(List.of(state.get(1), state.get(2)));
        }
        Files.writeString(outFile, Json.write(flags) + "\n");
    }

    static final Map<String, String> CLASS_RULES = parseRules("""
            FireBlock=Fire CactusBlock=Cactus PathBlock=Path MushroomBlock=Mushroom
            MultifaceBlock=Multiface VineBlock=Vine HangingMossBlock=HangingMoss
            SeaPickleBlock=SeaPickle SnowLayerBlock=SnowLayer BellBlock=Bell
            ShelfMushroomBlock=FullBehind GrowingPlantBlock=GrowingPlant
            MangrovePropaguleBlock=MangrovePropagule SpeleothemBlock=Speleothem
            ScaffoldingBlock=Scaffolding PistonHeadBlock=PistonHead
            ChorusPlantBlock=ChorusPlant ChorusFlowerBlock=ChorusFlower
            PitcherCropBlock=PitcherCrop BigDripleafBlock=BigDripleaf
            BigDripleafStemBlock=BigDripleafStem FarmlandBlock=Farmland CocoaBlock=Cocoa
            SugarCaneBlock=SugarCane SporeBlossomBlock=SporeBlossom FrogspawnBlock=Frogspawn
            SmallDripleafBlock=SmallDripleaf TallSeagrassBlock=TallSeagrass DoorBlock=Door
            BaseRailBlock=RigidBelow LeafLitterBlock=FullBelow WallSignBlock=SolidBehind
            GrindstoneBlock=Always RedstoneWallTorchBlock=FullBehind BubbleColumnBlock=BubbleColumn
            RedstoneWireBlock=RedstoneWire SoulFireBlock=TagBelow:minecraft:soul_fire_base_blocks
            BlockBehaviour=Always CakeBlock=SolidBelow CandleCakeBlock=SolidBelow
            BannerBlock=SolidBelow StandingSignBlock=SolidBelow WallBannerBlock=SolidBehind
            CarpetBlock=NonAirBelow MossyCarpetBlock=MossCarpet BaseTorchBlock=CenterBelow
            CandleBlock=CenterBelow LanternBlock=Lantern HangingRootsBlock=FullAbove
            LadderBlock=FullBehind AmethystClusterBlock=FullBehind
            TripWireHookBlock=FullBehind BaseCoralWallFanBlock=FullBehind
            WallTorchBlock=FullBehind BasePressurePlateBlock=RigidOrCenterBelow
            DiodeBlock=RigidBelow BaseCoralPlantTypeBlock=FullBelow
            CeilingHangingSignBlock=CenterAbove
            FaceAttachedHorizontalDirectionalBlock=FaceAttached
            BambooSaplingBlock=SupportsBamboo BambooStalkBlock=SupportsBamboo
            """);
    static final Map<String, String> VEGETATION_RULES = parseRules("""
            LilyPadBlock=LilyPad VegetationBlock=TagBelow:minecraft:supports_vegetation
            AzaleaBlock=TagBelow:minecraft:supports_azalea
            DryVegetationBlock=TagBelow:minecraft:supports_dry_vegetation
            NetherSproutsBlock=TagBelow:minecraft:supports_nether_sprouts
            NetherWartBlock=TagBelow:minecraft:supports_nether_wart
            WitherRoseBlock=TagBelow:minecraft:supports_wither_rose
            CactusFlowerBlock=CactusFlower SeagrassBlock=Seagrass
            """);

    static Map<String, String> parseRules(String text) {
        Map<String, String> map = new HashMap<>();
        for (String item : text.trim().split("\\s+")) {
            int eq = item.indexOf('=');
            map.put(item.substring(0, eq), item.substring(eq + 1));
        }
        return map;
    }

    void bindSurvivalRules(Path dir) throws IOException {
        Map<String, Object> classes = asMap(Json.parse(
                Files.readString(dir.resolve("survival-classes.json"))));
        Map<String, Object> placement = asMap(Json.parse(
                Files.readString(dir.resolve("survival-placement-classes.json"))));
        Map<String, Object> support = asMap(Json.parse(
                Files.readString(dir.resolve("survival-support-tags.json"))));
        Map<String, String> rules = new TreeMap<>();
        for (var e : classes.entrySet()) {
            String owner = String.valueOf(e.getValue());
            if (CLASS_RULES.containsKey(owner)) rules.put(e.getKey(), CLASS_RULES.get(owner));
        }
        for (var e : classes.entrySet()) {
            String name = e.getKey();
            String owner = String.valueOf(e.getValue());
            Object placedObj = placement.get(name);
            String placed = placedObj == null ? null : String.valueOf(placedObj);
            if (owner.equals("CropBlock") && "CropBlock".equals(placed)) rules.put(name, "Crop");
            if (owner.equals("DoublePlantBlock") && "VegetationBlock".equals(placed))
                rules.put(name, "DoublePlant");
            if (!owner.equals("VegetationBlock")) continue;
            if (placed == null) throw new IOException("sem placement class para " + name);
            if (VEGETATION_RULES.containsKey(placed)) {
                rules.put(name, VEGETATION_RULES.get(placed));
            } else if (Set.of("AttachedStemBlock", "StemBlock", "NetherFungusBlock",
                    "NetherRootsBlock").contains(placed)) {
                String field = placed.equals("StemBlock") ? "stemSupportBlocks" : "supportBlocks";
                Object tags = support.get(name);
                Object tag = tags instanceof Map ? asMap(tags).get(field) : null;
                if (tag == null) throw new IOException("sem " + field + " para " + name);
                rules.put(name, "TagBelow:" + tag);
            }
        }
        Files.writeString(dir.resolve("survival-rules.json"), Json.write(rules) + "\n");
    }

    // ---------- config ----------

    void ensureConfig() throws IOException {
        loaderConfigInternalPort();
        Path eula = root.resolve("eula.txt");
        if (!Files.exists(eula)) {
            boolean accept = truthy(env("BORIZON_EULA", "true"));
            Files.writeString(eula, "# Aceitar a EULA da Mojang: https://aka.ms/MinecraftEULA\n"
                    + "eula=" + accept + "\n");
            log("eula.txt criado (eula=" + accept + ")");
        }
        Path props = root.resolve("server.properties");
        if (!Files.exists(props)) {
            String internal = env("BORIZON_PORT", "");
            if (internal.isBlank()) internal = loaderConfigInternalPort();
            if (!internal.isBlank()) port = internal;
            String online = env("BORIZON_ONLINE_MODE", "false");
            Files.writeString(props, String.join("\n",
                    "# BorizonServer (gerado pelo BorizonLoader)",
                    "server-port=" + (port.isBlank() ? "25565" : port),
                    "online-mode=" + online,
                    "white-list=false",
                    "motd=BorizonServer",
                    "level-name=world",
                    "gamemode=survival",
                    "difficulty=easy",
                    "view-distance=6",
                    "simulation-distance=6",
                    "max-players=20",
                    ""));
            log("server.properties criado (online-mode=" + online + ")");
        } else {
            // Porta: SERVER_PORT é a pública do painel. Mas host com proxy
            // de hibernação (msh) segura a pública e espera o servidor numa
            // porta interna, arranjada no server.properties pelo wrapper.
            // Forçar SERVER_PORT aqui desfaz o arranjo e disputa a porta
            // com o proxy (Address already in use). Regras:
            // 1) properties já tem porta diferente da pública: respeita.
            // 2) pública já ocupada antes de subir (proxy escutando) e
            //    properties aponta pra ela: usa a interna padrão 25565.
            // 3) senão, SERVER_PORT vence (Egg Pterodactyl comum).
            String existing = getProperty(props, "server-port");
            String forced = env("BORIZON_PORT", "");
            if (forced.isBlank()) forced = loaderConfigInternalPort();
            if (!forced.isBlank()) {
                setProperty(props, "server-port", forced);
                port = forced;
            } else if (!port.isBlank() && !existing.isBlank() && !existing.equals(port)) {
                log("porta interna do server.properties (" + existing + ") mantida; "
                        + "SERVER_PORT=" + port + " é a porta pública (proxy/painel)");
                port = existing;
            } else if (!port.isBlank() && !port.equals("25565") && portOccupied(port)) {
                log("porta pública " + port + " já ocupada (proxy de hibernação?); "
                        + "subindo na porta interna 25565. Se o proxy só alcança portas "
                        + "alocadas no painel, crie uma segunda alocação e ponha "
                        + "internal-port=<porta alocada> em borizon-loader.properties");
                setProperty(props, "server-port", "25565");
                port = "25565";
            } else if (!port.isBlank()) {
                setProperty(props, "server-port", port);
            }
            String online = System.getenv("BORIZON_ONLINE_MODE");
            if (online != null && !online.isBlank()) setProperty(props, "online-mode", online);
            // Painel/wrapper às vezes reescreve white-list=true e barra a
            // entrada; padrão do loader é desligada, salvo pedido explícito.
            String whitelist = env("BORIZON_WHITELIST", "false");
            if (!whitelist.equals(getProperty(props, "white-list")))
                setProperty(props, "white-list", whitelist);
        }
    }

    /** Config própria do loader: painel/wrapper reescreve
     * server.properties no boot, mas não este arquivo. Criado com
     * padrão vazio (comportamento vanilla) se não existir. */
    String loaderConfigInternalPort() throws IOException {
        Path file = root.resolve("borizon-loader.properties");
        if (!Files.exists(file)) {
            Files.writeString(file, String.join("\n",
                    "# BorizonLoader — configuração do loader (o painel não reescreve este arquivo)",
                    "# internal-port: só para host com proxy de hibernação (ex.: msh) que",
                    "# segura a porta pública e espera o servidor numa porta interna.",
                    "# Ponha aqui uma porta ALOCADA no painel (segunda alocação).",
                    "# Vazio = padrão vanilla: porta do SERVER_PORT/server.properties.",
                    "internal-port=",
                    ""));
            return "";
        }
        return getProperty(file, "internal-port");
    }

    String getProperty(Path file, String key) throws IOException {
        for (String line : Files.readAllLines(file))
            if (line.startsWith(key + "=")) return line.substring(key.length() + 1).trim();
        return "";
    }

    boolean portOccupied(String port) {
        try (ServerSocket socket = new ServerSocket()) {
            socket.setReuseAddress(true);
            socket.bind(new InetSocketAddress("0.0.0.0", Integer.parseInt(port)));
            return false;
        } catch (IOException | NumberFormatException e) {
            return true;
        }
    }

    void setProperty(Path file, String key, String value) throws IOException {
        List<String> lines = new ArrayList<>(Files.readAllLines(file));
        boolean found = false;
        for (int i = 0; i < lines.size(); i++) {
            if (lines.get(i).startsWith(key + "=")) {
                lines.set(i, key + "=" + value);
                found = true;
            }
        }
        if (!found) lines.add(key + "=" + value);
        Files.write(file, lines);
    }

    // ---------- execução ----------

    int exec(Path binary) throws Exception {
        List<String> cmd = new ArrayList<>();
        cmd.add(binary.toAbsolutePath().toString());
        cmd.addAll(serverArgs);
        log("iniciando BorizonServer" + (port.isBlank() ? "" : " na porta " + port) + " ...");
        ProcessBuilder builder = new ProcessBuilder(cmd).directory(root.toFile()).inheritIO();
        builder.environment().put("BORIZON_RESOURCES", resourcesDir().toString());
        Process process = builder.start();
        // Sinais (Ctrl+C / stop do painel) chegam no servidor, não só no loader.
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            if (process.isAlive()) {
                process.destroy(); // SIGTERM: servidor salva e para limpo
                try {
                    if (!process.waitFor(30, java.util.concurrent.TimeUnit.SECONDS))
                        process.destroyForcibly();
                } catch (InterruptedException ignored) {
                    process.destroyForcibly();
                }
            }
        }));
        return process.waitFor();
    }

    // ---------- util ----------

    void parseArgs(String[] args) {
        boolean passthrough = false;
        for (int i = 0; i < args.length; i++) {
            String arg = args[i];
            if (passthrough) { serverArgs.add(arg); continue; }
            switch (arg) {
                case "--" -> passthrough = true;
                case "--force-update" -> force = true;
                // Painéis/hosts de Minecraft acrescentam "nogui" ao startup
                // do jar; o Borizon não tem GUI, então é só ignorar.
                case "nogui", "--nogui", "gui", "--gui" -> { }
                case "--port" -> {
                    if (i + 1 < args.length) port = args[++i];
                }
                default -> {
                    if (arg.startsWith("--version=")) version = arg.substring(10);
                    else if (arg.startsWith("--port=")) port = arg.substring(7);
                    else log("argumento ignorado: " + arg
                            + " (use -- antes de args do servidor)");
                }
            }
        }
    }

    Properties loadState() throws IOException {
        Properties p = new Properties();
        Path file = cache.resolve("state.properties");
        if (Files.exists(file)) {
            try (InputStream in = Files.newInputStream(file)) { p.load(in); }
        }
        return p;
    }

    void saveState(Properties p) throws IOException {
        try (OutputStream out = Files.newOutputStream(cache.resolve("state.properties"))) {
            p.store(out, "BorizonLoader");
        }
    }

    String httpGetString(String url) throws Exception {
        if (url.startsWith("file:")) return Files.readString(Path.of(URI.create(url)));
        HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                .header("User-Agent", "BorizonLoader")
                .header("Accept", "application/vnd.github+json")
                .timeout(Duration.ofMinutes(2)).GET().build();
        HttpResponse<String> res = send(req, HttpResponse.BodyHandlers.ofString());
        if (res.statusCode() != 200)
            throw new IOException("HTTP " + res.statusCode() + " em " + url);
        return res.body();
    }

    void download(String url, Path out) throws Exception {
        if (url.startsWith("file:")) {
            Files.copy(Path.of(URI.create(url)), out, StandardCopyOption.REPLACE_EXISTING);
            return;
        }
        HttpRequest req = HttpRequest.newBuilder(URI.create(url))
                .header("User-Agent", "BorizonLoader")
                .timeout(Duration.ofMinutes(15)).GET().build();
        HttpResponse<Path> res = send(req, HttpResponse.BodyHandlers.ofFile(out));
        if (res.statusCode() != 200)
            throw new IOException("HTTP " + res.statusCode() + " baixando " + url);
    }

    Map<String, String> parseChecksums(String text) {
        Map<String, String> sums = new HashMap<>();
        for (String line : text.split("\n")) {
            String[] parts = line.trim().split("\\s+");
            if (parts.length >= 2) sums.put(parts[1].replace("*", ""), parts[0]);
        }
        return sums;
    }

    static void extractTarGz(Path tarGz, Path dest) throws IOException {
        Files.createDirectories(dest);
        try (InputStream in = new GZIPInputStream(Files.newInputStream(tarGz))) {
            byte[] header = new byte[512];
            String longName = null;
            while (readFully(in, header)) {
                if (isZero(header)) break;
                String name = cstr(header, 0, 100);
                String prefix = cstr(header, 345, 155);
                if (!prefix.isEmpty()) name = prefix + "/" + name;
                long size = octal(header, 124, 12);
                char type = (char) header[156];
                if (type == 'L') { // GNU long name
                    longName = new String(readN(in, size), StandardCharsets.UTF_8).trim();
                    skipPadding(in, size);
                    continue;
                }
                if (longName != null) { name = longName; longName = null; }
                Path target = dest.resolve(name).normalize();
                if (!target.startsWith(dest)) throw new IOException("tar com caminho inseguro: " + name);
                if (type == '5') {
                    Files.createDirectories(target);
                    skipN(in, size);
                } else if (type == '0' || type == '\0') {
                    Files.createDirectories(target.getParent());
                    try (OutputStream out = Files.newOutputStream(target)) {
                        copyN(in, out, size);
                    }
                    if ((octal(header, 100, 8) & 0100) != 0)
                        target.toFile().setExecutable(true, false);
                } else {
                    skipN(in, size);
                }
                skipPadding(in, size);
            }
        }
    }

    static boolean readFully(InputStream in, byte[] buf) throws IOException {
        int read = 0;
        while (read < buf.length) {
            int n = in.read(buf, read, buf.length - read);
            if (n < 0) return read > 0;
            read += n;
        }
        return true;
    }

    static byte[] readN(InputStream in, long n) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        copyN(in, out, n);
        return out.toByteArray();
    }

    static void copyN(InputStream in, OutputStream out, long n) throws IOException {
        byte[] buf = new byte[8192];
        long left = n;
        while (left > 0) {
            int r = in.read(buf, 0, (int) Math.min(buf.length, left));
            if (r < 0) throw new EOFException("tar truncado");
            out.write(buf, 0, r);
            left -= r;
        }
    }

    static void skipN(InputStream in, long n) throws IOException {
        copyN(in, OutputStream.nullOutputStream(), n);
    }

    static void skipPadding(InputStream in, long size) throws IOException {
        long pad = (512 - (size % 512)) % 512;
        if (pad > 0) skipN(in, pad);
    }

    static boolean isZero(byte[] b) {
        for (byte x : b) if (x != 0) return false;
        return true;
    }

    static String cstr(byte[] b, int off, int len) {
        int end = off;
        while (end < off + len && b[end] != 0) end++;
        return new String(b, off, end - off, StandardCharsets.UTF_8);
    }

    static long octal(byte[] b, int off, int len) {
        String s = cstr(b, off, len).trim();
        return s.isEmpty() ? 0 : Long.parseLong(s, 8);
    }

    static Path findFile(Path dir, String name) throws IOException {
        try (var walk = Files.walk(dir)) {
            return walk.filter(p -> p.getFileName().toString().equals(name))
                    .findFirst().orElse(null);
        }
    }

    static void replaceDir(Path staging, Path dest) throws IOException {
        deleteTree(dest);
        Files.createDirectories(dest.getParent());
        Files.move(staging, dest);
    }

    static void deleteTree(Path path) throws IOException {
        if (!Files.exists(path)) return;
        try (var walk = Files.walk(path)) {
            for (Path p : walk.sorted(Comparator.reverseOrder()).toList())
                Files.deleteIfExists(p);
        }
    }

    static void copyEntry(ZipFile zip, ZipEntry entry, Path dest) throws IOException {
        Files.createDirectories(dest.getParent());
        try (InputStream in = zip.getInputStream(entry)) {
            Files.copy(in, dest, StandardCopyOption.REPLACE_EXISTING);
        }
    }

    static void copy(Path from, Path to) throws IOException {
        Files.createDirectories(to.getParent());
        Files.copy(from, to, StandardCopyOption.REPLACE_EXISTING);
    }

    static void copyChecked(Path from, Path to) throws IOException {
        if (!Files.isRegularFile(from) || Files.size(from) == 0)
            throw new IOException("exportador não produziu " + from.getFileName());
        copy(from, to);
    }

    static String joinCp(List<Path> jars) {
        StringBuilder sb = new StringBuilder();
        for (Path jar : jars) {
            if (!sb.isEmpty()) sb.append(File.pathSeparator);
            sb.append(jar);
        }
        return sb.toString();
    }

    static String sha256(Path file) throws Exception { return digest(file, "SHA-256"); }
    static String sha1(Path file) throws Exception { return digest(file, "SHA-1"); }

    static String digest(Path file, String algorithm) throws Exception {
        MessageDigest md = MessageDigest.getInstance(algorithm);
        try (InputStream in = Files.newInputStream(file)) {
            byte[] buf = new byte[65536];
            int n;
            while ((n = in.read(buf)) > 0) md.update(buf, 0, n);
        }
        return HexFormat.of().formatHex(md.digest());
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> asMap(Object o) {
        if (o instanceof Map) return (Map<String, Object>) o;
        throw new IllegalArgumentException("JSON: objeto esperado");
    }

    @SuppressWarnings("unchecked")
    static List<Object> asList(Object o) {
        if (o instanceof List) return (List<Object>) o;
        throw new IllegalArgumentException("JSON: lista esperada");
    }

    static String env(String name, String fallback) {
        String v = System.getenv(name);
        return v == null || v.isBlank() ? fallback : v.trim();
    }

    static boolean truthy(String v) {
        return v != null && (v.equalsIgnoreCase("true") || v.equals("1")
                || v.equalsIgnoreCase("yes"));
    }

    static final PrintStream OUT = new PrintStream(
            new FileOutputStream(FileDescriptor.out), true, StandardCharsets.UTF_8);

    static void log(String msg) {
        OUT.println("[BorizonLoader] " + msg);
    }

    // Saída completa dos exportadores/validação vai para arquivo; o console
    // mostra só progresso curto. Erro de verdade volta pro console com o
    // trecho relevante — limpar log não é esconder erro.
    Path genLog() { return cache.resolve("generation.log"); }

    boolean debug() { return truthy(env("BORIZON_DEBUG", "0")); }

    void genLogHeader(String what) throws IOException {
        Files.createDirectories(cache);
        Files.writeString(genLog(), "\n=== " + what + " ===\n",
                StandardOpenOption.CREATE, StandardOpenOption.APPEND);
    }

    void showGenLogTail(String what) {
        try {
            List<String> lines = Files.readAllLines(genLog());
            int from = Math.max(0, lines.size() - 30);
            System.err.println("[BorizonLoader] últimas linhas de " + what
                    + " (log completo em .borizon/generation.log):");
            lines.subList(from, lines.size()).forEach(System.err::println);
        } catch (IOException ignored) {
            // sem log legível, o erro original já diz o essencial
        }
    }

    /** JSON mínimo: parse (objeto/lista/string/número/bool/null) e escrita compacta. */
    static final class Json {
        private final String s;
        private int i;

        private Json(String s) { this.s = s; }

        static Object parse(String text) {
            Json j = new Json(text);
            Object v = j.value();
            j.ws();
            if (j.i != j.s.length()) throw new IllegalArgumentException("JSON com lixo no fim");
            return v;
        }

        private void ws() {
            while (i < s.length() && Character.isWhitespace(s.charAt(i))) i++;
        }

        private Object value() {
            ws();
            if (i >= s.length()) throw new IllegalArgumentException("JSON truncado");
            char c = s.charAt(i);
            return switch (c) {
                case '{' -> object();
                case '[' -> array();
                case '"' -> string();
                case 't' -> { expect("true"); yield Boolean.TRUE; }
                case 'f' -> { expect("false"); yield Boolean.FALSE; }
                case 'n' -> { expect("null"); yield null; }
                default -> number();
            };
        }

        private void expect(String word) {
            if (!s.startsWith(word, i)) throw new IllegalArgumentException("JSON inválido em " + i);
            i += word.length();
        }

        private Map<String, Object> object() {
            Map<String, Object> map = new LinkedHashMap<>();
            i++;
            ws();
            if (i < s.length() && s.charAt(i) == '}') { i++; return map; }
            while (true) {
                ws();
                String key = string();
                ws();
                if (s.charAt(i++) != ':') throw new IllegalArgumentException("JSON: ':' esperado");
                map.put(key, value());
                ws();
                char c = s.charAt(i++);
                if (c == '}') return map;
                if (c != ',') throw new IllegalArgumentException("JSON: ',' esperado");
            }
        }

        private List<Object> array() {
            List<Object> list = new ArrayList<>();
            i++;
            ws();
            if (i < s.length() && s.charAt(i) == ']') { i++; return list; }
            while (true) {
                list.add(value());
                ws();
                char c = s.charAt(i++);
                if (c == ']') return list;
                if (c != ',') throw new IllegalArgumentException("JSON: ',' esperado");
            }
        }

        private String string() {
            if (s.charAt(i) != '"') throw new IllegalArgumentException("JSON: string esperada");
            i++;
            StringBuilder sb = new StringBuilder();
            while (true) {
                char c = s.charAt(i++);
                if (c == '"') return sb.toString();
                if (c == '\\') {
                    char e = s.charAt(i++);
                    switch (e) {
                        case '"' -> sb.append('"');
                        case '\\' -> sb.append('\\');
                        case '/' -> sb.append('/');
                        case 'b' -> sb.append('\b');
                        case 'f' -> sb.append('\f');
                        case 'n' -> sb.append('\n');
                        case 'r' -> sb.append('\r');
                        case 't' -> sb.append('\t');
                        case 'u' -> {
                            sb.append((char) Integer.parseInt(s.substring(i, i + 4), 16));
                            i += 4;
                        }
                        default -> throw new IllegalArgumentException("JSON: escape inválido");
                    }
                } else {
                    sb.append(c);
                }
            }
        }

        private Object number() {
            int start = i;
            while (i < s.length() && "-+0123456789.eE".indexOf(s.charAt(i)) >= 0) i++;
            String n = s.substring(start, i);
            try {
                return Long.parseLong(n);
            } catch (NumberFormatException e) {
                return Double.parseDouble(n);
            }
        }

        static String write(Object value) {
            StringBuilder sb = new StringBuilder();
            writeValue(sb, value);
            return sb.toString();
        }

        private static void writeValue(StringBuilder sb, Object v) {
            if (v == null) sb.append("null");
            else if (v instanceof String str) writeString(sb, str);
            else if (v instanceof Boolean || v instanceof Number) sb.append(v);
            else if (v instanceof Map<?, ?> map) {
                sb.append('{');
                boolean first = true;
                for (var e : map.entrySet()) {
                    if (!first) sb.append(',');
                    first = false;
                    writeString(sb, String.valueOf(e.getKey()));
                    sb.append(':');
                    writeValue(sb, e.getValue());
                }
                sb.append('}');
            } else if (v instanceof Collection<?> col) {
                sb.append('[');
                boolean first = true;
                for (Object item : col) {
                    if (!first) sb.append(',');
                    first = false;
                    writeValue(sb, item);
                }
                sb.append(']');
            } else {
                writeString(sb, String.valueOf(v));
            }
        }

        private static void writeString(StringBuilder sb, String str) {
            sb.append('"');
            for (char c : str.toCharArray()) {
                switch (c) {
                    case '"' -> sb.append("\\\"");
                    case '\\' -> sb.append("\\\\");
                    case '\n' -> sb.append("\\n");
                    case '\r' -> sb.append("\\r");
                    case '\t' -> sb.append("\\t");
                    case '\b' -> sb.append("\\b");
                    case '\f' -> sb.append("\\f");
                    default -> {
                        if (c < 0x20) sb.append(String.format("\\u%04x", (int) c));
                        else sb.append(c);
                    }
                }
            }
            sb.append('"');
        }
    }
}
