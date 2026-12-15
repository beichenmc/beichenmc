// Splash and lingering potions for the splash differential harness (tools/parity/test_splash_parity.py). Each case
// lands a real ThrownSplashPotion or ThrownLingeringPotion at its hit location on the headless ServerLevel of
// VanillaBlockUpdateOracle, among living entities placed by the case, and runs vanilla's own code:
// - AbstractThrownPotion.onHit's order (AbstractThrownPotion): the private affectEntitiesAround
//   (AbstractThrownPotion, called by reflection), then onHitAsPotion when the contents have effects.
//   ThrownSplashPotion.onHitAsPotion (ThrownSplashPotion) and ThrownLingeringPotion.onHitAsPotion
//   (ThrownLingeringPotion) run unchanged; the cloud they add is captured by the level's addFreshEntity.
// - AreaEffectCloud.serverTick (AreaEffectCloud, private, called by reflection) once per cloud tick,
//   with tickCount set as Entity.tick would (the rest of Entity.tick is not part of the state).
// Entities are allocated without constructors (VanillaEnchantOracle.make) with their dimensions, attributes and
// position set by reflection; health is held in a field (synced data needs Entity's constructor), as in
// VanillaEffectOracle. Mob stand-ins (Mob, Ender) keep the vanilla overrides the splash path reads:
// isSensitiveToWater (Blaze, Strider, Enderman), isAffectedByPotions
// (ArmorStand) and the hurt path of an Enderman (Enderman, without the RNG teleport).
// Outside the harness's reach: block douse (AbstractThrownPotion) and the owner's stats and advancements.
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
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.tags.PotionTags;
import net.minecraft.util.Mth;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.AreaEffectCloud;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.projectile.ProjectileUtil;
import net.minecraft.world.entity.projectile.throwableitemprojectile.AbstractThrownPotion;
import net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownLingeringPotion;
import net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownSplashPotion;
import net.minecraft.world.food.FoodData;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.alchemy.Potion;
import net.minecraft.world.item.alchemy.PotionContents;
import net.minecraft.core.Direction;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.EntityHitResult;
import net.minecraft.world.phys.HitResult;
import net.minecraft.world.phys.Vec3;

/**
 * One case per line, input keys: {@code potion} (splash|lingering), {@code potion_name} (null or a vanilla potion),
 * {@code effects} (custom {@code MobEffectInstance}s), {@code scale} (POTION_DURATION_SCALE), {@code age} (the
 * projectile's tickCount, the margin of ProjectileUtil.computeMargin), {@code impact} (the hit location: the
 * projectile's position at onHit, ThrowableProjectile), {@code hit} (index of the entity hit, or -1 for a
 * block), {@code entities} ({@code kind}, {@code feet}, {@code hp}, {@code fire}), {@code ticks} (cloud ticks after
 * the impact). Output per case: {@code potion}/{@code effect} boxes, one {@code ent} line per entity (its state
 * before the impact), one {@code st} line per entity after the impact and after each cloud tick, and for a lingering
 * potion {@code cloud} and one {@code tick} line per cloud tick. Floats and doubles print as IEEE hex bits.
 */
public final class VanillaSplashOracle {
    /** A zombie-family stand-in with the health field, the 20-tick hurt window and the potion overrides below. */
    static class Mob extends Zombie {
        float hp;
        boolean sensitive;
        boolean affected = true;

        /** The zombie constructor (Zombie) sets the Entity fields the position code reads; the type is set per kind. */
        Mob(VanillaBlockUpdateOracle.World level) {
            super(EntityTypes.ZOMBIE, level);
        }

        @Override
        public float getHealth() {
            return this.hp;
        }

        @Override
        public void setHealth(final float health) {
            this.hp = Math.clamp(health, 0.0F, this.getMaxHealth());
        }

        @Override
        public boolean isSensitiveToWater() {
            return this.sensitive;
        }

        @Override
        public boolean isAffectedByPotions() {
            return this.affected && !this.isDeadOrDying();
        }

        @Override
        public boolean hurtServer(final ServerLevel level, final DamageSource source, final float damage) {
            return hurtBody(level, source, damage);
        }

