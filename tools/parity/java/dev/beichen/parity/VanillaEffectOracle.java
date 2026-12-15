// Mob-effect state for the effect differential harness (tools/parity/test_effect_parity.py). Each case builds a
// zombie (undead: heal and harm invert) or a survival player on the headless ServerLevel of VanillaBlockUpdateOracle
// and runs vanilla's own effect code on it:
// - `add`: LivingEntity.addEffect (canBeAffected, MobEffectInstance.update merging, onEffectStarted).
// - `tick`: LivingEntity.tickEffects, statement by statement, with the invulnerability window counted down first
//   (LivingEntity). Effects tick in registry-id order: vanilla iterates a HashMap keyed by
//   identity-hashed holders, so its order is not stable from run to run and the harness does not test it.
// - `consume`: Consumable.onConsume's listeners (food) and onConsumeEffects, from the item's real components.
// - `totem`: checkTotemDeathProtection (setHealth(1), then DeathProtection.applyEffects).
// - `drink`: PotionContents.applyToLivingEntity with a duration scale.
// - `splash`: ThrownSplashPotion.onHitAsPotion's distance scale and per-effect application, statement by statement.
// Entities are allocated without constructors (VanillaEnchantOracle.make); their entity data, attributes, passengers,
// combat tracker and food data are set by reflection. hurtServer keeps vanilla's invulnerability window and calls the
// real actuallyHurt (armour, magic, absorption). Sounds, knockback, stats and game events are not in the state.
package dev.beichen.parity;

import com.google.common.collect.ImmutableList;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Optional;
import net.minecraft.core.Holder;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.core.registries.Registries;
import net.minecraft.resources.Identifier;
import net.minecraft.resources.ResourceKey;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.level.ServerLevel;
import net.minecraft.server.level.ServerPlayer;
import net.minecraft.stats.Stat;
import net.minecraft.tags.DamageTypeTags;
import net.minecraft.util.RandomSource;
import net.minecraft.world.damagesource.CombatTracker;
import net.minecraft.world.damagesource.DamageSource;
import net.minecraft.world.effect.MobEffect;
import net.minecraft.world.effect.MobEffectInstance;
import net.minecraft.world.effect.MobEffects;
import net.minecraft.world.entity.Entity;
import net.minecraft.world.entity.EntityEquipment;
import net.minecraft.world.entity.EntityTypes;
import net.minecraft.world.entity.LivingEntity;
import net.minecraft.world.entity.ai.attributes.AttributeMap;
import net.minecraft.world.entity.monster.zombie.Zombie;
import net.minecraft.world.entity.player.Abilities;
import net.minecraft.world.entity.player.Player;
import net.minecraft.world.food.FoodData;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.Items;
import net.minecraft.world.item.alchemy.PotionContents;
import net.minecraft.world.item.component.Consumable;
import net.minecraft.world.item.component.ConsumableListener;
import net.minecraft.world.item.component.DeathProtection;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.Vec3;

public final class VanillaEffectOracle {
    /** A zombie: undead, so healing and harm invert (`#inverted_healing_and_harm`). */
    static final class Victim extends Zombie {
        /** Health is held here: the synced data needs the base ids Entity's constructor defines. */
        float hp;

        @Override
        public float getHealth() {
            return this.hp;
        }

        @Override
        public void setHealth(final float health) {
            this.hp = Math.clamp(health, 0.0F, this.getMaxHealth());
        }
        Victim() {
            super(null, null);
        }

        void tickEffects(ServerLevel level) {
            // LivingEntity.baseTick's counters (LivingEntity), then tickEffects (LivingEntity).
            if (this.hurtTime > 0) {
                this.hurtTime--;
            }
            if (this.damageCooldownTime > 0) {
                this.damageCooldownTime--;
            }
            List<Holder<MobEffect>> keys = new ArrayList<>(this.getActiveEffectsMap().keySet());
            keys.sort(Comparator.comparingInt(k -> BuiltInRegistries.MOB_EFFECT.getId(k.value())));
            for (Holder<MobEffect> key : keys) {
                MobEffectInstance effect = this.getActiveEffectsMap().get(key);
                if (effect == null) {
                    continue;
                }
                if (!effect.tickServer(level, this, () -> this.onEffectUpdated(effect, true, null))) {
                    this.getActiveEffectsMap().remove(key);
                    this.onEffectsRemoved(List.of(effect));
                } else if (effect.getDuration() % 600 == 0) {
                    this.onEffectUpdated(effect, false, null);
                }
            }
        }

