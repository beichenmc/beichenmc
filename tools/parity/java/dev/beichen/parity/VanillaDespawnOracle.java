// BeichenMC parity oracle for `Mob.checkDespawn` (26.3 `Mob`). It runs vanilla's own method on headless
// mobs of the VanillaBlockUpdateOracle level, with headless players of the case, and prints one block per case: for
// every tick and every mob that is still in the level, `t <tick> m <mob> <removed 0|1> <noActionTime>` after its check.
// `parity-probe despawn` prints the same blocks from the server's `Mob.checkDespawn` port, and the two must match.
//
// Two things differ from a live server, and both sides agree on them:
//  - The mob's `Entity.random` is `Split`, the SplitMix64 stream of `mc_random::GameRng` (the port's gameplay stream,
//    `crates/random/src/game.rs`), seeded per mob. Vanilla's `nextInt(800)` draw order is what the case checks, and
//    the same generator on both sides makes the 1-in-800 roll comparable.
//  - Only `checkDespawn` runs: no AI, no tick. `tickCount` stays 0 and `noActionTime` is the case's value.
package dev.beichen.parity;

import com.google.common.collect.ImmutableList;
import com.google.gson.*;
import java.io.PrintWriter;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.world.Difficulty;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.DropChances;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.Leashable;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.TamableAnimal;
import net.minecraft.network.chat.Component;
import net.minecraft.network.syncher.EntityDataAccessor;
import net.minecraft.network.syncher.SynchedEntityData;
import net.minecraft.world.entity.ambient.Bat;
import net.minecraft.world.entity.animal.allay.Allay;
import net.minecraft.world.entity.animal.axolotl.Axolotl;
import net.minecraft.world.entity.ai.Brain;
import net.minecraft.world.entity.animal.camel.CamelHusk;
import net.minecraft.world.entity.animal.chicken.Chicken;
import net.minecraft.world.entity.animal.equine.Horse;
import net.minecraft.world.entity.animal.equine.ZombieHorse;
import net.minecraft.world.entity.animal.feline.Cat;
import net.minecraft.world.entity.animal.feline.Ocelot;
import net.minecraft.world.entity.animal.fish.Cod;
import net.minecraft.world.entity.animal.fish.Pufferfish;
import net.minecraft.world.entity.animal.fish.Salmon;
import net.minecraft.world.entity.animal.fish.TropicalFish;
import net.minecraft.world.entity.animal.golem.CopperGolem;
import net.minecraft.world.entity.animal.golem.IronGolem;
import net.minecraft.world.entity.ai.goal.GoalSelector;
import net.minecraft.world.entity.ai.goal.MeleeAttackGoal;
import net.minecraft.world.entity.ai.goal.RangedBowAttackGoal;
import net.minecraft.world.entity.monster.skeleton.AbstractSkeleton;
import net.minecraft.world.entity.animal.golem.SnowGolem;
import net.minecraft.world.entity.animal.nautilus.Nautilus;
import net.minecraft.world.entity.animal.nautilus.ZombieNautilus;
import net.minecraft.world.entity.animal.parrot.Parrot;
import net.minecraft.world.entity.animal.squid.Squid;
import net.minecraft.world.entity.animal.wolf.Wolf;
import net.minecraft.world.entity.boss.wither.WitherBoss;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.monster.ElderGuardian;
import net.minecraft.world.entity.monster.Enderman;
import net.minecraft.world.entity.monster.Guardian;
import net.minecraft.world.entity.monster.PatrollingMonster;
import net.minecraft.world.entity.monster.Ravager;
import net.minecraft.world.entity.monster.Shulker;
import net.minecraft.world.entity.monster.Witch;
import net.minecraft.world.entity.monster.cubemob.SulfurCube;
import net.minecraft.world.entity.monster.hoglin.Hoglin;
import net.minecraft.world.entity.monster.illager.Evoker;
import net.minecraft.world.entity.monster.illager.Pillager;
import net.minecraft.world.entity.monster.illager.Vindicator;
import net.minecraft.world.entity.monster.piglin.Piglin;
import net.minecraft.world.entity.monster.piglin.PiglinBrute;
import net.minecraft.world.entity.monster.skeleton.Skeleton;
import net.minecraft.world.entity.monster.skeleton.Stray;
import net.minecraft.world.entity.monster.spider.Spider;
import net.minecraft.world.entity.monster.warden.Warden;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.monster.zombie.ZombieVillager;
import net.minecraft.world.entity.monster.zombie.ZombifiedPiglin;
import net.minecraft.world.entity.npc.villager.Villager;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.entity.raid.Raid;
import net.minecraft.world.entity.raid.Raider;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.entity.EntityInLevelCallback;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.phys.Vec3;

