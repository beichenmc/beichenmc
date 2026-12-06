// Vanilla 26.3 `LevelLightEngine` over a small headless chunk grid — the
// oracle side of the light differential harness
// (tools/parity/test_light_parity.py + `parity-probe light`).
//
// A case is a dimension range plus a terrain recipe and an op sequence:
// chunk loads (section fills), `init` (ChunkStatusTasks.initializeLight +
// light collapsed for a synchronous driver), `set` edits (LevelChunk's
// light hooks), `unload` (updateChunkStatus), `run`, `check`, `dump`.
// After every op the oracle prints the light-update packets the affected
// chunks would broadcast (per-layer masks + a fingerprint of each layer's
// 2048 wire bytes, or the full hex with `light_verbose`), a rolling
// getLightValue fingerprint of the touched columns, and full per-section
// layer dumps for the case's `dump` sections.
//
// Everything the light engine can observe is real vanilla code:
// LevelChunkSection palettes, ChunkSkyLightSources, the three engines and
// LayerLightSectionStorage bookkeeping. Only the chunk grid and the
// synchronous task collapsing are harness-side.
package dev.beichen.parity;

import com.google.gson.*;
import java.io.PrintWriter;
import java.nio.file.*;
import java.util.*;
import net.minecraft.core.*;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.world.level.BlockGetter;
import net.minecraft.world.level.ChunkPos;
import net.minecraft.world.level.LightLayer;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.chunk.*;
import net.minecraft.world.level.chunk.status.ChunkStatus;
import net.minecraft.world.level.lighting.*;
import net.minecraft.world.level.material.Fluid;
import net.minecraft.world.level.material.FluidState;
import net.minecraft.world.level.material.Fluids;
import net.minecraft.world.ticks.*;

public final class VanillaLightOracle {
    static boolean VERBOSE = System.getenv("LIGHT_PARITY_VERBOSE") != null;

    // ---- the headless level surface ----------------------------------------

    /** `LevelHeightAccessor` + `BlockGetter` + `LightChunkGetter` over the grid. */
    static final class Grid implements BlockGetter, LightChunkGetter {
        final int minY;
        final int height;
        final Map<Long, ProbeChunk> chunks = new HashMap<>();
        /** `onLightUpdate` filter accumulation per chunk (`ChunkHolder`'s
            skyChangedLightSectionFilter/blockChangedLightSectionFilter). */
        final Map<Long, BitSet[]> filters = new HashMap<>();
        LevelLightEngine engine;
        boolean sky;

        Grid(int minY, int height, boolean sky) {
            this.minY = minY;
            this.height = height;
            this.sky = sky;
            this.engine = new LevelLightEngine(this, true, sky);
        }

        @Override public int getMinY() { return minY; }
        @Override public int getHeight() { return height; }
        ProbeChunk chunk(int x, int z) { return chunks.get(ChunkPos.pack(x, z)); }
        @Override public LightChunk getChunkForLighting(int x, int z) { return chunk(x, z); }
        @Override public BlockGetter getLevel() { return this; }

        @Override public BlockState getBlockState(BlockPos p) {
            ProbeChunk c = chunk(p.getX() >> 4, p.getZ() >> 4);
            return c == null ? Blocks.AIR.defaultBlockState() : c.getBlockState(p);
        }

        @Override public FluidState getFluidState(BlockPos p) {
            ProbeChunk c = chunk(p.getX() >> 4, p.getZ() >> 4);
            return c == null ? Fluids.EMPTY.defaultFluidState() : c.getFluidState(p);
        }

        @Override public BlockEntity getBlockEntity(BlockPos p) { return null; }

        /** `ServerChunkCache.onLightUpdate` → `ChunkHolder.sectionLightChanged`. */
        @Override public void onLightUpdate(LightLayer layer, SectionPos pos) {
            ProbeChunk c = chunk(pos.x(), pos.z());
            if (c == null || !c.litHooks) return;
            int min = engine.getMinLightSection();
            int max = engine.getMaxLightSection();
            int y = pos.y();
            if (y < min || y > max) return;
            BitSet[] f = filters.computeIfAbsent(pos.chunk().pack(), k -> new BitSet[]{new BitSet(), new BitSet()});
            f[layer == LightLayer.SKY ? 0 : 1].set(y - min);
        }
    }

