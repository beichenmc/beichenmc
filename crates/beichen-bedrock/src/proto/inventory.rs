//! Bedrock Edition inventory & container packets:
//! - `ItemStackRequest` (`0x93`) & `ItemStackResponse` (`0x94`)
//! - `ContainerOpen` (`0x2E`), `ContainerClose` (`0x2F`), `ContainerSetData` (`0x33`)
//! - `MobArmorEquipment` (`0x20`), `UpdateTrade` (`0x50`)

use std::sync::atomic::{AtomicI32, Ordering};

use mc_nbt::Compound;

use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{BedrockBlockPos, BedrockIoError, BedrockReader, BedrockWriter, IoResult};
use crate::proto::nbt::{read_network_nbt_compound, write_network_nbt_compound};
use crate::proto::packets::{
    BedrockItemStack, PKT_CONTAINER_CLOSE, PKT_CONTAINER_OPEN, PKT_CONTAINER_SET_DATA,
    PKT_ITEM_STACK_REQUEST, PKT_ITEM_STACK_RESPONSE, PKT_MOB_ARMOR_EQUIPMENT,
    PKT_PLAYER_ENCHANT_OPTIONS, PKT_PLAYER_HOTBAR, PKT_UPDATE_TRADE,
};

static NEXT_STACK_NETWORK_ID: AtomicI32 = AtomicI32::new(1);

/// Allocate a unique positive Bedrock `StackNetworkID` shared across `InventoryContent`,
/// `InventorySlot`, and `ItemStackResponse`.
pub fn alloc_stack_network_id() -> i32 {
    loop {
        let cur = NEXT_STACK_NETWORK_ID.load(Ordering::Relaxed);
        let next = if cur >= i32::MAX - 1 { 1 } else { cur + 1 };
        if NEXT_STACK_NETWORK_ID
            .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return cur;
        }
    }
}

/// Full Bedrock container slot reference (`ItemStackRequestSlotInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRequestSlotInfo {
    /// Bedrock `FullContainerName.container_id` (`2225` ordinals: `28`=HotBar, `29`=Inventory, `59`=Cursor,
    /// `60`=CreatedOutput, `7`=LevelEntity/Container, `12`=CombinedHotBarAndInventory, `13`=CraftingInput, etc.)
    pub container_id: u8,
    /// Optional dynamic container ID (Bedrock 1.21.30+ bundle/dynamic storage).
    pub dynamic_id: Option<u32>,
    /// Slot index within the container.
    pub slot: u8,
    /// Server-assigned stack network ID (`0` if empty).
    pub stack_network_id: i32,
}

impl StackRequestSlotInfo {
    pub fn encode(&self, w: &mut BedrockWriter) {
        w.write_u8(self.container_id);
        match self.dynamic_id {
            Some(id) => {
                w.write_bool(true);
                w.write_u32_le(id);
            }
            None => w.write_bool(false),
        }
        w.write_u8(self.slot);
        w.write_i32_le(self.stack_network_id);
    }

    pub fn decode(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let container_id = r.read_u8()?;
        let has_dyn = r.read_bool()?;
        let dynamic_id = if has_dyn { Some(r.read_u32_le()?) } else { None };
        let slot = r.read_u8()?;
        let stack_network_id = r.read_i32_le()?;
        Ok(Self {
            container_id,
            dynamic_id,
            slot,
            stack_network_id,
        })
    }
}