        @Override
        public boolean hurtServer(final ServerLevel level, final DamageSource source, float damage) {
            // LivingEntity.hurtServer (LivingEntity): the early-outs, the invulnerability window and
            // actuallyHurt. The shield, helmet and freeze branches are not reached by the effect cases.
            if (this.isInvulnerableTo(level, source) || this.isDeadOrDying()) {
                return false;
            }
            if (source.is(DamageTypeTags.IS_FIRE) && this.hasEffect(MobEffects.FIRE_RESISTANCE)) {
                return false;
            }
            if (damage < 0.0F) {
                damage = 0.0F;
            }
            if (Float.isNaN(damage) || Float.isInfinite(damage)) {
                damage = 3.4028235E38F;
            }
            if (this.damageCooldownTime > 10.0F && !source.is(DamageTypeTags.BYPASSES_COOLDOWN)) {
                if (damage <= this.lastHurt) {
                    return false;
                }
                this.actuallyHurt(level, source, damage - this.lastHurt);
                this.lastHurt = damage;
            } else {
                this.lastHurt = damage;
                this.damageCooldownTime = 20;
                this.actuallyHurt(level, source, damage);
                this.hurtDuration = 10;
                this.hurtTime = this.hurtDuration;
            }
            return true;
        }
    }

    /** A survival player, its client loaded and its abilities at the defaults. */
    static final class Melee extends ServerPlayer {
        /** Health is held here: the synced data needs the base ids Entity's constructor defines. */
        float hp;
        /** Absorption is held here too: Player reads it from synced data (Player). */
        float abs;

        @Override
        public float getAbsorptionAmount() {
            return this.abs;
        }

        @Override
        protected void internalSetAbsorptionAmount(final float amount) {
            this.abs = amount;
        }

        /** LivingEntity.onEffectAdded / onEffectUpdated / onEffectsRemoved (LivingEntity) with the
         *  attribute changes they make, without ServerPlayer's advancement triggers (they need a PlayerAdvancements). */
        @Override
        protected void onEffectAdded(final MobEffectInstance effect, final Entity source) {
            effect.getEffect().value().addAttributeModifiers(this.getAttributes(), effect.getAmplifier());
            this.sendEffectToPassengers(effect);
        }

        @Override
        protected void onEffectUpdated(final MobEffectInstance effect, final boolean doRefreshAttributes, final Entity source) {
            if (doRefreshAttributes) {
                effect.getEffect().value().removeAttributeModifiers(this.getAttributes());
                effect.getEffect().value().addAttributeModifiers(this.getAttributes(), effect.getAmplifier());
                this.refreshDirtyAttributes();
            }
            this.sendEffectToPassengers(effect);
        }

        @Override
        protected void onEffectsRemoved(final java.util.Collection<MobEffectInstance> effects) {
            for (MobEffectInstance effect : effects) {
                effect.getEffect().value().removeAttributeModifiers(this.getAttributes());
            }
            this.refreshDirtyAttributes();
        }

        void refreshDirtyAttributes() {
            java.util.Set<net.minecraft.world.entity.ai.attributes.AttributeInstance> dirty = this.getAttributes().getAttributesToUpdate();
            for (net.minecraft.world.entity.ai.attributes.AttributeInstance changed : dirty) {
                this.onAttributeUpdated(changed.getAttribute());
            }
            dirty.clear();
        }

        @Override
        public float getHealth() {
            return this.hp;
        }

        @Override
        public void setHealth(final float health) {
            this.hp = Math.clamp(health, 0.0F, this.getMaxHealth());
        }
        Melee() {
            super(null, null, null, null);
        }

