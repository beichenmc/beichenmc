// BeichenMC block placement oracle: runs vanilla's own `BlockItem.useOn` (`BlockItem.place`
// → `BlockPlaceContext` → `getPlacementState` → `canPlace` → `placeBlock` → `setPlacedBy`)
// against the headless level of `VanillaBlockUpdateOracle`, for one clicked face, one hit
// point, one player (yaw, pitch, sneak, creative, position) and one stack.
//
// Output per case: the result (`R OK|FAIL`), the stack count left after the use (`I n`),
// then the same cell-change, scheduled-tick, side-effect and RNG lines as the block update
// oracle, so `parity-probe place` diffs byte for byte.
package dev.beichen.parity;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.HumanoidArm;
import net.minecraft.world.item.component.ResolvableProfile;
import net.minecraft.world.level.GameType;

import com.google.gson.*;
import java.io.PrintWriter;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.InteractionResult;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.context.UseOnContext;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.level.levelgen.LegacyRandomSource;
import net.minecraft.world.level.Level;

public final class VanillaPlaceOracle {
    /** The placing player: no connection, allocated without a constructor; position, look and sneak are set by hand. */
    static final class Placer extends Player {
        static boolean sneaking;
        static boolean creative;
        static boolean gamemaster;

        /** The placer's permission set: gamemaster only when the case grants it. */
        @Override public net.minecraft.server.permissions.PermissionSet permissions() {
            return gamemaster
                ? net.minecraft.server.permissions.LevelBasedPermissionSet.GAMEMASTER
                : net.minecraft.server.permissions.LevelBasedPermissionSet.forLevel(net.minecraft.server.permissions.PermissionLevel.byId(0));
        }

        private Placer() {
            super(null, null);
        }

        @Override
        public GameType gameMode() {
            return creative ? GameType.CREATIVE : GameType.SURVIVAL;
        }

        @Override
        public ResolvableProfile getProfile() {
            return null;
        }

        @Override
        public HumanoidArm getMainArm() {
            return HumanoidArm.RIGHT;
        }


        /** The stack in the main hand: the stack being placed, as `LivingEntity.getItemBySlot` reads it. */
        static ItemStack held = ItemStack.EMPTY;

        @Override
        public ItemStack getItemBySlot(EquipmentSlot slot) {
            return slot == EquipmentSlot.MAINHAND ? held : ItemStack.EMPTY;
        }
        @Override
        public boolean isShiftKeyDown() {
            return sneaking;
        }

        @Override
        public boolean hasInfiniteMaterials() {
            return creative;
        }
    }

    /** `UseOnContext` with the stack given, as the server builds it for a placement. */
    static final class Use extends UseOnContext {
        Use(Level level, Player player, InteractionHand hand, ItemStack stack, BlockHitResult hit) {
            super(level, player, hand, stack, hit);
        }
    }

    static Placer placer(VanillaBlockUpdateOracle.World w, JsonObject f) throws Exception {
        JsonArray at = f.getAsJsonArray("player");
        Placer p = VanillaBlockUpdateOracle.make(Placer.class);
        Placer.sneaking = f.get("sneak").getAsBoolean();
        Placer.creative = f.get("creative").getAsBoolean();
        Placer.gamemaster = f.has("op") && f.get("op").getAsBoolean();
        double x = at.get(0).getAsDouble(), y = at.get(1).getAsDouble(), z = at.get(2).getAsDouble();
        // Player.getDimensions: 0.6 x 1.8, or 1.5 tall while sneaking (`Player`).
        double h = Placer.sneaking ? 1.5 : 1.8;
        VanillaBlockUpdateOracle.set(Entity.class, p, "position", new Vec3(x, y, z));
        VanillaBlockUpdateOracle.set(Entity.class, p, "bb", new AABB(x - 0.3, y, z - 0.3, x + 0.3, y + h, z + 0.3));
        VanillaBlockUpdateOracle.set(Entity.class, p, "yRot", f.get("yaw").getAsFloat());
        VanillaBlockUpdateOracle.set(Entity.class, p, "xRot", f.get("pitch").getAsFloat());
        // `Direction.orderedByNearest(entity)` reads the view yaw, which a living entity takes from its head (`LivingEntity.getViewYRot`,
        // `LivingEntity`). A player whose head faces where its body does has both at the look yaw.
        VanillaBlockUpdateOracle.set(net.minecraft.world.entity.LivingEntity.class, p, "yHeadRot", f.get("yaw").getAsFloat());
        // `EntityGetter.isUnobstructed` only counts entities whose `blocksBuilding` field is set (`EntityGetter`); the
        // `LivingEntity` constructor sets it (`LivingEntity`), which the allocated placer skips.
        VanillaBlockUpdateOracle.set(Entity.class, p, "blocksBuilding", true);
        // The allocated placer has no abilities; `Player.canUseGameMasterBlocks`
        // (read on the placement path) NPEs without one, as every other
        // oracle's allocated player sets. `mayBuild` keeps its constructor
        // default; `instabuild` mirrors the creative flag.
        net.minecraft.world.entity.player.Abilities abilities = new net.minecraft.world.entity.player.Abilities();
        abilities.instabuild = Placer.creative;
        VanillaBlockUpdateOracle.set(Player.class, p, "abilities", abilities);
        return p;
    }

    static void run(JsonObject f, StringBuilder result) throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(f);
        Map<BlockPos, BlockState> before = new HashMap<>(w.cells);
        // The placer stands in the world, so its box obstructs placements (`Level.isUnobstructed`).
        Placer p = placer(w, f);
        w.entities = new ArrayList<>(List.of(p));
        BlockPos clicked = VanillaBlockUpdateOracle.readPos(f.getAsJsonArray("hit"));
        Direction face = Direction.from3DDataValue(f.get("face").getAsInt());
        JsonArray c = f.getAsJsonArray("cursor");
        Vec3 location = new Vec3(clicked.getX() + c.get(0).getAsDouble(), clicked.getY() + c.get(1).getAsDouble(), clicked.getZ() + c.get(2).getAsDouble());
        Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse(f.get("item").getAsString()));
        // Only block items place blocks; the generator names a few that are not (`redstone_wire`), which the driver skips.
        if (!(item instanceof net.minecraft.world.item.BlockItem)) {
            throw new IllegalArgumentException("not a block item " + f.get("item").getAsString());
        }
        ItemStack stack = new ItemStack(item, f.get("count").getAsInt());
        Placer.held = stack;
        Use use = new Use(w, p, InteractionHand.MAIN_HAND, stack, new BlockHitResult(location, face, clicked, f.get("inside").getAsBoolean()));
        InteractionResult r = item.useOn(use);
        result.append("R ").append(r.consumesAction() ? "OK" : "FAIL").append('\n');
        result.append("I ").append(stack.getCount()).append('\n');
        for (String s : VanillaBlockUpdateOracle.summary(w, before)) result.append(s).append('\n');
        VanillaBlockUpdateOracle.pending(w, result);
        result.append(w.log);
        for (String s : w.blockEvents) result.append(s).append('\n');
        result.append("rng ").append(w.rng.nextLong()).append('\n');
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        Path resources = Path.of(args[0]);
        ParityData.init();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                var f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    run(f, result);
                } catch (Throwable e) {
                    Throwable cause = e;
                    while (cause.getCause() != null) cause = cause.getCause();
                    StackTraceElement[] st = cause.getStackTrace();
                    result.append("error ").append(cause.getClass().getSimpleName()).append(' ').append(st.length > 0 ? st[0].toString() : "").append('\n');
                }
                out.print(result);
            }
        }
    }
}
