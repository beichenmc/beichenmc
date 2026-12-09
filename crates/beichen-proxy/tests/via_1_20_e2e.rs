//! Real-TCP end-to-end integration tests verifying `beichenmc-proxy` + `beichen-via` + Auth Limbo
//! across `1.20.1 (763)` .. `1.21.3 (768)` <-> `26.3 (777)` in BOTH directions (ViaBackwards & ViaVersion)!

use std::time::Duration;

use beichen_proxy::config::{AuthMode, ForwardingMode, ProxyConfig};
use beichen_proxy::framing::{McConn, PacketLimiter};
use beichen_proxy::RunningProxy;
use beichen_via::config_phase::build_legacy_registry_codec_nbt;
use beichen_via::text::read_text_ver;
use beichen_via::wire::{
    read_bool, read_i16, read_i8, read_nbt_ver, read_str, read_str_max, read_u8, read_varint,
    try_write_nbt_ver, write_bool, write_nbt, write_str, write_varint,
};
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, PlayClientbound,
    PlayServerbound, ProtocolVersion, RegistryKind, ViaMappings,
};
use mc_nbt::{Compound, Tag};
use mc_protocol::{Decode, Encode, VarInt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

fn build_263_play_login() -> Vec<u8> {
    let mut lb = Vec::new();
    1i32.encode(&mut lb); // entity_id
    write_bool(&mut lb, false); // hardcore
    write_varint(&mut lb, 1); // 1 world
    write_str(&mut lb, "minecraft:overworld");
    write_varint(&mut lb, 100); // max_players
    write_varint(&mut lb, 10); // view_distance
    write_varint(&mut lb, 10); // sim_distance
    write_bool(&mut lb, false); // reduced_debug
    write_bool(&mut lb, true); // respawn_screen
    write_bool(&mut lb, false); // do_limited_crafting
    write_varint(&mut lb, 0); // dim_type_id
    write_str(&mut lb, "minecraft:overworld");
    0i64.encode(&mut lb); // hashed_seed
    write_varint(&mut lb, 0); // gamemode (26.3 VarInt)
    write_varint(&mut lb, 0); // prev_gamemode = None
    write_bool(&mut lb, false); // is_debug
    write_bool(&mut lb, false); // is_flat
    write_bool(&mut lb, false); // no death pos
    write_varint(&mut lb, 0); // portal_cooldown
    write_varint(&mut lb, 63); // sea_level
    write_bool(&mut lb, false); // online_mode (26.2+)
    write_bool(&mut lb, false); // enforces_secure_chat
    lb
}

fn build_263_rich_system_chat(text: &str) -> Vec<u8> {
    let mut click = Compound::new();
    click.put_str("action", "open_url");
    click.put_str("url", "https://beichenmc.example");

    let mut root = Compound::new();
    root.put_str("text", text);
    root.put_byte("bold", 1);
    root.put_str("color", "gold");
    root.insert("click_event", Tag::Compound(click));

    let mut b = Vec::new();
    write_nbt(&mut b, &Tag::Compound(root));
    write_bool(&mut b, false); // overlay = false
    b
}

fn build_263_enchanted_sword_slot_pkt() -> Vec<u8> {
    let maps = ViaMappings::global();
    let sword_263 = maps
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_3, "minecraft:diamond_sword")
        .unwrap();
    let cid_name = maps
        .registry_id_by_name(
            RegistryKind::DataComponentType,
            ProtocolVersion::V26_3,
            "minecraft:custom_name",
        )
        .unwrap();
    let cid_dmg = maps
        .registry_id_by_name(
            RegistryKind::DataComponentType,
            ProtocolVersion::V26_3,
            "minecraft:damage",
        )
        .unwrap();
    let cid_ench = maps
        .registry_id_by_name(
            RegistryKind::DataComponentType,
            ProtocolVersion::V26_3,
            "minecraft:enchantments",
        )
        .unwrap();
    let sharp_263 = maps
        .synced_registry(ProtocolVersion::V26_3, "minecraft:enchantment")
        .unwrap()
        .entries
        .iter()
        .position(|(k, _)| k == "minecraft:sharpness")
        .unwrap() as i32;

    let mut b = Vec::new();
    write_varint(&mut b, 0); // container_id
    write_varint(&mut b, 1); // state_id
    36i16.encode(&mut b); // hotbar slot 0
    write_varint(&mut b, 1); // count
    write_varint(&mut b, sword_263);
    write_varint(&mut b, 3); // 3 added components
    write_varint(&mut b, 0); // 0 removed
    write_varint(&mut b, cid_name);
    write_nbt(&mut b, &Tag::String("BeichenBlade".into()));
    write_varint(&mut b, cid_dmg);
    write_varint(&mut b, 7);
    write_varint(&mut b, cid_ench);
    write_varint(&mut b, 1);
    write_varint(&mut b, sharp_263);
    write_varint(&mut b, 5);
    b
}

