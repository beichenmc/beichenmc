// Vanilla world border for the border differential harness (tools/parity/test_border_parity.py): the real
// WorldBorder (WorldBorder) with its MovingBorderExtent and StaticBorderExtent, driven by the same ops the Rust
// side replays, then read back through every public query the server uses. The six border packets are built by
// vanilla's own constructors (PlayerList sends one per listener event) and their fields read by reflection.
// Doubles travel as hex strings of their IEEE bits ("0x…") both ways, so no decimal round trip can hide a difference.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.minecraft.core.BlockPos;
import net.minecraft.network.protocol.game.ClientboundInitializeBorderPacket;
import net.minecraft.network.protocol.game.ClientboundSetBorderCenterPacket;
import net.minecraft.network.protocol.game.ClientboundSetBorderLerpSizePacket;
import net.minecraft.network.protocol.game.ClientboundSetBorderSizePacket;
import net.minecraft.network.protocol.game.ClientboundSetBorderWarningDelayPacket;
import net.minecraft.network.protocol.game.ClientboundSetBorderWarningDistancePacket;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.Mth;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.Vec3;

/**
 * One case per line: {@code {"init": …, "ops": […], "queries": […]}}. Output per case:
 * <ul>
 * <li>{@code st <i> minX maxX minZ maxZ size lerpSpeed lerpTarget lerpTime status} after each op (and {@code st -1}
 *     after {@code applyInitialSettings}), the walls as {@code getMinX()…} at partial tick 0;</li>
 * <li>{@code pkt <kind> <fields>} for each packet the op sends (center, size, lerp, warn_delay, warn_distance; the
 *     listener mapping of PlayerList; damage, safe zone and absolute size send nothing);</li>
 * <li>{@code q <k> <result>} per query: {@code 1}/{@code 0} for the {@code isWithinBounds} overloads, the
 *     {@code clampToBounds}/{@code clampVec3ToBound} results — or {@code clamp-invalid <minX> <maxX-eps>
 *     <minZ> <maxZ-eps>} (IEEE-bit hex) when a wall pair is narrower than the clamp epsilon and vanilla's
 *     {@code Math.clamp} would throw; the case then continues with its remaining ops and queries),
 *     {@code getDistanceToBorder}, the
 *     {@code isInsideCloseToBorder} test, the {@code getCollisionShape} membership of a point, and the border damage
 *     of a player at a point (the {@code LivingEntity.baseTick} expression, LivingEntity);</li>
 * <li>{@code init …} the {@code ClientboundInitializeBorderPacket} of the final state.</li>
 * </ul>
 * Doubles print as the 16 hex digits of their IEEE bits.
 */
public final class VanillaBorderOracle {
    /** {@code WorldBorder.CLAMP_EPSILON} (upstream package-private; same literal the Rust side uses). */
    static final double CLAMP_EPSILON = 9.999999747378752E-6;
    static final double PLAYER_HALF_WIDTH = 0.6 / 2.0;
    static final double PLAYER_HEIGHT = 1.8;

    static double d(JsonObject o, String key) {
        return Double.longBitsToDouble(Long.parseUnsignedLong(o.get(key).getAsString().substring(2), 16));
    }

    static String bits(double v) {
        return String.format("%016x", Double.doubleToRawLongBits(v));
    }

    static Object field(Object packet, String name) throws Exception {
        Field f = packet.getClass().getDeclaredField(name);
        f.setAccessible(true);
        return f.get(packet);
    }

    static String packetFields(String kind, Object p) throws Exception {
        return switch (kind) {
            case "center" -> bits((double) field(p, "newCenterX")) + " " + bits((double) field(p, "newCenterZ"));
            case "size" -> bits((double) field(p, "size"));
            case "lerp" -> bits((double) field(p, "oldSize")) + " " + bits((double) field(p, "newSize")) + " "
                + field(p, "lerpTime");
            case "warn_delay" -> String.valueOf(field(p, "warningDelay"));
            case "warn_distance" -> String.valueOf(field(p, "warningBlocks"));
            default -> throw new IllegalArgumentException(kind);
        };
    }

    static String state(WorldBorder b) {
        return bits(b.getMinX(0.0F)) + " " + bits(b.getMaxX(0.0F)) + " " + bits(b.getMinZ(0.0F)) + " "
            + bits(b.getMaxZ(0.0F)) + " " + bits(b.getSize()) + " " + bits(b.getLerpSpeed()) + " "
            + bits(b.getLerpTarget()) + " " + b.getLerpTime() + " " + b.getStatus();
    }

