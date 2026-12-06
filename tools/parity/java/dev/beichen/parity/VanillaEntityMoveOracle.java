// Vanilla Entity.move for the entity-move differential harness (tools/parity/test_entity_move_parity.py): the real
// `Entity.move(MoverType.SELF, delta)` (Entity) for a zombie, a player-sized living entity (a blaze, 0.6 x
// 1.8), an item, an oak boat and a firework rocket, on the VanillaBlockUpdateOracle level with a real WorldBorder (static,
// or mid-lerp after `elapsed` ticks). Each case is one entity history of `deltas` moves, the entity state carried from
// tick to tick the way the server carries it. Per tick: position, delta movement, the collision flags, onGround and the
// fall distance, every double as the 16 hex digits of its IEEE bits. The `params` line reads the gravity, air drag,
// step height and box the entity type gives (`getGravity`, `getAirDrag`, `maxUpStep`, the bounding box width and height),
// so a constant the Rust side gets wrong shows up before any move does.
//
// Out of scope (the Rust probe mirrors the same cut): the player's edge back-off (`Player.maybeBackOffFromEdge` needs a
// Player), sneaking, and fluid interaction (`updateFluidInteraction` runs outside `Entity.move`, so water here is only the
// block an entity stands in or falls through). Each tick runs `setOldPosAndRot` (the tick's start, `baseTick`) and then
// `applyEffectsFromBlocks` after the move (Entity, called from `LivingEntity.travel`'s tick, LivingEntity),
// so honey's `entityInside` slide and fall reset apply. The damage a fall deals is not simulated: `causeFallDamage` is
// overridden to return false, which `Entity.move` does not read; the fall distance it resets is still reset by `checkFallDamage`.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Map;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.MoverType;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.entity.monster.Blaze;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.projectile.FireworkRocketEntity;
import net.minecraft.world.entity.vehicle.boat.Boat;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.Property;
import net.minecraft.world.level.border.WorldBorder;
import net.minecraft.world.level.chunk.ChunkAccess;
import net.minecraft.world.level.chunk.LevelChunkSection;
import net.minecraft.world.phys.Vec3;

public final class VanillaEntityMoveOracle {
    /** A zombie whose fall damage is not simulated: `Entity.move` never reads what the damage did. */
    static final class ZombieMover extends Zombie {
        ZombieMover(VanillaBlockUpdateOracle.World level) {
            super(EntityTypes.ZOMBIE, level);
        }

        @Override
        public boolean causeFallDamage(double fallDistance, float damageModifier, DamageSource source) {
            return false;
        }
    }

    /** A living entity with the player's box (0.6 x 1.8) and no fall damage; the blaze is the nearest vanilla type. */
    static final class BlazeMover extends Blaze {
        BlazeMover(VanillaBlockUpdateOracle.World level) {
            super(EntityTypes.BLAZE, level);
        }

        @Override
        public boolean causeFallDamage(double fallDistance, float damageModifier, DamageSource source) {
            return false;
        }
    }

    static String bits(double v) {
        return String.format("%016x", Double.doubleToRawLongBits(v));
    }

    static double d(JsonObject o, String key) {
        return o.get(key).getAsDouble();
    }

