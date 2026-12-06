// Damage and melee values for the combat differential harness (tools/parity/test_combat_parity.py): the
// protected LivingEntity damage pipeline (getDamageAfterArmorAbsorb, getDamageAfterMagicAbsorb through the
// actuallyHurt order), the attack-strength helpers of Player, the knockback of a weapon, the critical-hit gate
// and the composition of Player.attack's damage numbers. Entities are allocated without constructors (as
// VanillaEnchantOracle does) on the headless ServerLevel of VanillaBlockUpdateOracle; the attributes, the active
// effects, the equipment and the inventory are set by reflection. Protected members are reached from subclasses
// defined here (Victim, Melee), so no method is made public.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;
import com.google.gson.JsonElement;

/**
 * One case per line: `{"op": ..., ...}`. Output per case: `value <text>` with floats as IEEE bits, or
 * `oracle error <message>` when vanilla throws.
 *
 * Ops:
 * <ul>
 * <li>{@code hurt}: {@code damage_type}, {@code damage}, {@code armor} and {@code armor_toughness} (the attribute
 *     values), {@code resistance} (amplifier or absent), {@code slots} (slot name to enchant map). The result is
 *     {@code getDamageAfterMagicAbsorb(getDamageAfterArmorAbsorb(d))}, the two steps {@code actuallyHurt} runs
 *     (LivingEntity).</li>
 * <li>{@code knockback}: {@code weapon} (enchant map on a diamond sword in the attacker's hand), {@code
 *     attack_knockback}; the result is {@code getKnockback(target, source)}.</li>
 * <li>{@code strength}: {@code attack_speed} (double), {@code ticks}; the delay, the scale at 0.5 and the
 *     {@code baseDamageScaleFactor}.</li>
 * <li>{@code crit}: the {@code canCriticalAttack} gate ({@code fall}, {@code ground}, {@code climb}, {@code water},
 *     {@code blind}, {@code passenger}, {@code sprint}).</li>
 * <li>{@code attack}: the damage numbers of {@code Player.attack} (Player) for a sword with
 *     {@code weapon}, {@code attack_damage}, {@code attack_speed}, {@code attack_knockback}, {@code ticks} and the
 *     crit inputs above; the target is a zombie.</li>
 * </ul>
 */
public final class VanillaCombatOracle {
    /** A zombie whose protected damage methods the oracle reaches. */
    static final class Victim extends Zombie {
        Victim() {
            super(null, null);
        }

        float armor(DamageSource source, float damage) {
            return getDamageAfterArmorAbsorb(source, damage);
        }

        float magic(DamageSource source, float damage) {
            return getDamageAfterMagicAbsorb(source, damage);
        }

        float knockbackTo(Entity target, DamageSource source) {
            return getKnockback(target, source);
        }
    }

    /** A server player with its sprint, ground, climb, water and passenger flags set by the case. */
    static final class Melee extends ServerPlayer {
        boolean sprinting;
        boolean groundFlag = true;
        boolean climbing;
        boolean inWaterFlag;
        boolean passengerFlag;

        Melee() {
            super(null, null, null, null);
        }

        @Override
        public boolean isSprinting() {
            return sprinting;
        }

        @Override
        public boolean onGround() {
            return groundFlag;
        }

        @Override
        public boolean onClimbable() {
            return climbing;
        }

        @Override
        public boolean isInWater() {
            return inWaterFlag;
        }

        @Override
        public boolean isPassenger() {
            return passengerFlag;
        }

        @Override
        public boolean isAutoSpinAttack() {
            return false;
        }

        float enchanted(Entity target, float damage, DamageSource source) {
            return getEnchantedDamage(target, damage, source);
        }

        float knockbackTo(Entity target, DamageSource source) {
            return getKnockback(target, source);
        }
    }

    static String hex(float value) {
        return String.format("%08x", Float.floatToRawIntBits(value));
    }

