// Item differential oracle: vanilla ItemEntity physics and tryToMerge on the headless VanillaBlockUpdateOracle level.
// Runs vanilla's own ItemEntity.tick (ItemEntity) on the headless ServerLevel of VanillaBlockUpdateOracle
// (same cells, same seed, same flat floor the driver writes), and vanilla's private tryToMerge (ItemEntity)
// through reflection. Doubles are printed as IEEE bits so the probe diffs them exactly, modulo the driver's tolerance on
// positions (vanilla keeps the feet, the server keeps the box centre: the two round differently).
//
// Ops (one JSON case per line, with `cells` and `seed` as VanillaBlockUpdateOracle.build reads them):
// <ul>
// <li>{@code tick}: {@code id}, {@code tick0} (tickCount before the first tick), {@code pos} (feet), {@code vel},
//     {@code on_ground}, {@code ticks}. One line per tick: {@code tick <i> <x> <y> <z> <vx> <vy> <vz> <onGround>}.</li>
// <li>{@code merge}: {@code a} and {@code b}, each {@code item} (stone|egg), {@code count}, {@code pickup}, {@code age},
//     {@code target} (0 none, 1 a shared owner). Output: {@code merge <a.count> <b.count> <a.pickup> <b.pickup> <a.age>
//     <b.age> <a.removed> <b.removed>}.</li>
// </ul>
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.google.gson.JsonElement;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.UUID;
import java.util.ArrayList;
import java.util.List;
import java.util.stream.Stream;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageSources;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.phys.Vec3;

public final class VanillaItemOracle {
    static String hex(double value) {
        return String.format("%016x", Double.doubleToRawLongBits(value));
    }

