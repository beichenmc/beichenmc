// Vanilla experience values for the XP differential harness (tools/parity/test_xp_parity.py): the player's level bar
// (Player.giveExperiencePoints, giveExperienceLevels, getXpNeededForNextLevel, onEnchantmentPerformed), the orb split of
// an award (ExperienceOrb.getExperienceValue, the loop of awardWithDirection) and the block XP of a DropExperienceBlock
// (its xpRange sampled with the level random, then EnchantmentHelper.processBlockExperience). They run on vanilla's own
// classes over the headless ServerLevel of VanillaBlockUpdateOracle; the player is allocated without a constructor.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.util.valueproviders.IntProvider;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.ExperienceOrb;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.enchantment.EnchantmentHelper;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;

/**
 * One case per line: `{"op": ..., ...}`. Output per case: `value <text>`, or `oracle error <message>` when vanilla throws.
 *
 * <ul>
 * <li>{@code points}: {@code level}, {@code progress_bits} (the float's IEEE bits), {@code total}, {@code amount}; the
 *     result is {@code giveExperiencePoints(amount)} (Player). Output: {@code level progress_bits total}.
 *     The score write {@code increaseScore} (Player) is stubbed: it writes synced entity data that an
 *     allocated player does not have, and the score is not in the output.</li>
 * <li>{@code levels}: the same inputs; {@code giveExperienceLevels(amount)} (Player).</li>
 * <li>{@code enchant_cost}: the same inputs with {@code cost}; {@code onEnchantmentPerformed} (Player).</li>
 * <li>{@code needed}: {@code level}; {@code getXpNeededForNextLevel()} (Player).</li>
 * <li>{@code orb_split}: {@code amount}; the pieces of {@code awardWithDirection} (ExperienceOrb), each
 *     {@code getExperienceValue} of what remains. Output: the piece values, space separated.</li>
 * <li>{@code block_xp}: {@code block} (a DropExperienceBlock), {@code silk} (a diamond pickaxe with Silk Touch or not),
 *     {@code seed} and {@code draws}; each draw is {@code xpRange.sample(random)} then
 *     {@code processBlockExperience} (Block). Output: the amounts, space separated.</li>
 * </ul>
 */
public final class VanillaXpOracle {
    /** A server player allocated without a constructor; only the synced score write is stubbed (see the class doc). */
    static final class XpPlayer extends ServerPlayer {
        XpPlayer() {
            super(null, null, null, null);
        }

        @Override
        public void increaseScore(final int amount) {
            // Stubbed: the synced score is not part of the output.
        }

        @Override
        public net.minecraft.world.level.GameType gameMode() {
            // The headless player has no ServerPlayerGameMode; the repair path only asks for the survival game type.
            return net.minecraft.world.level.GameType.SURVIVAL;
        }
    }

    /** A player with the case's XP fields set; a case that names only a level leaves progress and total at zero. */
    static XpPlayer player(JsonObject c) throws Exception {
        XpPlayer p = VanillaEnchantOracle.make(XpPlayer.class);
        VanillaEnchantOracle.set(Entity.class, p, "random", RandomSource.create(1L));
        VanillaEnchantOracle.set(Player.class, p, "experienceLevel", c.get("level").getAsInt());
        if (c.has("progress_bits")) {
            VanillaEnchantOracle.set(Player.class, p, "experienceProgress", Float.intBitsToFloat(c.get("progress_bits").getAsInt()));
        }
        if (c.has("total")) {
            VanillaEnchantOracle.set(Player.class, p, "totalExperience", c.get("total").getAsInt());
        }
        return p;
    }

    /** The player's bar after the call: level, progress bits and total. */
    static String bar(Player p) throws Exception {
        int level = (int) VanillaEnchantOracle.field(Player.class, p, "experienceLevel");
        float progress = (float) VanillaEnchantOracle.field(Player.class, p, "experienceProgress");
        int total = (int) VanillaEnchantOracle.field(Player.class, p, "totalExperience");
        return level + " " + VanillaCombatOracle.hex(progress) + " " + total;
    }

    /** The {@code xpRange} field of a DropExperienceBlock (or a subclass that keeps it). */
    static IntProvider xpRange(Block block) throws Exception {
        for (Class<?> k = block.getClass(); k != null; k = k.getSuperclass()) {
            try {
                var f = k.getDeclaredField("xpRange");
                f.setAccessible(true);
                return (IntProvider) f.get(block);
            } catch (NoSuchFieldException e) {
                // Walk to the superclass.
            }
        }
        throw new IllegalArgumentException("no xpRange on " + block.getClass().getName());
    }

