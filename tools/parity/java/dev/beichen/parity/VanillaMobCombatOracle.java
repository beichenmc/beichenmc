// Hostile-mob combat differential oracle (tools/parity/test_mob_combat_parity.py). The real vanilla goal classes
// (RangedBowAttackGoal, SwellGoal, LeapAtTargetGoal) are driven tick by tick on mobs allocated without constructors in
// the headless ServerLevel of VanillaBlockUpdateOracle, as VanillaCombatOracle does for the damage pipeline. The state
// the goals read is set by reflection: position, level, random, synced entity data (defined by the mob's own
// defineSynchedData chain), equipment, navigation, sensing, move/look controls and the target. Skeletons record their
// shots through a subclass override of performRangedAttack (the arrow spawn is outside this harness). The mob's
// random stream is drawn once per tick on both sides, so a diverging draw count shows up in the trace.
package dev.beichen.parity;

import com.google.common.collect.ImmutableList;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.function.Supplier;
import java.util.Optional;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.Pose;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.network.syncher.SynchedEntityData;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.attributes.AttributeSupplier;
import net.minecraft.world.entity.ai.goal.LeapAtTargetGoal;
import net.minecraft.world.entity.ai.goal.RangedBowAttackGoal;
import net.minecraft.world.entity.ai.goal.SwellGoal;
import net.minecraft.world.entity.ai.sensing.Sensing;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.monster.skeleton.AbstractSkeleton;
import net.minecraft.world.entity.monster.skeleton.Skeleton;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.level.Level;
import net.minecraft.core.BlockPos;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.ai.goal.Goal;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import net.minecraft.world.entity.monster.Blaze;
import net.minecraft.world.entity.monster.Ghast;
import net.minecraft.world.level.block.Blocks;

/**
 * One case per line; output per case is `value ...` (or `oracle error ...`). Ops:
 * <ul>
 * <li>{@code bow}: skeleton {@code RangedBowAttackGoal} (interval from {@code difficulty}: the protected
 *     getHardAttackInterval on Hard, getAttackInterval otherwise, AbstractSkeleton), a zombie target at
 *     ({@code dx}, {@code dz}), the goal's {@code seeTime}, {@code attackTime}, strafing state seeded from the case,
 *     {@code steps} ticks through the GoalSelector loop (canUse/start, canContinueToUse/tick/stop).</li>
 * <li>{@code swell}: creeper {@code SwellGoal} against a zombie at ({@code dx}, {@code dz}), the swell direction seeded
 *     from the case.</li>
 * <li>{@code leap}: {@code LeapAtTargetGoal.start} for a zombie at {@code mob} towards {@code target}, with the
 *     delta movement {@code movement} and jump strength {@code yd}.</li>
 * </ul>
 */
public final class VanillaMobCombatOracle {
    /** The skeleton: vanilla does not construct it, and its arrow spawn is replaced by a record of the shot. */
    static final class Shooter extends Skeleton {
        int shots;
        float power;

        Shooter() {
            super(null, null);
        }

        @Override
        public void performRangedAttack(LivingEntity target, float power) {
            shots++;
            this.power = power;
        }
    }

    /** An archer whose vanilla performRangedAttack runs for real; the spread is zeroed so the velocity is the aim alone. */
    static final class Archer extends Skeleton {
        Archer() {
            super(null, null);
        }
        @Override
        public float rangedAttackUncertainty(Level level) {
            return 0.0F;
        }
    }

    /** A witch whose vanilla performRangedAttack runs for real; the spread is zeroed (the projectile's random is unseeded). */
    static final class Thrower extends net.minecraft.world.entity.monster.Witch {
        Thrower() {
            super(null, null);
        }
        @Override
        public float rangedAttackUncertainty(Level level) {
            return 0.0F;
        }
    }

    /** A blaze whose melee is recorded: its attack goal runs for real and the hit is a count. */
    static final class Flamer extends Blaze {
        int melee;

        Flamer() {
            super(null, null);
        }

        @Override
        public boolean doHurtTarget(ServerLevel level, Entity target) {
            melee++;
            return true;
        }
    }

    /** A goal of a private nested class of an entity, built through its own constructor (the classes are private). */
    static Goal nested(String name, Class<?> arg, Object value) throws Exception {
        Class<?> type = Class.forName(name);
        var ctor = type.getDeclaredConstructor(arg);
        ctor.setAccessible(true);
        return (Goal) ctor.newInstance(value);
    }

    /** A column of stone across the sight line between the mob and the target: the line-of-sight blocker of the case. */
    static void wall(VanillaBlockUpdateOracle.World level, Vec3 origin, double dx, double dz) {
        int x = (int) Math.floor(origin.x + dx * 0.5);
        int z = (int) Math.floor(origin.z + dz * 0.5);
        for (int y = 60; y <= 72; y++) {
            level.cells.put(new BlockPos(x, y, z), Blocks.STONE.defaultBlockState());
        }
    }

