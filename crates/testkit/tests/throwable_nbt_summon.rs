//! Thrown projectiles loaded from NBT: `summon minecraft:<kind> <pos> {…}`
//! goes through `EntityType.create` + `Entity.load`, and a throwable reads
//! its `Item` back (`ThrowableItemProjectile.readAdditionalSaveData`,
//! `throwableitemprojectile
//! ThrowableItemProjectile`): the stored stack, or the projectile's
//! own default item when the key is absent. Before this the loader had no arm
//! for these types, so the summon failed with "Unable to summon entity".

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv
}

#[test]
fn snowball_and_ender_pearl_load_from_nbt_with_their_item() {
    let mut srv = boot();
    for (kind, item) in [("snowball", "minecraft:snowball"), ("ender_pearl", "minecraft:ender_pearl")] {
        srv.cmd("kill @e[tag=thr]");
        let out = srv.cmd(&format!("summon minecraft:{kind} 0.5 210 0.5 {{Tags:[\"thr\"],Motion:[0.25,0.5,0.0]}}"));
        assert!(!out.contains("Unable to summon"), "{kind} did not load from NBT: {out}");
        let stack = srv.cmd("data get entity @e[tag=thr,limit=1] Item");
        assert!(stack.contains(item), "{kind} should default to {item}: {stack}");
        let motion = srv.cmd("data get entity @e[tag=thr,limit=1] Motion");
        assert!(motion.ends_with("[0.25d, 0.5d, 0.0d]"), "{kind} motion: {motion}");
    }
}

#[test]
fn a_stored_item_is_read_back() {
    let mut srv = boot();
    srv.cmd("kill @e[tag=thr]");
    let out = srv.cmd("summon minecraft:snowball 0.5 210 0.5 {Tags:[\"thr\"],Item:{id:\"minecraft:egg\",count:1}}");
    assert!(!out.contains("Unable to summon"), "{out}");
    let stack = srv.cmd("data get entity @e[tag=thr,limit=1] Item");
    assert!(stack.contains("minecraft:egg"), "stored Item not read back: {stack}");
}
