"""Command scripts for tools/parity/test_command_exec_parity.py.

derived from horizon-rust/horizon tools/command_exec_corpus.py at afa7e36, MIT
The `game state`, `player state` and `scores` command lists below are copied from Horizon's `game_state()`,
`player_state()` and `scores()` (the commands a UHC operator runs), split into named groups; the other groups
are new cases for the commands UHC uses and not yet in that list (team, worldborder, spreadplayers, execute).

Each op is `cmd` (run as the player `Player`, opped; `record: false` runs setup silently), or `group` (a marker
the oracle and the probe both skip). Every group starts and ends at 0.5 201 0.5 in survival, so the groups do not
depend on the terrain. The player reads its own state through commands, so world effects are compared through
the feedback of the probe commands (`execute if`, `data get`, `scoreboard players get`...).
"""


def cmd(command, record=True):
    op = {'op': 'cmd', 'cmd': command}
    if not record:
        op['record'] = False
    return op


def setup(*commands):
    return [cmd(c, False) for c in commands]


HOME = ['/tp @s 0.5 201 0.5', '/gamemode survival']


def game_state():
    return [
        cmd('/gamemode survival'),
        cmd('/gamemode survival'),
        cmd('/gamemode adventure @s'),
        cmd('/gamemode creative @a'),
        cmd('/defaultgamemode survival'),
        cmd('/defaultgamemode creative'),
        cmd('/difficulty'),
        cmd('/difficulty hard'),
        cmd('/difficulty hard'),
        cmd('/difficulty normal'),
        cmd('/list'),
        cmd('/say Hello world'),
        cmd('/me waves'),
        cmd('/msg @s secret'),
        cmd('/help gamemode'),
        cmd('/random value 5..5'),
        cmd('/random roll 7..7'),
        cmd('/tick query'),
        cmd('/stopwatch create harness:a'),
        cmd('/stopwatch create harness:a'),
        cmd('/stopwatch query harness:b'),
    ]


def gamerule():
    return [
        cmd('/gamerule keep_inventory'),
        cmd('/gamerule keep_inventory true'),
        cmd('/gamerule keep_inventory'),
        cmd('/gamerule keep_inventory false'),
        cmd('/gamerule random_tick_speed 5'),
        cmd('/gamerule random_tick_speed'),
        cmd('/gamerule random_tick_speed 3'),
        cmd('/gamerule do_daylight_cycle false'),
        cmd('/gamerule do_daylight_cycle'),
        cmd('/gamerule do_daylight_cycle yes'),
        cmd('/gamerule do_daylight_cycle true'),
        cmd('/gamerule keepInventory true'),
        cmd('/gamerule random_tick_speed -1'),
        cmd('/gamerule random_tick_speed 1000000'),
        cmd('/gamerule do_weather_cycle false'),
        cmd('/gamerule do_weather_cycle true'),
        cmd('/gamerule do_insomnia'),
    ]


def time_and_weather():
    return [
        cmd('/time set 1000'),
        cmd('/time query daytime'),
        cmd('/time set noon'),
        cmd('/time set night'),
        cmd('/time set day'),
        cmd('/time set midnight'),
        cmd('/time add 100'),
        cmd('/time add -5'),
        cmd('/time set -1'),
        cmd('/time set 1000'),
        cmd('/time query gametime'),
        cmd('/time query day'),
        cmd('/time set 1000 '),
        cmd('/weather rain'),
        cmd('/weather thunder 600'),
        cmd('/weather clear 1d'),
        cmd('/weather clear'),
        cmd('/weather rain 0'),
        cmd('/weather clear'),
    ]


def tellraw_and_title():
    return [
        cmd('/tellraw @s {"text":"raw","color":"gold","bold":true}'),
        cmd('/tellraw @s ["a",{"text":"b","italic":true},{"translate":"block.minecraft.stone"}]'),
        cmd('/tellraw @s {"text":"hex","color":"#ff0000"}'),
        cmd('/tellraw @a {"text":"all"}'),
        cmd('/tellraw @s {"score":{"name":"@s","objective":"nope"}}'),
        cmd('/tellraw @s {"text":"bad",color:"nope"}'),
        cmd('/title @s title "Hi"'),
        cmd('/title @s subtitle "Sub"'),
        cmd('/title @s actionbar "Bar"'),
        cmd('/title @s times 10 20 30'),
        cmd('/title @s clear'),
        cmd('/title @s reset'),
        cmd('/title @s title {"text":"s","bold":true}'),
        cmd('/title @s times 1 2 3 extra'),
        cmd('/title @s times 1 2'),
        cmd('/title @s subtitle'),
    ]


