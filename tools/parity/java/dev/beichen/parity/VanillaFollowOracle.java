package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.file.Files;
import net.minecraft.SharedConstants;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.Mob;
import net.minecraft.world.entity.ai.control.JumpControl;
import net.minecraft.world.entity.ai.control.MoveControl;
import net.minecraft.world.entity.ai.navigation.GroundPathNavigation;
import net.minecraft.world.entity.ai.navigation.PathNavigation;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.pathfinder.Path;

/**
 * Path following for the parity harness {@code tools/parity/test_path_follow_parity.py}: a zombie or skeleton with the
 * vanilla {@link GroundPathNavigation}, {@link MoveControl} and {@link JumpControl} is given {@code moveTo(target, speed)}
 * on a headless level, then ticked once in vanilla's order (navigation, move control, jump control,
 * {@code Mob.serverAiStep}). The output is the navigation's state (path node index, done), the move control's wanted
 * position and speed modifier, and the mob's speed, yaw and jumping flag after that tick. Doubles and floats as their
 * IEEE bits.
 */
public final class VanillaFollowOracle {
    static Object get(Class<?> owner, Object target, String name) throws Exception {
        Field f = owner.getDeclaredField(name);
        f.setAccessible(true);
        return f.get(target);
    }

    static String run(JsonObject c) throws Exception {
        VanillaBlockUpdateOracle.World level = VanillaBlockUpdateOracle.build(c);
        VanillaPathOracle.PathChunks chunks = VanillaEnchantOracle.make(VanillaPathOracle.PathChunks.class);
        chunks.chunk = level.chunk;
        VanillaBlockUpdateOracle.set(ServerLevel.class, level, "chunkSource", chunks);
        VanillaPathOracle.ProbeMob m = VanillaPathOracle.mob(level, c);
        m.setYRot((float) c.get("yRot").getAsDouble());
        PathNavigation nav = new GroundPathNavigation(m, level);
        // `PathNavigation` subscribes its path capture to the server's debug subscribers (`PathNavigation`); the
        // headless level has no server, and no subscriber exists in a parity run.
        ((net.minecraft.world.level.pathfinder.PathFinder) get(PathNavigation.class, nav, "pathFinder")).setCaptureDebug(() -> false);
        MoveControl move = new MoveControl(m);
        JumpControl jump = new JumpControl(m);
        VanillaBlockUpdateOracle.set(Mob.class, m, "navigation", nav);
        VanillaBlockUpdateOracle.set(Mob.class, m, "moveControl", move);
        VanillaBlockUpdateOracle.set(Mob.class, m, "jumpControl", jump);

        JsonArray t = c.getAsJsonArray("target");
        boolean started = nav.moveTo(t.get(0).getAsDouble() + 0.5, t.get(1).getAsDouble(), t.get(2).getAsDouble() + 0.5,
            c.get("speed").getAsDouble());
        StringBuilder out = new StringBuilder();
        out.append("started ").append(started ? 1 : 0).append('\n');

        nav.tick();
        move.tick();
        jump.tick();

        Path path = (Path) get(PathNavigation.class, nav, "path");
        int next = path == null ? -1 : path.getNextNodeIndex();
        out.append("nav done=").append(nav.isDone() ? 1 : 0).append(" next=").append(next).append('\n');
        out.append("move wanted=")
            .append(VanillaPathOracle.hex64((Double) get(MoveControl.class, move, "wantedX"))).append(',')
            .append(VanillaPathOracle.hex64((Double) get(MoveControl.class, move, "wantedY"))).append(',')
            .append(VanillaPathOracle.hex64((Double) get(MoveControl.class, move, "wantedZ")))
            .append(" speed=").append(VanillaPathOracle.hex64((Double) get(MoveControl.class, move, "speedModifier")))
            .append('\n');
        out.append("mob speed=").append(VanillaPathOracle.hex32(m.getSpeed()))
            .append(" yrot=").append(VanillaPathOracle.hex32(m.getYRot()))
            .append(" jump=").append((Boolean) get(LivingEntity.class, m, "jumping") ? 1 : 0);
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        java.nio.file.Path resources = java.nio.file.Path.of(args[0]);
        dev.beichen.parity.ParityData.init();
        dev.beichen.parity.ParityData.bindBlockTags(JsonParser.parseString(Files.readString(resources.resolve("block-tags.json"))).getAsJsonObject());
        dev.beichen.parity.ParityData.bindFluidTags(resources.resolve("data/minecraft/tags/fluid"));
        VanillaBlockUpdateOracle.AIR = Blocks.AIR.defaultBlockState();
        VanillaBlockUpdateOracle.OVERWORLD_TYPE = VanillaBlockUpdateOracle.loadOverworld();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        Object unsafe = field.get(null);
        java.lang.reflect.Method allocate = allocator.getMethod("allocateInstance", Class.class);
        VanillaEnchantOracle.unsafe = unsafe;
        VanillaEnchantOracle.allocate = allocate;
        VanillaBlockUpdateOracle.unsafe = unsafe;
        VanillaBlockUpdateOracle.allocate = allocate;
        try (var out = new PrintWriter(Files.newBufferedWriter(java.nio.file.Path.of(args[2])));
             var lines = Files.lines(java.nio.file.Path.of(args[1]))) {
            int index = 0;
            for (String line : (Iterable<String>) lines::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c));
                } catch (Throwable e) {
                    Throwable root = e;
                    while (root.getCause() != null) root = root.getCause();
                    StackTraceElement[] st = root.getStackTrace();
                    out.println("error " + root.getClass().getSimpleName() + " " + (st.length > 0 ? st[0] : ""));
                }
            }
        }
    }
}
