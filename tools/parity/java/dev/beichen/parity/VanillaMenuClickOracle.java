// Vanilla container clicks for the menu click differential harness (tools/parity/test_menu_click_parity.py).
// Each case builds a real 26.3 menu over the headless level of VanillaBlockUpdateOracle, sets its contents
// (`Slot.set`, so the menus' own setItem side effects run), then runs every click of the case the way
// `ServerGamePacketListenerImpl.handleContainerClick` does: suppressRemoteUpdates, clicked,
// resumeRemoteUpdates, broadcastChanges. A ContainerSynchronizer records what ServerPlayer would send for the
// slot, carried and data changes, and a fake connection records the ContainerSetSlot packets a crafting grid
// sends straight to the client (`CraftingMenu.slotChangedCraftingGrid`). The probe is `parity-probe menu_click`.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.network.HashedPatchMap;
import net.minecraft.network.protocol.Packet;
import net.minecraft.network.protocol.game.ClientboundContainerSetSlotPacket;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.server.network.ServerGamePacketListenerImpl;
import net.minecraft.util.RandomSource;
import net.minecraft.world.SimpleContainer;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.inventory.AbstractContainerMenu;
import net.minecraft.world.inventory.AnvilMenu;
import net.minecraft.world.inventory.BrewingStandMenu;
import net.minecraft.world.inventory.ChestMenu;
import net.minecraft.world.inventory.ContainerInput;
import net.minecraft.world.inventory.ContainerLevelAccess;
import net.minecraft.world.inventory.ContainerSynchronizer;
import net.minecraft.world.inventory.CraftingMenu;
import net.minecraft.world.inventory.DispenserMenu;
import net.minecraft.world.inventory.EnchantmentMenu;
import net.minecraft.world.inventory.FurnaceMenu;
import net.minecraft.world.inventory.GrindstoneMenu;
import net.minecraft.world.inventory.HopperMenu;
import net.minecraft.world.inventory.InventoryMenu;
import net.minecraft.world.inventory.RemoteSlot;
import net.minecraft.world.inventory.ShulkerBoxMenu;
import net.minecraft.world.inventory.SimpleContainerData;
import net.minecraft.world.inventory.SmithingMenu;
import net.minecraft.world.inventory.StonecutterMenu;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.crafting.RecipeManager;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.phys.Vec3;

/**
 * One case per line: `{"menu", "creative", "contents": [[slot, stack|null]...], "carried", "clicks": [[slot, button, type]...]}`.
 * Stacks are `VanillaEnchantOracle.build` objects. Output: `init <sends>` then one line per click:
 * `<every slot canon, " / "> | carried <canon> | drops <canon ..., or -> | sends <packets>`. `sends` lists
 * `slot <i> s<state> <canon>`, `carried <canon>`, `data <id> <value>` and `init s<state>` in the order vanilla
 * sends them. A vanilla throw prints `oracle error <class>`.
 */
public final class VanillaMenuClickOracle {
    static final BlockPos POS = new BlockPos(0, 64, 0);
    /** The packets of the click being run, in order. */
    static final List<String> SINK = new ArrayList<>();
    static final HashedPatchMap.HashGenerator HASHER = component -> 0;

    /** The case's creative flag, read by {@link FakePlayer#gameMode}. */
    static boolean CREATIVE;

    /** The stacks `Player.drop` was asked to throw, in order (the entity swing it would also run needs the full entity). */
    static final List<ItemStack> DROPS = new ArrayList<>();

    /**
     * A ServerPlayer that answers its game mode from the case. The allocated player has no game mode manager, and
     * `Player.isCreative` (the menus' creative checks) reads the game mode.
     */
    static final class FakePlayer extends ServerPlayer {
        FakePlayer() {
            super(null, null, null, null);
        }

        @Override
        public net.minecraft.world.entity.item.ItemEntity drop(ItemStack itemStack, boolean thrownFromHand, net.minecraft.util.Prediction prediction) {
            if (!itemStack.isEmpty()) {
                DROPS.add(itemStack.copy());
            }
            return null;
        }

        /** The fake player keeps no statistics; the counter is not compared. */
        @Override
        public void awardStat(net.minecraft.stats.Stat<?> stat, int amount) {
        }

        /** The fake player has no entity data for the equipment change to sync; the menus' slot effects are compared. */
        @Override
        public void onEquipItem(net.minecraft.world.entity.EquipmentSlot slot, ItemStack oldItem, ItemStack newItem) {
        }

