// Player movement acceptance for the move differential harness (tools/parity/test_move_parity.py): vanilla's own
// ServerGamePacketListenerImpl.handleMovePlayer, tickPlayer and the teleport path, run on the headless ServerLevel of
// VanillaBlockUpdateOracle. The listener and the player are allocated without constructors (VanillaEnchantOracle.make),
// so their field initialisers do not run: the case sets every field the move path reads. Three things a running server
// would supply are stubbed, and nothing the move path decides depends on them: the connection (send and disconnect are
// recorded, not written), the player's world tick (doTick is a no-op; the pose and elytra state come from the case, as
// the tick would have left them), and the statistics and food bookkeeping of a jump (awardStat is a no-op).
//
// A case is one world, one player and a packet sequence. Each packet is either a move packet (`kind`: pos, posrot,
// rot or status) fed to handleMovePlayer, or `tick`, which runs tickPlayer (the first half of ServerGamePacketListenerImpl.tick:
// resetPosition, the player's snap to the first-good anchor, the packet counters and the floating kick).
//
// Output per packet, one line: the events the packet caused (`ok` when none; `tp id=… pos=… rot=… rel=…` for a
// position packet sent to the client; `kick <key>` for a disconnect), then the player's state after it
// (`pos=` the three coordinates, `on=` onGround, `fall=` fallDistance). Doubles print as IEEE bits
// (VanillaCombatOracle.dhex), so the Rust side (`parity-probe move`) diffs byte for byte.
//
// Case fields: `start` [x,y,z], `yaw`, `pitch`, `gamemode` (0 survival, 1 creative, 3 spectator), `elytra` (gliding),
// `allow_flight`, `cells` ([{block, props}] plus position `at` [x,y,z]), `packets`. Non-finite numbers are strings
// ("NaN", "Infinity", "-Infinity"); both sides parse them the same way.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Optional;
import java.util.Map;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.PositionAndRotation;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.contents.TranslatableContents;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.game.ClientboundPlayerPositionPacket;
import net.minecraft.network.protocol.game.ClientboundMoveVehiclePacket;
import net.minecraft.network.protocol.game.ServerboundMoveVehiclePacket;
import net.minecraft.world.entity.Entity;
import net.minecraft.network.syncher.SynchedEntityData;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.network.protocol.game.ServerboundClientTickEndPacket;
import net.minecraft.network.protocol.game.ServerboundMovePlayerPacket;
import net.minecraft.server.MinecraftServer;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.EntityDimensions;
import net.minecraft.world.entity.Pose;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.phys.Vec3;

public final class VanillaMoveOracle {
    /** The player of a case: a survival, creative or spectator player that records its own flight and teleports. */
    static final class Mover extends ServerPlayer {
        int gamemode;
        boolean gliding;

        Mover() {
            super(null, null, null, null);
        }

        @Override
        public boolean isSpectator() {
            return gamemode == 3;
        }

        @Override
        public boolean isCreative() {
            return gamemode == 1;
        }

        @Override
        public boolean isFallFlying() {
            return gliding;
        }

        @Override
        public boolean isAutoSpinAttack() {
            return false;
        }

        @Override
        public boolean isDeadOrDying() {
            return false;
        }

        @Override
        public boolean isSleeping() {
            return false;
        }

        @Override
        public boolean isChangingDimension() {
            return false;
        }

        @Override
        public String getPlainTextName() {
            return "p";
        }

        /** The shared flags are entity data, which the headless player does not have: only gliding is set. */
        @Override
        protected boolean getSharedFlag(int flag) {
            return flag == 7 && gliding;
        }

        /** The fluid scan reads chunk sections the headless level does not have; no case puts the player in a fluid. */
        @Override
        protected boolean updateFluidInteraction() {
            return false;
        }

        @Override
        public boolean isNoGravity() {
            return false;
        }

        @Override
        public Pose getPose() {
            return gliding ? Pose.FALL_FLYING : Pose.STANDING;
        }

        @Override
        public void doTick() {
        }

        /** Walk, sprint and fly statistics: they feed no position decision, and the fluid scan they read is off. */
        @Override
        public void checkMovementStatistics(double dx, double dy, double dz) {
        }

