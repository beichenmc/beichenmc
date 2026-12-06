// Entity movement packets for the entity-sync differential harness (tools/parity/test_entity_sync_parity.py). One case
// is one entity trajectory. The entity is built by its EntityType on the headless ServerLevel of
// VanillaBlockUpdateOracle, so vanilla's constructors run unchanged, and each tick the case sets position, rotations,
// head yaw, velocity, on-ground, the sync flags, the collision flags, the riding state and an interpolation movement,
// then runs vanilla's own ServerEntity.sendChanges. Every packet it broadcasts is printed as its wire body (the
// packet's own STREAM_CODEC, without the packet id) under a short name, so the Rust side can be diffed byte for byte.
//
// Input per line: {"type": "minecraft:zombie", "init": S, "ticks": [S, ...]} where S is
// {x,y,z,yrot,xrot,yhead,og,dx,dy,dz, sync?, needs_sync?, ride?, hc?, vc?, sv?, mv?: [x,y,z]}; `sync` sets
// Entity.syncPosition, `sv` sets Entity.syncVelocity (a hurt: the velocity tail of this pass), `mv` is one
// Entity.recordMovement(MoverType.PLAYER, mv) call, `ride` puts the entity on a
// vehicle for the tick.
//
// Output: `consts ui=<interval|never> td=<trackDeltas>`, then per tick `t<N> <Name> <hex body>` for each packet, or
// `t<N> none`. Name is one of Pos, PosRot, Rot, Sync, Motion, Head, or the Java class name for anything else.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import io.netty.buffer.Unpooled;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.core.RegistryAccess;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.network.codec.StreamCodec;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.game.ClientGamePacketListener;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerEntity;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.MoverType;
import net.minecraft.world.entity.UpdateInterval;
import net.minecraft.world.phys.Vec3;

public final class VanillaEntitySyncOracle {
    private VanillaEntitySyncOracle() {
    }

    static EntityType<?> typeOf(String name) {
        return switch (name) {
            case "minecraft:zombie" -> EntityTypes.ZOMBIE;
            case "minecraft:skeleton" -> EntityTypes.SKELETON;
            case "minecraft:item" -> EntityTypes.ITEM;
            case "minecraft:arrow" -> EntityTypes.ARROW;
            case "minecraft:oak_boat" -> EntityTypes.OAK_BOAT;
            case "minecraft:area_effect_cloud" -> EntityTypes.AREA_EFFECT_CLOUD;
            case "minecraft:player" -> EntityTypes.PLAYER;
            default -> throw new IllegalArgumentException("type " + name);
        };
    }

    static String shortName(Packet<?> packet) {
        return switch (packet.getClass().getSimpleName()) {
            case "Pos" -> "Pos";
            case "PosRot" -> "PosRot";
            case "Rot" -> "Rot";
            case "ClientboundEntityPositionSyncPacket" -> "Sync";
            case "ClientboundSetEntityMotionPacket" -> "Motion";
            case "ClientboundRotateHeadPacket" -> "Head";
            default -> packet.getClass().getSimpleName();
        };
    }

    /** The packet's wire body: its own STREAM_CODEC, which writes the fields without the packet id. */
    static String body(Packet<?> packet) throws Exception {
        StreamCodec codec = (StreamCodec) packet.getClass().getField("STREAM_CODEC").get(null);
        RegistryFriendlyByteBuf buf = new RegistryFriendlyByteBuf(Unpooled.buffer(), RegistryAccess.EMPTY);
        codec.encode(buf, packet);
        byte[] bytes = new byte[buf.readableBytes()];
        buf.readBytes(bytes);
        StringBuilder hex = new StringBuilder(bytes.length * 2);
        for (byte b : bytes) {
            hex.append(String.format("%02x", b & 0xff));
        }
        return hex.toString();
    }

    static double d(JsonObject s, String key) {
        return s.get(key).getAsDouble();
    }

    static float f(JsonObject s, String key) {
        return s.get(key).getAsFloat();
    }

    static boolean flag(JsonObject s, String key) {
        return s.has(key) && s.get(key).getAsBoolean();
    }

    static void applyState(Entity e, JsonObject s) throws Exception {
        e.setPos(d(s, "x"), d(s, "y"), d(s, "z"));
        // Entity.setRot is protected: it stores yRot % 360 and xRot % 360 (Entity).
        var setRot = Entity.class.getDeclaredMethod("setRot", float.class, float.class);
        setRot.setAccessible(true);
        setRot.invoke(e, f(s, "yrot"), f(s, "xrot"));
        e.setYHeadRot(f(s, "yhead"));
        e.setOnGround(s.get("og").getAsBoolean());
        e.setDeltaMovement(new Vec3(d(s, "dx"), d(s, "dy"), d(s, "dz")));
        e.syncPosition = flag(s, "sync");
        e.needsSync = flag(s, "needs_sync");
        e.horizontalCollision = flag(s, "hc");
        e.verticalCollision = flag(s, "vc");
    }

