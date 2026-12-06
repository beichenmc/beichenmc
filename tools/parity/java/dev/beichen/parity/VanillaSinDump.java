package dev.beichen.parity;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import net.minecraft.util.Mth;

// Fixture generator for the sine table in crates/rules/src/mth.rs: vanilla's `Mth.SIN` (Mth, filled with
// `(float) Math.sin(i / 10430.378350470453)`) and the results of `Mth.sin(double)` / `Mth.cos(double)` (Mth)
// for a fixed input set. Floats and doubles are printed as raw IEEE-754 bits in hex.
//
// Usage: VanillaSinDump [full-table-path]
//   With a path, writes all 65536 entries there, one `S <index> <float bits>` line each (scratch use, not committed).
// Always prints to stdout:
//   D <fnv-1a 64 over the 65536 float bit patterns, little-endian bytes in index order>
//   P <index> <float bits>                  for the entries listed in SAMPLE_INDICES
//   C <x bits> <Mth.sin(x) bits> <Mth.cos(x) bits>
public final class VanillaSinDump {
   private static final int[] SAMPLE_INDICES = {0, 1, 2, 3, 100, 1024, 4095, 4096, 8191, 8192, 16383, 16384, 32767, 32768, 49151, 49152, 65535};

   private VanillaSinDump() {
   }

   public static void main(String[] args) throws Exception {
      Field sinField = Mth.class.getDeclaredField("SIN");
      sinField.setAccessible(true);
      float[] sin = (float[]) sinField.get(null);
      if (sin.length != 65536) {
         throw new IllegalStateException("SIN length " + sin.length);
      }
      if (args.length > 0) {
         StringBuilder full = new StringBuilder();
         for (int i = 0; i < sin.length; i++) {
            full.append(String.format("S %d %08x%n", i, Float.floatToRawIntBits(sin[i])));
         }
         java.nio.file.Files.writeString(java.nio.file.Path.of(args[0]), full.toString());
      }
      StringBuilder out = new StringBuilder();
      long hash = 0xcbf29ce484222325L;
      for (float f : sin) {
         int bits = Float.floatToRawIntBits(f);
         for (int b = 0; b < 4; b++) {
            hash ^= (bits >>> (8 * b)) & 0xff;
            hash *= 0x100000001b3L;
         }
      }
      out.append(String.format("D %016x%n", hash));
      for (int i : SAMPLE_INDICES) {
         out.append(String.format("P %d %08x%n", i, Float.floatToRawIntBits(sin[i])));
      }
      for (double x : inputs()) {
         out.append(String.format("C %016x %08x %08x%n", Double.doubleToRawLongBits(x),
            Float.floatToRawIntBits(Mth.sin(x)), Float.floatToRawIntBits(Mth.cos(x))));
      }
      System.out.print(out);
   }

   private static List<Double> inputs() {
      List<Double> in = new ArrayList<>();
      double[] special = {
         0.0, -0.0, 1.0, -1.0, Math.PI, -Math.PI, Math.PI / 2, -Math.PI / 2, 2 * Math.PI, 1e-300, -1e-300,
         1e9, -1e9, 1e18, -1e18, Double.MAX_VALUE, -Double.MAX_VALUE, Double.POSITIVE_INFINITY,
         Double.NEGATIVE_INFINITY, Double.NaN, 0.5, -0.5, 0.017453292, 57.295776
      };
      for (double x : special) {
         in.add(x);
      }
      Random random = new Random(42);
      for (int i = 0; i < 2000; i++) {
         in.add((random.nextDouble() * 2 - 1) * Math.pow(10, random.nextInt(9) - 3));
      }
      for (int i = 0; i < 500; i++) {
         in.add(random.nextDouble() * Math.PI * 2 - Math.PI);
      }
      return in;
   }
}
