//! `ThrownSplashPotion.onHitAsPotion` (`ThrownSplashPotion`), the effect builder in `mc_rules::consumables`:
//! an instant effect's source is the thrown potion itself (`applyInstantaneousEffect(level, this, getOwner(), ...)`,
//! `ThrownSplashPotion`), so instant harm is indirect magic whatever the owner. A timed effect is rebuilt as
//! `new MobEffectInstance(effect, duration, amplifier, ambient, visible)` (`ThrownSplashPotion`): its icon
//! follows `visible` and the hidden chain is not copied.

use mc_data::math::Aabb;
use mc_rules::consumables::{splash_effect, PotionContents, SplashAction};
use mc_rules::effects::{InstantOutcome, MobEffect, MobEffectInstance};

/// A splash whose effect box touches the potion box, so the distance scale is 1.
fn splash(effect: MobEffectInstance) -> Vec<SplashAction> {
    let contents = PotionContents {
        potion: None,
        custom_color: None,
        custom_effects: vec![effect],
        custom_name: None,
    };
    let bbox = Aabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
    let (_, app) = splash_effect(&bbox, &bbox, 0.0, &contents, 1.0, false).expect("the victim is in range");
    app.actions
}

#[test]
fn splash_instant_harm_is_indirect_magic_whatever_the_owner() {
    let harm = MobEffect::from_name("minecraft:instant_damage").expect("harming");
    let actions = splash(MobEffectInstance::new(harm, 1));
    assert!(
        matches!(actions.as_slice(), [SplashAction::Instant(InstantOutcome::DamageIndirect(n))] if *n > 0),
        "the thrown potion is the source: {actions:?}"
    );
}

#[test]
fn splash_timed_effect_icon_follows_visibility_and_drops_the_hidden_chain() {
    let speed = MobEffect::from_name("minecraft:speed").expect("speed");
    for (visible, show_icon) in [(false, true), (true, false)] {
        let mut source = MobEffectInstance::with_details(speed, 200, 1, false, visible, show_icon);
        source.hidden.push(Box::new(MobEffectInstance::new(speed, 100)));
        let actions = splash(source);
        let [SplashAction::Apply(inst)] = actions.as_slice() else {
            panic!("a timed effect is applied: {actions:?}");
        };
        assert_eq!(inst.visible, visible);
        assert_eq!(inst.show_icon, visible, "the icon follows visible, not the source's showIcon ({visible}, {show_icon})");
        assert!(inst.hidden.is_empty(), "the hidden chain is not copied");
        assert_eq!(inst.duration, 200);
        assert_eq!(inst.amplifier, 1);
    }
}

#[test]
fn splash_potion_of_harming_knocks_player_away_from_impact() {
    use beichen_testkit::{repo_profiles_dir, FakeClient, TestServer};

    for (label, px, pz, expect_dx_neg, expect_dz_neg) in [
        ("east", 1.5, 0.5, true, false),
        ("south", 0.5, 1.5, false, true),
    ] {
        let mut srv = TestServer::with_profile_empty_world("vanilla", repo_profiles_dir())
            .expect("boot empty");
        srv.ensure_chunks(mc_data::math::BlockPos::new(0, 200, 0), 1);
        srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
        let name = "SplashKb";
        let mut c = FakeClient::connect(&mut srv, name);
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
        srv.tp(name, 0.5, 201.0, 0.5);
        c.sync(&mut srv, 4);
        c.motions.remove(&c.eid);

        srv.cmd(&format!(
            "summon minecraft:splash_potion {px} 201.1 {pz} {{Motion:[0.0,-0.2,0.0],Item:{{id:\"minecraft:splash_potion\",count:1,components:{{\"minecraft:potion_contents\":{{potion:\"minecraft:strong_harming\"}}}}}}}}"
        ));
        c.sync(&mut srv, 12);

        let hp = srv.health(name);
        assert!(hp < 20.0, "{label}: strong_harming splash must damage player, got {hp}");
        let vel = c.motions.get(&c.eid).copied().unwrap_or_default();
        if expect_dx_neg {
            assert!(
                vel.x < -0.05,
                "{label}: harming splash 1 block east must knock player west (vx < -0.05), got {vel:?}"
            );
        }
        if expect_dz_neg {
            assert!(
                vel.z < -0.05,
                "{label}: harming splash 1 block south must knock player north (vz < -0.05), got {vel:?}"
            );
        }
    }
}