        /** LivingEntity.hurtServer (LivingEntity) statement by statement, as VanillaEffectOracle.Victim. */
        final boolean hurtBody(final ServerLevel level, final DamageSource source, float damage) {
            if (this.isInvulnerableTo(level, source) || this.isDeadOrDying()) {
                return false;
            }
            if (source.is(net.minecraft.tags.DamageTypeTags.IS_FIRE) && this.hasEffect(MobEffects.FIRE_RESISTANCE)) {
                return false;
            }
            if (damage < 0.0F) {
                damage = 0.0F;
            }
            if (Float.isNaN(damage) || Float.isInfinite(damage)) {
                damage = 3.4028235E38F;
            }
            if (this.damageCooldownTime > 10.0F && !source.is(net.minecraft.tags.DamageTypeTags.BYPASSES_COOLDOWN)) {
                if (damage <= this.lastHurt) {
                    return false;
                }
                this.actuallyHurt(level, source, damage - this.lastHurt);
                this.lastHurt = damage;
            } else {
                this.lastHurt = damage;
                this.damageCooldownTime = 20;
                this.actuallyHurt(level, source, damage);
                this.hurtDuration = 10;
                this.hurtTime = this.hurtDuration;
            }
            return true;
        }
    }

    /** An Enderman: a potion's damage needs the hurts-water-sensitive tag (Enderman). */
    static final class Ender extends Mob {
        Ender(VanillaBlockUpdateOracle.World level) {
            super(level);
        }

        @Override
        public boolean hurtServer(final ServerLevel level, final DamageSource source, final float damage) {
            if (this.isInvulnerableTo(level, source)) {
                return false;
            }
            if (source.getDirectEntity() instanceof AbstractThrownPotion potion) {
                PotionContents contents = potion.getItem().getOrDefault(DataComponents.POTION_CONTENTS, PotionContents.EMPTY);
                return contents.is(PotionTags.HURTS_WATER_SENSITIVE_ENTITIES) ? hurtBody(level, source, damage) : false;
            }
            return hurtBody(level, source, damage);
        }
    }

    // A survival player is VanillaEffectOracle.Melee (its client, abilities and food are set in spawn).

    /** The first entity id of a case: the case's entities take SPAWN_ID + their index. */
    static final int SPAWN_ID = 1_000_000;

    static String hex(double d) {
        return String.format("%016x", Double.doubleToRawLongBits(d));
    }

    static String box(AABB b) {
        return hex(b.minX) + " " + hex(b.minY) + " " + hex(b.minZ) + " " + hex(b.maxX) + " " + hex(b.maxY) + " " + hex(b.maxZ);
    }

    static Vec3 vec(JsonArray a) {
        return new Vec3(a.get(0).getAsDouble(), a.get(1).getAsDouble(), a.get(2).getAsDouble());
    }

