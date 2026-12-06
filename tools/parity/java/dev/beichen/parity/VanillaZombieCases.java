// BeichenMC parity oracle for the zombie reinforcement roll and the zombie leader roll (26.3 `Zombie.hurtServer`,
// `Zombie.finalizeSpawn` and `Zombie.handleAttributes`). Called by `VanillaSpawnerOracle` for the `reinforce` and `leader`
// modes, on the level that `VanillaSpawnerOracle.setup` builds (the headless overworld of VanillaBlockUpdateOracle, one
// headless player).
//
// Both zombies' `Entity.random` is a `PortRandom`: a Java copy of the port's `mc_random::GameRng` (SplitMix64, with the
// same `nextInt`, `nextFloat` and `nextDouble`), so the draws of the oracle and of the server agree. The reinforcement
// is created inside `Zombie.hurtServer`, so its own stream is the vanilla default and its stochastic attributes are not
// printed; its position, target and the `-0.05` callee charge are. The leader family creates its zombie in the oracle
// and seeds it, so every attribute it prints is compared.
//
// `reinforce` case fields: `seed` (level stream), `caller_seed` (the caller's stream), `chance` (the caller's base
// `spawn_reinforcements`), `caller` (`x`, `y`, `z` as doubles), `solid` (platform stone at the world's stone-floor
// level), and the `player` in `players` (targeted by the caller). `leader` fields: `seed`, `caller_seed`, `caller`.
package dev.beichen.parity;

import com.google.gson.*;
import java.lang.reflect.Field;
import java.util.*;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntitySpawnReason;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.attributes.AttributeInstance;
import net.minecraft.world.entity.ai.attributes.AttributeModifier;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.level.block.Blocks;

final class VanillaZombieCases {
    private VanillaZombieCases() {}

    /** The port's `GameRng`: SplitMix64 state, `next_int` by a 128-bit multiply with rejection (`game.rs:95-113`). */
    static final class PortRandom implements RandomSource {
        long state;

        PortRandom(long seed) {
            state = seed;
        }

        static long mix64(long z) {
            z = (z ^ (z >>> 30)) * 0xBF58476D1CE4E5B9L;
            z = (z ^ (z >>> 27)) * 0x94D049BB133111EBL;
            return z ^ (z >>> 31);
        }

        long nextU64() {
            state += 0x9E3779B97F4A7C15L;
            return mix64(state);
        }

        @Override public void setSeed(long seed) { state = seed; }

        @Override public RandomSource fork() { return new PortRandom(nextU64()); }

        @Override public net.minecraft.world.level.levelgen.PositionalRandomFactory forkPositional() {
            throw new UnsupportedOperationException("not used by the zombie oracle");
        }

        @Override public int nextInt() { return (int) (nextU64() >>> 32); }

        @Override public int nextInt(int bound) {
            if (bound <= 0) return 0;
            long x = nextU64();
            long low = x * bound;
            long high = Math.unsignedMultiplyHigh(x, bound);
            if (Long.compareUnsigned(low, bound) < 0) {
                long threshold = Long.remainderUnsigned(-(long) bound, bound);
                while (Long.compareUnsigned(low, threshold) < 0) {
                    x = nextU64();
                    low = x * bound;
                    high = Math.unsignedMultiplyHigh(x, bound);
                }
            }
            return (int) high;
        }

        @Override public long nextLong() { return nextU64(); }

        @Override public boolean nextBoolean() { return (nextU64() & 1) != 0; }

        @Override public float nextFloat() { return (float) (nextU64() >>> 40) * (1.0F / (1 << 24)); }

        @Override public double nextDouble() { return (double) (nextU64() >>> 11) * (1.0 / (1L << 53)); }

        @Override public double nextGaussian() { throw new UnsupportedOperationException("not used by the zombie oracle"); }
    }

    static final java.lang.reflect.Field RANDOM;

    static {
        try {
            RANDOM = Entity.class.getDeclaredField("random");
            RANDOM.setAccessible(true);
        } catch (NoSuchFieldException e) {
            throw new AssertionError(e);
        }
    }

    static String run(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        String mode = c.get("mode").getAsString();
        return mode.equals("reinforce") ? reinforce(world, c) : leader(world, c);
    }

    static String bits(double v) { return String.format("%016x", Double.doubleToRawLongBits(v)); }

    static String bitsF(float v) { return String.format("%08x", Float.floatToRawIntBits(v)); }

    static String opName(AttributeModifier.Operation op) {
        StringBuilder camel = new StringBuilder();
        for (String part : op.name().split("_")) {
            camel.append(part.charAt(0)).append(part.substring(1).toLowerCase(Locale.ROOT));
        }
        return camel.toString();
    }

    /** `AttributeInstance` modifiers sorted by id: `mod <id> <amount bits> <op>`. */
    static void mods(StringBuilder out, String label, AttributeInstance inst) {
        List<AttributeModifier> list = new ArrayList<>(inst.getModifiers());
        list.sort(Comparator.comparing(m -> m.id().toString()));
        for (AttributeModifier m : list) {
            out.append(label).append(" mod ").append(m.id()).append(' ').append(bits(m.amount())).append(' ')
                .append(opName(m.operation())).append('\n');
        }
    }

