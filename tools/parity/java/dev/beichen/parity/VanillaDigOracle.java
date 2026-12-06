package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.tags.FluidTags;
import net.minecraft.tags.TagKey;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.enchantment.EnchantmentHelper;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.material.Fluid;

/**
 * Mining speed, the destroy progress of one block and the attribute values behind them, for the parity harness
 * {@code tools/parity/test_dig_parity.py}. The player is a real {@link ServerPlayer} allocated without its
 * constructor (as {@link VanillaEnchantOracle} does), with its attribute map, active effects and inventory set and
 * the held item's and helmet's enchant modifiers applied by {@link EnchantmentHelper#forEachModifier}. Only the two
 * environment reads that need a live level are stubbed at the method boundary: {@code isEyeInFluid(WATER)} and
 * {@code onGround()}, which {@code Player.getDestroySpeed} calls virtually.
 *
 * <p>Output per case: {@code value hardness=… correct=… speed=… progress=… eff=… bbs=… sub=…}, floats as their IEEE
 * bits (the attribute values as f64 bits). The probe is {@code parity-probe dig}.
 */
public final class VanillaDigOracle {
    /** A {@code ServerPlayer} whose two environment reads are the case's flags. */
    static final class DigPlayer extends ServerPlayer {
        boolean eyeInWater;
        boolean onGroundFlag = true;

        DigPlayer() {
            super(null, null, null, null);
        }

        @Override
        public boolean isEyeInFluid(TagKey<Fluid> fluid) {
            return eyeInWater && fluid == FluidTags.WATER;
        }

        @Override
        public boolean onGround() {
            return onGroundFlag;
        }
    }

    static boolean flag(JsonObject c, String key, boolean fallback) {
        return c.has(key) && !c.get(key).isJsonNull() ? c.get(key).getAsBoolean() : fallback;
    }

    static Integer amplifier(JsonObject c, String key) {
        return c.has(key) && !c.get(key).isJsonNull() ? c.get(key).getAsInt() : null;
    }

    /** {@code EnchantmentHelper.forEachModifier(stack, slot, …)}, each modifier added as a transient modifier. */
    static void applyEnchantModifiers(DigPlayer player, ItemStack stack, EquipmentSlot slot) {
        EnchantmentHelper.forEachModifier(stack, slot,
            (attribute, modifier) -> player.getAttributes().getInstance(attribute).addOrUpdateTransientModifier(modifier));
    }

    static String hex(float value) {
        return String.format("%08x", Float.floatToRawIntBits(value));
    }

    static String hexd(double value) {
        return String.format("%016x", Double.doubleToRawLongBits(value));
    }

    static String run(JsonObject c) throws Exception {
        Block block = BuiltInRegistries.BLOCK.getValue(Identifier.parse(c.get("block").getAsString()));
        BlockState state = block.defaultBlockState();
        boolean hasTool = c.has("tool") && !c.get("tool").isJsonNull();

        DigPlayer player = VanillaEnchantOracle.make(DigPlayer.class);
        player.eyeInWater = flag(c, "water", false);
        player.onGroundFlag = flag(c, "ground", true);
        VanillaEnchantOracle.set(LivingEntity.class, player, "attributes",
            new AttributeMap(Player.createAttributes().build()));
        Map<Holder<MobEffect>, MobEffectInstance> effects = new HashMap<>();
        VanillaEnchantOracle.set(LivingEntity.class, player, "activeEffects", effects);
        if (amplifier(c, "haste") != null) {
            effects.put(MobEffects.HASTE, new MobEffectInstance(MobEffects.HASTE, 1000, amplifier(c, "haste")));
        }
        if (amplifier(c, "conduit") != null) {
            effects.put(MobEffects.CONDUIT_POWER, new MobEffectInstance(MobEffects.CONDUIT_POWER, 1000, amplifier(c, "conduit")));
        }
        if (amplifier(c, "fatigue") != null) {
            effects.put(MobEffects.MINING_FATIGUE, new MobEffectInstance(MobEffects.MINING_FATIGUE, 1000, amplifier(c, "fatigue")));
        }

        Inventory inventory = new Inventory(player, new EntityEquipment());
        VanillaEnchantOracle.set(Player.class, player, "inventory", inventory);
        ItemStack held = ItemStack.EMPTY;
        if (hasTool) {
            // Enchantments belong to the held item: the empty hand carries none.
            JsonObject spec = new JsonObject();
            spec.addProperty("item", c.get("tool").getAsString());
            if (c.has("enchants")) spec.add("enchants", c.get("enchants"));
            held = VanillaEnchantOracle.build(spec);
            applyEnchantModifiers(player, held, EquipmentSlot.MAINHAND);
        }
        inventory.setItem(0, held);
        if (flag(c, "aqua", false)) {
            JsonObject helmet = new JsonObject();
            helmet.addProperty("item", "minecraft:diamond_helmet");
            JsonObject enchants = new JsonObject();
            enchants.addProperty("minecraft:aqua_affinity", 1);
            helmet.add("enchants", enchants);
            applyEnchantModifiers(player, VanillaEnchantOracle.build(helmet), EquipmentSlot.HEAD);
        }

        float hardness = state.getDestroySpeed((BlockGetter) null, BlockPos.ZERO);
        boolean correct = player.hasCorrectToolForDrops(state);
        float speed = player.getDestroySpeed(state);
        float progress = state.getDestroyProgress(player, (BlockGetter) null, BlockPos.ZERO);
        double efficiency = player.getAttributeValue(Attributes.MINING_EFFICIENCY);
        double breakSpeed = player.getAttributeValue(Attributes.BLOCK_BREAK_SPEED);
        double submerged = player.getAttributes().getValue(Attributes.SUBMERGED_MINING_SPEED);
        return "value hardness=" + hex(hardness) + " correct=" + (correct ? 1 : 0) + " speed=" + hex(speed)
            + " progress=" + hex(progress) + " eff=" + hexd(efficiency) + " bbs=" + hexd(breakSpeed)
            + " sub=" + hexd(submerged);
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("error " + root);
                }
            }
        }
    }
}