    /**
     * {@code mob}: a real mob of {@code type}, built with its own constructor, then the case's state: {@code baby}
     * ({@code Zombie.setBaby} for the zombie family, else {@code AgeableMob.setAge}), {@code size} ({@code Slime.setSize}),
     * {@code jockey} ({@code Chicken.setChickenJockey}) and {@code equip} ({@code setItemSlot} plus {@code setDropChance}).
     * {@code Entity.random} is a {@code LegacyRandomSource} of {@code seed}. Output: {@code value <shouldDropExperience>
     * <getBaseExperienceReward>}; the reward is read through {@code LivingEntity}'s protected method, so the override runs.
     */
    static String mob(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        var type = BuiltInRegistries.ENTITY_TYPE.getValue(Identifier.parse(c.get("type").getAsString()));
        if (type == null) throw new IllegalArgumentException("entity " + c.get("type"));
        var created = type.create(level, net.minecraft.world.entity.EntitySpawnReason.LOAD);
        if (!(created instanceof net.minecraft.world.entity.Mob mob)) throw new IllegalArgumentException("not a Mob " + c.get("type"));
        VanillaEnchantOracle.set(Entity.class, mob, "random", RandomSource.create(c.get("seed").getAsLong()));
        if (c.get("baby").getAsBoolean()) {
            if (mob instanceof net.minecraft.world.entity.monster.zombie.Zombie zombie) {
                zombie.setBaby(true);
        } else if (mob instanceof net.minecraft.world.entity.AgeableMob ageable) {
            // AgeableMob.isBaby is `age < 0`. The age and ageBoundaryReached (Hoglin's xpReward) are set directly:
            // AgeableMob.setAge reaches Cow's sound-variant registry, which the headless oracle does not load.
            VanillaEnchantOracle.set(net.minecraft.world.entity.AgeableMob.class, ageable, "age", -24000);
            var boundary = net.minecraft.world.entity.AgeableMob.class.getDeclaredMethod("ageBoundaryReached");
            boundary.setAccessible(true);
            boundary.invoke(ageable);
            }
        }
        if (c.has("size") && mob instanceof net.minecraft.world.entity.monster.cubemob.Slime slime) {
            slime.setSize(c.get("size").getAsInt(), true);
        } else if (c.has("size") && mob instanceof net.minecraft.world.entity.monster.cubemob.MagmaCube magma) {
            magma.setSize(c.get("size").getAsInt(), true);
        }
        if (c.has("jockey") && mob instanceof net.minecraft.world.entity.animal.chicken.Chicken chicken) {
            chicken.setChickenJockey(c.get("jockey").getAsBoolean());
        }
        for (var el : c.getAsJsonArray("equip")) {
            JsonObject worn = el.getAsJsonObject();
            var slot = net.minecraft.world.entity.EquipmentSlot.valueOf(worn.get("slot").getAsString().toUpperCase(java.util.Locale.ROOT));
            mob.setItemSlot(slot, VanillaEnchantOracle.item(worn.get("item").getAsString()));
            mob.setDropChance(slot, Float.intBitsToFloat(worn.get("chance").getAsInt()));
        }
        boolean drop = mob.shouldDropExperience();
        var method = net.minecraft.world.entity.LivingEntity.class.getDeclaredMethod("getBaseExperienceReward", net.minecraft.server.level.ServerLevel.class);
        method.setAccessible(true);
        return "value " + (drop ? 1 : 0) + " " + (Integer) method.invoke(mob, level);
    }

    /**
     * {@code set_points} / {@code set_levels}: the {@code Type.set} lambda of {@code ExperienceCommand} (the enum's
     * {@code BiPredicate}, ExperienceCommand), run on the player. Output: {@code refused} when the points
     * lambda declines, else {@code value <bar>}.
     */
    static String set(JsonObject c) throws Exception {
        XpPlayer p = player(c);
        String kind = c.get("op").getAsString().equals("set_points") ? "POINTS" : "LEVELS";
        Class<?> type = Class.forName("net.minecraft.server.commands.ExperienceCommand$Type");
        Object constant = null;
        for (Object e : type.getEnumConstants()) {
            if (((Enum<?>) e).name().equals(kind)) constant = e;
        }
        java.lang.reflect.Field field = type.getDeclaredField("set");
        field.setAccessible(true);
        @SuppressWarnings("unchecked")
        java.util.function.BiPredicate<ServerPlayer, Integer> set = (java.util.function.BiPredicate<ServerPlayer, Integer>) field.get(constant);
        return set.test(p, c.get("amount").getAsInt()) ? "value " + bar(p) : "refused";
    }

