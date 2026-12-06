package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import net.minecraft.core.BlockPos;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.tags.TagKey;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.ExperienceOrb;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.Attributes;
import net.minecraft.world.entity.item.ItemEntity;
import net.minecraft.world.entity.item.PrimedTnt;
import net.minecraft.world.entity.monster.Creeper;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.projectile.hurtingprojectile.LargeFireball;
import net.minecraft.world.entity.projectile.hurtingprojectile.WitherSkull;
import net.minecraft.world.entity.vehicle.minecart.MinecartTNT;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.EntityBasedExplosionDamageCalculator;
import net.minecraft.world.level.Explosion;
import net.minecraft.world.level.ExplosionDamageCalculator;
import net.minecraft.world.level.ServerExplosion;
import net.minecraft.world.level.SimpleExplosionDamageCalculator;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.Vec3;

/**
 * Vanilla explosion oracle for the explosion parity harness (`tools/parity/test_explosion_parity.py`).
 *
 * Runs the real `ServerExplosion` over the headless World of `VanillaBlockUpdateOracle`.
 * `blocks` prints the exact `calculateExplodedPositions` list (the ray shell, the power rolls, the resistance
 * and `shouldBlockExplode` hooks of the calculator under test) and the level random after it; `entities` runs
 * `hurtEntities` over real entities and prints each one's bounding box, eye position, exposure
 * (`getSeenPercent`), damage (`getEntityDamageAmount`), knockback (the delta it receives) and whether it was
 * destroyed. Floats are printed as IEEE bits so the probe output diffs byte for byte.
 * `blast` runs the ray, entity, block interaction and fire phases of a Nether blast in order,
 * recording the world mutations and drops from the actual vanilla implementations.
 *
 * The anonymous respawn-anchor calculator copies the one body of `RespawnAnchorBlock`.
 */
public final class VanillaExplosionOracle {
    static Explosion.BlockInteraction interaction(String name) {
        return switch (name) {
            case "keep" -> Explosion.BlockInteraction.KEEP;
            case "destroy" -> Explosion.BlockInteraction.DESTROY;
            case "decay" -> Explosion.BlockInteraction.DESTROY_WITH_DECAY;
            case "trigger" -> Explosion.BlockInteraction.TRIGGER_BLOCK;
            default -> throw new IllegalArgumentException("interaction " + name);
        };
    }

    static Vec3 vec(JsonArray a) {
        return new Vec3(a.get(0).getAsDouble(), a.get(1).getAsDouble(), a.get(2).getAsDouble());
    }

    static String hexf(float v) {
        return String.format("%08x", Float.floatToRawIntBits(v));
    }

    static String hexd(double v) {
        return String.format("%016x", Double.doubleToRawLongBits(v));
    }

    static ExplosionDamageCalculator calculator(String name, JsonObject x, net.minecraft.world.level.Level level, Entity[] source) {
        var windTag = BuiltInRegistries.BLOCK.getOrThrow(TagKey.create(Registries.BLOCK, Identifier.parse("minecraft:blocks_wind_charge_explosions")));
        switch (name) {
            case "default":
                return new ExplosionDamageCalculator();
            case "wind":
                return new SimpleExplosionDamageCalculator(true, false, Optional.of(1.22F), Optional.of(windTag));
            case "breeze":
                return new SimpleExplosionDamageCalculator(true, false, Optional.empty(), Optional.of(windTag));
            case "portal":
                return PrimedTnt.USED_PORTAL_DAMAGE_CALCULATOR;
            case "anchor": {
                BlockPos anchor = BlockPos.containing(vec(x.getAsJsonArray("anchor")));
                boolean inWater = x.get("water").getAsBoolean();
                return new ExplosionDamageCalculator() {
                    @Override
                    public Optional<Float> getBlockExplosionResistance(
                        final Explosion explosion, final net.minecraft.world.level.BlockGetter levelx, final BlockPos testPos, final BlockState block,
                        final net.minecraft.world.level.material.FluidState fluid
                    ) {
                        return testPos.equals(anchor) && inWater
                            ? Optional.of(Blocks.WATER.getExplosionResistance())
                            : super.getBlockExplosionResistance(explosion, levelx, testPos, block, fluid);
                    }
                };
            }
            case "minecart": {
                MinecartTNT cart = new MinecartTNT(net.minecraft.world.entity.EntityTypes.TNT_MINECART, level);
                cart.setPos(vec(x.getAsJsonArray("source")));
                cart.primeFuse(null);
                source[0] = cart;
                return new EntityBasedExplosionDamageCalculator(cart);
            }
            case "wither": {
                WitherSkull skull = new WitherSkull(net.minecraft.world.entity.EntityTypes.WITHER_SKULL, level);
                skull.setDangerous(true);
                source[0] = skull;
                return new EntityBasedExplosionDamageCalculator(skull);
            }
            default:
                throw new IllegalArgumentException("calculator " + name);
        }
    }

