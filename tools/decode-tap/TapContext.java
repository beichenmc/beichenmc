// GameProtocols.Context for the decode tap (the server binds its serverbound PLAY protocol with itself
// as the context; ServerGamePacketListenerImpl).
//
// The interface grew a second method in 26.3 — hasInfiniteMaterials() (creative) plus
// canUseCommandBlocks() (gamemaster blocks) — and a lambda no longer satisfies it, so the tap needs a
// real class. Declaring both methods without @Override keeps this one file compiling against 26.2 (one
// method) and 26.3+ (two): an extra method is legal on an implementing class either way.
//
// Only two serverbound packet codecs branch on the context:
//   - set_creative_mode_slot, decoded only when hasInfiniteMaterials();
//   - command_suggestion, decoded with a 32500-char limit when canUseCommandBlocks(), else 256
//     (GameProtocols). The tap cannot see the player's
//     permission level, so canUseCommandBlocks() stays true: a longer limit only ever admits a packet
//     the real server would also admit for an op, and it never rejects a packet the server accepted.
import net.minecraft.network.protocol.game.GameProtocols;

final class TapContext implements GameProtocols.Context {
   boolean creative;
   boolean commandBlocks = true;

   public boolean hasInfiniteMaterials() {
      return this.creative;
   }

   public boolean canUseCommandBlocks() {
      return this.commandBlocks;
   }
}
