// derived from horizon-rust/horizon mods/horizon/src/test/java/dev/horizonlab/parity/VanillaLootFillOracle.java
// and mods/horizon/src/test/java/dev/horizonlab/parity/VanillaEntityDeathLootOracle.java at afa7e36, MIT
// adapted for BeichenMC: package dev.beichen.parity, the ParityData fixtures and the
// VanillaBlockUpdateOracle World/Server stand-ins (the block-update harness's fake level and server
// instead of Horizon's Unsafe-injected DedicatedServer), JSONL cases, and one oracle covering every
// loot group — block drops, entity death loot, container fill, fishing and arbitrary named tables —
// where Horizon had one oracle per group.
package dev.beichen.parity;

import com.google.gson.*;
import com.mojang.authlib.GameProfile;
import com.mojang.serialization.JsonOps;
import java.io.PrintWriter;
import java.lang.reflect.*;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.component.DataComponentType;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.RegistryOps;
import net.minecraft.resources.ResourceKey;
import net.minecraft.util.RandomSource;
import net.minecraft.util.context.ContextKeySet;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.*;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.animal.sheep.Sheep;
import net.minecraft.world.entity.monster.PatrollingMonster;
import net.minecraft.world.entity.monster.cubemob.AbstractCubeMob;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.entity.projectile.FishingHook;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.storage.loot.LootParams;
import net.minecraft.world.level.storage.loot.LootTable;
import net.minecraft.world.level.storage.loot.parameters.LootContextParamSets;
import net.minecraft.world.level.storage.loot.parameters.LootContextParams;
import net.minecraft.world.phys.Vec3;

/**
 * Loot-table evaluation oracle. One case per JSONL line:
 *
 *   {"group": "block",   "state": {codec}, "tool": spec, "breaker": spec, "explosion": r}
 *   {"group": "entity",  "victim": spec, "source": spec, "attacker"/"direct"/"player" refs}
 *   {"group": "chest",   "table": name, ["player": spec]}
 *   {"group": "fishing", "rod": spec, "luck": int, "player_luck": f, "open_water": b}
 *   {"group": "table",   "table": name, ...context params as above...}
 *
 * plus `"seed"` (the loot-table seed: non-zero → `RandomSource.create`, zero → the table's declared
 * `random_sequence` through `RandomSequences.get(key, world_seed)` — every 26.3 table declares one —
 * else the level random), `"world_seed"` (the server `worldGenSettings` seed, default 0) and
 * `"level_seed"` (the level random, default 0).
 *
 * Output per case: `case N` then `drop <canon>` per stack in `getRandomItems` order, or
 * `fill <slot> <canon>` for the chest path (`LootTable.fill` into a 27-slot container). Errors print
 * `oracle error <message>`; the probe prints `error <message>` instead, so a case where only one
 * side fails counts as a mismatch.
 */
public final class VanillaLootOracle {
    static Object unsafe;
    static Method allocate, putObject, objectFieldOffset, setSharedFlag;
    static RegistryOps<JsonElement> jsonOps;

    @SuppressWarnings("unchecked")
    static <T> T make(Class<T> type) throws Exception {
        return (T) allocate.invoke(unsafe, type);
    }

    static void put(Object target, Class<?> owner, String field, Object value) throws Exception {
        Field f = owner.getDeclaredField(field);
        long off = (long) objectFieldOffset.invoke(unsafe, f);
        putObject.invoke(unsafe, target, off, value);
    }

    /** `ContextKeySet.allowed()` — package-private in 26.3. */
    @SuppressWarnings("unchecked")
    static Set<net.minecraft.util.context.ContextKey<?>> allowed(ContextKeySet set) throws Exception {
        Field f = ContextKeySet.class.getDeclaredField("allowed");
        f.setAccessible(true);
        return (Set<net.minecraft.util.context.ContextKey<?>>) f.get(set);
    }