/// Complete Bedrock `ItemStackRequest` (`0x93`) action variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStackRequestAction {
    Take {
        count: u8,
        source: StackRequestSlotInfo,
        destination: StackRequestSlotInfo,
    },
    Place {
        count: u8,
        source: StackRequestSlotInfo,
        destination: StackRequestSlotInfo,
    },
    Swap {
        source: StackRequestSlotInfo,
        destination: StackRequestSlotInfo,
    },
    Drop {
        count: u8,
        source: StackRequestSlotInfo,
        randomly: bool,
    },
    Destroy {
        count: u8,
        source: StackRequestSlotInfo,
    },
    Consume {
        count: u8,
        source: StackRequestSlotInfo,
    },
    Create {
        results_slot: u8,
    },
    PlaceInItemContainer {
        count: u8,
        source: StackRequestSlotInfo,
        destination: StackRequestSlotInfo,
    },
    TakeFromItemContainer {
        count: u8,
        source: StackRequestSlotInfo,
        destination: StackRequestSlotInfo,
    },
    LabTableCombine,
    BeaconPayment {
        primary_effect: i32,
        secondary_effect: i32,
    },
    MineBlock {
        hotbar_slot: i32,
        predicted_durability: i32,
        stack_network_id: i32,
    },
    CraftRecipe {
        recipe_network_id: u32,
        times_crafted: u8,
    },
    CraftRecipeAuto {
        recipe_network_id: u32,
        times_crafted: u8,
        ingredients: Vec<RecipeIngredientBrief>,
    },
    CraftCreative {
        creative_item_network_id: u32,
        times_crafted: u8,
    },
    CraftRecipeOptional {
        recipe_network_id: u32,
        filter_string_index: i32,
    },
    CraftGrindstone {
        recipe_network_id: u32,
        times_crafted: u8,
        cost: i32,
    },
    CraftLoom {
        pattern_id: String,
        times_crafted: u8,
    },
    CraftReserved {
        reserved_id: String,
        times_crafted: u8,
    },
    CraftNonImplemented,
    CraftResultsDeprecated {
        result_items: Vec<BedrockItemStack>,
        times_crafted: u8,
    },
}

/// Compact recipe ingredient descriptor used in `CraftRecipeAuto`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeIngredientBrief {
    pub descriptor_type: u8,
    pub item_name: String,
    pub item_id: i16,
    pub aux_value: i16,
    pub count: i32,
}

impl ItemStackRequestAction {
    fn write_action_header(w: &mut BedrockWriter, id: u8) {
        // BDS 2225 encodes (variant: VarUInt32, legacy_id: u8); variant skips unused ids 7 & 8.
        debug_assert!(
            id != 7 && id != 8,
            "StackRequestAction ids 7/8 are absent from protocol 2225 variant list"
        );
        let variant = if id > 8 { u32::from(id - 2) } else { u32::from(id) };
        w.write_var_u32(variant);
        w.write_u8(id);
    }

