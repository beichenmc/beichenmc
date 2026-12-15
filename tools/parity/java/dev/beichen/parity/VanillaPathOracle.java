package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.util.EnumMap;
import java.util.Set;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerChunkCache;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.util.Mth;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityDimensions;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.AttributeSupplier;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.animal.allay.Allay;
import net.minecraft.world.entity.animal.bee.Bee;
import net.minecraft.world.entity.animal.dolphin.Dolphin;
import net.minecraft.world.entity.animal.fish.AbstractFish;
import net.minecraft.world.entity.animal.parrot.Parrot;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.monster.Guardian;
import net.minecraft.world.entity.monster.skeleton.Skeleton;
import net.minecraft.world.entity.monster.spider.Spider;
import net.minecraft.world.entity.monster.zombie.Drowned;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.npc.villager.Villager;
import net.minecraft.world.level.PathNavigationRegion;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.chunk.LevelChunk;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.pathfinder.AmphibiousNodeEvaluator;
import net.minecraft.world.level.pathfinder.FlyNodeEvaluator;
import net.minecraft.world.level.pathfinder.Node;
import net.minecraft.world.level.pathfinder.NodeEvaluator;
import net.minecraft.world.level.pathfinder.PathFinder;
import net.minecraft.world.level.pathfinder.PathType;
import net.minecraft.world.level.pathfinder.PathfindingContext;
import net.minecraft.world.level.pathfinder.SwimNodeEvaluator;
import net.minecraft.world.level.pathfinder.WalkNodeEvaluator;
import net.minecraft.world.phys.Vec3;

/**
 * Vanilla pathfinding for the parity harness {@code tools/parity/test_path_parity.py}: a real {@link PathFinder}
 * search of {@code findPath(level, mob, {target}, maxPathLength, reach, multiplier)} over a headless level, plus the
 * path types of a box of cells around the mob.
 *
 * <p>The mob is a {@link ProbeMob} (a zombie allocated without its constructor) whose attribute map is the kind's own
 * {@code createAttributes()}, whose dimensions are the kind's entity type, and whose ground, water, lava and passenger
 * flags are the case's. The evaluator is the kind's: {@link WalkNodeEvaluator} for zombie, skeleton, spider and creeper
 * (their navigations build exactly that evaluator), with the villager's door and float flags
 * ({@code Villager}) and {@link AmphibiousNodeEvaluator} for drowned ({@code AmphibiousPathNavigation}),
 * {@link SwimNodeEvaluator} for guardian, dolphin (breaching) and cod ({@code WaterBoundPathNavigation}), and
 * {@link FlyNodeEvaluator} for bee, allay and parrot ({@code FlyingPathNavigation}; allay and parrot float).
 *
 * <p>Output per case: {@code mob step= follow= fall= bbw= bbh=} (the attributes and dimensions the search used), then
 * {@code path null} or {@code path reached= target= dist= nodes=} and one {@code node x,y,z type= cost=} line per path
 * node, then one {@code cell x,y,z static= type= mob=} line per cell of the box: {@code WalkNodeEvaluator.getPathTypeStatic},
 * the evaluator's {@code getPathType} and the mob's {@code getPathTypeOfMob}. Floats as their IEEE bits.
 */
public final class VanillaPathOracle {
    /** A zombie whose flags and position the case sets; every method the search reads is overridden to the flag. */
    static final class ProbeMob extends Zombie {
        boolean probeGround, probeWater, probeLava, probePassenger;

        ProbeMob() {
            super(null, null);
        }

        @Override
        public boolean onGround() {
            return probeGround;
        }

        @Override
        public boolean isInWater() {
            return probeWater;
        }

        @Override
        public boolean isInLava() {
            return probeLava;
        }

        @Override
        public boolean isInLiquid() {
            return probeWater || probeLava;
        }

        @Override
        public boolean isInFloatableFluid() {
            return probeWater;
        }

        @Override
        public boolean canStandOnFluid(FluidState fluid) {
            return false;
        }