        @Override
        public void awardStat(net.minecraft.resources.Identifier location, int count) {
        }

        @Override
        public void awardStat(net.minecraft.stats.Stat<?> stat, int count) {
        }

        /** ServerPlayer.resetFallDistance banks a fall-from-height statistic and reads health; only the reset is kept. */
        @Override
        public void resetFallDistance() {
            fallDistance = 0.0;
        }

        @Override
        public boolean causeFallDamage(double fallDistance, float damageModifier, DamageSource source) {
            return false;
        }
    }

    /** A ghast sends its still-timeout packet straight through the chunk map
     * on dismount, bypassing ServerChunkCache. This case has one observer. */
    static final class Tracking extends net.minecraft.server.level.ChunkMap {
        Listener listener;

        private Tracking() {
            super(null, null, null, null, null, null, null, null, null, null, 0, false);
        }

        @Override
        public void sendToTrackingPlayers(Entity entity, Packet<? super net.minecraft.network.protocol.game.ClientGamePacketListener> packet) {
            listener.send(packet);
        }
    }

    /** The connection of a case: records the teleports and the kicks the move path sends. */
    static final class Listener extends ServerGamePacketListenerImpl {
        List<String> events;
        boolean disconnected;

        Listener() {
            super(null, null, null, null);
        }

        @Override
        public void send(Packet<?> packet) {
            if (packet instanceof ClientboundPlayerPositionPacket tp) {
                var change = tp.change();
                events.add("tp id=" + tp.id() + " pos=" + VanillaCombatOracle.dhex(change.position().x) + ","
                    + VanillaCombatOracle.dhex(change.position().y) + "," + VanillaCombatOracle.dhex(change.position().z)
                    + " rot=" + VanillaCombatOracle.hex(change.yRot()) + "," + VanillaCombatOracle.hex(change.xRot())
                    + " rel=" + tp.relatives().size());
            }
            if (packet instanceof ClientboundMoveVehiclePacket mv) {
                events.add("vtp pos=" + VanillaCombatOracle.dhex(mv.movingTo().position().x) + ","
                    + VanillaCombatOracle.dhex(mv.movingTo().position().y) + "," + VanillaCombatOracle.dhex(mv.movingTo().position().z)
                    + " rot=" + VanillaCombatOracle.hex(mv.movingTo().yRot()) + "," + VanillaCombatOracle.hex(mv.movingTo().xRot()));
            }
        }

        @Override
        public void disconnect(Component reason) {
            String key = reason.getContents() instanceof TranslatableContents t ? t.getKey() : reason.getString();
            events.add("kick " + key);
            disconnected = true;
        }

        @Override
        public boolean hasClientLoaded() {
            return true;
        }

        /** A dedicated server: the connection is never the singleplayer owner (`shouldCheckPlayerMovement`). */
        @Override
        protected boolean isSingleplayerOwner() {
            return false;
        }
    }

    /** The headless server's player list: a `PlayerList` allocated without its constructor (the server is not running). */
    static final class NoPlayerList extends net.minecraft.server.players.PlayerList {
        NoPlayerList() {
            super(null, null, null, null);
        }
    }

    static double dbl(JsonObject c, String key) {
        return Double.parseDouble(c.get(key).getAsString());
    }

    static float flt(JsonObject c, String key) {
        return Float.parseFloat(c.get(key).getAsString());
    }

    static boolean flag(JsonObject c, String key) {
        return c.has(key) && c.get(key).getAsBoolean();
    }

    static String state(Mover p) {
        return "pos=" + VanillaCombatOracle.dhex(p.getX()) + "," + VanillaCombatOracle.dhex(p.getY()) + ","
            + VanillaCombatOracle.dhex(p.getZ()) + " on=" + (p.onGround() ? 1 : 0)
            + " fall=" + VanillaCombatOracle.dhex(p.fallDistance);
    }