/// Complete a full mock 26.3 backend session for one player, verifying SelectKnownPacks,
/// Config, Play S2C delivery, and translated C2S Attack(888).
async fn serve_one_263_backend_client(stream: TcpStream, expected_user: &str) {
    let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let maps = ViaMappings::global();
    let bver = ProtocolVersion::V26_3;

    // 1. Handshake
    let hs = conn.read_packet().await.unwrap().unwrap();
    assert_eq!(hs.id, 0);
    let mut r = hs.body.as_ref();
    assert_eq!(read_varint(&mut r).unwrap(), 777);

    // 2. Login Hello
    let hello = conn.read_packet().await.unwrap().unwrap();
    assert_eq!(hello.id, maps.login_c2s(bver, LoginServerbound::Hello).unwrap());

    // 3. LoginFinished (26.3 includes session_id)
    let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
    let mut fin = Vec::new();
    Uuid::nil().encode(&mut fin);
    write_str(&mut fin, expected_user);
    write_varint(&mut fin, 0);
    Uuid::new_v4().encode(&mut fin);
    conn.write_packet(fin_id, &fin).await.unwrap();

    // 4. LoginAcknowledged
    let ack = conn.read_packet().await.unwrap().unwrap();
    assert_eq!(
        ack.id,
        maps.login_c2s(bver, LoginServerbound::LoginAcknowledged).unwrap()
    );

    // 5. Configuration: SelectKnownPacks -> wait C2S SelectKnownPacks -> RegistryData -> UpdateTags -> FinishConfiguration
    let skp_s2c = maps.config_s2c(bver, ConfigClientbound::SelectKnownPacks).unwrap();
    let mut skp = Vec::new();
    write_varint(&mut skp, 1);
    write_str(&mut skp, "minecraft");
    write_str(&mut skp, "core");
    write_str(&mut skp, "26.3");
    conn.write_packet(skp_s2c, &skp).await.unwrap();

    let skp_c2s = maps.config_c2s(bver, ConfigServerbound::SelectKnownPacks).unwrap();
    loop {
        let p = conn.read_packet().await.unwrap().unwrap();
        if p.id == skp_c2s {
            break;
        }
    }

    // Send dimension_type + enchantment RegistryData
    let reg_s2c = maps.config_s2c(bver, ConfigClientbound::RegistryData).unwrap();
    for reg_name in ["minecraft:dimension_type", "minecraft:enchantment"] {
        let spec = maps.synced_registry(bver, reg_name).unwrap();
        let mut rb = Vec::new();
        write_str(&mut rb, reg_name);
        write_varint(&mut rb, spec.entries.len() as i32);
        for (k, _) in &spec.entries {
            write_str(&mut rb, k);
            write_bool(&mut rb, false);
        }
        conn.write_packet(reg_s2c, &rb).await.unwrap();
    }

    // Send UpdateTags
    let tags_s2c = maps.config_s2c(bver, ConfigClientbound::UpdateTags).unwrap();
    let mut tb = Vec::new();
    write_varint(&mut tb, 1);
    write_str(&mut tb, "minecraft:block");
    write_varint(&mut tb, 1);
    write_str(&mut tb, "minecraft:mineable/pickaxe");
    write_varint(&mut tb, 1);
    write_varint(&mut tb, 1);
    conn.write_packet(tags_s2c, &tb).await.unwrap();

    // Send FinishConfiguration & await C2S FinishConfiguration
    let cfin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
    conn.write_packet(cfin_s2c, &[]).await.unwrap();
    loop {
        let p = conn.read_packet().await.unwrap().unwrap();
        if p.id == cfin_c2s {
            break;
        }
    }

    // 6. Play: send Login, SystemChat, ContainerSetSlot (enchanted sword)
    let login_s2c = maps.play_s2c(bver, PlayClientbound::Login).unwrap();
    conn.write_packet(login_s2c, &build_263_play_login()).await.unwrap();

    let chat_s2c = maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap();
    conn.write_packet(chat_s2c, &build_263_rich_system_chat("Hello via 26.3!"))
        .await
        .unwrap();

    let slot_s2c = maps.play_s2c(bver, PlayClientbound::ContainerSetSlot).unwrap();
    conn.write_packet(slot_s2c, &build_263_enchanted_sword_slot_pkt())
        .await
        .unwrap();

    // 7. Expect translated 26.3 Attack(888) from older client!
    let atk_c2s = maps.play_c2s(bver, PlayServerbound::Attack).unwrap();
    let mut saw_attack = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let p = match tokio::time::timeout(Duration::from_millis(500), conn.read_packet()).await {
            Ok(Ok(Some(p))) => p,
            Err(_) => continue,
            _ => break,
        };
        if p.id == atk_c2s {
            let mut pr = p.body.as_ref();
            if read_varint(&mut pr).unwrap_or(-1) == 888 {
                saw_attack = true;
                break;
            }
        }
    }
    assert!(saw_attack, "26.3 backend must receive translated Attack(888) from {expected_user}");

    // 8. Send clean Play Disconnect
    let disc_s2c = maps.play_s2c(bver, PlayClientbound::Disconnect).unwrap();
    let mut db = Vec::new();
    write_nbt(&mut db, &Tag::String("Test complete goodbye".into()));
    let _ = conn.write_packet(disc_s2c, &db).await;
}

