// Death-message oracle for the death differential harness (tools/parity/test_deathmsg_parity.py). Each case is a
// timeline of vanilla CombatTracker calls on headless entities of the headless ServerLevel of VanillaBlockUpdateOracle:
// - `tick`: LivingEntity.tick's cadence (`if (tickCount % 20 == 0) recheckStatus()`, LivingEntity).
// - `hit`: LivingEntity.actuallyHurt's `combatTracker.recordDamage(source, dmg)` (LivingEntity), with the
//   victim's tickCount, fall distance and climbable state set first (FallLocation reads them at the hit).
// - `death`: ServerPlayer.die's `getDeathMessage()` (ServerPlayer), then the victim's health drops to zero and
//   the `recheckStatus()` of ServerPlayer runs.
// The combat enter and leave edges come from the entity's own hooks: CombatTracker calls onEnterCombat and
// onLeaveCombat (CombatTracker). Their packets are not sent here; ServerPlayer's leave packet is
// ClientboundPlayerCombatEndPacket(tracker), whose duration is getCombatDuration() at that moment, which the hook
// records. Output per case: `enter`, `end <duration>` in order, and `msg <canonical component>` for the death.
// The canonical component form is documented in VanillaDeathMsgOracle.canon and mirrored by parity-probe deathmsg.
package dev.beichen.parity;

import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import com.mojang.authlib.GameProfile;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;
import java.util.TreeMap;
import java.util.UUID;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Holder;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.network.chat.ClickEvent;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.ComponentContents;
import net.minecraft.network.chat.HoverEvent;
import net.minecraft.network.chat.Style;
import net.minecraft.network.chat.contents.PlainTextContents;
import net.minecraft.network.chat.contents.TranslatableContents;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.CombatTracker;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.EquipmentSlot;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.player.Inventory;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.phys.Vec3;

public final class VanillaDeathMsgOracle {
    /** The combat enter and leave edges of the case, in order (see the header). */
    static final List<String> EVENTS = new ArrayList<>();

    // Water contact, like the climbable position, is input to the tracker, not a
    // fluid simulation. Only the current hit's victim can be in water.
    private static Entity submerged;

    /** A zombie-typed entity; the type field is set per case (mobs, projectiles and the victim share it). */
    static final class Mob extends Zombie {
        float hp = 20.0F;

        @Override
        public boolean isInWater() {
            return this == submerged;
        }

        Mob() {
            super(null, null);
        }
        Component custom;

        @Override
        public float getHealth() {
            return this.hp;
        }

        @Override
        public void setHealth(final float health) {
            this.hp = health;
        }

        @Override
        public Component getCustomName() {
            return this.custom;
        }

        @Override
        public void onEnterCombat() {
            EVENTS.add("enter");
        }

        @Override
        public void onLeaveCombat() {
            EVENTS.add("end " + this.getCombatTracker().getCombatDuration());
        }
    }

    /** A survival player: its name comes from the game profile, its leave edge is the end packet's duration. */
    static final class Melee extends ServerPlayer {
        float hp = 20.0F;

        @Override
        public boolean isInWater() {
            return this == submerged;
        }

        Melee() {
            super(null, null, null, null);
        }

        @Override
        public float getHealth() {
            return this.hp;
        }

        @Override
        public void setHealth(final float health) {
            this.hp = health;
        }

        @Override
        public void onEnterCombat() {
            EVENTS.add("enter");
        }

        @Override
        public void onLeaveCombat() {
            EVENTS.add("end " + this.getCombatTracker().getCombatDuration());
        }
    }

    static EntityType<?> entityType(String id) {
        return BuiltInRegistries.ENTITY_TYPE.getOrThrow(ResourceKey.create(Registries.ENTITY_TYPE, Identifier.parse(id))).value();
    }

    static Item item(String id) {
        return BuiltInRegistries.ITEM.getOrThrow(ResourceKey.create(Registries.ITEM, Identifier.parse(id))).value();
    }