def give_and_clear():
    return [
        cmd('/give @s minecraft:diamond 3'),
        cmd('/give @s minecraft:diamond_sword[minecraft:custom_name="Blade"]'),
        cmd('/give @s minecraft:diamond[item_name={text:"ItemName",color:"red"}]'),
        cmd('/give @s minecraft:stone 130'),
        cmd('/give @s minecraft:stone 0'),
        cmd('/give @s minecraft:nope'),
        cmd('/give @s minecraft:golden_apple 2 extra'),
        cmd('/clear @s minecraft:diamond 0'),
        cmd('/clear @s minecraft:stone 0'),
        cmd('/clear @s minecraft:stone 64'),
        cmd('/clear @s minecraft:stone 0'),
        cmd('/clear @s minecraft:diamond'),
        cmd('/clear @s'),
        cmd('/clear @s'),
        cmd('/clear @s minecraft:stone -1'),
    ]


def effect():
    return [
        cmd('/effect give @s minecraft:speed 30 1'),
        cmd('/effect give @s minecraft:speed 10 0'),
        cmd('/effect give @s minecraft:night_vision infinite 0 true'),
        cmd('/effect give @s minecraft:strength 5 1 true'),
        cmd('/effect give @s minecraft:nope 5'),
        cmd('/effect give @s minecraft:regeneration 0'),
        cmd('/effect clear @s minecraft:speed'),
        cmd('/effect clear @s minecraft:speed'),
        cmd('/effect clear @s'),
        cmd('/effect clear @s'),
    ]


def enchant_and_item():
    return [
        cmd('/item replace entity @s weapon.mainhand with minecraft:iron_pickaxe'),
        cmd('/enchant @s minecraft:efficiency 3'),
        cmd('/enchant @s minecraft:sharpness'),
        cmd('/enchant @s minecraft:efficiency 9'),
        cmd('/enchant @s minecraft:nope 1'),
        cmd('/enchant @s minecraft:unbreaking 3 extra'),
        cmd('/item replace entity @s armor.head with minecraft:golden_helmet'),
        cmd('/clear @s minecraft:golden_helmet 0'),
        cmd('/item modify entity @s weapon.mainhand {type:"minecraft:set_count",count:1}'),
        cmd('/item replace entity @s armor.head with minecraft:iron_helmet'),
        cmd('/item replace entity @s armor.feet with minecraft:iron_boots'),
        cmd('/item replace entity @s armor.legs with minecraft:iron_boots'),
        cmd('/item replace entity @s armor.feet with minecraft:stone'),
        cmd('/clear @s * 1'),
        cmd('/clear @s minecraft:iron_boots 0'),
        cmd('/clear @s minecraft:iron_helmet 0'),
        cmd('/clear @s'),
    ]


def experience():
    return [
        cmd('/experience add @s 10'),
        cmd('/experience add @s 3 levels'),
        cmd('/experience query @s levels'),
        cmd('/experience query @s points'),
        cmd('/experience set @s 0 levels'),
        cmd('/xp set @s 5 points'),
        cmd('/experience query @s points'),
        cmd('/xp add @s -3 levels'),
        cmd('/xp set @s 40 points'),
        cmd('/xp query @s levels'),
        cmd('/experience add @s 2147483647 points'),
        cmd('/experience set @s 0 levels'),
    ]


def attribute_and_damage():
    return [
        cmd('/attribute @s minecraft:max_health get'),
        cmd('/attribute @s minecraft:max_health base get'),
        cmd('/attribute @s minecraft:max_health base set 30'),
        cmd('/attribute @s minecraft:max_health modifier add harness:extra 4 add_value'),
        cmd('/attribute @s minecraft:max_health modifier value get harness:extra'),
        cmd('/attribute @s minecraft:max_health get'),
        cmd('/attribute @s minecraft:max_health modifier remove harness:extra'),
        cmd('/attribute @s minecraft:max_health base reset'),
        cmd('/attribute @s minecraft:nope get'),
        cmd('/attribute @s minecraft:max_health get 2.5'),
        cmd('/damage @s 0'),
        cmd('/damage @s 1 minecraft:magic'),
        cmd('/damage @s 1 minecraft:nope'),
    ]


