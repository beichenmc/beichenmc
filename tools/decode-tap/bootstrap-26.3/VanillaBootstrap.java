// Vanilla registry bootstrap for the decode tap when it decodes a 26.3+ tree.
//
// tools/extractor/VanillaBootstrap.java is the shared bootstrap the extractor and the tap use for the
// ACTIVE tree (26.2 today), and it cannot compile against 26.3: ServerPacksSource.createVanillaPackSource()
// now returns a VanillaPackResources that is no longer a PackResources, RegistryLayer.WORLDGEN became
// RegistryLayer.WORLD, RegistryDataLoader.WORLDGEN_REGISTRIES became WORLD_REGISTRIES, and
// LootDataType lost codec() (the reloadable registries load through RegistryDataLoader like the rest).
// This file is that same pipeline written against the 26.3 API; run.sh compiles it instead of the
// extractor copy when the selected tree is 26.3+. Same class name and entry point, so DecodeTap.java is
// version-agnostic.
//
// Pipeline: WorldLoader (pack repository -> static tags -> world registries
// -> dimension registries -> reloadable registries) plus the component/tag application at
// WorldLoader, minus recipes/advancements-before-play concerns.
import com.mojang.serialization.JsonOps;
import java.util.List;
import java.util.stream.Stream;
import net.minecraft.SharedConstants;
import net.minecraft.core.HolderLookup;
import net.minecraft.core.LayeredRegistryAccess;
import net.minecraft.core.Registry;
import net.minecraft.core.RegistryAccess;
import net.minecraft.core.component.DataComponentInitializers;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;
import net.minecraft.server.RegistryLayer;
import net.minecraft.server.packs.PackResources;
import net.minecraft.server.packs.PackType;
import net.minecraft.server.packs.repository.PackRepository;
import net.minecraft.server.packs.repository.ServerPacksSource;
import net.minecraft.server.packs.resources.CloseableResourceManager;
import net.minecraft.server.packs.resources.MultiPackResourceManager;
import net.minecraft.tags.TagLoader;
import net.minecraft.util.Util;

public final class VanillaBootstrap {
   private VanillaBootstrap() {
   }

   public static LayeredRegistryAccess<RegistryLayer> load() {
      SharedConstants.tryDetectVersion();   // net.minecraft.SharedConstants
      Bootstrap.bootStrap();                // Bootstrap

      // The vanilla data pack, opened the way WorldLoader.PackConfig.createResourceManager does: 26.3's
      // VanillaPackResources is a metadata holder (asResourcesSupplier()), not a PackResources itself.
      PackRepository repository = ServerPacksSource.createVanillaTrustedRepository();
      repository.reload();
      repository.setSelected(List.of("vanilla"));
      List<PackResources> packs = repository.openAllSelected();
      CloseableResourceManager resources = new MultiPackResourceManager(PackType.SERVER_DATA, packs);

      LayeredRegistryAccess<RegistryLayer> layers = RegistryLayer.createRegistryAccess();
      // STATIC-layer tag files (world loader step 1)
      List<Registry.PendingTags<?>> staticLayerTags = TagLoader.loadTagsForExistingRegistries(resources, layers.getLayer(RegistryLayer.STATIC));
      RegistryAccess.Frozen worldLoadContext = layers.getAccessForLoading(RegistryLayer.WORLD);
      List<HolderLookup.RegistryLookup<?>> worldContext = TagLoader.buildUpdatedLookups(worldLoadContext, staticLayerTags);
      // WORLD layer (data-driven worldgen and gameplay registries)
      RegistryAccess.Frozen world = RegistryDataLoader
         .load(resources, worldContext, RegistryDataLoader.WORLD_REGISTRIES, Util.backgroundExecutor())
         .join();
      // DIMENSIONS layer
      List<HolderLookup.RegistryLookup<?>> dimensionContext = Stream.concat(worldContext.stream(), world.listRegistries()).toList();
      RegistryAccess.Frozen dimensions = RegistryDataLoader
         .load(resources, dimensionContext, RegistryDataLoader.DIMENSION_REGISTRIES, Util.backgroundExecutor())
         .join();
      LayeredRegistryAccess<RegistryLayer> full = layers.replaceFrom(RegistryLayer.WORLD, world, dimensions);

      // RELOADABLE layer: loot tables, predicates, item modifiers, slot sources and the context
      // number providers (ReloadableServerRegistries.reload). Loot validation is skipped: this JVM only
      // decodes packets, and validation problems would not change a single wire byte.
      List<HolderLookup.RegistryLookup<?>> reloadContext = TagLoader.buildUpdatedLookups(
         full.getAccessForLoading(RegistryLayer.RELOADABLE), staticLayerTags
      );
      RegistryAccess.Frozen reloadable = RegistryDataLoader
         .load(resources, reloadContext, RegistryDataLoader.RELOADABLE_REGISTRIES, Util.backgroundExecutor())
         .join();
      LayeredRegistryAccess<RegistryLayer> fullLayers = full.replaceFrom(RegistryLayer.RELOADABLE, reloadable);

      // vanilla: lookupWithUpdatedTags = concatenateLookups(contextWithTags, reloadable layer)
      HolderLookup.Provider lookupWithUpdatedTags = HolderLookup.Provider.create(
         Stream.concat(reloadContext.stream(), fullLayers.getLayer(RegistryLayer.RELOADABLE).listRegistries())
      );
      // Built but applied only after, exactly like updateComponentsAndStaticRegistryTags()
      List<DataComponentInitializers.PendingComponents<?>> pendingComponents = BuiltInRegistries.DATA_COMPONENT_INITIALIZERS
         .build(lookupWithUpdatedTags);
      staticLayerTags.forEach(Registry.PendingTags::apply);
      pendingComponents.forEach(DataComponentInitializers.PendingComponents::apply);
      return fullLayers;
   }
}
