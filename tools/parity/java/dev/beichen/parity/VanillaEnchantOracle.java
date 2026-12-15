// Vanilla enchantment values for the enchant differential harness: the EnchantmentHelper entry points
// the probe mirrors (fishing luck and time, trident return, mending, compatibility, the worn-equipment
// level, damage protection and the weapon damage value). They run on vanilla's own classes over the
// headless ServerLevel of VanillaBlockUpdateOracle; the entities are allocated without constructors
// and get their position and random source by reflection, the equipment array is an EntityEquipment.
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.nio.file.*;
import java.util.*;
import java.util.stream.Collectors;
import java.util.stream.Stream;
import net.minecraft.core.Holder;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.HolderSet;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.tags.EnchantmentTags;
import net.minecraft.tags.TagKey;
import net.minecraft.util.Mth;
import net.minecraft.util.RandomSource;
import net.minecraft.util.Util;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageTypes;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.enchantment.Enchantment;
import net.minecraft.world.item.enchantment.EnchantmentHelper;
import net.minecraft.world.item.enchantment.EnchantmentInstance;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.core.BlockPos;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.component.DataComponents;
import net.minecraft.network.chat.Component;
import net.minecraft.world.Container;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.inventory.AnvilMenu;
import net.minecraft.world.inventory.ContainerLevelAccess;
import net.minecraft.world.inventory.DataSlot;
import net.minecraft.world.inventory.EnchantmentMenu;
import net.minecraft.world.inventory.GrindstoneMenu;
import net.minecraft.world.inventory.Slot;
import net.minecraft.world.item.enchantment.ItemEnchantments;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.EnchantingTableBlock;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;

/**
 * One case per line: `{"op": ..., ...}`. Output per case: `value <text>` (ints in decimal,
 * floats as their IEEE bits), or `oracle error <message>` when vanilla throws.
 *
 * Ops: `fishing_luck` and `fishing_time` (`rod`: enchant map), `trident_return` (`weapon`),
 * `mending` (`weapon`, `durability`), `compatible` (`existing`: list, `target`), `level`
 * (`slots`: slot name → enchant map, `enchantment`), `damage_protection` (`slots`), `modify_damage`
 * (`weapon`, `victim` entity type, `base`).
 */
public final class VanillaEnchantOracle {
    static Object unsafe;
    static Method allocate;

    @SuppressWarnings("unchecked")
    static <T> T make(Class<T> type) throws Exception {
        return (T) allocate.invoke(unsafe, type);
    }