    static Entity entity(String kind, net.minecraft.world.level.Level level, JsonObject e) throws Exception {
        Vec3 at = vec(e.getAsJsonArray("pos"));
        switch (kind) {
            case "zombie": {
                Zombie z = new Zombie(net.minecraft.world.entity.EntityTypes.ZOMBIE, level);
                z.setPos(at);
                z.getAttribute(Attributes.EXPLOSION_KNOCKBACK_RESISTANCE).setBaseValue(e.get("kb_resistance").getAsDouble());
                // Keep `hurtServer` from applying the hit (and its own knockback): the damage is reported by the calculator.
                z.setInvulnerableTime(20);
                VanillaBlockUpdateOracle.set(LivingEntity.class, z, "lastHurt", Float.MAX_VALUE);
                return z;
            }
            case "item": {
                ItemEntity item = new ItemEntity(level, at.x, at.y, at.z, new ItemStack(Items.STONE));
                return item;
            }
            case "orb":
                return new ExperienceOrb(level, at.x, at.y, at.z, 5);
            case "tnt":
                return new PrimedTnt(level, at.x, at.y, at.z, null);
            default:
                throw new IllegalArgumentException("entity " + kind);
        }
    }

    static Method phase(String name, Class<?>... parameters) throws ReflectiveOperationException {
        Method method = ServerExplosion.class.getDeclaredMethod(name, parameters);
        method.setAccessible(true);
        return method;
    }

    static void positions(String name, List<BlockPos> positions, StringBuilder out) {
        out.append(name).append(' ').append(positions.size());
        for (BlockPos p : positions) out.append(' ').append(VanillaBlockUpdateOracle.pos(p));
        out.append('\n');
    }

    static void blast(VanillaBlockUpdateOracle.World w, JsonObject x, Vec3 center, float radius,
                      boolean fire, Explosion.BlockInteraction interaction, long seed, StringBuilder out) throws Exception {
        Entity source = switch (x.get("source_kind").getAsString()) {
            case "fireball" -> new LargeFireball(EntityTypes.FIREBALL, w);
            case "tnt" -> new PrimedTnt(w, center.x, center.y, center.z, null);
            case "creeper", "charged_creeper" -> new Creeper(EntityTypes.CREEPER, w);
            case "bed" -> null;
            default -> throw new IllegalArgumentException("blast source");
        };
        if (source != null) source.setPos(center);
        if (source instanceof PrimedTnt tnt) center = new Vec3(center.x, tnt.getY(0.0625), center.z);
        var damage = source == null ? w.damageSources().badRespawnPointExplosion(center) : null;
        var blast = new ServerExplosion(w, source, damage, null, center, radius, fire, interaction);
        w.entities = new ArrayList<>();
        for (var el : x.getAsJsonArray("entities")) {
            JsonObject e = el.getAsJsonObject();
            Entity target = entity(e.get("kind").getAsString(), w, e);
            target.setDeltaMovement(Vec3.ZERO);
            w.entities.add(target);
        }
        var targets = List.copyOf(w.entities);
        var before = new java.util.HashMap<>(w.cells);
        // Seed the state at detonation, after constructor draws such as PrimedTnt.
        w.getRandom().setSeed(seed);
        @SuppressWarnings("unchecked")
        List<BlockPos> blocks = (List<BlockPos>) phase("calculateExplodedPositions").invoke(blast);
        positions("blocks", blocks, out);
        phase("hurtEntities").invoke(blast);
        phase("interactWithBlocks", List.class).invoke(blast, blocks);
        positions("interact", blocks, out);
        if (fire) phase("createFire", List.class).invoke(blast, blocks);
        var candidates = new ArrayList<>(blocks);
        var extra = new java.util.HashSet<>(before.keySet());
        extra.addAll(w.cells.keySet());
        extra.removeAll(new java.util.HashSet<>(blocks));
        extra.stream().sorted(java.util.Comparator.comparingInt((BlockPos p) -> p.getX())
            .thenComparingInt(p -> p.getY()).thenComparingInt(p -> p.getZ())).forEach(candidates::add);
        for (BlockPos pos : candidates) {
            var old = before.getOrDefault(pos, VanillaBlockUpdateOracle.AIR);
            var state = w.getBlockState(pos);
            if (!old.isAir() && old != state) out.append("destroy ").append(VanillaBlockUpdateOracle.pos(pos)).append('\n');
            if (state.is(Blocks.FIRE) || state.is(Blocks.SOUL_FIRE)) {
                out.append("fire ").append(VanillaBlockUpdateOracle.pos(pos)).append(' ').append(Block.getId(state)).append('\n');
            }
        }
        for (Entity e : w.entities.subList(targets.size(), w.entities.size())) {
            if (e instanceof ItemEntity item) {
                ItemStack stack = item.getItem();
                out.append("drop ").append(VanillaBlockUpdateOracle.pos(e.blockPosition())).append(' ')
                    .append(BuiltInRegistries.ITEM.getKey(stack.getItem())).append(' ').append(stack.getCount()).append('\n');
            }
        }
        for (int i = 0; i < targets.size(); i++) {
            Entity e = targets.get(i);
            Vec3 kb = e.isRemoved() ? Vec3.ZERO : e.getDeltaMovement();
            out.append(String.format("target %d gone=%d kb=%s,%s,%s%n",
                i, e.isRemoved() ? 1 : 0, hexd(kb.x), hexd(kb.y), hexd(kb.z)));
        }
        out.append("rng ").append(w.getRandom().nextLong()).append('\n');
    }

