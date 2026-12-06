//! Wire-level acceptance for the villager trade path: the
//! `ClientboundMerchantOffers` encode must produce the exact
//! bytes the vanilla 26.1.2 oracle emits for the smoke's
//! librarian (one paper→emerald offer, level 1, `uses` 0,
//! `maxUses` 12, `xp` 7, price multiplier 0.05), and the
//! `ClientboundOpenScreen` menu type must resolve to
//! `minecraft:merchant` (registry id 19), not
//! `minecraft:generic_9x1` (id 0).
//!
//! The expected bytes are hand-derived from the vanilla codecs
//! (MerchantOffer.writeToStream / ClientboundMerchantOffersPacket
//! .write) and cross-checked against the minecraft-data protodef
//! layout that the live smoke's client decoder uses; the
//! field-by-field derivation is in the `merchant_wire_tests`
//! module of crates/protocol/src/packets/play_clientbound_world.rs.

use mc_data::registry;
use mc_protocol::item::{
    DataComponentExactPredicate, DataComponentPatch, ItemCost, ItemStack,
    MerchantOffer, MerchantOffers as OfferList,
};
use mc_protocol::packets::play_clientbound_world::MerchantOffers as MerchantOffersPacket;
use mc_protocol::{Decode, Encode, VarInt};

fn paper_emerald_packet() -> MerchantOffersPacket {
    MerchantOffersPacket {
        container_id: 1,
        offers: OfferList(vec![MerchantOffer {
            base_cost_a: ItemCost {
                item: mc_data::item::Item(32),
                count: 24,
                components: DataComponentExactPredicate::default(),
            },
            cost_b: None,
            result: ItemStack {
                item: mc_data::item::Item(359),
                count: 1,
                patch: DataComponentPatch::default(),
            },
            uses: 0,
            max_uses: 12,
            reward_exp: true,
            special_price_diff: 0,
            demand: 0,
            price_multiplier: 0.05,
            xp: 7,
        }]),
        villager_level: 1,
        villager_xp: 0,
        show_progress: true,
        can_restock: true,
    }
}

#[test]
fn merchant_menu_type_is_merchant() {
    // `BuiltInRegistries.MENU`: `minecraft:merchant` is
    // registry id 19; id 0 is `minecraft:generic_9x1`.
    let id = registry::protocol_id("minecraft:menu", "minecraft:merchant")
        .expect("merchant is in the menu registry");
    assert_eq!(id, 19, "minecraft:merchant resolves to id 19");
}

#[test]
fn merchant_offers_encode_matches_oracle_bytes() {
    let packet = paper_emerald_packet();
    let mut frame = Vec::new();
    VarInt(0x42).encode(&mut frame);
    packet.encode(&mut frame);
    let expected: Vec<u8> = vec![
        0x42, 0x01, 0x01, 0x20, 0x18, 0x00, 0x01, 0xe7, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
        0x00, 0x3d, 0x4c, 0xcc, 0xcd, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x01,
    ];
    assert_eq!(frame, expected, "merchant offers wire bytes match the vanilla codec layout");

    // Round-trip through the offer-list decoder.
    let mut body = Vec::new();
    packet.offers.encode(&mut body);
    let mut rest: &[u8] = &body;
    let decoded = OfferList::decode(&mut rest).expect("offer list decodes");
    assert_eq!(decoded, packet.offers);
    assert!(rest.is_empty(), "no trailing bytes");
}
