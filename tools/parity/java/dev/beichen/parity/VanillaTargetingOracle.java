// Mob targeting differential oracle (tools/parity/test_targeting_parity.py). Real vanilla classes are allocated without
// constructors in the headless ServerLevel of VanillaBlockUpdateOracle, as VanillaMobCombatOracle does. Each case has
// one targeter mob and a list of candidate mobs; the oracle runs `ServerEntityGetter.getNearestEntity` (the search
// behind NearestAttackableTargetGoal.findTarget, ServerEntityGetter) with the case's TargetingConditions,
// and prints for every candidate `TargetingConditions.test` (TargetingConditions) and
// `LivingEntity.getVisibilityPercent(level, targeter)` (LivingEntity) as IEEE bits.
//
// Case fields: `targeter` (entity type id), `origin` ("eye" or "feet": the point the search measures from),
// `combat`, `range`, `ignore_los`, `ignore_invis`, and `cands`: each {type, at, invisible, discrete, armor (feet,
// legs, chest, head booleans), head (item id or null), gamemode (0-3, for `minecraft:player` candidates), and `blocks`: stone
// cubes set in the level's cells before the case (the sight model). Otherwise the world is empty.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.targeting.TargetingConditions;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.monster.Enderman;
import net.minecraft.world.entity.monster.Witch;
import net.minecraft.world.entity.monster.spider.Spider;
import net.minecraft.world.entity.monster.piglin.Piglin;
import net.minecraft.world.entity.monster.skeleton.AbstractSkeleton;
import net.minecraft.world.entity.monster.skeleton.Skeleton;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;
import com.google.common.collect.ImmutableList;
import java.util.Optional;
import net.minecraft.core.BlockPos;
import net.minecraft.network.syncher.SynchedEntityData;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.Pose;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.level.GameType;

public final class VanillaTargetingOracle {
    private VanillaTargetingOracle() {}

    /** A mob of the named type, allocated as the mob oracle does, with the given entity id. */
    static Mob build(String type, VanillaBlockUpdateOracle.World level, Vec3 at, long seed, int id) throws Exception {
        Mob m;
        switch (type) {
            case "minecraft:zombie" -> m = VanillaMobCombatOracle.mob(Zombie.class, Zombie::createAttributes, level, at, seed);
            case "minecraft:skeleton" -> m = VanillaMobCombatOracle.mob(Skeleton.class, AbstractSkeleton::createAttributes, level, at, seed);
            case "minecraft:creeper" -> m = VanillaMobCombatOracle.mob(Creeper.class, Creeper::createAttributes, level, at, seed);
            case "minecraft:spider" -> m = VanillaMobCombatOracle.mob(Spider.class, Spider::createAttributes, level, at, seed);
            case "minecraft:enderman" -> m = VanillaMobCombatOracle.mob(Enderman.class, Enderman::createAttributes, level, at, seed);
            case "minecraft:piglin" -> m = VanillaMobCombatOracle.mob(Piglin.class, Piglin::createAttributes, level, at, seed);
            case "minecraft:witch" -> m = VanillaMobCombatOracle.mob(Witch.class, Witch::createAttributes, level, at, seed);
            default -> throw new IllegalArgumentException("type " + type);
        }
        VanillaEnchantOracle.set(Entity.class, m, "id", id);
        return m;
    }

    static Item head(String name) {
        return switch (name) {
            case "minecraft:skeleton_skull" -> Items.SKELETON_SKULL;
            case "minecraft:zombie_head" -> Items.ZOMBIE_HEAD;
            case "minecraft:creeper_head" -> Items.CREEPER_HEAD;
            case "minecraft:piglin_head" -> Items.PIGLIN_HEAD;
            default -> null;
        };
    }

    /** Dresses a candidate: invisibility, sneaking (the shared flag 1, `Entity.isDiscrete`), armour and head. */
    static void dress(LivingEntity m, JsonObject c) throws Exception {
        if (c.get("invisible").getAsBoolean()) {
            m.setInvisible(true);
        }
        if (c.get("discrete").getAsBoolean()) {
            VanillaMobCombatOracle.findMethod(Entity.class, "setSharedFlag", int.class, boolean.class).invoke(m, 1, true);
        }
        JsonArray armor = c.getAsJsonArray("armor");
        EntityEquipment equipment = (EntityEquipment) VanillaMobCombatOracle.get(m, "equipment");
        EquipmentSlot[] slots = {EquipmentSlot.FEET, EquipmentSlot.LEGS, EquipmentSlot.CHEST, EquipmentSlot.HEAD};
        Item[] pieces = {Items.IRON_BOOTS, Items.IRON_LEGGINGS, Items.IRON_CHESTPLATE, Items.IRON_HELMET};
        for (int i = 0; i < 4; i++) {
            if (armor.get(i).getAsBoolean()) {
                equipment.set(slots[i], new ItemStack(pieces[i]));
            }
        }
        if (!c.get("head").isJsonNull()) {
            equipment.set(EquipmentSlot.HEAD, new ItemStack(head(c.get("head").getAsString())));
        }
    }

    static Vec3 vec(JsonArray a) {
        return new Vec3(a.get(0).getAsDouble(), a.get(1).getAsDouble(), a.get(2).getAsDouble());
    }

    /**
     * A player candidate: a ServerPlayer of the gamemode (0 survival, 1 creative, 2 adventure, 3 spectator), allocated as
     * VanillaMoveOracle's Mover is. Its abilities come from GameType.updatePlayerAbilities (creative is invulnerable), so
     * Player.canBeSeenAsEnemy (Player) reads them as vanilla does.
     */
    static final class Target extends ServerPlayer {
        int gamemode;