public final class VanillaDespawnOracle {
    /** SplitMix64 `GameRng` (crates/random/src/game.rs): `from_seed`, `next_u64`, and `next_int` (Lemire, rejection). */
    static final class Split extends LegacyRandomSource {
        long state;

        Split(long seed) {
            super(0L);
            this.state = seed;
        }

        static long mix64(long z) {
            z = (z ^ (z >>> 30)) * 0xBF58476D1CE4E5B9L;
            z = (z ^ (z >>> 27)) * 0x94D049BB133111EBL;
            return z ^ (z >>> 31);
        }

        long nextU64() {
            state += 0x9E3779B97F4A7C15L;
            return mix64(state);
        }

        @Override
        public int nextInt(int bound) {
            if (bound <= 0) {
                return 0;
            }
            long b = bound;
            long x = nextU64();
            // m = x * bound as u128: high = m >> 64, low = m as u64 (bound is positive, so the unsigned high word is
            // Math.multiplyHigh plus x's sign-extension term).
            long high = Math.multiplyHigh(x, b) + ((x >> 63) & b);
            long low = x * b;
            if (Long.compareUnsigned(low, b) < 0) {
                long threshold = Long.remainderUnsigned(-b, b);
                while (Long.compareUnsigned(low, threshold) < 0) {
                    x = nextU64();
                    high = Math.multiplyHigh(x, b) + ((x >> 63) & b);
                    low = x * b;
                }
            }
            return (int) high;
        }
    }

    /** A headless `ServerPlayer` of the case: only its position and spectator flag are read by `getNearestPlayer`. */
    static final class FakePlayer extends ServerPlayer {
        boolean spectator;

        // Never run: instances come from `VanillaEnchantOracle.make` (Unsafe), so no ServerPlayer state exists.
        FakePlayer() {
            super(null, null, null, null);
        }

        @Override
        public boolean isSpectator() {
            return spectator;
        }
    }

    static int nextId = 100;

    static Class<? extends Mob> mobClass(String name) {
        return switch (name) {
            case "minecraft:zombie" -> Zombie.class;
            case "minecraft:spider" -> Spider.class;
            case "minecraft:creeper" -> Creeper.class;
            case "minecraft:cod" -> Cod.class;
            case "minecraft:axolotl" -> Axolotl.class;
            case "minecraft:allay" -> Allay.class;
            case "minecraft:villager" -> Villager.class;
            case "minecraft:bat" -> Bat.class;
            case "minecraft:squid" -> Squid.class;
            case "minecraft:warden" -> Warden.class;
            case "minecraft:horse" -> Horse.class;
            case "minecraft:zombie_horse" -> ZombieHorse.class;
            case "minecraft:copper_golem" -> CopperGolem.class;
            case "minecraft:iron_golem" -> IronGolem.class;
            case "minecraft:snow_golem" -> SnowGolem.class;
            case "minecraft:hoglin" -> Hoglin.class;
            case "minecraft:skeleton" -> Skeleton.class;
            case "minecraft:stray" -> Stray.class;
            case "minecraft:zombie_villager" -> ZombieVillager.class;
            case "minecraft:zombified_piglin" -> ZombifiedPiglin.class;
            case "minecraft:pillager" -> Pillager.class;
            case "minecraft:vindicator" -> Vindicator.class;
            case "minecraft:evoker" -> Evoker.class;
            case "minecraft:ravager" -> Ravager.class;
            case "minecraft:witch" -> Witch.class;
            case "minecraft:enderman" -> Enderman.class;
            case "minecraft:piglin" -> Piglin.class;
            case "minecraft:piglin_brute" -> PiglinBrute.class;
            case "minecraft:wither" -> WitherBoss.class;
            case "minecraft:shulker" -> Shulker.class;
            case "minecraft:elder_guardian" -> ElderGuardian.class;
            case "minecraft:guardian" -> Guardian.class;
            case "minecraft:sulfur_cube" -> SulfurCube.class;
            case "minecraft:salmon" -> Salmon.class;
            case "minecraft:tropical_fish" -> TropicalFish.class;
            case "minecraft:pufferfish" -> Pufferfish.class;
            case "minecraft:cat" -> Cat.class;
            case "minecraft:ocelot" -> Ocelot.class;
            case "minecraft:chicken" -> Chicken.class;
            case "minecraft:wolf" -> Wolf.class;
            case "minecraft:parrot" -> Parrot.class;
            case "minecraft:nautilus" -> Nautilus.class;
            case "minecraft:zombie_nautilus" -> ZombieNautilus.class;
            case "minecraft:camel_husk" -> CamelHusk.class;
            default -> throw new IllegalArgumentException("mob " + name);
        };
    }

