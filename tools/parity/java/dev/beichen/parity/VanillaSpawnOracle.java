// BeichenMC parity oracle for the natural spawner's pure pieces (26.3 `NaturalSpawner`, `LocalMobCapCalculator`,
// `Monster`). It runs vanilla code on the headless level of VanillaBlockUpdateOracle (its `World`, `Chunk` and light
// readings) and prints one result block per case; `parity-probe spawn` prints the same blocks from the server's
// spawner functions, and the two must be byte-identical.
//
// Modes:
//  - `cap`:  `LocalMobCapCalculator.addMob` / `canSpawn` with a `ChunkMap` whose `getPlayersCloseForSpawning` is the
//            vanilla filter (`ChunkMap`, spectators out, `euclideanDistanceSquared < 16384`).
//  - `pos`:  `NaturalSpawner.getRandomPosWithin` (private, `NaturalSpawner`) over a real `Heightmap`
//            primed with the case's WORLD_SURFACE first-available values, drawing from `Level.random`.
//  - `dark`: `Monster.isDarkEnoughToSpawn` (`Monster`) over the level's sky/block light and dimension type.
//  - `structure`: `NaturalSpawner.isInNetherFortressBounds` and `ChunkGenerator.getMobsAt` (`ChunkGenerator`)
//            over the case's starts, rebuilt as vanilla `StructureStart`s (their post-`postProcess` piece boxes, as
//            `parity-probe spawn-geometry` dumps them from the generator) in the one chunk every lookup reads.
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.Registries;
import net.minecraft.server.level.ChunkMap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.Mth;
import net.minecraft.util.SimpleBitStorage;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.MobCategory;
import net.minecraft.world.entity.monster.Monster;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.LocalMobCapCalculator;
import net.minecraft.world.level.NaturalSpawner;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.dimension.BuiltinDimensionTypes;
import net.minecraft.world.level.dimension.DimensionType;
import net.minecraft.world.level.levelgen.Heightmap;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.phys.Vec3;
import net.minecraft.core.registries.BuiltInRegistries;
import it.unimi.dsi.fastutil.longs.LongOpenHashSet;
import it.unimi.dsi.fastutil.longs.LongSet;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.resources.Identifier;
import net.minecraft.util.RandomSource;
import net.minecraft.util.random.WeightedList;
import net.minecraft.world.level.StructureManager;
import net.minecraft.world.level.WorldGenLevel;
import net.minecraft.world.level.biome.MobSpawnSettings;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.ChunkGenerator;
import net.minecraft.world.level.levelgen.NoiseBasedChunkGenerator;
import net.minecraft.world.level.levelgen.structure.BoundingBox;
import net.minecraft.world.level.levelgen.structure.Structure;
import net.minecraft.world.level.levelgen.structure.StructurePiece;
import net.minecraft.world.level.levelgen.structure.StructureStart;
import net.minecraft.world.level.levelgen.structure.pieces.PiecesContainer;
import net.minecraft.world.level.levelgen.structure.pieces.StructurePieceSerializationContext;
import net.minecraft.world.level.levelgen.structure.structures.NetherFortressStructure;

public final class VanillaSpawnOracle {
    /** `ChunkMap` without its constructor: only `getPlayersCloseForSpawning` is used, over the case's players. */
    static final class Spawns extends ChunkMap {
        // Never called: instances come from `VanillaBlockUpdateOracle.make` (Unsafe), so no ChunkMap state exists.
        Spawns() {
            super(null, null, null, null, null, null, null, null, null, null, 0, false);
        }
        List<ServerPlayer> players;
        Set<ServerPlayer> spectators;
        Method euclidean;

        @Override
        public List<ServerPlayer> getPlayersCloseForSpawning(ChunkPos pos) {
            List<ServerPlayer> out = new ArrayList<>();
            for (ServerPlayer player : players) {
                if (spectators.contains(player)) {
                    continue;
                }
                try {
                    // ChunkMap.playerIsCloseEnoughForSpawning: `euclideanDistanceSquared(pos, player.position()) < 16384.0`.
                    double d = (double) euclidean.invoke(null, pos, player.position());
                    if (d < 16384.0) {
                        out.add(player);
                    }
                } catch (ReflectiveOperationException e) {
                    throw new AssertionError(e);
                }
            }
            return out;
        }
    }

    static final Map<String, DimensionType> TYPES = new HashMap<>();

