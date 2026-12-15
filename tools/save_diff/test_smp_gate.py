"""SMP round-trip edge cases over the same typed records produced by anvil_dump."""
import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parent))
from smp_gate import Gate, fx, smp_delta, sd


def entity_chunk(x, *entities, dimension='overworld'):
    rel = f'dimensions/minecraft/{dimension}/entities/r.{x // 32}.0.mca'
    return {'file': rel, 'key': [rel, x % 32], 'pos': [x, 0],
            'values': {'Position': ['I', [x, 0]], 'DataVersion': None, 'Entities': entities}}


def chest(count, custom):
    x, y, z = fx.BE_POS['chest']
    return {'values': {'block_entities': [{'x': x, 'y': y, 'z': z, 'id': 'minecraft:chest',
             'Items': [{'Slot': ['b', 0], 'id': 'minecraft:diamond', 'count': count}],
             'custom': custom}]}}


class SaveGateTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.gate = Gate(SimpleNamespace(scratch=tmp.name, ticks=1000))
        self.mob = {'id': 'minecraft:wolf', 'UUID': ['I', [1, -2, 3, 4]],
                    'Owner': ['I', [-9, 0, 0, 1]], 'custom': {'Age': 7}}

    def compare(self, a, b):
        files = []
        with contextlib.redirect_stdout(io.StringIO()):
            for phase, rec in [('b1', a), ('b2', b)]:
                file = self.gate.scratch / f'{phase}.jsonl'
                file.write_text('{"__dump__":1}\n' + json.dumps(rec) + '\n')
                files.append(file)
                index = self.gate.entity_index[phase] = {}
                self.gate.index_entities(phase, index, json.loads(json.dumps(rec)))
            self.gate.diff_hops('b1_b2', *files, 'b1_b2', interacted=False)
        return [row['detail'] for row in self.gate.report['failures']]

    def test_attribute_order_is_not_a_loss_but_changed_values_are(self):
        armor = {"id": "minecraft:armor", "base": ["d", 5]}
        speed = {"id": "minecraft:movement_speed", "base": ["d", 1]}
        old = {**self.mob, "attributes": [armor, speed]}
        new = {**old, "attributes": [speed, armor]}
        self.assertEqual(self.compare(entity_chunk(0, old), entity_chunk(0, new)), [])
        new["attributes"][0] = {**speed, "base": ["d", 2]}
        self.assertTrue(any("attributes" in e for e in self.compare(entity_chunk(0, old), entity_chunk(0, new))))
        self.assertFalse(smp_delta.same_attributes([armor, speed], [armor, armor]))

    def test_cooldown_preserves_every_other_brain_field(self):
        def mob(value, marker=10):
            return {'id': 'minecraft:nautilus', 'Brain': {'memories': {
                'minecraft:attack_target_cooldown': {'value': value, 'custom': marker},
                'pack:other': {'value': 2}}}}
        old = mob(100)
        self.assertTrue(smp_delta.entity_drift('Brain', old, mob(80), 20))
        for bad in [mob(79), mob(81, 11), mob(101), mob(0)]:
            self.assertFalse(smp_delta.entity_drift('Brain', old, bad, 20))
        new = mob(80)
        del new['Brain']['memories']['pack:other']
        self.assertFalse(smp_delta.entity_drift('Brain', old, new, 20))
        path = 'data/minecraft/wandering_trader.dat'
        self.assertTrue(smp_delta.equivalent(path, 'data/spawn_delay', 500, 300, 200))
        self.assertFalse(smp_delta.equivalent(path, 'data/spawn_delay', 500, 0, 200))
        self.assertFalse(smp_delta.equivalent(path, 'data/spawn_chance', 50, 25, 200))

    def test_clock_drift_cannot_mask_resets_or_nested_loss(self):
        self.assertTrue(smp_delta.advances(50, 75, 25))
        self.assertFalse(smp_delta.advances(50, 76, 25))
        self.assertFalse(smp_delta.advances(50, 0, 1000))
        bee = {"ticks_in_hive": 40, "entity_data": {"custom": 9}}
        hive = {"id": "minecraft:beehive", "x": 1, "y": 2, "z": 3, "bees": [bee]}
        new = {**hive, "bees": [{**bee, "ticks_in_hive": 60}]}
        self.assertTrue(smp_delta.same_block_entities([hive], [new], 20))
        new["bees"][0]["entity_data"] = {}
        self.assertFalse(smp_delta.same_block_entities([hive], [new], 20))

    def test_recipe_set_keeps_multiplicity_and_ignores_only_order(self):
        player = "players/data/test.dat"
        def equivalent(new):
            return smp_delta.equivalent(player, "recipeBook/recipes", ["a", "b"], new, 10)
        self.assertTrue(equivalent(["b", "a"]))
        self.assertFalse(equivalent(["a", "a"]))
        self.assertFalse(equivalent(["a", "b", "b"]))
        self.assertFalse(smp_delta.equivalent(player, "custom/recipes", ["a", "b"], ["b", "a"], 10))

    def test_sparse_sky_requires_identical_nibbles_and_all_other_tags(self):
        air = {'block_states': {'palette': ['minecraft:air']}}
        def section(y, data):
            return {**air, 'Y': ['b', y], 'SkyLight': ['B', data]}
        plane = [-1, -2, -19, 3] * 32
        top = section(2, plane + [0] * 1920)
        old = [section(0, plane * 16), section(1, plane * 16), top]
        sparse = [{**air, 'Y': ['b', 0]}, {**air, 'Y': ['b', 1]}, top]
        self.assertTrue(smp_delta.same_sparse_sky(old, sparse))
        self.assertTrue(smp_delta.same_sparse_sky(sparse, old))
        self.assertTrue(smp_delta.same_sparse_sky([section(0, [-1] * 2048)], sparse[:1]))
        self.assertFalse(smp_delta.same_sparse_sky(old[:2], sparse[:2]))
        for patch in [{'custom': 1}, {'BlockLight': ['B', [0] * 2048]}, {'Y': ['b', -1]}]:
            self.assertFalse(smp_delta.same_sparse_sky(old, [{**sparse[0], **patch}, *sparse[1:]]))
        old[0]['SkyLight'][1][-1] ^= 1
        self.assertFalse(smp_delta.same_sparse_sky(old, sparse))
        old[0]['SkyLight'][1].pop()
        self.assertFalse(smp_delta.same_sparse_sky(old, sparse))
        self.assertFalse(smp_delta.same_sparse_sky(old[1:], sparse))

    def test_heightmap_requires_the_whole_column_delta_and_unchanged_padding(self):
        old = ["L", [0] * 37]
        old[1][0] = 127
        new = ["L", old[1].copy()]
        new[1][0] = 130
        new[1][-1] = 65 << 27
        heights = {0: 130, 255: 65}
        self.assertTrue(smp_delta.raised_heightmap(old, new, heights))
        for word, mask in [(0, 1), (12, 1 << 45), (36, 1 << 54)]:
            bad = ["L", new[1].copy()]
            bad[1][word] ^= mask
            self.assertFalse(smp_delta.raised_heightmap(old, bad, heights))
        self.assertFalse(smp_delta.raised_heightmap(old, ["L", new[1][:-1]], heights))

    def test_heightmap_needs_air_and_exact_placement_across_chunk_boundary(self):
        lab = 'dimensions/minecraft/overworld/region/r.0.0.mca#12,6'
        def record(block):
            return {'values': {'sections': [{'Y': ['b', 4], 'block_states': {'palette': [block]}}]}}
        air = record('minecraft:air')
        gold = record('minecraft:gold_block')
        self.assertEqual(self.gate._raised_columns(lab, air, gold), {64: 130, 80: 130, 96: 130})
        self.assertEqual(self.gate._raised_columns(lab, gold, air), {})
        self.assertEqual(self.gate._raised_columns(lab, air, record('minecraft:stone')), {})
        self.assertEqual(self.gate._raised_columns(lab, record('minecraft:stone'), gold), {})

    def test_terrain_reports_actual_negative_chunk_coordinates(self):
        words = [0] * 256
        words[-1] = 1 << 60
        old = [{"Y": ["b", -1], "block_states": {"palette": ["minecraft:stone"]}}]
        new = [{"Y": ["b", -1], "block_states": {"palette": ["minecraft:stone", "minecraft:air"],
                                                  "data": ["L", words]}}]
        delta = smp_delta.section_changes(old, new, -2, -1)
        self.assertEqual(delta["first_block"]["pos"], [-17, -1, -1])
        self.assertEqual(delta["changed"]["minecraft:stone -> minecraft:air"], 1)
        words.pop()
        with self.assertRaises(ValueError):
            smp_delta.section_changes(old, new, -2, -1)

    def test_progress_requires_original_criteria_and_advancing_session_stats(self):
        def snapshot(instant, ticks):
            return {"advancements": {"pack:test": {"done": True, "criteria": {"won": instant}}},
                    "stats": {"minecraft:custom": {"minecraft:play_time": ticks,
                              "minecraft:total_world_time": ticks, "minecraft:leave_game": ticks}}}
        previous = snapshot(50, 10)
        self.assertIsNone(fx.compare_progress(previous, snapshot(50, 11), True))
        self.assertIn("retimed", fx.compare_progress(previous, snapshot(55, 11), True))
        self.assertIn("play_time", fx.compare_progress(previous, snapshot(50, 10), True))
        self.assertIn("lost statistic", fx.compare_progress(previous, snapshot(50, 9), False))

    def test_clone_assertion_catches_a_missing_nested_component(self):
        check = next(fn for key, _, fn in fx.build_assertions() if key == "interact.clone_chest")
        src = {"id": "minecraft:chest", "Items": [{"Slot": 0, "count": 7, "id": "minecraft:diamond"},
               {"Slot": 1, "id": "minecraft:diamond_sword", "components": {"minecraft:custom_name": "A"}}]}
        clone = json.loads(json.dumps(src))
        view = SimpleNamespace(be_at=lambda dim, pos: src if pos == fx.BE_POS["chest"] else clone)
        self.assertIsNone(check(view, {"interacted": True}))
        del clone["Items"][1]["components"]
        self.assertIn("differs", check(view, {"interacted": True}))

    def test_removal_requires_an_actual_exit_and_remains_a_strict_difference(self):
        path = self.gate.scratch / "logs" / "b2" / "removals.jsonl"
        path.parent.mkdir(parents=True)
        event = {"uuid": "00000001-ffff-fffe-0000-000300000004", "event": "removal",
                 "stage": "marked", "cause": "death"}
        path.write_text(json.dumps(event) + "\n")
        errors = self.compare(entity_chunk(0, self.mob), entity_chunk(0))
        self.assertTrue(any("no observed exit" in e for e in errors))
        path.write_text(json.dumps({**event, "stage": "removed", "cause": "unload"}) + "\n")
        errors = self.compare(entity_chunk(0, self.mob), entity_chunk(0))
        self.assertTrue(any("removed minecraft:wolf (unload)" in e for e in errors))

    def test_unknown_paths_do_not_inherit_vanilla_clock_exemptions(self):
        report = sd.new_report()
        before = {"PosHistory": 1, "custom/Age": 2, "custom/Fire": 3,
                  "custom/LastUpdate": 4, "custom/UUID": 5, "custom/data/tick": 6}
        sd.compare_records(report, "players/data/test.dat", before, {})
        self.assertEqual({e["path"] for e in report["entries"]}, set(before))

    def test_ticket_reordering_must_not_hide_lost_or_duplicated_chunk_tickets(self):
        a = {"chunk_pos": ["I", [1, -3]], "level": 31, "type": "minecraft:forced"}
        b = {**a, "level": 32}
        path = "dimensions/minecraft/overworld/data/minecraft/chunk_tickets.dat"
        report = sd.new_report()
        sd.compare_records(report, path, {"data/tickets": [a, b]}, {"data/tickets": [a]})
        self.assertEqual(report["entries"][0]["path"], "data/tickets")
        self.assertTrue(smp_delta.equivalent(path, "data/tickets", [a, b], [b, a], 1))
        self.assertFalse(smp_delta.equivalent(path, "data/tickets", [a, b], [b, b], 1))

    def test_move_across_regions(self):
        moved = {**self.mob, 'Pos': [['d', 513], ['d', 64], ['d', 0]]}
        self.assertEqual(self.compare(entity_chunk(31, self.mob), entity_chunk(32, moved)), [])

    def test_missing_nested_value_after_move(self):
        moved = {**self.mob, 'custom': {}}
        failures = self.compare(entity_chunk(31, self.mob), entity_chunk(32, moved))
        self.assertTrue(any('custom' in reason for reason in failures))

    def test_changed_uuid_same_slot(self):
        other = {**self.mob, 'UUID': ['I', [1, -2, 3, 5]]}
        failures = self.compare(entity_chunk(0, self.mob), entity_chunk(0, other))
        self.assertTrue(any('removed' in reason for reason in failures))
        self.assertTrue(any('added' in reason for reason in failures))

    def test_duplicate_uuid(self):
        failures = self.compare(entity_chunk(0, self.mob), entity_chunk(0, self.mob, self.mob))
        self.assertTrue(any('duplicate UUID' in reason for reason in failures))

    def test_mounting_preserves_the_tag_and_uuid_but_changes_seating(self):
        mob = {**self.mob, "Tags": ["smp_rider"]}
        boat = {"id": "minecraft:oak_boat", "UUID": ["I", [0, 1, 2, 3]]}
        ridden = {**boat, "Passengers": [mob]}
        view = fx.WorldView(self.gate.scratch, None)
        view._region_chunks = lambda dim, _: [((0, 0), {"Entities": [ridden]})] if dim == "minecraft:overworld" else []
        self.assertEqual(view.entity_by_tag("smp_rider"), mob)
        failures = self.compare(entity_chunk(0, mob, boat), entity_chunk(0, ridden))
        self.assertEqual(len(failures), 1)
        self.assertIn("Passengers", failures[0])
        self.assertNotIn("removed", failures[0])

    def test_lost_nested_passenger_is_still_reported(self):
        boat = {"id": "minecraft:oak_boat", "UUID": ["I", [0, 1, 2, 3]]}
        cart = {"id": "minecraft:minecart", "UUID": ["I", [0, 1, 2, 4]]}
        before = {**cart, "Passengers": [{**boat, "Passengers": [self.mob]}]}
        after = {**cart, "Passengers": [boat]}
        failures = self.compare(entity_chunk(0, before), entity_chunk(0, after))
        self.assertTrue(any("removed minecraft:wolf" in row for row in failures))

    def test_duplicate_uuid_across_seats(self):
        boat = {"id": "minecraft:oak_boat", "UUID": ["I", [0, 1, 2, 3]], "Passengers": [self.mob]}
        self.assertTrue(any("duplicate UUID" in row for row in self.compare(
            entity_chunk(0, self.mob), entity_chunk(0, self.mob, boat))))

    def test_wrong_dimension(self):
        failures = self.compare(entity_chunk(0, self.mob), entity_chunk(0, self.mob, dimension='the_end'))
        self.assertTrue(any(reason.endswith('dimension') for reason in failures))

    def test_wrong_chunk_header(self):
        bad = entity_chunk(0, self.mob)
        bad['values']['Position'][1][0] = 4
        failures = self.compare(entity_chunk(0, self.mob), bad)
        self.assertTrue(any('Position' in reason for reason in failures))

    def test_chest_edit_does_not_excuse_missing_custom_data(self):
        entry = {'file': 'dimensions/minecraft/overworld/region/r.0.0.mca#6,6', 'path': 'block_entities'}
        before = chest(fx.CHEST_COUNT_FIXTURE, {'extra': 123})
        after = chest(fx.CHEST_COUNT_INTERACTED, {'extra': 123})
        self.assertTrue(self.gate._interaction_entry(entry, before, after))
        self.assertFalse(self.gate._interaction_entry(entry, before, chest(fx.CHEST_COUNT_INTERACTED, {})))

    def test_marker_change_does_not_excuse_lost_player_score(self):
        def scores(n):
            return {'values': {'data/PlayerScores': [
                {'Name': '#smp_marker', 'Objective': 'smp_obj', 'Score': n},
                {'Name': 'Player', 'Objective': 'smp_obj', 'Score': 42}]}}

        before, after = scores(fx.SCORE_FIXTURE), scores(fx.SCORE_INTERACTED)
        after['values']['data/PlayerScores'].reverse()
        self.assertTrue(self.gate._marker_only(before, after))
        after['values']['data/PlayerScores'].pop(0)
        self.assertFalse(self.gate._marker_only(before, after))


if __name__ == '__main__':
    unittest.main()