    /** The fireball the tick spawned as ` sp=<position>|<velocity>` (empty when the tick spawned none). */
    static String spawned(VanillaBlockUpdateOracle.World level, int before) {
        if (level.entities.size() <= before) {
            return "";
        }
        Entity e = (Entity) level.entities.get(before);
        Vec3 v = e.getDeltaMovement();
        return " sp=" + bits(e.getX()) + "," + bits(e.getY()) + "," + bits(e.getZ()) + "|" + bits(v.x) + "," + bits(v.y) + ","
            + bits(v.z);
    }

    /** The level events the tick emitted (`L <type> <x>,<y>,<z> <data>;`), from the world's event log. */
    static String events(VanillaBlockUpdateOracle.World level, int from) {
        StringBuilder out = new StringBuilder();
        for (String line : level.log.substring(from).split("\n")) {
            if (line.startsWith("L ")) {
                out.append(line).append(';');
            }
        }
        return out.toString();
    }

    /** An enderman whose teleport to (x, y, z) is recorded instead of moved to; its random draws run for real. */
    static final class Wanderer extends net.minecraft.world.entity.monster.Enderman {
        double[] dest;

        Wanderer() {
            super(null, null);
        }

        @Override
        public boolean teleport(double x, double y, double z) {
            dest = new double[] {x, y, z};
            return false;
        }
    }

    static String dest(Wanderer w) {
        return w.dest == null ? "none" : bits(w.dest[0]) + "," + bits(w.dest[1]) + "," + bits(w.dest[2]);
    }


    /** A player of the stare case: a ServerPlayer whose head item is the case's (the carved pumpkin hides it), and whose
     * game mode and alive flag the case may flip mid-run (the clear-path events). */
    static final class Starer extends net.minecraft.server.level.ServerPlayer {
        boolean pumpkin;
        boolean creative;

        Starer() {
            super(null, null, null, null);
        }

        @Override
        public boolean isSpectator() {
            return false;
        }

        // ServerPlayer.gameMode reads the (absent) ServerPlayerGameMode; the case players are in survival until
        // `creative_tick`.
        @Override
        public net.minecraft.world.level.GameType gameMode() {
            return creative ? net.minecraft.world.level.GameType.CREATIVE : net.minecraft.world.level.GameType.SURVIVAL;
        }

        @Override
        public ItemStack getItemBySlot(EquipmentSlot slot) {
            return slot == EquipmentSlot.HEAD && pumpkin ? new ItemStack(Items.CARVED_PUMPKIN) : ItemStack.EMPTY;
        }
    }

    /**
     * A headless player of the stare case: its own defineSynchedData chain (health, pose), the eye height of its pose
     * (Player.getEyeHeight: 1.62 standing, 1.27 crouching), its feet position and its view.
     */
    static Starer starer(VanillaBlockUpdateOracle.World level, JsonObject p, int index) throws Exception {
        Starer s = VanillaEnchantOracle.make(Starer.class);
        Vec3 at = new Vec3(p.get("x").getAsDouble(), p.get("y").getAsDouble(), p.get("z").getAsDouble());
        VanillaEnchantOracle.set(Entity.class, s, "level", level);
        VanillaEnchantOracle.set(Entity.class, s, "id", 200 + index);
        VanillaEnchantOracle.set(Entity.class, s, "position", at);
        VanillaEnchantOracle.set(Entity.class, s, "blockPosition", net.minecraft.core.BlockPos.containing(at));
        VanillaEnchantOracle.set(Entity.class, s, "deltaMovement", Vec3.ZERO);
        VanillaEnchantOracle.set(Entity.class, s, "random", RandomSource.create(index));
        VanillaEnchantOracle.set(Entity.class, s, "passengers", ImmutableList.of());
        VanillaEnchantOracle.set(LivingEntity.class, s, "attributes",
            new AttributeMap(net.minecraft.world.entity.player.Player.createAttributes().build()));
        VanillaEnchantOracle.set(net.minecraft.world.entity.player.Player.class, s, "abilities",
            new net.minecraft.world.entity.player.Abilities());
        // Entity.isAlliedTo reads the scoreboard name, which is the profile's name (Player.getScoreboardName).
        VanillaEnchantOracle.set(net.minecraft.world.entity.player.Player.class, s, "gameProfile",
            new com.mojang.authlib.GameProfile(new java.util.UUID(0L, index + 1L), "SP" + index));
        VanillaEnchantOracle.set(Entity.class, s, "type", EntityTypes.PLAYER);
        SynchedEntityData.Builder builder = new SynchedEntityData.Builder(s);
        define(builder, "DATA_SHARED_FLAGS_ID", (byte) 0);
        define(builder, "DATA_AIR_SUPPLY_ID", findMethod(Entity.class, "getMaxAirSupply").invoke(s));
        define(builder, "DATA_CUSTOM_NAME_VISIBLE", false);
        define(builder, "DATA_CUSTOM_NAME", Optional.empty());
        define(builder, "DATA_SILENT", false);
        define(builder, "DATA_NO_GRAVITY", false);
        define(builder, "DATA_POSE", Pose.STANDING);
        define(builder, "DATA_TICKS_FROZEN", 0);
        findMethod(net.minecraft.world.entity.player.Player.class, "defineSynchedData", SynchedEntityData.Builder.class).invoke(s, builder);
        VanillaEnchantOracle.set(Entity.class, s, "entityData", builder.build());
        VanillaEnchantOracle.set(Entity.class, s, "dimensions", EntityTypes.PLAYER.getDimensions());
        VanillaEnchantOracle.set(Entity.class, s, "eyeHeight", 1.62F);
        // LivingEntity.getViewYRot reads yHeadRot (LivingEntity), which Player.aiStep copies from yRot each
        // tick (Player): the case sets both before the first tick, and again on a turn.
        VanillaEnchantOracle.set(Entity.class, s, "yRot", (float) p.get("yaw").getAsDouble());
        VanillaEnchantOracle.set(LivingEntity.class, s, "yHeadRot", (float) p.get("yaw").getAsDouble());
        VanillaEnchantOracle.set(Entity.class, s, "xRot", (float) p.get("pitch").getAsDouble());
        s.pumpkin = p.get("pumpkin").getAsBoolean();
        s.setHealth(20.0F);
        if (p.get("sneak").getAsBoolean()) {
            s.setPose(Pose.CROUCHING);
            VanillaEnchantOracle.set(Entity.class, s, "eyeHeight", 1.27F);
        }
        return s;
    }