    /** A `ChunkAccess` (real sections + `ChunkSkyLightSources`) with the
        trivial abstract surface stubbed. `litHooks` mirrors
        `isOrAfter(ChunkStatus.INITIALIZE_LIGHT)` — edits before `init`
        skip the light hooks exactly like a `ProtoChunk`
        (ProtoChunk). */
    static final class ProbeChunk extends ChunkAccess {
        boolean litHooks;

        ProbeChunk(ChunkPos pos, Grid grid, PalettedContainerFactory factory) {
            super(pos, UpgradeData.EMPTY, grid, factory, 0L, null, null);
        }

        @Override public BlockState getBlockState(BlockPos p) {
            int i = getSectionIndex(p.getY());
            if (i >= 0 && i < sections.length) {
                LevelChunkSection s = sections[i];
                if (!s.hasOnlyAir()) {
                    return s.getBlockState(p.getX() & 15, p.getY() & 15, p.getZ() & 15);
                }
            }
            return Blocks.AIR.defaultBlockState();
        }

        @Override public FluidState getFluidState(BlockPos p) {
            int i = getSectionIndex(p.getY());
            if (i >= 0 && i < sections.length) {
                LevelChunkSection s = sections[i];
                if (!s.hasOnlyAir()) {
                    return s.getFluidState(p.getX() & 15, p.getY() & 15, p.getZ() & 15);
                }
            }
            return Fluids.EMPTY.defaultFluidState();
        }

        @Override public BlockEntity getBlockEntity(BlockPos p) { return null; }

        /** `LevelChunk.setBlockState` minus heightmaps/neighbors (no-op outside range). */
        @Override public BlockState setBlockState(BlockPos p, BlockState state, int flags) {
            int i = getSectionIndex(p.getY());
            if (i < 0 || i >= sections.length) return null;
            LevelChunkSection section = sections[i];
            boolean wasEmpty = section.hasOnlyAir();
            if (wasEmpty && state.isAir()) return null;
            BlockState old = section.setBlockState(p.getX() & 15, p.getY() & 15, p.getZ() & 15, state);
            return old == state ? null : old;
        }

        @Override public ChunkStatus getPersistedStatus() { return ChunkStatus.FULL; }
        @Override public void setBlockEntity(BlockEntity e) {}
        @Override public void addEntity(net.minecraft.world.entity.Entity e) {}
        @Override public void removeBlockEntity(BlockPos p) {}
        @Override public CompoundTag getBlockEntityNbtForSaving(BlockPos p, net.minecraft.core.HolderLookup.Provider r) { return null; }
        @Override public TickContainerAccess<Block> getBlockTicks() { return new ProtoChunkTicks<>(); }
        @Override public TickContainerAccess<Fluid> getFluidTicks() { return new ProtoChunkTicks<>(); }
        @Override public ChunkAccess.PackedTicks getTicksForSerialization(long t) { return new PackedTicks(List.of(), List.of()); }
    }

    // ---- dumps --------------------------------------------------------------

    /** The wire form of a layer (`data.copy().getData()`): "-" absent, "e"
        empty, else the nibble-pair hex (or an FNV-1a-64 fingerprint unless
        `LIGHT_PARITY_VERBOSE` is set). */
    static String layerPrint(DataLayer layer) {
        if (layer == null) return "-";
        if (layer.isEmpty()) return "e";
        byte[] data = layer.copy().getData();
        if (VERBOSE) {
            StringBuilder h = new StringBuilder(4096);
            for (byte b : data) h.append(String.format("%02x", b));
            return h.toString();
        }
        long h = 0xcbf29ce484222325L;
        for (byte b : data) { h ^= b & 0xFF; h *= 0x100000001b3L; }
        return String.format("%016x", h);
    }