        @Override
        public boolean isPassenger() {
            return probePassenger;
        }

        @Override
        public float maxUpStep() {
            return (float) getAttributeValue(Attributes.STEP_HEIGHT);
        }

        /** The shared entity flags (on fire, sprinting, glowing, ...) read entity data the probe mob does not have; no path reads them. */
        @Override
        protected boolean getSharedFlag(final int flag) {
            return false;
        }

        /** No equipment: the probe mob carries nothing, so every slot reads empty. */
        @Override
        public net.minecraft.world.item.ItemStack getItemBySlot(final net.minecraft.world.entity.EquipmentSlot slot) {
            return net.minecraft.world.item.ItemStack.EMPTY;
        }
    }

    /** The chunk source the path region reads: every chunk is the level's one chunk. */
    static final class PathChunks extends ServerChunkCache {
        LevelChunk chunk;

        PathChunks() {
            super(null, null, null, null, null, null, 0, 0, false, null);
        }

        @Override
        public LevelChunk getChunkNow(final int x, final int z) {
            return chunk;
        }
    }

    static String hex32(float value) {
        return String.format("%08x", Float.floatToRawIntBits(value));
    }

    static String hex64(double value) {
        return String.format("%016x", Double.doubleToRawLongBits(value));
    }

    static boolean flag(JsonObject c, String key) {
        return c.get(key).getAsBoolean();
    }

    static EntityType<?> typeOf(String kind) {
        return switch (kind) {
            case "zombie", "zombie_door" -> EntityTypes.ZOMBIE;
            case "skeleton" -> EntityTypes.SKELETON;
            case "spider" -> EntityTypes.SPIDER;
            case "creeper" -> EntityTypes.CREEPER;
            case "villager" -> EntityTypes.VILLAGER;
            case "drowned" -> EntityTypes.DROWNED;
            case "guardian" -> EntityTypes.GUARDIAN;
            case "dolphin" -> EntityTypes.DOLPHIN;
            case "cod" -> EntityTypes.COD;
            case "bee" -> EntityTypes.BEE;
            case "allay" -> EntityTypes.ALLAY;
            case "parrot" -> EntityTypes.PARROT;
            default -> throw new IllegalArgumentException("kind " + kind);
        };
    }

    /** The kind's own {@code createAttributes()}: step height, follow range and the rest. */
    static AttributeSupplier attributes(String kind) {
        return switch (kind) {
            case "zombie", "zombie_door" -> Zombie.createAttributes().build();
            case "skeleton" -> Skeleton.createAttributes().build();
            case "spider" -> Spider.createAttributes().build();
            case "creeper" -> Creeper.createAttributes().build();
            case "villager" -> Villager.createAttributes().build();
            case "drowned" -> Drowned.createAttributes().build();
            case "guardian" -> Guardian.createAttributes().build();
            case "dolphin" -> Dolphin.createAttributes().build();
            case "cod" -> AbstractFish.createAttributes().build();
            case "bee" -> Bee.createAttributes().build();
            case "allay" -> Allay.createAttributes().build();
            case "parrot" -> Parrot.createAttributes().build();
            default -> throw new IllegalArgumentException("kind " + kind);
        };
    }

    /** The evaluator the kind's navigation installs, with the flags its navigation or mob sets. */
    static NodeEvaluator evaluator(String kind) {
        if (kind.equals("drowned")) {
            return new AmphibiousNodeEvaluator(false);
        }
        if (kind.equals("guardian") || kind.equals("cod")) {
            return new SwimNodeEvaluator(false);
        }
        if (kind.equals("dolphin")) {
            return new SwimNodeEvaluator(true);
        }
        if (kind.equals("bee") || kind.equals("allay") || kind.equals("parrot")) {
            FlyNodeEvaluator fly = new FlyNodeEvaluator();
            fly.setCanFloat(kind.equals("allay") || kind.equals("parrot"));
            return fly;
        }
        WalkNodeEvaluator walk = new WalkNodeEvaluator();
        if (kind.equals("villager")) {
            walk.setCanOpenDoors(true);
            walk.setCanFloat(true);
        }
        if (kind.equals("zombie_door")) {
            walk.setCanOpenDoors(true);
        }
        return walk;
    }