    /** `id` is the entity id: Entity.equals and hashCode are the id (Entity), so the entities of one case need distinct ids. */
    static LivingEntity spawn(String kind, VanillaBlockUpdateOracle.World level, Vec3 feet, float hp, int fire, int id) throws Exception {
        EntityType<?> type = switch (kind) {
            case "zombie" -> EntityTypes.ZOMBIE;
            case "skeleton" -> EntityTypes.SKELETON;
            case "blaze" -> EntityTypes.BLAZE;
            case "enderman" -> EntityTypes.ENDERMAN;
            case "strider" -> EntityTypes.STRIDER;
            case "armor_stand" -> EntityTypes.ARMOR_STAND;
            case "player" -> EntityTypes.PLAYER;
            default -> throw new IllegalArgumentException("kind " + kind);
        };
        LivingEntity e;
        if (kind.equals("player")) {
            VanillaEffectOracle.Melee p = VanillaEnchantOracle.make(VanillaEffectOracle.Melee.class);
            VanillaCombatOracle.setAny(p, "connection", VanillaEnchantOracle.make(VanillaEffectOracle.Sink.class));
            VanillaCombatOracle.setAny(p, "foodData", new FoodData());
            VanillaCombatOracle.setAny(p, "abilities", new Abilities());
            p.hp = hp;
            e = p;
        } else {
            Mob m = kind.equals("enderman") ? new Ender(level) : new Mob(level);
            m.sensitive = kind.equals("blaze") || kind.equals("strider") || kind.equals("enderman");
            m.affected = !kind.equals("armor_stand");
            m.hp = hp;
            e = m;
        }
        VanillaCombatOracle.setAny(e, "type", type);
        VanillaCombatOracle.setAny(e, "dimensions", type.getDimensions());
        VanillaCombatOracle.setAny(e, "level", level);
        VanillaCombatOracle.setAny(e, "random", RandomSource.create(1L));
        AttributeMap attributes = new AttributeMap(kind.equals("player")
            ? net.minecraft.world.entity.player.Player.createAttributes().build()
            : LivingEntity.createLivingAttributes().build());
        if (kind.equals("enderman")) {
            attributes.getInstance(Attributes.MAX_HEALTH).setBaseValue(40.0);
        }
        VanillaCombatOracle.setAny(e, "attributes", attributes);
        VanillaCombatOracle.setAny(e, "activeEffects", new HashMap<Holder<MobEffect>, MobEffectInstance>());
        VanillaCombatOracle.setAny(e, "equipment", new EntityEquipment());
        VanillaCombatOracle.setAny(e, "passengers", com.google.common.collect.ImmutableList.of());
        VanillaCombatOracle.setAny(e, "id", id);
        VanillaCombatOracle.setAny(e, "lastClimbablePos", Optional.empty());
        VanillaCombatOracle.setAny(e, "combatTracker", new net.minecraft.world.damagesource.CombatTracker(e));
        VanillaCombatOracle.setAny(e, "remainingFireTicks", fire);
        if (kind.equals("player")) {
            // ServerPlayer.gameMode() reads the game mode's type (ServerPlayer); the mode is SURVIVAL.
            net.minecraft.server.level.ServerPlayerGameMode gameMode = VanillaEnchantOracle.make(net.minecraft.server.level.ServerPlayerGameMode.class);
            VanillaCombatOracle.setAny(gameMode, "gameModeForPlayer", net.minecraft.world.level.GameType.SURVIVAL);
            VanillaCombatOracle.setAny(e, "gameMode", gameMode);
        }
        // Entity.setPos (Entity for setPosRaw) with the fields the Entity constructor sets (Entity);
        // a player is allocated, so its position fields get the constructor's defaults first.
        if (kind.equals("player")) {
            VanillaCombatOracle.setAny(e, "position", Vec3.ZERO);
            VanillaCombatOracle.setAny(e, "blockPosition", BlockPos.ZERO);
            VanillaCombatOracle.setAny(e, "chunkPosition", net.minecraft.world.level.ChunkPos.ZERO);
            VanillaCombatOracle.setAny(e, "levelCallback", net.minecraft.world.level.entity.EntityInLevelCallback.NULL);
            // The allocated player also lacks the Entity constructor's remaining defaults the splash paths read:
            // `isSilent` reads `entityData` (the synced values Entity/Player define) and `isInWater` reads
            // `fluidInteraction`, both null without the constructor (VanillaMobCombatOracle's player spawn).
            VanillaCombatOracle.setAny(e, "fluidInteraction", new net.minecraft.world.entity.EntityFluidInteraction());
            VanillaCombatOracle.setAny(e, "deltaMovement", Vec3.ZERO);
            VanillaEnchantOracle.set(Entity.class, e, "eyeHeight", type.getDimensions().eyeHeight());
            net.minecraft.network.syncher.SynchedEntityData.Builder builder = new net.minecraft.network.syncher.SynchedEntityData.Builder(e);
            VanillaMobCombatOracle.define(builder, "DATA_SHARED_FLAGS_ID", (byte) 0);
            VanillaMobCombatOracle.define(builder, "DATA_AIR_SUPPLY_ID", VanillaMobCombatOracle.findMethod(Entity.class, "getMaxAirSupply").invoke(e));
            VanillaMobCombatOracle.define(builder, "DATA_CUSTOM_NAME_VISIBLE", false);
            VanillaMobCombatOracle.define(builder, "DATA_CUSTOM_NAME", java.util.Optional.empty());
            VanillaMobCombatOracle.define(builder, "DATA_SILENT", false);
            VanillaMobCombatOracle.define(builder, "DATA_NO_GRAVITY", false);
            VanillaMobCombatOracle.define(builder, "DATA_POSE", net.minecraft.world.entity.Pose.STANDING);
            VanillaMobCombatOracle.define(builder, "DATA_TICKS_FROZEN", 0);
            VanillaMobCombatOracle.findMethod(net.minecraft.world.entity.player.Player.class, "defineSynchedData", net.minecraft.network.syncher.SynchedEntityData.Builder.class).invoke(e, builder);
            VanillaEnchantOracle.set(Entity.class, e, "entityData", builder.build());
        }
        e.setPos(feet.x, feet.y, feet.z);
        return e;
    }