    static void run(JsonObject f, StringBuilder out) throws Exception {
        VanillaBlockUpdateOracle.World w = VanillaBlockUpdateOracle.build(f);
        JsonObject x = f.getAsJsonObject("explosion");
        Vec3 center = vec(x.getAsJsonArray("center"));
        float radius = x.get("radius").getAsFloat();
        boolean fire = x.has("fire") && x.get("fire").getAsBoolean();
        Explosion.BlockInteraction interaction = interaction(x.get("interaction").getAsString());
        if (x.get("mode").getAsString().equals("blast")) {
            blast(w, x, center, radius, fire, interaction, f.get("seed").getAsLong(), out);
            return;
        }
        Entity[] source = new Entity[1];
        ExplosionDamageCalculator calc = calculator(x.get("calc").getAsString(), x, w, source);
        ServerExplosion explosion = new ServerExplosion(w, source[0], null, calc, center, radius, fire, interaction);
        switch (x.get("mode").getAsString()) {
            case "blocks": {
                Method m = ServerExplosion.class.getDeclaredMethod("calculateExplodedPositions");
                m.setAccessible(true);
                @SuppressWarnings("unchecked")
                List<BlockPos> blocks = (List<BlockPos>) m.invoke(explosion);
                out.append("blocks ").append(blocks.size());
                for (BlockPos p : blocks) out.append(' ').append(VanillaBlockUpdateOracle.pos(p));
                out.append('\n');
                out.append("rng ").append(w.getRandom().nextLong()).append('\n');
                return;
            }
            case "entities": {
                w.entities = new ArrayList<>();
                List<Entity> entities = new ArrayList<>();
                for (var el : x.getAsJsonArray("entities")) {
                    JsonObject e = el.getAsJsonObject();
                    Entity made = entity(e.get("kind").getAsString(), w, e);
                    entities.add(made);
                    w.entities.add(made);
                }
                int index = 0;
                List<String> rows = new ArrayList<>();
                for (Entity e : entities) {
                    AABB bb = e.getBoundingBox();
                    Vec3 eye = e.getEyePosition();
                    float seen = ServerExplosion.getSeenPercent(center, e);
                    String damage = "-";
                    if (calc.shouldDamageEntity(explosion, e)) {
                        damage = hexf(calc.getEntityDamageAmount(explosion, e, seen));
                    }
                    rows.add(String.format("e %d bb=%s,%s,%s,%s,%s,%s seen=%s dmg=%s",
                        index, hexd(bb.minX), hexd(bb.minY), hexd(bb.minZ), hexd(bb.maxX), hexd(bb.maxY), hexd(bb.maxZ),
                        hexf(seen), damage));
                    index++;
                    e.setDeltaMovement(Vec3.ZERO);
                }
                Method hurt = ServerExplosion.class.getDeclaredMethod("hurtEntities");
                hurt.setAccessible(true);
                hurt.invoke(explosion);
                index = 0;
                for (Entity e : entities) {
                    Vec3 kb = e.getDeltaMovement();
                    out.append(rows.get(index)).append(String.format(" kb=%s,%s,%s gone=%d%n",
                        hexd(kb.x), hexd(kb.y), hexd(kb.z), e.isRemoved() ? 1 : 0));
                    index++;
                }
                return;
            }
            default:
                throw new IllegalArgumentException("mode");
        }
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        Path resources = Path.of(args[0]);
        ParityData.init();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaBlockUpdateOracle.unsafe = field.get(null);
        VanillaBlockUpdateOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                var f = JsonParser.parseString(line).getAsJsonObject();
                StringBuilder result = new StringBuilder("case " + index++ + "\n");
                try {
                    run(f, result);
                } catch (Throwable e) {
                    Throwable c = e;
                    while (c.getCause() != null) c = c.getCause();
                    StackTraceElement[] st = c.getStackTrace();
                    result.append("error ").append(c.getClass().getSimpleName()).append(' ').append(st.length > 0 ? st[0].toString() : "").append('\n');
                }
                out.print(result);
            }
        }
    }
}