    static EntityType<?> entityType(String name) {
        return switch (name) {
            case "minecraft:zombie" -> EntityTypes.ZOMBIE;
            case "minecraft:spider" -> EntityTypes.SPIDER;
            case "minecraft:creeper" -> EntityTypes.CREEPER;
            case "minecraft:cod" -> EntityTypes.COD;
            case "minecraft:axolotl" -> EntityTypes.AXOLOTL;
            case "minecraft:allay" -> EntityTypes.ALLAY;
            case "minecraft:villager" -> EntityTypes.VILLAGER;
            case "minecraft:bat" -> EntityTypes.BAT;
            case "minecraft:squid" -> EntityTypes.SQUID;
            case "minecraft:warden" -> EntityTypes.WARDEN;
            case "minecraft:horse" -> EntityTypes.HORSE;
            case "minecraft:zombie_horse" -> EntityTypes.ZOMBIE_HORSE;
            case "minecraft:copper_golem" -> EntityTypes.COPPER_GOLEM;
            case "minecraft:iron_golem" -> EntityTypes.IRON_GOLEM;
            case "minecraft:snow_golem" -> EntityTypes.SNOW_GOLEM;
            case "minecraft:hoglin" -> EntityTypes.HOGLIN;
            case "minecraft:skeleton" -> EntityTypes.SKELETON;
            case "minecraft:stray" -> EntityTypes.STRAY;
            case "minecraft:zombie_villager" -> EntityTypes.ZOMBIE_VILLAGER;
            case "minecraft:zombified_piglin" -> EntityTypes.ZOMBIFIED_PIGLIN;
            case "minecraft:pillager" -> EntityTypes.PILLAGER;
            case "minecraft:vindicator" -> EntityTypes.VINDICATOR;
            case "minecraft:evoker" -> EntityTypes.EVOKER;
            case "minecraft:ravager" -> EntityTypes.RAVAGER;
            case "minecraft:witch" -> EntityTypes.WITCH;
            case "minecraft:enderman" -> EntityTypes.ENDERMAN;
            case "minecraft:piglin" -> EntityTypes.PIGLIN;
            case "minecraft:piglin_brute" -> EntityTypes.PIGLIN_BRUTE;
            case "minecraft:wither" -> EntityTypes.WITHER;
            case "minecraft:shulker" -> EntityTypes.SHULKER;
            case "minecraft:elder_guardian" -> EntityTypes.ELDER_GUARDIAN;
            case "minecraft:guardian" -> EntityTypes.GUARDIAN;
            case "minecraft:sulfur_cube" -> EntityTypes.SULFUR_CUBE;
            case "minecraft:salmon" -> EntityTypes.SALMON;
            case "minecraft:tropical_fish" -> EntityTypes.TROPICAL_FISH;
            case "minecraft:pufferfish" -> EntityTypes.PUFFERFISH;
            case "minecraft:cat" -> EntityTypes.CAT;
            case "minecraft:ocelot" -> EntityTypes.OCELOT;
            case "minecraft:chicken" -> EntityTypes.CHICKEN;
            case "minecraft:wolf" -> EntityTypes.WOLF;
            case "minecraft:parrot" -> EntityTypes.PARROT;
            case "minecraft:nautilus" -> EntityTypes.NAUTILUS;
            case "minecraft:zombie_nautilus" -> EntityTypes.ZOMBIE_NAUTILUS;
            case "minecraft:camel_husk" -> EntityTypes.CAMEL_HUSK;
            default -> throw new IllegalArgumentException("mob " + name);
        };
    }

