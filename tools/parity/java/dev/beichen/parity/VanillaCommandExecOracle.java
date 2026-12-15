// derived from horizon-rust/horizon mods/horizon/src/test/java/dev/horizonlab/parity/VanillaCommandExecOracle.java at afa7e36, MIT
// adapted for BeichenMC: package dev.beichen.parity; a stand-in integrated server (vanilla 26.3 MinecraftServer,
// generated overworld), one player named Player that the console ops, and per command the feedback messages it
// receives plus what its CommandResultCallback reported. Messages are plain text here; Horizon's styled spans and
// its mod fixtures are not carried over. tools/parity/test_command_exec_parity.py drives it.
package dev.beichen.parity;

import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.authlib.GameProfile;
import com.mojang.authlib.services.ServicesKeySet;
import com.mojang.serialization.Lifecycle;
import io.netty.channel.embedded.EmbeddedChannel;
import java.net.Proxy;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.UUID;
import java.util.function.BooleanSupplier;
import net.minecraft.SharedConstants;
import net.minecraft.commands.Commands;
import net.minecraft.core.BlockPos;
import net.minecraft.core.MappedRegistry;
import net.minecraft.core.Registry;
import net.minecraft.core.UUIDUtil;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.Connection;
import net.minecraft.network.chat.ChatType;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.OutgoingChatMessage;
import net.minecraft.network.protocol.PacketFlow;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.Services;
import net.minecraft.server.WorldLoader;
import net.minecraft.server.WorldStem;
import net.minecraft.server.level.ClientInformation;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.level.progress.LoggingLevelLoadListener;
import net.minecraft.server.network.CommonListenerCookie;
import net.minecraft.server.notifications.EmptyNotificationService;
import net.minecraft.server.notifications.NotificationManager;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.permissions.LevelBasedPermissionSet;
import net.minecraft.server.players.NameAndId;
import net.minecraft.server.players.PlayerList;
import net.minecraft.server.players.ProfileResolver;
import net.minecraft.server.players.UserNameToIdResolver;
import net.minecraft.util.Util;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.LevelSettings;
import net.minecraft.world.level.WorldDataConfiguration;
import net.minecraft.world.level.dimension.LevelStem;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.levelgen.WorldDimensions;
import net.minecraft.world.level.levelgen.WorldGenSettings;
import net.minecraft.world.level.levelgen.WorldOptions;
import net.minecraft.world.level.levelgen.presets.WorldPresets;
import net.minecraft.world.level.storage.LevelDataAndDimensions;
import net.minecraft.world.level.storage.LevelStorageSource;
import net.minecraft.world.level.storage.PrimaryLevelData;

/**
 * Runs a command script through vanilla's real command implementations as the
 * player "Player" (opped by the console first), recording per command the
 * system and chat messages the player receives and the results reported to
 * the player's CommandResultCallback. Shared by test_command_exec_parity.py.
 *
 *   VanillaCommandExecOracle <universe> <script.jsonl> <out.jsonl> <seed>
 *
 * Each input line is a JSON object; `{"op":"cmd","cmd":"/...","record":false}`
 * runs a command (record defaults to true). Other ops are ignored.
 */
public final class VanillaCommandExecOracle {
    static final List<String> messages = new ArrayList<>();

    static final class Resolver implements ProfileResolver, UserNameToIdResolver {
        @Override public Optional<GameProfile> fetchByName(String name) { return Optional.empty(); }
        @Override public Optional<GameProfile> fetchById(UUID id) { return Optional.empty(); }
        @Override public void add(NameAndId nameAndId) {}
        @Override public Optional<NameAndId> get(String name) { return Optional.empty(); }
        @Override public Optional<NameAndId> get(UUID id) { return Optional.empty(); }
        @Override public void resolveOfflineUsers(boolean value) {}
        @Override public void save() {}
    }

    static final class Server extends MinecraftServer {
        final Path script;
        final Path output;
        boolean ran;

