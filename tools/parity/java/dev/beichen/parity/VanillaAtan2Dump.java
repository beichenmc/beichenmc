package dev.beichen.parity;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.List;
import java.util.Random;
import net.minecraft.util.Mth;

// Fixture generator for crates/rules/tests/data/mth_atan2_vanilla.txt: prints the 257-entry ASIN_TAB and COS_TAB that
// vanilla's static initialiser builds (Mth) and the result of vanilla Mth.atan2 (Mth) for a fixed
// input set: axes, zeros, signed zeros, NaN, infinities, huge and tiny magnitudes, every octant border of the table
// and seeded random pairs. Doubles are printed as raw IEEE-754 bits in hex so the Rust side compares bit for bit.
//
// Line formats:
//   T <index> <asin bits> <cos bits>
//   A <x bits> <y bits> <Mth.atan2(y, x) bits>
public final class VanillaAtan2Dump {
   private VanillaAtan2Dump() {
   }

   public static void main(String[] args) throws Exception {
      Field asinField = Mth.class.getDeclaredField("ASIN_TAB");
      Field cosField = Mth.class.getDeclaredField("COS_TAB");
      asinField.setAccessible(true);
      cosField.setAccessible(true);
      double[] asin = (double[]) asinField.get(null);
      double[] cos = (double[]) cosField.get(null);
      StringBuilder out = new StringBuilder();
      for (int i = 0; i < asin.length; i++) {
         out.append(String.format("T %d %016x %016x%n", i, Double.doubleToRawLongBits(asin[i]), Double.doubleToRawLongBits(cos[i])));
      }
      for (double[] p : inputs()) {
         double x = p[0];
         double y = p[1];
         out.append(String.format("A %016x %016x %016x%n",
            Double.doubleToRawLongBits(x), Double.doubleToRawLongBits(y), Double.doubleToRawLongBits(Mth.atan2(y, x))));
      }
      System.out.print(out);
   }

   private static List<double[]> inputs() {
      List<double[]> in = new ArrayList<>();
      double[] special = {
         0.0, -0.0, 1.0, -1.0, 0.5, -0.5, 2.0, -2.0, 1e-300, -1e-300, Double.MIN_VALUE, 1e300, -1e300,
         Double.MAX_VALUE, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY, Double.NaN, Math.PI, 3.0, 1e-10
      };
      for (double y : special) {
         for (double x : special) {
            in.add(new double[] {x, y});
         }
      }
      for (int k = 0; k <= 256; k++) {
         in.add(new double[] {1.0, k / 256.0});
         in.add(new double[] {k / 256.0, 1.0});
         in.add(new double[] {-1.0, k / 256.0});
         in.add(new double[] {1.0, -k / 256.0});
      }
      Random random = new Random(42);
      for (int i = 0; i < 400; i++) {
         double x = random.nextGaussian() * Math.pow(10, random.nextInt(12) - 6);
         double y = random.nextGaussian() * Math.pow(10, random.nextInt(12) - 6);
         in.add(new double[] {x, y});
      }
      return in;
   }
}