    pub fn encode(&self, w: &mut BedrockWriter) {
        match self {
            Self::Take {
                count,
                source,
                destination,
            } => {
                Self::write_action_header(w, 0);
                w.write_u8(*count);
                source.encode(w);
                destination.encode(w);
            }
            Self::Place {
                count,
                source,
                destination,
            } => {
                Self::write_action_header(w, 1);
                w.write_u8(*count);
                source.encode(w);
                destination.encode(w);
            }
            Self::Swap {
                source,
                destination,
            } => {
                Self::write_action_header(w, 2);
                source.encode(w);
                destination.encode(w);
            }
            Self::Drop {
                count,
                source,
                randomly,
            } => {
                Self::write_action_header(w, 3);
                w.write_u8(*count);
                source.encode(w);
                w.write_bool(*randomly);
            }
            Self::Destroy { count, source } => {
                Self::write_action_header(w, 4);
                w.write_u8(*count);
                source.encode(w);
            }
            Self::Consume { count, source } => {
                Self::write_action_header(w, 5);
                w.write_u8(*count);
                source.encode(w);
            }
            Self::Create { results_slot } => {
                Self::write_action_header(w, 6);
                w.write_u8(*results_slot);
            }
            Self::PlaceInItemContainer {
                count,
                source,
                destination,
            } => {
                Self::write_action_header(w, 7);
                w.write_u8(*count);
                source.encode(w);
                destination.encode(w);
            }
            Self::TakeFromItemContainer {
                count,
                source,
                destination,
            } => {
                Self::write_action_header(w, 8);
                w.write_u8(*count);
                source.encode(w);
                destination.encode(w);
            }
            Self::LabTableCombine => {
                Self::write_action_header(w, 9);
            }
            Self::BeaconPayment {
                primary_effect,
                secondary_effect,
            } => {
                Self::write_action_header(w, 10);
                w.write_var_i32(*primary_effect);
                w.write_var_i32(*secondary_effect);
            }
            Self::MineBlock {
                hotbar_slot,
                predicted_durability,
                stack_network_id,
            } => {
                Self::write_action_header(w, 11);
                w.write_var_i32(*hotbar_slot);
                w.write_var_i32(*predicted_durability);
                w.write_i32_le(*stack_network_id);
            }
            Self::CraftRecipe {
                recipe_network_id,
                times_crafted,
            } => {
                Self::write_action_header(w, 12);
                w.write_var_u32(*recipe_network_id);
                w.write_u8(*times_crafted);
            }
            Self::CraftRecipeAuto {
                recipe_network_id,
                times_crafted,
                ingredients,
            } => {
                Self::write_action_header(w, 13);
                w.write_var_u32(*recipe_network_id);
                w.write_u8(*times_crafted);
                w.write_var_u32(ingredients.len() as u32);
                let maps = crate::mapping::BedrockMappings::global();
                for ing in ingredients {
                    let variant = u32::from(ing.descriptor_type);
                    w.write_var_u32(variant);
                    w.write_u8(ing.descriptor_type);
                    match ing.descriptor_type {
                        1 => {
                            let name = if !ing.item_name.is_empty() {
                                ing.item_name.as_str()
                            } else {
                                maps.item_registry
                                    .iter()
                                    .find(|e| e.runtime_id == ing.item_id)
                                    .map(|e| e.name.as_str())
                                    .unwrap_or("minecraft:air")
                            };
                            w.write_string(name);
                            w.write_var_i32(i32::from(ing.aux_value));
                        }
                        2 => {
                            w.write_string(&ing.item_name);
                            w.write_i16_le(ing.aux_value);
                        }
                        3 => {
                            w.write_string(&ing.item_name);
                        }
                        _ => {}
                    }
                    w.write_u16_le(ing.count.clamp(0, u16::MAX as i32) as u16);
                }
            }
            Self::CraftCreative {
                creative_item_network_id,
                times_crafted,
            } => {
                Self::write_action_header(w, 14);
                w.write_var_u32(*creative_item_network_id);
                w.write_u8(*times_crafted);
            }
            Self::CraftRecipeOptional {
                recipe_network_id,
                filter_string_index,
            } => {
                Self::write_action_header(w, 15);
                w.write_var_u32(*recipe_network_id);
                w.write_i32_le(*filter_string_index);
            }
            Self::CraftGrindstone {
                recipe_network_id,
                times_crafted,
                cost,
            } => {
                Self::write_action_header(w, 16);
                w.write_i32_le(*recipe_network_id as i32);
                w.write_u8(*times_crafted);
                w.write_var_i32(*cost);
            }
            Self::CraftLoom {
                pattern_id,
                times_crafted,
            } => {
                Self::write_action_header(w, 17);
                w.write_string(pattern_id);
                w.write_u8(*times_crafted);
            }
            Self::CraftReserved {
                reserved_id,
                times_crafted,
            } => {
                Self::write_action_header(w, 18);
                w.write_string(reserved_id);
                w.write_u8(*times_crafted);
            }
            Self::CraftNonImplemented => {
                Self::write_action_header(w, 19);
            }
            Self::CraftResultsDeprecated {
                result_items,
                times_crafted,
            } => {
                Self::write_action_header(w, 20);
                w.write_var_u32(result_items.len() as u32);
                let maps = crate::mapping::BedrockMappings::global();
                for item in result_items {
                    if item.network_id != 0 {
                        w.write_var_u32(1);
                        w.write_u8(1);
                        let name = maps
                            .item_registry
                            .iter()
                            .find(|e| i32::from(e.runtime_id) == item.network_id)
                            .map(|e| e.name.as_str())
                            .unwrap_or("minecraft:stone");
                        w.write_string(name);
                        w.write_var_i32(item.metadata as i32);
                    } else {
                        w.write_var_u32(0);
                        w.write_u8(0);
                    }
                    w.write_i16_le(item.count as i16);
                    w.write_var_u32(item.block_runtime_id as u32);
                    w.write_bytes(&item.extra_data);
                }
                w.write_u8(*times_crafted);
            }
        }
    }