    /** Vanilla `ItemEntity` allocated without a constructor; only its position is read (`Entity.getX`/`getZ`). */
    static Entity entityAt(double x, double z) throws Exception {
        Entity e = VanillaEnchantOracle.make(ItemEntity.class);
        VanillaEnchantOracle.set(Entity.class, e, "position", new Vec3(x, 0.0, z));
        return e;
    }

    /** `LivingEntity.baseTick` border branch (LivingEntity) for a player at (x, z); -1 when none. */
    static int playerDamage(WorldBorder b, double x, double z) {
        AABB box = new AABB(x - PLAYER_HALF_WIDTH, 0.0, z - PLAYER_HALF_WIDTH, x + PLAYER_HALF_WIDTH, PLAYER_HEIGHT,
            z + PLAYER_HALF_WIDTH);
        if (!b.isWithinBounds(box)) {
            double dist = b.getDistanceToBorder(x, z) + b.getSafeZone();
            if (dist < 0.0) {
                double damagePerBlock = b.getDamagePerBlock();
                if (damagePerBlock > 0.0) {
                    return Math.max(1, Mth.floor(-dist * damagePerBlock));
                }
            }
        }
        return -1;
    }

    static void apply(WorldBorder b, JsonObject op, StringBuilder out) throws Exception {
        switch (op.get("op").getAsString()) {
            case "center" -> {
                b.setCenter(d(op, "x"), d(op, "z"));
                out.append("pkt center ").append(packetFields("center", new ClientboundSetBorderCenterPacket(b))).append('\n');
            }
            case "size" -> {
                b.setSize(d(op, "v"));
                out.append("pkt size ").append(packetFields("size", new ClientboundSetBorderSizePacket(b))).append('\n');
            }
            case "lerp" -> {
                b.lerpSizeBetween(d(op, "from"), d(op, "to"), op.get("ticks").getAsLong(), 0L);
                out.append("pkt lerp ").append(packetFields("lerp", new ClientboundSetBorderLerpSizePacket(b))).append('\n');
            }
            case "tick" -> {
                for (int i = 0; i < op.get("n").getAsInt(); i++) {
                    b.tick();
                }
            }
            case "safe" -> b.setSafeZone(d(op, "v"));
            case "damage" -> b.setDamagePerBlock(d(op, "v"));
            case "warn_blocks" -> {
                b.setWarningBlocks(op.get("v").getAsInt());
                out.append("pkt warn_distance ").append(packetFields("warn_distance",
                    new ClientboundSetBorderWarningDistancePacket(b))).append('\n');
            }
            case "warn_time" -> {
                b.setWarningTime(op.get("v").getAsInt());
                out.append("pkt warn_delay ").append(packetFields("warn_delay", new ClientboundSetBorderWarningDelayPacket(b)))
                    .append('\n');
            }
            case "abs_max" -> b.setAbsoluteMaxSize(op.get("v").getAsInt());
            default -> throw new IllegalArgumentException(op.toString());
        }
    }

    /**
     * The invalid-domain marker for a clamp query on a border narrower than {@link #CLAMP_EPSILON}:
     * {@code clampVec3ToBound} clamps into {@code [min, max - eps]} with {@code Math.clamp}, which throws
     * {@code IllegalArgumentException} when that range is inverted. Reporting the marker per query keeps
     * the rest of the case (every other op and query) instead of discarding it to one oracle-error line.
     * Both ranges print (X then Z, min then pulled-in max) as IEEE-bit hex, matching the probe exactly.
     */
    static String clampInvalid(WorldBorder b) {
        double minX = b.getMinX(0.0F), maxX = b.getMaxX(0.0F) - CLAMP_EPSILON;
        double minZ = b.getMinZ(0.0F), maxZ = b.getMaxZ(0.0F) - CLAMP_EPSILON;
        if (minX <= maxX && minZ <= maxZ) {
            return null;
        }
        return "clamp-invalid " + bits(minX) + " " + bits(maxX) + " " + bits(minZ) + " " + bits(maxZ);
    }

