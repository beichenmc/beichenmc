// Vanilla brewing values for the brew differential harness: the brewing stand's block entity (`serverTick`
// over the fuel charge, the 400-tick brew, the mix at completion and the bottle/ingredient/fuel slots), the
// brewing stand menu's slot rules (`Slot.mayPlace`), and each potion's effects (`Potion.getEffects`). They run
// on vanilla's own classes over the headless ServerLevel of VanillaBlockUpdateOracle, the same setup as
// VanillaEnchantOracle; the brewing recipes come from the datapack through the level's RecipeManager.
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.RandomSource;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.inventory.BrewingStandMenu;
import net.minecraft.world.inventory.ContainerData;
import net.minecraft.world.inventory.SimpleContainerData;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.alchemy.Potion;
import net.minecraft.world.item.alchemy.PotionContents;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.BrewingStandBlockEntity;

/**
 * One case per line: `{"op": ..., ...}`. Output per case: `value <text>`, or `oracle error <message>` when vanilla throws.
 *
 * Ops: `brew` (`slots`: slot → stack, `ticks`: tick counts to snapshot after, the stand ticked from its fresh state,
 * `set`: `{at, slot, stack?}` events that replace a slot once `at` ticks are done), `place` (`slot`, `stack`: `Slot.mayPlace` of the brewing stand menu), `potion_effects`
 * (`potion`: the registry id; each effect as `id:duration:amplifier`).
 */
public final class VanillaBrewOracle {
    /** The stand's position in the brew cases; the level answers AIR elsewhere, the stand is the only block in use. */
    static final BlockPos STAND = new BlockPos(0, 64, 0);