    /** The dimension type of a case's level, loaded once per dimension (`loadDimensionType` reads the datapacks). */
    static DimensionType dimensionType(String dim) {
        return TYPES.computeIfAbsent(dim, d -> VanillaBlockUpdateOracle.loadDimensionType(switch (d) {
            case "overworld" -> BuiltinDimensionTypes.OVERWORLD;
            case "nether" -> BuiltinDimensionTypes.NETHER;
            case "end" -> BuiltinDimensionTypes.END;
            default -> throw new IllegalArgumentException("dim " + d);
        }));
    }

    static String run(JsonObject c) throws Exception {
        return switch (c.get("mode").getAsString()) {
            case "cap" -> cap(c);
            case "pos" -> pos(c);
            case "global" -> global(c);
            case "structure" -> structure(c);
            case "dark" -> dark(c);
            default -> throw new IllegalArgumentException("mode " + c.get("mode"));
        };
    }

    static String cap(JsonObject c) throws Exception {
        Spawns map = VanillaBlockUpdateOracle.make(Spawns.class);
        map.players = new ArrayList<>();
        map.spectators = new HashSet<>();
        map.euclidean = ChunkMap.class.getDeclaredMethod("euclideanDistanceSquared", ChunkPos.class, Vec3.class);
        map.euclidean.setAccessible(true);
        Field idField = Entity.class.getDeclaredField("id");
        idField.setAccessible(true);
        Field position = Entity.class.getDeclaredField("position");
        position.setAccessible(true);
        for (JsonElement e : c.getAsJsonArray("players")) {
            JsonObject p = e.getAsJsonObject();
            ServerPlayer player = VanillaBlockUpdateOracle.make(ServerPlayer.class);
            idField.set(player, 1000 + map.players.size());
            position.set(player, new Vec3(p.get("x").getAsDouble(), 64.0, p.get("z").getAsDouble()));
            map.players.add(player);
            if (p.get("spectator").getAsBoolean()) {
                map.spectators.add(player);
            }
        }
        LocalMobCapCalculator calc = new LocalMobCapCalculator(map);
        StringBuilder out = new StringBuilder();
        for (JsonElement e : c.getAsJsonArray("ops")) {
            JsonArray op = e.getAsJsonArray();
            ChunkPos chunk = new ChunkPos(op.get(1).getAsInt(), op.get(2).getAsInt());
            MobCategory category = MobCategory.valueOf(op.get(3).getAsString().toUpperCase(Locale.ROOT));
            switch (op.get(0).getAsString()) {
                case "add" -> {
                    calc.addMob(chunk, category);
                    out.append("add\n");
                }
                case "can" -> out.append("can ").append(calc.canSpawn(category, chunk) ? 1 : 0).append('\n');
                default -> throw new IllegalArgumentException("op " + op);
            }
        }
        return out.toString().stripTrailing();
    }

