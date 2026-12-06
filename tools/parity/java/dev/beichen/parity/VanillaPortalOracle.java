// derived from horizon-rust/horizon mods/horizon/src/test/java/dev/horizonlab/parity/VanillaBlockUpdateOracle.java at ce5086e, MIT
// BeichenMC portal oracle: vanilla NetherPortalBlock.getPortalDestination, PortalForcer.findClosestPortalPosition
// and createPortal, PortalShape.findCollisionFreePosition, and NetherPortalBlock.getPortalTransitionTime over the
// headless levels of VanillaBlockUpdateOracle (one overworld, one nether, a POI store on a temporary folder).
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.registries.Registries;
import net.minecraft.util.datafix.DataFixers;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.Relative;
import net.minecraft.world.entity.ai.village.poi.PoiManager;
import net.minecraft.world.entity.ai.village.poi.PoiTypes;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.NetherPortalBlock;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.level.chunk.storage.ChunkIOErrorReporter;
import net.minecraft.world.level.chunk.storage.RegionStorageInfo;
import net.minecraft.world.level.portal.PortalForcer;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.world.level.portal.TeleportTransition;
import net.minecraft.util.BlockUtil;
import net.minecraft.world.phys.Vec3;

/**
 * Drives vanilla's portal code over the headless levels of {@link VanillaBlockUpdateOracle}. One case per line:
 * `find` (PortalForcer.findClosestPortalPosition on a level), `create` (PortalForcer.createPortal from an
 * approximate exit), `dest` (NetherPortalBlock.getPortalDestination for an entity standing at a portal block),
 * `wait` (NetherPortalBlock.getPortalTransitionTime for a player). Each prints one result block, the same shape the
 * Rust probe `parity-probe portal` prints, so the two outputs diff byte for byte.
 */
public final class VanillaPortalOracle {
    /** The entity types the cases may stand in a portal (dimensions: `Entity.getDimensions`, same table as the generator). */
    static EntityType<?> entityType(String name) {
        return switch (name) {
            case "minecraft:zombie" -> net.minecraft.world.entity.EntityTypes.ZOMBIE;
            case "minecraft:pig" -> net.minecraft.world.entity.EntityTypes.PIG;
            case "minecraft:item" -> net.minecraft.world.entity.EntityTypes.ITEM;
            case "minecraft:cow" -> net.minecraft.world.entity.EntityTypes.COW;
            default -> throw new IllegalArgumentException("entity " + name);
        };
    }

    static final String OVERWORLD = "minecraft:overworld";
    static final String NETHER = "minecraft:the_nether";

    static String hex(double d) {
        return String.format("%016x", Double.doubleToRawLongBits(d));
    }

    static String hex(float f) {
        return String.format("%08x", Float.floatToRawIntBits(f));
    }

    static String pos(BlockPos p) {
        return p.getX() + "," + p.getY() + "," + p.getZ();
    }

    static BlockPos readPos(JsonArray a) {
        return new BlockPos(a.get(0).getAsInt(), a.get(1).getAsInt(), a.get(2).getAsInt());
    }

    /** One level of the case: its cells (`[x, y, z, state id]`) and border (`[centerX, centerZ, size]`, unbounded if absent). */
    static VanillaBlockUpdateOracle.World level(JsonObject f, String key, String dimension, Path poiDir) throws Exception {
        JsonObject spec = f.getAsJsonObject(key);
        JsonObject json = new JsonObject();
        json.addProperty("seed", f.get("seed").getAsLong());
        json.addProperty("time", 0);
        json.add("cells", spec.getAsJsonArray("cells"));
        json.add("light", JsonParser.parseString("[15,0]"));
        if (dimension.equals(NETHER)) json.addProperty("dimension", NETHER);
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(json);
        if (dimension.equals(OVERWORLD)) {
            w.type = VanillaBlockUpdateOracle.OVERWORLD_TYPE;
            w.dimensionKey = Level.OVERWORLD;
        }
        WorldBorder border = new WorldBorder();
        if (spec.has("border")) {
            var b = spec.getAsJsonArray("border");
            border.setCenter(b.get(0).getAsDouble(), b.get(1).getAsDouble());
            border.setSize(b.get(2).getAsDouble());
        }
        w.border = border;
        // The data registries: game-rule lookups (`GameRules.get`) need them, not the built-in registry of registries.
        w.registries = ParityData.access;
        w.poi = pois(w, spec, poiDir);
        return w;
    }

