// BeichenMC weather oracle: vanilla ServerLevel.advanceWeatherCycle (ServerLevel) run on the
// headless level of VanillaBlockUpdateOracle. Nothing here is copied from another project.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.players.PlayerList;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.saveddata.WeatherData;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.tags.BlockTags;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.world.Difficulty;
import net.minecraft.world.DifficultyInstance;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntitySpawnRequest;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LightningBolt;
import net.minecraft.world.entity.animal.equine.SkeletonHorse;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.village.poi.PoiManager;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.storage.ChunkIOErrorReporter;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;
import net.minecraft.world.phys.Vec3;

/**
 * Drives one case per line: a saved WeatherData state (`clear`, `rain`, `thunder`, `raining`, `thundering`),
 * the eased levels (`rainLevel`, `thunderLevel`), the level random's `seed` and a tick count. Every tick runs
 * `advanceWeatherCycle` and prints the saved fields, the two levels as float bits and the next long of the level
 * random, so the timer draws and their order are compared, not only the end state.
 */
public final class VanillaWeatherOracle {
    private VanillaWeatherOracle() {}

    /** A concrete player list for the headless level: `PlayerList` is abstract, and no player is connected. */
    static final class NoPlayers extends PlayerList {
        private NoPlayers() {
            super(null, null, null, null);
        }
    }