def teleport_and_spawn():
    return [
        cmd('/spawnpoint @s 8 230 8'),
        cmd('/setworldspawn 8 230 8'),
        cmd('/setworldspawn 29999999 64 -30000000'),
        cmd('/setworldspawn 30000000 64 0'),
        cmd('/setworldspawn 0 -20000000 0'),
        cmd('/spawnpoint @s 30000000 64 0'),
        cmd('/setworldspawn 8 230 8'),
        cmd('/spawnpoint @s 8 230 8'),
        cmd('/tp @s 8.5 230 8.5'),
        cmd('/tp @s ~1 ~ ~'),
        cmd('/tp @s 0.5 201 0.5 0 0'),
        cmd('/teleport @s 8.5 230 8.5 90 0'),
        cmd('/tp @s 0.5 nope 0.5'),
        cmd('/tp @s 0.5 201 0.5 extra'),
        cmd('/rotate @s 45 10'),
        cmd('/rotate @s ~ ~ 0 0'),
        cmd('/tp @s @e[type=minecraft:nope]'),
    ]


def scores():
    return [
        cmd('/scoreboard objectives add harness dummy'),
        cmd('/scoreboard objectives add harness dummy'),
        cmd('/scoreboard objectives add harness_h health "Health"'),
        cmd('/scoreboard objectives list'),
        cmd('/scoreboard players set @s harness 5'),
        cmd('/scoreboard players add @s harness 3'),
        cmd('/scoreboard players remove @s harness 1'),
        cmd('/scoreboard players get @s harness'),
        cmd('/scoreboard players set fake harness 9'),
        cmd('/scoreboard players operation @s harness += fake harness'),
        cmd('/scoreboard players get @s harness'),
        cmd('/scoreboard players list'),
        cmd('/scoreboard players list @s'),
        cmd('/scoreboard players reset fake harness'),
        cmd('/scoreboard players get fake harness'),
        cmd('/scoreboard objectives setdisplay list harness'),
        cmd('/scoreboard objectives setdisplay sidebar harness'),
        cmd('/scoreboard objectives modify harness displayname "Shown"'),
        cmd('/scoreboard objectives modify harness rendertype hearts'),
        cmd('/scoreboard players add @s harness 2147483647'),
        cmd('/scoreboard objectives remove harness'),
        cmd('/scoreboard objectives remove harness_h'),
    ]


def team():
    return [
        cmd('/team add red_team'),
        cmd('/team add red_team'),
        cmd('/team add blue_team "Blue"'),
        cmd('/team modify red_team color red'),
        cmd('/team modify red_team color nope'),
        cmd('/team modify red_team prefix "[R] "'),
        cmd('/team modify red_team suffix "!"'),
        cmd('/team modify red_team friendlyFire false'),
        cmd('/team modify red_team seeFriendlyInvisibles true'),
        cmd('/team modify red_team nametagVisibility hideForOtherTeams'),
        cmd('/team modify red_team collisionRule never'),
        cmd('/team modify nope color red'),
        cmd('/team join red_team @s'),
        cmd('/team join red_team @s'),
        cmd('/team join blue_team'),
        cmd('/team list'),
        cmd('/team list red_team'),
        cmd('/team leave @s'),
        cmd('/team leave @s'),
        cmd('/team empty red_team'),
        cmd('/team remove red_team'),
        cmd('/team remove red_team'),
        cmd('/team remove blue_team'),
    ]


def summon_and_kill():
    return [
        cmd('/summon minecraft:item 4.5 210 4.5'),
        cmd('/summon minecraft:item 4.5 210 4.5 {}'),
        cmd('/kill @e[type=minecraft:item]'),
        cmd('/summon minecraft:ominous_item_spawner 4.5 210 8.5 {CustomName:"sw",Tags:["n"]}'),
        cmd('/tp @e[type=minecraft:ominous_item_spawner,tag=n] 4.5 215 8.5'),
        cmd('/kill @e[type=minecraft:ominous_item_spawner,tag=n]'),
        cmd('/summon minecraft:pig 4.5 201 4.5 {CustomName:"p",Tags:["t"]}'),
        cmd('/summon minecraft:nope 4.5 201 4.5'),
        cmd('/summon minecraft:zombie 4.5 201 4.5 {bad'),
        cmd('/kill @e[tag=t]'),
        cmd('/kill @e[tag=t]'),
        cmd('/kill @e[type=minecraft:nope]'),
    ]


