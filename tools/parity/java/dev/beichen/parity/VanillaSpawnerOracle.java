// BeichenMC parity oracle for the custom spawners (26.3 `PhantomSpawner` and `PatrolSpawner`). It runs vanilla's own
// `tick` on the headless overworld of VanillaBlockUpdateOracle (`World`, a real ServerLevel with overridden reads), with
// headless players, and prints one block per case: for every tick the entities the tick added (type, block position,
// patrol-leader flag) and a fingerprint of the level random. `parity-probe spawner` prints the same blocks from the
// server's spawner walks (`CustomSpawnerLevel`), and the two must be byte-identical.
//
// Case fields: `mode` (`phantom` | `patrol`), `ticks`, `seed`, `sky` and `block` (light at every position), `sky_darken`,
// `difficulty` (peaceful | easy | normal | hard), `village` (`isCloseToVillage`), `chunks_loaded`, `solid` (stone
// positions, the rest is air), `players` (`x`, `y`, `z`, `spectator`, `time_since_rest` in join order).
// The local time and the moon are fixed at zero (`World.getCurrentDifficultyAt`).
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.stats.ServerStatsCounter;
import net.minecraft.stats.Stat;
import net.minecraft.stats.Stats;
import net.minecraft.util.Mth;
import net.minecraft.world.Difficulty;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.monster.PatrollingMonster;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.levelgen.PatrolSpawner;
import net.minecraft.world.level.levelgen.PhantomSpawner;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.phys.Vec3;

public final class VanillaSpawnerOracle {
    /** `ServerPlayer` without its constructor: the spawners read the spectator flag, the position and the stats. */
    static final class FakePlayer extends ServerPlayer {
        boolean spectator;
        ServerStatsCounter counter;

        FakePlayer() {
            super(null, null, null, null);
        }

        @Override
        public boolean isSpectator() {
            return spectator;
        }

        /** The fake player has no game mode (`gameMode` is null): survival, as the probe's players are. */
        @Override
        public boolean isCreative() {
            return false;
        }

        /** `hasNearbyAlivePlayer` reads `isAlive` (`EntitySelector.LIVING_ENTITY_STILL_ALIVE`); the fake player has no entity data. */
        @Override
        public boolean isAlive() {
            return true;
        }

        @Override
        public ServerStatsCounter getStats() {
            return counter;
        }
    }

    static Field skyDarkenField, blockPositionField;