    /** Whether `p` lies in one of the case's `[x1, z1, x2, z2]` rectangles (inclusive). */
    static boolean inRects(JsonArray rects, BlockPos p) {
        for (JsonElement e : rects) {
            JsonArray r = e.getAsJsonArray();
            if (p.getX() >= r.get(0).getAsInt() && p.getZ() >= r.get(1).getAsInt()
                && p.getX() <= r.get(2).getAsInt() && p.getZ() <= r.get(3).getAsInt()) {
                return true;
            }
        }
        return false;
    }

    static String reinforce(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        // The sky is open above the stone floor. Stone: y 162..200 in the box, and the `rects` platforms at y 201 (the
        // probe fills the same rectangles with stone).
        JsonArray rects = c.getAsJsonArray("rects");
        world.skyAt = p -> p.getY() >= 201 ? 15 : 0;
        world.stoneAt = p -> (p.getY() >= 162 && p.getY() <= 200 && Math.abs(p.getX()) <= 47 && Math.abs(p.getZ()) <= 47)
            || (p.getY() == 201 && inRects(rects, p));
        ServerPlayer player = world.playerList.get(0);
        // The target is a second zombie far above the spots, not the fake player: a `Player` target reads state that a
        // fake player never initialised (`Mob.canAttack`). The player is still the one `hasNearbyAlivePlayer` counts.
        Zombie target = net.minecraft.world.entity.EntityTypes.ZOMBIE.create(world, EntitySpawnReason.NATURAL);
        target.setPos(0.5, 300.0, 0.5);
        JsonArray at = c.getAsJsonArray("caller");
        Zombie caller = net.minecraft.world.entity.EntityTypes.ZOMBIE.create(world, EntitySpawnReason.NATURAL);
        caller.setPos(at.get(0).getAsDouble(), at.get(1).getAsDouble(), at.get(2).getAsDouble());
        RANDOM.set(caller, new PortRandom(c.get("caller_seed").getAsLong()));
        caller.getAttribute(Attributes.SPAWN_REINFORCEMENTS_CHANCE).setBaseValue(c.get("chance").getAsDouble());
        caller.setTarget(target);
        world.entities.clear();

        DamageSource source = VanillaCombatOracle.source("minecraft:generic");
        caller.hurtServer(world, source, 1.0F);

        StringBuilder out = new StringBuilder();
        RandomSource callerRandom = (RandomSource) RANDOM.get(caller);
        out.append("caller_rng ").append(callerRandom.nextInt(1000000007)).append('\n');
        out.append("level_rng ").append(world.rng.nextInt(1000000007)).append('\n');
        out.append("caller_target ").append(caller.getTarget() == target ? "target" : "none").append('\n');
        AttributeInstance chance = caller.getAttribute(Attributes.SPAWN_REINFORCEMENTS_CHANCE);
        out.append("caller_chance base ").append(bits(chance.getBaseValue())).append('\n');
        mods(out, "caller", chance);
        out.append("spawned ").append(world.entities.size()).append('\n');
        for (Entity e : world.entities) {
            BlockPos p = e.blockPosition();
            Mob callee = (Mob) e;
            AttributeModifier charge = callee.getAttribute(Attributes.SPAWN_REINFORCEMENTS_CHANCE)
                .getModifier(Identifier.parse("minecraft:reinforcement_callee_charge"));
            out.append("callee ").append(BuiltInRegistries.ENTITY_TYPE.getKey(e.getType())).append(' ')
                .append(p.getX()).append(' ').append(p.getY()).append(' ').append(p.getZ()).append(' ')
                .append(bits(e.getX())).append(' ').append(bits(e.getY())).append(' ').append(bits(e.getZ())).append(' ')
                .append("target ").append(callee.getTarget() == target ? "target" : "none").append(' ')
                .append("charge ").append(charge == null ? "none" : bits(charge.amount())).append('\n');
        }
        return out.toString().stripTrailing();
    }

    static String leader(VanillaBlockUpdateOracle.World world, JsonObject c) throws Exception {
        JsonArray at = c.getAsJsonArray("caller");
        Zombie z = net.minecraft.world.entity.EntityTypes.ZOMBIE.create(world, EntitySpawnReason.NATURAL);
        z.setPos(at.get(0).getAsDouble(), at.get(1).getAsDouble(), at.get(2).getAsDouble());
        RANDOM.set(z, new PortRandom(c.get("caller_seed").getAsLong()));
        z.finalizeSpawn(world, world.getCurrentDifficultyAt(z.blockPosition()), EntitySpawnReason.NATURAL, null);

        StringBuilder out = new StringBuilder();
        RandomSource zombieRandom = (RandomSource) RANDOM.get(z);
        out.append("zombie_rng ").append(zombieRandom.nextInt(1000000007)).append('\n');
        out.append("level_rng ").append(world.rng.nextInt(1000000007)).append('\n');
        AttributeInstance[] attrs = {z.getAttribute(Attributes.SPAWN_REINFORCEMENTS_CHANCE),
            z.getAttribute(Attributes.KNOCKBACK_RESISTANCE), z.getAttribute(Attributes.FOLLOW_RANGE),
            z.getAttribute(Attributes.MAX_HEALTH)};
        String[] names = {"reinforce", "knockback", "follow", "max_health"};
        for (int i = 0; i < names.length; i++) {
            AttributeInstance inst = attrs[i];
            out.append(names[i]).append(" base ").append(bits(inst.getBaseValue())).append('\n');
            mods(out, names[i], inst);
        }
        out.append("health ").append(bitsF(z.getHealth())).append('\n');
        out.append("break_doors ").append(z.canBreakDoors() ? 1 : 0).append('\n');
        return out.toString().stripTrailing();
    }
}