    /** The enderman's EndermanLookForPlayerGoal (`Enderman`), built through its private constructor. */
    static Goal lookForPlayer(net.minecraft.world.entity.monster.Enderman enderman) throws Exception {
        Class<?> type = Class.forName("net.minecraft.world.entity.monster.Enderman$EndermanLookForPlayerGoal");
        var ctor = type.getDeclaredConstructor(net.minecraft.world.entity.monster.Enderman.class,
            net.minecraft.world.entity.ai.targeting.TargetingConditions.Selector.class);
        ctor.setAccessible(true);
        return (Goal) ctor.newInstance(enderman, null);
    }


    static Method findMethod(Class<?> type, String name, Class<?>... params) throws Exception {
        for (Class<?> c = type; c != null; c = c.getSuperclass()) {
            try {
                Method m = c.getDeclaredMethod(name, params);
                m.setAccessible(true);
                return m;
            } catch (NoSuchMethodException e) {
                // Walk to the declaring superclass.
            }
        }
        throw new NoSuchMethodException(name);
    }

    static Object get(Object target, String name) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(target);
            } catch (NoSuchFieldException e) {
                // Walk to the declaring superclass.
            }
        }
        throw new NoSuchFieldException(name);
    }

    /**
     * An allocated mob with the state a goal reads: position, level, random, attributes, synced entity data, equipment,
     * navigation, sensing and controls. The synced data is built by the mob's own defineSynchedData chain.
     */
    static <T extends Mob> T mob(Class<T> type, Supplier<AttributeSupplier.Builder> attributes, VanillaBlockUpdateOracle.World level,
            Vec3 at, long seed) throws Exception {
        T m = VanillaEnchantOracle.make(type);
        VanillaEnchantOracle.set(Entity.class, m, "level", level);
        // Entity.getId throws until an id is assigned; the sensing caches key on it. Mobs get 1, the zombie target 2.
        VanillaEnchantOracle.set(Entity.class, m, "id", type == Zombie.class ? 2 : 1);
        VanillaEnchantOracle.set(Entity.class, m, "position", at);
        // The block and chunk positions the Entity constructor sets from the position (navigation reads blockPosition).
        VanillaEnchantOracle.set(Entity.class, m, "blockPosition", net.minecraft.core.BlockPos.containing(at));
        VanillaEnchantOracle.set(Entity.class, m, "chunkPosition", new net.minecraft.world.level.ChunkPos(at.x >= 0 ? (int) at.x >> 4 : ((int) at.x - 15) >> 4, (int) at.z >> 4));
        VanillaEnchantOracle.set(Entity.class, m, "deltaMovement", Vec3.ZERO);
        VanillaEnchantOracle.set(Entity.class, m, "random", RandomSource.create(seed));
        VanillaEnchantOracle.set(Entity.class, m, "passengers", ImmutableList.of());
        VanillaEnchantOracle.set(LivingEntity.class, m, "attributes", new AttributeMap(attributes.get().build()));
        VanillaEnchantOracle.set(LivingEntity.class, m, "equipment", new EntityEquipment());
        // The Entity constructor defines the base synced data (Entity) before defineSynchedData; an
        // allocated mob skips that, so the same values are defined here, in the same order.
        EntityType<?> entityType = Skeleton.class.isAssignableFrom(type) ? EntityTypes.SKELETON
            : net.minecraft.world.entity.monster.Witch.class.isAssignableFrom(type) ? EntityTypes.WITCH
            : net.minecraft.world.entity.monster.illager.Vindicator.class.isAssignableFrom(type) ? EntityTypes.VINDICATOR
            : type == Creeper.class ? EntityTypes.CREEPER
            : net.minecraft.world.entity.monster.spider.Spider.class.isAssignableFrom(type) ? EntityTypes.SPIDER
            : net.minecraft.world.entity.monster.Enderman.class.isAssignableFrom(type) ? EntityTypes.ENDERMAN
            : Blaze.class.isAssignableFrom(type) ? EntityTypes.BLAZE : Ghast.class.isAssignableFrom(type) ? EntityTypes.GHAST
            : net.minecraft.world.entity.monster.piglin.Piglin.class.isAssignableFrom(type) ? EntityTypes.PIGLIN : EntityTypes.ZOMBIE;
        VanillaEnchantOracle.set(Entity.class, m, "type", entityType);
        SynchedEntityData.Builder builder = new SynchedEntityData.Builder(m);
        define(builder, "DATA_SHARED_FLAGS_ID", (byte) 0);
        define(builder, "DATA_AIR_SUPPLY_ID", findMethod(Entity.class, "getMaxAirSupply").invoke(m));
        define(builder, "DATA_CUSTOM_NAME_VISIBLE", false);
        define(builder, "DATA_CUSTOM_NAME", Optional.empty());
        define(builder, "DATA_SILENT", false);
        define(builder, "DATA_NO_GRAVITY", false);
        define(builder, "DATA_POSE", Pose.STANDING);
        define(builder, "DATA_TICKS_FROZEN", 0);
        findMethod(type, "defineSynchedData", SynchedEntityData.Builder.class).invoke(m, builder);
        VanillaEnchantOracle.set(Entity.class, m, "entityData", builder.build());
        VanillaEnchantOracle.set(Entity.class, m, "dimensions", entityType.getDimensions());
        VanillaEnchantOracle.set(Entity.class, m, "eyeHeight", entityType.getDimensions().eyeHeight());
        VanillaEnchantOracle.set(Mob.class, m, "sensing", new Sensing(m));
        VanillaEnchantOracle.set(Mob.class, m, "navigation", findMethod(type, "createNavigation", Level.class).invoke(m, level));
        VanillaEnchantOracle.set(Mob.class, m, "moveControl", new net.minecraft.world.entity.ai.control.MoveControl(m));
        // 26.4 made LookControl an interface; Mob's constructor installs a StandardLookControl for every mob
        // (verified against the 26.4 jar for all types this oracle builds, Ghast included).
        VanillaEnchantOracle.set(Mob.class, m, "lookControl", new net.minecraft.world.entity.ai.control.StandardLookControl(m));
        return m;
    }

    /** Defines one of the Entity constructor's own synced values (the static accessors are private to Entity). */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static void define(SynchedEntityData.Builder builder, String constant, Object value) throws Exception {
        Field f = Entity.class.getDeclaredField(constant);
        f.setAccessible(true);
        builder.define((net.minecraft.network.syncher.EntityDataAccessor) f.get(null), value);
    }

    static Zombie target(VanillaBlockUpdateOracle.World level, Vec3 at) throws Exception {
        return mob(Zombie.class, Zombie::createAttributes, level, at, 3L);
    }

    static String bits(float value) {
        return String.format("%08x", Float.floatToRawIntBits(value));
    }

    static String bits(double value) {
        return String.format("%016x", Double.doubleToRawLongBits(value));
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        // Every case starts from an empty world: no blocks, no entities (the wall ops place stone).
        level.cells.clear();
        level.entities = new java.util.ArrayList<>();
        switch (c.get("op").getAsString()) {
            case "bow": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Shooter mob = mob(Shooter.class, AbstractSkeleton::createAttributes, level, origin, c.get("seed").getAsLong());
                // setItemInHand would run AbstractSkeleton.reassessWeaponGoal, which needs the goal selector; the
                // slot itself is what the goal reads (LivingEntity.getItemInHand).
                ((EntityEquipment) get(mob, "equipment")).set(EquipmentSlot.MAINHAND, new ItemStack(Items.BOW));
                Zombie target = target(level, origin.add(c.get("dx").getAsDouble(), 0.0, c.get("dz").getAsDouble()));
                VanillaEnchantOracle.set(Mob.class, mob, "target", target);
                // AbstractSkeleton.reassessWeaponGoal (AbstractSkeleton): the Hard interval unless the
                // difficulty is something else. The protected getters are the real vanilla values (20 and 40).
                boolean hard = c.get("difficulty").getAsString().equals("hard");
                int interval = hard
                    ? (Integer) findMethod(AbstractSkeleton.class, "getHardAttackInterval").invoke(mob)
                    : (Integer) findMethod(AbstractSkeleton.class, "getAttackInterval").invoke(mob);
                RangedBowAttackGoal<Shooter> goal = new RangedBowAttackGoal<>(mob, 1.0, interval, 15.0F);
                VanillaEnchantOracle.set(RangedBowAttackGoal.class, goal, "seeTime", c.get("see").getAsInt());
                VanillaEnchantOracle.set(RangedBowAttackGoal.class, goal, "attackTime", c.get("attack_time").getAsInt());
                VanillaEnchantOracle.set(RangedBowAttackGoal.class, goal, "strafingTime", c.get("strafing_time").getAsInt());
                VanillaEnchantOracle.set(RangedBowAttackGoal.class, goal, "strafingClockwise", c.get("clockwise").getAsBoolean());
                VanillaEnchantOracle.set(RangedBowAttackGoal.class, goal, "strafingBackwards", c.get("backwards").getAsBoolean());
                if (c.get("using").getAsBoolean()) {
                    mob.startUsingItem(InteractionHand.MAIN_HAND);
                    // LivingEntity.getTicksUsingItem = duration - useItemRemaining; the bow's duration is 72000.
                    VanillaEnchantOracle.set(LivingEntity.class, mob, "useItemRemaining", 72000 - c.get("use_ticks").getAsInt());
                }
                StringBuilder out = new StringBuilder("value");
                boolean running = false;
                for (int i = 0; i < c.get("steps").getAsInt(); i++) {
                    if (!running) {
                        if (goal.canUse()) {
                            goal.start();
                            running = true;
                        }
                    } else if (goal.canContinueToUse()) {
                        goal.tick();
                    } else {
                        goal.stop();
                        running = false;
                    }
                    // LivingEntity.updatingUsingItem: useItemRemaining counts down while the item is in use.
                    if (mob.isUsingItem()) {
                        int remaining = (Integer) get(mob, "useItemRemaining");
                        VanillaEnchantOracle.set(LivingEntity.class, mob, "useItemRemaining", remaining - 1);
                    }
                    out.append(String.format(" s%d:r=%d,see=%d,att=%d,st=%d,cw=%d,bw=%d,use=%d,ut=%d,shots=%d,pow=%s,rng=%s", i,
                        running ? 1 : 0, get(goal, "seeTime"), get(goal, "attackTime"), get(goal, "strafingTime"),
                        get(goal, "strafingClockwise").equals(true) ? 1 : 0,
                        get(goal, "strafingBackwards").equals(true) ? 1 : 0, mob.isUsingItem() ? 1 : 0,
                        mob.isUsingItem() ? mob.getTicksUsingItem() : 0, mob.shots, bits(mob.power),
                        bits(mob.getRandom().nextFloat())));
                }
                return out.toString();
            }
            case "swell": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Creeper mob = mob(Creeper.class, Creeper::createAttributes, level, origin, c.get("seed").getAsLong());
                Zombie target = target(level, origin.add(c.get("dx").getAsDouble(), 0.0, c.get("dz").getAsDouble()));
                VanillaEnchantOracle.set(Mob.class, mob, "target", target);
                mob.setSwellDir(c.get("swell_dir").getAsInt());
                SwellGoal goal = new SwellGoal(mob);
                StringBuilder out = new StringBuilder("value");
                boolean running = false;
                for (int i = 0; i < c.get("steps").getAsInt(); i++) {
                    if (!running) {
                        if (goal.canUse()) {
                            goal.start();
                            running = true;
                        }
                    } else if (goal.canContinueToUse()) {
                        goal.tick();
                    } else {
                        goal.stop();
                        running = false;
                    }
                    out.append(String.format(" s%d:r=%d,dir=%d,rng=%s", i, running ? 1 : 0, mob.getSwellDir(),
                        bits(mob.getRandom().nextFloat())));
                }
                return out.toString();
            }
            case "leap": {
                Zombie mob = mob(Zombie.class, Zombie::createAttributes, level,
                    new Vec3(c.get("mob").getAsJsonArray().get(0).getAsDouble(), 64.0, c.get("mob").getAsJsonArray().get(2).getAsDouble()), 5L);
                VanillaEnchantOracle.set(Entity.class, mob, "onGround", true);
                VanillaEnchantOracle.set(Entity.class, mob, "deltaMovement", new Vec3(c.get("movement").getAsJsonArray().get(0).getAsDouble(),
                    c.get("movement").getAsJsonArray().get(1).getAsDouble(), c.get("movement").getAsJsonArray().get(2).getAsDouble()));
                Zombie target = target(level, new Vec3(c.get("target").getAsJsonArray().get(0).getAsDouble(), 64.0,
                    c.get("target").getAsJsonArray().get(2).getAsDouble()));
                LeapAtTargetGoal goal = new LeapAtTargetGoal(mob, c.get("yd").getAsFloat());
                // canUse picks the target and draws from the mob's random; the case guarantees canUse holds, so the
                // target is set directly and start (the part under test) runs.
                VanillaEnchantOracle.set(LeapAtTargetGoal.class, goal, "target", target);
                goal.start();
                Vec3 delta = mob.getDeltaMovement();
                return "value " + bits(delta.x) + " " + bits(delta.y) + " " + bits(delta.z);
            }
            case "witch": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Thrower witch = mob(Thrower.class, net.minecraft.world.entity.monster.Witch::createAttributes, level, origin,
                    c.get("seed").getAsLong());
                Vec3 at = new Vec3(origin.x + c.get("dx").getAsDouble(), 64.0, origin.z + c.get("dz").getAsDouble());
                LivingEntity victim = c.get("raider").getAsBoolean()
                    ? mob(net.minecraft.world.entity.monster.illager.Vindicator.class,
                        net.minecraft.world.entity.monster.illager.Vindicator::createAttributes, level, at, 3L)
                    : target(level, at);
                victim.setHealth((float) c.get("health").getAsDouble());
                com.google.gson.JsonArray d = c.get("delta").getAsJsonArray();
                VanillaEnchantOracle.set(Entity.class, victim, "deltaMovement",
                    new Vec3(d.get(0).getAsDouble(), d.get(1).getAsDouble(), d.get(2).getAsDouble()));
                // LivingEntity.activeEffects: hasEffect reads its keys (the witch's potion branches read hasEffect).
                VanillaEnchantOracle.set(LivingEntity.class, victim, "activeEffects", new java.util.HashMap<Object, Object>());
                java.util.Map<Object, Object> effects = (java.util.Map<Object, Object>) get(victim, "activeEffects");
                if (c.get("slowness").getAsBoolean()) {
                    effects.put(net.minecraft.world.effect.MobEffects.SLOWNESS,
                        new net.minecraft.world.effect.MobEffectInstance(net.minecraft.world.effect.MobEffects.SLOWNESS, 100));
                }
                if (c.get("poison").getAsBoolean()) {
                    effects.put(net.minecraft.world.effect.MobEffects.POISON,
                        new net.minecraft.world.effect.MobEffectInstance(net.minecraft.world.effect.MobEffects.POISON, 100));
                }
                if (c.get("weakness").getAsBoolean()) {
                    effects.put(net.minecraft.world.effect.MobEffects.WEAKNESS,
                        new net.minecraft.world.effect.MobEffectInstance(net.minecraft.world.effect.MobEffects.WEAKNESS, 100));
                }
                VanillaEnchantOracle.set(Mob.class, witch, "target", victim);
                level.entities = new java.util.ArrayList<>();
                // Witch.performRangedAttack (Witch) on the real class: the splash potion is the one entity added.
                witch.performRangedAttack(victim, 1.0F);
                if (level.entities.size() != 1) {
                    return "value spawned=" + level.entities.size();
                }
                net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownSplashPotion p =
                    (net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownSplashPotion) level.entities.get(0);
                net.minecraft.world.item.alchemy.PotionContents contents =
                    p.getItem().get(net.minecraft.core.component.DataComponents.POTION_CONTENTS);
                String potion = contents.potion().get().getRegisteredName();
                Vec3 v = p.getDeltaMovement();
                return "value potion=" + potion + " clears=" + (witch.getTarget() == null ? 1 : 0)
                    + " spawn=" + bits(p.getX()) + "," + bits(p.getY()) + "," + bits(p.getZ())
                    + " vel=" + bits(v.x) + "," + bits(v.y) + "," + bits(v.z)
                    + " rng=" + bits(witch.getRandom().nextFloat());
            }
            case "shot": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Archer archer = mob(Archer.class, AbstractSkeleton::createAttributes, level, origin, c.get("seed").getAsLong());
                ((EntityEquipment) get(archer, "equipment")).set(EquipmentSlot.MAINHAND, new ItemStack(Items.BOW));
                Zombie victim = target(level, origin.add(c.get("dx").getAsDouble(), 0.0, c.get("dz").getAsDouble()));
                VanillaEnchantOracle.set(Mob.class, archer, "target", victim);
                level.entities = new java.util.ArrayList<>();
                // AbstractSkeleton.performRangedAttack (AbstractSkeleton) on the real class.
                archer.performRangedAttack(victim, 1.0F);
                if (level.entities.size() != 1) {
                    return "value spawned=" + level.entities.size();
                }
                net.minecraft.world.entity.projectile.arrow.AbstractArrow arrow =
                    (net.minecraft.world.entity.projectile.arrow.AbstractArrow) level.entities.get(0);
                Vec3 v = arrow.getDeltaMovement();
                return "value spawn=" + bits(arrow.getX()) + "," + bits(arrow.getY()) + "," + bits(arrow.getZ())
                    + " vel=" + bits(v.x) + "," + bits(v.y) + "," + bits(v.z);
            }
            case "blaze": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                double dx = c.get("dx").getAsDouble();
                double dz = c.get("dz").getAsDouble();
                Flamer mob = mob(Flamer.class, Blaze::createAttributes, level, origin, c.get("seed").getAsLong());
                VanillaEnchantOracle.set(Mob.class, mob, "target", target(level, origin.add(dx, 0.0, dz)));
                if (c.get("wall").getAsBoolean()) {
                    wall(level, origin, dx, dz);
                }
                Goal goal = nested("net.minecraft.world.entity.monster.Blaze$BlazeAttackGoal", Blaze.class, mob);
                // BlazeAttackGoal.start resets attackStep only; the attack timer and the sight counter are the case's.
                VanillaEnchantOracle.set(goal.getClass(), goal, "attackTime", c.get("attack_time").getAsInt());
                VanillaEnchantOracle.set(goal.getClass(), goal, "lastSeen", c.get("last_seen").getAsInt());
                StringBuilder out = new StringBuilder("value");
                boolean running = false;
                for (int i = 0; i < c.get("steps").getAsInt(); i++) {
                    int entities = level.entities.size();
                    int logged = level.log.length();
                    if (!running) {
                        if (goal.canUse()) {
                            goal.start();
                            running = true;
                        }
                    } else if (goal.canContinueToUse()) {
                        goal.tick();
                    } else {
                        goal.stop();
                        running = false;
                    }
                    boolean charged = (Boolean) findMethod(Blaze.class, "isCharged").invoke(mob);
                    out.append(String.format(" s%d:r=%d,st=%d,at=%d,ls=%d,ch=%d,mel=%d,fb=%d%s,ev=%s,rng=%s", i, running ? 1 : 0,
                        get(goal, "attackStep"), get(goal, "attackTime"), get(goal, "lastSeen"), charged ? 1 : 0, mob.melee,
                        level.entities.size(), spawned(level, entities), events(level, logged),
                        bits(mob.getRandom().nextFloat())));
                }
                return out.toString();
            }
            case "ghast": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                double dx = c.get("dx").getAsDouble();
                double dz = c.get("dz").getAsDouble();
                Ghast mob = mob(Ghast.class, Ghast::createAttributes, level, origin, c.get("seed").getAsLong());
                VanillaEnchantOracle.set(Entity.class, mob, "yRot", (float) c.get("yaw").getAsDouble());
                VanillaEnchantOracle.set(LivingEntity.class, mob, "yHeadRot", (float) c.get("yaw").getAsDouble());
                VanillaEnchantOracle.set(Entity.class, mob, "xRot", (float) c.get("pitch").getAsDouble());
                VanillaEnchantOracle.set(Mob.class, mob, "target", target(level, origin.add(dx, 0.0, dz)));
                if (c.get("wall").getAsBoolean()) {
                    wall(level, origin, dx, dz);
                }
                Goal goal = nested("net.minecraft.world.entity.monster.Ghast$GhastShootFireballGoal", Ghast.class, mob);
                StringBuilder out = new StringBuilder("value");
                boolean running = false;
                for (int i = 0; i < c.get("steps").getAsInt(); i++) {
                    int entities = level.entities.size();
                    int logged = level.log.length();
                    if (!running) {
                        if (goal.canUse()) {
                            goal.start();
                            running = true;
                        }
                    } else if (goal.canContinueToUse()) {
                        goal.tick();
                    } else {
                        goal.stop();
                        running = false;
                    }
                    out.append(String.format(" s%d:r=%d,ct=%d,ch=%d,fb=%d%s,ev=%s,rng=%s", i, running ? 1 : 0,
                        get(goal, "chargeTime"), mob.isCharging() ? 1 : 0, level.entities.size(), spawned(level, entities),
                        events(level, logged), bits(mob.getRandom().nextFloat())));
                }
                return out.toString();
            }
            case "teleport": {
                Wanderer w = mob(Wanderer.class, net.minecraft.world.entity.monster.Enderman::createAttributes, level,
                    new Vec3(0.5, 64.0, 0.5), c.get("seed").getAsLong());
                w.setHealth(20.0F);
                // Enderman.teleport() (protected, Enderman): the destination and the stream after it.
                findMethod(net.minecraft.world.entity.monster.Enderman.class, "teleport").invoke(w);
                return "value dest=" + dest(w) + " rng=" + bits(w.getRandom().nextFloat());
            }
            case "towards": {
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Wanderer w = mob(Wanderer.class, net.minecraft.world.entity.monster.Enderman::createAttributes, level, origin,
                    c.get("seed").getAsLong());
                w.setHealth(20.0F);
                Zombie target = target(level, origin.add(c.get("dx").getAsDouble(), 0.0, c.get("dz").getAsDouble()));
                // Enderman.teleportTowards (private, Enderman) aimed at the zombie.
                findMethod(net.minecraft.world.entity.monster.Enderman.class, "teleportTowards", Entity.class).invoke(w, target);
                return "value dest=" + dest(w) + " rng=" + bits(w.getRandom().nextFloat());
            }
            case "stare": {
                // Enderman.targetSelector with EndermanLookForPlayerGoal alone, ticked with Mob.serverAiStep's cadence
                // (Mob, the mob id is 1). Players are ServerPlayers in the level (getNearestPlayer).
                Vec3 origin = new Vec3(0.5, 64.0, 0.5);
                Wanderer mob = mob(Wanderer.class, net.minecraft.world.entity.monster.Enderman::createAttributes, level, origin,
                    c.get("seed").getAsLong());
                mob.setHealth(20.0F);
                com.google.gson.JsonArray specs = c.getAsJsonArray("players");
                java.util.List<Starer> players = new java.util.ArrayList<>();
                for (int i = 0; i < specs.size(); i++) {
                    players.add(starer(level, specs.get(i).getAsJsonObject(), i));
                }
                level.entities = new java.util.ArrayList<>();
                // NeutralMob.isAngryAtAllPlayers reads the level's game rules (NeutralMob); the allocated level has none.
                level.rules = new net.minecraft.world.level.gamerules.GameRules(net.minecraft.world.flag.FeatureFlags.DEFAULT_FLAGS);
                // The level's players (ServerEntityGetter.getNearestPlayer scans them), as the despawn oracle sets them.
                VanillaBlockUpdateOracle.World.despawnPlayers = new java.util.ArrayList<>(players);
                if (c.get("wall").getAsBoolean()) {
                    JsonObject p0 = specs.get(0).getAsJsonObject();
                    wall(level, origin, p0.get("x").getAsDouble() - origin.x, p0.get("z").getAsDouble() - origin.z);
                }
                GoalSelector selector = new GoalSelector();
                VanillaEnchantOracle.set(Mob.class, mob, "targetSelector", selector);
                selector.addGoal(1, lookForPlayer(mob));
                java.lang.reflect.Method isBeingStaredBy = findMethod(net.minecraft.world.entity.monster.Enderman.class,
                    "isBeingStaredBy", net.minecraft.world.entity.player.Player.class);
                StringBuilder out = new StringBuilder("value");
                boolean creepy = false;
                for (int t = 0; t < c.get("ticks").getAsInt(); t++) {
                    for (int i = 0; i < players.size(); i++) {
                        JsonObject p = specs.get(i).getAsJsonObject();
                        Starer s = players.get(i);
                        if (p.get("turn_tick").getAsInt() == t) {
                            VanillaEnchantOracle.set(Entity.class, s, "yRot", (float) p.get("turn_yaw").getAsDouble());
                            VanillaEnchantOracle.set(LivingEntity.class, s, "yHeadRot", (float) p.get("turn_yaw").getAsDouble());
                        }
                        // The clear-path events: donning the pumpkin drops the stare
                        // (`PLAYER_NOT_WEARING_DISGUISE_ITEM`, `LivingEntity`), going creative fails
                        // `canBeSeenAsEnemy` (`Player`, `abilities.invulnerable`), dying fails
                        // `canBeSeenByAnyone` (`LivingEntity`).
                        if (p.get("pumpkin_tick").getAsInt() == t) {
                            s.pumpkin = true;
                        }
                        if (p.get("creative_tick").getAsInt() == t) {
                            s.creative = true;
                            s.getAbilities().invulnerable = true;
                        }
                        if (p.get("die_tick").getAsInt() == t) {
                            s.setHealth(0.0F);
                        }
                    }
                    VanillaEnchantOracle.set(Entity.class, mob, "tickCount", t);
                    if ((t + 1) % 2 != 0 && t > 1) {
                        selector.tickRunningGoals(false);
                    } else {
                        selector.tick();
                    }
                    boolean before = creepy;
                    creepy = mob.isCreepy();
                    boolean stared = mob.hasBeenStaredAt();
                    int target = -1;
                    for (int i = 0; i < players.size(); i++) {
                        if (mob.getTarget() == players.get(i)) {
                            target = i;
                        }
                    }
                    StringBuilder stares = new StringBuilder();
                    for (Starer s : players) {
                        stares.append((Boolean) isBeingStaredBy.invoke(mob, s) ? '1' : '0');
                    }
                    out.append(String.format(" t%d:tgt=%d,cr=%d,sa=%d,st=%s,snd=%d", t, target, creepy ? 1 : 0, stared ? 1 : 0,
                        stares, !before && creepy && stared ? 1 : 0));
                }
                return out.toString();
            }
            default:
                throw new IllegalArgumentException("op " + c.get("op"));
        }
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
        // The world's event log (VanillaBlockUpdateOracle.World.emit) must exist: stopUsingItem emits a game event.
        level.log = new StringBuilder();
        // The block map and the chunk source as VanillaBlockUpdateOracle.build installs them (its Chunks source
        // swallows entity tracking, which the equipment change of a mob reaches).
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
