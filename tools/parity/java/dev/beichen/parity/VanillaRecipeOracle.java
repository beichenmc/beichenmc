// Vanilla crafting, cooking, stonecutting and smithing results for the recipe differential harness
// (tools/parity/test_recipe_parity.py). Each case runs vanilla's own RecipeManager over the datapack recipes
// (RecipeMap.getRecipesFor, first match), then the recipe's assemble and, for crafting, getRemainingItems.
// The probe is `parity-probe recipe`; both print ParityData.canon of every stack, so outputs diff byte for byte.
package dev.beichen.parity;

import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;
import java.io.PrintWriter;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import net.minecraft.core.NonNullList;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.Identifier;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.alchemy.Potion;
import net.minecraft.world.item.alchemy.PotionContents;
import net.minecraft.world.item.component.DyedItemColor;
import net.minecraft.world.item.crafting.AbstractCookingRecipe;
import net.minecraft.world.item.crafting.CraftingInput;
import net.minecraft.world.item.crafting.CraftingRecipe;
import net.minecraft.world.item.crafting.RecipeHolder;
import net.minecraft.world.item.crafting.RecipeManager;
import net.minecraft.world.item.crafting.RecipeType;
import net.minecraft.world.item.crafting.SingleRecipeInput;
import net.minecraft.world.item.crafting.SmithingRecipeInput;
import net.minecraft.world.item.crafting.Recipe;

/**
 * One case per line: `{"op": ..., ...}`. Stacks are `{item, count?, damage?, repair_cost?, name?, enchants?, potion?, color?}`
 * (`VanillaEnchantOracle.build`, plus a potion id and a dyed colour); `null` is the empty slot.
 *
 * Ops:
 * <ul>
 * <li>`craft`: `w`, `h`, `slots` (row-major). Output `value result <canon> recipe <id|-> remainders <idx=canon ...|->`:
 *     `RecipeManager.getRecipeFor(CRAFTING)`, `assemble`, and `getRemainingItems` over the raw grid.</li>
 * <li>`cook`: `kind` (smelting, blasting, smoking, campfire), `item`. Output `value result <canon> recipe <id|-> time <n> xp <f32 bits>`.</li>
 * <li>`stonecut`: `item`. Output `value result <canon> recipe <id|->`.</li>
 * <li>`smith`: `template`, `base`, `addition`. Output `value result <canon> recipe <id|->`.</li>
 * </ul>
 * A vanilla throw prints `oracle error <message>`.
 */
public final class VanillaRecipeOracle {
    static RecipeManager recipes;

    /** A stack from a recipe case; `null` is the empty stack. */
    static ItemStack stack(JsonElement element) {
        if (element == null || element.isJsonNull()) return ItemStack.EMPTY;
        JsonObject o = element.getAsJsonObject();
        ItemStack s = VanillaEnchantOracle.build(o);
        if (o.has("potion")) {
            Potion potion = BuiltInRegistries.POTION.getValue(Identifier.parse(o.get("potion").getAsString()));
            int count = s.getCount();
            s = PotionContents.createItemStack(s.getItem(), BuiltInRegistries.POTION.wrapAsHolder(potion));
            s.setCount(count);
        }
        if (o.has("color")) s.set(DataComponents.DYED_COLOR, new DyedItemColor(o.get("color").getAsInt()));
        return s;
    }

    static String id(Optional<?> present, RecipeHolder<?> holder) {
        return holder == null ? "-" : holder.id().identifier().toString();
    }

    static String craft(JsonObject c) {
        int w = c.get("w").getAsInt();
        int h = c.get("h").getAsInt();
        List<ItemStack> items = new ArrayList<>();
        for (JsonElement e : c.getAsJsonArray("slots")) items.add(stack(e));
        CraftingInput input = CraftingInput.of(w, h, items);
        Optional<RecipeHolder<CraftingRecipe>> found = recipes.getRecipeFor(RecipeType.CRAFTING, input, null);
        if (found.isEmpty()) {
            return "value result - recipe - remainders -";
        }
        RecipeHolder<CraftingRecipe> holder = found.get();
        ItemStack result = holder.value().assemble(input);
        NonNullList<ItemStack> remaining = holder.value().getRemainingItems(input);
        List<String> rem = new ArrayList<>();
        for (int i = 0; i < remaining.size(); i++) {
            ItemStack r = remaining.get(i);
            if (!r.isEmpty()) rem.add(i + "=" + ParityData.canon(r));
        }
        return "value result " + ParityData.canon(result) + " recipe " + id(found, holder)
            + " remainders " + (rem.isEmpty() ? "-" : String.join(" ", rem));
    }