        Target() {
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
        public String getScoreboardName() {
            return "target";
        }
    }

    static Target player(VanillaBlockUpdateOracle.World level, Vec3 at, int id, int gamemode) throws Exception {
        Target p = VanillaEnchantOracle.make(Target.class);
        p.gamemode = gamemode;
        VanillaEnchantOracle.set(Entity.class, p, "level", level);
        VanillaEnchantOracle.set(Entity.class, p, "id", id);
        VanillaEnchantOracle.set(Entity.class, p, "position", at);
        VanillaEnchantOracle.set(Entity.class, p, "blockPosition", BlockPos.containing(at));
        VanillaEnchantOracle.set(Entity.class, p, "deltaMovement", Vec3.ZERO);
        VanillaEnchantOracle.set(Entity.class, p, "random", RandomSource.create(id));
        VanillaEnchantOracle.set(Entity.class, p, "passengers", ImmutableList.of());
        VanillaEnchantOracle.set(LivingEntity.class, p, "attributes", new AttributeMap(Player.createAttributes().build()));
        VanillaEnchantOracle.set(LivingEntity.class, p, "equipment", new EntityEquipment());
        Abilities abilities = new Abilities();
        GameType.byId(gamemode).updatePlayerAbilities(abilities);
        VanillaCombatOracle.setAny(p, "abilities", abilities);
        SynchedEntityData.Builder builder = new SynchedEntityData.Builder(p);
        VanillaMobCombatOracle.define(builder, "DATA_SHARED_FLAGS_ID", (byte) 0);
        VanillaMobCombatOracle.define(builder, "DATA_AIR_SUPPLY_ID", VanillaMobCombatOracle.findMethod(Entity.class, "getMaxAirSupply").invoke(p));
        VanillaMobCombatOracle.define(builder, "DATA_CUSTOM_NAME_VISIBLE", false);
        VanillaMobCombatOracle.define(builder, "DATA_CUSTOM_NAME", Optional.empty());
        VanillaMobCombatOracle.define(builder, "DATA_SILENT", false);
        VanillaMobCombatOracle.define(builder, "DATA_NO_GRAVITY", false);
        VanillaMobCombatOracle.define(builder, "DATA_POSE", Pose.STANDING);
        VanillaMobCombatOracle.define(builder, "DATA_TICKS_FROZEN", 0);
        VanillaMobCombatOracle.findMethod(Player.class, "defineSynchedData", SynchedEntityData.Builder.class).invoke(p, builder);
        VanillaEnchantOracle.set(Entity.class, p, "entityData", builder.build());
        VanillaEnchantOracle.set(Entity.class, p, "type", EntityTypes.PLAYER);
        VanillaEnchantOracle.set(Entity.class, p, "dimensions", EntityTypes.PLAYER.getDimensions());
        VanillaEnchantOracle.set(Entity.class, p, "eyeHeight", EntityTypes.PLAYER.getDimensions().eyeHeight());
        return p;
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        long seed = c.get("seed").getAsLong();
        level.cells.clear();
        if (c.has("blocks")) {
            for (var b : c.getAsJsonArray("blocks")) {
                JsonArray p = b.getAsJsonArray();
                level.cells.put(new BlockPos(p.get(0).getAsInt(), p.get(1).getAsInt(), p.get(2).getAsInt()),
                    net.minecraft.world.level.block.Blocks.STONE.defaultBlockState());
            }
        }
        Mob targeter = build(c.get("targeter").getAsString(), level, new Vec3(0.5, 64.0, 0.5), seed, 1);
        List<LivingEntity> list = new ArrayList<>();
        var cands = c.getAsJsonArray("cands");
        for (int i = 0; i < cands.size(); i++) {
            JsonObject cand = cands.get(i).getAsJsonObject();
            String type = cand.get("type").getAsString();
            Vec3 at = vec(cand.getAsJsonArray("at"));
            LivingEntity m = type.equals("minecraft:player")
                ? player(level, at, 10 + i, cand.get("gamemode").getAsInt())
                : build(type, level, at, seed + i + 1, 10 + i);
            dress(m, cand);
            list.add(m);
        }
        TargetingConditions cond = c.get("combat").getAsBoolean() ? TargetingConditions.forCombat() : TargetingConditions.forNonCombat();
        cond = cond.range(c.get("range").getAsDouble());
        if (c.get("ignore_los").getAsBoolean()) {
            cond = cond.ignoreLineOfSight();
        }
        if (c.get("ignore_invis").getAsBoolean()) {
            cond = cond.ignoreInvisibilityTesting();
        }
        double y = c.get("origin").getAsString().equals("eye") ? targeter.getEyeY() : targeter.getY();
        LivingEntity pick = level.getNearestEntity(list, cond, targeter, targeter.getX(), y, targeter.getZ());
        StringBuilder tests = new StringBuilder();
        StringBuilder vis = new StringBuilder();
        for (int i = 0; i < list.size(); i++) {
            LivingEntity cand = list.get(i);
            tests.append(i == 0 ? "" : ",").append(cond.test(level, targeter, cand) ? 1 : 0);
            vis.append(i == 0 ? "" : ",").append(VanillaMobCombatOracle.bits(cand.getVisibilityPercent(level, targeter)));
        }
        return "value pick=" + (pick == null ? -1 : list.indexOf(pick)) + " test=" + tests + " vis=" + vis;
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
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        VanillaEnchantOracle.set(Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        level.log = new StringBuilder();
        level.cells = new java.util.HashMap<>();
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        VanillaEnchantOracle.set(net.minecraft.server.level.ServerLevel.class, level, "chunkSource",
            VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Chunks.class));
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(level, c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