    pub fn decode(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let variant = r.read_var_u32()?;
        let _legacy_id = r.read_u8()?;
        let action_type: u8 = if variant >= 7 {
            u8::try_from(variant + 2)
                .map_err(|_| BedrockIoError::Invalid("unknown ItemStackRequest action"))?
        } else {
            variant as u8
        };
        match action_type {
            0 => Ok(Self::Take {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
                destination: StackRequestSlotInfo::decode(r)?,
            }),
            1 => Ok(Self::Place {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
                destination: StackRequestSlotInfo::decode(r)?,
            }),
            2 => Ok(Self::Swap {
                source: StackRequestSlotInfo::decode(r)?,
                destination: StackRequestSlotInfo::decode(r)?,
            }),
            3 => Ok(Self::Drop {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
                randomly: r.read_bool()?,
            }),
            4 => Ok(Self::Destroy {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
            }),
            5 => Ok(Self::Consume {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
            }),
            6 => Ok(Self::Create {
                results_slot: r.read_u8()?,
            }),
            7 => Ok(Self::PlaceInItemContainer {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
                destination: StackRequestSlotInfo::decode(r)?,
            }),
            8 => Ok(Self::TakeFromItemContainer {
                count: r.read_u8()?,
                source: StackRequestSlotInfo::decode(r)?,
                destination: StackRequestSlotInfo::decode(r)?,
            }),
            9 => Ok(Self::LabTableCombine),
            10 => Ok(Self::BeaconPayment {
                primary_effect: r.read_var_i32()?,
                secondary_effect: r.read_var_i32()?,
            }),
            11 => Ok(Self::MineBlock {
                hotbar_slot: r.read_var_i32()?,
                predicted_durability: r.read_var_i32()?,
                stack_network_id: r.read_i32_le()?,
            }),
            12 => Ok(Self::CraftRecipe {
                recipe_network_id: r.read_var_u32()?,
                times_crafted: r.read_u8()?,
            }),
            13 => {
                // BDS 1.26.66.1 (2225) AutoCraftRecipeStackRequestAction:
                // recipe_network_id (VarUInt32), number_of_crafts (u8), ingredients (VarUInt32 slice of StackRequestItemDescriptorCount).
                let recipe_network_id = r.read_var_u32()?;
                let times_crafted = r.read_u8()?;
                let ing_count = r.read_var_u32()? as usize;
                if ing_count > 64 {
                    return Err(BedrockIoError::LengthLimit(ing_count, 64));
                }
                let maps = crate::mapping::BedrockMappings::global();
                let mut ingredients = Vec::with_capacity(ing_count);
                for _ in 0..ing_count {
                    let variant = r.read_var_u32()?;
                    let _legacy_id = r.read_u8()?;
                    let (item_name, item_id, aux_value) = match variant {
                        0 => (String::new(), 0, 0),
                        1 => {
                            let name = r.read_string(256)?;
                            let meta = r.read_var_i32()?;
                            let id = maps
                                .item_registry
                                .iter()
                                .find(|e| e.name == name)
                                .map(|e| e.runtime_id)
                                .unwrap_or(0);
                            (name, id, meta as i16)
                        }
                        2 => {
                            let expr = r.read_string(256)?;
                            let ver = r.read_i16_le()?;
                            (expr, 0, ver)
                        }
                        3 => {
                            let tag = r.read_string(256)?;
                            (tag, 0, 0)
                        }
                        _ => {
                            return Err(BedrockIoError::Invalid(
                                "unknown StackRequestItemDescriptorCount variant",
                            ));
                        }
                    };
                    let count = i32::from(r.read_u16_le()?);
                    ingredients.push(RecipeIngredientBrief {
                        descriptor_type: variant as u8,
                        item_name,
                        item_id,
                        aux_value,
                        count,
                    });
                }
                Ok(Self::CraftRecipeAuto {
                    recipe_network_id,
                    times_crafted,
                    ingredients,
                })
            }
            14 => Ok(Self::CraftCreative {
                creative_item_network_id: r.read_var_u32()?,
                times_crafted: r.read_u8()?,
            }),
            15 => Ok(Self::CraftRecipeOptional {
                recipe_network_id: r.read_var_u32()?,
                filter_string_index: r.read_i32_le()?,
            }),
            16 => Ok(Self::CraftGrindstone {
                recipe_network_id: r.read_i32_le()? as u32,
                times_crafted: r.read_u8()?,
                cost: r.read_var_i32()?,
            }),
            17 => Ok(Self::CraftLoom {
                pattern_id: r.read_string(256)?,
                times_crafted: r.read_u8()?,
            }),
            18 => Ok(Self::CraftReserved {
                reserved_id: r.read_string(256)?,
                times_crafted: r.read_u8()?,
            }),
            19 => Ok(Self::CraftNonImplemented),
            20 => {
                // BDS 1.26.66.1 (2225) CraftResultsDeprecatedStackRequestAction:
                // VarUInt32 slice of StackRequestItem (Cereal descriptor + i16 count + VarUInt32 block_rid + ByteSlice extraData), u8 times_crafted.
                let count = r.read_var_u32()? as usize;
                if count > 64 {
                    return Err(BedrockIoError::LengthLimit(count, 64));
                }
                let maps = crate::mapping::BedrockMappings::global();
                let mut result_items = Vec::with_capacity(count);
                for _ in 0..count {
                    let variant = r.read_var_u32()?;
                    let _legacy_variant = r.read_u8()?;
                    let (network_id, metadata) = if variant == 1 {
                        let identifier = r.read_string(256)?;
                        let meta = r.read_var_i32()? as u32;
                        let nid = maps
                            .item_registry
                            .iter()
                            .find(|e| e.name == identifier)
                            .map(|e| i32::from(e.runtime_id))
                            .unwrap_or(0);
                        (nid, meta)
                    } else if variant == 0 {
                        (0, 0)
                    } else {
                        return Err(BedrockIoError::Invalid(
                            "unknown StackRequestItem descriptor variant",
                        ));
                    };
                    let item_count = r.read_i16_le()?.max(0) as u16;
                    let block_runtime_id = r.read_var_u32()? as i32;
                    let extra_data = r.read_bytes(16 * 1024)?.to_vec();
                    result_items.push(BedrockItemStack {
                        network_id,
                        count: item_count,
                        metadata,
                        block_runtime_id,
                        extra_data,
                    });
                }
                let times_crafted = r.read_u8()?;
                Ok(Self::CraftResultsDeprecated {
                    result_items,
                    times_crafted,
                })
            }
            _ => Err(BedrockIoError::Invalid("unknown ItemStackRequest action")),
        }
    }
}