        @Override
        public net.minecraft.world.level.GameType gameMode() {
            return CREATIVE ? net.minecraft.world.level.GameType.CREATIVE : net.minecraft.world.level.GameType.SURVIVAL;
        }
    }

    /** Allocated without its constructor (`VanillaBlockUpdateOracle.make`); `send` records the packets the menus send. */
    static final class FakeConnection extends ServerGamePacketListenerImpl {
        FakeConnection() {
            super(null, null, null, null);
        }

        @Override
        public void send(Packet<?> packet) {
            if (packet instanceof ClientboundContainerSetSlotPacket p) {
                SINK.add("slot " + p.getSlot() + " s" + p.getStateId() + " " + VanillaEnchantOracle.canon(p.getItem()));
            }
        }
    }

    static AbstractContainerMenu menu(String name, Inventory inventory, Player player, VanillaBlockUpdateOracle.World level) {
        ContainerLevelAccess access = ContainerLevelAccess.create(level, POS);
        return switch (name) {
            case "player" -> new InventoryMenu(inventory, true, player);
            case "crafting" -> new CraftingMenu(1, inventory, access);
            case "chest9x3" -> ChestMenu.threeRows(2, inventory, new SimpleContainer(27));
            case "chest9x6" -> ChestMenu.sixRows(3, inventory, new SimpleContainer(54));
            case "furnace" -> new FurnaceMenu(4, inventory, new SimpleContainer(3), new SimpleContainerData(4));
            case "hopper" -> new HopperMenu(5, inventory, new SimpleContainer(5));
            case "dispenser" -> new DispenserMenu(6, inventory, new SimpleContainer(9));
            case "shulker" -> new ShulkerBoxMenu(7, inventory, new SimpleContainer(27));
            case "brewing" -> new BrewingStandMenu(8, inventory, new SimpleContainer(5), new SimpleContainerData(4));
            case "enchant" -> new EnchantmentMenu(9, inventory, access);
            case "anvil" -> new AnvilMenu(10, inventory, access);
            case "grindstone" -> new GrindstoneMenu(11, inventory, access);
            case "smithing" -> new SmithingMenu(12, inventory, access);
            case "stonecutter" -> new StonecutterMenu(13, inventory, access);
            default -> throw new IllegalArgumentException("menu " + name);
        };
    }

    static ItemStack stack(JsonElement e) {
        return e == null || e.isJsonNull() ? ItemStack.EMPTY : VanillaEnchantOracle.build(e.getAsJsonObject());
    }

    static String dump(AbstractContainerMenu menu) {
        List<String> parts = new ArrayList<>();
        for (int i = 0; i < menu.slots.size(); i++) {
            parts.add(VanillaEnchantOracle.canon(menu.getSlot(i).getItem()));
        }
        return String.join(" / ", parts);
    }

    /** The item entities the click dropped (`Player.drop` → `Level.addFreshEntity`), then cleared. */
    static String drops(VanillaBlockUpdateOracle.World level) {
        List<String> parts = new ArrayList<>();
        for (ItemStack stack : DROPS) {
            parts.add(VanillaEnchantOracle.canon(stack));
        }
        DROPS.clear();
        return parts.isEmpty() ? "-" : String.join(" / ", parts);
    }

    static ContainerSynchronizer synchronizer() {
        return new ContainerSynchronizer() {
            @Override
            public void sendInitialData(AbstractContainerMenu container, List<ItemStack> slotItems, ItemStack carried, int[] dataSlots) {
                SINK.add("init s" + container.incrementStateId());
                for (int i = 0; i < dataSlots.length; i++) {
                    SINK.add("data " + i + " " + dataSlots[i]);
                }
            }

            @Override
            public void sendSlotChange(AbstractContainerMenu container, int slotIndex, ItemStack itemStack) {
                SINK.add("slot " + slotIndex + " s" + container.incrementStateId() + " " + VanillaEnchantOracle.canon(itemStack));
            }

            @Override
            public void sendCarriedChange(AbstractContainerMenu container, ItemStack itemStack) {
                SINK.add("carried " + VanillaEnchantOracle.canon(itemStack));
            }

            @Override
            public void sendDataChange(AbstractContainerMenu container, int id, int value) {
                SINK.add("data " + id + " " + value);
            }

            @Override
            public RemoteSlot createSlot() {
                return new RemoteSlot.Synchronized(HASHER);
            }
        };
    }

