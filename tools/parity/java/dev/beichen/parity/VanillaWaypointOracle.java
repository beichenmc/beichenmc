// Vanilla locator-bar waypoints for the waypoint differential harness (tools/parity/test_waypoint_parity.py). The
// oracle drives vanilla's own ServerWaypointManager, WaypointTransmitter connections and LivingEntity/ServerPlayer
// attribute hooks for headless players, and prints every ClientboundTrackedWaypointPacket each receiver gets, as wire
// bytes (the operation as one byte, then TrackedWaypoint.write, which is what the packet's stream codec writes).
package dev.beichen.parity;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import io.netty.buffer.ByteBuf;
import io.netty.buffer.ByteBufUtil;
import io.netty.buffer.Unpooled;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.Set;
import java.util.UUID;
import net.minecraft.core.BlockPos;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.game.ClientboundTrackedWaypointPacket;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ChunkTrackingView;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import net.minecraft.server.waypoints.ServerWaypointManager;
import net.minecraft.util.Mth;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.ai.attributes.AttributeInstance;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.AttributeModifier;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.ai.attributes.DefaultAttributes;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.gamerules.GameRules;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.scores.PlayerTeam;
import net.minecraft.world.waypoints.TrackedWaypoint;
import net.minecraft.world.waypoints.Waypoint;
import net.minecraft.world.waypoints.WaypointStyleAsset;
import net.minecraft.world.waypoints.WaypointStyleAssets;

/**
 * One case per line: {@code {"ops": [...]}}. Every case runs on a fresh headless level and fresh managers. The ops run in
 * order. Each {@code tick} op flushes the attribute changes the way {@code LivingEntity} does, clears the
 * first-tick flag, and prints the packets sent since the previous tick: {@code tick <n>}, then one
 * {@code <receiver> <uuid> <wire hex>} line per packet, sorted by receiver and transmitter (each group keeps its send order).
 *
 * <ul>
 * <li>{@code make {eid,x,y,z,cx,cz,vd,transmit?,receive?,spectator?,style?,color?}}: a headless player at a position
 *     with a chunk tracking view ({@code ChunkTrackingView.of}); {@code transmit}/{@code receive} set base values.</li>
 * <li>{@code join {eid,dim}}: {@code ServerLevel.onTrackingStart} (ServerLevel).</li>
 * <li>{@code leave {eid}}: {@code ServerLevel.onTrackingEnd} (ServerLevel).</li>
 * <li>{@code move {eid,x,y,z}}: the position change, then {@code ServerChunkCache.move}'s waypoint half
 *     (ServerChunkCache).</li>
 * <li>{@code transmit / receive {eid,value}}: the base value of a range attribute; applied at the next tick.</li>
 * <li>{@code crouch / hide {eid,on}}: the crouch modifier (ServerPlayer) and the helmet hide modifier
 *     (Waypoint.addHideAttribute), as transient modifiers on the transmit range.</li>
 * <li>{@code spectator / invisible {eid,on}}; {@code passenger {source,receiver}}: the spectator flag, the invisible
 *     op (no waypoint code reads it), and {@code hasIndirectPassenger}.</li>
 * <li>{@code icon {eid,style,color?}}: {@code WaypointCommand.mutateIcon} (WaypointCommand).</li>
 * <li>{@code dimension {eid,to}}: the old level's tracking ends and the new level's tracking starts.</li>
 * <li>{@code respawn {eid}}: a new player object in the same level: tracking ends, the first-tick flag is set, tracking starts.</li>
 * <li>{@code gamerule {on}}: {@code MinecraftServer.onGameRuleChanged} for LOCATOR_BAR (MinecraftServer).</li>
 * </ul>
 */
public final class VanillaWaypointOracle {
    static VanillaBlockUpdateOracle.World world;
    static final Map<Integer, Hooked> PLAYERS = new HashMap<>();
    static final List<Hooked> ORDER = new ArrayList<>();
    static ServerWaypointManager[] managers;

    static final AttributeModifier CROUCH = new AttributeModifier(
        Identifier.withDefaultNamespace("waypoint_transmit_range_crouch"), -1.0, AttributeModifier.Operation.ADD_MULTIPLIED_TOTAL
    );

    /** The connection the packets are captured on. */
    static final class Conn extends ServerGamePacketListenerImpl {
        Hooked owner;