        void tickEffects(ServerLevel level) {
            if (this.hurtTime > 0) {
                this.hurtTime--;
            }
            if (this.damageCooldownTime > 0) {
                this.damageCooldownTime--;
            }
            List<Holder<MobEffect>> keys = new ArrayList<>(this.getActiveEffectsMap().keySet());
            keys.sort(Comparator.comparingInt(k -> BuiltInRegistries.MOB_EFFECT.getId(k.value())));
            for (Holder<MobEffect> key : keys) {
                MobEffectInstance effect = this.getActiveEffectsMap().get(key);
                if (effect == null) {
                    continue;
                }
                if (!effect.tickServer(level, this, () -> this.onEffectUpdated(effect, true, null))) {
                    this.getActiveEffectsMap().remove(key);
                    this.onEffectsRemoved(List.of(effect));
                } else if (effect.getDuration() % 600 == 0) {
                    this.onEffectUpdated(effect, false, null);
                }
            }
        }

        @Override
        public boolean isInvulnerableTo(final ServerLevel level, final DamageSource source) {
            return this.isInvulnerableToBase(source);
        }

        @Override
        public void awardStat(final Stat<?> stat, final int count) {
        }

        @Override
        public boolean hurtServer(final ServerLevel level, final DamageSource source, float damage) {
            // Player.hurtServer's invulnerable branch is off (survival), so the body is LivingEntity.hurtServer's.
            if (this.isInvulnerableTo(level, source) || this.isDeadOrDying()) {
                return false;
            }
            if (source.is(DamageTypeTags.IS_FIRE) && this.hasEffect(MobEffects.FIRE_RESISTANCE)) {
                return false;
            }
            if (damage < 0.0F) {
                damage = 0.0F;
            }
            if (Float.isNaN(damage) || Float.isInfinite(damage)) {
                damage = 3.4028235E38F;
            }
            if (this.damageCooldownTime > 10.0F && !source.is(DamageTypeTags.BYPASSES_COOLDOWN)) {
                if (damage <= this.lastHurt) {
                    return false;
                }
                this.actuallyHurt(level, source, damage - this.lastHurt);
                this.lastHurt = damage;
            } else {
                this.lastHurt = damage;
                this.damageCooldownTime = 20;
                this.actuallyHurt(level, source, damage);
                this.hurtDuration = 10;
                this.hurtTime = this.hurtDuration;
            }
            return true;
        }
    }

    /** A connection whose packets go nowhere: the packets (effect sync to the client) are not part of the state. */
    static final class Sink extends net.minecraft.server.network.ServerGamePacketListenerImpl {
        Sink() {
            super(null, null, null, null);
        }

        @Override
        public void send(final net.minecraft.network.protocol.Packet<?> packet) {
        }
    }

    static void init(LivingEntity e, VanillaBlockUpdateOracle.World level, boolean player) throws Exception {
        VanillaCombatOracle.setAny(e, "type", player ? EntityTypes.PLAYER : EntityTypes.ZOMBIE);
        VanillaCombatOracle.setAny(e, "position", new Vec3(0.5, 64.0, 0.5));
        VanillaCombatOracle.setAny(e, "random", RandomSource.create(1L));
        VanillaCombatOracle.setAny(e, "level", level);
        VanillaCombatOracle.setAny(e, "fluidInteraction", new net.minecraft.world.entity.EntityFluidInteraction());
        VanillaCombatOracle.setAny(e, "attributes", new AttributeMap(
            player ? Player.createAttributes().build() : LivingEntity.createLivingAttributes().build()));
        VanillaCombatOracle.setAny(e, "activeEffects", new HashMap<Holder<MobEffect>, MobEffectInstance>());
        VanillaCombatOracle.setAny(e, "equipment", new EntityEquipment());
        VanillaCombatOracle.setAny(e, "passengers", ImmutableList.of());
        VanillaCombatOracle.setAny(e, "id", 1);
        VanillaCombatOracle.setAny(e, "lastClimbablePos", Optional.empty());
        if (player) {
            VanillaCombatOracle.setAny(e, "connection", VanillaEnchantOracle.make(Sink.class));
        }
        VanillaCombatOracle.setAny(e, "combatTracker", new CombatTracker(e));
        if (player) {
            VanillaCombatOracle.setAny(e, "foodData", new FoodData());
            VanillaCombatOracle.setAny(e, "abilities", new Abilities());
        }
        e.setHealth(20.0F);
    }

