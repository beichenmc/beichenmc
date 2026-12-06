#!/usr/bin/env python3
"""Compare one vanilla random tick of the growth blocks, tick by tick, against beichen-world.

Each case puts one state of a growth block (crops, saplings, cactus and sugar cane, vines, kelp, bamboo, sweet
berry bushes, stems, mushrooms, chorus flowers) at the origin of a random neighbourhood and runs
`BlockState.randomTick` once through the oracle's `random` mode (`VanillaBlockUpdateOracle.java`, `random` case)
and through `beichen_world::behavior::random_tick` in the probe. The level seed, the time and the light come from
`--seed`, so a run is reproducible. States that are not randomly ticking do nothing on both sides; the probe reports
the same block changes and the same RNG fingerprint as the oracle.

    tools/parity/test_random_tick_parity.py --count 2000 --seed 7
    tools/parity/test_random_tick_parity.py --only sapling --count 300
"""
import random
try:
    from . import block_update_harness as h
except ImportError:
    import block_update_harness as h

GROWTH = [
    'wheat', 'carrots', 'potatoes', 'beetroots', 'nether_wart', 'torchflower_crop', 'pitcher_crop',
    'sweet_berry_bush', 'cactus', 'sugar_cane', 'cave_vines', 'cave_vines_plant', 'twisting_vines',
    'twisting_vines_plant', 'weeping_vines', 'weeping_vines_plant', 'kelp', 'kelp_plant', 'bamboo', 'bamboo_sapling',
    'oak_sapling', 'spruce_sapling', 'birch_sapling', 'jungle_sapling', 'acacia_sapling', 'dark_oak_sapling',
    'cherry_sapling', 'mangrove_propagule', 'pale_oak_sapling', 'melon_stem', 'pumpkin_stem', 'chorus_flower',
    'red_mushroom', 'brown_mushroom',
]

# Every other 26.3 block whose states report `random_tick` (`crates/data/assets/blocks.json`, the vanilla
# `isRandomlyTicking` column): leaves (decay), grass and mycelium spread, farmland, ice and snow, cocoa, vine,
# nylium, copper oxidation (chests, lanterns, bars, bulbs, chains, doors, grates, slabs, stairs, golem statues, lightning
# rods, full blocks), budding amethyst, dried ghast, turtle eggs, eyeblossoms and their pots, pointed dripstone, sulfur
# spikes, redstone ore, nether portals and poplar saplings. `lava` is a fluid tick (`fluid.rs`), not this probe's.
COVERAGE = [
    'cocoa', 'ice', 'snow', 'vine', 'farmland', 'grass_block', 'mycelium', 'crimson_nylium', 'warped_nylium',
    'budding_amethyst', 'dried_ghast', 'turtle_egg', 'open_eyeblossom', 'closed_eyeblossom',
    'potted_open_eyeblossom', 'potted_closed_eyeblossom', 'pointed_dripstone', 'sulfur_spike', 'redstone_ore',
    'deepslate_redstone_ore', 'nether_portal', 'poplar_sapling', 'oak_leaves', 'spruce_leaves', 'birch_leaves',
    'jungle_leaves', 'acacia_leaves', 'dark_oak_leaves', 'mangrove_leaves', 'cherry_leaves', 'pale_oak_leaves',
    'azalea_leaves', 'flowering_azalea_leaves', 'orange_poplar_leaves', 'red_poplar_leaves', 'yellow_poplar_leaves',
    'copper_block', 'exposed_copper', 'weathered_copper', 'cut_copper', 'exposed_cut_copper', 'weathered_cut_copper',
    'chiseled_copper', 'exposed_chiseled_copper', 'weathered_chiseled_copper', 'cut_copper_slab',
    'exposed_cut_copper_slab', 'weathered_cut_copper_slab', 'cut_copper_stairs', 'exposed_cut_copper_stairs',
    'weathered_cut_copper_stairs', 'copper_door', 'exposed_copper_door', 'weathered_copper_door', 'copper_trapdoor',
    'exposed_copper_trapdoor', 'weathered_copper_trapdoor', 'copper_bars', 'exposed_copper_bars',
    'weathered_copper_bars', 'copper_grate', 'exposed_copper_grate', 'weathered_copper_grate', 'copper_bulb',
    'exposed_copper_bulb', 'weathered_copper_bulb', 'copper_chain', 'exposed_copper_chain', 'weathered_copper_chain',
    'copper_chest', 'exposed_copper_chest', 'weathered_copper_chest', 'copper_golem_statue',
    'exposed_copper_golem_statue', 'weathered_copper_golem_statue', 'copper_lantern', 'exposed_copper_lantern',
    'weathered_copper_lantern', 'lightning_rod', 'exposed_lightning_rod', 'weathered_lightning_rod',
]


def growth_states(facts, only):
    names = [n for n in ('minecraft:' + g for g in GROWTH + COVERAGE) if n in facts.by_block and (not only or only in n)]
    if not names:
        raise SystemExit(f'no growth block matches --only {only!r}')
    return [index for name in names for index in facts.by_block[name]]


def cases(facts, count, seed, only):
    rng = random.Random(seed)
    pool = growth_states(facts, only)
    for n in range(count):
        state = pool[n % len(pool)]
        case = {**h.environment(rng), 'pos': [0, 0, 0], 'mode': 'random'}
        case['cells'] = facts.cells(rng, state)
        yield case


def main():
    parser = h.argument_parser(__doc__)
    parser.set_defaults(oracle='VanillaBlockUpdateOracle', probe='block_update')
    args = parser.parse_args()
    facts = h.load_facts()
    differing = h.execute('random-tick-parity', list(cases(facts, args.count, args.seed, args.only)), args, facts)
    h.finish(differing)


if __name__ == '__main__':
    main()