    /** One defined value of the Entity constructor's own synced data (Entity), as VanillaMobCombatOracle. */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static void define(SynchedEntityData.Builder builder, String constant, Object value) throws Exception {
        java.lang.reflect.Field f = Entity.class.getDeclaredField(constant);
        f.setAccessible(true);
        builder.define((net.minecraft.network.syncher.EntityDataAccessor) f.get(null), value);
    }
    /** Write one entity-data value through a private `EntityDataAccessor` constant of `owner` (`entityData.set`). */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static <T> void sync(Entity m, Class<?> owner, String constant, T value) throws Exception {
        java.lang.reflect.Field f = owner.getDeclaredField(constant);
        f.setAccessible(true);
        m.getEntityData().set((EntityDataAccessor<T>) f.get(null), value);
    }

    /**
     * `Entity.setCustomName` (`Entity`) writes the synced name and nothing else. The virtual call would
     * reach `WitherBoss.setCustomName` (`WitherBoss`), which renames a boss bar this headless wither lacks;
     * `checkDespawn` only reads `hasCustomName`, which is this synced field.
     */
    static void setName(Mob mob) throws Exception {
        sync(mob, Entity.class, "DATA_CUSTOM_NAME", Optional.of(Component.literal("tagged")));
    }

    /** The current value of one synced-data accessor. */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static <T> T syncGet(Entity m, Class<?> owner, String constant) throws Exception {
        java.lang.reflect.Field f = owner.getDeclaredField(constant);
        f.setAccessible(true);
        return (T) m.getEntityData().get((EntityDataAccessor<T>) f.get(null));
    }