    static String pos(JsonObject c) throws Exception {
        LegacyRandomSource rng = new LegacyRandomSource(c.get("seed").getAsLong());
        VanillaBlockUpdateOracle.World world = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.World.class);
        VanillaBlockUpdateOracle.set(Level.class, world, "random", rng);
        int cx = c.getAsJsonArray("chunk").get(0).getAsInt();
        int cz = c.getAsJsonArray("chunk").get(1).getAsInt();
        VanillaBlockUpdateOracle.Chunk chunk = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.Chunk.class);
        chunk.world = world;
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "heightmaps", new EnumMap<Heightmap.Types, Heightmap>(Heightmap.Types.class));
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "chunkPos", new ChunkPos(cx, cz));
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "levelHeightAccessor", net.minecraft.world.level.LevelHeightAccessor.create(-64, 384));
        // Prime the WORLD_SURFACE heightmap with the case's first-available Y per column (index x + z * 16,
        // `Heightmap.getIndex`, Heightmap). The stored value is `firstAvailable - minY`.
        Heightmap.Types kind = Heightmap.Types.WORLD_SURFACE;
        Heightmap heightmap = new Heightmap(chunk, kind);
        SimpleBitStorage bits = new SimpleBitStorage(Mth.ceillog2(chunk.getHeight() + 1), 256);
        JsonArray first = c.getAsJsonArray("first");
        for (int i = 0; i < 256; i++) {
            bits.set(i, first.get(i).getAsInt() - chunk.getMinY());
        }
        heightmap.setRawData(chunk, kind, bits.getRaw());
        Field heightmaps = ChunkAccess.class.getDeclaredField("heightmaps");
        heightmaps.setAccessible(true);
        @SuppressWarnings("unchecked")
        Map<Heightmap.Types, Heightmap> maps = (Map<Heightmap.Types, Heightmap>) heightmaps.get(chunk);
        maps.put(kind, heightmap);

        Method randomPos = NaturalSpawner.class.getDeclaredMethod("getRandomPosWithin", Level.class, LevelChunk.class);
        randomPos.setAccessible(true);
        StringBuilder out = new StringBuilder();
        for (int i = 0, n = c.get("draws").getAsInt(); i < n; i++) {
            BlockPos p = (BlockPos) randomPos.invoke(null, world, chunk);
            out.append("pos ").append(p.getX()).append(' ').append(p.getY()).append(' ').append(p.getZ()).append('\n');
        }
        out.append("rng ").append(rng.nextInt(1000000007));
        return out.toString();
    }

    /** `SpawnState.canSpawnForCategoryGlobal` (private, `NaturalSpawner`) over the case's counts. */
    static String global(JsonObject c) throws Exception {
        MobCategory category = MobCategory.valueOf(c.get("category").getAsString().toUpperCase(Locale.ROOT));
        it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap<MobCategory> counts = new it.unimi.dsi.fastutil.objects.Object2IntOpenHashMap<>();
        counts.put(category, c.get("count").getAsInt());
        java.lang.reflect.Constructor<?> ctor = NaturalSpawner.SpawnState.class.getDeclaredConstructors()[0];
        ctor.setAccessible(true);
        Object state = ctor.newInstance(c.get("spawnable").getAsInt(), counts, null, null);
        Method global = NaturalSpawner.SpawnState.class.getDeclaredMethod("canSpawnForCategoryGlobal", MobCategory.class);
        global.setAccessible(true);
        return "global " + ((boolean) global.invoke(state, category) ? 1 : 0);
    }

    static String dark(JsonObject c) throws Exception {
        LegacyRandomSource rng = new LegacyRandomSource(c.get("seed").getAsLong());
        VanillaBlockUpdateOracle.World world = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.World.class);
        world.skyLight = c.get("sky").getAsInt();
        world.blockLight = c.get("block").getAsInt();
        world.thundering = c.get("thunder").getAsBoolean();
        world.type = dimensionType(c.get("dim").getAsString());
        boolean dark = Monster.isDarkEnoughToSpawn(world, new BlockPos(0, 64, 0), rng);
        return "dark " + (dark ? 1 : 0) + " rng " + rng.nextInt(1000000007);
    }

    /**
     * `structure`: the structure half of the natural spawner, over the probe's own generated starts. Each start is
     * rebuilt as a vanilla `StructureStart` with its piece boxes and stored in the one chunk the headless level returns
     * for every status, with the chunk's references naming them. `NaturalSpawner.isInNetherFortressBounds` (public,
     * `NaturalSpawner`) and `ChunkGenerator.getMobsAt` then answer as vanilla does. The list is labelled by
     * identity: `fortress`, `empty`, the start's id when its override list is the answer, else `biome`.
     */
    static String structure(JsonObject c) throws Exception {
        if (VanillaBlockUpdateOracle.AIR == null) {
            VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        }
        LegacyRandomSource rng = new LegacyRandomSource(c.get("rng").getAsLong());
        VanillaBlockUpdateOracle.World world = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.World.class);
        world.registries = ParityData.access;
        world.type = dimensionType(c.get("dim").getAsString());
        world.cells = new HashMap<>();
        JsonArray p = c.getAsJsonArray("pos");
        BlockPos pos = new BlockPos(p.get(0).getAsInt(), p.get(1).getAsInt(), p.get(2).getAsInt());
        if (c.get("floor").getAsString().equals("nether_bricks")) {
            world.cells.put(pos.below(), Blocks.NETHER_BRICKS.defaultBlockState());
        }
        JsonArray at = c.getAsJsonArray("chunk");
        VanillaBlockUpdateOracle.Chunk chunk = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.Chunk.class);
        chunk.world = world;
        world.chunk = chunk;
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "chunkPos", new ChunkPos(at.get(0).getAsInt(), at.get(1).getAsInt()));
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "structureStarts", new HashMap<Structure, StructureStart>());
        VanillaBlockUpdateOracle.set(ChunkAccess.class, chunk, "structureReferences", new HashMap<Structure, LongSet>());

        var structures = ParityData.access.lookupOrThrow(Registries.STRUCTURE);
        TreeSet<String> ids = new TreeSet<>();
        Map<Structure, LongSet> refs = new HashMap<>();
        for (JsonElement e : c.getAsJsonArray("starts")) {
            JsonObject s = e.getAsJsonObject();
            String id = s.get("id").getAsString();
            Structure structure = structures.getValue(Identifier.parse(id));
            ids.add(id);
            List<StructurePiece> pieces = new ArrayList<>();
            for (JsonElement b : s.getAsJsonArray("pieces")) {
                JsonArray box = b.getAsJsonArray();
                BoundingBox bb = new BoundingBox(box.get(0).getAsInt(), box.get(1).getAsInt(), box.get(2).getAsInt(),
                    box.get(3).getAsInt(), box.get(4).getAsInt(), box.get(5).getAsInt());
                // Only the box is read: `structureHasPieceAt`, `getBoundingBox` and `getMobsAt` never run `postProcess`.
                pieces.add(new StructurePiece(null, 0, bb) {
                    @Override protected void addAdditionalSaveData(StructurePieceSerializationContext context, CompoundTag tag) { }
                    @Override public void postProcess(WorldGenLevel level, StructureManager manager, ChunkGenerator generator,
                            RandomSource random, BoundingBox chunkBB, ChunkPos chunkPos, BlockPos referencePos) { }
                });
            }
            JsonArray start = s.getAsJsonArray("start");
            ChunkPos startChunk = new ChunkPos(start.get(0).getAsInt(), start.get(1).getAsInt());
            chunk.setStartForStructure(structure, new StructureStart(structure, startChunk, 1, new PiecesContainer(pieces)));
            refs.computeIfAbsent(structure, k -> new LongOpenHashSet()).add(ChunkPos.pack(startChunk.x(), startChunk.z()));
        }
        chunk.setAllReferences(refs);
        StructureManager manager = VanillaBlockUpdateOracle.make(StructureManager.class);
        VanillaBlockUpdateOracle.set(StructureManager.class, manager, "level", world);

        MobCategory category = MobCategory.valueOf(c.get("category").getAsString().toUpperCase(Locale.ROOT));
        boolean fortress = NaturalSpawner.isInNetherFortressBounds(pos, world, category, manager);
        ChunkGenerator generator = VanillaBlockUpdateOracle.make(NoiseBasedChunkGenerator.class);
        WeightedList<MobSpawnSettings.SpawnerData> list = fortress
            ? NetherFortressStructure.FORTRESS_ENEMIES
            : generator.getMobsAt(world, manager, category, pos);
        String label = "biome";
        if (fortress) {
            label = "fortress";
        } else if (!list.isEmpty()) {
            for (String id : ids) {
                var over = structures.getValue(Identifier.parse(id)).spawnOverrides().get(category);
                if (over != null && over.spawns() == list) {
                    label = id;
                    break;
                }
            }
        }
        StringBuilder out = new StringBuilder();
        out.append("fortress ").append(fortress ? 1 : 0).append('\n');
        out.append("mobs ").append(label).append('\n');
        if (label.equals("biome")) {
            out.append("pick -\nrng -\n");
        } else {
            Optional<MobSpawnSettings.SpawnerData> pick = list.getRandom(rng);
            if (pick.isPresent()) {
                MobSpawnSettings.SpawnerData entry = pick.get();
                out.append("pick ").append(BuiltInRegistries.ENTITY_TYPE.getKey(entry.type())).append(' ')
                    .append(entry.count().minInclusive()).append(' ').append(entry.count().maxInclusive()).append('\n');
            } else {
                out.append("pick none\n");
            }
            out.append("rng ").append(rng.nextInt(1000000007)).append('\n');
        }
        for (String id : ids) {
            StructureStart start = chunk.getStartForStructure(structures.getValue(Identifier.parse(id)));
            out.append("piece ").append(id).append(' ').append(manager.structureHasPieceAt(pos, start) ? 1 : 0).append('\n');
        }
        return out.toString().stripTrailing();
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
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    root.printStackTrace();
                    out.println("error " + root);
                }
            }
        }
    }
}
