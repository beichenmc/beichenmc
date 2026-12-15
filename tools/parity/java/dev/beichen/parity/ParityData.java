// derived from horizon-rust/horizon mods/horizon/src/test/java/dev/horizonlab/parity/ParityData.java at ce5086e, MIT
// adapted for BeichenMC: package dev.beichen.parity, plus the block/fluid tag binder and
// the facts export the harnesses here need (folded in from Horizon's VanillaHeightmapOracle.bindTags,
// VanillaLevelShapeOracle.bindFluidTags and VanillaHeightmapOracle.facts, same commit).
package dev.beichen.parity;

import com.google.gson.*;
import com.mojang.serialization.JsonOps;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.util.*;
import net.minecraft.SharedConstants;
import net.minecraft.core.*;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.nbt.*;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.resources.RegistryOps;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.ReloadableServerRegistries;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.tags.TagFile;
import net.minecraft.tags.TagKey;
import net.minecraft.tags.TagLoader;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.material.Fluid;

/**
 * Shared set-up for the interaction/inventory parity oracles: the vanilla data
 * pack loaded into registries (as the server does), an NBT registry ops, a
 * stand-in ServerLevel that only answers registryAccess, and canonical text
 * for item stacks and NBT so both sides print comparable lines.
 */
public final class ParityData {
    public static HolderLookup.Provider lookup;
    public static RegistryAccess access;
    public static RegistryOps<Tag> ops;
    public static ServerLevel level;
    /** The loot tables of the vanilla data pack. */
    public static ReloadableServerRegistries.Holder loot;