    /** `StructureManager` with no structures: `LocationCheck` sees no structure start. */
    static final class NoStructures extends net.minecraft.world.level.StructureManager {
        NoStructures() { super(null, null, null); }
        @Override public net.minecraft.world.level.levelgen.structure.StructureStart getStructureAt(final BlockPos pos,
            final net.minecraft.core.HolderSet<net.minecraft.world.level.levelgen.structure.Structure> structures) {
            // 26.4 deleted StructureStart.INVALID_START: PiecesContainer now
            // requires at least one piece (probed: List.of() throws), and a
            // null-container start NPEs in getPieces(), so absence is null.
            return null;
        }
    }

    /** A chunk generator with no structure sets: `findNearestMapStructure` finds nothing, so explorer maps stay unchanged. */
    static final class NoStructureGenerator extends net.minecraft.world.level.levelgen.FlatLevelSource {
        NoStructureGenerator() { super((net.minecraft.world.level.levelgen.flat.FlatLevelGeneratorSettings) null); }
        @Override public com.mojang.datafixers.util.Pair<BlockPos, net.minecraft.core.Holder<net.minecraft.world.level.levelgen.structure.Structure>> findNearestMapStructure(
            final net.minecraft.server.level.ServerLevel level, final net.minecraft.core.HolderSet<net.minecraft.world.level.levelgen.structure.Structure> wanted,
            final BlockPos pos, final int radius, final boolean createReference) {
            return null;
        }
    }

    /** `Raids` with no raid: `getNearbyRaid` is null everywhere. */
    static final class NoRaids extends net.minecraft.world.entity.raid.Raids {
        NoRaids() { super(); }
        @Override public net.minecraft.world.entity.raid.Raid getNearbyRaid(final BlockPos pos, final int maxDistSqr) {
            return null;
        }
    }

    /** A `Player` good enough for LAST_DAMAGE_PLAYER/THIS_ENTITY (Horizon's `OraclePlayer`). */
    static final class OraclePlayer extends Player {
        OraclePlayer(Level level) {
            super(level, new GameProfile(new UUID(1L, 2L), "oracle"));
        }
        @Override public GameType gameMode() { return GameType.SURVIVAL; }
        @Override public net.minecraft.world.item.component.ResolvableProfile getProfile() {
            return net.minecraft.world.item.component.ResolvableProfile.createResolved(this.getGameProfile());
        }
    }

    // ------------------------------------------------------------------
    // Case specs
    // ------------------------------------------------------------------

    /** `c[key]` as an object, or null when absent/not an object. */
    static JsonObject obj(JsonObject c, String key) {
        return c.has(key) && c.get(key).isJsonObject() ? c.getAsJsonObject(key) : null;
    }

    static long seedOf(JsonObject c, String key, long fallback) {
        return c.has(key) ? c.get(key).getAsLong() : fallback;
    }

    /** `{"id": item, "count": n, "ench": {name: level}}` → a stack (`ItemStack.enchant`, names sorted). */
    static ItemStack stack(JsonObject spec) throws Exception {
        if (spec == null || !spec.has("id")) return ItemStack.EMPTY;
        var item = BuiltInRegistries.ITEM.getValue(Identifier.parse(spec.get("id").getAsString()));
        if (item == null) throw new IllegalArgumentException("item " + spec.get("id"));
        ItemStack out = new ItemStack(item, spec.has("count") ? spec.get("count").getAsInt() : 1);
        var ench = obj(spec, "ench");
        if (ench != null) {
            for (String name : new TreeSet<>(ench.keySet())) {
                var holder = ParityData.lookup.lookupOrThrow(Registries.ENCHANTMENT)
                    .getOrThrow(ResourceKey.create(Registries.ENCHANTMENT, Identifier.parse(name)));
                out.enchant(holder, ench.get(name).getAsInt());
            }
        }
        return out;
    }

    /** A real entity of `spec.type` on the level, with the spec's flags/equipment/components applied. */
    static Entity spawn(VanillaBlockUpdateOracle.World world, JsonObject spec) throws Exception {
        if (spec == null) return null;
        Entity e;
        boolean playerSpec = spec.has("player") || (spec.has("type") && spec.get("type").getAsString().equals("minecraft:player"));
        if (playerSpec) {
            e = new OraclePlayer(world);
        } else {
            var type = BuiltInRegistries.ENTITY_TYPE.getValue(Identifier.parse(spec.get("type").getAsString()));
            if (type == null) throw new IllegalArgumentException("entity type " + spec.get("type"));
            e = type.create(world, EntitySpawnReason.LOAD);
            if (e == null) throw new IllegalArgumentException("cannot create " + spec.get("type"));
        }
        apply(world, e, spec);
        if (world.entities != null) world.entities.add(e);
        return e;
    }

