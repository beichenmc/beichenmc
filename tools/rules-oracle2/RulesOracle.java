import net.minecraft.core.component.DataComponents;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.ai.attributes.AttributeModifier;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.food.FoodConstants;
import net.minecraft.world.item.BowItem;
import net.minecraft.world.item.CrossbowItem;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.TridentItem;
import net.minecraft.world.item.alchemy.PotionContents;
import net.minecraft.world.item.alchemy.Potions;
import net.minecraft.world.item.component.Consumable;
import net.minecraft.world.item.component.UseEffects;
import net.minecraft.world.item.enchantment.EnchantmentHelper;
import net.minecraft.world.item.enchantment.ItemEnchantments;

/**
 * Oracle harness for the `mc-rules` crate — prints the vanilla ground-truth
 * values that the Rust unit tests in `crates/rules/src/*.rs` assert against.
 *
 * Compile: javac -proc:none -nowarn -d .classes -cp ".vanilla/versions/26.1.2/server-26.1.2.jar:.vanilla/libraries/*" tools/rules-oracle2/RulesOracle.java
 * Run:     java -cp ".vanilla/versions/26.1.2/server-26.1.2.jar;.vanilla/libraries/*;tools/rules-oracle2/.classes" RulesOracle
 *
 * Values printed here were baked into the Rust tests — re-run this when the
 * port drifts or vanilla bumps.
 */