def worldborder():
    return [
        cmd('/worldborder get'),
        cmd('/worldborder set 100'),
        cmd('/worldborder set 100 10'),
        cmd('/worldborder center 8 8'),
        cmd('/worldborder add 20 5'),
        cmd('/worldborder warning distance 5'),
        cmd('/worldborder warning time 10'),
        cmd('/worldborder damage amount 0.5'),
        cmd('/worldborder damage buffer 2'),
        cmd('/worldborder set -1'),
        cmd('/worldborder center 30000000 0'),
        cmd('/worldborder get'),
        cmd('/worldborder set 0'),
        cmd('/worldborder set 60000000'),
        cmd('/worldborder add -200 0'),
        cmd('/worldborder get'),
        cmd('/worldborder set 59999968'),
        cmd('/worldborder center 0 0'),
    ]


def spreadplayers():
    return [
        cmd('/spreadplayers 0 0 5 10 false @s'),
        cmd('/tp @s 0.5 201 0.5'),
        cmd('/spreadplayers 0 0 10 5 false @s'),
        cmd('/spreadplayers 0 0 0 0 false @s'),
        cmd('/spreadplayers 0 0 5 10 false @e[type=minecraft:nope]'),
        cmd('/spreadplayers 0 0 5 10 false @e[type=minecraft:pig]'),
        cmd('/spreadplayers 0 0 5 10 nope @s'),
        cmd('/tp @s 0.5 201 0.5'),
    ]


def execute_basics():
    return [
        cmd('/execute as @s run say hi'),
        cmd('/execute at @s run say hi'),
        cmd('/execute if entity @s'),
        cmd('/execute if entity @e[type=minecraft:pig,limit=1]'),
        cmd('/execute unless entity @s'),
        cmd('/execute positioned 0 201 0 run tp @s 0.5 201 0.5'),
        cmd('/execute if block 0 200 0 minecraft:bedrock'),
        cmd('/execute if block 0 200 0 minecraft:stone'),
        cmd('/execute if dimension minecraft:overworld run say ow'),
        cmd('/execute if dimension minecraft:the_nether run say nether'),
        cmd('/execute if predicate minecraft:nope'),
        cmd('/execute align xy run say aligned'),
        cmd('/execute anchored eyes run say eyes'),
        cmd('/execute run'),
        cmd('/execute if'),
        cmd('/execute store result score #exec harness run time query gametime'),
        cmd('/execute if score #exec harness matches 0..'),
        cmd('/execute facing 0 201 0 run say f'),
        cmd('/execute rotated 0 0 run say r'),
        cmd('/tp @s 0.5 201 0.5'),
    ]


def scoreboard_operation():
    return [
        cmd('/scoreboard objectives add harness.op dummy'),
        cmd('/scoreboard objectives add harness.op dummy'),
        cmd('/scoreboard players set @s harness.op 7'),
        cmd('/scoreboard players set @s harness.opb 3'),
        cmd('/scoreboard players operation @s harness.op += @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op -= @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op *= @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op /= @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op %= @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op < @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op > @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op >< @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op = @s harness.opb'),
        cmd('/scoreboard players set @s harness.zero 0'),
        cmd('/scoreboard players operation @s harness.op /= @s harness.zero'),
        cmd('/scoreboard players operation @s harness.op %= @s harness.zero'),
        cmd('/scoreboard players operation @s harness.nope += @s harness.opb'),
        cmd('/scoreboard players operation @s harness.op += @s harness.missing'),
        cmd('/scoreboard objectives add harness.trig trigger'),
        cmd('/scoreboard players enable @s harness.trig'),
        cmd('/scoreboard players enable @s harness.op'),
        cmd('/scoreboard players reset @s harness.op'),
        cmd('/scoreboard players reset @s harness.op'),
        cmd('/scoreboard objectives remove harness.op'),
        cmd('/scoreboard objectives remove harness.trig'),
        cmd('/scoreboard objectives remove harness.op'),
    ]