    /** The spec's entity state: flags, equipment, components, vehicle, loot seed. */
    static void apply(VanillaBlockUpdateOracle.World world, Entity e, JsonObject spec) throws Exception {
        e.setPos(spec.has("x") ? spec.get("x").getAsDouble() : 0.5,
                 spec.has("y") ? spec.get("y").getAsDouble() : 64.0,
                 spec.has("z") ? spec.get("z").getAsDouble() : 0.5);
        if (spec.has("on_fire") && spec.get("on_fire").getAsBoolean()) e.igniteForTicks(60);
        if (spec.has("on_ground")) e.setOnGround(spec.get("on_ground").getAsBoolean());
        if (spec.has("sneaking")) e.setShiftKeyDown(spec.get("sneaking").getAsBoolean());
        if (spec.has("sprinting")) e.setSprinting(spec.get("sprinting").getAsBoolean());
        if (spec.has("swimming")) e.setSwimming(spec.get("swimming").getAsBoolean());
        if (spec.has("fall_flying") && spec.get("fall_flying").getAsBoolean()) {
            if (e instanceof Player player) player.startFallFlying();
            else setSharedFlag.invoke(e, 7, true);
        }
        if (e instanceof Mob mob && spec.has("baby")) mob.setBaby(spec.get("baby").getAsBoolean());
        if (e instanceof Sheep sheep && spec.has("sheared")) sheep.setSheared(spec.get("sheared").getAsBoolean());
        if (e instanceof AbstractCubeMob cube && spec.has("size")) cube.setSize(spec.get("size").getAsInt(), false);
        if (e instanceof PatrollingMonster patrol && spec.has("captain") && spec.get("captain").getAsBoolean())
            patrol.setPatrolLeader(true);
        if (spec.has("luck") && e instanceof LivingEntity living) {
            var attribute = living.getAttribute(Attributes.LUCK);
            if (attribute != null) attribute.setBaseValue(spec.get("luck").getAsDouble());
        }
        if (spec.has("loot_seed") && e instanceof Mob mob)
            put(mob, Mob.class, "lootTableSeed", spec.get("loot_seed").getAsLong());
        var equipment = obj(spec, "equipment");
        if (equipment != null && e instanceof LivingEntity living) {
            for (String name : equipment.keySet()) {
                living.setItemSlot(slot(name), stack(equipment.getAsJsonObject(name)));
            }
        }
        var components = obj(spec, "components");
        if (components != null) {
            for (String name : components.keySet()) {
                @SuppressWarnings("unchecked")
                DataComponentType<Object> type = (DataComponentType<Object>) BuiltInRegistries.DATA_COMPONENT_TYPE
                    .getValue(Identifier.parse(name));
                if (type == null) throw new IllegalArgumentException("component " + name);
                Object value = type.codec().parse(jsonOps, components.get(name)).getOrThrow();
                e.setComponent(type, value);
            }
        }
        var vehicle = obj(spec, "vehicle");
        if (vehicle != null) {
            Entity ridden = spawn(world, vehicle);
            if (ridden != null) e.startRiding(ridden);
        }
    }

    static EquipmentSlot slot(String name) {
        return switch (name) {
            case "mainhand" -> EquipmentSlot.MAINHAND;
            case "offhand" -> EquipmentSlot.OFFHAND;
            case "feet" -> EquipmentSlot.FEET;
            case "legs" -> EquipmentSlot.LEGS;
            case "chest" -> EquipmentSlot.CHEST;
            case "head" -> EquipmentSlot.HEAD;
            case "body" -> EquipmentSlot.BODY;
            case "saddle" -> EquipmentSlot.SADDLE;
            default -> throw new IllegalArgumentException("slot " + name);
        };
    }