    static Vec3 vec(JsonElement e) {
        JsonArray a = e.getAsJsonArray();
        return new Vec3(a.get(0).getAsDouble(), a.get(1).getAsDouble(), a.get(2).getAsDouble());
    }

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        f.set(target, value);
    }

    static Object get(Class<?> owner, Object target, String name) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        return f.get(target);
    }

    static boolean flag(Entity e, String name) throws Exception {
        return (boolean) get(Entity.class, e, name);
    }

    /** `Entity.applyEffectsFromBlocks()` (Entity), protected: the block effects of the tick after its move. */
    static void applyEffectsFromBlocks(Entity e) throws Exception {
        Method m = Entity.class.getDeclaredMethod("applyEffectsFromBlocks");
        m.setAccessible(true);
        m.invoke(e);
    }

    static double airDrag(Entity e) throws Exception {
        Method m = Entity.class.getDeclaredMethod("getAirDrag");
        m.setAccessible(true);
        return (float) m.invoke(e);
    }

    /** A block state from a registry name and its `Properties` map (the Rust side's `state_from_name_and_props`). */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static BlockState state(String name, JsonObject props) {
        Block block = BuiltInRegistries.BLOCK.getOrThrow(ResourceKey.create(Registries.BLOCK, Identifier.parse(name))).value();
        BlockState s = block.defaultBlockState();
        if (props != null) {
            for (Map.Entry<String, JsonElement> e : props.entrySet()) {
                Property p = block.getStateDefinition().getProperty(e.getKey());
                s = s.setValue(p, (Comparable) p.getValue(e.getValue().getAsString()).orElseThrow());
            }
        }
        return s;
    }

    static WorldBorder border(JsonObject b) {
        WorldBorder border = new WorldBorder();
        border.setCenter(d(b, "center_x"), d(b, "center_z"));
        if (b.has("lerp") && !b.get("lerp").isJsonNull()) {
            JsonObject lerp = b.getAsJsonObject("lerp");
            border.setSize(d(lerp, "from"));
            border.lerpSizeBetween(d(lerp, "from"), d(lerp, "to"), lerp.get("duration").getAsLong(), 0L);
            for (long i = lerp.get("elapsed").getAsLong(); i > 0; i--) {
                border.tick();
            }
        } else {
            border.setSize(d(b, "size"));
        }
        return border;
    }

    static Entity entity(String kind, VanillaBlockUpdateOracle.World level) {
        return switch (kind) {
            case "zombie" -> new ZombieMover(level);
            case "blaze" -> new BlazeMover(level);
            case "item" -> new ItemEntity(EntityTypes.ITEM, level);
            case "boat" -> new Boat(EntityTypes.OAK_BOAT, level, () -> Items.OAK_BOAT);
            case "firework" -> new FireworkRocketEntity(EntityTypes.FIREWORK_ROCKET, level);
            default -> throw new IllegalArgumentException("entity kind " + kind);
        };
    }

    static void run(JsonObject c, StringBuilder out) throws Exception {
        JsonObject world = new JsonObject();
        world.addProperty("seed", 1L);
        world.add("cells", new JsonArray());
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(world);
        // The chunk stub is allocated without its constructor: `LivingEntity.checkFallDamage` reads the section index
        // through the height accessor, and `EntityFluidInteraction` scans `getSections()`. These cases place no fluid,
        // so an empty section array is the chunk with no fluid sections.
        set(ChunkAccess.class, level.chunk, "levelHeightAccessor", level);
        set(ChunkAccess.class, level.chunk, "sections", new LevelChunkSection[0]);
        // `Entity.checkInsideBlocks` reads `serverLevel.getServer().debugSubscribers()` on every move (Entity);
        // the headless server has no subscribers, as in VanillaItemOracle.
        VanillaBlockUpdateOracle.set(net.minecraft.server.MinecraftServer.class, level.server, "debugSubscribers",
            VanillaBlockUpdateOracle.make(VanillaItemOracle.NoDebugSubscribers.class));
        if (c.has("blocks")) {
            for (JsonElement el : c.getAsJsonArray("blocks")) {
                JsonArray a = el.getAsJsonArray();
                BlockPos pos = new BlockPos(a.get(0).getAsInt(), a.get(1).getAsInt(), a.get(2).getAsInt());
                JsonObject props = a.size() > 4 ? a.get(4).getAsJsonObject() : null;
                level.cells.put(pos, state(a.get(3).getAsString(), props));
            }
        }
        level.border = border(c.getAsJsonObject("border"));

        Entity e = entity(c.get("entity").getAsString(), level);
        Vec3 start = vec(c.get("pos"));
        e.setPos(start.x, start.y, start.z);
        e.setDeltaMovement(vec(c.get("vel")));
        // The state a running server holds before the first move: no supporting block tracked yet.
        set(Entity.class, e, "onGround", c.get("on_ground").getAsBoolean());
        e.fallDistance = c.get("fall").getAsDouble();
        if (c.has("no_physics") && c.get("no_physics").getAsBoolean()) {
            e.noPhysics = true;
        }
        if (c.has("stuck")) {
            // What cobweb, a sweet berry bush or powder snow hands the entity in `entityInside`: the speed multiplier for
            // the next move, and the fall distance reset (`Entity.makeStuckInBlock`, Entity).
            e.makeStuckInBlock(Blocks.COBWEB.defaultBlockState(), vec(c.get("stuck")));
        }

        out.append("params g=").append(bits(e.getGravity()))
            .append(" drag=").append(bits(airDrag(e)))
            .append(" step=").append(bits(e.maxUpStep()))
            .append(" w=").append(bits(e.getBbWidth()))
            .append(" h=").append(bits(e.getBbHeight())).append('\n');
        int tick = 0;
        for (JsonElement el : c.getAsJsonArray("deltas")) {
            Vec3 delta = vec(el);
            e.setOldPosAndRot();
            e.move(MoverType.SELF, delta);
            applyEffectsFromBlocks(e);
            Vec3 pos = e.position();
            Vec3 vel = e.getDeltaMovement();
            out.append("t").append(tick++)
                .append(" pos=").append(bits(pos.x)).append(',').append(bits(pos.y)).append(',').append(bits(pos.z))
                .append(" vel=").append(bits(vel.x)).append(',').append(bits(vel.y)).append(',').append(bits(vel.z))
                .append(" hc=").append(flag(e, "horizontalCollision") ? 1 : 0)
                .append(" vc=").append(flag(e, "verticalCollision") ? 1 : 0)
                .append(" vb=").append(flag(e, "verticalCollisionBelow") ? 1 : 0)
                .append(" og=").append(e.onGround() ? 1 : 0)
                .append(" fall=").append(bits(e.fallDistance)).append('\n');
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        Path resources = Path.of(args[0]);
        ParityData.init();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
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