    static Mob mob(VanillaBlockUpdateOracle.World level, String type, UUID uuid, JsonObject ent) throws Exception {
        Mob m = VanillaEnchantOracle.make(Mob.class);
        init(m, level, entityType(type), uuid);
        VanillaCombatOracle.setAny(m, "equipment", new EntityEquipment());
        VanillaCombatOracle.setAny(m, "attributes", new net.minecraft.world.entity.ai.attributes.AttributeMap(
            LivingEntity.createLivingAttributes().build()));
        VanillaCombatOracle.setAny(m, "activeEffects", new HashMap<Holder<net.minecraft.world.effect.MobEffect>,
            net.minecraft.world.effect.MobEffectInstance>());
        m.custom = ent.has("custom") && !ent.get("custom").isJsonNull() ? Component.literal(ent.get("custom").getAsString()) : null;
        return m;
    }

    static Melee player(VanillaBlockUpdateOracle.World level, UUID uuid, String name) throws Exception {
        Melee p = VanillaEnchantOracle.make(Melee.class);
        init(p, level, EntityTypes.PLAYER, uuid);
        VanillaCombatOracle.setAny(p, "gameProfile", new GameProfile(uuid, name));
        EntityEquipment equipment = new EntityEquipment();
        VanillaCombatOracle.setAny(p, "equipment", equipment);
        VanillaCombatOracle.setAny(p, "inventory", new Inventory(p, equipment));
        VanillaCombatOracle.setAny(p, "attributes", new net.minecraft.world.entity.ai.attributes.AttributeMap(
            Player.createAttributes().build()));
        VanillaCombatOracle.setAny(p, "activeEffects", new HashMap<Holder<net.minecraft.world.effect.MobEffect>,
            net.minecraft.world.effect.MobEffectInstance>());
        return p;
    }