    static Packet<?> move(JsonObject k) {
        String kind = k.get("kind").getAsString();
        boolean on = flag(k, "on");
        boolean hc = flag(k, "hc");
        return switch (kind) {
            case "pos" -> new ServerboundMovePlayerPacket.Pos(dbl(k, "x"), dbl(k, "y"), dbl(k, "z"), on, hc);
            case "posrot" -> new ServerboundMovePlayerPacket.PosRot(dbl(k, "x"), dbl(k, "y"), dbl(k, "z"), flt(k, "yaw"), flt(k, "pitch"), on, hc);
            case "rot" -> new ServerboundMovePlayerPacket.Rot(flt(k, "yaw"), flt(k, "pitch"), on, hc);
            case "status" -> new ServerboundMovePlayerPacket.StatusOnly(on, hc);
            default -> throw new IllegalArgumentException("kind " + kind);
        };
    }

    /** The vehicle type of a case's `vehicle.type` (its registry name without the namespace). */
    static EntityType<?> vehicleType(String name) {
        return switch (name) {
            case "oak_boat" -> EntityTypes.OAK_BOAT;
            case "minecart" -> EntityTypes.MINECART;
            case "horse" -> EntityTypes.HORSE;
            case "llama" -> EntityTypes.LLAMA;
            case "pig" -> EntityTypes.PIG;
            case "strider" -> EntityTypes.STRIDER;
            case "camel" -> EntityTypes.CAMEL;
            case "happy_ghast" -> EntityTypes.HAPPY_GHAST;
            default -> throw new IllegalArgumentException("vehicle " + name);
        };
    }

    static Vec3 vec(JsonArray a) {
        return new Vec3(Double.parseDouble(a.get(0).getAsString()), Double.parseDouble(a.get(1).getAsString()),
            Double.parseDouble(a.get(2).getAsString()));
    }

    /** A `vmove` packet: `ServerboundMoveVehiclePacket` with the vehicle's claimed position and rotation. */
    static Packet<?> vehicleMove(JsonObject k) {
        return new ServerboundMoveVehiclePacket(PositionAndRotation.of(new Vec3(dbl(k, "x"), dbl(k, "y"), dbl(k, "z")), flt(k, "yaw"), flt(k, "pitch")),
            flag(k, "on"));
    }

    static String vehicleState(Entity v) {
        return "veh=" + VanillaCombatOracle.dhex(v.getX()) + "," + VanillaCombatOracle.dhex(v.getY()) + ","
            + VanillaCombatOracle.dhex(v.getZ()) + " von=" + (v.onGround() ? 1 : 0) + " vfall=" + VanillaCombatOracle.dhex(v.fallDistance)
            + " vvel=" + VanillaCombatOracle.dhex(v.getDeltaMovement().x) + "," + VanillaCombatOracle.dhex(v.getDeltaMovement().y) + ","
            + VanillaCombatOracle.dhex(v.getDeltaMovement().z);
    }

    /**
     * The synced entity data `Entity`'s constructor builds (`Entity`): a player allocated without its
     * constructor has none, and the riding path (`Entity.removePassenger` → `setPose`) writes to it. The accessors are
     * private to `Entity`, so they are read by reflection.
     */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static void initEntityData(Entity e) throws Exception {
        SynchedEntityData.Builder builder = new SynchedEntityData.Builder(e);
        String[] names = {"DATA_SHARED_FLAGS_ID", "DATA_AIR_SUPPLY_ID", "DATA_CUSTOM_NAME_VISIBLE", "DATA_CUSTOM_NAME",
            "DATA_SILENT", "DATA_NO_GRAVITY", "DATA_POSE", "DATA_TICKS_FROZEN"};
        Object[] values = {(byte) 0, 0, false, Optional.empty(), false, false, Pose.STANDING, 0};
        Method maxAir = Entity.class.getDeclaredMethod("getMaxAirSupply");
        maxAir.setAccessible(true);
        values[1] = maxAir.invoke(e);
        for (int i = 0; i < names.length; i++) {
            java.lang.reflect.Field f = Entity.class.getDeclaredField(names[i]);
            f.setAccessible(true);
            builder.define((net.minecraft.network.syncher.EntityDataAccessor) f.get(null), values[i]);
        }
        Method define = Entity.class.getDeclaredMethod("defineSynchedData", SynchedEntityData.Builder.class);
        define.setAccessible(true);
        define.invoke(e, builder);
        VanillaCombatOracle.setAny(e, "entityData", builder.build());
    }