        static Server create(Thread thread, LevelStorageSource.LevelStorageAccess access, PackRepository packs, long seed, Path script, Path output) throws Exception {
            packs.reload();
            WorldDataConfiguration config = WorldDataConfiguration.DEFAULT;
            LevelSettings settings = new LevelSettings("Harness", GameType.SURVIVAL, LevelSettings.DifficultySettings.DEFAULT, true, config);
            WorldLoader.PackConfig packConfig = new WorldLoader.PackConfig(packs, config, false, true);
            WorldLoader.InitConfig init = new WorldLoader.InitConfig(packConfig, Commands.CommandSelection.INTEGRATED, LevelBasedPermissionSet.OWNER);
            WorldOptions options = new WorldOptions(seed, true, false);
            WorldStem stem = Util.<WorldStem>blockUntilDone(executor -> WorldLoader.load(init, context -> {
                Registry<LevelStem> noDatapackDimensions = new MappedRegistry<>(Registries.LEVEL_STEM, Lifecycle.stable()).freeze();
                WorldDimensions dimensions = context.datapackWorldRegistries().lookupOrThrow(Registries.WORLD_PRESET)
                    .getOrThrow(WorldPresets.NORMAL).value().createWorldDimensions();
                WorldDimensions.Complete complete = dimensions.bake(noDatapackDimensions);
                PrimaryLevelData data = new PrimaryLevelData(settings, complete.specialWorldProperty(), complete.lifecycle());
                return new WorldLoader.DataLoadOutput<>(
                    new LevelDataAndDimensions.WorldDataAndGenSettings(data, new WorldGenSettings(options, dimensions)),
                    complete.dimensionsRegistryAccess());
            }, WorldStem::new, Util.backgroundExecutor(), executor)).get();
            return new Server(thread, access, packs, stem, script, output);
        }

        Server(Thread thread, LevelStorageSource.LevelStorageAccess access, PackRepository packs, WorldStem stem, Path script, Path output) {
            // 26.4 `MinecraftServer` takes a trailing `long` (its creation
            // timestamp, in the `System.nanoTime()` basis the tick timers use).
            super(thread, access, packs, stem, Optional.of(new GameRules(WorldDataConfiguration.DEFAULT.enabledFeatures())), Proxy.NO_PROXY,
                DataFixers.getDataFixer(), new Services(null, ServicesKeySet.EMPTY, null, new Resolver(), new Resolver()),
                LoggingLevelLoadListener.forDedicatedServer(), false, new NotificationManager(), System.nanoTime());
            this.script = script;
            this.output = output;
        }

        @Override protected boolean initServer() {
            this.setPlayerList(new PlayerList(this, this.registries(), this.playerDataStorage, new EmptyNotificationService()) {});
            this.loadLevel();
            return true;
        }

        // The stand-in integrated owner is the only player (`IntegratedServer`'s owner check, by name).
        @Override public boolean isSingleplayerOwner(NameAndId nameAndId) {
            return nameAndId.name().equals("Player");
        }

        // Stand-in integrated-server policy hooks (no dedicated properties, no tick-time chart, no RCON broadcast).
        @Override public LevelBasedPermissionSet operatorUserPermissions() { return LevelBasedPermissionSet.OWNER; }
        @Override public net.minecraft.server.permissions.PermissionSet getFunctionCompilationPermissions() { return LevelBasedPermissionSet.GAMEMASTER; }
        @Override public boolean shouldRconBroadcast() { return false; }
        @Override protected net.minecraft.util.debugchart.SampleLogger getTickTimeLogger() { return new net.minecraft.util.debugchart.LocalSampleLogger(4); }
        @Override public boolean isTickTimeLoggingEnabled() { return false; }
        @Override public net.minecraft.SystemReport fillServerSystemReport(net.minecraft.SystemReport report) { return report; }
        @Override public boolean isDedicatedServer() { return false; }
        @Override public int getRateLimitPacketsPerSecond() { return 0; }
        @Override public int getCommandSpamThresholdSeconds() { return 0; }
        @Override public int getChatSpamThresholdSeconds() { return 0; }
        @Override public boolean useNativeTransport() { return false; }
        @Override public boolean isPublished() { return false; }
        @Override public boolean shouldInformAdmins() { return true; }

        @Override public String getMotd() { return ""; }
        @Override public String getServerVersion() { return SharedConstants.getCurrentVersion().name(); }
        @Override public int getPlayerCount() { return this.getPlayerList().getPlayerCount(); }
        @Override public int getMaxPlayers() { return 20; }

        @Override protected void tickServer(BooleanSupplier haveTime) {
            if (ran) {
                return;
            }
            ran = true;
            try {
                runScript();
            } catch (Throwable t) {
                t.printStackTrace();
                Runtime.getRuntime().halt(2);
            }
            System.out.flush();
            Runtime.getRuntime().halt(0);
        }