macro_rules! require_via_mappings {
    () => {
        match ViaMappings::try_multi_version() {
            Ok(maps) => maps,
            Err(_) => {
                eprintln!(
                    "skipping test: optional runtime `via/mappings.bin.zlib` not present \
                     (generate locally via `python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib`)"
                );
                return;
            }
        }
    };
}

#[tokio::test]
async fn e2e_via_backwards_all_six_new_versions_1_20_1_to_1_21_3_against_26_3_backend() {
    let _maps = require_via_mappings!();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let test_versions = [
        ProtocolVersion::V1_20,
        ProtocolVersion::V1_20_2,
        ProtocolVersion::V1_20_3,
        ProtocolVersion::V1_20_5,
        ProtocolVersion::V1_21,
        ProtocolVersion::V1_21_2,
    ];

    let backend_task = tokio::spawn(async move {
        for ver in test_versions {
            let (stream, _) = backend_listener.accept().await.unwrap();
            let uname = format!("User{}", ver.protocol());
            serve_one_263_backend_client(stream, &uname).await;
        }
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers
        .backends
        .insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.limbo.enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();

    for cver in test_versions {
        let uname = format!("User{}", cver.protocol());
        let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
        let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());

        // 1. Handshake (Login)
        let mut hs = Vec::new();
        VarInt(cver.protocol()).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        proxy.local_addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        client.write_packet(0, &hs).await.unwrap();

        // 2. Login Hello (763 uses opt-UUID bool; 764+ uses raw UUID)
        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, &uname, 16);
        if cver == ProtocolVersion::V1_20 {
            write_bool(&mut hello, false);
        } else {
            Uuid::nil().encode(&mut hello);
        }
        client.write_packet(0, &hello).await.unwrap();

        // 3. Receive Compression + LoginFinished (verify 766..=767 strict_error_handling byte!)
        loop {
            let p = client.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut r = p.body.as_ref();
                let t = VarInt::decode(&mut r).unwrap().0;
                client.set_compression((t >= 0).then_some(t as usize));
            } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
                let mut r = p.body.as_ref();
                let _uuid = Uuid::decode(&mut r).unwrap();
                let _name = read_str(&mut r).unwrap();
                let nprops = read_varint(&mut r).unwrap();
                assert_eq!(nprops, 0);
                if matches!(cver, ProtocolVersion::V1_20_5 | ProtocolVersion::V1_21) {
                    let _strict = read_bool(&mut r).expect("766/767 LoginFinished must have strict_error_handling");
                }
                assert!(r.is_empty(), "{cver}: trailing bytes in LoginFinished");
                break;
            }
        }

        // 4. Configuration phase (ONLY for 1.20.2+ / 764+!)
        if cver.has_configuration_phase() {
            client
                .write_packet(
                    maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(),
                    &[],
                )
                .await
                .unwrap();

            let skp_s2c = maps.config_s2c(cver, ConfigClientbound::SelectKnownPacks);
            let skp_c2s = maps.config_c2s(cver, ConfigServerbound::SelectKnownPacks);
            let reg_s2c = maps.config_s2c(cver, ConfigClientbound::RegistryData).unwrap();
            let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
            let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();

            let mut saw_registry = false;
            loop {
                let p = client.read_packet().await.unwrap().unwrap();
                if Some(p.id) == skp_s2c {
                    // 766+ client answers SelectKnownPacks
                    client.write_packet(skp_c2s.unwrap(), &[0u8]).await.unwrap();
                } else if p.id == reg_s2c {
                    saw_registry = true;
                    if cver <= ProtocolVersion::V1_20_3 {
                        // Must be a valid combined nameless RegistryCodec compound!
                        let mut r = p.body.as_ref();
                        let tag = read_nbt_ver(&mut r, cver).expect("764/765 legacy RegistryCodec NBT");
                        assert!(tag.as_compound().unwrap().get("minecraft:dimension_type").is_some());
                    }
                } else if p.id == cfin_s2c {
                    client.write_packet(cfin_c2s, &[]).await.unwrap();
                    break;
                }
            }
            assert!(saw_registry, "{cver}: must receive RegistryData in Configuration");
        }

        // 5. Play phase: verify Login (+ deferred UpdateTags for 763!), SystemChat, ContainerSetSlot
        let login_s2c = maps.play_s2c(cver, PlayClientbound::Login).unwrap();
        let tags_play_s2c = maps.play_s2c(cver, PlayClientbound::UpdateTags).unwrap();
        let chat_s2c = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
        let slot_s2c = maps.play_s2c(cver, PlayClientbound::ContainerSetSlot).unwrap();
        let disc_s2c = maps.play_s2c(cver, PlayClientbound::Disconnect).unwrap();

        let mut saw_login = false;
        let mut saw_763_tags = !cver.has_configuration_phase();
        if !cver.has_configuration_phase() {
            saw_763_tags = false;
        }
        let mut saw_chat = false;
        let mut saw_slot = false;

        while !(saw_login && saw_chat && saw_slot && (cver.has_configuration_phase() || saw_763_tags))
        {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == login_s2c {
                saw_login = true;
                if cver == ProtocolVersion::V1_20 {
                    // Verify 763 Play Login embeds named-root RegistryCodec!
                    let mut r = p.body.as_ref();
                    let _eid = i32::decode(&mut r).unwrap();
                    let _hc = read_bool(&mut r).unwrap();
                    let _gm = read_u8(&mut r).unwrap();
                    let _pgm = read_i8(&mut r).unwrap();
                    let nworlds = read_varint(&mut r).unwrap();
                    for _ in 0..nworlds {
                        let _ = read_str(&mut r).unwrap();
                    }
                    let codec = read_nbt_ver(&mut r, ProtocolVersion::V1_20)
                        .expect("763 Play Login must embed named-root RegistryCodec");
                    assert!(codec.as_compound().unwrap().get("minecraft:dimension_type").is_some());
                }
            } else if p.id == tags_play_s2c {
                saw_763_tags = true;
            } else if p.id == chat_s2c {
                saw_chat = true;
                let mut r = p.body.as_ref();
                if !cver.has_nbt_text() {
                    let json_str = read_str_max(&mut r, 262_144).expect("763/764 SystemChat JSON");
                    let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();
                    assert_eq!(val["text"], serde_json::json!("Hello via 26.3!"));
                    assert_eq!(val["bold"], serde_json::json!(true));
                    assert_eq!(val["clickEvent"]["action"], serde_json::json!("open_url"));
                } else {
                    let tag = read_text_ver(&mut r, cver).expect("765..=768 SystemChat NBT");
                    let c = tag.as_compound().unwrap();
                    assert_eq!(c.get_str("text"), Some("Hello via 26.3!"));
                    assert!(c.get("clickEvent").is_some(), "{cver} must receive camelCase clickEvent");
                }
            } else if p.id == slot_s2c {
                saw_slot = true;
                let mut r = p.body.as_ref();
                if cver <= ProtocolVersion::V1_21 {
                    assert_eq!(read_i8(&mut r).unwrap(), 0);
                } else {
                    assert_eq!(read_varint(&mut r).unwrap(), 0);
                }
                let _state = read_varint(&mut r).unwrap();
                assert_eq!(read_i16(&mut r).unwrap(), 36);
                if !cver.has_data_components() {
                    assert!(read_bool(&mut r).unwrap()); // present
                    let item = read_varint(&mut r).unwrap();
                    assert_eq!(
                        item,
                        maps.registry_id_by_name(RegistryKind::Item, cver, "minecraft:diamond_sword")
                            .unwrap()
                    );
                    assert_eq!(read_u8(&mut r).unwrap(), 1);
                    let tag = read_nbt_ver(&mut r, cver).expect("763..=765 legacy sword NBT");
                    let c = tag.as_compound().unwrap();
                    assert_eq!(c.get_int("Damage"), Some(7));
                    let disp = c.get("display").unwrap().as_compound().unwrap();
                    assert!(disp.get_str("Name").unwrap().contains("BeichenBlade"));
                }
            }
        }

        // 6. Send C2S Interact(entity=888, ATTACK=1, sneaking=false) -> backend checks Attack(888)!
        let interact_c2s = maps.play_c2s(cver, PlayServerbound::Interact).unwrap();
        let mut atk = Vec::new();
        write_varint(&mut atk, 888);
        write_varint(&mut atk, 1); // ATTACK
        write_bool(&mut atk, false);
        client.write_packet(interact_c2s, &atk).await.unwrap();

        // 7. Receive clean translated Play Disconnect
        let disc = client.read_packet().await.unwrap().unwrap();
        assert_eq!(disc.id, disc_s2c, "{cver}: expected Play Disconnect");
        let mut dr = disc.body.as_ref();
        let dtag = read_text_ver(&mut dr, cver).expect("Disconnect text must decode for client_ver");
        let dtext = match dtag {
            Tag::String(s) => s,
            Tag::Compound(c) => c.get_str("text").unwrap_or("").to_owned(),
            _ => String::new(),
        };
        assert!(dtext.contains("Test complete goodbye"), "{cver}: unexpected disconnect `{dtext}`");
    }

    backend_task.await.unwrap();
    proxy.shutdown().await;
}

