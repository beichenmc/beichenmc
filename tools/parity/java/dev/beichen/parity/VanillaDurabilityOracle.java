// Item durability for the durability differential harness (tools/parity/test_durability_parity.py): ItemStack.hurtAndBreak
// with Unbreaking and the owner's creative gate, the armour hit of LivingEntity.doHurtEquipment (through
// getDamageAfterArmorAbsorb, so the bypasses_armor gate is the real one), Item.mineBlock for a tool, and
// ItemStack.postHurtEnemy for a weapon. The RNG is reseeded per case (RandomSource.create(seed), set as the level's
// random), so the oracle and the probe draw the same Unbreaking rolls; the trailing rng= field is the next
// nextInt(1000000) of that RNG and proves both sides consumed the same number of draws.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import java.lang.reflect.Method;
import java.util.HashMap;
import java.util.TreeSet;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.PlayerAdvancements;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.stats.Stat;
import net.minecraft.stats.Stats;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.enchantment.EnchantmentHelper;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.Vec3;

/**
 * One case per line; output per case is {@code value dmg=.. count=.. broke=.. event=.. stats=.. rng=..} for one stack,
 * {@code value <slot>=dmg/count ... break:<slot>=<event> ... stats=.. rng=..} for the armour hit, or
 * {@code oracle error ...}. An emptied stack prints {@code dmg=-}: vanilla reads no damage from it. {@code stats} counts
 * the {@code ITEM_BROKEN} awards the player received.
 *
 * <ul>
 * <li>{@code hurt}: {@code item}, {@code enchants}, {@code damage}, {@code amount}, {@code owner} (none, player or
 *     creative), {@code slot} (the equipment slot the break event is keyed by).</li>
 * <li>{@code armor}: {@code damage_type}, {@code damage}, {@code creative}, {@code slots} (slot name to {@code item},
 *     {@code enchants}, {@code damage}). The call is {@code getDamageAfterArmorAbsorb}, whose {@code hurtArmor} is the
 *     only effect the oracle keeps.</li>
 * <li>{@code mine}: {@code item}, {@code enchants}, {@code damage}, {@code block}, {@code creative}.</li>
 * <li>{@code weapon}: {@code item}, {@code enchants}, {@code damage}, {@code creative}; {@code postHurtEnemy}.</li>
 * <li>{@code thorns}: {@code creative}, {@code slots}; {@code EnchantmentHelper.doPostAttackEffects} of a player hit by
 *     another player. The attacker's {@code hurtServer} calls are listed as {@code hits=[<float bits>:<message id>]}.</li>
 * </ul>
 */
public final class VanillaDurabilityOracle {
    /**
     * A server player whose creative flag, gear and advancements the oracle sets. The advancements are an empty
     * {@link PlayerAdvancements} (no listeners), so {@code ITEM_DURABILITY_CHANGED} runs its real path and finds nothing.
     * Awards of {@code ITEM_BROKEN} are counted instead of written to statistics.
     */
    static final class Durable extends ServerPlayer {
        boolean creative;
        EntityEquipment gear;
        PlayerAdvancements advancementsStub;
        int brokenStats;

        /** Set by the thorns case: the oracle's players come from {@code Unsafe.allocateInstance}, so no field initialiser runs. */
        java.util.List<String> hits;

        /** Records the hit instead of hurting the headless player. */
        @Override
        public boolean hurtServer(ServerLevel level, DamageSource source, float damage) {
            hits.add(Integer.toString(Float.floatToRawIntBits(damage)) + ":" + source.getMsgId());
            return true;
        }

        /** The headless player has no synced entity data, so it is never auto-spinning (`LivingEntity.isAutoSpinAttack`). */
        @Override
        public boolean isAutoSpinAttack() {
            return false;
        }

        Durable() {
            super(null, null, null, null);
        }

        @Override
        public boolean hasInfiniteMaterials() {
            return creative;
        }

        @Override
        public PlayerAdvancements getAdvancements() {
            return advancementsStub;
        }

        @Override
        public void awardStat(Stat<?> stat, int amount) {
            if (stat.getType() == Stats.ITEM_BROKEN) {
                brokenStats += amount;
            }
        }

        /** `ServerPlayer.onEquippedItemBroken` without the entity-event broadcast the headless level cannot deliver. */
        @Override
        public void onEquippedItemBroken(ItemStack brokenItem, EquipmentSlot inSlot) {
            awardStat(Stats.ITEM_BROKEN.get(brokenItem.getItem()), 1);
        }

        float armorAbsorb(DamageSource source, float damage) {
            return getDamageAfterArmorAbsorb(source, damage);
        }
    }

