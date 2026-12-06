import net.minecraft.util.Mth;
import net.minecraft.world.damagesource.CombatRules;
import net.minecraft.world.item.enchantment.LevelBasedValue;

/**
 * Oracle harness for the `mc-rules` crate (attributes/enchant/damage/attack).
 * Prints vanilla 26.1.2 ground-truth values that `crates/rules/tests/combat_oracle.rs`
 * embeds as expectations. Only calls EnchantmentHelper-independent static math
 * (CombatRules statics, LevelBasedValue records, Mth) — no world needed, so no
 * Bootstrap required.
 *
 * Compile: javac -proc:none -nowarn -d tools/rules-oracle/.classes -cp "<server.jar>;<libs>/*" tools/rules-oracle/RulesOracle.java
 * Run:     java -cp "<server.jar>;<libs>/*;tools/rules-oracle/.classes" RulesOracle
 */
public final class RulesOracle {
    public static void main(String[] args) {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        // Protection IV x4 on diamond armor vs diamond-sharpness-V crit: epf=16, pre-magic=4.5225
        System.out.println("magic_absorb(4.5225, 16.0) = " + CombatRules.getDamageAfterMagicAbsorb(4.5225F, 16.0F));
        System.out.println("magic_absorb(10.0, 0.0) = " + CombatRules.getDamageAfterMagicAbsorb(10.0F, 0.0F));
        System.out.println("magic_absorb(10.0, 25.0) = " + CombatRules.getDamageAfterMagicAbsorb(10.0F, 25.0F));
        System.out.println("magic_absorb(7.5, 4.0) = " + CombatRules.getDamageAfterMagicAbsorb(7.5F, 4.0F));

        System.out.println("# CombatRules.getDamageAfterAbsorb replication (raw floats, same op order as CombatRules)");
        // damage=13.5 (diamond sword sharp-V full-charge crit), armor=20, toughness=8 (full diamond)
        float damage = 13.5F;
        float totalArmor = 20.0F;
        float armorToughness = 8.0F;
        float toughness = 2.0F + armorToughness / 4.0F;
        float realArmor = Mth.clamp(totalArmor - damage / toughness, totalArmor * 0.2F, 20.0F);
        float armorFraction = realArmor / 25.0F;
        float afterArmor = damage * (1.0F - armorFraction);
        System.out.println("armor_toughness_term = " + toughness);
        System.out.println("armor_real_armor = " + realArmor);
        System.out.println("armor_fraction = " + armorFraction);
        System.out.println("armor_after_absorb(13.5, 20, 8) = " + afterArmor);
        // breach IV reduces the fraction by 0.15*4=0.6: modified = clamp(0.665-0.6, 0, 1)
        float breached = Mth.clamp(armorFraction + new LevelBasedValue.Linear(-0.15F, -0.15F).calculate(4), 0.0F, 1.0F);
        System.out.println("armor_breach4_fraction = " + breached);
        System.out.println("armor_after_absorb_breach4 = " + (damage * (1.0F - breached)));

        System.out.println("# LevelBasedValue ground truth (vanilla record calculates)");
        System.out.println("sharpness5 = " + new LevelBasedValue.Linear(1.0F, 0.5F).calculate(5));
        System.out.println("smite5 = " + new LevelBasedValue.Linear(2.5F, 2.5F).calculate(5));
        System.out.println("protection4 = " + new LevelBasedValue.Linear(1.0F, 1.0F).calculate(4));
        System.out.println("fireprot4 = " + new LevelBasedValue.Linear(2.0F, 2.0F).calculate(4));
        System.out.println("feather4 = " + new LevelBasedValue.Linear(3.0F, 3.0F).calculate(4));
        System.out.println("knockback2 = " + new LevelBasedValue.Linear(1.0F, 1.0F).calculate(2));
        System.out.println("power5 = " + new LevelBasedValue.Linear(1.0F, 0.5F).calculate(5));
        System.out.println("density5 = " + new LevelBasedValue.Linear(0.5F, 0.5F).calculate(5));
        System.out.println("breach4 = " + new LevelBasedValue.Linear(-0.15F, -0.15F).calculate(4));
        System.out.println("thorns3_chance = " + new LevelBasedValue.Linear(0.15F, 0.15F).calculate(3));
        System.out.println("unbreaking3_armor_num = " + new LevelBasedValue.Linear(2.0F, 2.0F).calculate(3));
        System.out.println("unbreaking3_armor_den = " + new LevelBasedValue.Linear(10.0F, 5.0F).calculate(3));
        System.out.println("sweeping3_num = " + new LevelBasedValue.Linear(1.0F, 1.0F).calculate(3));
        System.out.println("sweeping3_den = " + new LevelBasedValue.Linear(2.0F, 1.0F).calculate(3));
        System.out.println("fireprot4_burning = " + new LevelBasedValue.Linear(-0.15F, -0.15F).calculate(4));
        System.out.println("blastprot4_expresist = " + new LevelBasedValue.Linear(0.15F, 0.15F).calculate(4));
        System.out.println("windburst_lookup_fallback_lvl3 = "
            + new LevelBasedValue.Lookup(java.util.List.of(1.2F, 1.75F, 2.2F),
                new LevelBasedValue.Linear(1.5F, 0.35F)).calculate(3));
        System.out.println("riptide3_spin = " + new LevelBasedValue.Linear(1.5F, 0.75F).calculate(3));

        System.out.println("# Player.attack scalar chain (raw floats, same op order as Player)");
        float strength = Mth.clamp((12.0F + 0.5F) / (1.0F / 1.6F * 20.0F), 0.0F, 1.0F);
        System.out.println("attack_strength(ticks=12, speed=1.6) = " + strength);
        float scale = 0.2F + strength * strength * 0.8F;
        System.out.println("base_damage_scale(strength=1) = " + scale);
        // diamond sword: attr 7.0, sharpV +3.0, full charge, crit x1.5
        float base = 7.0F * scale;
        float total = base * 1.5F + strength * ((7.0F + 3.0F) - 7.0F);
        System.out.println("sword_crit_total = " + total);
        // sweep base with sweeping_damage_ratio 0.75 (sweeping edge III): 1 + 0.75*base
        System.out.println("sweep_base = " + (1.0F + 0.75F * (base * 1.5F)));
        // mace smash bonus at fall distances 2.0 / 5.0 / 10.0 (MaceItem, no density)
        System.out.println("mace_bonus_fall2 = " + (4.0F * 2.0F));
        System.out.println("mace_bonus_fall5 = " + (12.0F + 2.0F * (5.0F - 3.0F)));
        System.out.println("mace_bonus_fall10 = " + (22.0F + (10.0F - 8.0F)));

        System.out.println("# Mth spot checks");
        System.out.println("floor_armor(20.0) = " + Mth.floor(20.0F));
        System.out.println("clamp(-3.0, 0.0, 20.0) = " + Mth.clamp(-3.0F, 0.0F, 20.0F));
        System.out.println("max_armor_durability_dmg(13.5) = " + Math.max(1.0F, 13.5F / 4.0F));
    }
}