        /** Never run: instances are allocated without their constructor (see {@code VanillaEnchantOracle.make}). */
        Conn() {
            super(null, null, null, null);
        }

        @Override
        public void send(Packet<?> packet) {
            if (packet instanceof ClientboundTrackedWaypointPacket p) {
                owner.record(p);
            }
        }
    }

    /**
     * A headless server player that records its waypoint packets and reports the level it is in. Allocated without its
     * constructor, which needs a level; {@link #init} sets what the constructors would.
     */
    static final class Hooked extends ServerPlayer {
        /** Never run: instances are allocated without their constructor (see {@link #init}). */
        Hooked() {
            super(null, null, null, null);
        }

        int eid;
        boolean spectator;
        boolean joined;
        int dim;
        Set<Integer> passengers;
        List<String[]> sent;

        void init(int id) {
            eid = id;
            passengers = new HashSet<>();
            sent = new ArrayList<>();
        }

        @Override
        public ServerLevel level() {
            return world;
        }

        /** No team: the harness does not model team colours (Waypoint.Icon.cloneAndAssignStyle reads the team). */
        @Override
        public PlayerTeam getTeam() {
            return null;
        }

        @Override
        public boolean isSpectator() {
            return spectator;
        }

        @Override
        public boolean hasIndirectPassenger(final Entity entity) {
            return entity instanceof Hooked h && passengers.contains(h.eid);
        }

        void record(ClientboundTrackedWaypointPacket p) {
            Object op = p.operation();
            ByteBuf buf = Unpooled.buffer();
            buf.writeByte(((Enum<?>) op).ordinal());
            TrackedWaypoint waypoint = p.waypoint();
            waypoint.write(buf);
            sent.add(new String[] {waypoint.id().left().orElseThrow().toString(), ByteBufUtil.hexDump(buf)});
        }

        /** The attribute flush of LivingEntity. Vanilla iterates the dirty hash set, whose order is
         *  identity-hash based and varies between JVM runs (Track/Untrack pairs flip on a few generated
         *  cases per rerun), so the harness pins transmit-before-receive — the same order the probe and
         *  the server's tick_player use. */
        void flushAttributes() {
            Set<AttributeInstance> changed = getAttributes().getAttributesToUpdate();
            var ordered = new ArrayList<>(changed);
            ordered.sort(Comparator.comparingInt(
                    (AttributeInstance instance) -> rank(instance.getAttribute().unwrapKey().orElseThrow().identifier().toString()))
                    .thenComparing(instance -> instance.getAttribute().unwrapKey().orElseThrow().identifier().toString()));
            for (AttributeInstance instance : ordered) {
                onAttributeUpdated(instance.getAttribute());
            }
            changed.clear();
        }

        private static int rank(String attribute) {
            if (attribute.equals("minecraft:waypoint_transmit_range")) {
                return 0;
            }
            return attribute.equals("minecraft:waypoint_receive_range") ? 1 : 2;
        }

        void setFirstTick(boolean value) {
            firstTick = value;
        }

        /** ServerChunkCache.move's waypoint half (ServerChunkCache). */
        void moved() {
            if (!isRemoved() && isReceivingWaypoints()) {
                world.getWaypointManager().updatePlayer(this);
            }
        }
    }

    static Object field(Object target, String name) throws Exception {
        Class<?> owner = target.getClass();
        while (true) {
            try {
                Field f = owner.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(target);
            } catch (NoSuchFieldException e) {
                owner = owner.getSuperclass();
                if (owner == null) {
                    throw e;
                }
            }
        }
    }

    static void setField(Object target, String name, Object value) throws Exception {
        Class<?> owner = target.getClass();
        while (true) {
            try {
                Field f = owner.getDeclaredField(name);
                f.setAccessible(true);
                f.set(target, value);
                return;
            } catch (NoSuchFieldException e) {
                owner = owner.getSuperclass();
                if (owner == null) {
                    throw e;
                }
            }
        }
    }