    static Holder<MobEffect> effectHolder(String name) {
        return BuiltInRegistries.MOB_EFFECT.getOrThrow(ResourceKey.create(Registries.MOB_EFFECT, Identifier.parse(name)));
    }

    static MobEffectInstance instance(JsonObject op) {
        return new MobEffectInstance(effectHolder(op.get("effect").getAsString()), op.get("duration").getAsInt(),
            op.get("amp").getAsInt(), op.get("ambient").getAsBoolean(), op.get("visible").getAsBoolean(),
            op.get("icon").getAsBoolean());
    }

    static AABB box(JsonArray a) {
        return new AABB(a.get(0).getAsDouble(), a.get(1).getAsDouble(), a.get(2).getAsDouble(),
            a.get(3).getAsDouble(), a.get(4).getAsDouble(), a.get(5).getAsDouble());
    }

    /** `name:amp:duration:ambient:visible:icon`, then `^amp:...` for each hidden instance, head first. */
    static String effectText(MobEffectInstance i) throws Exception {
        StringBuilder sb = new StringBuilder();
        sb.append(BuiltInRegistries.MOB_EFFECT.getKey(i.getEffect().value()).getPath()).append(':').append(detail(i));
        Object hidden = VanillaEnchantOracle.field(MobEffectInstance.class, i, "hiddenEffect");
        while (hidden != null) {
            sb.append('^').append(detail((MobEffectInstance) hidden));
            hidden = VanillaEnchantOracle.field(MobEffectInstance.class, hidden, "hiddenEffect");
        }
        return sb.toString();
    }

    static String detail(MobEffectInstance i) {
        return i.getAmplifier() + ":" + i.getDuration() + ":" + (i.isAmbient() ? 1 : 0) + ":" + (i.isVisible() ? 1 : 0)
            + ":" + (i.showIcon() ? 1 : 0);
    }

    static String state(LivingEntity e, boolean player) throws Exception {
        StringBuilder sb = new StringBuilder("state h=").append(VanillaCombatOracle.hex(e.getHealth()))
            .append(" abs=").append(VanillaCombatOracle.hex(e.getAbsorptionAmount()))
            .append(" maxhp=").append(VanillaCombatOracle.hex(e.getMaxHealth()))
            .append(" maxabs=").append(VanillaCombatOracle.hex(e.getMaxAbsorption()));
        if (player) {
            FoodData f = ((Player) e).getFoodData();
            sb.append(" food=").append(f.getFoodLevel())
                .append(" sat=").append(VanillaCombatOracle.hex(f.getSaturationLevel()))
                .append(" exh=").append(VanillaCombatOracle.hex((Float) VanillaEnchantOracle.field(FoodData.class, f, "exhaustionLevel")));
        }
        List<MobEffectInstance> list = new ArrayList<>(e.getActiveEffectsMap().values());
        list.sort(Comparator.comparingInt(i -> BuiltInRegistries.MOB_EFFECT.getId(i.getEffect().value())));
        sb.append(" fx=[");
        for (MobEffectInstance i : list) {
            sb.append(effectText(i)).append(';');
        }
        return sb.append(']').toString();
    }