    /** The fields every entity of the harness shares: type, level, identity, tick and fall state, the tracker. */
    static void init(LivingEntity e, VanillaBlockUpdateOracle.World level, EntityType<?> type, UUID uuid) throws Exception {
        VanillaCombatOracle.setAny(e, "type", type);
        VanillaCombatOracle.setAny(e, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaCombatOracle.setAny(e, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(e, "level", level);
        VanillaCombatOracle.setAny(e, "uuid", uuid);
        VanillaCombatOracle.setAny(e, "stringUUID", uuid.toString());
        VanillaCombatOracle.setAny(e, "tickCount", 0);
        VanillaCombatOracle.setAny(e, "fallDistance", 0.0D);
        VanillaCombatOracle.setAny(e, "lastClimbablePos", Optional.empty());
        VanillaCombatOracle.setAny(e, "fluidInteraction", new net.minecraft.world.entity.EntityFluidInteraction());
        VanillaCombatOracle.setAny(e, "combatTracker", new CombatTracker(e));
        e.setHealth(20.0F);
    }

    /** An entity from a case object: `kind` (player or mob), `type`, `uuid`, `name`, `custom`, `held`. */
    static Entity entity(VanillaBlockUpdateOracle.World level, JsonObject ent) throws Exception {
        UUID uuid = UUID.fromString(ent.get("uuid").getAsString());
        Entity e;
        if (ent.get("kind").getAsString().equals("player")) {
            e = player(level, uuid, ent.get("name").getAsString());
            if (ent.has("team") && !ent.get("team").isJsonNull()) {
                net.minecraft.world.scores.Scoreboard board = level.getScoreboard();
                board.addPlayerToTeam(ent.get("name").getAsString(), board.getPlayerTeam(ent.get("team").getAsString()));
            }
        } else {
            e = mob(level, ent.get("type").getAsString(), uuid, ent);
        }
        if (ent.has("held") && !ent.get("held").isJsonNull()) {
            JsonObject held = ent.getAsJsonObject("held");
            JsonObject enchants = new JsonObject();
            if (held.has("enchanted") && held.get("enchanted").getAsBoolean()) {
                enchants.addProperty("minecraft:sharpness", 1);
            }
            ItemStack stack = VanillaEnchantOracle.stack(item(held.get("item").getAsString()), enchants);
            if (held.has("custom") && !held.get("custom").isJsonNull()) {
                stack.set(DataComponents.CUSTOM_NAME, Component.literal(held.get("custom").getAsString()));
            }
            LivingEntity living = (LivingEntity) e;
            EntityEquipment equipment = (EntityEquipment) field(living, "equipment");
            equipment.set(EquipmentSlot.MAINHAND, stack);
            if (living instanceof Melee p) {
                p.getInventory().setItem(0, stack);
            }
        }
        return e;
    }

    static Object field(Object target, String name) throws Exception {
        for (Class<?> c = target.getClass(); c != null; c = c.getSuperclass()) {
            try {
                var f = c.getDeclaredField(name);
                f.setAccessible(true);
                return f.get(target);
            } catch (NoSuchFieldException e) {
                // Walk to the declaring superclass.
            }
        }
        throw new NoSuchFieldException(name);
    }

    /** The climbable block of a case's `climb` name. A method, not a table: `Blocks` needs `Bootstrap` first. */
    static BlockState climbState(String name) {
        return switch (name) {
            case "ladder" -> Blocks.LADDER.defaultBlockState();
            case "trapdoor" -> Blocks.OAK_TRAPDOOR.defaultBlockState();
            case "vines" -> Blocks.VINE.defaultBlockState();
            case "weeping_vines" -> Blocks.WEEPING_VINES.defaultBlockState();
            case "twisting_vines" -> Blocks.TWISTING_VINES.defaultBlockState();
            case "scaffolding" -> Blocks.SCAFFOLDING.defaultBlockState();
            case "other_climbable" -> Blocks.CAVE_VINES.defaultBlockState();
            default -> throw new IllegalArgumentException("unknown climb " + name);
        };
    }

    /** The last-climbable cell of the victim (a block the victim stands in), set per hit. */
    static final BlockPos CLIMB_POS = new BlockPos(0, 65, 0);

    /** `climb` names a climbable block at {@link #CLIMB_POS}, water, or no contact. */
    static void climb(VanillaBlockUpdateOracle.World level, Entity victim, JsonElement climb) throws Exception {
        boolean absent = climb == null || climb.isJsonNull();
        submerged = !absent && climb.getAsString().equals("water") ? victim : null;
        if (absent || submerged != null) {
            VanillaCombatOracle.setAny(victim, "lastClimbablePos", Optional.empty());
        } else {
            level.cells.put(CLIMB_POS, climbState(climb.getAsString()));
            VanillaCombatOracle.setAny(victim, "lastClimbablePos", Optional.of(CLIMB_POS));
        }
    }

    /**
     * The canonical component form, the same on both sides: `{"c": content, "s": style, "x": [siblings]}` with `s` and
     * `x` present only when non-empty. `c` is `{"text": s}` or `{"key": k, "args": [component or string]}`. `s` holds
     * `color` (TextColor.serialize), `italic` (true only), `click` and `hover` as `{"action", "value"}` (show_entity
     * has `id`, `uuid`, `name`; show_item has `id`), and `insertion`. Keys are sorted on output.
     */
    static Map<String, Object> canon(Component c) {
        Map<String, Object> out = new TreeMap<>();
        ComponentContents contents = c.getContents();
        Map<String, Object> content = new TreeMap<>();
        if (contents instanceof PlainTextContents plain) {
            content.put("text", plain.text());
        } else if (contents instanceof TranslatableContents tr) {
            content.put("key", tr.getKey());
            List<Object> args = new ArrayList<>();
            for (Object arg : tr.getArgs()) {
                args.add(arg instanceof Component ac ? canon(ac) : String.valueOf(arg));
            }
            content.put("args", args);
        } else {
            throw new IllegalStateException("unsupported component " + contents.getClass().getName());
        }
        out.put("c", content);
        Map<String, Object> style = new TreeMap<>();
        Style s = c.getStyle();
        if (s.getColor() != null) {
            style.put("color", s.getColor().serialize());
        }
        if (s.isItalic()) {
            style.put("italic", true);
        }
        ClickEvent click = s.getClickEvent();
        if (click instanceof ClickEvent.OpenUrl open) {
            style.put("click", action("open_url", open.uri().toString()));
        } else if (click instanceof ClickEvent.SuggestCommand suggest) {
            style.put("click", action("suggest_command", suggest.command()));
        } else if (click != null) {
            throw new IllegalStateException("unsupported click " + click);
        }
        HoverEvent hover = s.getHoverEvent();
        if (hover instanceof HoverEvent.ShowText text) {
            Map<String, Object> h = new TreeMap<>();
            h.put("action", "show_text");
            h.put("value", canon(text.value()));
            style.put("hover", h);
        } else if (hover instanceof HoverEvent.ShowEntity entity) {
            Map<String, Object> h = new TreeMap<>();
            h.put("action", "show_entity");
            h.put("id", BuiltInRegistries.ENTITY_TYPE.getKey(entity.entity().type).toString());
            h.put("uuid", entity.entity().uuid.toString());
            h.put("name", canon(entity.entity().name.orElseThrow()));
            style.put("hover", h);
        } else if (hover instanceof HoverEvent.ShowItem item) {
            Map<String, Object> h = new TreeMap<>();
            h.put("action", "show_item");
            h.put("id", BuiltInRegistries.ITEM.getKey(item.item().item().value()).toString());
            style.put("hover", h);
        } else if (hover != null) {
            throw new IllegalStateException("unsupported hover " + hover);
        }
        if (s.getInsertion() != null) {
            style.put("insertion", s.getInsertion());
        }
        if (!style.isEmpty()) {
            out.put("s", style);
        }
        if (!c.getSiblings().isEmpty()) {
            List<Object> siblings = new ArrayList<>();
            for (Component sibling : c.getSiblings()) {
                siblings.add(canon(sibling));
            }
            out.put("x", siblings);
        }
        return out;
    }

    static Map<String, Object> action(String action, String value) {
        Map<String, Object> m = new TreeMap<>();
        m.put("action", action);
        m.put("value", value);
        return m;
    }

    /** JSON with sorted keys (the maps are TreeMaps), no whitespace. */
    static String json(Object value) {
        if (value instanceof Map<?, ?> map) {
            StringBuilder b = new StringBuilder("{");
            boolean first = true;
            for (Map.Entry<?, ?> e : map.entrySet()) {
                if (!first) b.append(',');
                first = false;
                b.append(json(e.getKey())).append(':').append(json(e.getValue()));
            }
            return b.append('}').toString();
        }
        if (value instanceof List<?> list) {
            StringBuilder b = new StringBuilder("[");
            for (int i = 0; i < list.size(); i++) {
                if (i > 0) b.append(',');
                b.append(json(list.get(i)));
            }
            return b.append(']').toString();
        }
        if (value instanceof Boolean || value instanceof Number) {
            return String.valueOf(value);
        }
        String s = String.valueOf(value);
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    /** `TeamColor` of a legacy colour code (`PlayerTeam.setColor`, `PlayerTeam`). */
    static net.minecraft.world.scores.TeamColor teamColor(String code) {
        return switch (code) {
            case "c" -> net.minecraft.world.scores.TeamColor.RED;
            case "9" -> net.minecraft.world.scores.TeamColor.BLUE;
            case "a" -> net.minecraft.world.scores.TeamColor.GREEN;
            default -> throw new IllegalArgumentException("team colour " + code);
        };
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        EVENTS.clear();
        // The case's teams on a fresh scoreboard of the level: `Entity.getDisplayName` reads the team (`Player`).
        // World.getScoreboard is the level's ServerScoreboard; its team calls reach the stub server's player list and levels (set in main).
        level.scoreboard = new net.minecraft.server.ServerScoreboard(level.server);
        net.minecraft.world.scores.Scoreboard board = level.getScoreboard();
        if (c.has("teams")) {
            for (var team : c.getAsJsonObject("teams").entrySet()) {
                JsonObject style = team.getValue().getAsJsonObject();
                net.minecraft.world.scores.PlayerTeam playerTeam = board.addPlayerTeam(team.getKey());
                playerTeam.setPlayerPrefix(Component.literal(style.get("prefix").getAsString()));
                playerTeam.setPlayerSuffix(Component.literal(style.get("suffix").getAsString()));
                playerTeam.setColor(style.get("color").isJsonNull()
                    ? Optional.empty() : Optional.of(teamColor(style.get("color").getAsString())));
            }
        }
        JsonObject victimSpec = c.getAsJsonObject("victim");
        Entity victimEntity = entity(level, victimSpec);
        CombatTracker tracker = (CombatTracker) field(victimEntity, "combatTracker");
        StringBuilder out = new StringBuilder();
        for (JsonElement opElement : c.getAsJsonArray("ops")) {
            JsonObject op = opElement.getAsJsonObject();
            String kind = op.get("op").getAsString();
            int t = op.get("t").getAsInt();
            VanillaCombatOracle.setAny(victimEntity, "tickCount", t);
            switch (kind) {
                case "tick" -> {
                    // LivingEntity.tick (LivingEntity).
                    if (t % 20 == 0) {
                        tracker.recheckStatus();
                    }
                }
                case "hit" -> {
                    VanillaCombatOracle.setAny(victimEntity, "fallDistance", op.get("fall").getAsDouble());
                    climb(level, victimEntity, op.get("climb"));
                    Entity causing = op.has("causing") && !op.get("causing").isJsonNull()
                        ? entity(level, op.getAsJsonObject("causing")) : null;
                    Entity direct = op.has("direct") && !op.get("direct").isJsonNull()
                        ? entity(level, op.getAsJsonObject("direct")) : null;
                    Holder<net.minecraft.world.damagesource.DamageType> type =
                        VanillaCombatOracle.holder(op.get("type").getAsString());
                    DamageSource source = direct == null && causing == null
                        ? new DamageSource(type)
                        : new DamageSource(type, direct, causing);
                    tracker.recordDamage(source, (float) op.get("damage").getAsDouble());
                }
                case "death" -> {
                    Entity credit = op.has("kill_credit") && !op.get("kill_credit").isJsonNull()
                        ? entity(level, op.getAsJsonObject("kill_credit")) : null;
                    if (credit instanceof Player killer) {
                        ((LivingEntity) victimEntity).setLastHurtByPlayer(killer, t);
                    }
                    Component message = tracker.getDeathMessage();
                    out.append("msg ").append(json(canon(message))).append('\n');
                    ((LivingEntity) victimEntity).setHealth(0.0F);
                    tracker.recheckStatus();
                }
                default -> throw new IllegalArgumentException("unknown op " + kind);
            }
            for (String event : EVENTS) {
                out.append(event).append('\n');
            }
            EVENTS.clear();
        }
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        net.minecraft.SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        var allocator = Class.forName("sun.misc.Unsafe");
        var field = allocator.getDeclaredField("theUnsafe");
        field.setAccessible(true);
        VanillaEnchantOracle.unsafe = field.get(null);
        VanillaEnchantOracle.allocate = allocator.getMethod("allocateInstance", Class.class);
        ParityData.init();
        VanillaBlockUpdateOracle.World level = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.World.class);
        level.rng = RandomSource.create(4L);
        VanillaEnchantOracle.set(net.minecraft.world.level.Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        // MinecraftServer's own levels map (getAllLevels walks it; ServerScoreboard.updateTeamWaypoints calls that), with
        // the level under its dimension. The stub's getLevel override has its own field, unused here.
        VanillaEnchantOracle.set(net.minecraft.server.MinecraftServer.class, level.server, "levels",
            new java.util.LinkedHashMap<>(Map.of(level.dimension(), level)));
        VanillaBlockUpdateOracle.Server.players = new net.minecraft.server.players.PlayerList(level.server, null, null, null) {};
        level.log = new StringBuilder();
        level.cells = new HashMap<>();
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2])));
             var cases = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) cases::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.print(run(level, c));
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
