//! `fall` — 10-block fall damage, ported from `tools/bots/fall.js`.
//!
//! Health is read server-side over RCON in both versions: the client's own
//! `Health` metadata is stale around a teleport, and the whole point of the
//! check is what the *server* applied.
//!
//! The clutch phase is where Azalea's real physics shows up: mineflayer aims
//! with `lookAt` and hopes the item-use raycast lands; here the same call
//! produces a real `HitResult` from the client's own eye position and the
//! block raycast under `azalea-physics`.

use std::time::Duration;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round};
use crate::scenarios::Target;
use crate::session::{JoinOpts, Session};

pub async fn run(t: &Target, name: &str, clutch: bool) -> eyre::Result<bool> {
    let mut res = Res::new("fall", &t.host, t.port);
    let mut rc =
        Rcon::connect(&t.host, t.rcon_port, &t.rcon_pass).map_err(|e| eyre::eyre!("rcon: {e}"))?;

    let _ = rc.wait_gone(name, Duration::from_secs(15));
    let mut s = Session::join(JoinOpts {
        username: name.to_owned(),
        host: t.host.clone(),
        port: t.port,
    })
    .await?;

    setup_platform(&mut rc, &[name]).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    s.sleep(2000).await;
    rc.cmds(&[
        "gamerule minecraft:keep_inventory true",
        "gamerule minecraft:natural_health_regeneration false",
        &format!("effect give {name} minecraft:instant_health 1 10"),
    ])?;
    s.sleep(1500).await;

    // --- 10-block fall: tp resets fall distance, so fallHeight = 10, and
    // vanilla damage = 10 - 3 = 7.
    let hp_before = rc.entity_health(name);
    res.metric(
        "fall_hp_before",
        hp_before.map_or(serde_json::Value::Null, |v| round(v, 2).into()),
    );
    rc.cmd(&format!("tp {name} 8 211 8"))?;
    s.settle_tp([8.0, 211.0, 8.0], Duration::from_secs(5))
        .await?;
    s.wait_until("landing", Duration::from_secs(12), |s| {
        s.position()[1] <= 201.05
    })
    .await?;
    s.sleep(1200).await; // let the damage packet land
    let hp_after = rc.entity_health(name).unwrap_or(f64::NAN);
    res.metric("fall_hp_after", round(hp_after, 2));
    let d_fall = hp_before.unwrap_or(f64::NAN) - hp_after;
    res.metric_rounded("fall_10_damage", d_fall, 2);
    res.metric_rounded("fall_10_health_after", hp_after, 2);
    res.approx("fall_10_damage", d_fall, 7.0, 2.5);

    // --- water bucket clutch (timing-sensitive; informational) ---
    if clutch {
        rc.cmds(&[
            &format!("effect give {name} minecraft:instant_health 1 10"),
            &format!("give {name} minecraft:water_bucket 1"),
        ])?;
        s.sleep(1200).await;
        let has_bucket = s.has_item(azalea_registry::builtin::ItemKind::WaterBucket);
        res.check("clutch_has_bucket", has_bucket, has_bucket, true);

        if has_bucket {
            // equator: the bucket sits in the first free hotbar slot
            if let Ok(menu) = s.bot.menu() {
                let slots = menu.slots();
                if let Some(idx) = slots.iter().position(|slot| {
                    matches!(slot, azalea_inventory::ItemStack::Present(i)
                        if i.kind == azalea_registry::builtin::ItemKind::WaterBucket)
                }) {
                    // menu slot index -> hotbar index (36..=44)
                    if (36..=44).contains(&idx) {
                        s.bot.set_selected_hotbar_slot((idx as u8) - 36);
                    }
                }
            }
            s.sleep(200).await;
            rc.cmd(&format!("tp {name} 10 220 10"))?;
            let mut placed = false;
            for _ in 0..100 {
                let p = s.position();
                if p[1] <= 203.0 {
                    break;
                }
                if p[1] < 207.0 && !placed {
                    s.look_at([p[0], 200.4, p[2]]);
                    s.sleep(50).await;
                    s.bot.start_use_item();
                    placed = true;
                }
                s.sleep(60).await;
            }
            s.sleep(2500).await;
            let hp_c = rc.entity_health(name).unwrap_or(f64::NAN);
            res.metric_rounded("clutch_health", hp_c, 2);
            let feet = s.position();
            let in_water = s
                .bot
                .world()
                .ok()
                .and_then(|w| {
                    w.read()
                        .get_block_state(azalea_core::position::BlockPos::new(
                            feet[0].floor() as i32,
                            feet[1].floor() as i32,
                            feet[2].floor() as i32,
                        ))
                })
                .is_some_and(|b| b == azalea_registry::builtin::BlockKind::Water.into());
            res.metric_rounded("clutch_in_water", if in_water { 1.0 } else { 0.0 }, 0);
            // Azalea's equivalent of `bot.isAlive`: a positive server Health.
            let alive = hp_c > 0.0;
            res.check("clutch_survives_or_lands", alive, alive, true);
            rc.cmd("fill 5 201 5 15 201 15 minecraft:air")?;
            s.sleep(800).await;
        }
    }
    rc.cmd("gamerule minecraft:natural_health_regeneration true")?;

    s.shutdown().await;
    // Let the server drop the entity before the process exits, so back-to-back
    // runs of this scenario (and the suite) never collide on the same name.
    let _ = rc.wait_gone(name, Duration::from_secs(10));
    res.finish(&t.out_dir)
}