    static VanillaBlockUpdateOracle.World world() throws Exception {
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        VanillaBlockUpdateOracle.set(Level.class, level, "random", level.rng);
        level.cells = new HashMap<>();
        level.log = new StringBuilder();
        level.blockEvents = new LinkedHashSet<>();
        level.entities = new ArrayList<>();
        level.server = VanillaBlockUpdateOracle.make(VanillaBlockUpdateOracle.Server.class);
        // The default rules (crafting's `LIMITED_CRAFTING` read, `RecipeCraftingHolder.setRecipeUsed`) and the datapack
        // registries the enchanting table reads (`level.registryAccess()`, `VanillaEnchantOracle` uses the same).
        level.rules = new net.minecraft.world.level.gamerules.GameRules(FeatureFlags.DEFAULT_FLAGS);
        level.registries = ParityData.access;
        return level;
    }

    static void run(JsonObject c, List<String> out) throws Exception {
        boolean creative = c.get("creative").getAsBoolean();
        CREATIVE = creative;
        Player player = VanillaBlockUpdateOracle.make(FakePlayer.class);
        net.minecraft.world.entity.player.Abilities abilities = new net.minecraft.world.entity.player.Abilities();
        abilities.instabuild = creative;
        VanillaBlockUpdateOracle.set(Player.class, player, "abilities", abilities);
        VanillaBlockUpdateOracle.set(Player.class, player, "enchantmentSeed", 0);
        VanillaBlockUpdateOracle.set(net.minecraft.world.entity.LivingEntity.class, player, "activeEffects", new HashMap<>());
        Inventory inventory = new Inventory(player, new EntityEquipment());
        VanillaBlockUpdateOracle.World level = world();
        VanillaBlockUpdateOracle.set(Player.class, player, "inventory", inventory);
        VanillaBlockUpdateOracle.set(Entity.class, player, "level", level);
        // `make` allocates without the constructor, so the type is unset; `LivingEntity.isEquippableInSlot` reads `typeHolder()`.
        VanillaBlockUpdateOracle.set(Entity.class, player, "type", net.minecraft.world.entity.EntityTypes.PLAYER);
        VanillaBlockUpdateOracle.set(Entity.class, player, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaBlockUpdateOracle.set(Entity.class, player, "random", RandomSource.create(5L));
        VanillaBlockUpdateOracle.set(ServerPlayer.class, player, "connection", VanillaBlockUpdateOracle.make(FakeConnection.class));

        AbstractContainerMenu menu = menu(c.get("menu").getAsString(), inventory, player, level);
        for (JsonElement e : c.getAsJsonArray("contents")) {
            JsonArray pair = e.getAsJsonArray();
            menu.getSlot(pair.get(0).getAsInt()).set(stack(pair.get(1)));
        }
        menu.setCarried(stack(c.get("carried")));
        // Set-up side effects (crafting result packets) are not part of the case: every case opens at state 0.
        SINK.clear();
        VanillaBlockUpdateOracle.set(AbstractContainerMenu.class, menu, "stateId", 0);
        menu.setSynchronizer(synchronizer());
        out.add(String.join(";", SINK));
        SINK.clear();

        for (JsonElement e : c.getAsJsonArray("clicks")) {
            JsonArray k = e.getAsJsonArray();
            menu.suppressRemoteUpdates();
            menu.clicked(k.get(0).getAsInt(), k.get(1).getAsInt(), ContainerInput.values()[k.get(2).getAsInt()], player);
            menu.resumeRemoteUpdates();
            menu.broadcastChanges();
            out.add(dump(menu) + " | carried " + VanillaEnchantOracle.canon(menu.getCarried()) + " | drops " + drops(level)
                + " | sends " + String.join(";", SINK));
            SINK.clear();
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        ParityData.init();
        Path resources = Path.of(args[0]);
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaEnchantOracle.unsafe = VanillaBlockUpdateOracle.unsafe;
        VanillaEnchantOracle.allocate = VanillaBlockUpdateOracle.allocate;
        RecipeManager recipes = new RecipeManager(ParityData.lookup);
        recipes.finalizeRecipeLoading(FeatureFlags.DEFAULT_FLAGS);
        VanillaBlockUpdateOracle.Server.recipes = recipes;
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2])));
             var input = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) input::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                List<String> produced = new ArrayList<>();
                try {
                    run(c, produced);
                } catch (Throwable e) {
                    Throwable root = e;
                    while (root.getCause() != null) {
                        root = root.getCause();
                    }
                    StackTraceElement[] frames = root.getStackTrace();
                    produced.add("oracle error " + root.getClass().getSimpleName() + (frames.length > 0 ? " at " + frames[0] + " / " + (frames.length > 1 ? frames[1] : "") : ""));
                }
                for (String text : produced) {
                    out.println(text);
                }
            }
        }
    }
}