def bossbar():
    return [
        cmd('/bossbar add harness:b "Boss"'),
        cmd('/bossbar add harness:b "Dup"'),
        cmd('/bossbar get harness:b max'),
        cmd('/bossbar set harness:b players @s'),
        cmd('/bossbar set harness:b name "Renamed"'),
        cmd('/bossbar set harness:b color red'),
        cmd('/bossbar set harness:b color nope'),
        cmd('/bossbar set harness:b style notched_10'),
        cmd('/bossbar set harness:b max 50'),
        cmd('/bossbar set harness:b value 25'),
        cmd('/bossbar get harness:b value'),
        cmd('/bossbar get harness:b players'),
        cmd('/bossbar get harness:b visible'),
        cmd('/bossbar set harness:b visible true'),
        cmd('/bossbar get harness:b'),
        cmd('/bossbar list'),
        cmd('/bossbar remove harness:b'),
        cmd('/bossbar remove harness:b'),
        cmd('/bossbar get harness:b max'),
    ]


def effect_hide_particles():
    return [
        cmd('/effect give @s minecraft:speed 30 1 true'),
        cmd('/effect give @s minecraft:speed 30 1 false'),
        cmd('/effect give @s minecraft:speed 30 1 nope'),
        cmd('/effect give @s minecraft:regeneration 5 0 true'),
        cmd('/effect give @s minecraft:regeneration 5 0'),
        cmd('/effect clear @s minecraft:speed'),
        cmd('/effect give @s minecraft:nope 5'),
        cmd('/effect give @s minecraft:speed -1 0'),
        cmd('/effect clear @s'),
    ]


def attribute_modifiers():
    return [
        cmd('/attribute @s minecraft:max_health base set 30'),
        cmd('/attribute @s minecraft:max_health get'),
        cmd('/attribute @s minecraft:max_health modifier add harness:m 5 add_value'),
        cmd('/attribute @s minecraft:max_health modifier add harness:m 5 add_value'),
        cmd('/attribute @s minecraft:max_health modifier value get harness:m'),
        cmd('/attribute @s minecraft:max_health modifier value get harness:nope'),
        cmd('/attribute @s minecraft:max_health modifier remove harness:m'),
        cmd('/attribute @s minecraft:max_health modifier remove harness:m'),
        cmd('/attribute @s minecraft:max_health base reset'),
        cmd('/attribute @s minecraft:max_health get 0.5'),
        cmd('/attribute @s minecraft:movement_speed base set 0.2'),
        cmd('/attribute @s minecraft:movement_speed modifier add harness:s 0.5 add_multiplied_base'),
        cmd('/attribute @s minecraft:movement_speed get'),
        cmd('/attribute @s minecraft:movement_speed modifier remove harness:s'),
        cmd('/attribute @s minecraft:movement_speed base reset'),
    ]



GROUPS = [
    ('game state', game_state),
    ('gamerule', gamerule),
    ('time and weather', time_and_weather),
    ('tellraw and title', tellraw_and_title),
    ('give and clear', give_and_clear),
    ('effect', effect),
    ('enchant and item', enchant_and_item),
    ('experience', experience),
    ('attribute and damage', attribute_and_damage),
    ('teleport and spawn', teleport_and_spawn),
    ('scoreboard', scores),
    ('team', team),
    ('summon and kill', summon_and_kill),
    ('worldborder', worldborder),
    ('spreadplayers', spreadplayers),
    ('execute basics', execute_basics),
    ('scoreboard operation', scoreboard_operation),
    ('bossbar', bossbar),
    ('effect hide particles', effect_hide_particles),
    ('attribute modifiers', attribute_modifiers),
]


def group_ops(name, build):
    """One group's full script: marker, reset to the home spot, the group's commands, reset again."""
    ops = [{'op': 'group', 'name': name}]
    ops += setup('/gamemode survival', '/worldborder set 59999968', '/kill @e[type=!player]', *HOME)
    ops += build()
    ops += setup(*HOME, '/worldborder set 59999968', '/gamemode survival')
    return ops


def groups():
    return [(name, group_ops(name, build)) for name, build in GROUPS]