    /**
     * The POI store of one level: a record for every portal block of the cells (vanilla's
     * `PoiTypes.NETHER_PORTAL` records, one per portal block) plus the case's explicit records, which may sit on
     * air (an orphan record is filtered by the block check of findClosestPortalPosition).
     */
    static PoiManager pois(VanillaBlockUpdateOracle.World w, JsonObject spec, Path dir) throws Exception {
        PoiManager manager = new PoiManager(
            new RegionStorageInfo("portal", w.dimension(), "poi"),
            dir,
            DataFixers.getDataFixer(),
            true,
            w.registryAccess(),
            new ChunkIOErrorReporter() {
                @Override public void reportChunkLoadFailure(Throwable t, RegionStorageInfo i, net.minecraft.world.level.ChunkPos p) { throw new IllegalStateException(t); }
                @Override public void reportChunkSaveFailure(Throwable t, RegionStorageInfo i, net.minecraft.world.level.ChunkPos p) { throw new IllegalStateException(t); }
            },
            w);
        var portal = BuiltInRegistries.POINT_OF_INTEREST_TYPE.getOrThrow(PoiTypes.NETHER_PORTAL);
        for (var entry : new TreeMap<BlockPos, BlockState>(sorted(w.cells)).entrySet()) {
            if (entry.getValue().is(Blocks.NETHER_PORTAL)) manager.add(entry.getKey(), portal);
        }
        if (spec.has("pois")) {
            for (var p : spec.getAsJsonArray("pois")) manager.add(readPos(p.getAsJsonArray()), portal);
        }
        return manager;
    }

    static Map<BlockPos, BlockState> sorted(Map<BlockPos, BlockState> cells) {
        Map<BlockPos, BlockState> out = new LinkedHashMap<>();
        List<BlockPos> keys = new ArrayList<>(cells.keySet());
        keys.sort(Comparator.<BlockPos>comparingInt(q -> q.getX()).thenComparingInt(q -> q.getY()).thenComparingInt(q -> q.getZ()));
        for (BlockPos k : keys) out.put(k, cells.get(k));
        return out;
    }

    static void changes(VanillaBlockUpdateOracle.World w, Map<BlockPos, BlockState> before, StringBuilder out) {
        out.append("level ").append(w.dimension().identifier()).append('\n');
        for (String line : VanillaBlockUpdateOracle.summary(w, before)) out.append(line).append('\n');
    }

    static long relativeMask(Set<Relative> relatives) {
        long mask = 0;
        for (Relative r : relatives) mask |= 1L << r.ordinal();
        return mask;
    }