    static void hashCell(long[] h, int v) {
        h[0] ^= v & 0xFF; h[0] *= 0x100000001b3L;
    }

    /**
     * After `op`: the `light_update` packet each touched chunk broadcasts
     * (`ChunkHolder.broadcastChanges` with the accumulated filters), then
     * the per-cell `getLightValue` fingerprint over `cells` chunk columns,
     * then explicit `dump` sections' `getDataLayerData`.
     */
    static void dumpAfterOp(Grid g, JsonObject op, StringBuilder out) {
        List<Long> cps = new ArrayList<>(g.filters.keySet());
        Collections.sort(cps);
        for (long pack : cps) {
            ChunkPos cp = ChunkPos.unpack(pack);
            BitSet[] f = g.filters.get(pack);
            BitSet sky = f[0], block = f[1];
            if (sky.isEmpty() && block.isEmpty()) continue;
            int min = g.engine.getMinLightSection();
            int count = g.engine.getLightSectionCount();
            List<String> skyRows = new ArrayList<>();
            List<String> blockRows = new ArrayList<>();
            for (int i = 0; i < count; i++) {
                if (sky.get(i)) {
                    DataLayer d = g.engine.getLayerListener(LightLayer.SKY)
                        .getDataLayerData(SectionPos.of(cp, min + i));
                    skyRows.add(i + ":" + layerPrint(d));
                }
                if (block.get(i)) {
                    DataLayer d = g.engine.getLayerListener(LightLayer.BLOCK)
                        .getDataLayerData(SectionPos.of(cp, min + i));
                    blockRows.add(i + ":" + layerPrint(d));
                }
            }
            out.append("upd ").append(cp.x()).append(',').append(cp.z())
               .append(" s=").append(String.join(";", skyRows))
               .append(" b=").append(String.join(";", blockRows)).append('\n');
        }
        g.filters.clear();

        // `getLightValue` fingerprint over the op's query columns
        // (block then sky, all light sections of the column).
        if (op.has("cells")) {
            long[] h = {0xcbf29ce484222325L};
            for (var e : op.getAsJsonArray("cells")) {
                JsonArray a = e.getAsJsonArray();
                int cx = a.get(0).getAsInt(), cz = a.get(1).getAsInt();
                int minS = g.engine.getMinLightSection();
                int maxS = minS + g.engine.getLightSectionCount();
                for (int sy = minS; sy < maxS; sy++) {
                    int base = sy << 4;
                    for (int i = 0; i < 4096; i++) {
                        BlockPos p = new BlockPos((cx << 4) + (i & 15), base + ((i >> 8) & 15), (cz << 4) + ((i >> 4) & 15));
                        hashCell(h, g.engine.getLayerListener(LightLayer.BLOCK).getLightValue(p));
                        hashCell(h, g.engine.getLayerListener(LightLayer.SKY).getLightValue(p));
                    }
                }
            }
            out.append("cells ").append(String.format("%016x", h[0])).append('\n');
        }
        if (op.has("dump")) {
            for (var e : op.getAsJsonArray("dump")) {
                JsonArray a = e.getAsJsonArray();
                SectionPos sp = SectionPos.of(a.get(0).getAsInt(), a.get(1).getAsInt(), a.get(2).getAsInt());
                out.append("dump s ").append(sp.x()).append(',').append(sp.y()).append(',').append(sp.z())
                   .append(' ').append(layerPrint(g.engine.getLayerListener(LightLayer.SKY).getDataLayerData(sp))).append('\n');
                out.append("dump b ").append(sp.x()).append(',').append(sp.y()).append(',').append(sp.z())
                   .append(' ').append(layerPrint(g.engine.getLayerListener(LightLayer.BLOCK).getDataLayerData(sp))).append('\n');
            }
        }
    }

    // ---- ops ---------------------------------------------------------------