    /**
     * The mob's extra despawn-relevant state (`states` of the case), applied through vanilla's own setters —
     * `Mob.setCustomName`/`setPersistenceRequired`, `Leashable.setLeashedTo`, `PatrollingMonster.setPatrolTarget`,
     * `Raider.setCurrentRaid`, `ZombieVillager.startConverting`/`setVillagerXp`, `Piglin.holdInOffHand`/
     * `holdInMainHand`, `Mob.equipItemIfPossible`, `Enderman.setCarriedBlock`, `Chicken.setChickenJockey` —
     * or through the synced-data field where the setter also touches goal selectors the oracle never built
     * (`TamableAnimal.setTame`'s `reassessTameGoals`, `Ocelot.setTrusting`). `holder` is one extra headless
     * entity used as leash holder and vehicle; `checkDespawn` only reads `isLeashed`/`isPassenger` of the mob.
     */
    static void applyStates(Mob mob, VanillaBlockUpdateOracle.World level, JsonObject m, Entity holder) throws Exception {
        if (m.has("tick")) {
            VanillaEnchantOracle.set(Entity.class, mob, "tickCount", m.get("tick").getAsInt());
        }
        for (JsonElement s : m.getAsJsonArray("states")) {
            switch (s.getAsString()) {
                // `Entity.setCustomName` alone: name tags pin persistence through `Mob.setPersistenceRequired`
                // (`NameTagItem`), but `hasCustomName` also gates `removeWhenFarAway` of the fish family
                // (`AbstractFish`, `Axolotl`).
                case "named" -> setName(mob);
                case "tagged" -> {
                    setName(mob);
                    mob.setPersistenceRequired();
                }
                // `Leashable.setLeashedTo` (`:302-322`) with `synch` off (no chunk source to send the link packet).
                case "leashed" -> mob.setLeashedTo(holder, false);
                // `Entity.startRiding` reduces to `this.vehicle = holder` (`Entity`); the holder's
                // passenger list is unused by `checkDespawn`.
                case "passenger" -> VanillaEnchantOracle.set(Entity.class, mob, "vehicle", holder);
                // `TamableAnimal.setTame(true)` is flag 4 of `DATA_FLAGS_ID` (`:119-126`); the setter's side
                // effects rebuild goals the headless mob lacks, so the synced bit is set directly.
                case "tame" -> {
                    Byte flags = syncGet(mob, TamableAnimal.class, "DATA_FLAGS_ID");
                    sync(mob, TamableAnimal.class, "DATA_FLAGS_ID", (byte) (flags | 4));
                }
                case "trusting" -> sync(mob, Ocelot.class, "DATA_TRUSTING", true);
                case "jockey" -> VanillaMobCombatOracle.findMethod(Chicken.class, "setChickenJockey", boolean.class).invoke(mob, true);
                // `Raider.setCurrentRaid` (`Raider`): `requiresCustomPersistence` and `removeWhenFarAway`
                // read `getCurrentRaid() != null`, never the raid object.
                case "in_raid" -> ((Raider) mob).setCurrentRaid(VanillaEnchantOracle.make(Raid.class));
                case "patrolling" -> ((PatrollingMonster) mob).setPatrolTarget(new BlockPos(0, 64, 0));
                case "patrol_leader" -> ((PatrollingMonster) mob).setPatrolLeader(true);
                case "converting" -> VanillaMobCombatOracle.findMethod(ZombieVillager.class, "startConverting", java.util.UUID.class, int.class)
                        .invoke(mob, null, 1000);
                case "xp" -> ((ZombieVillager) mob).setVillagerXp(20);
                case "carried" -> ((Enderman) mob).setCarriedBlock(Blocks.DIRT.defaultBlockState());
                // `Piglin.holdInOffHand` (`Piglin`): persistent unless the item is the bartering
                // currency (the gold ingot, `PiglinAi.BARTERING_ITEM`, `PiglinAi`).
                case "gold" -> VanillaMobCombatOracle.findMethod(Piglin.class, "holdInOffHand", ItemStack.class)
                        .invoke(mob, new ItemStack(Items.GOLD_INGOT));
                case "loved" -> VanillaMobCombatOracle.findMethod(Piglin.class, "holdInOffHand", ItemStack.class)
                        .invoke(mob, new ItemStack(Items.GOLDEN_HELMET));
                case "equipped" -> {
                    if (mob instanceof Piglin) {
                        // `Piglin.holdInMainHand` (`Piglin`) — always persistent.
                        VanillaMobCombatOracle.findMethod(Piglin.class, "holdInMainHand", ItemStack.class)
                                .invoke(mob, new ItemStack(Items.CROSSBOW));
                    } else {
                        // `Mob.equipItemIfPossible` (`Mob`): `persistenceRequired = true` at `:546`.
                        mob.equipItemIfPossible(level, new ItemStack(Items.IRON_SWORD));
                    }
                }
                // `SulfurCube.pickUpItem`'s `setItemSlot(BODY, …)` (`SulfurCube`); `hasBodyItem()`
                // feeds `requiresCustomPersistence` (`:233-234`).
                case "body_item" -> mob.setItemSlot(EquipmentSlot.BODY, new ItemStack(Items.GUNPOWDER));
                default -> throw new IllegalArgumentException("state " + s.getAsString() + " on " + m.get("type"));
            }
        }
    }