    static Durable durable(VanillaBlockUpdateOracle.World level, boolean creative) throws Exception {
        Durable p = VanillaEnchantOracle.make(Durable.class);
        VanillaCombatOracle.setAny(p, "type", EntityTypes.PLAYER);
        VanillaCombatOracle.setAny(p, "id", 1);
        VanillaCombatOracle.setAny(p, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaCombatOracle.setAny(p, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(p, "level", level);
        VanillaCombatOracle.setAny(p, "attributes", new AttributeMap(Player.createAttributes().build()));
        VanillaCombatOracle.setAny(p, "activeEffects", new HashMap<Holder<MobEffect>, MobEffectInstance>());
        EntityEquipment equipment = new EntityEquipment();
        VanillaCombatOracle.setAny(p, "equipment", equipment);
        VanillaCombatOracle.setAny(p, "inventory", new Inventory(p, equipment));
        p.creative = creative;
        p.gear = equipment;
        PlayerAdvancements advancements = VanillaEnchantOracle.make(PlayerAdvancements.class);
        VanillaCombatOracle.setAny(advancements, "activeTriggers", new HashMap<>());
        p.advancementsStub = advancements;
        return p;
    }

    /** Puts {@code stack} in {@code slot} the way the oracle's players hold gear: equipment, and the mainhand inventory. */
    static void wear(Durable p, EquipmentSlot slot, ItemStack stack) {
        p.gear.set(slot, stack);
        if (slot == EquipmentSlot.MAINHAND) {
            p.getInventory().setItem(0, stack);
        }
    }

    /** A {@code DamageSource} of {@code damageType} caused by {@code attacker}, built as the attack path builds it. */
    static DamageSource attackBy(String damageType, net.minecraft.world.entity.Entity attacker) {
        var type = ParityData.lookup.lookupOrThrow(net.minecraft.core.registries.Registries.DAMAGE_TYPE)
            .getOrThrow(net.minecraft.resources.ResourceKey.create(
                net.minecraft.core.registries.Registries.DAMAGE_TYPE, net.minecraft.resources.Identifier.parse(damageType)));
        return new DamageSource(type, attacker);
    }

    static ItemStack build(JsonObject c) {
        ItemStack stack = VanillaEnchantOracle.item(c.get("item").getAsString());
        if (c.has("enchants")) {
            JsonObject enchants = c.getAsJsonObject("enchants");
            for (String name : new TreeSet<>(enchants.keySet())) {
                stack.enchant(VanillaEnchantOracle.enchantment(name), enchants.get(name).getAsInt());
            }
        }
        if (c.has("damage")) {
            stack.setDamageValue(c.get("damage").getAsInt());
        }
        return stack;
    }

    static BlockState block(String name) {
        return switch (name) {
            case "minecraft:stone" -> Blocks.STONE.defaultBlockState();
            case "minecraft:glass" -> Blocks.GLASS.defaultBlockState();
            case "minecraft:oak_leaves" -> Blocks.OAK_LEAVES.defaultBlockState();
            case "minecraft:grass_block" -> Blocks.GRASS_BLOCK.defaultBlockState();
            case "minecraft:cobweb" -> Blocks.COBWEB.defaultBlockState();
            case "minecraft:short_grass" -> Blocks.SHORT_GRASS.defaultBlockState();
            case "minecraft:torch" -> Blocks.TORCH.defaultBlockState();
            case "minecraft:bedrock" -> Blocks.BEDROCK.defaultBlockState();
            default -> throw new IllegalArgumentException("block " + name);
        };
    }

    /** `LivingEntity.entityEventForEquipmentBreak` (private), read by reflection so the event codes are vanilla's. */
    static int breakEvent(EquipmentSlot slot) throws Exception {
        Method m = LivingEntity.class.getDeclaredMethod("entityEventForEquipmentBreak", EquipmentSlot.class);
        m.setAccessible(true);
        return (byte) m.invoke(null, slot);
    }

    static String name(ItemStack stack) {
        return BuiltInRegistries.ITEM.getKey(stack.getItem()).toString();
    }

    static String state(ItemStack stack) {
        return stack.isEmpty() ? "dmg=- count=0" : "dmg=" + stack.getDamageValue() + " count=" + stack.getCount();
    }

    static String nextRng(RandomSource rng) {
        return "rng=" + rng.nextInt(1000000);
    }

    /** The {@code broke= event= stats=} tail of a single-stack case; {@code p} is null when no player owns the stack. */
    static String breakTail(ItemStack stack, boolean had, EquipmentSlot slot, String broke, Durable p) throws Exception {
        boolean isBroken = had && stack.isEmpty();
        return " broke=" + (isBroken ? broke : "-")
            + " event=" + (isBroken ? Integer.toString(breakEvent(slot)) : "-")
            + " stats=" + (p == null ? 0 : p.brokenStats);
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        try (var out = new java.io.PrintWriter(java.nio.file.Files.newBufferedWriter(java.nio.file.Path.of(args[2])));
             var lines = java.nio.file.Files.lines(java.nio.file.Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = com.google.gson.JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(level, c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    StringBuilder frames = new StringBuilder();
                    for (int f = 0; f < Math.min(4, root.getStackTrace().length); f++) {
                        frames.append(" at ").append(root.getStackTrace()[f]);
                    }
                    out.println("oracle error " + root + frames);
                }
            }
        }
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        RandomSource rng = RandomSource.create(c.get("seed").getAsLong());
        level.rng = rng;
        VanillaEnchantOracle.set(Level.class, level, "random", rng);
        boolean creative = c.has("creative") && c.get("creative").getAsBoolean();
        switch (c.get("op").getAsString()) {
            case "hurt": {
                ItemStack stack = build(c);
                EquipmentSlot slot = VanillaEnchantOracle.slot(c.has("slot") ? c.get("slot").getAsString() : "mainhand");
                String owner = c.has("owner") ? c.get("owner").getAsString() : "none";
                boolean had = !stack.isEmpty();
                String[] broke = {"-"};
                // The consumer overload: no onEquippedItemBroken, so no ITEM_BROKEN award (vanilla's own shape).
                if (owner.equals("none")) {
                    stack.hurtAndBreak(c.get("amount").getAsInt(), level, null, s -> broke[0] = name(s));
                } else {
                    Durable p = durable(level, owner.equals("creative"));
                    stack.hurtAndBreak(c.get("amount").getAsInt(), level, p, s -> broke[0] = name(s));
                }
                return "value " + state(stack) + breakTail(stack, had, slot, broke[0], null) + " " + nextRng(rng);
            }
            case "armor": {
                Durable p = durable(level, creative);
                DamageSource source = VanillaCombatOracle.source(c.get("damage_type").getAsString());
                JsonObject slots = c.getAsJsonObject("slots");
                for (String name : slots.keySet()) {
                    wear(p, VanillaEnchantOracle.slot(name), build(slots.getAsJsonObject(name)));
                }
                p.armorAbsorb(source, (float) c.get("damage").getAsDouble());
                StringBuilder out = new StringBuilder("value");
                StringBuilder breaks = new StringBuilder();
                for (EquipmentSlot slot : new EquipmentSlot[] {EquipmentSlot.FEET, EquipmentSlot.LEGS, EquipmentSlot.CHEST, EquipmentSlot.HEAD}) {
                    String name = slot.getName();
                    if (!slots.has(name)) {
                        continue;
                    }
                    ItemStack now = p.getItemBySlot(slot);
                    out.append(' ').append(name).append('=').append(now.isEmpty() ? "-/0" : now.getDamageValue() + "/" + now.getCount());
                    if (now.isEmpty()) {
                        breaks.append(" break:").append(name).append('=').append(breakEvent(slot));
                    }
                }
                return out + breaks.toString() + " stats=" + p.brokenStats + " " + nextRng(rng);
            }
            case "mine": {
                Durable p = durable(level, creative);
                ItemStack stack = build(c);
                wear(p, EquipmentSlot.MAINHAND, stack);
                boolean had = !stack.isEmpty();
                String item = name(stack);
                stack.mineBlock(level, block(c.get("block").getAsString()), BlockPos.ZERO, p);
                return "value " + state(stack) + breakTail(stack, had, EquipmentSlot.MAINHAND, item, p) + " " + nextRng(rng);
            }
            case "weapon": {
                Durable p = durable(level, creative);
                ItemStack stack = build(c);
                wear(p, EquipmentSlot.MAINHAND, stack);
                boolean had = !stack.isEmpty();
                String item = name(stack);
                stack.postHurtEnemy(VanillaCombatOracle.victim(level, null), p);
                return "value " + state(stack) + breakTail(stack, had, EquipmentSlot.MAINHAND, item, p) + " " + nextRng(rng);
            }
            case "thorns": {
                Durable victim = durable(level, creative);
                Durable attacker = durable(level, false);
                attacker.hits = new java.util.ArrayList<>();
                VanillaCombatOracle.setAny(attacker, "random", RandomSource.create(c.get("seed").getAsLong() + 1));
                JsonObject slots = c.getAsJsonObject("slots");
                for (String name : slots.keySet()) {
                    wear(victim, VanillaEnchantOracle.slot(name), build(slots.getAsJsonObject(name)));
                }
                EnchantmentHelper.doPostAttackEffects(level, victim, attackBy("minecraft:player_attack", attacker));
                StringBuilder out = new StringBuilder("value");
                StringBuilder breaks = new StringBuilder();
                for (EquipmentSlot slot : new EquipmentSlot[] {EquipmentSlot.FEET, EquipmentSlot.LEGS, EquipmentSlot.CHEST, EquipmentSlot.HEAD}) {
                    String name = slot.getName();
                    if (!slots.has(name)) {
                        continue;
                    }
                    ItemStack now = victim.getItemBySlot(slot);
                    out.append(' ').append(name).append('=').append(now.isEmpty() ? "-/0" : now.getDamageValue() + "/" + now.getCount());
                    if (now.isEmpty()) {
                        breaks.append(" break:").append(name).append('=').append(breakEvent(slot));
                    }
                }
                return out + " hits=[" + String.join(",", attacker.hits) + "]" + breaks + " stats=" + victim.brokenStats + " " + nextRng(rng);
            }
            default:
                throw new IllegalArgumentException("op " + c.get("op"));
        }
    }
}