    static String cook(JsonObject c) {
        String kind = c.get("kind").getAsString();
        RecipeType<? extends AbstractCookingRecipe> type = switch (kind) {
            case "smelting" -> RecipeType.SMELTING;
            case "blasting" -> RecipeType.BLASTING;
            case "smoking" -> RecipeType.SMOKING;
            case "campfire" -> RecipeType.CAMPFIRE_COOKING;
            default -> throw new IllegalArgumentException(kind);
        };
        SingleRecipeInput input = new SingleRecipeInput(stack(c.get("item")));
        var found = recipes.getRecipeFor((RecipeType) type, input, null);
        if (found.isEmpty()) return "value result - recipe - time 0 xp 00000000";
        RecipeHolder<?> holder = (RecipeHolder<?>) found.get();
        AbstractCookingRecipe recipe = (AbstractCookingRecipe) holder.value();
        ItemStack result = ((Recipe) recipe).assemble(input);
        return "value result " + ParityData.canon(result) + " recipe " + id(found, holder)
            + " time " + recipe.cookingTime() + " xp " + String.format("%08x", Float.floatToRawIntBits(recipe.experience()));
    }

    static String stonecut(JsonObject c) {
        SingleRecipeInput input = new SingleRecipeInput(stack(c.get("item")));
        var found = recipes.getRecipeFor(RecipeType.STONECUTTING, input, null);
        if (found.isEmpty()) return "value result - recipe -";
        RecipeHolder<?> holder = found.get();
        ItemStack result = ((Recipe) holder.value()).assemble(input);
        return "value result " + ParityData.canon(result) + " recipe " + id(found, holder);
    }

    static String smith(JsonObject c) {
        SmithingRecipeInput input = new SmithingRecipeInput(stack(c.get("template")), stack(c.get("base")), stack(c.get("addition")));
        var found = recipes.getRecipeFor(RecipeType.SMITHING, input, null);
        if (found.isEmpty()) return "value result - recipe -";
        RecipeHolder<?> holder = found.get();
        ItemStack result = ((Recipe) holder.value()).assemble(input);
        return "value result " + ParityData.canon(result) + " recipe " + id(found, holder);
    }

    static String run(JsonObject c) {
        return switch (c.get("op").getAsString()) {
            case "craft" -> craft(c);
            case "cook" -> cook(c);
            case "stonecut" -> stonecut(c);
            case "smith" -> smith(c);
            default -> throw new IllegalArgumentException(c.get("op").getAsString());
        };
    }

    public static void main(String[] args) throws Exception {
        ParityData.init();
        // The recipes are the datapack's Registries.RECIPE entries, loaded with the world registries; the
        // RecipeManager indexes them by type, as MinecraftServer does after reload.
        recipes = new RecipeManager(ParityData.lookup);
        recipes.finalizeRecipeLoading(FeatureFlags.DEFAULT_FLAGS);
        try (var out = new PrintWriter(Files.newBufferedWriter(Path.of(args[2]))); var lines = Files.lines(Path.of(args[1]))) {
            int index = 0;
            for (var line : (Iterable<String>) lines::iterator) {
                if (line.isBlank()) continue;
                JsonObject c = JsonParser.parseString(line).getAsJsonObject();
                out.println("case " + index++);
                try {
                    out.println(run(c));
                } catch (Throwable e) {
                    out.println("oracle error " + e + (e.getStackTrace().length > 0 ? " at " + e.getStackTrace()[0] : ""));
                }
            }
        }
    }
}