#[tokio::test]
async fn e2e_via_forward_26_3_client_to_1_20_1_and_1_20_6_backends() {
    let maps = require_via_mappings!();

    for bver in [ProtocolVersion::V1_20, ProtocolVersion::V1_20_5] {
        let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();

        let backend_task = tokio::spawn(async move {
            let (stream, _) = backend_listener.accept().await.unwrap();
            let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
            let maps = ViaMappings::global();

            // 1. Handshake
            let hs = conn.read_packet().await.unwrap().unwrap();
            let mut r = hs.body.as_ref();
            assert_eq!(read_varint(&mut r).unwrap(), bver.protocol());

            // 2. Login Hello
            let hello = conn.read_packet().await.unwrap().unwrap();
            assert_eq!(hello.id, maps.login_c2s(bver, LoginServerbound::Hello).unwrap());

            // 3. LoginFinished
            let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
            let mut fin = Vec::new();
            Uuid::nil().encode(&mut fin);
            write_str(&mut fin, "Forward263");
            write_varint(&mut fin, 0);
            if bver == ProtocolVersion::V1_20_5 {
                write_bool(&mut fin, false); // strict_error_handling
            }
            conn.write_packet(fin_id, &fin).await.unwrap();

            // 4. Configuration (ONLY if bver == 1.20.6 / 766!)
            if bver.has_configuration_phase() {
                let ack = conn.read_packet().await.unwrap().unwrap();
                assert_eq!(
                    ack.id,
                    maps.login_c2s(bver, LoginServerbound::LoginAcknowledged).unwrap()
                );
                let cfin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
                let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
                conn.write_packet(cfin_s2c, &[]).await.unwrap();
                loop {
                    let p = conn.read_packet().await.unwrap().unwrap();
                    if p.id == cfin_c2s {
                        break;
                    }
                }
            }

            // 5. Play Login in bver format!
            let login_id = maps.play_s2c(bver, PlayClientbound::Login).unwrap();
            let mut lb = Vec::new();
            1i32.encode(&mut lb);
            write_bool(&mut lb, false); // hardcore
            if bver == ProtocolVersion::V1_20 {
                0u8.encode(&mut lb); // gm
                (-1i8).encode(&mut lb); // prev_gm
                write_varint(&mut lb, 1);
                write_str(&mut lb, "minecraft:overworld");
                let codec = build_legacy_registry_codec_nbt(ProtocolVersion::V1_20);
                try_write_nbt_ver(&mut lb, &codec, ProtocolVersion::V1_20).unwrap();
                write_str(&mut lb, "minecraft:overworld");
                write_str(&mut lb, "minecraft:overworld");
                0i64.encode(&mut lb);
                write_varint(&mut lb, 20);
                write_varint(&mut lb, 10);
                write_varint(&mut lb, 10);
                write_bool(&mut lb, false);
                write_bool(&mut lb, true);
                write_bool(&mut lb, false);
                write_bool(&mut lb, false);
                write_bool(&mut lb, false);
                write_varint(&mut lb, 0);
            } else {
                // 1.20.6 (766)
                write_varint(&mut lb, 1);
                write_str(&mut lb, "minecraft:overworld");
                write_varint(&mut lb, 20);
                write_varint(&mut lb, 10);
                write_varint(&mut lb, 10);
                write_bool(&mut lb, false);
                write_bool(&mut lb, true);
                write_bool(&mut lb, false);
                write_varint(&mut lb, 0); // dim_type_id
                write_str(&mut lb, "minecraft:overworld");
                0i64.encode(&mut lb);
                0u8.encode(&mut lb);
                (-1i8).encode(&mut lb);
                write_bool(&mut lb, false);
                write_bool(&mut lb, false);
                write_bool(&mut lb, false);
                write_varint(&mut lb, 0);
                write_bool(&mut lb, false); // enforces_secure_chat
            }
            conn.write_packet(login_id, &lb).await.unwrap();

            // 6. Send SystemChat in bver format (JSON for 763, camelCase NBT for 766)
            let chat_id = maps.play_s2c(bver, PlayClientbound::SystemChat).unwrap();
            let mut cb = Vec::new();
            if !bver.has_nbt_text() {
                write_str(&mut cb, r#"{"text":"Legacy hello!","bold":true}"#);
            } else {
                let mut c = Compound::new();
                c.put_str("text", "Legacy hello!");
                c.put_byte("bold", 1);
                write_nbt(&mut cb, &Tag::Compound(c));
            }
            write_bool(&mut cb, false);
            conn.write_packet(chat_id, &cb).await.unwrap();

            // 7. Expect C2S Interact(999, ATTACK=1) translated from 26.3 client's Attack(999)!
            let interact_id = maps.play_c2s(bver, PlayServerbound::Interact).unwrap();
            let mut saw_interact = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while tokio::time::Instant::now() < deadline {
                let p = match tokio::time::timeout(Duration::from_millis(500), conn.read_packet())
                    .await
                {
                    Ok(Ok(Some(p))) => p,
                    Err(_) => continue,
                    _ => break,
                };
                if p.id == interact_id {
                    let mut pr = p.body.as_ref();
                    if read_varint(&mut pr).unwrap_or(-1) == 999
                        && read_varint(&mut pr).unwrap_or(-1) == 1
                    {
                        saw_interact = true;
                        break;
                    }
                }
            }
            assert!(saw_interact, "{bver} backend must receive translated Interact(999, ATTACK)");
        });

        let mut cfg = ProxyConfig {
            bind: "127.0.0.1:0".into(),
            player_info_forwarding_mode: ForwardingMode::None,
            ..Default::default()
        };
        cfg.servers
            .backends
            .insert("main".into(), backend_addr.to_string());
        cfg.servers.try_order = vec!["main".into()];
        cfg.via.backend_protocols.insert("main".into(), bver.protocol());
        cfg.auth.mode = AuthMode::Disabled;
        cfg.skins.enabled = false;
        cfg.antibot.enabled = false;
        cfg.limbo.enabled = false;

        let proxy = RunningProxy::start(cfg, None).await.unwrap();
        let cver = ProtocolVersion::V26_3;

        let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
        let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());

        // Handshake (26.3)
        let mut hs = Vec::new();
        VarInt(777).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        proxy.local_addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        client.write_packet(0, &hs).await.unwrap();

        // Login Hello
        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, "Forward263", 16);
        Uuid::nil().encode(&mut hello);
        client.write_packet(0, &hello).await.unwrap();

        loop {
            let p = client.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut r = p.body.as_ref();
                let t = VarInt::decode(&mut r).unwrap().0;
                client.set_compression((t >= 0).then_some(t as usize));
            } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
                break;
            }
        }
        client
            .write_packet(
                maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(),
                &[],
            )
            .await
            .unwrap();

        // Configuration (synthetic when bver == 763, translated when bver == 766!)
        let reg_s2c = maps.config_s2c(cver, ConfigClientbound::RegistryData).unwrap();
        let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
        let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
        let mut reg_count = 0usize;
        loop {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == reg_s2c {
                reg_count += 1;
            } else if p.id == cfin_s2c {
                client.write_packet(cfin_c2s, &[]).await.unwrap();
                break;
            }
        }
        assert!(
            reg_count >= 10,
            "26.3 client against {bver} backend must receive full synced registries (got {reg_count})"
        );

        // Play: wait for Login + SystemChat
        let login_s2c = maps.play_s2c(cver, PlayClientbound::Login).unwrap();
        let chat_s2c = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
        let mut saw_login = false;
        let mut saw_chat = false;
        while !(saw_login && saw_chat) {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == login_s2c {
                saw_login = true;
            } else if p.id == chat_s2c {
                saw_chat = true;
                let mut r = p.body.as_ref();
                let tag = read_text_ver(&mut r, cver).expect("26.3 client SystemChat NBT");
                let c = tag.as_compound().unwrap();
                assert_eq!(c.get_str("text"), Some("Legacy hello!"));
                assert_eq!(c.get_byte("bold"), Some(1));
            }
        }

        // Send 26.3 Attack(999) -> must arrive at 763/766 backend as Interact(999, ATTACK)!
        let atk_c2s = maps.play_c2s(cver, PlayServerbound::Attack).unwrap();
        let mut ab = Vec::new();
        write_varint(&mut ab, 999);
        client.write_packet(atk_c2s, &ab).await.unwrap();

        backend_task.await.unwrap();
        proxy.shutdown().await;
    }
}