    static String run(JsonObject c, JsonObject f) throws Exception {
        JsonArray start = c.getAsJsonArray("start");
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(f);
        // A live world's game time. A camel's pose time is `getGameTime() - LAST_POSE_CHANGE_TICK` (Camel) and
        // the probe's tick count is far past the 52-tick stand-up transition (Camel); the headless level starts
        // at 0, where a camel spawned at tick 0 is mid stand-up. 1000000 is past every transition.
        level.time = 1000000L;
        // The vehicle's chunk and the headless server, as VanillaEntityMoveOracle sets them: `Entity.checkInsideBlocks` reads
        // `getServer().debugSubscribers()` (Entity), and the chunk stub needs its height accessor (no fluid sections).
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.ChunkAccess.class, level.chunk, "levelHeightAccessor", level);
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.ChunkAccess.class, level.chunk, "sections",
            new net.minecraft.world.level.chunk.LevelChunkSection[0]);
        VanillaBlockUpdateOracle.set(net.minecraft.server.MinecraftServer.class, level.server, "debugSubscribers",
            VanillaBlockUpdateOracle.make(VanillaItemOracle.NoDebugSubscribers.class));
                level.server.allowFlightOn = flag(c, "allow_flight");

        Mover p = VanillaEnchantOracle.make(Mover.class);
        p.gamemode = c.get("gamemode").getAsInt();
        p.gliding = flag(c, "elytra");
        VanillaCombatOracle.setAny(p, "level", level);
        // `ServerPlayer.startRiding` ends with `getServer().getPlayerList().sendActiveEffects(…)`: the headless server has
        // no player list (its `getPlayerList` returns the `players` field), and `sendActiveEffects` reads none of its fields.
        VanillaCombatOracle.setAny(level.server, "players", VanillaEnchantOracle.make(NoPlayerList.class));
        initEntityData(p);
        p.setId(1);
        VanillaCombatOracle.setAny(p, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(p, "attributes", new AttributeMap(Player.createAttributes().build()));
        VanillaCombatOracle.setAny(p, "activeEffects", new HashMap<Holder<net.minecraft.world.effect.MobEffect>, net.minecraft.world.effect.MobEffectInstance>());
        VanillaCombatOracle.setAny(p, "abilities", new Abilities());
        VanillaCombatOracle.setAny(p, "equipment", new net.minecraft.world.entity.EntityEquipment());
        VanillaCombatOracle.setAny(p, "foodData", new net.minecraft.world.food.FoodData());
        VanillaCombatOracle.setAny(p, "movementThisTick", new java.util.ArrayDeque<Vec3>());
        VanillaCombatOracle.setAny(p, "interpolationHandler", net.minecraft.world.entity.InterpolationHandler.NO_OP);
        VanillaCombatOracle.setAny(p, "stuckSpeedMultiplier", Vec3.ZERO);
        VanillaCombatOracle.setAny(p, "lastKnownClientMovement", Vec3.ZERO);
        // 26.4's EntityFluidInteraction has only the no-arg constructor (it tracks the fluids it scans itself);
        // the field is inert here either way — Mover overrides updateFluidInteraction, so nothing ever calls it.
        VanillaCombatOracle.setAny(p, "fluidInteraction", new net.minecraft.world.entity.EntityFluidInteraction());
        VanillaCombatOracle.setAny(p, "server", level.server);
        VanillaEnchantOracle.set(net.minecraft.server.level.ServerLevel.class, level, "server", level.server);
        VanillaCombatOracle.setAny(p, "position", Vec3.ZERO);
        VanillaCombatOracle.setAny(p, "blockPosition", net.minecraft.core.BlockPos.ZERO);
        VanillaCombatOracle.setAny(p, "chunkPosition", new net.minecraft.world.level.ChunkPos(0, 0));
        VanillaCombatOracle.setAny(p, "levelCallback", net.minecraft.world.level.entity.EntityInLevelCallback.NULL);
        VanillaCombatOracle.setAny(p, "firstTick", false);
        VanillaCombatOracle.setAny(p, "mainSupportingBlockPos", Optional.empty());
        VanillaCombatOracle.setAny(p, "passengers", com.google.common.collect.ImmutableList.of());
        VanillaCombatOracle.setAny(p, "type", net.minecraft.world.entity.EntityTypes.PLAYER);
        p.setDeltaMovement(Vec3.ZERO);
        VanillaCombatOracle.setAny(p, "dimensions", p.gliding ? EntityDimensions.scalable(0.6F, 0.6F) : EntityDimensions.scalable(0.6F, 1.8F));
        p.setPos(Double.parseDouble(start.get(0).getAsString()), Double.parseDouble(start.get(1).getAsString()), Double.parseDouble(start.get(2).getAsString()));
        p.setYRot(flt(c, "yaw"));
        p.setXRot(flt(c, "pitch"));
        p.setOnGround(flag(c, "on_ground"));
        p.getAbilities().mayfly = p.gamemode != 0;
        // `Player.tick` sets `noPhysics = isSpectator()` (Player) in the doTick the oracle stubs.
        VanillaCombatOracle.setAny(p, "noPhysics", p.gamemode == 3);
        // The case's world border (centre and diameter); the default is the unbounded 59999968 border.
        JsonObject border = c.getAsJsonObject("border");
        net.minecraft.world.level.border.WorldBorder wb = new net.minecraft.world.level.border.WorldBorder();
        wb.setCenter(border.get("cx").getAsDouble(), border.get("cz").getAsDouble());
        wb.setSize(border.get("size").getAsDouble());
        VanillaCombatOracle.setAny(level, "border", wb);

        Listener l = VanillaEnchantOracle.make(Listener.class);
        l.events = new ArrayList<>();
        VanillaCombatOracle.setAny(l, "player", p);
        VanillaCombatOracle.setAny(l, "server", level.server);
        VanillaCombatOracle.setAny(l, "connection", VanillaEnchantOracle.make(net.minecraft.network.Connection.class));
        VanillaCombatOracle.setAny(p, "connection", l);
        Method tick = VanillaCombatOracle.method(ServerGamePacketListenerImpl.class, "tickPlayer");

        StringBuilder out = new StringBuilder();
        // A case with a `vehicle`: the vehicle is created on the headless level at its start and the player mounts it, so
        // `handleMoveVehicle` sees the vehicle as the root vehicle the player controls (`lastVehicle` is set by the first tick).
        Entity vehicle = null;
        if (c.has("vehicle")) {
            Tracking tracking = VanillaBlockUpdateOracle.make(Tracking.class);
            tracking.listener = l;
            VanillaCombatOracle.setAny(level.getChunkSource(), "chunkMap", tracking);
            JsonObject vj = c.getAsJsonObject("vehicle");
            vehicle = vehicleType(vj.get("type").getAsString()).create(level, EntitySpawnReason.LOAD);
            vehicle.setId(2);
            vehicle.setPos(vec(vj.getAsJsonArray("start")));
            vehicle.setDeltaMovement(vec(vj.getAsJsonArray("vel")));
            vehicle.setYRot(flt(vj, "yaw"));
            vehicle.setXRot(flt(vj, "pitch"));
            vehicle.setOnGround(flag(vj, "on_ground"));
            if (flag(vj, "driverless")) {
                // A live level holds the player in its entity store, so a riderless vehicle's tick sees him: `AbstractBoat.tick`
                // pushes the boat away from a pushable entity in its box (`AbstractBoat`, `Entity.push(Entity)`).
                // The oracle's `World.getEntities` returns only the entities a harness registers (VanillaBlockUpdateOracle.java).
                level.entities = new ArrayList<>(List.of(p));
                // A live player has a profile (the boat's push reads his scoreboard name through `Player.getGameProfile`).
                VanillaCombatOracle.setAny(p, "gameProfile", new com.mojang.authlib.GameProfile(java.util.UUID.nameUUIDFromBytes("MoveProbe".getBytes(java.nio.charset.StandardCharsets.UTF_8)), "MoveProbe"));
            } else if (!p.startRiding(vehicle, true, false)) {
                return "init mount refused\n";
            }
            // The mount's events: the seat teleport `ServerPlayer.startRiding` sends the rider.
            String mountEvents = l.events.isEmpty() ? "ok" : String.join(" ; ", l.events);
            l.events.clear();
            out.append("init ").append(mountEvents).append(" | ").append(state(p)).append(" | ").append(vehicleState(vehicle)).append('\n');
        }
        int index = 0;
        for (JsonElement e : c.getAsJsonArray("packets")) {
            JsonObject k = e.getAsJsonObject();
            l.events.clear();
            String head;
            String kind = k.get("kind").getAsString();
            if (kind.equals("tick")) {
                // The client's tick end (ClientTickEnd resets the per-tick flags), then the server's tick of the player.
                l.handleClientTickEnd(ServerboundClientTickEndPacket.INSTANCE);
                tick.setAccessible(true);
                tick.invoke(l);
                head = "t" + index;
            } else if (kind.equals("vtick")) {
                // `ServerLevel.tickNonPassenger` (ServerLevel) of the riderless vehicle: commonTick, then tick.
                try {
                    vehicle.commonTick();
                    vehicle.tick();
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    StringBuilder where = new StringBuilder();
                    for (int i = 0; i < Math.min(3, root.getStackTrace().length); i++) where.append(" at ").append(root.getStackTrace()[i]);
                    l.events.add("oracle error " + root + where);
                }
                head = "w" + index;
            } else if (kind.equals("vmove") || kind.equals("dismount") || kind.equals("remount")) {
                // `vmove` is `handleMoveVehicle`; `dismount` and `remount` are the rider leaving and boarding again.
                try {
                    if (kind.equals("vmove")) {
                        l.handleMoveVehicle((ServerboundMoveVehiclePacket) vehicleMove(k));
                    } else if (kind.equals("dismount")) {
                        p.stopRiding();
                    } else {
                        p.startRiding(vehicle, true, false);
                    }
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    StringBuilder where = new StringBuilder();
                    for (int i = 0; i < Math.min(3, root.getStackTrace().length); i++) where.append(" at ").append(root.getStackTrace()[i]);
                    l.events.add("oracle error " + root + where);
                }
                head = kind.substring(0, 1) + index;
            } else {
                try {
                    l.handleMovePlayer((ServerboundMovePlayerPacket) move(k));
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    StringBuilder where = new StringBuilder();
                    for (int i = 0; i < Math.min(3, root.getStackTrace().length); i++) where.append(" at ").append(root.getStackTrace()[i]);
                    l.events.add("oracle error " + root + where);
                }
                head = "p" + index;
            }
            out.append(head).append(' ').append(l.events.isEmpty() ? "ok" : String.join(" ; ", l.events))
                .append(" | ").append(state(p));
            if (vehicle != null) {
                out.append(" | ").append(vehicleState(vehicle));
            }
            out.append('\n');
            // No later packets can be delivered over a closed connection.
            if (l.disconnected) break;
            index++;
        }
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        Path resources = Path.of(args[0]);
        ParityData.init();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.unsafe = VanillaEnchantOracle.unsafe;
        VanillaBlockUpdateOracle.allocate = VanillaEnchantOracle.allocate;
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                JsonObject f = new JsonObject();
                f.addProperty("seed", 1);
                JsonArray cells = new JsonArray();
                for (JsonElement ce : c.getAsJsonArray("cells")) {
                    JsonObject cell = ce.getAsJsonObject();
                    var s = VanillaFallOracle.state(cell);
                    JsonArray at = cell.getAsJsonArray("at");
                    cells.add(new JsonArray());
                    JsonArray row = cells.get(cells.size() - 1).getAsJsonArray();
                    row.add(at.get(0));
                    row.add(at.get(1));
                    row.add(at.get(2));
                    row.add(net.minecraft.world.level.block.Block.getId(s));
                }
                f.add("cells", cells);
                try {
                    out.print(run(c, f));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