    static void set(Class<?> owner, Object target, String name, Object value) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        f.set(target, value);
    }

    static Object field(Class<?> owner, Object target, String name) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        return f.get(target);
    }

    /** `DamageSource(generic)` with no direct or causing entity, as the probe builds it. */
    static DamageSource generic() {
        return new DamageSource(ParityData.lookup.lookupOrThrow(Registries.DAMAGE_TYPE).getOrThrow(DamageTypes.GENERIC));
    }

    static Holder<Enchantment> enchantment(String name) {
        return ParityData.lookup.lookupOrThrow(Registries.ENCHANTMENT)
            .getOrThrow(ResourceKey.create(Registries.ENCHANTMENT, Identifier.parse(name)));
    }

    static EquipmentSlot slot(String name) {
        return switch (name) {
            case "mainhand" -> EquipmentSlot.MAINHAND;
            case "offhand" -> EquipmentSlot.OFFHAND;
            case "feet" -> EquipmentSlot.FEET;
            case "legs" -> EquipmentSlot.LEGS;
            case "chest" -> EquipmentSlot.CHEST;
            case "head" -> EquipmentSlot.HEAD;
            default -> throw new IllegalArgumentException("slot " + name);
        };
    }

    static Item itemFor(EquipmentSlot slot) {
        return switch (slot) {
            case MAINHAND -> Items.DIAMOND_SWORD;
            case OFFHAND -> Items.SHIELD;
            case FEET -> Items.DIAMOND_BOOTS;
            case LEGS -> Items.DIAMOND_LEGGINGS;
            case CHEST -> Items.DIAMOND_CHESTPLATE;
            case HEAD -> Items.DIAMOND_HELMET;
            default -> throw new IllegalArgumentException("slot " + slot);
        };
    }

    /** An item stack with the enchant map applied in name order (the probe sorts the same way). */
    static ItemStack stack(Item item, JsonObject enchants) {
        ItemStack stack = new ItemStack(item);
        for (String name : new TreeSet<>(enchants.keySet())) {
            stack.enchant(enchantment(name), enchants.get(name).getAsInt());
        }
        return stack;
    }

    /** A plain item stack by registry name. */
    static ItemStack item(String name) {
        Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse(name));
        if (item == null) throw new IllegalArgumentException("item " + name);
        return new ItemStack(item);
    }

    static String enchantmentName(Holder<Enchantment> holder) {
        return holder.unwrapKey().orElseThrow().identifier().toString();
    }

    /** `name:level,...` in list order, or `-` when empty (the probe prints the same). */
    static String instances(List<EnchantmentInstance> list) {
        return list.isEmpty()
            ? "-"
            : list.stream()
                .map(i -> enchantmentName(i.enchantment()) + ":" + i.level())
                .collect(Collectors.joining(","));
    }

    /**
     * The `Enchantment` source stream of a case, in vanilla's iteration order: no `options` = the
     * whole registry in registry order (`Registry.listElements`), a `"#tag"` string = that
     * enchantment tag's HolderSet in bound order, an array = the direct list in its own order
     * (`HolderSet.Direct`). `selectEnchantment`'s weighted pick walks this order.
     */
    static Stream<Holder<Enchantment>> source(JsonObject c) {
        HolderLookup.RegistryLookup<Enchantment> lookup = ParityData.lookup.lookupOrThrow(Registries.ENCHANTMENT);
        JsonElement options = c.get("options");
        if (options == null || options.isJsonNull()) {
            return lookup.listElements().map(h -> (Holder<Enchantment>) h);
        }
        if (options.isJsonPrimitive()) {
            String ref = options.getAsString();
            TagKey<Enchantment> key = TagKey.create(Registries.ENCHANTMENT, Identifier.parse(ref.substring(1)));
            return lookup.getOrThrow(key).stream();
        }
        List<Holder<Enchantment>> list = new ArrayList<>();
        for (JsonElement e : options.getAsJsonArray()) list.add(enchantment(e.getAsString()));
        return list.stream();
    }

    /** A zombie with its equipment array allocated and the given worn pieces set. */
    static LivingEntity zombie(VanillaBlockUpdateOracle.World level, JsonObject slots) throws Exception {
        Zombie zombie = make(Zombie.class);
        // An allocated instance skips the constructor: give it the type the damage checks read (`getType()`).
        set(Entity.class, zombie, "type", EntityTypes.ZOMBIE);
        set(Entity.class, zombie, "position", new Vec3(0.5, 64.0, 0.5));
        set(Entity.class, zombie, "random", RandomSource.create(1L));
        // `LivingEntity.equipment` is final and unset on an allocated instance: give it a fresh array.
        set(LivingEntity.class, zombie, "equipment", new EntityEquipment());
        EntityEquipment equipment = (EntityEquipment) field(LivingEntity.class, zombie, "equipment");
        for (String name : slots.keySet()) {
            EquipmentSlot slot = slot(name);
            equipment.set(slot, stack(itemFor(slot), slots.getAsJsonObject(name)));
        }
        return zombie;
    }

    static ItemEntity fisher(VanillaBlockUpdateOracle.World level) throws Exception {
        ItemEntity entity = make(ItemEntity.class);
        set(Entity.class, entity, "position", new Vec3(0.5, 64.0, 0.5));
        set(Entity.class, entity, "random", RandomSource.create(2L));
        return entity;
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "fishing_luck":
                return "value " + EnchantmentHelper.getFishingLuckBonus(level, stack(Items.FISHING_ROD, c.getAsJsonObject("rod")), fisher(level));
            case "fishing_time":
                return "value " + Float.floatToIntBits(EnchantmentHelper.getFishingTimeReduction(level, stack(Items.FISHING_ROD, c.getAsJsonObject("rod")), fisher(level)));
            case "trident_return":
                return "value " + EnchantmentHelper.getTridentReturnToOwnerAcceleration(level, stack(Items.TRIDENT, c.getAsJsonObject("weapon")), fisher(level));
            case "mending":
                return "value " + EnchantmentHelper.modifyDurabilityToRepairFromXp(level, stack(Items.DIAMOND_SWORD, c.getAsJsonObject("weapon")), c.get("durability").getAsInt());
            case "compatible": {
                List<Holder<Enchantment>> existing = new ArrayList<>();
                for (JsonElement name : c.getAsJsonArray("existing")) {
                    existing.add(enchantment(name.getAsString()));
                }
                return "value " + EnchantmentHelper.isEnchantmentCompatible(existing, enchantment(c.get("target").getAsString()));
            }
            case "level": {
                LivingEntity entity = zombie(level, c.getAsJsonObject("slots"));
                return "value " + EnchantmentHelper.getEnchantmentLevel(enchantment(c.get("enchantment").getAsString()), entity);
            }
            case "damage_protection": {
                LivingEntity entity = zombie(level, c.getAsJsonObject("slots"));
                DamageSource source = generic();
                return "value " + Float.floatToIntBits(EnchantmentHelper.getDamageProtection(level, entity, source));
            }
            case "modify_damage": {
                Zombie victim = make(Zombie.class);
                set(Entity.class, victim, "type", EntityTypes.ZOMBIE);
                set(Entity.class, victim, "position", new Vec3(0.5, 64.0, 0.5));
                set(Entity.class, victim, "random", RandomSource.create(3L));
                DamageSource source = generic();
                float out = EnchantmentHelper.modifyDamage(level, stack(Items.DIAMOND_SWORD, c.getAsJsonObject("weapon")), victim, source, c.get("base").getAsFloat());
                return "value " + Float.floatToIntBits(out);
            }
            case "applicable": {
                // `Enchantment.canEnchant` (`Enchantment`) and `isPrimaryItem`
                // (`:129-131`) on the case's item — the two applicability predicates.
                ItemStack stack = item(c.get("item").getAsString());
                Enchantment enchant = enchantment(c.get("enchantment").getAsString()).value();
                return "value " + (enchant.canEnchant(stack) ? 1 : 0) + " " + (enchant.isPrimaryItem(stack) ? 1 : 0);
            }
            case "available": {
                // `EnchantmentHelper.getAvailableEnchantmentResults` (`:596-610`).
                ItemStack stack = item(c.get("item").getAsString());
                return "value " + instances(EnchantmentHelper.getAvailableEnchantmentResults(c.get("cost").getAsInt(), stack, source(c)));
            }
            case "select": {
                // `EnchantmentHelper.selectEnchantment` (`:549-580`) with `RandomSource.create(seed)`.
                ItemStack stack = item(c.get("item").getAsString());
                RandomSource random = RandomSource.create(c.get("seed").getAsLong());
                return "value " + instances(EnchantmentHelper.selectEnchantment(random, stack, c.get("cost").getAsInt(), source(c)));
            }
            case "randomly": {
                // `EnchantRandomlyFunction.run` (`EnchantRandomlyFunction`) minus the
                // LootContext: the compatibility filter, `Util.getRandomSafe`, `Mth.nextInt` level.
                ItemStack stack = item(c.get("item").getAsString());
                boolean targetIsBook = stack.is(Items.BOOK);
                boolean shouldCheck = !targetIsBook && c.get("only_compatible").getAsBoolean();
                RandomSource random = RandomSource.create(c.get("seed").getAsLong());
                List<Holder<Enchantment>> compatible = source(c)
                    .filter(h -> !shouldCheck || h.value().canEnchant(stack))
                    .collect(Collectors.toList());
                Optional<Holder<Enchantment>> pick = Util.getRandomSafe(compatible, random);
                if (pick.isEmpty()) return "value -";
                int lvl = Mth.nextInt(random, pick.get().value().getMinLevel(), pick.get().value().getMaxLevel());
                return "value " + enchantmentName(pick.get()) + ":" + lvl;
            }
            case "table":
                if (level.registries == null) level.registries = ParityData.access;
                if (level.cells == null) level.cells = new HashMap<>();
                return table(level, c);
            case "anvil":
                return anvil(level, c);
            case "grindstone":
                return grindstone(level, c);
            default:
                throw new IllegalArgumentException("op " + c.get("op"));
        }
    }

    /** The enchanting table's position in the menu cases; bookshelves and blockers are relative to it. */
    static final BlockPos TABLE = new BlockPos(0, 64, 0);

    /** A player with the given creative flag and enchantment seed; `abilities` and the seed are the only fields the menus read. */
    static Player player(boolean creative, int enchantmentSeed) throws Exception {
        Player player = make(ServerPlayer.class);
        Abilities abilities = new Abilities();
        abilities.instabuild = creative;
        set(Player.class, player, "abilities", abilities);
        set(Player.class, player, "enchantmentSeed", enchantmentSeed);
        return player;
    }

    /** A field of `target` or of its superclasses (the menus keep their container fields on the bases). */
    static Object inherited(Object target, String name) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                Field f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(target);
            } catch (NoSuchFieldException missing) {
                // not declared here: try the superclass
            }
        }
        throw new NoSuchFieldException(name);
    }

    /** A stack from a menu case: `item`, `count`, `damage`, `repair_cost`, `name` and `enchants` (name → level). */
    static ItemStack build(JsonObject o) {
        Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse(o.get("item").getAsString()));
        ItemStack stack = new ItemStack(item, o.has("count") ? o.get("count").getAsInt() : 1);
        if (o.has("damage")) stack.setDamageValue(o.get("damage").getAsInt());
        if (o.has("repair_cost")) stack.set(DataComponents.REPAIR_COST, o.get("repair_cost").getAsInt());
        if (o.has("name")) stack.set(DataComponents.CUSTOM_NAME, Component.literal(o.get("name").getAsString()));
        if (o.has("enchants")) {
            JsonObject enchants = o.getAsJsonObject("enchants");
            ItemEnchantments.Mutable map = new ItemEnchantments.Mutable(ItemEnchantments.EMPTY);
            for (String name : new TreeSet<>(enchants.keySet())) {
                map.set(enchantment(name), enchants.get(name).getAsInt());
            }
            stack.set(stack.is(Items.ENCHANTED_BOOK) ? DataComponents.STORED_ENCHANTMENTS : DataComponents.ENCHANTMENTS, map.toImmutable());
        }
        return stack;
    }

    /** A result stack as `item xN dD rR eENCHANTS nNAME`, `-` when empty; enchantments sorted by name. */
    static String canon(ItemStack stack) {
        if (stack.isEmpty()) return "-";
        List<String> enchants = new ArrayList<>();
        for (var e : EnchantmentHelper.getEnchantmentsForCrafting(stack).entrySet()) {
            enchants.add(enchantmentName(e.getKey()) + ":" + e.getIntValue());
        }
        Collections.sort(enchants);
        Component name = stack.get(DataComponents.CUSTOM_NAME);
        return BuiltInRegistries.ITEM.getKey(stack.getItem()) + " x" + stack.getCount()
            + " d" + stack.getDamageValue()
            + " r" + stack.getOrDefault(DataComponents.REPAIR_COST, 0)
            + " e" + (enchants.isEmpty() ? "-" : String.join(",", enchants))
            + " n" + (name == null ? "-" : name.getString());
    }

    /** `EnchantmentMenu.getEnchantmentList` (private): the offers of one button, seeded by the menu's enchantment seed. */
    @SuppressWarnings("unchecked")
    static List<EnchantmentInstance> offers(EnchantmentMenu menu, RegistryAccess access, ItemStack item, int slot, int cost) throws Exception {
        Method m = EnchantmentMenu.class.getDeclaredMethod("getEnchantmentList", net.minecraft.core.HolderGetter.Provider.class, ItemStack.class, int.class, int.class);
        m.setAccessible(true);
        return (List<EnchantmentInstance>) m.invoke(menu, access, item, slot, cost);
    }

    /**
     * `EnchantmentMenu.slotsChanged` on a real menu over the headless level: the bookshelves the table
     * counts (`isValidBookShelf` over `BOOKSHELF_OFFSETS`), the three costs and clues, and each button's offer list.
     */
    static String table(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        level.cells.clear();
        // The level answers AIR for an unset cell (`VanillaBlockUpdateOracle.World.getBlockState`), and that
        // constant is not initialised in this oracle: fill the whole bookshelf box explicitly.
        for (int x = -2; x <= 2; x++) {
            for (int y = 0; y <= 1; y++) {
                for (int z = -2; z <= 2; z++) {
                    level.cells.put(TABLE.offset(x, y, z), Blocks.AIR.defaultBlockState());
                }
            }
        }
        for (JsonElement e : c.getAsJsonArray("blocks")) {
            JsonArray b = e.getAsJsonArray();
            Block block = BuiltInRegistries.BLOCK.getValue(Identifier.parse(b.get(3).getAsString()));
            level.cells.put(TABLE.offset(b.get(0).getAsInt(), b.get(1).getAsInt(), b.get(2).getAsInt()), block.defaultBlockState());
        }
        ItemStack item = item(c.get("item").getAsString());
        Player player = player(false, c.get("seed").getAsInt());
        EnchantmentMenu menu = new EnchantmentMenu(0, new Inventory(player, new EntityEquipment()), ContainerLevelAccess.create(level, TABLE));
        Container slots = (Container) inherited(menu, "enchantSlots");
        slots.setItem(0, item);
        slots.setItem(1, new ItemStack(Items.LAPIS_LAZULI, 3));
        menu.slotsChanged(slots);
        int shelves = 0;
        for (BlockPos offset : EnchantingTableBlock.BOOKSHELF_OFFSETS) {
            if (EnchantingTableBlock.isValidBookShelf(level, TABLE, offset)) shelves++;
        }
        List<String> lists = new ArrayList<>();
        for (int i = 0; i < 3; i++) {
            lists.add(menu.costs[i] > 0 ? instances(offers(menu, level.registryAccess(), item, i, menu.costs[i])) : "-");
        }
        return "value shelves=" + shelves
            + " costs=" + menu.costs[0] + "," + menu.costs[1] + "," + menu.costs[2]
            + " clues=" + menu.enchantClue[0] + ":" + menu.levelClue[0] + ","
            + menu.enchantClue[1] + ":" + menu.levelClue[1] + "," + menu.enchantClue[2] + ":" + menu.levelClue[2]
            + " lists=" + String.join("|", lists);
    }

    /**
     * `AnvilMenu.setItemName` after the two inputs are placed: `createResult` runs through the real
     * container listeners. Prints the cost data slot, the repair materials used, the rename-only flag
     * and the result stack.
     */
    static String anvil(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Player player = player(c.get("creative").getAsBoolean(), 0);
        AnvilMenu menu = new AnvilMenu(0, new Inventory(player, new EntityEquipment()), ContainerLevelAccess.create(level, TABLE));
        Container inputs = (Container) inherited(menu, "inputSlots");
        inputs.setItem(0, build(c.getAsJsonObject("left")));
        inputs.setItem(1, c.has("right") ? build(c.getAsJsonObject("right")) : ItemStack.EMPTY);
        menu.setItemName(c.get("name").getAsString());
        Container result = (Container) inherited(menu, "resultSlots");
        int cost = ((DataSlot) field(AnvilMenu.class, menu, "cost")).get();
        int used = (Integer) field(AnvilMenu.class, menu, "repairItemCountCost");
        boolean only = (Boolean) field(AnvilMenu.class, menu, "onlyRenaming");
        return "value cost=" + cost + " rcc=" + used + " only=" + (only ? 1 : 0) + " result=" + canon(result.getItem(0));
    }

    /** `GrindstoneMenu.computeResult` (private) and its slot's `getExperienceFromItem` on both inputs. */
    static String grindstone(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        GrindstoneMenu menu = new GrindstoneMenu(0, new Inventory(player(false, 0), new EntityEquipment()), ContainerLevelAccess.create(level, TABLE));
        ItemStack top = c.has("top") ? build(c.getAsJsonObject("top")) : ItemStack.EMPTY;
        ItemStack bottom = c.has("bottom") ? build(c.getAsJsonObject("bottom")) : ItemStack.EMPTY;
        Method compute = GrindstoneMenu.class.getDeclaredMethod("computeResult", ItemStack.class, ItemStack.class);
        compute.setAccessible(true);
        ItemStack result = (ItemStack) compute.invoke(menu, top, bottom);
        Slot slot = menu.getSlot(2);
        Method xp = slot.getClass().getDeclaredMethod("getExperienceFromItem", ItemStack.class);
        xp.setAccessible(true);
        return "value result=" + canon(result) + " xp=" + xp.invoke(slot, top) + "," + xp.invoke(slot, bottom);
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        unsafe = field.get(null);
        allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.World level = make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        set(Level.class, level, "random", level.rng);
        level.server = make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = make(VanillaBlockUpdateOracle.Loot.class);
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