    /**
     * An allocated mob of `name` in `level` at `at` (feet position), with the state `checkDespawn` reads: its type and
     * dimensions, its level and position, its random, and its synced data (fish buckets and axolotls read it).
     */
    static Mob mob(String name, VanillaBlockUpdateOracle.World level, Vec3 at, long seed) throws Exception {
        Class<? extends Mob> type = mobClass(name);
        EntityType<?> entityType = entityType(name);
        Mob m = VanillaEnchantOracle.make(type);
        VanillaEnchantOracle.set(Entity.class, m, "level", level);
        VanillaEnchantOracle.set(Entity.class, m, "id", nextId++);
        VanillaEnchantOracle.set(Entity.class, m, "position", at);
        VanillaEnchantOracle.set(Entity.class, m, "blockPosition", BlockPos.containing(at));
        VanillaEnchantOracle.set(Entity.class, m, "chunkPosition", new ChunkPos((int) Math.floor(at.x) >> 4, (int) Math.floor(at.z) >> 4));
        VanillaEnchantOracle.set(Entity.class, m, "deltaMovement", Vec3.ZERO);
        VanillaEnchantOracle.set(Entity.class, m, "random", new Split(seed));
        VanillaEnchantOracle.set(Entity.class, m, "passengers", ImmutableList.of());
        VanillaEnchantOracle.set(Entity.class, m, "type", entityType);
        VanillaEnchantOracle.set(Entity.class, m, "levelCallback", EntityInLevelCallback.NULL);
        VanillaEnchantOracle.set(LivingEntity.class, m, "activeEffects", new java.util.HashMap<>());
        // `LivingEntity.remove` clears the brain's memories (LivingEntity): an empty brain is enough.
        Brain<?> brain = VanillaEnchantOracle.make(Brain.class);
        VanillaEnchantOracle.set(Brain.class, brain, "memories", new java.util.HashMap<>());
        VanillaEnchantOracle.set(LivingEntity.class, m, "brain", brain);
        VanillaEnchantOracle.set(LivingEntity.class, m, "combatTracker", new net.minecraft.world.damagesource.CombatTracker(m));
        // The field initialisers of `LivingEntity.equipment`, `Mob.dropChances` and `Mob.goalSelector`/`targetSelector`
        // (`Mob`) do not run under Unsafe allocation. The selectors matter because `equipItemIfPossible`
        // reaches `AbstractSkeleton.reassessWeaponGoal` (`:150`), which edits `goalSelector`.
        VanillaEnchantOracle.set(LivingEntity.class, m, "equipment", new EntityEquipment());
        VanillaEnchantOracle.set(Mob.class, m, "dropChances", DropChances.DEFAULT);
        VanillaEnchantOracle.set(Mob.class, m, "goalSelector", new GoalSelector());
        VanillaEnchantOracle.set(Mob.class, m, "targetSelector", new GoalSelector());
        // `AbstractSkeleton`'s `bowGoal`/`meleeGoal` field initialisers (AbstractSkeleton) do not run either,
        // and `equipItemIfPossible` reaches `reassessWeaponGoal` (`:134-146`), which adds them to `goalSelector`.
        if (m instanceof AbstractSkeleton skeleton) {
            VanillaEnchantOracle.set(AbstractSkeleton.class, m, "bowGoal", new RangedBowAttackGoal<>(skeleton, 1.0, 20, 15.0F));
            VanillaEnchantOracle.set(AbstractSkeleton.class, m, "meleeGoal", new MeleeAttackGoal(skeleton, 1.2, false));
        }
        SynchedEntityData.Builder builder = new SynchedEntityData.Builder(m);
        define(builder, "DATA_SHARED_FLAGS_ID", (byte) 0);
        define(builder, "DATA_AIR_SUPPLY_ID", VanillaMobCombatOracle.findMethod(Entity.class, "getMaxAirSupply").invoke(m));
        define(builder, "DATA_CUSTOM_NAME_VISIBLE", false);
        define(builder, "DATA_CUSTOM_NAME", Optional.empty());
        define(builder, "DATA_SILENT", false);
        define(builder, "DATA_NO_GRAVITY", false);
        define(builder, "DATA_POSE", net.minecraft.world.entity.Pose.STANDING);
        define(builder, "DATA_TICKS_FROZEN", 0);
        VanillaMobCombatOracle.findMethod(type, "defineSynchedData", SynchedEntityData.Builder.class).invoke(m, builder);
        VanillaEnchantOracle.set(Entity.class, m, "entityData", builder.build());
        VanillaEnchantOracle.set(Entity.class, m, "dimensions", entityType.getDimensions());
        VanillaEnchantOracle.set(Entity.class, m, "eyeHeight", entityType.getDimensions().eyeHeight());
        return m;
    }