    static PotionContents contents(JsonObject c) throws Exception {
        Optional<Holder<Potion>> potion = Optional.empty();
        if (c.has("potion_name") && !c.get("potion_name").isJsonNull()) {
            potion = Optional.of(BuiltInRegistries.POTION.getOrThrow(
                ResourceKey.create(Registries.POTION, Identifier.parse(c.get("potion_name").getAsString()))));
        }
        List<MobEffectInstance> custom = new ArrayList<>();
        for (JsonElement x : c.getAsJsonArray("effects")) {
            custom.add(VanillaEffectOracle.instance(x.getAsJsonObject()));
        }
        return new PotionContents(potion, Optional.empty(), custom, Optional.empty());
    }

    /** `st i h abs fire fx` for every entity (the effect state the oracle compares). */
    static void states(List<String> lines, List<LivingEntity> list, String tag) throws Exception {
        for (int i = 0; i < list.size(); i++) {
            LivingEntity e = list.get(i);
            List<MobEffectInstance> fx = new ArrayList<>(e.getActiveEffectsMap().values());
            fx.sort(Comparator.comparingInt(f -> BuiltInRegistries.MOB_EFFECT.getId(f.getEffect().value())));
            StringBuilder sb = new StringBuilder(tag + " " + i + " h=" + VanillaCombatOracle.hex(e.getHealth())
                + " abs=" + VanillaCombatOracle.hex(e.getAbsorptionAmount()) + " fire=" + e.getRemainingFireTicks() + " fx=[");
            for (MobEffectInstance f : fx) {
                sb.append(VanillaEffectOracle.effectText(f)).append(';');
            }
            lines.add(sb.append(']').toString());
        }
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        boolean lingering = c.get("potion").getAsString().equals("lingering");
        PotionContents contents = contents(c);
        float scale = c.get("scale").getAsFloat();
        ItemStack stack = new ItemStack(lingering ? Items.LINGERING_POTION : Items.SPLASH_POTION);
        stack.set(DataComponents.POTION_CONTENTS, contents);
        stack.set(DataComponents.POTION_DURATION_SCALE, scale);

        level.spawned.clear();
        List<LivingEntity> list = new ArrayList<>();
        for (JsonElement x : c.getAsJsonArray("entities")) {
            JsonObject o = x.getAsJsonObject();
            LivingEntity e = spawn(o.get("kind").getAsString(), level, vec(o.getAsJsonArray("feet")),
                o.get("hp").getAsFloat(), o.get("fire").getAsInt(), SPAWN_ID + list.size());
            list.add(e);
            level.spawned.add(e);
        }
        Vec3 impact = vec(c.getAsJsonArray("impact"));
        int age = c.get("age").getAsInt();
        ThrownSplashPotion splash = null;
        ThrownLingeringPotion lingeringPotion = null;
        AbstractThrownPotion projectile;
        if (lingering) {
            lingeringPotion = new ThrownLingeringPotion(EntityTypes.LINGERING_POTION, level);
            projectile = lingeringPotion;
        } else {
            splash = new ThrownSplashPotion(EntityTypes.SPLASH_POTION, level);
            projectile = splash;
        }
        projectile.setPos(impact.x, impact.y, impact.z);
        projectile.setItem(stack);
        VanillaCombatOracle.setAny(projectile, "tickCount", age);
        int hit = c.get("hit").getAsInt();
        HitResult result = hit >= 0
            ? new EntityHitResult(list.get(hit), impact)
            : new BlockHitResult(impact, Direction.UP, BlockPos.containing(impact.x, impact.y, impact.z), false);

        // Clone of onHitAsPotion's inputs (AbstractThrownPotion, ThrownSplashPotion).
        AABB potionAabb = projectile.getBoundingBox().move(result.getLocation().subtract(projectile.position()));
        AABB effectAabb = potionAabb.inflate(4.0, 2.0, 4.0);
        double margin = ProjectileUtil.computeMargin(projectile);
        List<String> lines = new ArrayList<>();
        lines.add("potion " + box(potionAabb));
        lines.add("effect " + box(effectAabb));
        List<LivingEntity> listed = level.getEntitiesOfClass(LivingEntity.class, effectAabb);
        for (int i = 0; i < list.size(); i++) {
            LivingEntity e = list.get(i);
            boolean in = listed.contains(e);
            boolean aff = e.isAffectedByPotions();
            String dist = "-";
            if (in && aff) {
                dist = hex(potionAabb.distanceToSqr(e.getBoundingBox().inflate(margin)));
            }
            lines.add("ent " + i + " list=" + (in ? 1 : 0) + " aff=" + (aff ? 1 : 0) + " inv=" + (e.isInvertedHealAndHarm() ? 1 : 0)
                + " sens=" + (e.isSensitiveToWater() ? 1 : 0) + " dist=" + dist + " bb=" + box(e.getBoundingBox()));
        }

        // AbstractThrownPotion.onHit (AbstractThrownPotion): the water tags, then the class body.
        Method affect = AbstractThrownPotion.class.getDeclaredMethod("affectEntitiesAround", ServerLevel.class, PotionContents.class);
        affect.setAccessible(true);
        affect.invoke(projectile, level, contents);
        if (contents.hasEffects()) {
            if (lingeringPotion != null) {
                lingeringPotion.onHitAsPotion(level, stack, result);
            } else {
                splash.onHitAsPotion(level, stack, result);
            }
        }
        states(lines, list, "st");

        if (lingeringPotion != null) {
            AreaEffectCloud cloud = null;
            for (Entity e : level.spawned) {
                if (e instanceof AreaEffectCloud found) {
                    cloud = found;
                }
            }
            if (cloud == null) {
                lines.add("cloud none");
                return String.join("\n", lines);
            }
            lines.add("cloud pos=" + hex(cloud.getX()) + " " + hex(cloud.getY()) + " " + hex(cloud.getZ())
                + " r=" + VanillaCombatOracle.hex(cloud.getRadius()) + " dur=" + cloud.getDuration() + " wait=" + cloud.getWaitTime()
                + " rpt=" + VanillaCombatOracle.hex(cloud.getRadiusPerTick()) + " ruse=" + VanillaCombatOracle.hex(cloud.getRadiusOnUse()));
            Method server = AreaEffectCloud.class.getDeclaredMethod("serverTick", ServerLevel.class);
            server.setAccessible(true);
            int ticks = c.get("ticks").getAsInt();
            for (int t = 1; t <= ticks; t++) {
                if (!cloud.isRemoved()) {
                    VanillaCombatOracle.setAny(cloud, "tickCount", t);
                    try {
                        server.invoke(cloud, level);
                    } catch (java.lang.reflect.InvocationTargetException x) {
                        // discard() reaches the level's entity callback, which the headless level does not have;
                        // the removal flag is set before that call.
                        if (!(x.getCause() instanceof NullPointerException) || !cloud.isRemoved()) {
                            throw x;
                        }
                    }
                }
                StringBuilder sb = new StringBuilder("tick " + t + " gone=" + (cloud.isRemoved() ? 1 : 0)
                    + " r=" + VanillaCombatOracle.hex(cloud.getRadius()) + " dur=" + cloud.getDuration()
                    + " waiting=" + (cloud.isWaiting() ? 1 : 0) + " victims=[");
                Map<?, ?> victims = (Map<?, ?>) VanillaEnchantOracle.field(AreaEffectCloud.class, cloud, "victims");
                List<String> parts = new ArrayList<>();
                for (Map.Entry<?, ?> v : victims.entrySet()) {
                    // Vanilla prunes expired victims only on its 5-tick sweep; an expired entry no longer protects anything.
                    if ((Integer) v.getValue() <= t) {
                        continue;
                    }
                    parts.add(list.indexOf(v.getKey()) + ":" + v.getValue());
                }
                parts.sort(Comparator.naturalOrder());
                sb.append(String.join(",", parts)).append(']');
                lines.add(sb.toString());
                states(lines, list, "st");
                if (cloud.isRemoved()) {
                    break;
                }
            }
        }
        return String.join("\n", lines);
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
        VanillaEnchantOracle.set(net.minecraft.world.level.Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        level.log = new StringBuilder();
        // ServerLevel.addFreshEntity adds to this list (VanillaBlockUpdateOracle): the cloud a potion adds lands here.
        level.spawned = new ArrayList<>();
        level.entities = level.spawned;
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var cases = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) cases::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(level, c));
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