    static void setAny(Object target, String name, Object value) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                f.set(target, value);
                return;
            } catch (NoSuchFieldException e) {
                // Walk to the declaring superclass.
            }
        }
        throw new NoSuchFieldException(name);
    }

    static DamageSource source(String damageType) {
        return new DamageSource(ParityData.lookup.lookupOrThrow(Registries.DAMAGE_TYPE)
            .getOrThrow(ResourceKey.create(Registries.DAMAGE_TYPE, Identifier.parse(damageType))));
    }

    static Victim victim(VanillaBlockUpdateOracle.World level, JsonObject slots) throws Exception {
        Victim v = VanillaEnchantOracle.make(Victim.class);
        setAny(v, "type", EntityTypes.ZOMBIE);
        setAny(v, "position", new Vec3(0.5, 64.0, 0.5));
        setAny(v, "random", RandomSource.create(1L));
        setAny(v, "level", level);
        setAny(v, "attributes", new AttributeMap(LivingEntity.createLivingAttributes().build()));
        setAny(v, "activeEffects", new HashMap<Holder<MobEffect>, MobEffectInstance>());
        EntityEquipment equipment = new EntityEquipment();
        setAny(v, "equipment", equipment);
        if (slots != null) {
            for (String name : slots.keySet()) {
                EquipmentSlot slot = VanillaEnchantOracle.slot(name);
                equipment.set(slot, VanillaEnchantOracle.stack(VanillaEnchantOracle.itemFor(slot), slots.getAsJsonObject(name)));
            }
        }
        return v;
    }

    static void effects(LivingEntity entity, JsonObject c) throws Exception {
        if (c.has("resistance") && !c.get("resistance").isJsonNull()) {
            Map<Holder<MobEffect>, MobEffectInstance> effects = new HashMap<>();
            effects.put(MobEffects.RESISTANCE, new MobEffectInstance(MobEffects.RESISTANCE, 1000, c.get("resistance").getAsInt()));
            setAny(entity, "activeEffects", effects);
        }
        if (c.has("blind") && c.get("blind").getAsBoolean()) {
            Map<Holder<MobEffect>, MobEffectInstance> effects = new HashMap<>();
            effects.put(MobEffects.BLINDNESS, new MobEffectInstance(MobEffects.BLINDNESS, 1000, 0));
            setAny(entity, "activeEffects", effects);
        }
    }

    static Melee melee(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Melee p = VanillaEnchantOracle.make(Melee.class);
        setAny(p, "type", EntityTypes.PLAYER);
        setAny(p, "position", new Vec3(0.5, 64.0, 0.5));
        setAny(p, "random", RandomSource.create(1L));
        setAny(p, "level", level);
        setAny(p, "attributes", new AttributeMap(Player.createAttributes().build()));
        setAny(p, "activeEffects", new HashMap<Holder<MobEffect>, MobEffectInstance>());
        EntityEquipment equipment = new EntityEquipment();
        setAny(p, "equipment", equipment);
        setAny(p, "inventory", new Inventory(p, equipment));
        p.getAttributes().getInstance(Attributes.ATTACK_SPEED).setBaseValue(c.get("attack_speed").getAsDouble());
        if (c.has("attack_damage")) {
            p.getAttributes().getInstance(Attributes.ATTACK_DAMAGE).setBaseValue(c.get("attack_damage").getAsDouble());
        }
        if (c.has("attack_knockback")) {
            p.getAttributes().getInstance(Attributes.ATTACK_KNOCKBACK).setBaseValue(c.get("attack_knockback").getAsDouble());
        }
        p.getAttributes().getInstance(Attributes.SWEEPING_DAMAGE_RATIO)
            .setBaseValue(c.has("sweeping") ? c.get("sweeping").getAsDouble() : 0.0);
        if (c.has("movement_speed")) {
            p.getAttributes().getInstance(Attributes.MOVEMENT_SPEED).setBaseValue(c.get("movement_speed").getAsDouble());
        }
        // ServerPlayer.getKnownMovement (ServerPlayer) returns the client's last known movement.
        double knownX = c.has("known") ? c.get("known").getAsJsonArray().get(0).getAsDouble() : 0.0;
        double knownZ = c.has("known") ? c.get("known").getAsJsonArray().get(1).getAsDouble() : 0.0;
        setAny(p, "lastKnownClientMovement", new Vec3(knownX, 0.0, knownZ));
        setAny(p, "attackStrengthTicker", c.get("ticks").getAsInt());
        setAny(p, "fallDistance", c.has("fall") ? c.get("fall").getAsDouble() : 0.0);
        p.sprinting = flag(c, "sprint");
        p.groundFlag = !c.has("ground") || c.get("ground").getAsBoolean();
        p.climbing = flag(c, "climb");
        p.inWaterFlag = flag(c, "water");
        p.passengerFlag = flag(c, "passenger");
        effects(p, c);
        ItemStack held = VanillaEnchantOracle.stack(Items.DIAMOND_SWORD, c.has("weapon") ? c.getAsJsonObject("weapon") : new JsonObject());
        p.getInventory().setItem(0, held);
        equipment.set(EquipmentSlot.MAINHAND, held);
        return p;
    }

    static boolean flag(JsonObject c, String key) {
        return c.has(key) && c.get(key).getAsBoolean();
    }

    static Method method(Class<?> owner, String name, Class<?>... types) throws Exception {
        Method m = owner.getDeclaredMethod(name, types);
        m.setAccessible(true);
        return m;
    }

    static float baseDamageScaleFactor(Player p) throws Exception {
        return (float) method(Player.class, "baseDamageScaleFactor").invoke(p);
    }

    static boolean canCriticalAttack(Player p, Entity target) throws Exception {
        return (boolean) method(Player.class, "canCriticalAttack", Entity.class).invoke(p, target);
    }

    static String dhex(double value) {
        return String.format("%016x", Double.doubleToRawLongBits(value));
    }

    static net.minecraft.core.Holder<net.minecraft.world.damagesource.DamageType> holder(String damageType) {
        return ParityData.lookup.lookupOrThrow(Registries.DAMAGE_TYPE)
            .getOrThrow(ResourceKey.create(Registries.DAMAGE_TYPE, Identifier.parse(damageType)));
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "hurt": {
                Victim v = victim(level, c.has("slots") ? c.getAsJsonObject("slots") : null);
                v.getAttributes().getInstance(Attributes.ARMOR).setBaseValue(c.get("armor").getAsDouble());
                v.getAttributes().getInstance(Attributes.ARMOR_TOUGHNESS).setBaseValue(c.get("armor_toughness").getAsDouble());
                effects(v, c);
                DamageSource source = source(c.get("damage_type").getAsString());
                float dmg = c.get("damage").getAsFloat();
                dmg = v.armor(source, dmg);
                dmg = v.magic(source, dmg);
                return "value " + hex(dmg);
            }
            case "knockback": {
                Victim attacker = victim(level, null);
                EntityEquipment equipment = (EntityEquipment) VanillaEnchantOracle.field(LivingEntity.class, attacker, "equipment");
                equipment.set(EquipmentSlot.MAINHAND, VanillaEnchantOracle.stack(Items.DIAMOND_SWORD, c.getAsJsonObject("weapon")));
                attacker.getAttributes().getInstance(Attributes.ATTACK_KNOCKBACK).setBaseValue(c.get("attack_knockback").getAsDouble());
                Victim target = victim(level, null);
                return "value " + hex(attacker.knockbackTo(target, source(c.get("damage_type").getAsString())));
            }
            case "strength": {
                Melee p = melee(level, c);
                float delay = p.getCurrentItemAttackStrengthDelay();
                float scale = p.getAttackStrengthScale(0.5F);
                float factor = baseDamageScaleFactor(p);
                return "value delay=" + hex(delay) + " scale=" + hex(scale) + " factor=" + hex(factor);
            }
            case "crit": {
                Melee p = melee(level, c);
                Victim target = victim(level, null);
                return "value " + (canCriticalAttack(p, target) ? 1 : 0);
            }
            case "attack": {
                // Player.attack (Player), statement by statement, without the sound, stat and
                // packet side effects, and with no mace bonus: Item.getAttackDamageBonus is 0 for a sword.
                Melee p = melee(level, c);
                Victim target = victim(level, null);
                DamageSource source = new DamageSource(ParityData.lookup.lookupOrThrow(Registries.DAMAGE_TYPE)
                    .getOrThrow(ResourceKey.create(Registries.DAMAGE_TYPE, Identifier.parse("minecraft:player_attack"))), p);
                float baseDamage = (float) p.getAttributeValue(Attributes.ATTACK_DAMAGE);
                float attackStrengthScale = p.getAttackStrengthScale(0.5F);
                float magicBoost = attackStrengthScale * (p.enchanted(target, baseDamage, source) - baseDamage);
                baseDamage *= baseDamageScaleFactor(p);
                float total = 0.0F;
                float knockback = 0.0F;
                boolean full = false;
                boolean crit = false;
                boolean knockbackAttack = false;
                boolean sweep = false;
                float sweepDamage = 0.0F;
                if (baseDamage > 0.0F || magicBoost > 0.0F) {
                    full = attackStrengthScale > 0.9F;
                    knockbackAttack = p.isSprinting() && full;
                    crit = full && canCriticalAttack(p, target);
                    if (crit) {
                        baseDamage *= 1.5F;
                    }
                    total = baseDamage + magicBoost;
                    knockback = p.knockbackTo(target, source) + (knockbackAttack ? 0.5F : 0.0F);
                    // Player.attack (Player): the sweep gate and doSweepAttack's damage (Player)
                    // for the nearby target; the hit is assumed to land, as the Rust side does.
                    sweep = (Boolean) method(Player.class, "isSweepAttack", boolean.class, boolean.class, boolean.class)
                        .invoke(p, full, crit, knockbackAttack);
                    if (sweep) {
                        float sweepBase = 1.0F + (float) p.getAttributeValue(Attributes.SWEEPING_DAMAGE_RATIO) * baseDamage;
                        sweepDamage = p.enchanted(target, sweepBase, source) * attackStrengthScale;
                    }
                }
                return "value total=" + hex(total) + " magic=" + hex(magicBoost) + " scale=" + hex(attackStrengthScale)
                    + " full=" + (full ? 1 : 0) + " crit=" + (crit ? 1 : 0) + " kbattack=" + (knockbackAttack ? 1 : 0)
                    + " kb=" + hex(knockback) + " sweep=" + (sweep ? 1 : 0) + " sweep_dmg=" + hex(sweepDamage);
            }
            case "arrow": {
                // AbstractArrow.onHitEntity (AbstractArrow): the speed is a float before the product
                // with the damage, and a bow's enchantments apply to the base damage first (modifyDamage, :428-430).
                // Pierce, crit and fire side effects are outside this op.
                Victim target = victim(level, null);
                float pow = (float) new net.minecraft.world.phys.Vec3(c.get("vx").getAsDouble(), c.get("vy").getAsDouble(), c.get("vz").getAsDouble()).length();
                double arrowDamage = c.get("base").getAsDouble();
                if (c.has("bow")) {
                    arrowDamage = net.minecraft.world.item.enchantment.EnchantmentHelper.modifyDamage(level,
                        VanillaEnchantOracle.stack(Items.BOW, c.getAsJsonObject("bow")), target, source("minecraft:arrow"), (float) arrowDamage);
                }
                return "value " + net.minecraft.util.Mth.ceil(net.minecraft.util.Mth.clamp(pow * arrowDamage, 0.0, 2.147483647E9));
            }
            case "absorb": {
                // actuallyHurt (LivingEntity) after the armor and magic steps. Absorption is a plain
                // field written through the real setter (setAbsorptionAmount clamps to the MAX_ABSORPTION attribute).
                Victim v = victim(level, c.has("slots") ? c.getAsJsonObject("slots") : null);
                v.getAttributes().getInstance(Attributes.ARMOR).setBaseValue(c.get("armor").getAsDouble());
                v.getAttributes().getInstance(Attributes.ARMOR_TOUGHNESS).setBaseValue(c.get("armor_toughness").getAsDouble());
                effects(v, c);
                // The absorption effect raises MAX_ABSORPTION (its attribute modifier); setAbsorptionAmount clamps to it, so
                // without that modifier a mob cannot hold absorption. The attribute's own cap (2048) stands in for it.
                v.getAttributes().getInstance(Attributes.MAX_ABSORPTION).setBaseValue(2048.0);
                v.setAbsorptionAmount(c.get("absorption").getAsFloat());
                DamageSource source = source(c.get("damage_type").getAsString());
                float dmg = v.armor(source, c.get("damage").getAsFloat());
                dmg = v.magic(source, dmg);
                float originalDamage = dmg;
                dmg = Math.max(dmg - v.getAbsorptionAmount(), 0.0F);
                v.setAbsorptionAmount(v.getAbsorptionAmount() - (originalDamage - dmg));
                if (dmg != 0.0F) {
                    v.setAbsorptionAmount(v.getAbsorptionAmount() - dmg);
                }
                return "value dealt=" + hex(dmg) + " left=" + hex(v.getAbsorptionAmount());
            }
            case "block": {
                // applyItemBlocking (LivingEntity) with the shield's real blocks_attacks component.
                // The view vector is the real static Entity.calculateViewVector; the angle is the vanilla expression.
                // Piercing arrows and the active-item check of getSecondsToDisableBlocking are taken as given by the case.
                Victim v = victim(level, null);
                setAny(v, "yHeadRot", c.get("yaw").getAsFloat());
                DamageSource source = new DamageSource(holder(c.get("damage_type").getAsString()),
                    new Vec3(c.get("sx").getAsDouble(), 64.0, c.get("sz").getAsDouble()));
                Vec3 viewVector = net.minecraft.world.entity.Entity.calculateViewVector(0.0F, v.getYHeadRot());
                Vec3 vectorTo = source.getSourcePosition().subtract(v.position());
                vectorTo = new Vec3(vectorTo.x, 0.0, vectorTo.z).normalize();
                double angle = Math.acos(vectorTo.dot(viewVector));
                net.minecraft.world.item.component.BlocksAttacks blocksAttacks =
                    new ItemStack(Items.SHIELD).get(net.minecraft.core.component.DataComponents.BLOCKS_ATTACKS);
                boolean bypassed = blocksAttacks.bypassedBy().map(t -> t.contains(source.typeHolder())).orElse(false);
                float damage = c.get("damage").getAsFloat();
                float blocked = 0.0F;
                int durability = 0;
                if (damage > 0.0F && !bypassed) {
                    blocked = blocksAttacks.resolveBlockedDamage(source, damage, angle);
                    durability = blocksAttacks.itemDamage().apply(blocked);
                }
                int ticks = 0;
                if (flag(c, "axe") && blocked > 0.0F) {
                    float seconds = new ItemStack(Items.IRON_AXE).get(net.minecraft.core.component.DataComponents.WEAPON)
                        .disableBlockingForSeconds();
                    if (seconds > 0.0F) {
                        ticks = (Integer) method(net.minecraft.world.item.component.BlocksAttacks.class, "disableBlockingForTicks", float.class)
                            .invoke(blocksAttacks, seconds);
                    }
                }
                // Compared as a float, like the probe: Math.acos (fdlibm) and libm differ in the last double bit.
                return "value blocked=" + hex(blocked) + " angle=" + (Double.isNaN(angle) ? "nan" : hex((float) angle))
                    + " dur=" + durability + " ticks=" + ticks;
            }
            case "difficulty": {
                // Player.hurtServer difficulty scaling (Player). scalesWithDifficulty is the real method;
                // the scaling expressions are copied from the statements.
                String causer = c.get("causer").getAsString();
                DamageSource source;
                if (causer.equals("zombie")) {
                    source = new DamageSource(holder(c.get("damage_type").getAsString()), victim(level, null));
                } else if (causer.equals("player")) {
                    source = new DamageSource(holder(c.get("damage_type").getAsString()), melee(level, c));
                } else {
                    source = source(c.get("damage_type").getAsString());
                }
                boolean scales = source.scalesWithDifficulty();
                float damage = c.get("damage").getAsFloat();
                String difficulty = c.get("difficulty").getAsString();
                if (scales) {
                    if (difficulty.equals("peaceful")) {
                        damage = 0.0F;
                    }
                    if (difficulty.equals("easy")) {
                        damage = Math.min(damage / 2.0F + 1.0F, damage);
                    }
                    if (difficulty.equals("hard")) {
                        damage = damage * 3.0F / 2.0F;
                    }
                }
                return "value " + hex(damage) + " scales=" + (scales ? 1 : 0);
            }
            case "fire": {
                // EnchantmentHelper.doPostAttackEffects (the real method) with the attacker's sword in hand and a
                // direct hit; the result is the victim's remaining fire ticks (igniteForSeconds, Entity).
                Melee p = melee(level, c);
                Victim target = victim(level, null);
                DamageSource source = new DamageSource(holder("minecraft:player_attack"), p);
                try {
                    net.minecraft.world.item.enchantment.EnchantmentHelper.doPostAttackEffects(level, target, source);
                } catch (NullPointerException e) {
                    // igniteForTicks sets the fire ticks before setTicksFrozen, which writes synced entity data that an
                    // allocated mob does not have. The ticks already set are the result.
                }
                return "value ticks=" + target.getRemainingFireTicks();
            }
            case "impale": {
                // EnchantmentHelper.modifyDamage (the real method) for a trident against a target type.
                Victim target = victim(level, null);
                setAny(target, "type", net.minecraft.core.registries.BuiltInRegistries.ENTITY_TYPE
                    .getValue(Identifier.parse(c.get("target").getAsString())));
                ItemStack trident = VanillaEnchantOracle.stack(Items.TRIDENT, c.getAsJsonObject("weapon"));
                float dmg = net.minecraft.world.item.enchantment.EnchantmentHelper.modifyDamage(level, trident, target,
                    source("minecraft:trident"), c.get("base").getAsFloat());
                return "value " + hex(dmg);
            }
            case "punch": {
                // AbstractArrow.doKnockback (AbstractArrow): the real modifyKnockback of the bow, then the
                // horizontal push; a zero movement pushes nothing (`lengthSqr() > 0`).
                Victim target = victim(level, null);
                target.getAttributes().getInstance(Attributes.KNOCKBACK_RESISTANCE).setBaseValue(c.get("resistance").getAsDouble());
                ItemStack bow = VanillaEnchantOracle.stack(Items.BOW, c.getAsJsonObject("bow"));
                double knockback = net.minecraft.world.item.enchantment.EnchantmentHelper.modifyKnockback(level, bow, target,
                    source("minecraft:arrow"), 0.0F);
                if (knockback > 0.0) {
                    double resistance = Math.max(0.0, 1.0 - target.getAttributeValue(Attributes.KNOCKBACK_RESISTANCE));
                    Vec3 delta = new Vec3(c.get("vx").getAsDouble(), c.get("vy").getAsDouble(), c.get("vz").getAsDouble());
                    Vec3 movement = delta.multiply(1.0, 0.0, 1.0).normalize().scale(knockback * 0.6 * resistance);
                    if (movement.lengthSqr() > 0.0) {
                        return "value " + dhex(movement.x) + " " + dhex(movement.z);
                    }
                }
                return "value none";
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