    static VanillaBlockUpdateOracle.World setup(JsonObject c, Field idField, Field positionField, Field statsField) throws Exception {
        VanillaBlockUpdateOracle.World world = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.World.class);
        world.cells = new HashMap<>();
        world.blockEvents = new LinkedHashSet<>();
        world.pendingEvents = new LinkedHashMap<>();
        world.entities = new ArrayList<>();
        world.log = new StringBuilder();
        world.rng = new LegacyRandomSource(c.get("seed").getAsLong());
        world.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        world.type = VanillaBlockUpdateOracle.OVERWORLD_TYPE;
        world.skyLight = c.get("sky").getAsInt();
        world.blockLight = c.get("block").getAsInt();
        world.skyDarkenLevel = c.get("sky_darken").getAsInt();
        world.difficultyLevel = Difficulty.valueOf(c.get("difficulty").getAsString().toUpperCase(Locale.ROOT));
        world.village = c.get("village").getAsBoolean();
        world.chunksUnloaded = !c.get("chunks_loaded").getAsBoolean();
        world.fixedDifficulty = true;
        // `Mob` construction builds a PathNavigation that reads `level.getServer().debugSubscribers()` (PathNavigation).
        world.server = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.Server.class);
        // `Level.isBrightOutside` reads the field, not `getSkyDarken()` (Level).
        skyDarkenField.setInt(world, c.get("sky_darken").getAsInt());
        for (JsonElement e : c.getAsJsonArray("solid")) {
            JsonArray s = e.getAsJsonArray();
            world.cells.put(new BlockPos(s.get(0).getAsInt(), s.get(1).getAsInt(), s.get(2).getAsInt()),
                Blocks.STONE.defaultBlockState());
        }
        List<ServerPlayer> players = new ArrayList<>();
        for (JsonElement e : c.getAsJsonArray("players")) {
            JsonObject p = e.getAsJsonObject();
            FakePlayer player = VanillaBlockUpdateOracle.make(FakePlayer.class);
            idField.set(player, 1000 + players.size());
            // Block centre, so `blockPosition()` is the case's block.
            positionField.set(player, new Vec3(p.get("x").getAsInt() + 0.5, p.get("y").getAsInt(), p.get("z").getAsInt() + 0.5));
            // `Entity.blockPosition` is a cached field (Entity), set by `setPos` in vanilla.
            blockPositionField.set(player, new BlockPos(p.get("x").getAsInt(), p.get("y").getAsInt(), p.get("z").getAsInt()));
            player.spectator = p.get("spectator").getAsBoolean();
            ServerStatsCounter counter = VanillaBlockUpdateOracle.make(ServerStatsCounter.class);
            Object2IntMapHolder.init(counter, statsField, p.get("time_since_rest").getAsInt());
            player.counter = counter;
            players.add(player);
        }
        world.playerList = players;
        return world;
    }

    static String run(JsonObject c, Field idField, Field positionField, Field statsField) throws Exception {
        String mode = c.get("mode").getAsString();
        if (mode.equals("reinforce") || mode.equals("leader")) {
            return VanillaZombieCases.run(setup(c, idField, positionField, statsField), c);
        }
        VanillaBlockUpdateOracle.World world = setup(c, idField, positionField, statsField);

        StringBuilder out = new StringBuilder();
        int ticks = c.get("ticks").getAsInt();
        if (c.get("mode").getAsString().equals("phantom")) {
            PhantomSpawner spawner = new PhantomSpawner();
            for (int i = 0; i < ticks; i++) {
                world.entities.clear();
                spawner.tick(world, true);
                report(out, i, world);
            }
        } else {
            PatrolSpawner spawner = new PatrolSpawner();
            for (int i = 0; i < ticks; i++) {
                world.entities.clear();
                spawner.tick(world, true);
                report(out, i, world);
            }
        }
        return out.toString().stripTrailing();
    }

    /** The `StatsCounter.stats` map with `TIME_SINCE_REST` set (`StatsCounter`, `Stats.CUSTOM`). */
    static final class Object2IntMapHolder {
        static void init(ServerStatsCounter counter, Field statsField, int timeSinceRest) throws Exception {
            var map = new it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap<Stat<?>>();
            map.defaultReturnValue(0);
            map.put(Stats.CUSTOM.get(Stats.TIME_SINCE_REST), timeSinceRest);
            statsField.set(counter, map);
        }
    }

    static void report(StringBuilder out, int tick, VanillaBlockUpdateOracle.World world) {
        out.append("tick ").append(tick).append(' ').append(world.entities.size()).append('\n');
        for (Entity e : world.entities) {
            BlockPos p = e.blockPosition();
            boolean leader = e instanceof PatrollingMonster pm && pm.isPatrolLeader();
            out.append(BuiltInRegistries.ENTITY_TYPE.getKey(e.getType())).append(' ')
                .append(p.getX()).append(' ').append(p.getY()).append(' ').append(p.getZ()).append(' ')
                .append(leader ? 1 : 0).append('\n');
        }
        out.append("rng ").append(world.rng.nextInt(1000000007));
        out.append('\n');
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        ParityData.init();
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        Field idField = Entity.class.getDeclaredField("id");
        idField.setAccessible(true);
        Field positionField = Entity.class.getDeclaredField("position");
        positionField.setAccessible(true);
        Field statsField = net.minecraft.stats.StatsCounter.class.getDeclaredField("stats");
        statsField.setAccessible(true);
        skyDarkenField = Level.class.getDeclaredField("skyDarken");
        skyDarkenField.setAccessible(true);
        blockPositionField = Entity.class.getDeclaredField("blockPosition");
        blockPositionField.setAccessible(true);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c, idField, positionField, statsField));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    root.printStackTrace();
                    out.println("error " + root);
                }
            }
        }
    }
}