/// One request entry inside `ItemStackRequest` (`0x93`) or inline inside `PlayerAuthInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackRequestEntry {
    pub request_id: i32,
    pub actions: Vec<ItemStackRequestAction>,
    pub filter_strings: Vec<String>,
    pub filter_cause: i32,
}

impl ItemStackRequestEntry {
    pub fn encode(&self, w: &mut BedrockWriter) {
        w.write_var_i32(self.request_id);
        w.write_var_u32(self.actions.len() as u32);
        for act in &self.actions {
            act.encode(w);
        }
        w.write_var_u32(self.filter_strings.len() as u32);
        for s in &self.filter_strings {
            w.write_string(s);
        }
        w.write_i32_le(self.filter_cause);
    }

    pub fn decode(r: &mut BedrockReader<'_>) -> IoResult<Self> {
        let request_id = r.read_var_i32()?;
        let act_count = r.read_var_u32()? as usize;
        if act_count > 64 {
            return Err(BedrockIoError::LengthLimit(act_count, 64));
        }
        let mut actions = Vec::with_capacity(act_count);
        for _ in 0..act_count {
            actions.push(ItemStackRequestAction::decode(r)?);
        }
        let filter_count = r.read_var_u32()? as usize;
        if filter_count > 64 {
            return Err(BedrockIoError::LengthLimit(filter_count, 64));
        }
        let mut filter_strings = Vec::with_capacity(filter_count);
        for _ in 0..filter_count {
            filter_strings.push(r.read_string(512)?);
        }
        let filter_cause = r.read_i32_le()?;
        Ok(Self {
            request_id,
            actions,
            filter_strings,
            filter_cause,
        })
    }
}