    static int intField(Object target, String name) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.getInt(target);
            } catch (NoSuchFieldException e) {
                // Walk to the declaring superclass.
            }
        }
        throw new NoSuchFieldException(name);
    }

    static ItemEntity item(VanillaBlockUpdateOracle.World w, JsonObject j) throws Exception {
        ItemEntity e = new ItemEntity(EntityTypes.ITEM, w);
        Item item = switch (j.get("item").getAsString()) {
            case "egg" -> Items.EGG;
            case "netherite" -> Items.NETHERITE_INGOT;
            case "nether_star" -> Items.NETHER_STAR;
            default -> Items.STONE;
        };
        e.setItem(new ItemStack(item, j.get("count").getAsInt()));
        VanillaBlockUpdateOracle.set(ItemEntity.class, e, "pickupDelay", j.get("pickup").getAsInt());
        VanillaBlockUpdateOracle.set(ItemEntity.class, e, "age", j.get("age").getAsInt());
        e.setTarget(j.get("target").getAsInt() == 0 ? null : new UUID(7L, 7L));
        return e;
    }

    /** A debug-subscriber set with no subscribers: `Entity.checkInsideBlocks` reads it on the stub server. */
    static final class NoDebugSubscribers extends net.minecraft.util.debug.ServerDebugSubscribers {
        NoDebugSubscribers() {
            super(null);
        }

        @Override
        public boolean hasAnySubscriberFor(net.minecraft.util.debug.DebugSubscription<?> subscription) {
            return false;
        }
    }
    /** The block oracle's headless level, whose chunk stub also answers the height queries entities make. */
    static VanillaBlockUpdateOracle.World world(JsonObject f) throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(f);
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.ChunkAccess.class, w.chunk, "levelHeightAccessor", w);
        // The fluid scan (`EntityFluidInteraction.hasFluidAndLoaded`, EntityFluidInteraction) reads only the
        // sections' fluid counts; the per-block fluid states come from the cells (water and lava, source or flowing).
        VanillaProjectileOracle.setSections(w);
        VanillaBlockUpdateOracle.set(net.minecraft.server.MinecraftServer.class, w.server, "debugSubscribers",
            VanillaBlockUpdateOracle.make(NoDebugSubscribers.class));
        return w;
    }

    static void merge(JsonObject f, StringBuilder out) throws Exception {
        VanillaBlockUpdateOracle.World w = world(f);
        ItemEntity a = item(w, f.getAsJsonObject("a"));
        ItemEntity b = item(w, f.getAsJsonObject("b"));
        Method tryToMerge = ItemEntity.class.getDeclaredMethod("tryToMerge", ItemEntity.class);
        tryToMerge.setAccessible(true);
        tryToMerge.invoke(a, b);
        out.append("merge ")
            .append(a.getItem().getCount()).append(' ').append(b.getItem().getCount()).append(' ')
            .append(intField(a, "pickupDelay")).append(' ').append(intField(b, "pickupDelay")).append(' ')
            .append(a.getAge()).append(' ').append(b.getAge()).append(' ')
            .append(a.isRemoved() ? 1 : 0).append(' ').append(b.isRemoved() ? 1 : 0).append('\n');
    }

    static void tick(JsonObject f, StringBuilder out) throws Exception {
        VanillaBlockUpdateOracle.World w = world(f);
        ItemEntity e = new ItemEntity(EntityTypes.ITEM, w);
        VanillaBlockUpdateOracle.set(Entity.class, e, "id", f.get("id").getAsInt());
        VanillaBlockUpdateOracle.set(Entity.class, e, "tickCount", f.get("tick0").getAsInt());
        e.setItem(new ItemStack("netherite".equals(f.has("item") ? f.get("item").getAsString() : "") ? Items.NETHERITE_INGOT : Items.STONE));
        double[] p = doubles(f.getAsJsonArray("pos"));
        double[] v = doubles(f.getAsJsonArray("vel"));
        e.setPos(p[0], p[1], p[2]);
        e.setDeltaMovement(v[0], v[1], v[2]);
        e.setOnGround(f.get("on_ground").getAsBoolean());
        VanillaBlockUpdateOracle.set(ItemEntity.class, e, "age", f.get("age").getAsInt());
        VanillaBlockUpdateOracle.set(ItemEntity.class, e, "pickupDelay", f.get("pickup").getAsInt());
        int ticks = f.get("ticks").getAsInt();
        for (int i = 0; i < ticks; i++) {
            e.commonTick();
            e.tick();
            Vec3 d = e.getDeltaMovement();
            out.append("tick ").append(i).append(' ')
                .append(hex(e.getX())).append(' ').append(hex(e.getY())).append(' ').append(hex(e.getZ())).append(' ')
                .append(hex(d.x)).append(' ').append(hex(d.y)).append(' ').append(hex(d.z)).append(' ')
                .append(e.onGround() ? 1 : 0).append(' ')
                .append(e.getAge()).append(' ').append(e.isRemoved() ? 1 : 0).append('\n');
            if (e.isRemoved()) {
                break;
            }
        }
    }

    static double[] doubles(com.google.gson.JsonArray a) {
        double[] out = new double[a.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = a.get(i).getAsDouble();
        }
        return out;
    }

    /** An item at its feet position in the level's entity list (`ServerLevel.addFreshEntity`). */
    static ItemEntity placed(VanillaBlockUpdateOracle.World w, JsonObject j) throws Exception {
        ItemEntity e = item(w, j);
        double[] p = doubles(j.getAsJsonArray("pos"));
        e.setPos(p[0], p[1], p[2]);
        w.addFreshEntity(e);
        return e;
    }

    /**
     * The merge gate of {@code ItemEntity.tick} (ItemEntity), then {@code mergeWithNeighbours} (:213-225),
     * on a level whose entity list is the subject followed by its neighbours in insertion order. {@code moved} is the
     * cell change the tick's move made; the driver supplies it (the move itself is not run here).
     */
    static void scan(JsonObject f, StringBuilder out) throws Exception {
        VanillaBlockUpdateOracle.World w = world(f);
        List<Entity> entities = new ArrayList<>();
        VanillaBlockUpdateOracle.set(VanillaBlockUpdateOracle.World.class, w, "entities", entities);
        ItemEntity subject = placed(w, f.getAsJsonObject("subject"));
        VanillaBlockUpdateOracle.set(Entity.class, subject, "tickCount", f.get("tick").getAsInt());
        for (JsonElement other : f.getAsJsonArray("others")) {
            placed(w, other.getAsJsonObject());
        }
        Method isMergable = ItemEntity.class.getDeclaredMethod("isMergable");
        isMergable.setAccessible(true);
        Method mergeWithNeighbours = ItemEntity.class.getDeclaredMethod("mergeWithNeighbours");
        mergeWithNeighbours.setAccessible(true);
        int rate = f.get("moved").getAsBoolean() ? 2 : 40;
        boolean gate = (Boolean) isMergable.invoke(subject) && intField(subject, "tickCount") % rate == 0;
        if (gate) {
            mergeWithNeighbours.invoke(subject);
        }
        out.append("scan ").append(gate ? 1 : 0);
        for (Entity e : entities) {
            ItemEntity it = (ItemEntity) e;
            out.append(' ').append(it.getItem().getCount()).append(' ').append(intField(it, "pickupDelay")).append(' ')
                .append(it.getAge()).append(' ').append(it.isRemoved() ? 1 : 0);
        }
        out.append('\n');
    }

    /**
     * {@code ItemEntity.hurtServer} (ItemEntity) for one stack and one source taken from the level's
     * DamageSources. Output: {@code hurt <accepted> <health> <removed>}.
     */
    static void hurt(JsonObject f, StringBuilder out) throws Exception {
        VanillaBlockUpdateOracle.World w = world(f);
        ItemEntity e = item(w, f);
        VanillaBlockUpdateOracle.set(ItemEntity.class, e, "health", f.get("health").getAsInt());
        VanillaBlockUpdateOracle.set(Entity.class, e, "permanentlyInvulnerable", f.get("invulnerable").getAsBoolean());
        DamageSources sources = w.damageSources();
        DamageSource source = switch (f.get("source").getAsString()) {
            case "cactus" -> sources.cactus();
            case "explosion" -> sources.explosion(null, null);
            case "in_fire" -> sources.inFire();
            case "lava" -> sources.lava();
            case "on_fire" -> sources.onFire();
            case "generic" -> sources.generic();
            default -> throw new IllegalArgumentException("source " + f.get("source"));
        };
        boolean accepted = e.hurtServer(w, source, (float) f.get("damage").getAsDouble());
        out.append("hurt ").append(accepted ? 1 : 0).append(' ').append(intField(e, "health")).append(' ')
            .append(e.isRemoved() ? 1 : 0).append('\n');
    }

    static void run(JsonObject f, StringBuilder out) throws Exception {
        switch (f.get("op").getAsString()) {
            case "tick" -> tick(f, out);
            case "merge" -> merge(f, out);
            case "scan" -> scan(f, out);
            case "hurt" -> hurt(f, out);
            default -> throw new IllegalArgumentException("op " + f.get("op"));
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        Path resources = Path.of(args[0]);
        dev.beichen.parity.ParityData.init();
        dev.beichen.parity.ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        dev.beichen.parity.ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); Stream<String> lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (String line : (Iterable<String>) lines::iterator) {
                JsonObject f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    run(f, result);
                } catch (Throwable e) {
                    e.printStackTrace();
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
