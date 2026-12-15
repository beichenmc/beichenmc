// Fall damage, landing and bounce for the fall differential harness (tools/parity/test_fall_parity.py): vanilla's own
// LivingEntity and Entity fall code, run on the headless ServerLevel of VanillaBlockUpdateOracle with the same victim
// setup as VanillaCombatOracle. Each case records the calls the landing block makes on its entity: the Recorder
// overrides causeFallDamage and playSound and logs them, so the output is what `Block.fallOn` asks of the entity, not
// our reading of it. The armour and magic steps of a fall are VanillaCombatOracle's `hurt` op, run unchanged.
//
// Ops:
// <ul>
// <li>{@code hurt}: {@code fall}, {@code modifier} (the damage modifier), {@code safe_fall_distance},
//     {@code fall_damage_multiplier}, and the combat keys {@code armor}, {@code armor_toughness}, {@code slots},
//     {@code resistance}. Output: {@code dmg} (calculateFallDamage), {@code sound} (getFallDamageSound: big above 4),
//     {@code hurt} (the armour and magic steps on that damage, or none).</li>
// <li>{@code landing}: {@code block}, {@code props} (state properties), {@code fall}, {@code sneak}. Output: the
//     recorded calls of {@code Block.fallOn}.</li>
// <li>{@code check}: {@code fall} (fallDistance), {@code ya}, {@code on_ground}, {@code in_water}, {@code block},
//     {@code props}, {@code sneak}. Output: fallDistance after {@code Entity.updateFallDistanceAndCheckFallDamage}
//     (26.4 name for the accumulation-plus-landing entry point; it accumulates, then calls the virtual
//     {@code LivingEntity.checkFallDamage(boolean, …)} landing step) and its calls.</li>
// <li>{@code restitute}: {@code block} (the effect block), {@code current} and {@code movement} (vectors),
//     {@code x}, {@code z}, {@code vertical}, {@code below} (the collision flags), {@code gravity},
//     {@code slow_falling}, {@code sneak}, {@code bounciness}. Output: the delta movement after
//     {@code Entity.restituteMovementAfterCollisions}.</li>
// <li>{@code bounciness}: {@code block}, {@code living}. Output: {@code Entity.getBlockBounciness}.</li>
// </ul>
// Floats print as IEEE bits (VanillaCombatOracle.hex, dhex); the Rust side is `parity-probe fall`.
//
// The entities are allocated without constructors (VanillaEnchantOracle.make), so field initializers do not run. The
// fields the landing path reads are set by the case, and three accessors that need a running world are overridden:
// isNoGravity (entity data), updateFluidInteraction (the fluid scan; the headless entity sits in the air, and a case's
// water flag is set directly) and the events list is created per case.
package dev.beichen.parity;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.damagesource.DamageSources;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import java.util.Optional;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.Property;
import net.minecraft.world.level.gameevent.GameEvent;
import net.minecraft.world.phys.Vec3;

public final class VanillaFallOracle {
    /** A zombie that logs the calls its landing makes. */
    static final class Recorder extends Zombie {
        List<String> events = new ArrayList<>();
        boolean sneaking;
        DamageSources sources;

        Recorder() {
            super(null, null);
        }

        @Override
        public boolean causeFallDamage(double fallDistance, float damageModifier, DamageSource source) {
            int dmg = calculateFallDamage(fallDistance, damageModifier);
            events.add("cause d=" + VanillaCombatOracle.dhex(fallDistance) + " m=" + VanillaCombatOracle.hex(damageModifier)
                + " src=" + source.getMsgId());
            return dmg > 0;
        }

        @Override
        public void playSound(SoundEvent sound, float volume, float pitch) {
            LivingEntity.Fallsounds fall = getFallSounds();
            String text = sound == fall.big() ? "big" : sound == fall.small() ? "small" : "other:" + sound.location();
            events.add("sound " + text);
        }

        @Override
        public DamageSources damageSources() {
            return sources;
        }

        @Override
        public boolean isSuppressingBounce() {
            return sneaking;
        }

        @Override
        public boolean isSilent() {
            return false;
        }
        @Override
        public boolean isNoGravity() {
            return false;
        }

        @Override
        protected boolean updateFluidInteraction() {
            return false;
        }