    /** Fill a chunk's sections from `[x0,y0,z0,x1,y1,z1,state]` boxes
        (generation-time writes — no light hooks, `ProtoChunk` before
        INITIALIZE_LIGHT). */
    static void applyChunk(Grid g, JsonObject op) {
        ChunkPos cp = new ChunkPos(op.get("x").getAsInt(), op.get("z").getAsInt());
        ProbeChunk c = new ProbeChunk(cp, g, FACTORY);
        g.chunks.put(cp.pack(), c);
        if (op.has("fill")) {
            for (var e : op.getAsJsonArray("fill")) {
                JsonArray f = e.getAsJsonArray();
                BlockState s = Block.stateById(f.get(6).getAsInt());
                for (int y = f.get(1).getAsInt(); y <= f.get(4).getAsInt(); y++) {
                    int i = c.getSectionIndex(y);
                    if (i < 0 || i >= c.getSections().length) continue;
                    for (int x = f.get(0).getAsInt(); x <= f.get(3).getAsInt(); x++) {
                        for (int z = f.get(2).getAsInt(); z <= f.get(5).getAsInt(); z++) {
                            c.getSections()[i].setBlockState(x, y & 15, z, s);
                        }
                    }
                }
            }
        }
    }

    /**
     * `ChunkStatusTasks.initializeLight` + `light` collapsed for a synchronous
     * run: `initializeLightSources`, optional `SerializableChunkData` light
     * queues (stored chunks), PRE `updateSectionStatus`s, runLightUpdates,
     * POST `setLightEnabled` + `retainData(false)`, `lightChunk`'s PRE
     * `propagateLightSources` (not lighted), runLightUpdates
     * (ThreadedLevelLightEngine, ChunkStatusTasks).
     */
    static void applyInit(Grid g, JsonObject op) {
        ChunkPos cp = new ChunkPos(op.get("x").getAsInt(), op.get("z").getAsInt());
        ProbeChunk c = g.chunk(cp.x(), cp.z());
        boolean lighted = op.has("lighted") && op.get("lighted").getAsBoolean();
        c.initializeLightSources();
        // `SerializableChunkData.read` light rows (stored chunks only,
        // SerializableChunkData).
        if (op.has("light")) {
            g.engine.retainData(cp, true);
            JsonObject rows = op.getAsJsonObject("light");
            for (String key : rows.keySet()) {
                int sy = Integer.parseInt(key);
                JsonArray pair = rows.getAsJsonArray(key);
                String sky = pair.get(0).getAsString(), block = pair.get(1).getAsString();
                if (!"-".equals(block)) {
                    g.engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(cp, sy), hexLayer(block));
                }
                if (g.sky && !"-".equals(sky)) {
                    g.engine.queueSectionData(LightLayer.SKY, SectionPos.of(cp, sy), hexLayer(sky));
                }
            }
        }
        // initializeLight PRE (ThreadedLevelLightEngine).
        for (int i = 0; i < c.getSectionsCount(); i++) {
            if (!c.getSection(i).hasOnlyAir()) {
                g.engine.updateSectionStatus(SectionPos.of(cp, c.getSectionYFromSectionIndex(i)), false);
            }
        }
        g.engine.runLightUpdates();
        // initializeLight POST (:158-162).
        g.engine.setLightEnabled(cp, lighted);
        g.engine.retainData(cp, false);
        // lightChunk PRE (:164-177).
        if (!lighted) {
            g.engine.propagateLightSources(cp);
        }
        g.engine.runLightUpdates();
        c.litHooks = true;
    }

    /** `LevelChunk.setBlockState`'s light half (LevelChunk). */
    static void applySet(Grid g, JsonObject op, StringBuilder out) {
        BlockPos p = new BlockPos(op.get("x").getAsInt(), op.get("y").getAsInt(), op.get("z").getAsInt());
        BlockState state = Block.stateById(op.get("state").getAsInt());
        ProbeChunk c = g.chunk(p.getX() >> 4, p.getZ() >> 4);
        if (c == null) { out.append("set-skip\n"); return; }
        int i = c.getSectionIndex(p.getY());
        if (i < 0 || i >= c.getSections().length) { out.append("set-skip\n"); return; }
        LevelChunkSection section = c.getSections()[i];
        boolean wasEmpty = section.hasOnlyAir();
        if (wasEmpty && state.isAir()) { out.append("set-skip\n"); return; }
        BlockState old = section.setBlockState(p.getX() & 15, p.getY() & 15, p.getZ() & 15, state);
        if (old == state) { out.append("set-skip\n"); return; }
        if (c.litHooks) {
            boolean isEmpty = section.hasOnlyAir();
            if (wasEmpty != isEmpty) {
                g.engine.updateSectionStatus(SectionPos.of(p), isEmpty);
            }
            if (LightEngine.hasDifferentLightProperties(old, state)) {
                c.getSkyLightSources().update(c, p.getX() & 15, p.getY(), p.getZ() & 15);
                g.engine.checkBlock(p);
            }
        }
    }

    /** `ThreadedLevelLightEngine.updateChunkStatus` (queued unload):
        un-retain, disable, null-queue every light section, mark content
        sections empty (ThreadedLevelLightEngine). */
    static void applyUnload(Grid g, JsonObject op) {
        ChunkPos cp = new ChunkPos(op.get("x").getAsInt(), op.get("z").getAsInt());
        g.engine.retainData(cp, false);
        g.engine.setLightEnabled(cp, false);
        for (int sy = g.engine.getMinLightSection(); sy < g.engine.getMaxLightSection(); sy++) {
            g.engine.queueSectionData(LightLayer.BLOCK, SectionPos.of(cp, sy), null);
            g.engine.queueSectionData(LightLayer.SKY, SectionPos.of(cp, sy), null);
        }
        for (int sy = g.getMinSectionY(); sy <= g.getMaxSectionY(); sy++) {
            g.engine.updateSectionStatus(SectionPos.of(cp, sy), true);
        }
        g.engine.runLightUpdates();
        g.chunks.remove(cp.pack());
        g.filters.remove(cp.pack());
    }

    // ---- case runner ---------------------------------------------------------

    static PalettedContainerFactory FACTORY;

    static DataLayer hexLayer(String hex) {
        byte[] data = new byte[2048];
        for (int i = 0; i < 2048; i++) {
            data[i] = (byte) Integer.parseInt(hex.substring(2 * i, 2 * i + 2), 16);
        }
        return new DataLayer(data);
    }

    static void run(JsonObject f, StringBuilder out) throws Exception {
        int minY = f.get("min_y").getAsInt();
        int height = f.get("height").getAsInt();
        boolean sky = f.get("sky").getAsBoolean();
        Grid g = new Grid(minY, height, sky);
        for (var e : f.getAsJsonArray("ops")) {
            JsonObject op = e.getAsJsonObject();
            switch (op.get("op").getAsString()) {
                case "chunk" -> applyChunk(g, op);
                case "init" -> applyInit(g, op);
                case "set" -> { applySet(g, op, out); g.engine.runLightUpdates(); }
                case "batch" -> {
                    for (var s : op.getAsJsonArray("sets")) applySet(g, s.getAsJsonObject(), out);
                    g.engine.runLightUpdates();
                }
                case "unload" -> applyUnload(g, op);
                case "run" -> g.engine.runLightUpdates();
                case "check" -> {
                    BlockPos p = new BlockPos(op.get("x").getAsInt(), op.get("y").getAsInt(), op.get("z").getAsInt());
                    g.engine.checkBlock(p);
                    g.engine.runLightUpdates();
                }
                case "dump" -> {}
                default -> throw new IllegalStateException(op.toString());
            }
            dumpAfterOp(g, op, out);
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        ParityData.init();
        FACTORY = PalettedContainerFactory.create(ParityData.access);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                if (line.isBlank()) continue;
                var f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    run(f, result);
                } catch (Throwable e) {
                    Throwable c = e;
                    while (c.getCause() != null) c = c.getCause();
                    StackTraceElement[] st = c.getStackTrace();
                    result.append("error ").append(c.getClass().getSimpleName()).append(' ')
                          .append(c.getMessage() == null ? "" : c.getMessage()).append(' ')
                          .append(st.length > 0 ? st[0].toString() : "").append('\n');
                }
                out.print(result);
            }
        }
    }
}