    public static void init() throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var repo = ServerPacksSource.createVanillaTrustedRepository();
        repo.reload();
        repo.setSelected(List.of("vanilla"));
        var resources = new MultiPackResourceManager(PackType.SERVER_DATA, repo.openAllSelected());
        var layers = RegistryLayer.createRegistryAccess();
        var staticTags = TagLoader.loadTagsForExistingRegistries(resources, layers.getLayer(RegistryLayer.STATIC));
        var context = TagLoader.buildUpdatedLookups(layers.getAccessForLoading(RegistryLayer.WORLD), staticTags);
        RegistryAccess.Frozen world = RegistryDataLoader.load(resources, context, RegistryDataLoader.WORLD_REGISTRIES, Runnable::run).join();
        var worldLayers = layers.replaceFrom(RegistryLayer.WORLD, world);
        // World-layer tags (`#minecraft:regular_goat_horns`, enchantment and damage-type tags) load once the world
        // registries exist, as `MinecraftServer` does with its postponed tags (MinecraftServer).
        var worldTags = TagLoader.loadTagsForExistingRegistries(resources, worldLayers.getLayer(RegistryLayer.WORLD));
        var allTags = new ArrayList<>(staticTags);
        allTags.addAll(worldTags);
        var loaded = ReloadableServerRegistries.reload(worldLayers, allTags, resources, Runnable::run).join();
        loot = new ReloadableServerRegistries.Holder(loaded.lookupWithUpdatedTags());
        lookup = loaded.lookupWithUpdatedTags();
        var components = BuiltInRegistries.DATA_COMPONENT_INITIALIZERS.build(lookup);
        allTags.forEach(Registry.PendingTags::apply);
        components.forEach(net.minecraft.core.component.DataComponentInitializers.PendingComponents::apply);
        access = loaded.layers().compositeAccess();
        ops = RegistryOps.create(NbtOps.INSTANCE, lookup);
        var unsafeField = Class.forName("sun.misc.Unsafe").getDeclaredField("theUnsafe");
        unsafeField.setAccessible(true);
        Object unsafe = unsafeField.get(null);
        level = (ServerLevel) unsafe.getClass().getMethod("allocateInstance", Class.class).invoke(unsafe, ServerLevel.class);
        Field registryAccess = Level.class.getDeclaredField("registryAccess");
        registryAccess.setAccessible(true);
        long offset = (long) unsafe.getClass().getMethod("objectFieldOffset", Field.class).invoke(unsafe, registryAccess);
        unsafe.getClass().getMethod("putObject", Object.class, long.class, Object.class).invoke(unsafe, level, offset, access);
    }

    /** "-" is the empty stack; otherwise ItemStack.CODEC over SNBT. */
    public static ItemStack stack(String snbt) throws Exception {
        if (snbt.equals("-")) return ItemStack.EMPTY;
        Tag tag = TagParser.parseCompoundFully(snbt);
        return ItemStack.CODEC.parse(ops, tag).getOrThrow();
    }

    public static String canon(ItemStack stack) {
        if (stack == null || stack.isEmpty()) return "-";
        Tag tag = ItemStack.CODEC.encodeStart(ops, stack).getOrThrow();
        return canon(tag);
    }

    /** Sorted-key, type-annotated text of an NBT tag. */
    public static String canon(Tag tag) {
        StringBuilder out = new StringBuilder();
        canon(tag, out);
        return out.toString();
    }

    private static void canon(Tag tag, StringBuilder out) {
        switch (tag) {
            case ByteTag t -> out.append(t.value()).append('b');
            case ShortTag t -> out.append(t.value()).append('s');
            case IntTag t -> out.append(t.value());
            case LongTag t -> out.append(t.value()).append('L');
            case FloatTag t -> out.append(t.value()).append('f');
            case DoubleTag t -> out.append(t.value()).append('d');
            case StringTag t -> out.append('"').append(t.value().replace("\\", "\\\\").replace("\"", "\\\"")).append('"');
            case ByteArrayTag t -> {
                out.append("[B;");
                byte[] a = t.getAsByteArray();
                for (int i = 0; i < a.length; i++) out.append(i > 0 ? "," : "").append(a[i]);
                out.append(']');
            }
            case IntArrayTag t -> {
                out.append("[I;");
                int[] a = t.getAsIntArray();
                for (int i = 0; i < a.length; i++) out.append(i > 0 ? "," : "").append(a[i]);
                out.append(']');
            }
            case LongArrayTag t -> {
                out.append("[L;");
                long[] a = t.getAsLongArray();
                for (int i = 0; i < a.length; i++) out.append(i > 0 ? "," : "").append(a[i]);
                out.append(']');
            }
            case ListTag t -> {
                out.append('[');
                for (int i = 0; i < t.size(); i++) {
                    if (i > 0) out.append(',');
                    canon(t.get(i), out);
                }
                out.append(']');
            }
            case CompoundTag t -> {
                out.append('{');
                boolean first = true;
                for (String key : new TreeSet<>(t.keySet())) {
                    if (!first) out.append(',');
                    first = false;
                    out.append(key).append(':');
                    canon(t.get(key), out);
                }
                out.append('}');
            }
            default -> throw new IllegalStateException(tag.toString());
        }
    }

    /**
     * `VanillaHeightmapOracle.bindTags` (Horizon, ce5086e): install the vanilla
     * block tags a harness ships as `block-tags.json` — one entry per tag id,
     * its JSON text as a string.
     */
    public static void bindBlockTags(JsonObject resources) {
        var registry = BuiltInRegistries.BLOCK;
        var loader = new TagLoader<Holder<Block>>((id, required) -> registry.get(id).map(value -> (Holder<Block>) value), "tags/block");
        var definitions = new HashMap<Identifier, List<TagLoader.EntryWithSource>>();
        for (var item : resources.entrySet()) {
            var file = TagFile.CODEC.parse(JsonOps.INSTANCE, JsonParser.parseString(item.getValue().getAsString())).getOrThrow();
            var entries = new ArrayList<TagLoader.EntryWithSource>();
            for (var entry : file.entries()) entries.add(new TagLoader.EntryWithSource(entry, "vanilla"));
            definitions.put(Identifier.parse(item.getKey()), entries);
        }
        var tags = new HashMap<TagKey<Block>, List<Holder<Block>>>();
        loader.build(definitions).forEach((id, values) -> tags.put(TagKey.create(Registries.BLOCK, id), List.copyOf(values)));
        if (tags.size() != resources.size()) throw new AssertionError("incomplete block tags");
        registry.prepareTagReload(new TagLoader.LoadResult<>(Registries.BLOCK, tags)).apply();
    }

    /**
     * `VanillaLevelShapeOracle.bindFluidTags` (Horizon, ce5086e): install the
     * vanilla fluid tags a harness ships as `data/minecraft/tags/fluid/*.json`.
     */
    public static void bindFluidTags(Path dir) throws Exception {
        var registry = BuiltInRegistries.FLUID;
        var loader = new TagLoader<Holder<Fluid>>((id, required) -> registry.get(id).map(value -> (Holder<Fluid>) value), "tags/fluid");
        var definitions = new HashMap<Identifier, List<TagLoader.EntryWithSource>>();
        try (var files = Files.list(dir)) {
            for (var file : (Iterable<Path>) files::iterator) {
                var name = file.getFileName().toString().replace(".json", "");
                var parsed = TagFile.CODEC.parse(JsonOps.INSTANCE, JsonParser.parseString(Files.readString(file))).getOrThrow();
                var entries = new ArrayList<TagLoader.EntryWithSource>();
                for (var entry : parsed.entries()) entries.add(new TagLoader.EntryWithSource(entry, "vanilla"));
                definitions.put(Identifier.parse("minecraft:" + name), entries);
            }
        }
        var tags = new HashMap<TagKey<Fluid>, List<Holder<Fluid>>>();
        loader.build(definitions).forEach((id, values) -> tags.put(TagKey.create(Registries.FLUID, id), List.copyOf(values)));
        registry.prepareTagReload(new TagLoader.LoadResult<>(Registries.FLUID, tags)).apply();
    }

    /**
     * `VanillaHeightmapOracle.facts` (Horizon, ce5086e): every block state of
     * the running registry as `[block, isAir, hasFluid, description, fullCodec]`,
     * plus each block's default state id. Index = `Block.getId` (the probe reads
     * the same file to canonicalise its own states through this release's ids).
     */
    public static JsonObject facts() {
        var result = new JsonObject();
        var states = new JsonArray();
        var defaults = new JsonObject();
        for (var state : Block.BLOCK_STATE_REGISTRY) {
            var entry = new JsonArray();
            entry.add(BuiltInRegistries.BLOCK.getKey(state.getBlock()).toString());
            entry.add(state.isAir());
            entry.add(!state.getFluidState().isEmpty());
            entry.add(state.toString());
            entry.add(BlockState.FULL_CODEC.encodeStart(JsonOps.INSTANCE, state).getOrThrow());
            states.add(entry);
        }
        for (var id : new TreeSet<>(BuiltInRegistries.BLOCK.keySet())) {
            defaults.addProperty(id.toString(), Block.getId(BuiltInRegistries.BLOCK.getValue(id).defaultBlockState()));
        }
        result.add("states", states);
        result.add("defaults", defaults);
        return result;
    }

    /** `export <facts.json>`: write {@link #facts()} (the harness fixture cache). */
    public static void export(String path) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var facts = facts();
        // Ask the running registry for the placement predicate, including
        // waterlogged variants. Numeric spread odds are not needed by setup.
        var fire = net.minecraft.world.level.block.Blocks.FIRE;
        var canBurn = fire.getClass().getDeclaredMethod("canBurn", BlockState.class);
        canBurn.setAccessible(true);
        var fuel = new JsonArray();
        for (var state : Block.BLOCK_STATE_REGISTRY) {
            if ((boolean) canBurn.invoke(fire, state)) fuel.add(Block.getId(state));
        }
        facts.add("fuel", fuel);
        // Block ids whose same-named item is a `BlockItem` (the placement
        // harness cycles these as its item names; every other block name —
        // `air`, fluids, portals — has no such item and cannot be placed).
        var blockItems = new JsonArray();
        for (var id : new TreeSet<>(BuiltInRegistries.BLOCK.keySet())) {
            if (BuiltInRegistries.ITEM.getValue(id) instanceof net.minecraft.world.item.BlockItem) {
                blockItems.add(id.toString());
            }
        }
        facts.add("block_items", blockItems);
        Files.writeString(Path.of(path), facts.toString(), StandardCharsets.UTF_8);
        System.out.println("facts " + facts.getAsJsonArray("states").size() + " states, "
            + facts.getAsJsonObject("defaults").size() + " blocks");
    }
}
