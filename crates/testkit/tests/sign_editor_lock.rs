//! `SignBlockEntity.playerWhoMayEdit` (`SignBlockEntity`): an open editor locks the sign to its
//! player (`SignBlock.otherPlayerIsEditingSign`, `SignBlock`). The lock lapses once that player is
//! too far from the sign (`playerIsTooFarAwayToEdit`, `SignBlockEntity`: not `isWithinBlockInteractionRange(pos, 4.0)`),
//! which the sign's own tick checks (`SignBlockEntity.tick`).

use beichen_server::gameplay::blocks;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::BlockHitResult;

const OWNER: &str = "SignOwner";
const RIVAL: &str = "SignRival";
const SIGN: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let owner = FakeClient::connect(&mut srv, OWNER);
    let rival = FakeClient::connect(&mut srv, RIVAL);
    for name in [OWNER, RIVAL] {
        srv.tp(name, 0.5, 201.0, 0.5);
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    (srv, owner, rival)
}

/// A right-click on the sign's front face by `name`, the way `ServerboundUseItemOnPacket` reaches `SignBlock`.
fn click(srv: &mut TestServer, name: &str) {
    let eid = srv.eid(name);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        BlockHitResult {
            pos: SIGN,
            direction: 1,
            cursor: Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        0,
        0,
    );
}

fn editor_opens(c: &FakeClient) -> usize {
    c.packets().iter().filter(|(id, _)| *id == wp::OpenSignEditor::ID).count()
}

#[test]
fn a_rival_is_refused_while_the_owner_holds_the_sign() {
    let (mut srv, mut owner, mut rival) = boot();
    click(&mut srv, OWNER);
    owner.sync(&mut srv, 2);
    assert_eq!(editor_opens(&owner), 1, "the owner opens the editor");

    let rival_before = editor_opens(&rival);
    click(&mut srv, RIVAL);
    rival.sync(&mut srv, 2);
    assert_eq!(editor_opens(&rival), rival_before, "the rival is refused: otherPlayerIsEditingSign");

    let owner_before = editor_opens(&owner);
    click(&mut srv, OWNER);
    owner.sync(&mut srv, 2);
    assert_eq!(editor_opens(&owner), owner_before + 1, "the owner may reopen the sign");
}

#[test]
fn the_owner_within_reach_keeps_the_lock_across_ticks() {
    let (mut srv, mut owner, mut rival) = boot();
    click(&mut srv, OWNER);
    owner.sync(&mut srv, 2);
    // 5.5 blocks from the sign's near face: inside blockInteractionRange (4.5) + 4.0 (`Player`).
    srv.tp(OWNER, 8.5, 201.0, 0.5);
    srv.tick_n(5);
    let rival_before = editor_opens(&rival);
    click(&mut srv, RIVAL);
    rival.sync(&mut srv, 2);
    assert_eq!(editor_opens(&rival), rival_before, "the lock holds while the owner stays in reach");
}

#[test]
fn the_lock_lapses_once_the_owner_walks_out_of_reach() {
    let (mut srv, mut owner, mut rival) = boot();
    click(&mut srv, OWNER);
    owner.sync(&mut srv, 2);
    // About 17 blocks from the sign: past blockInteractionRange (4.5) + 4.0, so the sign's tick clears it.
    srv.tp(OWNER, 20.5, 201.0, 0.5);
    srv.tick_n(1);
    let rival_before = editor_opens(&rival);
    click(&mut srv, RIVAL);
    rival.sync(&mut srv, 2);
    assert_eq!(
        editor_opens(&rival),
        rival_before + 1,
        "the rival opens the sign once the stale owner was cleared (SignBlockEntity)"
    );
}

/// A hanging sign is a sign for the editor lock: `CeilingHangingSignBlock` and `WallHangingSignBlock` tick their
/// `SignBlockEntity` (`CeilingHangingSignBlock`, `WallHangingSignBlock`;
/// `HangingSignBlockEntity extends SignBlockEntity`, `HangingSignBlockEntity`), so the owner's lock stays
/// through each tick and only lapses when the owner is too far away (`SignBlockEntity`).
#[test]
fn a_hanging_sign_keeps_its_editor_lock_across_ticks() {
    let (mut srv, mut owner, mut rival) = boot();
    srv.cmd("setblock 2 201 0 minecraft:oak_hanging_sign");
    srv.tick_n(2);
    click(&mut srv, OWNER);
    owner.sync(&mut srv, 2);
    assert_eq!(editor_opens(&owner), 1, "the owner opens the hanging sign's editor");
    srv.tick_n(3);
    let rival_before = editor_opens(&rival);
    click(&mut srv, RIVAL);
    rival.sync(&mut srv, 2);
    assert_eq!(
        editor_opens(&rival),
        rival_before,
        "the rival is refused while the owner holds the hanging sign"
    );
}