    static int noActionTime(Mob m) throws Exception {
        java.lang.reflect.Field f = LivingEntity.class.getDeclaredField("noActionTime");
        f.setAccessible(true);
        return f.getInt(m);
    }

    static FakePlayer player(VanillaBlockUpdateOracle.World level, JsonObject p) throws Exception {
        FakePlayer fp = VanillaEnchantOracle.make(FakePlayer.class);
        VanillaEnchantOracle.set(Entity.class, fp, "level", level);
        VanillaEnchantOracle.set(Entity.class, fp, "position", new Vec3(p.get("x").getAsDouble(), p.get("y").getAsDouble(), p.get("z").getAsDouble()));
        fp.spectator = p.get("spectator").getAsBoolean();
        return fp;
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        VanillaBlockUpdateOracle.World.despawnDifficulty = c.get("peaceful").getAsBoolean() ? Difficulty.PEACEFUL : Difficulty.NORMAL;
        List<ServerPlayer> players = new ArrayList<>();
        for (JsonElement e : c.getAsJsonArray("players")) {
            players.add(player(level, e.getAsJsonObject()));
        }
        VanillaBlockUpdateOracle.World.despawnPlayers = players;
        // One headless entity per case serves every leash holder and vehicle (`Entity.startRiding`'s
        // `this.vehicle = holder`, `Leashable.setLeashedTo`'s `new LeashData(holder)`); `checkDespawn` only
        // reads `isPassenger`/`isLeashed` on the mob, so the holder needs no state of its own.
        Entity holder = VanillaEnchantOracle.make(Zombie.class);
        VanillaEnchantOracle.set(Entity.class, holder, "level", level);
        // `Entity.removeVehicle` reads the vehicle's position for its dismount event (Entity).
        VanillaEnchantOracle.set(Entity.class, holder, "position", Vec3.ZERO);
        VanillaEnchantOracle.set(Entity.class, holder, "id", nextId++);
        VanillaEnchantOracle.set(Entity.class, holder, "passengers", ImmutableList.of());
        List<Mob> mobs = new ArrayList<>();
        for (JsonElement e : c.getAsJsonArray("mobs")) {
            JsonObject m = e.getAsJsonObject();
            Vec3 at = new Vec3(m.get("x").getAsDouble(), m.get("y").getAsDouble(), m.get("z").getAsDouble());
            Mob mob = mob(m.get("type").getAsString(), level, at, m.get("seed").getAsLong());
            java.lang.reflect.Field na = LivingEntity.class.getDeclaredField("noActionTime");
            na.setAccessible(true);
            na.setInt(mob, m.get("no_action").getAsInt());
            if (m.get("persist").getAsBoolean()) {
                mob.setPersistenceRequired();
            }
            if (m.get("bucket").getAsBoolean()) {
                VanillaMobCombatOracle.findMethod(mob.getClass(), "setFromBucket", boolean.class).invoke(mob, true);
            }
            applyStates(mob, level, m, holder);
            mobs.add(mob);
        }
        StringBuilder out = new StringBuilder();
        int ticks = c.get("ticks").getAsInt();
        for (int t = 0; t < ticks; t++) {
            for (int i = 0; i < mobs.size(); i++) {
                Mob mob = mobs.get(i);
                if (mob.isRemoved()) {
                    continue;
                }
                mob.checkDespawn();
                out.append("t ").append(t).append(" m ").append(i).append(' ')
                    .append(mob.isRemoved() ? 1 : 0).append(' ').append(noActionTime(mob)).append('\n');
            }
        }
        return out.toString().stripTrailing();
    }

    public static void main(String[] args) throws Exception {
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
        level.registries = ParityData.access;
        level.cells = new HashMap<>();
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        VanillaEnchantOracle.set(net.minecraft.server.level.ServerLevel.class, level, "chunkSource",
            VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Chunks.class));
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    String result = run(level, c);
                    if (!result.isEmpty()) {
                        out.println(result);
                    }
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
