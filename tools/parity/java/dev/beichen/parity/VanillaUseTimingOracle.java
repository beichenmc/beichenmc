// Item-use timing oracle for the use-timing differential harness (tools/parity/test_usetiming_parity.py): the 26.3
// use pipeline of a ServerPlayer on the headless ServerLevel of VanillaBlockUpdateOracle. The player is allocated
// without its constructor (its Entity constructor needs a level, as VanillaCombatOracle.melee does), so its synced
// data is replaced by the fields documented on Use. The collaborators that reach a connection, a statistics table,
// the advancement trigger map, the chunk tracker or the event log are stubs that record nothing: their output is not
// compared here (sounds, statistics, advancements, packets other than cooldowns).
//
// Ops (one case per line, `{"op": ..., ...}`):
// <ul>
// <li>{@code use}: {@code item}, {@code count}, {@code food} (food level before the use), {@code ticks}. Starts the
//     use through {@code ItemStack.use} (the path ServerPlayerGameMode.useItem takes), then runs
//     {@code updatingUsingItem} once per tick (the call aiStep makes, LivingEntity). Per tick: {@code using}
//     (isUsingItem), {@code remaining} (getUseItemRemainingTicks), {@code count} and {@code item} of the main-hand
//     stack, {@code food}, {@code sat} (saturation as IEEE bits) and {@code effects} (sorted {@code id:amplifier};
//     durations are not compared, they decay with the player tick).</li>
// <li>{@code cooldown}: {@code item}, {@code ticks}. {@code UseCooldown.apply(stack, player)} (UseCooldown),
//     then {@code ItemCooldowns.tick} for {@code ticks} ticks. Per tick: {@code percent} (getCooldownPercent at partial
//     0, IEEE bits) and the {@code ClientboundCooldownPacket}s sent since the previous line ({@code group duration}).</li>
// </ul>
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.world.InteractionHand;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.food.FoodData;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemCooldowns;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.ServerItemCooldowns;
import net.minecraft.world.item.component.UseCooldown;
import net.minecraft.world.level.GameType;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.BowItem;
import net.minecraft.world.item.CrossbowItem;

public final class VanillaUseTimingOracle {
    /** The cooldown packets the server sent, as {@code group duration}, since the previous line. */
    static final List<String> packets = new ArrayList<>();

    /**
     * A server player with its synced data replaced by fields. Entity's constructor defines the base data and the
     * subclasses define theirs in {@code defineSynchedData}; the allocated player runs neither, so the living-entity
     * flags, the silent flag and the absorption are held here with the semantics of the vanilla accessors they stand
     * for (LivingEntity.setLivingEntityFlag/isUsingItem/getUsedItemHand, Entity.isSilent, Player's absorption write).
     */
    static final class Use extends ServerPlayer {
        int livingFlags;
        float absorption;

        Use() {
            super(null, null, null, null);
        }

        @Override
        public boolean isAutoSpinAttack() {
            // The riptide flag (living flags bit 4) is never set in these cases; the entity data is not allocated here.
            return false;
        }

        @Override
        public boolean isUsingItem() {
            return (livingFlags & 1) > 0;
        }

        @Override
        public InteractionHand getUsedItemHand() {
            return (livingFlags & 2) > 0 ? InteractionHand.OFF_HAND : InteractionHand.MAIN_HAND;
        }

        @Override
        protected void setLivingEntityFlag(final int flag, final boolean value) {
            livingFlags = value ? livingFlags | flag : livingFlags & ~flag;
        }

        @Override
        public boolean isSilent() {
            // Sounds are not observed here (the equip sound reads the flag).
            return true;
        }

        @Override
        public float getAbsorptionAmount() {
            return absorption;
        }

        @Override
        protected void internalSetAbsorptionAmount(final float absorptionAmount) {
            absorption = absorptionAmount;
        }

        @Override
        protected void onEffectAdded(final MobEffectInstance effect, final Entity source) {
        }

        @Override
        protected void onEffectUpdated(final MobEffectInstance effect, final boolean doRefreshAttributes, final Entity source) {
        }
    }

    /** A chunk source with no tracking players: equipment packets have nobody to reach on the headless level. */
    static final class NoTracking extends net.minecraft.server.level.ServerChunkCache {
        // Never run: the stub is allocated without its constructor (VanillaEnchantOracle.make).
        NoTracking() {
            super(null, null, null, null, null, null, 0, 0, false, null);
        }