    static void setSharedFlag(Entity e, int bit, boolean on) throws Exception {
        var method = Entity.class.getDeclaredMethod("setSharedFlag", int.class, boolean.class);
        method.setAccessible(true);
        method.invoke(e, bit, on);
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        EntityType<?> type = typeOf(c.get("type").getAsString());
        // EntityTypes.PLAYER has no factory, so a ServerPlayer cannot be built headless. A player's trajectory runs on a
        // zombie body instead: a LivingEntity with the stepped tracker, as a player has, under the player's own update
        // interval and trackDeltas (read from EntityTypes.PLAYER below).
        EntityType<?> body = type == EntityTypes.PLAYER ? EntityTypes.ZOMBIE : type;
        Entity entity = body.create(level, EntitySpawnReason.LOAD);
        if (entity == null) {
            return "error create";
        }
        // The Rust side numbers the entity 1000; `Entity.id` is written into every packet body.
        VanillaBlockUpdateOracle.set(Entity.class, entity, "id", 1000);
        Entity vehicle = EntityTypes.ZOMBIE.create(level, EntitySpawnReason.LOAD);
        UpdateInterval interval = type.hasUpdateInterval() ? UpdateInterval.periodic(type.updateInterval()) : UpdateInterval.NEVER;
        StringBuilder out = new StringBuilder();
        out.append("consts ui=").append(type.hasUpdateInterval() ? String.valueOf(type.updateInterval()) : "never")
            .append(" td=").append(type.trackDeltas()).append('\n');

        List<String> sent = new ArrayList<>();
        ServerEntity.Synchronizer sync = new ServerEntity.Synchronizer() {
            @Override
            public void sendToTrackingPlayers(Packet<? super ClientGamePacketListener> packet) {
                record(packet);
            }

            @Override
            public void sendToTrackingPlayersAndSelf(Packet<? super ClientGamePacketListener> packet) {
                record(packet);
            }

            @Override
            public void sendToTrackingPlayersFiltered(Packet<? super ClientGamePacketListener> packet, java.util.function.Predicate<ServerPlayer> predicate) {
                record(packet);
            }

            private void record(Packet<?> packet) {
                try {
                    sent.add(shortName(packet) + " " + body(packet));
                } catch (Exception error) {
                    sent.add("error " + error);
                }
            }
        };

        applyState(entity, c.getAsJsonObject("init"));
        // Metadata is outside this harness (the Rust side diffs movement packets only): the values the constructor
        // set are dropped from the dirty set so the first tick sends no SetEntityData.
        if (c.getAsJsonObject("init").has("fly")) {
            // LivingEntity.isFallFlying reads shared flag 7 (LivingEntity).
            var setFlag = Entity.class.getDeclaredMethod("setSharedFlag", int.class, boolean.class);
            setFlag.setAccessible(true);
            setFlag.invoke(entity, 7, true);
        }
        entity.getEntityData().packDirty();
        ServerEntity tracker = new ServerEntity(level, entity, interval, type.trackDeltas(), sync);
        int index = 0;
        for (var element : c.getAsJsonArray("ticks")) {
            JsonObject s = element.getAsJsonObject();
            applyState(entity, s);
            // `Entity.markHurt` sets the public `syncVelocity` flag (Entity) before this tick's pass.
            entity.syncVelocity = flag(s, "sv");
            if (s.has("fly") || s.has("sn")) {
                // Gliding (shared flag 7, LivingEntity.isFallFlying) and sneaking (shared flag 1). Neither changes a
                // movement packet; the metadata they dirty is outside this harness, so it is cleared.
                if (s.has("fly")) {
                    setSharedFlag(entity, 7, flag(s, "fly"));
                }
                if (s.has("sn")) {
                    setSharedFlag(entity, 1, flag(s, "sn"));
                }
                entity.getEntityData().packDirty();
            }
            VanillaBlockUpdateOracle.set(Entity.class, entity, "vehicle", s.has("ride") && s.get("ride").getAsBoolean() ? vehicle : null);
            if (s.has("mv")) {
                var mv = s.getAsJsonArray("mv");
                entity.recordMovement(MoverType.PLAYER, new Vec3(mv.get(0).getAsDouble(), mv.get(1).getAsDouble(), mv.get(2).getAsDouble()));
            }
            sent.clear();
            tracker.sendChanges();
            if (sent.isEmpty()) {
                out.append("t").append(index).append(" none\n");
            }
            for (String line : sent) {
                out.append("t").append(index).append(' ').append(line).append('\n');
            }
            index++;
        }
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
        VanillaBlockUpdateOracle.unsafe = VanillaEnchantOracle.unsafe;
        VanillaBlockUpdateOracle.allocate = VanillaEnchantOracle.allocate;
        Path resources = Path.of(args[0]);
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = net.minecraft.util.RandomSource.create(4L);
        VanillaEnchantOracle.set(net.minecraft.world.level.Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.print(run(level, c));
                } catch (Throwable error) {
                    out.println("error " + error);
                }
            }
        }
    }
}