    /** `source` spec: `{"type": damage-type, "entity": ref, "direct": ref}` (`DamageSource(type, direct, causing)`). */
    static DamageSource damage(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        JsonObject spec = obj(c, "source");
        String name = spec != null && spec.has("type") ? spec.get("type").getAsString() : "minecraft:generic";
        var holder = ParityData.lookup.lookupOrThrow(Registries.DAMAGE_TYPE)
            .getOrThrow(ResourceKey.create(Registries.DAMAGE_TYPE, Identifier.parse(name)));
        Entity causing = ref(world, c, spec == null ? null : spec.get("entity"));
        Entity direct = spec != null && spec.has("direct") ? ref(world, c, spec.get("direct")) : causing;
        return new DamageSource(holder, direct, causing);
    }

    /** An entity reference inside `source`: `"attacker"`, `"player"`, or an inline spec. */
    static Entity ref(VanillaBlockUpdateOracle.World world, JsonObject c, JsonElement ref) throws Exception {
        if (ref == null || ref.isJsonNull()) return null;
        if (ref.isJsonPrimitive()) {
            return switch (ref.getAsString()) {
                case "attacker" -> spawn(world, obj(c, "attacker"));
                case "player" -> spawn(world, obj(c, "player"));
                default -> null;
            };
        }
        return spawn(world, ref.getAsJsonObject());
    }

    // ------------------------------------------------------------------
    // Modes
    // ------------------------------------------------------------------

    /** `Block.getDrops(state, level, pos, blockEntity, breaker, tool)` (`Block`), plus the
        explosion path (`BlockBehaviour.onExplosionHit` → `dropFromExplosionLootTable`: TOOL empty,
        EXPLOSION_RADIUS set, no THIS_ENTITY, `getExplosionRadius` float). */
    static List<String> dropsBlock(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        BlockState state = BlockState.CODEC.parse(jsonOps, c.get("state")).getOrThrow();
        BlockPos pos = new BlockPos((int) seedOf(c, "ox", 0), (int) seedOf(c, "oy", 64), (int) seedOf(c, "oz", 0));
        List<ItemStack> drops;
        if (c.has("explosion")) {
            var params = new LootParams.Builder(world)
                .withParameter(LootContextParams.ORIGIN, Vec3.atCenterOf(pos))
                .withParameter(LootContextParams.TOOL, ItemStack.EMPTY)
                .withParameter(LootContextParams.EXPLOSION_RADIUS, c.get("explosion").getAsFloat());
            drops = state.getDrops(params);
        } else {
            ItemStack tool = stack(obj(c, "tool"));
            Entity breaker = spawn(world, obj(c, "breaker"));
            drops = Block.getDrops(state, world, pos, world.getBlockEntity(pos), breaker, tool);
        }
        List<String> out = new ArrayList<>();
        for (ItemStack stack : drops) out.add("drop " + ParityData.canon(stack));
        return out;
    }

    /** `LivingEntity.dropFromLootTable` (`LivingEntity`). */
    static List<String> dropsEntity(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        Entity victim = spawn(world, obj(c, "victim"));
        if (!(victim instanceof LivingEntity living)) throw new IllegalArgumentException("victim is not living");
        Entity player = spawn(world, obj(c, "player"));
        if (player instanceof Player p) living.setLastHurtByPlayer(p, 100);
        DamageSource source = damage(world, c);
        List<String> out = new ArrayList<>();
        var key = living.getLootTable();
        if (key.isPresent()) {
            living.dropFromLootTable(world, source, player instanceof Player, key.get(),
                s -> out.add("drop " + ParityData.canon(s)));
        }
        return out;
    }