    static String query(WorldBorder b, JsonObject q) throws Exception {
        return switch (q.get("q").getAsString()) {
            case "bpos" -> b.isWithinBounds(new BlockPos(q.get("x").getAsInt(), q.get("y").getAsInt(), q.get("z").getAsInt()))
                ? "1" : "0";
            case "cpos" -> b.isWithinBounds(new ChunkPos(q.get("x").getAsInt(), q.get("z").getAsInt())) ? "1" : "0";
            case "vec" -> b.isWithinBounds(new Vec3(d(q, "x"), d(q, "y"), d(q, "z"))) ? "1" : "0";
            case "aabb" -> b.isWithinBounds(new AABB(d(q, "x0"), 0.0, d(q, "z0"), d(q, "x1"), 0.0, d(q, "z1"))) ? "1" : "0";
            case "xz" -> b.isWithinBounds(d(q, "x"), d(q, "z")) ? "1" : "0";
            case "xzm" -> b.isWithinBounds(d(q, "x"), d(q, "z"), d(q, "m")) ? "1" : "0";
            case "clampb" -> {
                String inv = clampInvalid(b);
                if (inv != null) {
                    yield inv;
                }
                BlockPos p = b.clampToBounds(new BlockPos(q.get("x").getAsInt(), q.get("y").getAsInt(), q.get("z").getAsInt()));
                yield p.getX() + " " + p.getY() + " " + p.getZ();
            }
            case "clampd" -> {
                String inv = clampInvalid(b);
                if (inv != null) {
                    yield inv;
                }
                BlockPos p = b.clampToBounds(d(q, "x"), d(q, "y"), d(q, "z"));
                yield p.getX() + " " + p.getY() + " " + p.getZ();
            }
            case "clampv" -> {
                String inv = clampInvalid(b);
                if (inv != null) {
                    yield inv;
                }
                Vec3 v = b.clampVec3ToBound(new Vec3(d(q, "x"), d(q, "y"), d(q, "z")));
                yield bits(v.x) + " " + bits(v.y) + " " + bits(v.z);
            }
            case "dist" -> bits(b.getDistanceToBorder(d(q, "x"), d(q, "z")));
            case "close" -> {
                double x = d(q, "x");
                double z = d(q, "z");
                double hw = d(q, "hw");
                AABB box = new AABB(x - hw, 0.0, z - hw, x + hw, PLAYER_HEIGHT, z + hw);
                yield b.isInsideCloseToBorder(entityAt(x, z), box) ? "1" : "0";
            }
            case "collide" -> {
                double x = d(q, "x");
                double z = d(q, "z");
                boolean inside = false;
                for (AABB piece : b.getCollisionShape().toAabbs()) {
                    inside |= piece.contains(x, 0.0, z);
                }
                yield inside ? "1" : "0";
            }
            case "dmg" -> {
                int dmg = playerDamage(b, d(q, "x"), d(q, "z"));
                yield dmg < 0 ? "none" : String.valueOf(dmg);
            }
            default -> throw new IllegalArgumentException(q.toString());
        };
    }

    static String run(JsonObject c) throws Exception {
        JsonObject init = c.getAsJsonObject("init");
        WorldBorder.Settings settings = new WorldBorder.Settings(d(init, "cx"), d(init, "cz"), d(init, "dpb"),
            d(init, "safe"), init.get("wb").getAsInt(), init.get("wt").getAsInt(), d(init, "size"),
            init.get("lerp_time").getAsLong(), d(init, "lerp_target"));
        WorldBorder b = new WorldBorder(settings);
        b.applyInitialSettings(0L);
        StringBuilder out = new StringBuilder();
        out.append("st -1 ").append(state(b)).append('\n');
        List<JsonObject> ops = new java.util.ArrayList<>();
        c.getAsJsonArray("ops").forEach(e -> ops.add(e.getAsJsonObject()));
        for (int i = 0; i < ops.size(); i++) {
            apply(b, ops.get(i), out);
            out.append("st ").append(i).append(' ').append(state(b)).append('\n');
        }
        int k = 0;
        for (var e : c.getAsJsonArray("queries")) {
            out.append("q ").append(k++).append(' ').append(query(b, e.getAsJsonObject())).append('\n');
        }
        out.append("init ").append(bits(b.getCenterX())).append(' ').append(bits(b.getCenterZ())).append(' ')
            .append(bits(b.getSize())).append(' ').append(bits(b.getLerpTarget())).append(' ').append(b.getLerpTime())
            .append(' ').append(b.getAbsoluteMaxSize()).append(' ').append(b.getWarningBlocks()).append(' ')
            .append(b.getWarningTime());
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.print(run(c));
                    out.println();
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