    /** A stack from a brew case: `item`, `count`, and `potion` (a registry id; absent means no potion_contents). */
    static ItemStack stack(JsonObject o) {
        Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse(o.get("item").getAsString()));
        int count = o.has("count") ? o.get("count").getAsInt() : 1;
        if (o.has("potion")) {
            Potion potion = BuiltInRegistries.POTION.getValue(Identifier.parse(o.get("potion").getAsString()));
            return PotionContents.createItemStack(item, BuiltInRegistries.POTION.wrapAsHolder(potion));
        }
        return new ItemStack(item, count);
    }

    /** A stack as `item xN p<potion>`, `-` when empty; `p-` for a stack with no potion. */
    static String canon(ItemStack stack) {
        if (stack.isEmpty()) return "-";
        PotionContents contents = stack.get(DataComponents.POTION_CONTENTS);
        String potion = contents == null || contents.potion().isEmpty()
            ? "-" : String.valueOf(BuiltInRegistries.POTION.getKey(contents.potion().get().value()));
        return BuiltInRegistries.ITEM.getKey(stack.getItem()) + " x" + stack.getCount() + " p" + potion;
    }

    /**
     * `BrewingStandBlockEntity.serverTick` on a fresh stand, snapshotted after each tick count in `ticks`: the data
     * slots (brew time, fuel, total brew time, total fuel), the speed multiplier's IEEE bits, and the five slots.
     */
    static String brew(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        if (level.registries == null) level.registries = ParityData.access;
        if (level.cells == null) level.cells = new HashMap<>();
        level.cells.clear();
        level.cells.put(STAND, Blocks.BREWING_STAND.defaultBlockState());
        BrewingStandBlockEntity entity = new BrewingStandBlockEntity(STAND, Blocks.BREWING_STAND.defaultBlockState());
        VanillaEnchantOracle.set(net.minecraft.world.level.block.entity.BlockEntity.class, entity, "level", level);
        for (Map.Entry<String, JsonElement> slot : c.getAsJsonObject("slots").entrySet()) {
            entity.setItem(Integer.parseInt(slot.getKey()), stack(slot.getValue().getAsJsonObject()));
        }
        ContainerData data = (ContainerData) VanillaEnchantOracle.inherited(entity, "dataAccess");
        // `set` events change a slot after `at` ticks (before the snapshot at `at`): a bottle or the ingredient taken or
        // swapped mid-brew is what cancels a brew (`BrewingStandBlockEntity.serverTick`, the `!brewable` / ingredient branch).
        Map<Integer, List<JsonObject>> events = new HashMap<>();
        if (c.has("set")) {
            for (JsonElement e : c.getAsJsonArray("set")) {
                JsonObject m = e.getAsJsonObject();
                events.computeIfAbsent(m.get("at").getAsInt(), k -> new ArrayList<>()).add(m);
            }
        }
        Set<Integer> snapAt = new HashSet<>();
        int last = 0;
        for (JsonElement element : c.getAsJsonArray("ticks")) {
            snapAt.add(element.getAsInt());
            last = Math.max(last, element.getAsInt());
        }
        List<String> snapshots = new ArrayList<>();
        for (int k = 0; k <= last; k++) {
            if (k > 0) BrewingStandBlockEntity.serverTick(level, STAND, Blocks.BREWING_STAND.defaultBlockState(), entity);
            for (JsonObject m : events.getOrDefault(k, List.of())) {
                entity.setItem(m.get("slot").getAsInt(), m.has("stack") ? stack(m.getAsJsonObject("stack")) : ItemStack.EMPTY);
            }
            if (!snapAt.contains(k)) continue;
            float speed = (Float) VanillaEnchantOracle.field(BrewingStandBlockEntity.class, entity, "speedMultiplier");
            List<String> items = new ArrayList<>();
            for (int i = 0; i < 5; i++) items.add(canon(entity.getItem(i)));
            snapshots.add("t=" + k
                + " brew=" + data.get(0) + " fuel=" + data.get(1)
                + " total=" + data.get(2) + " total_fuel=" + data.get(3)
                + " speed=" + Float.floatToIntBits(speed)
                + " items=" + String.join("|", items));
        }
        return "value " + String.join(" ; ", snapshots);
    }

    /** `BrewingStandMenu.getSlot(slot).mayPlace(stack)` on a fresh menu: `1` when the slot accepts the stack. */
    static String place(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        if (level.registries == null) level.registries = ParityData.access;
        Player player = VanillaEnchantOracle.player(false, 0);
        VanillaEnchantOracle.set(Entity.class, player, "level", level);
        BrewingStandMenu menu = new BrewingStandMenu(0, new Inventory(player, new EntityEquipment()),
            new SimpleContainer(5), new SimpleContainerData(4));
        Slot slot = menu.getSlot(c.get("slot").getAsInt());
        return "value " + (slot.mayPlace(stack(c.getAsJsonObject("stack"))) ? 1 : 0);
    }

    /** `Potion.getEffects` of one registry potion: `id:duration:amplifier` per effect, `-` when it has none. */
    static String potionEffects(JsonObject c) {
        Potion potion = BuiltInRegistries.POTION.getValue(Identifier.parse(c.get("potion").getAsString()));
        List<String> effects = new ArrayList<>();
        for (MobEffectInstance effect : potion.getEffects()) {
            effects.add(BuiltInRegistries.MOB_EFFECT.getKey(effect.getEffect().value()) + ":"
                + effect.getDuration() + ":" + effect.getAmplifier());
        }
        return "value " + (effects.isEmpty() ? "-" : String.join(",", effects));
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "brew":
                return brew(level, c);
            case "place":
                return place(level, c);
            case "potion_effects":
                return potionEffects(c);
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
        VanillaBlockUpdateOracle.unsafe = VanillaEnchantOracle.unsafe;
        VanillaBlockUpdateOracle.allocate = VanillaEnchantOracle.allocate;
        // The block-update oracle's tag bindings and overworld type, which its level reads (as VanillaBlockUpdateOracle.main does).
        java.nio.file.Path resources = Path.of(args[0]);
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        // The brewing stand reads its mixes from the level's RecipeManager: the datapack recipes, finalized so the
        // `BREWING_REAGENTS` / `BREWING_INPUTS` property sets exist (`MinecraftServer` runs this after loading).
        VanillaBlockUpdateOracle.Server.recipes = new net.minecraft.world.item.crafting.RecipeManager(ParityData.lookup);
        VanillaBlockUpdateOracle.Server.recipes.finalizeRecipeLoading(FeatureFlags.DEFAULT_FLAGS);
        // The block-update oracle's level: the fake chunk, the neighbour updater and the tick containers a brewing stand
        // needs (its fuel refill and bottle bits set blocks and mark the chunk unsaved).
        // The level answers AIR for an unset cell (`Level.updateNeighbourForOutputSignal` reads the neighbours).
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        JsonObject empty = new JsonObject();
        empty.add("cells", new JsonArray());
        empty.addProperty("seed", 4L);
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(empty);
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