        void runScript() throws java.io.IOException {
            ServerLevel level = this.overworld();
            GameProfile profile = new GameProfile(UUIDUtil.createOfflinePlayerUUID("Player"), "Player");
            CommonListenerCookie cookie = CommonListenerCookie.createInitial(profile, false);
            ServerPlayer player = new ServerPlayer(this, level, profile, ClientInformation.createDefault()) {
                @Override public void sendSystemMessage(Component message, boolean overlay) {
                    if (!overlay) {
                        messages.add(message.getString());
                    }
                }
                @Override public void sendChatMessage(OutgoingChatMessage message, boolean filtered, ChatType.Bound chatType) {
                    messages.add(chatType.decorate(message.content()).getString());
                }
            };
            Connection connection = new Connection(PacketFlow.SERVERBOUND);
            new EmbeddedChannel(connection);
            this.getPlayerList().placeNewPlayer(connection, player, cookie);
            // The console grants the player operator status (the stand-in owner), like the probe's `op Player`.
            this.getCommands().performPrefixedCommand(this.createCommandSourceStack(), "op Player");
            // The probe boots the pre-generated `run/worlds/oracle-copy` world (`profiles/vanilla.toml`):
            // a 32x32 test arena — `bedrock` at y=199 under `stone` at y=200 for x,z in [-15,15] — over
            // vanilla terrain. Recreate it here: `Level.setBlock` force-generates the chunks to FULL, which
            // makes their entity sections accessible to `@e`/`@a` selectors
            // (`EntitySectionStorage.getEntities` only reads `status.isAccessible()` sections) and gives
            // /spreadplayers and `execute if block` the same columns the probe reads.
            for (int x = -15; x <= 15; x++) {
                for (int z = -15; z <= 15; z++) {
                    level.setBlock(new BlockPos(x, 199, z), Blocks.BEDROCK.defaultBlockState(), 2);
                    level.setBlock(new BlockPos(x, 200, z), Blocks.STONE.defaultBlockState(), 2);
                    for (int y = 201; y <= 215; y++) {
                        level.setBlock(new BlockPos(x, y, z), Blocks.AIR.defaultBlockState(), 2);
                    }
                }
            }
            // The probe ticks the world six times after joining (`client.sync(&mut test, 6)`). Without it a chunk is not
            // entity-ticking yet, so selectors miss an entity summoned in the first tick (`/kill @e[tag=t]` after `/summon pig`).
            for (int i = 0; i < 6; i++) {
                super.tickServer(() -> true);
            }
            // Worldgen can still drop mobs (ocean fish, spawned animals); selectors in the corpus would
            // see them on this side only (the probe's fixture world is empty of entities), so they are
            // cleared once the chunks are ticking.
            for (Entity entity : level.getAllEntities()) {
                if (!(entity instanceof ServerPlayer)) {
                    entity.discard();
                }
            }
            messages.clear();

            Gson gson = new Gson();
            StringBuilder out = new StringBuilder();
            for (String line : Files.readAllLines(script, StandardCharsets.UTF_8)) {
                if (line.isBlank()) {
                    continue;
                }
                JsonObject op = JsonParser.parseString(line).getAsJsonObject();
                if (!op.get("op").getAsString().equals("cmd")) {
                    continue;
                }
                String command = op.get("cmd").getAsString();
                messages.clear();
                List<JsonArray> results = new ArrayList<>();
                var source = player.createCommandSourceStack().withCallback((success, value) -> {
                    JsonArray r = new JsonArray();
                    r.add(success);
                    r.add(value);
                    results.add(r);
                });
                this.getCommands().performPrefixedCommand(source, command);
                if (!op.has("record") || op.get("record").getAsBoolean()) {
                    JsonObject record = new JsonObject();
                    record.addProperty("cmd", command);
                    JsonArray m = new JsonArray();
                    messages.forEach(m::add);
                    record.add("messages", m);
                    JsonArray r = new JsonArray();
                    results.forEach(r::add);
                    record.add("results", r);
                    out.append(gson.toJson(record)).append('\n');
                }
            }
            Files.writeString(output, out.toString(), StandardCharsets.UTF_8);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        Path universe = Path.of(args[0]);
        Path script = Path.of(args[1]).toAbsolutePath();
        Path output = Path.of(args[2]).toAbsolutePath();
        long seed = Long.parseLong(args[3]);
        Files.createDirectories(universe);
        LevelStorageSource.LevelStorageAccess access = LevelStorageSource.createDefault(universe).createAccess("harness");
        PackRepository packs = ServerPacksSource.createPackRepository(access);
        MinecraftServer.spin(thread -> {
            try {
                return Server.create(thread, access, packs, seed, script, output);
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
        });
    }
}