    static void run(JsonObject f, StringBuilder out) throws Exception {
        String mode = f.get("mode").getAsString();
        Path dir = Files.createTempDirectory("portal-poi");
        try {
            VanillaBlockUpdateOracle.World over = level(f, "overworld", OVERWORLD, dir.resolve("overworld"));
            VanillaBlockUpdateOracle.World nether = level(f, "nether", NETHER, dir.resolve("nether"));
            VanillaBlockUpdateOracle.Server server = over.server;
            server.levels = new HashMap<>();
            server.levels.put(Level.OVERWORLD, over);
            server.levels.put(Level.NETHER, nether);
            nether.server = server;
            switch (mode) {
                case "find", "create" -> {
                    VanillaBlockUpdateOracle.World to = f.get("level").getAsString().equals(NETHER) ? nether : over;
                    BlockPos approx = readPos(f.getAsJsonArray("approx"));
                    boolean toNether = to == nether;
                    if (mode.equals("find")) {
                        Optional<BlockPos> found = new PortalForcer(to).findClosestPortalPosition(approx, toNether, to.getWorldBorder());
                        out.append("found ").append(found.map(VanillaPortalOracle::pos).orElse("none")).append('\n');
                    } else {
                        Map<BlockPos, BlockState> before = new HashMap<>(to.cells);
                        Direction.Axis axis = f.get("axis").getAsString().equals("z") ? Direction.Axis.Z : Direction.Axis.X;
                        Optional<BlockUtil.FoundRectangle> rect = new PortalForcer(to).createPortal(approx, axis);
                        out.append("created ").append(rect.map(r -> pos(r.minCorner) + " " + r.axis1Size + " " + r.axis2Size).orElse("none")).append('\n');
                        changes(to, before, out);
                    }
                }
                case "dest" -> {
                    VanillaBlockUpdateOracle.World from = f.get("from").getAsString().equals(NETHER) ? nether : over;
                    VanillaBlockUpdateOracle.World to = from == nether ? over : nether;
                    Entity entity = entityType(f.get("entity").getAsString()).create(from, EntitySpawnReason.LOAD);
                    if (entity == null) throw new IllegalStateException("entity " + f.get("entity"));
                    var p = f.getAsJsonArray("at");
                    entity.setPos(p.get(0).getAsDouble(), p.get(1).getAsDouble(), p.get(2).getAsDouble());
                    // `getPortalDestination`'s approximate exit and exit search, before anything is created.
                    double scale = net.minecraft.world.level.dimension.DimensionType.getTeleportationScale(from.dimensionType(), to.dimensionType());
                    BlockPos approx = to.getWorldBorder().clampToBounds(entity.getX() * scale, entity.getY(), entity.getZ() * scale);
                    Optional<BlockPos> near = new PortalForcer(to).findClosestPortalPosition(approx, to == nether, to.getWorldBorder());
                    out.append("near ").append(pos(approx)).append(' ').append(near.map(VanillaPortalOracle::pos).orElse("none")).append('\n');
                    // The traveller's offset inside its source portal area (`getDimensionTransitionFromExit`).
                    BlockState entryState = from.getBlockState(readPos(f.getAsJsonArray("entry")));
                    if (entryState.hasProperty(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_AXIS)) {
                        Direction.Axis ax = entryState.getValue(net.minecraft.world.level.block.state.properties.BlockStateProperties.HORIZONTAL_AXIS);
                        BlockUtil.FoundRectangle area = BlockUtil.getLargestRectangleAround(readPos(f.getAsJsonArray("entry")), ax, 21, Direction.Axis.Y, 21, q -> from.getBlockState(q) == entryState);
                        Vec3 rel = entity.getRelativePortalPosition(ax, area);
                        out.append("entity ").append(hex(entity.position().x)).append(' ').append(hex(entity.position().z)).append(' ').append(hex(entity.getDimensions(entity.getPose()).width())).append('\n');
                        out.append("rel ").append(ax).append(' ').append(pos(area.minCorner)).append(' ').append(area.axis1Size).append(' ').append(area.axis2Size)
                            .append(' ').append(hex(rel.x)).append(' ').append(hex(rel.y)).append(' ').append(hex(rel.z)).append('\n');
                    } else {
                        out.append("rel none\n");
                    }
                    Map<BlockPos, BlockState> before = new HashMap<>(to.cells);
                    TeleportTransition t = ((NetherPortalBlock) Blocks.NETHER_PORTAL).getPortalDestination(from, entity, readPos(f.getAsJsonArray("entry")));
                    if (t == null) {
                        out.append("dest none\n");
                    } else {
                        Vec3 at = t.position();
                        out.append("dest ").append(t.newLevel().dimension().identifier()).append(' ')
                            .append(hex(at.x)).append(' ').append(hex(at.y)).append(' ').append(hex(at.z)).append(' ')
                            .append(hex(t.yRot())).append(' ').append(hex(t.xRot())).append(' ')
                            .append(relativeMask(t.relatives())).append('\n');
                    }
                    changes(to, before, out);
                }
                case "wait" -> {
                    VanillaBlockUpdateOracle.World from = f.get("from").getAsString().equals(NETHER) ? nether : over;
                    Player player = VanillaBlockUpdateOracle.make(net.minecraft.server.level.ServerPlayer.class);
                    Abilities abilities = new Abilities();
                    abilities.invulnerable = f.get("invulnerable").getAsBoolean();
                    VanillaBlockUpdateOracle.set(Player.class, player, "abilities", abilities);
                    out.append("wait ").append(((NetherPortalBlock) Blocks.NETHER_PORTAL).getPortalTransitionTime(from, player)).append('\n');
                }
                default -> throw new IllegalArgumentException("mode " + mode);
            }
        } finally {
            try (var walk = Files.walk(dir)) {
                walk.sorted(Comparator.reverseOrder()).forEach(q -> q.toFile().delete());
            }
        }
    }

    public static void main(String[] args) throws Exception {
        VanillaBlockUpdateOracle.init(Path.of(args[0]));
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                var f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    run(f, result);
                } catch (Throwable e) {
                    Throwable c = e;
                    while (c.getCause() != null) c = c.getCause();
                    StackTraceElement[] st = c.getStackTrace();
                    result.append("error ").append(c.getClass().getSimpleName()).append(' ').append(st.length > 0 ? st[0].toString() : "").append('\n');
                }
                out.print(result);
            }
        }
    }
}