        @Override
        public void sendToTrackingPlayers(final Entity entity,
            final net.minecraft.network.protocol.Packet<? super net.minecraft.network.protocol.game.ClientGamePacketListener> packet) {
        }
    }

    /** A statistics counter that records nothing: awardStat writes to it, and statistics are not compared. */
    static final class NoStats extends net.minecraft.stats.ServerStatsCounter {
        // Never run: allocated without its constructor (VanillaEnchantOracle.make).
        NoStats() {
            super(null, null);
        }

        @Override
        public void increment(final net.minecraft.world.entity.player.Player player, final net.minecraft.stats.Stat<?> stat,
            final int amount) {
        }
    }

    /** A connection whose sends go nowhere: completion and equipment packets have no client on the headless player. */
    static final class Sink extends net.minecraft.server.network.ServerGamePacketListenerImpl {
        // Never run: the sink is allocated without its constructor (VanillaEnchantOracle.make).
        Sink() {
            super(null, null, null, null);
        }

        @Override
        public void send(final net.minecraft.network.protocol.Packet<?> packet) {
        }

        @Override
        public void send(final net.minecraft.network.protocol.Packet<?> packet,
            final io.netty.channel.ChannelFutureListener listener) {
        }
    }

    /** `ServerItemCooldowns` (ItemCooldowns/Ended) without the connection send. */
    static final class Recorder extends ServerItemCooldowns {
        Recorder(ServerPlayer player) {
            super(player);
        }

        @Override
        protected void onCooldownStarted(final Identifier cooldownGroup, final int duration) {
            packets.add(cooldownGroup + " " + duration);
        }

        @Override
        protected void onCooldownEnded(final Identifier cooldownGroup) {
            packets.add(cooldownGroup + " 0");
        }
    }

    static String hex(float value) {
        return String.format("%08x", Float.floatToRawIntBits(value));
    }

    static Item item(String name) {
        return BuiltInRegistries.ITEM.getValue(Identifier.parse("minecraft:" + name));
    }

    static ItemStack stack(String name, int count) {
        return new ItemStack(item(name), count);
    }

    static String itemName(ItemStack stack) {
        return stack.isEmpty() ? "none" : BuiltInRegistries.ITEM.getKey(stack.getItem()).toString();
    }

    static String effects(Use p) {
        List<String> out = new ArrayList<>();
        for (MobEffectInstance e : p.getActiveEffects()) {
            out.add(e.getEffect().getRegisteredName() + ":" + e.getAmplifier());
        }
        Collections.sort(out);
        return String.join(",", out);
    }

