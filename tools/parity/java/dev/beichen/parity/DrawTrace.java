// Shared per-stream draw trace for the parity oracles, extracted from
// `VanillaBlockUpdateOracle.TraceRandom` so every oracle that drives a
// vanilla `RandomSource` can trace it the same way. The Rust probe
// writes the same shapes via `mc_random::draw_trace` (crates/random).
package dev.beichen.parity;

import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;
import net.minecraft.util.RandomSource;

/**
 * `PARITY_RNG_TRACE=<file>` traces every public draw of a wrapped
 * random source, one line per draw, plus a {@code case N} marker
 * before each harness case (which resets the per-stream counters).
 *
 * <p>Default v2 line (single-token fields):
 * {@code draw case=<i> tick=<i> dim=<s> sub=<s> subj=<s> stream=<s> idx=<u> kind=<k> val=<s> at=<s>}.
 * {@code idx} is monotonic per {@code (case, dim, sub, subj, stream)};
 * the context fields are set by the oracle per case
 * ({@link #setContext}/{@link #setTick}) and an empty {@link #stream}
 * falls back to the wrapped source's kind ({@code legacy},
 * {@code single-threaded}, {@code xoroshiro}). With
 * {@code PARITY_RNG_TRACE_V1=1} the legacy v1 line
 * ({@code <kind> <value> <frames…>}) is written instead, as before.
 * Unset, {@link #wrap} returns the source untouched and nothing is
 * written. {@code nextGaussian} is one {@code gauss} record
 * (the inner source's own draws bypass this wrapper, exactly as the
 * Rust side suppresses them); {@code fork}, {@code forkPositional}
 * and {@code setSeed} stay untraced on both sides.
 */
final class DrawTrace {
    private static final PrintWriter TRACE = open();
    private static final boolean V1 = System.getenv("PARITY_RNG_TRACE_V1") != null;

    static long tick = -1;
    static String dim = "-";
    static String sub = "-";
    static String subj = "-";
    /** Empty means "use the wrapped source's kind". */
    static String stream = "";
    static long caseIndex = -1;
    private static final Map<String, Long> COUNTERS = new HashMap<>();

    private static PrintWriter open() {
        String path = System.getenv("PARITY_RNG_TRACE");
        if (path == null) return null;
        try {
            return new PrintWriter(Files.newBufferedWriter(Path.of(path)), true);
        } catch (java.io.IOException e) {
            throw new java.io.UncheckedIOException(e);
        }
    }

    static boolean enabled() {
        return TRACE != null;
    }

    static void caseMark(int index) {
        caseIndex = index;
        if (TRACE != null) {
            COUNTERS.clear();
            TRACE.println("case " + index);
        }
    }

    /** Set the whole per-case context attached to every record. */
    static void setContext(long tick, String dim, String sub, String subj, String stream) {
        DrawTrace.tick = tick;
        DrawTrace.dim = dim == null || dim.isEmpty() ? "-" : dim;
        DrawTrace.sub = sub == null || sub.isEmpty() ? "-" : sub;
        DrawTrace.subj = subj == null || subj.isEmpty() ? "-" : subj;
        DrawTrace.stream = stream == null ? "" : stream;
    }

    static void setTick(long tick) {
        DrawTrace.tick = tick;
    }

    static void clearContext() {
        setContext(-1, "-", "-", "-", "");
    }

    static RandomSource wrap(RandomSource source) {
        return TRACE == null ? source : new TraceRandom(source);
    }

    static String sanitize(String value) {
        if (value == null || value.isEmpty()) return "-";
        return value.replaceAll("\\s", "_").replace('|', '_').replace('=', '_');
    }

    /** The first two vanilla frames that took the draw, `+`-joined. */
    private static String frames() {
        StringBuilder frames = new StringBuilder();
        int shown = 0;
        for (StackTraceElement e : new Throwable().getStackTrace()) {
            if (shown == 2) break;
            if (!e.getClassName().startsWith("net.minecraft.")) continue;
            if (frames.length() > 0) frames.append('+');
            frames.append(e.getClassName().substring("net.minecraft.".length()))
                .append('.').append(e.getMethodName()).append(':').append(e.getLineNumber());
            shown++;
        }
        return frames.length() == 0 ? "-" : frames.toString();
    }

    private static String sourceKind(RandomSource source) {
        String name = source.getClass().getSimpleName();
        if (name.contains("SingleThreaded")) return "single-threaded";
        if (name.contains("Xoroshiro")) return "xoroshiro";
        if (name.contains("Legacy")) return "legacy";
        if (name.contains("Trace")) return "legacy";
        return name.isEmpty() ? "legacy" : name;
    }

    static void log(String sourceKind, String kind, String value) {
        if (TRACE == null) return;
        String resolved = stream.isEmpty() ? sourceKind : stream;
        String key = caseIndex + "|" + sanitize(dim) + "|" + sanitize(sub) + "|"
            + sanitize(subj) + "|" + sanitize(resolved);
        long idx = COUNTERS.getOrDefault(key, 0L);
        COUNTERS.put(key, idx + 1);
        if (V1) {
            TRACE.println(kind + ' ' + value + ' ' + frames());
        } else {
            TRACE.println("draw case=" + caseIndex + " tick=" + tick
                + " dim=" + sanitize(dim) + " sub=" + sanitize(sub)
                + " subj=" + sanitize(subj) + " stream=" + sanitize(resolved)
                + " idx=" + idx + " kind=" + sanitize(kind)
                + " val=" + sanitize(value) + " at=" + sanitize(frames()));
        }
    }

    /** The tracing wrapper: one record per public draw of the wrapped source. */
    static final class TraceRandom implements RandomSource {
        private final RandomSource source;
        private final String kind;

        private TraceRandom(RandomSource source) {
            this.source = source;
            this.kind = sourceKind(source);
        }

        private void record(String kind, String value) {
            DrawTrace.log(this.kind, kind, value);
        }

        @Override public RandomSource fork() { return source.fork(); }
        @Override public net.minecraft.world.level.levelgen.PositionalRandomFactory forkPositional() { return source.forkPositional(); }
        @Override public void setSeed(long seed) { source.setSeed(seed); }
        @Override public int nextInt() { int v = source.nextInt(); record("int", Integer.toString(v)); return v; }
        @Override public int nextInt(int bound) { int v = source.nextInt(bound); record("intb", bound + ":" + v); return v; }
        @Override public long nextLong() { long v = source.nextLong(); record("long", Long.toString(v)); return v; }
        @Override public boolean nextBoolean() { boolean v = source.nextBoolean(); record("bool", Boolean.toString(v)); return v; }
        @Override public float nextFloat() { float v = source.nextFloat(); record("float", Integer.toString(Float.floatToRawIntBits(v))); return v; }
        @Override public double nextDouble() { double v = source.nextDouble(); record("double", Long.toString(Double.doubleToRawLongBits(v))); return v; }
        @Override public double nextGaussian() { double v = source.nextGaussian(); record("gauss", Long.toString(Double.doubleToRawLongBits(v))); return v; }
    }
}