    static String run(VanillaBlockUpdateOracle.World level, JsonObject c) throws Exception {
        boolean player = c.get("kind").getAsString().equals("player");
        Victim v = null;
        Melee p = null;
        LivingEntity e;
        if (player) {
            p = VanillaEnchantOracle.make(Melee.class);
            e = p;
        } else {
            v = VanillaEnchantOracle.make(Victim.class);
            e = v;
        }
        init(e, level, player);
        if (player) {
            FoodData f = p.getFoodData();
            f.setFoodLevel(c.get("food").getAsInt());
            f.setSaturation(c.get("saturation").getAsFloat());
            f.addExhaustion(c.get("exhaustion").getAsFloat());
        }
        if (c.has("health")) {
            e.setHealth(c.get("health").getAsFloat());
        }
        List<String> lines = new ArrayList<>();
        int index = 0;
        int tickIndex = 0;
        for (JsonElement element : c.getAsJsonArray("ops")) {
            JsonObject op = element.getAsJsonObject();
            String name = op.get("op").getAsString();
            lines.add("op " + index++ + " " + name);
            switch (name) {
                case "add" -> {
                    e.addEffect(instance(op), null);
                    lines.add(state(e, player));
                }
                case "tick" -> {
                    for (int t = op.get("n").getAsInt(); t > 0; t--) {
                        VanillaCombatOracle.setAny(e, "tickCount", tickIndex++);
                        if (player) {
                            p.tickEffects(level);
                        } else {
                            v.tickEffects(level);
                        }
                        lines.add(state(e, player));
                    }
                }
                case "consume" -> {
                    Item item = BuiltInRegistries.ITEM.getValue(Identifier.parse(op.get("item").getAsString()));
                    ItemStack stack = new ItemStack(item);
                    Consumable consumable = stack.get(DataComponents.CONSUMABLE);
                    final LivingEntity user = e;
                    final ServerLevel lvl = level;
                    stack.getAllOfType(ConsumableListener.class).forEach(l -> l.onConsume(lvl, user, stack, consumable));
                    consumable.onConsumeEffects().forEach(a -> a.apply(lvl, stack, user));
                    lines.add(state(e, player));
                }
                case "totem" -> {
                    ItemStack stack = new ItemStack(Items.TOTEM_OF_UNDYING);
                    e.setHealth(1.0F);
                    DeathProtection protection = stack.get(DataComponents.DEATH_PROTECTION);
                    protection.applyEffects(stack, e);
                    lines.add(state(e, player));
                }
                case "drink" -> {
                    List<MobEffectInstance> list = new ArrayList<>();
                    for (JsonElement x : op.getAsJsonArray("effects")) {
                        list.add(instance(x.getAsJsonObject()));
                    }
                    PotionContents contents = new PotionContents(Optional.empty(), Optional.empty(), list, Optional.empty());
                    contents.applyToLivingEntity(e, op.get("scale").getAsFloat());
                    lines.add(state(e, player));
                }
                case "splash" -> {
                    // ThrownSplashPotion.onHitAsPotion (ThrownSplashPotion) for one entity: the projectile
                    // is always the source (so instant damage is indirect magic), and the owner is none.
                    AABB potion = box(op.getAsJsonArray("box"));
                    AABB target = box(op.getAsJsonArray("entity"));
                    double margin = op.get("margin").getAsDouble();
                    float durationScale = op.get("duration_scale").getAsFloat();
                    double dist = potion.distanceToSqr(target.inflate(margin));
                    if (dist < 16.0) {
                        double scale = 1.0 - Math.sqrt(dist) / 4.0;
                        for (JsonElement x : op.getAsJsonArray("effects")) {
                            MobEffectInstance inst = instance(x.getAsJsonObject());
                            if (inst.getEffect().value().isInstantaneous()) {
                                inst.getEffect().value().applyInstantaneousEffect(level, e, null, e, inst.getAmplifier(), scale);
                            } else {
                                int duration = inst.mapDuration(d -> (int) (scale * d * durationScale + 0.5));
                                MobEffectInstance n = new MobEffectInstance(inst.getEffect(), duration, inst.getAmplifier(),
                                    inst.isAmbient(), inst.isVisible());
                                if (!n.endsWithin(20)) {
                                    e.addEffect(n, e);
                                }
                            }
                        }
                    }
                    lines.add(state(e, player));
                }
                default -> throw new IllegalArgumentException("op " + name);
            }
        }
        return String.join("\n", lines);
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
        VanillaEnchantOracle.set(net.minecraft.world.level.Level.class, level, "random", level.rng);
        level.server = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Server.class);
        level.server.loot = VanillaEnchantOracle.make(VanillaBlockUpdateOracle.Loot.class);
        level.log = new StringBuilder();
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var cases = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) cases::iterator) {
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(level, c));
                } catch (Throwable t) {
                    Throwable root = t instanceof java.lang.reflect.InvocationTargetException && t.getCause() != null ? t.getCause() : t;
                    out.println("oracle error " + root + (root.getStackTrace().length > 0 ? " at " + root.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