    /** A player on {@code level} with an empty inventory, survival mode, default food and abilities, and stubs. */
    static Use player(VanillaBlockUpdateOracle.World level) throws Exception {
        Use p = VanillaEnchantOracle.make(Use.class);
        VanillaCombatOracle.setAny(p, "type", EntityTypes.PLAYER);
        VanillaCombatOracle.setAny(p, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaCombatOracle.setAny(p, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(p, "level", level);
        VanillaCombatOracle.setAny(p, "id", 1);
        VanillaCombatOracle.setAny(p, "useItem", ItemStack.EMPTY);
        VanillaCombatOracle.setAny(p, "activeEffects", new HashMap<net.minecraft.core.Holder<net.minecraft.world.effect.MobEffect>,
            MobEffectInstance>());
        VanillaCombatOracle.setAny(p, "attributes", new net.minecraft.world.entity.ai.attributes.AttributeMap(
            net.minecraft.world.entity.player.Player.createAttributes().build()));
        EntityEquipment equipment = new EntityEquipment();
        VanillaCombatOracle.setAny(p, "equipment", equipment);
        VanillaCombatOracle.setAny(p, "inventory", new Inventory(p, equipment));
        VanillaCombatOracle.setAny(p, "foodData", new FoodData());
        VanillaCombatOracle.setAny(p, "abilities", new Abilities());
        VanillaCombatOracle.setAny(p, "cooldowns", new Recorder(p));
        var gameMode = VanillaEnchantOracle.make(net.minecraft.server.level.ServerPlayerGameMode.class);
        VanillaCombatOracle.setAny(gameMode, "gameModeForPlayer", GameType.SURVIVAL);
        VanillaCombatOracle.setAny(p, "gameMode", gameMode);
        var advancements = VanillaEnchantOracle.make(net.minecraft.server.PlayerAdvancements.class);
        VanillaCombatOracle.setAny(advancements, "activeTriggers", new HashMap<Object, Object>());
        VanillaCombatOracle.setAny(p, "advancements", advancements);
        VanillaCombatOracle.setAny(p, "connection", VanillaEnchantOracle.make(Sink.class));
        VanillaCombatOracle.setAny(p, "stats", VanillaEnchantOracle.make(NoStats.class));
        return p;
    }

    static String drainPackets() {
        String joined = String.join(";", packets);
        packets.clear();
        return joined;
    }

    /** Arrows for a bow or crossbow case, in hotbar slot 8 (the probe puts them in the same slot). */
    static void ammo(Use p, String item) {
        if (item.equals("bow") || item.equals("crossbow")) {
            p.getInventory().setItem(8, stack("arrow", 64));
        }
    }

    /**
     * LivingEntity.releaseUsingItem (LivingEntity) for a use in progress. A bow's releaseUsing
     * (BowItem) decides the shot and its crit; the arrow itself is not spawned (the headless level cannot host
     * it), so only the decision is printed. Returns "" when no use is active (useItem is empty, nothing is released).
     */
    static String release(Use p) {
        if (!p.isUsingItem()) {
            return "";
        }
        ItemStack stack = p.getMainHandItem();
        boolean fired = false;
        boolean crit = false;
        if (stack.getItem() instanceof BowItem bow) {
            int held = bow.getUseDuration(stack, p) - p.getUseItemRemainingTicks();
            float pow = BowItem.getPowerForTime(held);
            fired = !p.getProjectile(stack).isEmpty() && !(pow < 0.1);
            crit = fired && pow == 1.0F;
        }
        p.stopUsingItem();
        return " fired=" + (fired ? 1 : 0) + " crit=" + (crit ? 1 : 0);
    }

    /** The hand or selection change of an interrupt, applied before the tick's update (see {@link #use}). */
    static void interrupt(Use p, String kind) {
        switch (kind) {
            case "slot_same", "slot_other" -> {
                // ServerGamePacketListenerImpl.handleSetCarriedItem (:1553-1558): a main-hand use stops when the selection moves.
                if (p.getInventory().getSelectedSlot() != 1 && p.getUsedItemHand() == InteractionHand.MAIN_HAND) {
                    p.stopUsingItem();
                }
                p.getInventory().setSelectedSlot(1);
            }
            case "swap" -> {
                // ServerGamePacketListenerImpl.handleSwapItemWithOffhand (:1361-1367): swap the hands, then stopUsingItem.
                ItemStack swap = p.getItemInHand(InteractionHand.OFF_HAND);
                p.setItemInHand(InteractionHand.OFF_HAND, p.getItemInHand(InteractionHand.MAIN_HAND));
                p.setItemInHand(InteractionHand.MAIN_HAND, swap);
                p.stopUsingItem();
            }
            // An inventory edit of the held stack: no packet, the tick's updatingUsingItem sees the new item.
            case "replace" -> p.setItemInHand(InteractionHand.MAIN_HAND, stack("stone", 1));
            default -> throw new IllegalArgumentException("interrupt " + kind);
        }
    }

    static String use(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Use p = player(level);
        String item = c.get("item").getAsString();
        p.setItemInHand(InteractionHand.MAIN_HAND, stack(item, c.get("count").getAsInt()));
        p.getFoodData().setFoodLevel(c.get("food").getAsInt());
        ammo(p, item);
        p.getInventory().setItem(1, stack(c.get("slot_item").getAsString(), 1));
        int ticks = c.get("ticks").getAsInt();
        int release = c.get("release").getAsInt();
        int interruptTick = c.get("interrupt_tick").getAsInt();
        String interruptKind = c.get("interrupt").getAsString();
        Method update = LivingEntity.class.getDeclaredMethod("updatingUsingItem");
        update.setAccessible(true);
        // ServerPlayerGameMode.useItem calls ItemStack.use (Item.use starts the use, and a bow without arrows never does).
        p.getMainHandItem().use(level, p, InteractionHand.MAIN_HAND);
        StringBuilder out = new StringBuilder();
        for (int t = 1; t <= ticks; t++) {
            // The probe applies the release and the interrupt in the tick's own frame, before the tick's update.
            String released = t == release ? release(p) : "";
            if (t == interruptTick && !interruptKind.isEmpty()) {
                interrupt(p, interruptKind);
            }
            update.invoke(p);
            ItemStack held = p.getMainHandItem();
            out.append("tick ").append(t)
                .append(" using=").append(p.isUsingItem() ? 1 : 0)
                .append(" remaining=").append(p.getUseItemRemainingTicks())
                .append(" count=").append(held.getCount())
                .append(" item=").append(itemName(held))
                .append(" food=").append(p.getFoodData().getFoodLevel())
                .append(" sat=").append(hex(p.getFoodData().getSaturationLevel()))
                .append(" effects=").append(effects(p))
                .append(" charged=").append(CrossbowItem.isCharged(held) ? 1 : 0)
                .append(released);
            if (t < ticks) {
                out.append('\n');
            }
        }
        return out.toString();
    }

    /**
     * A raised shield hit by an axe. The hit calls Player.blockUsingItem (Player): the attacker's active
     * weapon's disable_blocking_for_seconds (LivingEntity.getSecondsToDisableBlocking, LivingEntity) goes to
     * BlocksAttacks.disable (BlocksAttacks): a cooldown on the shield, then stopUsingItem. The hit's tick then
     * runs Player.tick, which decrements the cooldown once after the packets; the probe's line 0 is the state after that tick.
     */
    static String disable(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Use victim = player(level);
        Use attacker = player(level);
        ItemStack shield = stack("shield", 1);
        victim.setItemInHand(InteractionHand.MAIN_HAND, shield);
        attacker.setItemInHand(InteractionHand.MAIN_HAND, stack(c.get("axe").getAsString(), 1));
        Method update = LivingEntity.class.getDeclaredMethod("updatingUsingItem");
        update.setAccessible(true);
        victim.getMainHandItem().use(level, victim, InteractionHand.MAIN_HAND);
        for (int t = 0; t < c.get("raise").getAsInt(); t++) {
            update.invoke(victim);
        }
        packets.clear();
        Method block = Player.class.getDeclaredMethod("blockUsingItem", ServerLevel.class, LivingEntity.class,
            DamageSource.class, float.class, boolean.class);
        block.setAccessible(true);
        block.invoke(victim, level, attacker, null, 1.0F, true);
        victim.getCooldowns().tick();
        int ticks = c.get("ticks").getAsInt();
        StringBuilder out = new StringBuilder();
        for (int t = 0; t <= ticks; t++) {
            if (t > 0) {
                victim.getCooldowns().tick();
            }
            float percent = victim.getCooldowns().getCooldownPercent(shield, 0.0F);
            out.append("tick ").append(t).append(" using=").append(victim.isUsingItem() ? 1 : 0)
                .append(" percent=").append(hex(percent)).append(" packets=").append(drainPackets());
            if (t < ticks) {
                out.append('\n');
            }
        }
        return out.toString();
    }

    static String cooldown(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Use p = player(level);
        ItemStack stack = stack(c.get("item").getAsString(), 1);
        p.setItemInHand(InteractionHand.MAIN_HAND, stack);
        UseCooldown useCooldown = stack.get(DataComponents.USE_COOLDOWN);
        if (useCooldown == null) {
            return "value none";
        }
        packets.clear();
        // LivingEntity.applyAfterUseComponentSideEffects: UseCooldown.apply (UseCooldown).
        useCooldown.apply(stack, p);
        int ticks = c.get("ticks").getAsInt();
        StringBuilder out = new StringBuilder();
        for (int t = 0; t <= ticks; t++) {
            float percent = p.getCooldowns().getCooldownPercent(stack, 0.0F);
            out.append("tick ").append(t).append(" percent=").append(hex(percent)).append(" packets=");
            // The add happens between ticks; the server flushes it with the next tick's outbound frames, so the
            // first line reports no packets and every later line drains what the tick before it sent.
            if (t > 0) {
                out.append(drainPackets());
            }
            if (t < ticks) {
                p.getCooldowns().tick();
                out.append('\n');
            }
        }
        return out.toString();
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "use":
                return use(level, c);
            case "cooldown":
                return cooldown(level, c);
            case "disable":
                return disable(level, c);
            default:
                throw new IllegalArgumentException("op " + c.get("op"));
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        ParityData.init();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        VanillaEnchantOracle.set(Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        VanillaCombatOracle.setAny(level, "chunkSource", VanillaEnchantOracle.make(NoTracking.class));
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    VanillaCombatOracle.setAny(level, "log", new StringBuilder());
                    out.println(run(level, c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
                packets.clear();
            }
        }
    }
}