#[tokio::test]
async fn e2e_auth_limbo_register_and_switch_to_backend_for_1_20_1_and_1_20_2_clients() {
    let _maps = require_via_mappings!();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let limbo_versions = [ProtocolVersion::V1_20, ProtocolVersion::V1_20_2];

    let backend_task = tokio::spawn(async move {
        for ver in limbo_versions {
            let (stream, _) = backend_listener.accept().await.unwrap();
            let uname = format!("Limbo{}", ver.protocol());
            serve_one_263_backend_client(stream, &uname).await;
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("auth_limbo_120.db");
    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers
        .backends
        .insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Offline;
    cfg.auth.database = format!("sqlite://{}?mode=rwc", db_path.display());
    cfg.auth.min_password_len = 4;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.limbo.enabled = true;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let maps = ViaMappings::global();

    for cver in limbo_versions {
        let uname = format!("Limbo{}", cver.protocol());
        let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
        let mut client = McConn::new(stream, Duration::from_secs(15), PacketLimiter::unlimited());

        // 1. Handshake + Login
        let mut hs = Vec::new();
        VarInt(cver.protocol()).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "localhost", 255);
        proxy.local_addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs);
        client.write_packet(0, &hs).await.unwrap();

        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, &uname, 16);
        if cver == ProtocolVersion::V1_20 {
            write_bool(&mut hello, false);
        } else {
            Uuid::nil().encode(&mut hello);
        }
        client.write_packet(0, &hello).await.unwrap();

        loop {
            let p = client.read_packet().await.unwrap().unwrap();
            if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginCompression) {
                let mut r = p.body.as_ref();
                let t = VarInt::decode(&mut r).unwrap().0;
                client.set_compression((t >= 0).then_some(t as usize));
            } else if Some(p.id) == maps.login_s2c(cver, LoginClientbound::LoginFinished) {
                break;
            }
        }

        // 2. Enter Auth Limbo! (764 does Configuration; 763 goes straight to Limbo Play!)
        if cver.has_configuration_phase() {
            client
                .write_packet(
                    maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(),
                    &[],
                )
                .await
                .unwrap();
            let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
            let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
            loop {
                let p = client.read_packet().await.unwrap().unwrap();
                if p.id == cfin_s2c {
                    client.write_packet(cfin_c2s, &[]).await.unwrap();
                    break;
                }
            }
        }

        let login_s2c = maps.play_s2c(cver, PlayClientbound::Login).unwrap();
        let chat_s2c = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
        let start_cfg_s2c = maps.play_s2c(cver, PlayClientbound::StartConfiguration);
        let cfg_ack_c2s = maps.play_c2s(cver, PlayServerbound::ConfigurationAcknowledged);

        // Wait for Limbo Play Login + first prompt SystemChat (JSON!)
        let mut saw_limbo_login = false;
        let mut saw_limbo_chat = false;
        while !(saw_limbo_login && saw_limbo_chat) {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == login_s2c {
                saw_limbo_login = true;
            } else if p.id == chat_s2c {
                // Must decode cleanly as valid JSON for 763/764!
                let mut r = p.body.as_ref();
                let json_str = read_str_max(&mut r, 262_144).expect("Limbo prompt must be JSON");
                let _: serde_json::Value = serde_json::from_str(&json_str).expect("valid Limbo JSON");
                saw_limbo_chat = true;
            }
        }

        // 3. Send `/register secret123 secret123` (763..=765 ChatCommand wire format)
        let cmd_c2s = maps.play_c2s(cver, PlayServerbound::ChatCommand).unwrap();
        let mut cmd = Vec::new();
        write_str(&mut cmd, "register secret123 secret123");
        0i64.encode(&mut cmd); // timestamp
        0i64.encode(&mut cmd); // salt
        write_varint(&mut cmd, 0); // 0 arg sigs
        write_varint(&mut cmd, 0); // message_count
        cmd.extend_from_slice(&[0u8; 3]); // acknowledged bitset
        client.write_packet(cmd_c2s, &cmd).await.unwrap();

        // 4. Transition out of Limbo -> real 26.3 backend!
        if cver.has_configuration_phase() {
            // Expect StartConfiguration -> reply ConfigurationAcknowledged -> finish backend Config!
            loop {
                let p = client.read_packet().await.unwrap().unwrap();
                if Some(p.id) == start_cfg_s2c {
                    client.write_packet(cfg_ack_c2s.unwrap(), &[]).await.unwrap();
                    break;
                }
            }
            let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
            let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
            loop {
                let p = client.read_packet().await.unwrap().unwrap();
                if p.id == cfin_s2c {
                    client.write_packet(cfin_c2s, &[]).await.unwrap();
                    break;
                }
            }
        }

        // 5. Receive real backend's Play Login + SystemChat("Hello via 26.3!")!
        let mut saw_backend_chat = false;
        while !saw_backend_chat {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == chat_s2c {
                let mut r = p.body.as_ref();
                if let Ok(json_str) = read_str_max(&mut r, 262_144)
                    && json_str.contains("Hello via 26.3!")
                {
                    saw_backend_chat = true;
                }
            }
        }

        // 6. Send C2S Interact(888, ATTACK) so mock backend completes cleanly!
        let interact_c2s = maps.play_c2s(cver, PlayServerbound::Interact).unwrap();
        let mut atk = Vec::new();
        write_varint(&mut atk, 888);
        write_varint(&mut atk, 1);
        write_bool(&mut atk, false);
        client.write_packet(interact_c2s, &atk).await.unwrap();

        // Read final Disconnect
        let disc_s2c = maps.play_s2c(cver, PlayClientbound::Disconnect).unwrap();
        loop {
            let p = client.read_packet().await.unwrap().unwrap();
            if p.id == disc_s2c {
                break;
            }
        }
    }

    backend_task.await.unwrap();
    proxy.shutdown().await;
}