    public static void main(String[] args) throws Exception {
        VanillaBlockUpdateOracle.init(Path.of(args[0]));
        Method advance = ServerLevel.class.getDeclaredMethod("advanceWeatherCycle");
        advance.setAccessible(true);
        Field rain = Level.class.getDeclaredField("rainLevel");
        rain.setAccessible(true);
        Field thunder = Level.class.getDeclaredField("thunderLevel");
        thunder.setAccessible(true);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                var f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    if (f.has("strikes")) {
                        runStrikes(f, result);
                    } else if (f.has("calls")) {
                        runPrecipitation(f, result);
                    } else {
                        run(f, result, advance, rain, thunder);
                    }
                } catch (Throwable e) {
                    Throwable c = e;
                    while (c.getCause() != null) c = c.getCause();
                    StackTraceElement[] st = c.getStackTrace();
                    result.append("error ").append(c.getClass().getSimpleName());
                    for (int i = 0; i < Math.min(st.length, 8); i++) result.append(" | ").append(st[i]);
                    result.append('\n');
                }
                out.print(result);
            }
        }
    }

    static void run(JsonObject f, StringBuilder result, Method advance, Field rain, Field thunder) throws Exception {
        JsonObject setup = new JsonObject();
        setup.addProperty("seed", f.get("seed").getAsLong());
        setup.add("cells", new JsonArray());
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(setup);
        WeatherData data = new WeatherData(
            f.get("clear").getAsInt(),
            f.get("rain").getAsInt(),
            f.get("thunder").getAsInt(),
            f.get("raining").getAsBoolean(),
            f.get("thundering").getAsBoolean());
        VanillaBlockUpdateOracle.Server.weather = data;
        // ServerLevel.getWeatherData and the broadcasts read `this.server`: point it at the stub server.
        VanillaBlockUpdateOracle.set(ServerLevel.class, w, "server", w.server);
        PlayerList list = VanillaBlockUpdateOracle.make(NoPlayers.class);
        VanillaBlockUpdateOracle.set(PlayerList.class, list, "players", new ArrayList<>());
        VanillaBlockUpdateOracle.Server.players = list;
        rain.setFloat(w, f.get("rainLevel").getAsFloat());
        thunder.setFloat(w, f.get("thunderLevel").getAsFloat());
        int ticks = f.get("ticks").getAsInt();
        for (int t = 0; t < ticks; t++) {
            advance.invoke(w);
            result.append("tick ").append(t)
                .append(' ').append(data.getClearWeatherTime())
                .append(' ').append(data.getThunderTime())
                .append(' ').append(data.getRainTime())
                .append(' ').append(data.isRaining() ? 1 : 0)
                .append(' ').append(data.isThundering() ? 1 : 0)
                .append(' ').append(Float.floatToRawIntBits(rain.getFloat(w)))
                .append(' ').append(Float.floatToRawIntBits(thunder.getFloat(w)))
                .append(' ').append(w.rng.nextLong())
                .append('\n');
        }
    }

    /**
     * The precipitation family: `ServerLevel.tickPrecipitation` (ServerLevel) on the case's cells, biome
     * and gamerules, one call per `calls` entry `[x, z]`. Each call prints the level random's next long and the states
     * of the column in `window` (`[y0, y1]`), in the probe's `describe_ours` format.
     */
    static void runPrecipitation(JsonObject f, StringBuilder result) throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(f);
        if (f.has("biome")) {
            var key = ResourceKey.create(Registries.BIOME, Identifier.parse(f.get("biome").getAsString()));
            w.registries = worldRegistries();
            w.biome = w.registries.lookupOrThrow(Registries.BIOME).getOrThrow(key);
        }
        if (f.has("gamerules")) {
            for (Map.Entry<String, com.google.gson.JsonElement> rule : f.getAsJsonObject("gamerules").entrySet()) {
                if (!rule.getKey().equals("max_snow_accumulation_height")) {
                    throw new IllegalArgumentException("gamerule " + rule.getKey());
                }
                w.rules.set(GameRules.MAX_SNOW_ACCUMULATION_HEIGHT, rule.getValue().getAsInt(), null);
            }
        }
        int y0 = f.getAsJsonArray("window").get(0).getAsInt();
        int y1 = f.getAsJsonArray("window").get(1).getAsInt();
        int index = 0;
        for (var call : f.getAsJsonArray("calls")) {
            var xz = call.getAsJsonArray();
            int x = xz.get(0).getAsInt();
            int z = xz.get(1).getAsInt();
            w.tickPrecipitation(new BlockPos(x, 0, z));
            result.append("call ").append(index++).append(' ').append(w.rng.nextLong());
            for (int y = y0; y <= y1; y++) {
                result.append(' ').append(describe(w.getBlockState(new BlockPos(x, y, z))));
            }
            result.append('\n');
        }
    }

    /** The world registries (biomes, dimension types) loaded from the vanilla data pack, as `loadDimensionType` does. */
    static net.minecraft.core.RegistryAccess worldRegistries() throws Exception {
        var repo = net.minecraft.server.packs.repository.ServerPacksSource.createVanillaTrustedRepository();
        repo.reload();
        repo.setSelected(java.util.List.of("vanilla"));
        var resources = new net.minecraft.server.packs.resources.MultiPackResourceManager(
            net.minecraft.server.packs.PackType.SERVER_DATA, repo.openAllSelected());
        var layers = net.minecraft.server.RegistryLayer.createRegistryAccess();
        var staticTags = net.minecraft.tags.TagLoader.loadTagsForExistingRegistries(
            resources, layers.getLayer(net.minecraft.server.RegistryLayer.STATIC));
        var context = net.minecraft.tags.TagLoader.buildUpdatedLookups(
            layers.getAccessForLoading(net.minecraft.server.RegistryLayer.WORLD), staticTags);
        var world = net.minecraft.resources.RegistryDataLoader.load(
            resources, context, net.minecraft.resources.RegistryDataLoader.WORLD_REGISTRIES, Runnable::run).join();
        staticTags.forEach(net.minecraft.core.Registry.PendingTags::apply);
        return world;
    }

    /**
     * The strike family: `ServerLevel.tickThunder` (ServerLevel) for each call's chunk, with the
     * 1-in-100000 roll forced (the probe's hook; it is the only draw skipped). Each call prints where the bolt struck
     * (`none` when `isRainingAt` fails), the level random's next long, the watched cells and every mob (`h<health bits>`
     * or `dead`). The bolts are not ticked: `Entity.tick` needs real chunks (`EntityFluidInteraction`), so the bolt's
     * effects (fire, copper, damage) are not compared here. Easy difficulty: zombies spawn, the trap roll is drawn and
     * never passes, and spawnFire's extra sources (NORMAL/HARD only) do not run.
     */
    static void runStrikes(JsonObject f, StringBuilder result) throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(f);
        VanillaBlockUpdateOracle.set(Level.class, w, "randValue", f.get("rand").getAsInt());
        w.raining = f.get("raining").getAsBoolean();
        w.thundering = true;
        w.difficultyLevel = Difficulty.EASY;
        w.entities = new ArrayList<>();
        w.spawned = w.entities;
        w.skyAt = p -> skyLightAt(w, p);
        w.poi = rodPois(w, Files.createTempDirectory("strike-poi"));
        var key = ResourceKey.create(Registries.BIOME, Identifier.parse(f.get("biome").getAsString()));
        w.registries = worldRegistries();
        w.biome = w.registries.lookupOrThrow(Registries.BIOME).getOrThrow(key);
        List<LivingEntity> mobs = new ArrayList<>();
        for (var m : f.getAsJsonArray("mobs")) {
            var c = m.getAsJsonArray();
            LivingEntity zombie = EntityTypes.ZOMBIE.create(w, new EntitySpawnRequest(EntitySpawnReason.EVENT, true));
            zombie.setPos(c.get(0).getAsDouble(), c.get(1).getAsDouble(), c.get(2).getAsDouble());
            w.addFreshEntity(zombie);
            mobs.add(zombie);
        }
        Method find = ServerLevel.class.getDeclaredMethod("findLightningTargetAround", BlockPos.class);
        find.setAccessible(true);
        int index = 0;
        for (var call : f.getAsJsonArray("calls")) {
            var c = call.getAsJsonArray();
            BlockPos start = w.getBlockRandomPos(c.get(0).getAsInt() << 4, 0, c.get(1).getAsInt() << 4, 15);
            BlockPos pos = (BlockPos) find.invoke(w, start);
            String strike = "none";
            if (w.isRainingAt(pos)) {
                DifficultyInstance difficulty = w.getCurrentDifficultyAt(pos);
                boolean trap = w.getGameRules().get(GameRules.SPAWN_MOBS)
                    && w.rng.nextDouble() < difficulty.getEffectiveDifficulty() * 0.01
                    && !w.getBlockState(pos.below()).is(BlockTags.LIGHTNING_RODS);
                if (trap) {
                    // `SkeletonHorse.setTrap(true)` on a new horse (`ServerLevel`).
                    SkeletonHorse horse = EntityTypes.SKELETON_HORSE.create(w, EntitySpawnReason.EVENT);
                    if (horse != null) {
                        horse.setTrap(true);
                        horse.setAge(0);
                        horse.setPos(pos.getX(), pos.getY(), pos.getZ());
                        w.addFreshEntity(horse);
                    }
                }
                LightningBolt bolt = EntityTypes.LIGHTNING_BOLT.create(w, new EntitySpawnRequest(EntitySpawnReason.EVENT, true));
                bolt.snapTo(Vec3.atBottomCenterOf(pos));
                bolt.setVisualOnly(trap);
                w.addFreshEntity(bolt);
                strike = pos.getX() + "," + pos.getY() + "," + pos.getZ();
            }
            result.append("call ").append(index++).append(' ').append(strike).append(' ').append(w.rng.nextLong());
            for (var p : f.getAsJsonArray("watch")) {
                var q = p.getAsJsonArray();
                result.append(' ').append(describe(w.getBlockState(new BlockPos(q.get(0).getAsInt(), q.get(1).getAsInt(), q.get(2).getAsInt()))));
            }
            for (LivingEntity mob : mobs) {
                result.append(' ').append(mob.isAlive() ? "h" + Float.floatToRawIntBits(mob.getHealth()) : "dead");
            }
            result.append('\n');
        }
    }

    /** `canSeeSky` of the headless cells: any non-air cell above the position is a roof (`BlockAndLightGetter.canSeeSky`). */
    static int skyLightAt(VanillaBlockUpdateOracle.World w, BlockPos p) {
        for (int y = p.getY() + 1; y <= w.getMaxY(); y++) {
            BlockState above = w.cells.get(new BlockPos(p.getX(), y, p.getZ()));
            if (above != null && !above.isAir()) return 0;
        }
        return 15;
    }

    /** The lightning rods of the case as POI records (`PoiTypes.LIGHTNING_ROD`), the source of `findLightningRod`. */
    static PoiManager rodPois(VanillaBlockUpdateOracle.World w, Path dir) throws Exception {
        PoiManager manager = new PoiManager(
            new RegionStorageInfo("strike", w.dimension(), "poi"),
            dir,
            DataFixers.getDataFixer(),
            true,
            w.registryAccess(),
            new ChunkIOErrorReporter() {
                @Override public void reportChunkLoadFailure(Throwable t, RegionStorageInfo i, net.minecraft.world.level.ChunkPos p) { throw new IllegalStateException(t); }
                @Override public void reportChunkSaveFailure(Throwable t, RegionStorageInfo i, net.minecraft.world.level.ChunkPos p) { throw new IllegalStateException(t); }
            },
            w);
        var rod = BuiltInRegistries.POINT_OF_INTEREST_TYPE.getOrThrow(PoiTypes.LIGHTNING_ROD);
        for (var e : new TreeMap<BlockPos, BlockState>(w.cells).entrySet()) {
            if (e.getValue().is(BlockTags.LIGHTNING_RODS)) manager.add(e.getKey(), rod);
        }
        return manager;
    }
    /** `Block{name}[k=v,...]` with the properties sorted by name, as `describe_ours` in parity-probe prints it. */
    static String describe(BlockState state) {
        StringBuilder out = new StringBuilder("Block{")
            .append(BuiltInRegistries.BLOCK.getKey(state.getBlock())).append('}');
        Map<String, String> props = new TreeMap<>();
        state.getValues().forEach(v -> props.put(v.property().getName(), v.value().toString()));
        if (!props.isEmpty()) {
            out.append('[');
            boolean first = true;
            for (Map.Entry<String, String> e : props.entrySet()) {
                if (!first) out.append(',');
                out.append(e.getKey()).append('=').append(e.getValue());
                first = false;
            }
            out.append(']');
        }
        return out.toString();
    }
}