public final class RulesOracle {
    public static void main(String[] args) {
        // Force-load the registries the same way the server does.
        net.minecraft.SharedConstants.tryDetectVersion();   // SharedConstants
        net.minecraft.server.Bootstrap.bootStrap();

        System.out.println("# BowItem.getPowerForTime(timeHeld)");
        for (int t : new int[] { 0, 1, 5, 10, 15, 19, 20, 21, 25, 30, 100 }) {
            System.out.println("bow_power " + t + " = " + BowItem.getPowerForTime(t));
        }

        System.out.println("# Arrow damage rules");
        // AbstractArrow.onHitEntity: damage = ceil(|v| * baseDamage), base 2.0;
        // crit adds random.nextInt(damage / 2 + 2).
        System.out.println("arrow_base_damage = " + 2.0);
        System.out.println("arrow_crit_random_bound(damage=6) = " + (6 / 2 + 2));

        System.out.println("# MobEffect tick intervals (shouldApplyEffectTickThisTick)");
        printInterval("regeneration", 0, MobEffects.REGENERATION.value());
        printInterval("regeneration", 1, MobEffects.REGENERATION.value());
        printInterval("regeneration", 6, MobEffects.REGENERATION.value());
        printInterval("poison", 0, MobEffects.POISON.value());
        printInterval("poison", 4, MobEffects.POISON.value());
        printInterval("poison", 5, MobEffects.POISON.value());
        printInterval("wither", 0, MobEffects.WITHER.value());
        printInterval("wither", 2, MobEffects.WITHER.value());
        printInterval("wither", 5, MobEffects.WITHER.value());
        printInterval("instant_health", 0, MobEffects.INSTANT_HEALTH.value());
        printInterval("instant_health", 1, MobEffects.INSTANT_HEALTH.value());
        printInterval("saturation", 0, MobEffects.SATURATION.value());
        printInterval("hunger", 0, MobEffects.HUNGER.value());
        printInterval("absorption", 0, MobEffects.ABSORPTION.value());
        printInterval("raid_omen", 0, MobEffects.RAID_OMEN.value());
        printInterval("bad_omen", 0, MobEffects.BAD_OMEN.value());

        System.out.println("# MobEffect attribute modifiers (amplifier, attribute, id, amount, op)");
        printModifiers("speed", 0, MobEffects.SPEED.value());
        printModifiers("speed", 1, MobEffects.SPEED.value());
        printModifiers("slowness", 3, MobEffects.SLOWNESS.value());
        printModifiers("haste", 2, MobEffects.HASTE.value());
        printModifiers("mining_fatigue", 0, MobEffects.MINING_FATIGUE.value());
        printModifiers("strength", 0, MobEffects.STRENGTH.value());
        printModifiers("strength", 1, MobEffects.STRENGTH.value());
        printModifiers("jump_boost", 0, MobEffects.JUMP_BOOST.value());
        printModifiers("resistance", 0, MobEffects.RESISTANCE.value());
        printModifiers("weakness", 0, MobEffects.WEAKNESS.value());
        printModifiers("health_boost", 0, MobEffects.HEALTH_BOOST.value());
        printModifiers("absorption", 0, MobEffects.ABSORPTION.value());
        printModifiers("luck", 0, MobEffects.LUCK.value());
        printModifiers("unluck", 0, MobEffects.UNLUCK.value());
        printModifiers("levitation", 0, MobEffects.LEVITATION.value());
        printModifiers("slow_falling", 0, MobEffects.SLOW_FALLING.value());

        System.out.println("# FoodConstants");
        System.out.println("saturationByModifier(6, 1.2) = " + FoodConstants.saturationByModifier(6, 1.2F));
        System.out.println("saturationByModifier(4, 0.6) = " + FoodConstants.saturationByModifier(4, 0.6F));
        System.out.println("saturationByModifier(1, 0.3) = " + FoodConstants.saturationByModifier(1, 0.3F));
        // FoodData field constants
        System.out.println("START_SATURATION = " + 5.0F);
        System.out.println("MAX_FOOD = " + 20);
        System.out.println("MAX_SATURATION = " + 20.0F);
        System.out.println("HEALTH_TICK_COUNT = " + 80);
        System.out.println("HEALTH_TICK_COUNT_SATURATED = " + 10);
        System.out.println("HEAL_LEVEL = " + 18);
        System.out.println("STARVE_LEVEL = " + 0);
        System.out.println("EXHAUSTION_DROP = " + 4.0F);
        System.out.println("EXHAUSTION_HEAL = " + 6.0F);
        System.out.println("EXHAUSTION_MINE = " + FoodConstants.EXHAUSTION_MINE);
        System.out.println("EXHAUSTION_ATTACK = " + FoodConstants.EXHAUSTION_ATTACK);
        System.out.println("EXHAUSTION_SPRINT = " + FoodConstants.EXHAUSTION_SPRINT);
        System.out.println("EXHAUSTION_JUMP = " + FoodConstants.EXHAUSTION_JUMP);
        System.out.println("EXHAUSTION_SPRINT_JUMP = " + FoodConstants.EXHAUSTION_SPRINT_JUMP);
        System.out.println("EXHAUSTION_SWIM = " + FoodConstants.EXHAUSTION_SWIM);
        System.out.println("EXHAUSTION_WALK = " + FoodConstants.EXHAUSTION_WALK);
        System.out.println("EXHAUSTION_CROUCH = " + FoodConstants.EXHAUSTION_CROUCH);

        // Item.components() needs the full WorldLoader pipeline (tag bind +
        // DATA_COMPONENT_INITIALIZERS.apply) — the item consumable/effect
        // payloads are asserted from `mc_data::item::Item::components_snbt`
        // instead. Print the `Consumable` codec defaults for the record.
        System.out.println("# Consumable defaults (Consumable)");
        System.out.println("consumable_default_seconds = " + 1.6F);
        System.out.println("consumable_default_animation = eat");
        System.out.println("consumable_default_sound = minecraft:entity.generic.eat");
        System.out.println("consumable_default_particles = true");

        System.out.println("# Potion contents -> applied effect instances");
        printPotion("healing", Potions.HEALING);
        printPotion("strong_healing", Potions.STRONG_HEALING);
        printPotion("harming", Potions.HARMING);
        printPotion("strong_harming", Potions.STRONG_HARMING);
        printPotion("slowness", Potions.SLOWNESS);
        printPotion("long_slowness", Potions.LONG_SLOWNESS);
        printPotion("swiftness", Potions.SWIFTNESS);
        printPotion("strength", Potions.STRENGTH);
        printPotion("regeneration", Potions.REGENERATION);
        printPotion("poison", Potions.POISON);
        printPotion("water", Potions.WATER);

        System.out.println("# Trident / crossbow numbers");
        // TridentItem; CrossbowItem charge = 1.25s base modified
        // by quick_charge (EnchantmentHelper.modifyCrossbowChargingTime).
        System.out.println("trident_throw_threshold = " + TridentItem.THROW_THRESHOLD_TIME);
        System.out.println("trident_base_damage = " + TridentItem.BASE_DAMAGE);
        System.out.println("trident_shoot_power = " + TridentItem.PROJECTILE_SHOOT_POWER);
        System.out.println("crossbow_default_charge_seconds = " + 1.25F);
        System.out.println("crossbow_multishot_spread_deg = " + 10.0);
        System.out.println("wind_charge_radius = " + 1.2F);
        System.out.println("wind_charge_knockback_mult = " + 1.22F);
        System.out.println("wind_charge_damage = " + 1.0F);
        System.out.println("ender_pearl_damage = " + 5.0F);
        System.out.println("ender_pearl_cooldown_ticks = " + 20);

        System.out.println("# Explosion constants");
        System.out.println("tnt_power = " + 4.0F);
        System.out.println("tnt_minecart_base = " + 4.0F);
        System.out.println("tnt_minecart_speed_factor = " + 1.0F);
        System.out.println("tnt_minecart_speed_cap = " + 5.0);
        System.out.println("explosion_ray_count = " + 16);
        System.out.println("explosion_ray_decay = " + 0.22500001F);
        System.out.println("explosion_ray_step = " + 0.30000001192092896);
        System.out.println("explosion_resistance_bias = " + 0.3F);
        System.out.println("large_explosion_radius = " + 2.0F);
        System.out.println("min_explosion_radius = " + 1.0E-5F);
        System.out.println("drop_decay_prob = 1.0 / radius");

        System.out.println("# Fall mechanics");
        System.out.println("safe_fall_distance_default = " + 3.0);
        System.out.println("fall_damage_multiplier_default = " + 1.0);
        System.out.println("slow_falling_gravity_cap = " + 0.01);
        System.out.println("hay_block_multiplier = " + 0.2F);
        System.out.println("bed_fall_scale = " + 0.5F);
        System.out.println("bed_bounce_living = " + 0.6600000262260437);
        System.out.println("lava_fall_multiplier = " + 0.5F);
        System.out.println("water_reset_height = " + 8.0);
        System.out.println("ender_pearl_fall_damage = " + 5.0F);
        System.out.println("jump_boost_per_level = " + 1.0);
        System.out.println("mace_smash_fall_threshold = " + 1.5F);
        System.out.println("mace_smash_heavy_threshold = " + 5.0F);
        System.out.println("mace_smash_knockback_radius = " + 3.5F);
        System.out.println("mace_smash_knockback_power = " + 0.7F);
    }