pub fn encode_item_stack_request(requests: &[ItemStackRequestEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(requests.len() * 32 + 8);
    w.write_var_u32(requests.len() as u32);
    for req in requests {
        req.encode(&mut w);
    }
    RawBedrockPacket::new(PKT_ITEM_STACK_REQUEST, w.into_bytes())
}

pub fn decode_item_stack_request(body: &[u8]) -> IoResult<Vec<ItemStackRequestEntry>> {
    let mut r = BedrockReader::new(body);
    let count = r.read_var_u32()? as usize;
    if count > 64 {
        return Err(BedrockIoError::LengthLimit(count, 64));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(ItemStackRequestEntry::decode(&mut r)?);
    }
    Ok(out)
}

/// `ItemStackResponse` (`0x94`) status byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ItemStackResponseStatus {
    Ok = 0,
    Error = 1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackResponseSlot {
    pub slot: u8,
    pub hotbar_slot: u8,
    pub count: u8,
    pub stack_network_id: i32,
    pub custom_name: String,
    pub filtered_custom_name: String,
    pub durability_correction: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackResponseContainer {
    pub container_id: u8,
    pub dynamic_id: Option<u32>,
    pub slots: Vec<ItemStackResponseSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackResponseEntry {
    pub status: ItemStackResponseStatus,
    pub request_id: i32,
    pub containers: Vec<ItemStackResponseContainer>,
}

pub fn encode_item_stack_response(responses: &[ItemStackResponseEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(responses.len() * 32 + 8);
    w.write_var_u32(responses.len() as u32);
    for resp in responses {
        w.write_u8(resp.status as u8);
        w.write_var_i32(resp.request_id);
        if resp.status == ItemStackResponseStatus::Ok {
            w.write_var_u32(resp.containers.len() as u32);
            for c in &resp.containers {
                w.write_u8(c.container_id);
                match c.dynamic_id {
                    Some(id) => {
                        w.write_bool(true);
                        w.write_u32_le(id);
                    }
                    None => w.write_bool(false),
                }
                w.write_var_u32(c.slots.len() as u32);
                for s in &c.slots {
                    w.write_u8(s.slot);
                    w.write_u8(s.hotbar_slot);
                    w.write_u8(s.count);
                    w.write_var_i32(s.stack_network_id);
                    w.write_string(&s.custom_name);
                    w.write_string(&s.filtered_custom_name);
                    w.write_var_i32(s.durability_correction);
                }
            }
        }
    }
    RawBedrockPacket::new(PKT_ITEM_STACK_RESPONSE, w.into_bytes())
}

/// Encode `ItemStackResponse` (`0x94`) for BDS `1.26.66.1` (`2225+`, verified against `gophertunnel@v1.63.1`):
/// `ContainerInfo`, `StackNetworkID`, and `FilteredCustomName` are each prefixed by an explicit `Optional` bool.
pub fn encode_item_stack_response_v2225(responses: &[ItemStackResponseEntry]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(responses.len() * 32 + 8);
    w.write_var_u32(responses.len() as u32);
    for resp in responses {
        w.write_u8(resp.status as u8);
        w.write_var_i32(resp.request_id);
        let has_containers =
            resp.status == ItemStackResponseStatus::Ok && !resp.containers.is_empty();
        w.write_bool(has_containers);
        if has_containers {
            w.write_var_u32(resp.containers.len() as u32);
            for c in &resp.containers {
                w.write_u8(c.container_id);
                match c.dynamic_id {
                    Some(id) => {
                        w.write_bool(true);
                        w.write_u32_le(id);
                    }
                    None => w.write_bool(false),
                }
                w.write_var_u32(c.slots.len() as u32);
                for s in &c.slots {
                    w.write_u8(s.slot);
                    w.write_u8(s.hotbar_slot);
                    w.write_u8(s.count);
                    if s.stack_network_id > 0 {
                        w.write_bool(true);
                        w.write_var_i32(s.stack_network_id);
                    } else {
                        w.write_bool(false);
                    }
                    w.write_string(&s.custom_name);
                    if !s.filtered_custom_name.is_empty() {
                        w.write_bool(true);
                        w.write_string(&s.filtered_custom_name);
                    } else {
                        w.write_bool(false);
                    }
                    w.write_var_i32(s.durability_correction);
                }
            }
        }
    }
    RawBedrockPacket::new(PKT_ITEM_STACK_RESPONSE, w.into_bytes())
}

pub fn decode_item_stack_response(body: &[u8]) -> IoResult<Vec<ItemStackResponseEntry>> {
    let mut r = BedrockReader::new(body);
    let count = r.read_var_u32()? as usize;
    if count > 64 {
        return Err(BedrockIoError::LengthLimit(count, 64));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let status = if r.read_u8()? == 0 {
            ItemStackResponseStatus::Ok
        } else {
            ItemStackResponseStatus::Error
        };
        let request_id = r.read_var_i32()?;
        let mut containers = Vec::new();
        if status == ItemStackResponseStatus::Ok {
            let c_count = r.read_var_u32()? as usize;
            if c_count > 64 {
                return Err(BedrockIoError::LengthLimit(c_count, 64));
            }
            for _ in 0..c_count {
                let container_id = r.read_u8()?;
                let dynamic_id = if r.read_bool()? {
                    Some(r.read_u32_le()?)
                } else {
                    None
                };
                let s_count = r.read_var_u32()? as usize;
                if s_count > 128 {
                    return Err(BedrockIoError::LengthLimit(s_count, 128));
                }
                let mut slots = Vec::with_capacity(s_count);
                for _ in 0..s_count {
                    slots.push(ItemStackResponseSlot {
                        slot: r.read_u8()?,
                        hotbar_slot: r.read_u8()?,
                        count: r.read_u8()?,
                        stack_network_id: r.read_var_i32()?,
                        custom_name: r.read_string(256)?,
                        filtered_custom_name: r.read_string(256)?,
                        durability_correction: r.read_var_i32()?,
                    });
                }
                containers.push(ItemStackResponseContainer {
                    container_id,
                    dynamic_id,
                    slots,
                });
            }
        }
        out.push(ItemStackResponseEntry {
            status,
            request_id,
            containers,
        });
    }
    Ok(out)
}

/// Encode `ContainerOpen` (`0x2E`).
pub fn encode_container_open(
    window_id: u8,
    container_type: u8,
    pos: BedrockBlockPos,
    target_entity_unique_id: i64,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(24);
    w.write_u8(window_id);
    w.write_u8(container_type);
    w.write_u_block_pos(pos);
    w.write_var_i64(target_entity_unique_id);
    RawBedrockPacket::new(PKT_CONTAINER_OPEN, w.into_bytes())
}

/// Encode `ContainerClose` (`0x2F`).
pub fn encode_container_close(
    window_id: u8,
    container_type: u8,
    server_initiated: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(4);
    w.write_u8(window_id);
    w.write_u8(container_type);
    w.write_bool(server_initiated);
    RawBedrockPacket::new(PKT_CONTAINER_CLOSE, w.into_bytes())
}

/// Encode `ContainerSetData` (`0x33`) — e.g. furnace cook/burn progress, brewing stand time.
pub fn encode_container_set_data(window_id: u8, property: i32, value: i32) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(12);
    w.write_u8(window_id);
    w.write_var_i32(property);
    w.write_var_i32(value);
    RawBedrockPacket::new(PKT_CONTAINER_SET_DATA, w.into_bytes())
}

/// Encode `MobArmorEquipment` (`0x20`).
pub fn encode_mob_armor_equipment(
    runtime_id: u64,
    helmet: &BedrockItemStack,
    chestplate: &BedrockItemStack,
    leggings: &BedrockItemStack,
    boots: &BedrockItemStack,
    body: &BedrockItemStack,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(64);
    w.write_var_u64(runtime_id);
    helmet.encode(&mut w);
    chestplate.encode(&mut w);
    leggings.encode(&mut w);
    boots.encode(&mut w);
    body.encode(&mut w);
    RawBedrockPacket::new(PKT_MOB_ARMOR_EQUIPMENT, w.into_bytes())
}

/// Encode `UpdateTrade` (`0x50`) — villager/wandering trader offers.
#[allow(clippy::too_many_arguments)]
pub fn encode_update_trade(
    window_id: u8,
    window_type: u8,
    size: i32,
    trade_tier: i32,
    villager_unique_id: i64,
    player_unique_id: i64,
    display_name: &str,
    new_trading_ui: bool,
    using_economy_trade: bool,
    offers_nbt: &Compound,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(128);
    w.write_u8(window_id);
    w.write_u8(window_type);
    w.write_var_i32(size);
    w.write_var_i32(trade_tier);
    w.write_var_i64(villager_unique_id);
    w.write_var_i64(player_unique_id);
    w.write_string(display_name);
    w.write_bool(new_trading_ui);
    w.write_bool(using_economy_trade);
    write_network_nbt_compound(&mut w, "", offers_nbt);
    RawBedrockPacket::new(PKT_UPDATE_TRADE, w.into_bytes())
}

/// Decode `UpdateTrade` (`0x50`) offers NBT (for roundtrip tests).
pub fn decode_update_trade_display_and_nbt(body: &[u8]) -> IoResult<(u8, String, Compound)> {
    let mut r = BedrockReader::new(body);
    let window_id = r.read_u8()?;
    let _window_type = r.read_u8()?;
    let _size = r.read_var_i32()?;
    let _tier = r.read_var_i32()?;
    let _villager_id = r.read_var_i64()?;
    let _player_id = r.read_var_i64()?;
    let display_name = r.read_string(256)?;
    let _new_ui = r.read_bool()?;
    let _econ = r.read_bool()?;
    let (_, nbt) = read_network_nbt_compound(&mut r)?;
    Ok((window_id, display_name, nbt))
}

/// Encode `PlayerHotBar` (`0x30`) — selects the active hotbar slot on the client.
pub fn encode_player_hotbar(
    selected_slot: u32,
    window_id: u8,
    select_hotbar_slot: bool,
) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(8);
    w.write_var_u32(selected_slot);
    w.write_u8(window_id);
    w.write_bool(select_hotbar_slot);
    RawBedrockPacket::new(PKT_PLAYER_HOTBAR, w.into_bytes())
}

/// One enchantment `(enchant_type, level)` inside [`BedrockEnchantmentOption`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockEnchantmentInstance {
    pub enchant_type: u8,
    pub level: u8,
}

/// One enchanting-table option inside `PlayerEnchantOptions` (`0x92`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockEnchantmentOption {
    pub cost: u8,
    pub slot: i32,
    pub equip_enchantments: Vec<BedrockEnchantmentInstance>,
    pub held_enchantments: Vec<BedrockEnchantmentInstance>,
    pub self_enchantments: Vec<BedrockEnchantmentInstance>,
    pub name: String,
    pub recipe_network_id: u32,
}

/// Encode `PlayerEnchantOptions` (`0x92`) matching Bedrock `2225`.
pub fn encode_player_enchant_options(options: &[BedrockEnchantmentOption]) -> RawBedrockPacket {
    let mut w = BedrockWriter::with_capacity(options.len() * 32 + 8);
    w.write_var_u32(options.len() as u32);
    for opt in options {
        w.write_u8(opt.cost);
        w.write_i32_le(opt.slot);
        for group in [
            &opt.equip_enchantments,
            &opt.held_enchantments,
            &opt.self_enchantments,
        ] {
            w.write_var_u32(group.len() as u32);
            for e in group {
                w.write_u8(e.enchant_type);
                w.write_u8(e.level);
            }
        }
        w.write_string(&opt.name);
        w.write_var_u32(opt.recipe_network_id);
    }
    RawBedrockPacket::new(PKT_PLAYER_ENCHANT_OPTIONS, w.into_bytes())
}