        @Override
        public void gameEvent(Holder<GameEvent> event) {
        }

        @Override
        public void gameEvent(Holder<GameEvent> event, Entity cause) {
        }

        int fallDamage(double fallDistance, float damageModifier) {
            return calculateFallDamage(fallDistance, damageModifier);
        }

        void check(double ya, boolean onGround, BlockState state, BlockPos pos) {
            // 26.4 moved the accumulation out of LivingEntity.checkFallDamage into
            // Entity.updateFallDistanceAndCheckFallDamage(double, boolean, BlockState, BlockPos):
            // same parameters (the movement's vertical delta, onGround, landing state/pos), it banks
            // -ya into fallDistance (double now, no (float) cast) and then runs the virtual
            // checkFallDamage(boolean, …) landing step. Calling that overload directly would skip
            // the real accumulation.
            updateFallDistanceAndCheckFallDamage(ya, onGround, state, pos);
        }
    }

    static Recorder recorder(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        Recorder r = VanillaEnchantOracle.make(Recorder.class);
        r.events = new ArrayList<>();
        VanillaCombatOracle.setAny(level, "log", new StringBuilder());
        VanillaCombatOracle.setAny(r, "mainSupportingBlockPos", Optional.empty());
        VanillaCombatOracle.setAny(r, "blockPosition", POS);
        VanillaCombatOracle.setAny(r, "type", EntityTypes.ZOMBIE);
        VanillaCombatOracle.setAny(r, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaCombatOracle.setAny(r, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(r, "level", level);
        VanillaCombatOracle.setAny(r, "attributes", new AttributeMap(LivingEntity.createLivingAttributes().build()));
        Map<Holder<MobEffect>, MobEffectInstance> effects = new HashMap<>();
        if (flag(c, "slow_falling")) {
            effects.put(MobEffects.SLOW_FALLING, new MobEffectInstance(MobEffects.SLOW_FALLING, 1000, 0));
        }
        VanillaCombatOracle.setAny(r, "activeEffects", effects);
        VanillaCombatOracle.setAny(r, "equipment", new EntityEquipment());
        // Let the runtime choose the multiplier for the actual fluid.
        var fluids = new net.minecraft.world.entity.EntityFluidInteraction();
        if (flag(c, "in_water")) {
            fluids.visitedFluidDuringMovement(net.minecraft.world.level.material.Fluids.WATER);
        }
        VanillaCombatOracle.setAny(r, "fluidInteraction", fluids);
        r.sneaking = flag(c, "sneak");
        r.sources = SOURCES;
        if (c.has("safe_fall_distance")) {
            r.getAttributes().getInstance(Attributes.SAFE_FALL_DISTANCE).setBaseValue(c.get("safe_fall_distance").getAsDouble());
        }
        if (c.has("fall_damage_multiplier")) {
            r.getAttributes().getInstance(Attributes.FALL_DAMAGE_MULTIPLIER).setBaseValue(c.get("fall_damage_multiplier").getAsDouble());
        }
        if (c.has("bounciness")) {
            r.getAttributes().getInstance(Attributes.BOUNCINESS).setBaseValue(c.get("bounciness").getAsDouble());
        }
        if (c.has("gravity")) {
            r.getAttributes().getInstance(Attributes.GRAVITY).setBaseValue(c.get("gravity").getAsDouble());
        }
        return r;
    }

    static DamageSources SOURCES;

    static boolean flag(JsonObject c, String key) {
        return c.has(key) && c.get(key).getAsBoolean();
    }

    static Vec3 vector(JsonObject c, String key) {
        var v = c.getAsJsonArray(key);
        return new Vec3(v.get(0).getAsDouble(), v.get(1).getAsDouble(), v.get(2).getAsDouble());
    }

    /** The landing block of a case, its named state properties set on the default state. */
    @SuppressWarnings({"unchecked", "rawtypes"})
    static BlockState state(JsonObject c) {
        Block block = BuiltInRegistries.BLOCK.getValue(Identifier.parse(c.get("block").getAsString()));
        BlockState state = block.defaultBlockState();
        if (c.has("props")) {
            for (Map.Entry<String, JsonElement> e : c.getAsJsonObject("props").entrySet()) {
                boolean found = false;
                for (Property p : state.getProperties()) {
                    if (p.getName().equals(e.getKey())) {
                        state = state.setValue(p, (Comparable) p.getValue(e.getValue().getAsString()).orElseThrow());
                        found = true;
                        break;
                    }
                }
                if (!found) {
                    throw new IllegalArgumentException("property " + e.getKey());
                }
            }
        }
        return state;
    }

    static String joined(List<String> events) {
        return events.isEmpty() ? "none" : String.join(" | ", events);
    }

    static final BlockPos POS = new BlockPos(0, 64, 0);

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "hurt": {
                Recorder r = recorder(level, c);
                double fall = c.get("fall").getAsDouble();
                float modifier = (float) c.get("modifier").getAsDouble();
                int dmg = r.fallDamage(fall, modifier);
                String sound = dmg > 4 ? "big" : dmg > 0 ? "small" : "none";
                String hurt = "none";
                if (dmg > 0) {
                    JsonObject combat = new JsonObject();
                    combat.addProperty("op", "hurt");
                    combat.addProperty("damage_type", "minecraft:fall");
                    combat.addProperty("damage", dmg);
                    for (String key : new String[] {"armor", "armor_toughness", "slots", "resistance"}) {
                        if (c.has(key)) {
                            combat.add(key, c.get(key));
                        }
                    }
                    hurt = VanillaCombatOracle.run(level, combat).substring("value ".length());
                }
                return "value dmg=" + dmg + " sound=" + sound + " hurt=" + hurt;
            }
            case "landing": {
                Recorder r = recorder(level, c);
                BlockState state = state(c);
                boolean honey = state.getBlock() == Blocks.HONEY_BLOCK;
                if (honey) VanillaCombatOracle.setAny(level, "isClientSide", true);
                try {
                    state.getBlock().fallOn(level, state, POS, r, c.get("fall").getAsDouble());
                } finally {
                    if (honey) VanillaCombatOracle.setAny(level, "isClientSide", false);
                }
                return "value " + joined(r.events);
            }
            case "check": {
                Recorder r = recorder(level, c);
                r.fallDistance = c.get("fall").getAsDouble();
                boolean honey = state(c).getBlock() == Blocks.HONEY_BLOCK;
                if (honey) VanillaCombatOracle.setAny(level, "isClientSide", true);
                try {
                    r.check(c.get("ya").getAsDouble(), flag(c, "on_ground"), state(c), POS);
                } finally {
                    if (honey) VanillaCombatOracle.setAny(level, "isClientSide", false);
                }
                return "value fall=" + VanillaCombatOracle.dhex(r.fallDistance) + " events=" + joined(r.events);
            }
            case "restitute": {
                Recorder r = recorder(level, c);
                r.setDeltaMovement(vector(c, "current"));
                r.verticalCollision = flag(c, "vertical");
                r.verticalCollisionBelow = flag(c, "below");
                Method m = VanillaCombatOracle.method(Entity.class, "restituteMovementAfterCollisions", BlockState.class,
                    boolean.class, boolean.class, Vec3.class);
                m.invoke(r, state(c), flag(c, "x"), flag(c, "z"), vector(c, "movement"));
                Vec3 after = r.getDeltaMovement();
                return "value x=" + VanillaCombatOracle.dhex(after.x) + " y=" + VanillaCombatOracle.dhex(after.y)
                    + " z=" + VanillaCombatOracle.dhex(after.z);
            }
            case "bounciness": {
                Method m = VanillaCombatOracle.method(Entity.class, "getBlockBounciness", Block.class);
                Block block = state(c).getBlock();
                boolean living = !c.has("living") || flag(c, "living");
                Object target = living ? recorder(level, c) : VanillaEnchantOracle.make(ItemEntity.class);
                return "value " + VanillaCombatOracle.dhex((double) m.invoke(target, block));
            }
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
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        // `Level.damageSources` is null on the headless level; `stalagmite()` and `fall()` read it.
        SOURCES = new DamageSources(ParityData.level.registryAccess());
        VanillaCombatOracle.setAny(level, "damageSources", SOURCES);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(level, c));
                } catch (Throwable e) {
                    Throwable root = e instanceof java.lang.reflect.InvocationTargetException && e.getCause() != null ? e.getCause() : e;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
