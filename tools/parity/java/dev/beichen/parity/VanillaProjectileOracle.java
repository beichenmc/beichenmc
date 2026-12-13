// Projectile launch for the projectile differential harness (tools/parity/test_projectile_parity.py): the bow's
// draw curve, the crossbow's charge and its shot vector, Projectile.shootFromRotation and Projectile.shoot for the
// arrow and the throwables, the riptide push and the multishot fan. The projectile and the shooter are allocated
// without constructors (as VanillaCombatOracle does) on the headless ServerLevel of VanillaBlockUpdateOracle; the
// entity `random` is a LegacyRandomSource on the case seed, the stream the Rust side replays through its adapter.
// Methods that vanilla keeps private or that need a live player are copied statement by statement and cite their
// line; everything the launch math calls (Projectile.shoot, Projectile.shootFromRotation, Vec3, JOML's
// Quaternionf.setAngleAxis and Vector3f.rotate, Entity.getUpVector/getViewVector) runs as vanilla's own code.
package dev.beichen.parity;

import com.google.gson.JsonObject;
import com.google.gson.JsonElement;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import net.minecraft.server.Bootstrap;
import net.minecraft.util.Mth;
import net.minecraft.util.RandomSource;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.projectile.Projectile;
import net.minecraft.world.entity.projectile.arrow.AbstractArrow;
import net.minecraft.world.entity.projectile.arrow.Arrow;
import net.minecraft.world.entity.projectile.arrow.ThrownTrident;
import net.minecraft.world.entity.projectile.throwableitemprojectile.Snowball;
import net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownEgg;
import net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownEnderpearl;
import net.minecraft.world.entity.projectile.throwableitemprojectile.ThrownSplashPotion;
import net.minecraft.world.item.BowItem;
import net.minecraft.world.item.CrossbowItem;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.level.Level;
import net.minecraft.world.phys.Vec3;
import org.joml.Quaternionf;
import org.joml.Vector3f;

/**
 * One case per line. Ops (output `value ...`, floats as IEEE bits, doubles as 16 hex digits):
 * <ul>
 * <li>{@code power}: {@code ticks}. {@code BowItem.getPowerForTime} (BowItem), the release gate
 *     {@code pow < 0.1} (BowItem) and the crit flag {@code pow == 1.0F} (BowItem).</li>
 * <li>{@code crossbow_charge}: {@code qc} (quick charge level), {@code ticks}. {@code CrossbowItem.getChargeDuration}
 *     (CrossbowItem) and {@code getPowerForTime} (CrossbowItem).</li>
 * <li>{@code from_rot}: {@code kind} (arrow, snowball, egg, pearl, splash, trident), {@code x_rot}, {@code y_rot},
 *     {@code angle}, {@code pow}, {@code offset}, {@code uncertainty}, {@code on_ground}, {@code known} (the shooter's
 *     client movement x and z), {@code seed}. {@code shootFromRotation(source, xRot, yRot + angle, offset, pow, unc)},
 *     as BowItem.shootProjectile does (BowItem) and the throwables do through
 *     {@code Projectile.spawnProjectileFromRotation} (Projectile).</li>
 * <li>{@code crossbow_shot}: {@code x_rot}, {@code y_rot}, {@code angle}, {@code pow}, {@code uncertainty}, {@code
 *     seed}. The non-target branch of {@code CrossbowItem.shootProjectile} (CrossbowItem): the view vector
 *     rotated about the up vector by {@code angle}, then {@code shoot} (no shooter momentum).</li>
 * <li>{@code riptide}: {@code x_rot}, {@code y_rot}, {@code strength}. The push of {@code TridentItem.releaseUsing}
 *     (TridentItem); the expressions are copied, the push is {@code Entity.push}.</li>
 * <li>{@code multishot}: {@code count}, {@code max_angle}. The angle loop of {@code ProjectileWeaponItem.shoot}
 *     (ProjectileWeaponItem and the loop at :63-64), copied.</li>
 * </ul>
 */
public final class VanillaProjectileOracle {
    static Projectile projectile(String kind, RandomSource random) throws Exception {
        Projectile p;
        switch (kind) {
            case "arrow" -> p = VanillaEnchantOracle.make(Arrow.class);
            case "trident" -> p = VanillaEnchantOracle.make(ThrownTrident.class);
            case "snowball" -> p = VanillaEnchantOracle.make(Snowball.class);
            case "egg" -> p = VanillaEnchantOracle.make(ThrownEgg.class);
            case "pearl" -> p = VanillaEnchantOracle.make(ThrownEnderpearl.class);
            case "splash" -> p = VanillaEnchantOracle.make(ThrownSplashPotion.class);
            default -> throw new IllegalArgumentException("kind " + kind);
        }
        VanillaCombatOracle.setAny(p, "random", random);
        VanillaCombatOracle.setAny(p, "deltaMovement", Vec3.ZERO);
        return p;
    }