    /** A headless level with the rules and server the block oracle's level uses (see its main). */
    static VanillaBlockUpdateOracle.World newWorld() throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        w.rng = net.minecraft.util.RandomSource.create(4L);
        VanillaEnchantOracle.set(Level.class, w, "random", w.rng);
        w.rules = new GameRules(FeatureFlags.DEFAULT_FLAGS);
        w.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        w.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        return w;
    }

    static Hooked player(JsonObject c) {
        return PLAYERS.get(c.get("eid").getAsInt());
    }

    /** Entity.position without Entity.setPosRaw, whose bounding box needs dimensions a headless player lacks. */
    static void place(Hooked p, double x, double y, double z) throws Exception {
        BlockPos block = new BlockPos(Mth.floor(x), Mth.floor(y), Mth.floor(z));
        setField(p, "position", new Vec3(x, y, z));
        setField(p, "blockPosition", block);
        setField(p, "chunkPosition", ChunkPos.containing(block));
    }

    /**
     * The waypoint manager of the player's level. VanillaBlockUpdateOracle.World overrides getWaypointManager() to return
     * its own `waypoints` field, so the level's `waypointManager` field is never read; the override's field is switched.
     */
    static void useLevel(int dim) throws Exception {
        world.waypoints = managers[dim];
    }

    static double dbl(JsonObject c, String key) {
        return c.get(key).getAsDouble();
    }

    static Optional<Integer> color(JsonObject c) {
        return c.has("color") && !c.get("color").isJsonNull() ? Optional.of(c.get("color").getAsInt()) : Optional.empty();
    }

    static ResourceKey<WaypointStyleAsset> style(String name) {
        return name.equals("minecraft:bowtie") ? WaypointStyleAssets.BOWTIE : WaypointStyleAssets.DEFAULT;
    }

    static void run(JsonObject c, PrintWriter out, int[] ticks) throws Exception {
        switch (c.get("op").getAsString()) {
            case "make" -> {
                int eid = c.get("eid").getAsInt();
                Hooked p = VanillaEnchantOracle.make(Hooked.class);
                p.init(eid);
                // The uuid and the entity id the constructors give (Entity) and the attribute map
                // LivingEntity builds (LivingEntity) are set here; the uuid is fixed so both sides can name it.
                setField(p, "uuid", new UUID(0L, eid));
                setField(p, "id", eid);
                setField(p, "attributes", new AttributeMap(DefaultAttributes.getSupplier(EntityTypes.PLAYER)));
                place(p, dbl(c, "x"), dbl(c, "y"), dbl(c, "z"));
                p.setChunkTrackingView(ChunkTrackingView.of(new ChunkPos(c.get("cx").getAsInt(), c.get("cz").getAsInt()), c.get("vd").getAsInt()));
                p.setFirstTick(true);
                if (c.has("transmit")) {
                    p.getAttribute(Attributes.WAYPOINT_TRANSMIT_RANGE).setBaseValue(dbl(c, "transmit"));
                }
                if (c.has("receive")) {
                    p.getAttribute(Attributes.WAYPOINT_RECEIVE_RANGE).setBaseValue(dbl(c, "receive"));
                }
                p.spectator = c.has("spectator") && c.get("spectator").getAsBoolean();
                Conn conn = VanillaEnchantOracle.make(Conn.class);
                conn.owner = p;
                p.connection = conn;
                Waypoint.Icon icon = new Waypoint.Icon();
                icon.style = style(c.has("style") ? c.get("style").getAsString() : "minecraft:default");
                icon.color = color(c);
                setField(p, "locatorBarIcon", icon);
                PLAYERS.put(eid, p);
                ORDER.add(p);
            }
            case "join" -> {
                Hooked p = player(c);
                p.dim = c.get("dim").getAsInt();
                p.joined = true;
                p.setFirstTick(true);
                useLevel(p.dim);
                if (p.isReceivingWaypoints()) {
                    world.getWaypointManager().addPlayer(p);
                }
            }
            case "leave" -> {
                Hooked p = player(c);
                useLevel(p.dim);
                world.getWaypointManager().removePlayer(p);
                p.joined = false;
            }
            case "move" -> {
                Hooked p = player(c);
                useLevel(p.dim);
                place(p, dbl(c, "x"), dbl(c, "y"), dbl(c, "z"));
                p.moved();
            }
            case "transmit" -> player(c).getAttribute(Attributes.WAYPOINT_TRANSMIT_RANGE).setBaseValue(dbl(c, "value"));
            case "receive" -> player(c).getAttribute(Attributes.WAYPOINT_RECEIVE_RANGE).setBaseValue(dbl(c, "value"));
            case "crouch" -> {
                AttributeInstance inst = player(c).getAttribute(Attributes.WAYPOINT_TRANSMIT_RANGE);
                if (c.get("on").getAsBoolean()) {
                    inst.addOrUpdateTransientModifier(CROUCH);
                } else {
                    inst.removeModifier(CROUCH);
                }
            }
            case "hide" -> {
                AttributeInstance inst = player(c).getAttribute(Attributes.WAYPOINT_TRANSMIT_RANGE);
                if (c.get("on").getAsBoolean()) {
                    inst.addOrUpdateTransientModifier(Waypoint.WAYPOINT_TRANSMIT_RANGE_HIDE_MODIFIER);
                } else {
                    inst.removeModifier(Waypoint.WAYPOINT_TRANSMIT_RANGE_HIDE_MODIFIER);
                }
            }
            case "spectator" -> player(c).spectator = c.get("on").getAsBoolean();
            // Entity.setInvisible writes synced entity data; no waypoint code reads invisibility (WaypointTransmitter and
            // the LivingEntity waypoint hooks have no isInvisible), so the op only has to change nothing.
            case "invisible" -> player(c);
            case "passenger" -> PLAYERS.get(c.get("source").getAsInt()).passengers.add(c.get("receiver").getAsInt());
            case "icon" -> {
                Hooked p = player(c);
                useLevel(p.dim);
                ServerWaypointManager m = world.getWaypointManager();
                m.untrackWaypoint(p);
                Waypoint.Icon icon = (Waypoint.Icon) field(p, "locatorBarIcon");
                icon.style = style(c.get("style").getAsString());
                icon.color = color(c);
                m.trackWaypoint(p);
            }
            case "dimension" -> {
                Hooked p = player(c);
                useLevel(p.dim);
                world.getWaypointManager().removePlayer(p);
                p.dim = c.get("to").getAsInt();
                useLevel(p.dim);
                if (p.isReceivingWaypoints()) {
                    world.getWaypointManager().addPlayer(p);
                }
            }
            case "respawn" -> {
                Hooked p = player(c);
                useLevel(p.dim);
                world.getWaypointManager().removePlayer(p);
                p.setFirstTick(true);
                if (p.isReceivingWaypoints()) {
                    world.getWaypointManager().addPlayer(p);
                }
            }
            case "gamerule" -> {
                boolean on = c.get("on").getAsBoolean();
                world.rules.set(GameRules.LOCATOR_BAR, on, null);
                for (int dim = 0; dim < managers.length; dim++) {
                    useLevel(dim);
                    if (on) {
                        for (Hooked p : ORDER) {
                            if (p.dim == dim && p.joined) {
                                world.getWaypointManager().updatePlayer(p);
                            }
                        }
                    } else {
                        world.getWaypointManager().breakAllConnections();
                    }
                }
            }
            case "tick" -> {
                for (Hooked p : ORDER) {
                    // Only an entity in a level ticks and flushes its attributes (LivingEntity).
                    if (!p.joined) {
                        continue;
                    }
                    useLevel(p.dim);
                    p.flushAttributes();
                    p.setFirstTick(false);
                }
                out.println("tick " + ticks[0]++);
                emit(out);
            }
            default -> throw new IllegalArgumentException("op " + c.get("op").getAsString());
        }
    }

    static void emit(PrintWriter out) {
        List<Object[]> rows = new ArrayList<>();
        for (Hooked p : ORDER) {
            for (String[] s : p.sent) {
                rows.add(new Object[] {p.eid, s[0], s[1]});
            }
            p.sent.clear();
        }
        rows.sort(Comparator.comparing((Object[] r) -> (Integer) r[0]).thenComparing(r -> (String) r[1]));
        for (Object[] r : rows) {
            out.println(r[0] + " " + r[1] + " " + r[2]);
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var unsafeField = allocator.getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        VanillaEnchantOracle.unsafe = unsafeField.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                PLAYERS.clear();
                ORDER.clear();
                world = newWorld();
                managers = new ServerWaypointManager[] {new ServerWaypointManager(), new ServerWaypointManager()};
                world.rules.set(GameRules.LOCATOR_BAR, true, null);
                int[] ticks = {0};
                try {
                    for (JsonElement e : c.getAsJsonArray("ops")) {
                        run(e.getAsJsonObject(), out, ticks);
                    }
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