/// Regression test: proxy `PlayerControl::SendFormattedChat` (e.g. `displayOtherAccounts`, `/alert`)
/// queued during Configuration MUST be deferred until AFTER `PlayClientbound::Login` is sent to the
/// client, never emitted ahead of `Login` in Play state!
#[tokio::test]
async fn e2e_proxy_defers_ctrl_chat_until_after_play_login() {
    let maps = require_via_mappings!();
    let backend_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();

    let (cfg_reached_tx, cfg_reached_rx) = tokio::sync::oneshot::channel::<()>();
    let (allow_login_tx, allow_login_rx) = tokio::sync::oneshot::channel::<()>();

    let backend_task = tokio::spawn(async move {
        let (stream, _) = backend_listener.accept().await.unwrap();
        let mut conn = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
        let bver = ProtocolVersion::V26_3;

        let _hs = conn.read_packet().await.unwrap().unwrap();
        let _hello = conn.read_packet().await.unwrap().unwrap();
        let fin_id = maps.login_s2c(bver, LoginClientbound::LoginFinished).unwrap();
        let mut fb = Vec::new();
        Uuid::new_v4().encode(&mut fb);
        write_str(&mut fb, "DeferredChat");
        write_varint(&mut fb, 0);
        Uuid::new_v4().encode(&mut fb);
        conn.write_packet(fin_id, &fb).await.unwrap();
        let _ack = conn.read_packet().await.unwrap().unwrap();

        let _ = cfg_reached_tx.send(());
        let _ = allow_login_rx.await;

        let cfin_s2c = maps.config_s2c(bver, ConfigClientbound::FinishConfiguration).unwrap();
        conn.write_packet(cfin_s2c, &[]).await.unwrap();
        let cfin_c2s = maps.config_c2s(bver, ConfigServerbound::FinishConfiguration).unwrap();
        loop {
            let p = conn.read_packet().await.unwrap().unwrap();
            if p.id == cfin_c2s {
                break;
            }
        }

        // Delay backend Play::Login slightly so ctrl_rx is guaranteed ready before backend.read_packet()
        tokio::time::sleep(Duration::from_millis(60)).await;
        let login_s2c = maps.play_s2c(bver, PlayClientbound::Login).unwrap();
        conn.write_packet(login_s2c, &build_263_play_login()).await.unwrap();

        let disc_s2c = maps.play_s2c(bver, PlayClientbound::Disconnect).unwrap();
        let mut db = Vec::new();
        write_nbt(&mut db, &Tag::String("done".into()));
        let _ = conn.write_packet(disc_s2c, &db).await;
    });

    let mut cfg = ProxyConfig {
        bind: "127.0.0.1:0".into(),
        player_info_forwarding_mode: ForwardingMode::None,
        ..Default::default()
    };
    cfg.servers.backends.insert("main".into(), backend_addr.to_string());
    cfg.servers.try_order = vec!["main".into()];
    cfg.via.backend_protocols.insert("main".into(), 777);
    cfg.auth.mode = AuthMode::Disabled;
    cfg.skins.enabled = false;
    cfg.antibot.enabled = false;
    cfg.advanced.login_ratelimit = 0;
    cfg.limbo.enabled = false;

    let proxy = RunningProxy::start(cfg, None).await.unwrap();
    let stream = TcpStream::connect(proxy.local_addr).await.unwrap();
    let mut client = McConn::new(stream, Duration::from_secs(10), PacketLimiter::unlimited());
    let cver = ProtocolVersion::V26_3;

    let mut hs = Vec::new();
    write_varint(&mut hs, cver.protocol());
    write_str(&mut hs, "localhost");
    25565u16.encode(&mut hs);
    write_varint(&mut hs, 2);
    client.write_packet(0, &hs).await.unwrap();

    let mut hello = Vec::new();
    write_str(&mut hello, "DeferredChat");
    Uuid::new_v4().encode(&mut hello);
    client
        .write_packet(maps.login_c2s(cver, LoginServerbound::Hello).unwrap(), &hello)
        .await
        .unwrap();

    let id_comp = maps.login_s2c(cver, LoginClientbound::LoginCompression).unwrap();
    let id_fin = maps.login_s2c(cver, LoginClientbound::LoginFinished).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == id_comp {
            let mut r = p.body.as_ref();
            let t = read_varint(&mut r).unwrap();
            client.set_compression((t >= 0).then_some(t as usize));
        } else if p.id == id_fin {
            break;
        }
    }
    client
        .write_packet(maps.login_c2s(cver, LoginServerbound::LoginAcknowledged).unwrap(), &[])
        .await
        .unwrap();

    // Wait until backend is in Configuration, then queue a formatted chat via proxy control channel!
    cfg_reached_rx.await.unwrap();
    proxy.state.broadcast_formatted_chat("&e[Test] Pre-login notice");
    let _ = allow_login_tx.send(());

    let cfin_s2c = maps.config_s2c(cver, ConfigClientbound::FinishConfiguration).unwrap();
    let cfin_c2s = maps.config_c2s(cver, ConfigServerbound::FinishConfiguration).unwrap();
    loop {
        let p = client.read_packet().await.unwrap().unwrap();
        if p.id == cfin_s2c {
            client.write_packet(cfin_c2s, &[]).await.unwrap();
            break;
        }
    }

    let login_s2c = maps.play_s2c(cver, PlayClientbound::Login).unwrap();
    let chat_s2c = maps.play_s2c(cver, PlayClientbound::SystemChat).unwrap();
    let first_pkt = client.read_packet().await.unwrap().unwrap();
    assert_eq!(
        first_pkt.id, login_s2c,
        "PlayClientbound::Login MUST arrive before any queued PlayerControl SystemChat!"
    );
    let second_pkt = client.read_packet().await.unwrap().unwrap();
    assert_eq!(
        second_pkt.id, chat_s2c,
        "Deferred pre-login SystemChat must flush immediately after PlayClientbound::Login!"
    );

    backend_task.await.unwrap();
    proxy.shutdown().await;
}