    static String dir(Vec3 v) {
        return "dx=" + VanillaCombatOracle.dhex(v.x) + " dy=" + VanillaCombatOracle.dhex(v.y) + " dz=" + VanillaCombatOracle.dhex(v.z);
    }

    /** Per-stream trace context for one case (mirrored by the probe's
     *  `projectile` main): tick = case time or -1, sub = op,
     *  subj = `entity:<kind>`, stream = `entity`. */
    static void traceContext(JsonObject c) {
        DrawTrace.setContext(
            c.has("time") ? c.get("time").getAsLong() : -1,
            c.has("dimension") ? c.get("dimension").getAsString() : "minecraft:overworld",
            c.has("op") ? c.get("op").getAsString() : "projectile",
            "entity:" + (c.has("kind") ? c.get("kind").getAsString() : "projectile"),
            "entity");
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        switch (c.get("op").getAsString()) {
            case "power": {
                int ticks = c.get("ticks").getAsInt();
                float pow = BowItem.getPowerForTime(ticks);
                boolean fire = !(pow < 0.1);
                boolean crit = pow == 1.0F;
                return "value pow=" + VanillaCombatOracle.hex(pow) + " fire=" + (fire ? 1 : 0) + " crit=" + (crit ? 1 : 0);
            }
            case "crossbow_charge": {
                JsonObject enchants = new JsonObject();
                int qc = c.get("qc").getAsInt();
                if (qc > 0) {
                    enchants.addProperty("minecraft:quick_charge", qc);
                }
                ItemStack crossbow = VanillaEnchantOracle.stack(Items.CROSSBOW, enchants);
                LivingEntity user = VanillaCombatOracle.victim(level, null);
                int duration = CrossbowItem.getChargeDuration(crossbow, user);
                Method power = VanillaCombatOracle.method(CrossbowItem.class, "getPowerForTime", int.class, ItemStack.class, LivingEntity.class);
                float pow = (float) power.invoke(null, c.get("ticks").getAsInt(), crossbow, user);
                return "value dur=" + duration + " pow=" + VanillaCombatOracle.hex(pow);
            }
            case "from_rot": {
                RandomSource random = DrawTrace.wrap(RandomSource.create(c.get("seed").getAsLong()));
                VanillaCombatOracle.Melee src = shooter(level, c);
                Projectile p = projectile(c.get("kind").getAsString(), random);
                float xRot = c.get("x_rot").getAsFloat();
                float yRot = c.get("y_rot").getAsFloat();
                float angle = c.get("angle").getAsFloat();
                p.shootFromRotation(src, xRot, yRot + angle, c.get("offset").getAsFloat(), c.get("pow").getAsFloat(),
                    c.get("uncertainty").getAsFloat());
                return rotationLine(p, random);
            }
            case "crossbow_shot": {
                RandomSource random = DrawTrace.wrap(RandomSource.create(c.get("seed").getAsLong()));
                VanillaCombatOracle.Melee src = shooter(level, c);
                Projectile p = projectile("arrow", random);
                float angle = c.get("angle").getAsFloat();
                // CrossbowItem.shootProjectile, the non-target branch (CrossbowItem).
                Vec3 upVector = src.getUpVector(1.0F);
                Quaternionf upQuaternion = new Quaternionf().setAngleAxis(angle * 0.017453292F, upVector.x, upVector.y, upVector.z);
                Vec3 viewVec = src.getViewVector(1.0F);
                Vector3f shotVector = viewVec.toVector3f().rotate(upQuaternion);
                p.shoot(shotVector.x(), shotVector.y(), shotVector.z(), c.get("pow").getAsFloat(), c.get("uncertainty").getAsFloat());
                return rotationLine(p, random);
            }
            case "riptide": {
                // TridentItem.releaseUsing, riptide branch (TridentItem).
                VanillaCombatOracle.Melee player = shooter(level, c);
                float yRot = c.get("y_rot").getAsFloat();
                float xRot = c.get("x_rot").getAsFloat();
                float riptideStrength = c.get("strength").getAsFloat();
                float xd = -Mth.sin(yRot * 0.017453292F) * Mth.cos(xRot * 0.017453292F);
                float yd = -Mth.sin(xRot * 0.017453292F);
                float zd = Mth.cos(yRot * 0.017453292F) * Mth.cos(xRot * 0.017453292F);
                float dist = Mth.sqrt(xd * xd + yd * yd + zd * zd);
                xd *= riptideStrength / dist;
                yd *= riptideStrength / dist;
                zd *= riptideStrength / dist;
                player.push(xd, yd, zd);
                return "value " + dir(player.getDeltaMovement());
            }
            case "multishot": {
                // ProjectileWeaponItem.shoot (ProjectileWeaponItem, the loop at :63-64), copied.
                int size = c.get("count").getAsInt();
                float maxAngle = c.get("max_angle").getAsFloat();
                float angleStep = size == 1 ? 0.0F : 2.0F * maxAngle / (size - 1);
                float angleOffset = (size - 1) % 2 * angleStep / 2.0F;
                float direction = 1.0F;
                StringBuilder out = new StringBuilder("value angles=");
                for (int i = 0; i < size; i++) {
                    float angle = angleOffset + direction * ((i + 1) / 2) * angleStep;
                    direction = -direction;
                    out.append(i == 0 ? "" : ",").append(VanillaCombatOracle.hex(angle));
                }
                return out.toString();
            }
            case "flight":
                return flight(c);
            default:
                throw new IllegalArgumentException("op " + c.get("op"));
        }
    }