    /** The malus overrides the kind's constructor sets with {@code setPathfindingMalus}; the mob's map starts with these. */
    static void constructorMalus(String kind, EnumMap<PathType, Float> malus) {
        switch (kind) {
            case "guardian" -> malus.put(PathType.WATER, 0.0F);
            // 26.4 removed PathType.COCOA (javap: enum has no COCOA), and the
            // bee/parrot constructors no longer set a cocoa malus.
            case "bee" -> {
                malus.put(PathType.FIRE, -1.0F);
                malus.put(PathType.WATER, -1.0F);
                malus.put(PathType.WATER_BORDER, 16.0F);
                malus.put(PathType.FENCE, -1.0F);
            }
            case "parrot" -> {
                malus.put(PathType.FIRE_IN_NEIGHBOR, -1.0F);
                malus.put(PathType.FIRE, -1.0F);
            }
            default -> {
            }
        }
    }

    static ProbeMob mob(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        String kind = c.get("kind").getAsString();
        EntityType<?> type = typeOf(kind);
        JsonArray s = c.getAsJsonArray("start");
        Vec3 pos = new Vec3(s.get(0).getAsDouble(), s.get(1).getAsDouble(), s.get(2).getAsDouble());
        ProbeMob m = VanillaEnchantOracle.make(ProbeMob.class);
        EntityDimensions dims = type.getDimensions();
        VanillaBlockUpdateOracle.set(Entity.class, m, "type", type);
        VanillaBlockUpdateOracle.set(Entity.class, m, "level", level);
        VanillaBlockUpdateOracle.set(Entity.class, m, "position", pos);
        VanillaBlockUpdateOracle.set(Entity.class, m, "dimensions", dims);
        VanillaBlockUpdateOracle.set(Entity.class, m, "blockPosition", BlockPos.containing(pos));
        VanillaBlockUpdateOracle.set(Entity.class, m, "chunkPosition", net.minecraft.world.level.ChunkPos.containing(BlockPos.containing(pos)));
        VanillaBlockUpdateOracle.set(Entity.class, m, "bb", dims.makeBoundingBox(pos));
        VanillaBlockUpdateOracle.set(LivingEntity.class, m, "attributes", new AttributeMap(attributes(kind)));
        EnumMap<PathType, Float> malus = new EnumMap<>(PathType.class);
        constructorMalus(kind, malus);
        VanillaBlockUpdateOracle.set(Mob.class, m, "pathfindingMalus", malus);
        VanillaBlockUpdateOracle.set(Entity.class, m, "random", RandomSource.create(c.get("mobSeed").getAsLong()));
        m.probeGround = flag(c, "onGround");
        m.probeWater = flag(c, "inWater");
        m.probeLava = flag(c, "inLava");
        m.probePassenger = flag(c, "passenger");
        return m;
    }