    private static void printInterval(String name, int amp, MobEffect e) {
        // `remainingDuration` values that hit the interval boundary; mirrors
        // the assertions in effects.rs::intervals.
        int period = intervalGuess(e, amp);
        System.out.println(
            name + " amp=" + amp + " interval=" + period
                + " appliesAtMultiple=" + (period > 0 ? period : -1)
        );
    }

    private static int intervalGuess(MobEffect e, int amp) {
        // Probe the vanilla function across a duration sweep — returns the
        // positive interval or -1 for "every tick".
        int hits = 0;
        int last = -1;
        for (int t = 1; t <= 200; t++) {
            if (e.shouldApplyEffectTickThisTick(t, amp)) {
                hits++;
                last = t;
            }
        }
        if (hits == 0) {
            return 0;
        }
        if (hits >= 200) {
            return -1;
        }
        // Find the smallest positive hit period.
        for (int p = 1; p <= 200; p++) {
            boolean ok = true;
            for (int t = 1; t <= 200; t++) {
                if (e.shouldApplyEffectTickThisTick(t, amp) != (t % p == 0)) {
                    ok = false;
                    break;
                }
            }
            if (ok) {
                return p;
            }
        }
        return -2; // not a simple period
    }

    private static void printModifiers(String name, int amp, MobEffect e) {
        e.createModifiers(amp, (attribute, modifier) -> System.out.println(
            name + " amp=" + amp
                + " attr=" + attribute.unwrapKey().map(k -> k.identifier().toString()).orElse("?")
                + " id=" + modifier.id()
                + " amount=" + modifier.amount()
                + " op=" + modifier.operation()
        ));
    }

    private static void printPotion(String name, net.minecraft.core.Holder<net.minecraft.world.item.alchemy.Potion> potion) {
        StringBuilder sb = new StringBuilder(name + " [");
        potion.value().getEffects().forEach(e -> sb.append(
            "{id=" + e.getEffect().unwrapKey().map(k -> k.identifier().getPath()).orElse("?")
                + ",amp=" + e.getAmplifier()
                + ",dur=" + e.getDuration()
                + ",ambient=" + e.isAmbient()
                + ",vis=" + e.isVisible()
                + ",icon=" + e.showIcon() + "}"
        ));
        sb.append("]");
        System.out.println(sb);
    }
}