    /**
     * One flight case (`flight`): the projectile's own `tick()` run for `ticks` ticks on the headless level the case's
     * cells build (VanillaBlockUpdateOracle.build). Per tick: the feet position, the delta movement, the rotations, the
     * on-ground flag, the arrow's in-ground flag (0 for the throwables) and the water flag `Entity.isInWater`
     * (`wasTouchingWater`, set by the fluid interaction at the end of each tick). Vanilla's code runs unchanged; the case
     * sets the state the tick starts from through the setters a spawn uses. Positions are the exact f64 bits in the case.
     */
    static String flight(JsonObject c) throws Exception {
        // `build` derives the level-stream subject from `pos` and parses
        // it as ints, but a flight case's `pos` is the projectile's
        // f64 bits in hex — hand it a copy without `pos` (the subject
        // falls back to `chunk:0,0`, which no record ever sees because
        // the entity context below is restored before any draw).
        JsonObject levelCase = (JsonObject) c.deepCopy();
        levelCase.remove("pos");
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(levelCase);
        // `build` stamps the level-stream trace context; restore this
        // case's entity-stream context (the probe sets only that one).
        traceContext(c);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        VanillaBlockUpdateOracle.set(net.minecraft.server.MinecraftServer.class, level.server, "debugSubscribers",
            new net.minecraft.util.debug.ServerDebugSubscribers(level.server));
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.ChunkAccess.class, level.chunk, "levelHeightAccessor", level);
        setSections(level);
        Projectile p = switch (c.get("kind").getAsString()) {
            case "arrow" -> new Arrow(EntityTypes.ARROW, level);
            case "trident" -> new ThrownTrident(EntityTypes.TRIDENT, level);
            case "snowball" -> new Snowball(EntityTypes.SNOWBALL, level);
            case "egg" -> new ThrownEgg(EntityTypes.EGG, level);
            case "pearl" -> new ThrownEnderpearl(EntityTypes.ENDER_PEARL, level);
            case "splash" -> new ThrownSplashPotion(EntityTypes.SPLASH_POTION, level);
            default -> throw new IllegalArgumentException("kind " + c.get("kind"));
        };
        var at = c.getAsJsonArray("pos");
        var v = c.getAsJsonArray("delta");
        // `Entity.random` (`RandomSource.create()`, unseeded in vanilla) drives `AbstractArrow.startFalling`'s scale; the
        // case's seed makes it reproducible (`RandomSource.create(long)`, the Legacy stream the probe reads).
        VanillaBlockUpdateOracle.set(net.minecraft.world.entity.Entity.class, p, "random", DrawTrace.wrap(RandomSource.create(c.get("seed").getAsLong())));
        p.setPos(bits(at.get(0)), bits(at.get(1)), bits(at.get(2)));
        p.setDeltaMovement(bits(v.get(0)), bits(v.get(1)), bits(v.get(2)));
        p.setXRot(c.get("x_rot").getAsFloat());
        p.setYRot(c.get("y_rot").getAsFloat());
        p.setOnGround(c.get("on_ground").getAsBoolean());
        Method isInGround = null;
        if (p instanceof AbstractArrow arrow) {
            isInGround = AbstractArrow.class.getDeclaredMethod("isInGround");
            isInGround.setAccessible(true);
            if (c.get("in_ground").getAsBoolean()) {
                Method setInGround = AbstractArrow.class.getDeclaredMethod("setInGround", boolean.class);
                setInGround.setAccessible(true);
                setInGround.invoke(arrow, true);
            }
        }
        StringBuilder out = new StringBuilder();
        for (int t = 0; t < c.get("ticks").getAsInt(); t++) {
            // ServerLevel.tickNonPassenger (ServerLevel): commonTick sets the old rotation, then tick.
            p.commonTick();
            boolean discarded = false;
            try {
                p.tick();
            } catch (IllegalStateException e) {
                // ThrownEgg.onHit's chicken roll looks up a registry this harness does not load. The roll runs after the
                // hit's position, velocity and rotation are set, so this tick's line is exact; the egg is gone after it.
                if (!String.valueOf(e.getMessage()).startsWith("Missing registry")) {
                    throw e;
                }
                discarded = true;
            }
            boolean stuck = isInGround != null && (Boolean) isInGround.invoke(p);
            out.append(t == 0 ? "" : "\n").append("t=").append(t).append(" pos ").append(dir(p.position()))
                .append(" vel ").append(dir(p.getDeltaMovement()))
                .append(" rot=").append(VanillaCombatOracle.hex(p.getXRot())).append(',').append(VanillaCombatOracle.hex(p.getYRot()))
                .append(" on=").append(p.onGround() ? 1 : 0).append(" stuck=").append(stuck ? 1 : 0)
                .append(" water=").append(p.isInWater() ? 1 : 0);
            if (discarded || !p.isAlive()) {
                break;
            }
        }
        return out.toString();
    }

    /**
     * The stub chunk's sections, carrying the fluid count the cells imply. `EntityFluidInteraction.hasFluidAndLoaded`
     * (EntityFluidInteraction) reads only `LevelChunkSection.hasFluid()` (`fluidCount > 0`) as its precheck;
     * the per-block fluid queries then go through the cells.
     */
    static void setSections(VanillaBlockUpdateOracle.World level) throws Exception {
        int count = level.getSectionsCount();
        int[] fluids = new int[count];
        for (var cell : level.cells.entrySet()) {
            if (!cell.getValue().getFluidState().isEmpty()) {
                int index = level.getSectionIndex(cell.getKey().getY());
                if (index >= 0 && index < count) {
                    fluids[index]++;
                }
            }
        }
        var sections = new net.minecraft.world.level.chunk.LevelChunkSection[count];
        for (int i = 0; i < count; i++) {
            var section = VanillaBlockUpdateOracle.make(net.minecraft.world.level.chunk.LevelChunkSection.class);
            VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.LevelChunkSection.class, section, "fluidCount", (short) fluids[i]);
            sections[i] = section;
        }
        VanillaBlockUpdateOracle.set(net.minecraft.world.level.chunk.ChunkAccess.class, level.chunk, "sections", sections);
    }

    static double bits(JsonElement e) {
        return Double.longBitsToDouble(Long.parseUnsignedLong(e.getAsString(), 16));
    }

    /** The shooter: a server player at the case's rotation, with the client movement the case names. */
    static VanillaCombatOracle.Melee shooter(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        JsonObject base = new JsonObject();
        base.addProperty("attack_speed", 4.0);
        base.addProperty("ticks", 0);
        base.addProperty("ground", c.get("on_ground") == null || c.get("on_ground").getAsBoolean());
        if (c.has("known")) {
            base.add("known", c.getAsJsonArray("known"));
        }
        VanillaCombatOracle.Melee src = VanillaCombatOracle.melee(level, base);
        src.setXRot(c.has("x_rot") ? c.get("x_rot").getAsFloat() : 0.0F);
        float yRot = c.has("y_rot") ? c.get("y_rot").getAsFloat() : 0.0F;
        src.setYRot(yRot);
        // LivingEntity.getViewYRot reads the head yaw, and a player's head follows its body (Player, set each
        // tick), so the view vector of a crossbow shot is taken at the body yaw.
        VanillaCombatOracle.setAny(src, "yHeadRot", yRot);
        VanillaCombatOracle.setAny(src, "deltaMovement", Vec3.ZERO);
        return src;
    }

    /** The shot's velocity, the rotation Projectile.shoot stores (Projectile), and the next draw. */
    static String rotationLine(Projectile p, RandomSource random) {
        Vec3 v = p.getDeltaMovement();
        return "value " + dir(v) + " yaw=" + VanillaCombatOracle.hex(p.getYRot()) + " pitch=" + VanillaCombatOracle.hex(p.getXRot())
            + " rng=" + VanillaCombatOracle.dhex(random.nextDouble());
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
        VanillaBlockUpdateOracle.unsafe = VanillaEnchantOracle.unsafe;
        VanillaBlockUpdateOracle.allocate = VanillaEnchantOracle.allocate;
        Path resources = Path.of(args[0]);
        VanillaBlockUpdateOracle.AIR = net.minecraft.world.level.block.Blocks.AIR.defaultBlockState();
        ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        VanillaEnchantOracle.set(Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                DrawTrace.caseMark(index);
                traceContext(c);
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
