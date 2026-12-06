use beichen_testkit::TestServer;

#[test]
fn tagged_helpers_resolve_the_right_entity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let a = srv.summon_tagged("minecraft:zombie", 2.5, 201.0, 0.5, "probe_a", "");
    let b = srv.summon_tagged("minecraft:zombie", 4.5, 201.0, 0.5, "probe_b", "{NoAI:1b}");
    assert_ne!(a, b, "two zombies of the same type get distinct eids");
    assert_eq!(srv.tag_eid("probe_a"), Some(a), "the tag resolves the first, not the newest");
    assert_eq!(srv.tag_eid("probe_b"), Some(b));
    assert_eq!(srv.tag_eid("nope"), None);
    // NBT that already carries a Tags list is passed through untouched.
    let c = srv.summon_tagged("minecraft:zombie", 6.5, 201.0, 0.5, "probe_c", "{Tags:[\"probe_c\"],NoAI:1b}");
    assert_eq!(srv.tag_eid("probe_c"), Some(c));
}
