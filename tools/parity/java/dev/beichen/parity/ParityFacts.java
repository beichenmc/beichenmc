// derived from horizon-rust/horizon mods/horizon/src/test/java/dev/horizonlab/parity/VanillaHeightmapOracle.java at ce5086e, MIT
// adapted for BeichenMC: the facts export split out of Horizon's heightmap oracle
// (`VanillaHeightmapOracle.facts` + its `export` arm) into its own entry point, so the
// harness kit can write the block-state fixture without compiling a whole oracle.
package dev.beichen.parity;

import java.nio.file.Files;
import java.nio.file.Path;

/** `ParityFacts export <facts.json>`: write the block-state fixture cache. */
public final class ParityFacts {
    public static void main(String[] args) throws Exception {
        if (args.length != 2 || !args[0].equals("export")) {
            System.err.println("usage: ParityFacts export <facts.json>");
            System.exit(2);
        }
        ParityData.export(args[1]);
        if (!Files.isRegularFile(Path.of(args[1]))) throw new AssertionError("no facts written");
    }
}