    /**
     * {@code repair}: {@code ExperienceOrb.repairPlayerItems} (ExperienceOrb), the private method run on a
     * player whose equipment is the case's (mending on or off, damage). {@code Entity.random} is a
     * {@code LegacyRandomSource} of {@code seed}. Output: {@code value <XP left> <damage of each item in case order>}.
     */
    static String repair(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        XpPlayer p = VanillaEnchantOracle.make(XpPlayer.class);
        VanillaEnchantOracle.set(Entity.class, p, "random", RandomSource.create(c.get("seed").getAsLong()));
        VanillaEnchantOracle.set(Entity.class, p, "level", level);
        var equipment = new net.minecraft.world.entity.EntityEquipment();
        VanillaEnchantOracle.set(net.minecraft.world.entity.LivingEntity.class, p, "equipment", equipment);
        var items = c.getAsJsonArray("items");
        for (var el : items) {
            JsonObject worn = el.getAsJsonObject();
            var stack = new ItemStack(BuiltInRegistries.ITEM.getValue(Identifier.parse(worn.get("item").getAsString())));
            if (worn.get("mending").getAsBoolean()) {
                stack.enchant(VanillaEnchantOracle.enchantment("minecraft:mending"), 1);
            }
            stack.setDamageValue(worn.get("damage").getAsInt());
            equipment.set(net.minecraft.world.entity.EquipmentSlot.valueOf(worn.get("slot").getAsString().toUpperCase(java.util.Locale.ROOT)), stack);
        }
        var orb = VanillaEnchantOracle.make(ExperienceOrb.class);
        var method = ExperienceOrb.class.getDeclaredMethod("repairPlayerItems", ServerPlayer.class, int.class);
        method.setAccessible(true);
        int left = (Integer) method.invoke(orb, p, c.get("amount").getAsInt());
        StringBuilder out = new StringBuilder("value ").append(left);
        for (var el : items) {
            var slot = net.minecraft.world.entity.EquipmentSlot.valueOf(el.getAsJsonObject().get("slot").getAsString().toUpperCase(java.util.Locale.ROOT));
            out.append(' ').append(p.getItemBySlot(slot).getDamageValue());
        }
        return out.toString();
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        String op = c.get("op").getAsString();
        switch (op) {
            case "points": {
                XpPlayer p = player(c);
                p.giveExperiencePoints(c.get("amount").getAsInt());
                return "value " + bar(p);
            }
            case "levels": {
                XpPlayer p = player(c);
                p.giveExperienceLevels(c.get("amount").getAsInt());
                return "value " + bar(p);
            }
            case "enchant_cost": {
                XpPlayer p = player(c);
                p.onEnchantmentPerformed(ItemStack.EMPTY, c.get("cost").getAsInt());
                return "value " + bar(p);
            }
            case "needed": {
                XpPlayer p = player(c);
                return "value " + p.getXpNeededForNextLevel();
            }
            case "orb_split": {
                int remaining = c.get("amount").getAsInt();
                StringBuilder out = new StringBuilder("value");
                while (remaining > 0) {
                    int piece = ExperienceOrb.getExperienceValue(remaining);
                    remaining -= piece;
                    out.append(' ').append(piece);
                }
                return out.toString();
            }
            case "set_points":
            case "set_levels":
                return set(c);
            case "repair":
                return repair(level, c);
            case "mob": {
                return mob(level, c);
            }
            case "block_xp": {
                Block block = BuiltInRegistries.BLOCK.getValue(Identifier.parse(c.get("block").getAsString()));
                if (block == null) throw new IllegalArgumentException("block " + c.get("block"));
                IntProvider range = xpRange(block);
                ItemStack tool = new ItemStack(Items.DIAMOND_PICKAXE);
                if (c.get("silk").getAsBoolean()) {
                    tool = VanillaEnchantOracle.stack(Items.DIAMOND_PICKAXE, JsonParser.parseString("{\"minecraft:silk_touch\":1}").getAsJsonObject());
                }
                RandomSource random = RandomSource.create(c.get("seed").getAsLong());
                StringBuilder out = new StringBuilder("value");
                for (int i = 0; i < c.get("draws").getAsInt(); i++) {
                    int sampled = range.sample(random);
                    out.append(' ').append(EnchantmentHelper.processBlockExperience(level, tool, sampled));
                }
                return out.toString();
            }
            default:
                throw new IllegalArgumentException("op " + op);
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