    static String run(JsonObject c) throws Exception {
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(c);
        PathChunks chunks = VanillaEnchantOracle.make(PathChunks.class);
        chunks.chunk = level.chunk;
        VanillaBlockUpdateOracle.set(ServerLevel.class, level, "chunkSource", chunks);
        String kind = c.get("kind").getAsString();
        StringBuilder out = new StringBuilder();

        ProbeMob described = mob(level, c);
        out.append("mob step=").append(hex32(described.maxUpStep()))
            .append(" follow=").append(hex64(described.getAttributeValue(Attributes.FOLLOW_RANGE)))
            .append(" fall=").append(described.getMaxFallDistance())
            .append(" bbw=").append(hex32(described.getBbWidth()))
            .append(" bbh=").append(hex32(described.getBbHeight())).append('\n');

        // `PathNavigation.createPath` (`PathNavigation`): the region is the mob's block position ± (maxPathLength
        // + 8), the finder keeps `floor(followRange * 16)` visited nodes (`PathNavigation`), and maxPathLength is
        // `max(followRange, requiredPathLength = 16)` (`PathNavigation`).
        ProbeMob searching = mob(level, c);
        BlockPos from = searching.blockPosition();
        int maxVisited = Mth.floor(searching.getAttributeBaseValue(Attributes.FOLLOW_RANGE) * 16.0);
        float maxLength = Math.max((float) searching.getAttributeValue(Attributes.FOLLOW_RANGE), 16.0F);
        int radius = (int) (maxLength + 8);
        PathNavigationRegion region = new PathNavigationRegion(level, from.offset(-radius, -radius, -radius), from.offset(radius, radius, radius));
        JsonArray t = c.getAsJsonArray("target");
        BlockPos target = new BlockPos(t.get(0).getAsInt(), t.get(1).getAsInt(), t.get(2).getAsInt());
        net.minecraft.world.level.pathfinder.Path path = new PathFinder(evaluator(kind), maxVisited)
            .findPath(region, searching, Set.of(target), maxLength, c.get("reach").getAsInt(), c.get("multiplier").getAsFloat());
        if (path == null) {
            out.append("path null\n");
        } else {
            out.append("path reached=").append(path.canReach() ? 1 : 0)
                .append(" target=").append(path.getTarget().getX()).append(',').append(path.getTarget().getY()).append(',').append(path.getTarget().getZ())
                .append(" dist=").append(hex32(path.getDistToTarget()))
                .append(" nodes=").append(path.getNodeCount()).append('\n');
            for (int i = 0; i < path.getNodeCount(); i++) {
                Node n = path.getNode(i);
                out.append("node ").append(n.x).append(',').append(n.y).append(',').append(n.z)
                    .append(" type=").append(n.type.ordinal()).append(" cost=").append(hex32(n.costMalus)).append('\n');
            }
        }

        // The per-cell path types, read by an evaluator prepared on its own copy of the mob (`prepare` sets the widths).
        NodeEvaluator cells = evaluator(kind);
        ProbeMob cellMob = mob(level, c);
        cells.prepare(region, cellMob);
        PathfindingContext ctx = new PathfindingContext(region, cellMob);
        for (int x = from.getX() - 3; x <= from.getX() + 3; x++) {
            for (int y = from.getY() - 2; y <= from.getY() + 3; y++) {
                for (int z = from.getZ() - 3; z <= from.getZ() + 3; z++) {
                    out.append("cell ").append(x).append(',').append(y).append(',').append(z)
                        .append(" static=").append(WalkNodeEvaluator.getPathTypeStatic(ctx, new BlockPos.MutableBlockPos(x, y, z)).ordinal())
                        .append(" type=").append(cells.getPathType(ctx, x, y, z).ordinal())
                        .append(" mob=").append(cells.getPathTypeOfMob(ctx, x, y, z, cellMob).ordinal()).append('\n');
                }
            }
        }
        cells.done();
        return out.substring(0, out.length() - 1);
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        java.nio.file.Path resources = java.nio.file.Path.of(args[0]);
        dev.beichen.parity.ParityData.init();
        dev.beichen.parity.ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        dev.beichen.parity.ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        Object unsafe = field.get(null);
        java.lang.reflect.Method allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaEnchantOracle.unsafe = unsafe;
        VanillaEnchantOracle.allocate = allocate;
        VanillaBlockUpdateOracle.unsafe = unsafe;
        VanillaBlockUpdateOracle.allocate = allocate;
        try (var out = new PrintWriter(Files.newBufferedWriter(java.nio.file.Path.of(args[2])));
             var lines = Files.lines(java.nio.file.Path.of(args[1]))) {
            int index = 0;
            for (String line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c));
                } catch (Throwable e) {
                    Throwable root = e;
                    while (root.getCause() != null) root = root.getCause();
                    StackTraceElement[] st = root.getStackTrace();
                    out.println("error " + root.getClass().getSimpleName() + " " + (st.length > 0 ? st[0] : ""));
                }
            }
        }
    }
}