    /** `RandomizableContainer.unpackLootTable` (`RandomizableContainer`): `LootTable.fill`. */
    static List<String> dropsChest(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.ORIGIN, Vec3.atCenterOf(BlockPos.ZERO));
        Entity player = spawn(world, obj(c, "player"));
        if (player instanceof Player p) {
            params.withLuck(p.getLuck()).withParameter(LootContextParams.THIS_ENTITY, p);
        }
        var container = new SimpleContainer(27);
        table.fill(container, params.create(LootContextParamSets.CHEST), seedOf(c, "seed", 0));
        List<String> out = new ArrayList<>();
        for (int slot = 0; slot < 27; slot++) {
            ItemStack stack = container.getItem(slot);
            if (!stack.isEmpty()) out.add("fill " + slot + " " + ParityData.canon(stack));
        }
        return out;
    }

    /** `FishingHook.retrieve` (`FishingHook`): the gameplay/fishing table. */
    static List<String> dropsFishing(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        OraclePlayer player = new OraclePlayer(world);
        if (c.has("player_luck")) {
            var attribute = player.getAttribute(Attributes.LUCK);
            if (attribute != null) attribute.setBaseValue(c.get("player_luck").getAsDouble());
        }
        player.setPos(0.5, 64.0, 0.5);
        FishingHook hook = new FishingHook(player, world, c.has("luck") ? c.get("luck").getAsInt() : 0, 0);
        if (c.has("open_water")) put(hook, FishingHook.class, "openWater", c.get("open_water").getAsBoolean());
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.ORIGIN, hook.position())
            .withParameter(LootContextParams.TOOL, stack(obj(c, "rod")))
            .withParameter(LootContextParams.THIS_ENTITY, hook)
            .withLuck(hookLuck(hook) + player.getLuck());
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.has("table") ? c.get("table").getAsString() : "minecraft:gameplay/fishing")));
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(LootContextParamSets.FISHING)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }

    static int hookLuck(FishingHook hook) throws Exception {
        Field f = FishingHook.class.getDeclaredField("luck");
        f.setAccessible(true);
        return f.getInt(hook);
    }

    /** `dropFromLootTable`'s named-table form: any table under its own param set. */
    static List<String> dropsTable(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        var params = new LootParams.Builder(world);
        var set = table.getParamSet();
        var allowed = allowed(set);
        Entity thisEntity = spawn(world, obj(c, "this_entity"));
        Entity attacker = spawn(world, obj(c, "attacker"));
        Entity direct = spawn(world, obj(c, "direct_attacker"));
        Entity player = spawn(world, obj(c, "player"));
        if (allowed.contains(LootContextParams.ORIGIN))
            params.withParameter(LootContextParams.ORIGIN, new Vec3(
                c.has("x") ? c.get("x").getAsDouble() : 0.5, c.has("y") ? c.get("y").getAsDouble() : 64.0,
                c.has("z") ? c.get("z").getAsDouble() : 0.5));
        if (allowed.contains(LootContextParams.THIS_ENTITY))
            params.withOptionalParameter(LootContextParams.THIS_ENTITY, thisEntity);
        if (allowed.contains(LootContextParams.TARGET_ENTITY)) {
            Entity target = spawn(world, obj(c, "target_entity"));
            if (target == null) target = thisEntity; // the brushing player's target is the mob
            params.withOptionalParameter(LootContextParams.TARGET_ENTITY, target);
        }
        if (allowed.contains(LootContextParams.TOOL))
            params.withParameter(LootContextParams.TOOL, stack(obj(c, "tool")));
        if (allowed.contains(LootContextParams.BLOCK_STATE) && c.has("state"))
            params.withParameter(LootContextParams.BLOCK_STATE,
                BlockState.CODEC.parse(jsonOps, c.get("state")).getOrThrow());
        if (allowed.contains(LootContextParams.DAMAGE_SOURCE) && obj(c, "source") != null) {
            DamageSource source = damage(world, c);
            params.withParameter(LootContextParams.DAMAGE_SOURCE, source);
            if (allowed.contains(LootContextParams.ATTACKING_ENTITY))
                params.withOptionalParameter(LootContextParams.ATTACKING_ENTITY, source.getEntity());
            if (allowed.contains(LootContextParams.DIRECT_ATTACKING_ENTITY))
                params.withOptionalParameter(LootContextParams.DIRECT_ATTACKING_ENTITY, source.getDirectEntity());
        } else {
            if (allowed.contains(LootContextParams.ATTACKING_ENTITY))
                params.withOptionalParameter(LootContextParams.ATTACKING_ENTITY, attacker);
            if (allowed.contains(LootContextParams.DIRECT_ATTACKING_ENTITY))
                params.withOptionalParameter(LootContextParams.DIRECT_ATTACKING_ENTITY, direct);
        }
        if (allowed.contains(LootContextParams.LAST_DAMAGE_PLAYER) && player instanceof Player p)
            params.withOptionalParameter(LootContextParams.LAST_DAMAGE_PLAYER, p);
        params.withLuck(c.has("luck") ? c.get("luck").getAsFloat() : 0.0F);
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(set), seedOf(c, "seed", 0)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }

    /** `PiglinAi.getBarterResponseItems` (`PiglinAi`): `PIGLIN_BARTER` — `THIS_ENTITY` only. */
    static List<String> dropsBarter(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.has("table") ? c.get("table").getAsString() : "minecraft:gameplay/piglin_bartering")));
        Entity piglin = spawn(world, obj(c, "this_entity"));
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.THIS_ENTITY, piglin);
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(LootContextParamSets.PIGLIN_BARTER)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }

    /** `BrushableBlockEntity.unpackLootTable` (`BrushableBlockEntity`): `ARCHAEOLOGY` —
        ORIGIN, the brusher's luck, THIS_ENTITY = the user, TOOL = the brush, `lootTableSeed` seeded. */
    static List<String> dropsArchaeology(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        Entity user = spawn(world, obj(c, "user"));
        double luck = user instanceof LivingEntity living ? living.getLuck() : 0.0;
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.ORIGIN, Vec3.atCenterOf(BlockPos.ZERO))
            .withLuck((float) luck)
            .withParameter(LootContextParams.THIS_ENTITY, user)
            .withParameter(LootContextParams.TOOL, stack(obj(c, "tool")));
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(LootContextParamSets.ARCHAEOLOGY), seedOf(c, "seed", 0)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }

    /** `LivingEntity.dropFromGiftLootTable` (`LivingEntity`): `GIFT` — ORIGIN + THIS_ENTITY,
        unseeded. Covers `Cat.giveMorningGift`, `Sniffer.dropSeed`, `GiveGiftToHero.throwGift`,
        `Armadillo`/`Chicken`/`Panda`/`Turtle` gift drops. */
    static List<String> dropsGift(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        Entity giver = spawn(world, obj(c, "this_entity"));
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.ORIGIN, giver.position())
            .withParameter(LootContextParams.THIS_ENTITY, giver);
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(LootContextParamSets.GIFT)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }

    /** `VaultBlockEntity.Server.resolveItemsToEject` (`VaultBlockEntity`): `VAULT` —
        ORIGIN, the player's luck, THIS_ENTITY = the player, TOOL = the inserted key; unseeded. With
        `"display"` also `getRandomDisplayItemFromLootTable` (`:307-314`): the same roll on
        `level.getRandom()` plus `Util.getRandom` for the display stack. */
    static List<String> dropsVault(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        Entity player = spawn(world, obj(c, "player"));
        double luck = player instanceof LivingEntity living ? living.getLuck() : 0.0;
        var params = new LootParams.Builder(world)
            .withParameter(LootContextParams.ORIGIN, Vec3.atCenterOf(BlockPos.ZERO))
            .withLuck((float) luck)
            .withParameter(LootContextParams.THIS_ENTITY, player)
            .withParameter(LootContextParams.TOOL, stack(obj(c, "tool")));
        List<String> out = new ArrayList<>();
        var created = params.create(LootContextParamSets.VAULT);
        if (c.has("display") && c.get("display").getAsBoolean()) {
            List<ItemStack> results = table.getRandomItems(created, world.rng);
            for (ItemStack stack : results) out.add("drop " + ParityData.canon(stack));
            out.add("pick " + ParityData.canon(results.isEmpty() ? ItemStack.EMPTY
                : net.minecraft.util.Util.getRandom(results, world.rng)));
        } else {
            for (ItemStack stack : table.getRandomItems(created))
                out.add("drop " + ParityData.canon(stack));
        }
        return out;
    }

    /** `TrialSpawner.ejectReward` (`TrialSpawner`): `EMPTY` param set, unseeded —
        `getRandomItems` still reads the table's `random_sequence` (`LootTable`). */
    static List<String> dropsSpawner(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        var table = ParityData.loot.getLootTable(ResourceKey.create(Registries.LOOT_TABLE,
            Identifier.parse(c.get("table").getAsString())));
        var params = new LootParams.Builder(world);
        List<String> out = new ArrayList<>();
        for (ItemStack stack : table.getRandomItems(params.create(LootContextParamSets.EMPTY)))
            out.add("drop " + ParityData.canon(stack));
        return out;
    }



    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        ParityData.init();
        jsonOps = RegistryOps.create(JsonOps.INSTANCE, ParityData.lookup);
        var unsafeField = Class.forName("sun.misc.Unsafe").getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        unsafe = unsafeField.get(null);
        allocate = unsafe.getClass().getMethod("allocateInstance", Class.class);
        putObject = unsafe.getClass().getMethod("putObject", Object.class, long.class, Object.class);
        objectFieldOffset = unsafe.getClass().getMethod("objectFieldOffset", Field.class);
        setSharedFlag = Entity.class.getDeclaredMethod("setSharedFlag", int.class, boolean.class);
        setSharedFlag.setAccessible(true);

        VanillaBlockUpdateOracle.World world = make(VanillaBlockUpdateOracle.World.class);
        world.cells = new HashMap<>();
        world.log = new StringBuilder();
        world.registries = ParityData.access;
        world.rules = new net.minecraft.world.level.gamerules.GameRules(
            net.minecraft.world.flag.FeatureFlags.REGISTRY.allFlags());
        world.entities = new ArrayList<>();
        world.server = make(VanillaBlockUpdateOracle.Server.class);
        world.server.loot = make(VanillaBlockUpdateOracle.Loot.class);
        world.server.loot.world = world;
        world.server.loot.delegate = ParityData.loot;
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        // The stand-in level has no server behind it. Vanilla reads these through the level: the overworld dimension
        // type (environment attributes), a structure manager (`LocationCheck`), a chunk generator (explorer maps)
        // and the raids (`Raids.getNearbyRaid` for raider drops). Each stand-in answers "nothing there": no structure
        // in range, no raid. Both sides then agree on the no-structure / no-raid paths; the structure search itself is
        // not reproduced (the probe makes the same no-match choice for `exploration_map`).
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        put(world, net.minecraft.server.level.ServerLevel.class, "structureManager", make(NoStructures.class));
        put(world, net.minecraft.server.level.ServerLevel.class, "raids", make(NoRaids.class));
        VanillaBlockUpdateOracle.Chunks.generator = make(NoStructureGenerator.class);
        put(world, net.minecraft.server.level.ServerLevel.class, "chunkSource", make(VanillaBlockUpdateOracle.Chunks.class));
        // `ServerLevel.recipeAccess` → `getRecipeManager` (`ServerLevel`), read by
        // `SmeltItemFunction` (`SmeltItemFunction`) for the furnace-smelting drops.
        VanillaBlockUpdateOracle.Server.recipes = new net.minecraft.world.item.crafting.RecipeManager(ParityData.lookup);

        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2])));
             var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (String line : (Iterable<String>) lines::iterator) {
                if (line.isBlank()) continue;
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    // Per-case RNG plumbing: the level random and the server's sequences/world seed.
                    world.rng = RandomSource.create(seedOf(c, "level_seed", 0));
                    put(world, Level.class, "random", world.rng);
                    world.server.worldSeed = seedOf(c, "world_seed", 0);
                    world.server.sequences = null;
                    List<String> result = switch (c.get("group").getAsString()) {
                        case "block" -> dropsBlock(world, c);
                        case "entity" -> dropsEntity(world, c);
                        case "chest" -> dropsChest(world, c);
                        case "fishing" -> dropsFishing(world, c);
                        case "table" -> dropsTable(world, c);
                        case "barter" -> dropsBarter(world, c);
                        case "archaeology" -> dropsArchaeology(world, c);
                        case "gift" -> dropsGift(world, c);
                        case "vault" -> dropsVault(world, c);
                        case "spawner" -> dropsSpawner(world, c);
                        default -> throw new IllegalArgumentException("group " + c.get("group"));
                    };
                    result.forEach(out::println);
                } catch (Throwable t) {
                    Throwable cause = t instanceof InvocationTargetException ite && ite.getCause() != null ? ite.getCause() : t;
                    out.println("oracle error " + cause);
                }
            }
        }
        System.exit(0);
    }
}
