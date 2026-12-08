package main

import (
	"bytes"
	"encoding/hex"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

func marshalC2SPacket(name string, pk packet.Packet) WirePacketCase {
	buf := bytes.NewBuffer(nil)
	w := protocol.NewWriter(buf, 0)
	pk.Marshal(w)
	return WirePacketCase{
		Name:      name,
		PacketID:  pk.ID(),
		Direction: "c2s",
		HexBody:   hex.EncodeToString(buf.Bytes()),
	}
}

// EmitC2SVectors encodes canonical protocol 2225 client-to-server wire vectors
// using gophertunnel's official Marshal implementations so Rust C2S decoders
// can be verified byte-for-byte against an independent third-party client.
func EmitC2SVectors() []WirePacketCase {
	// 1. PlayerAuthInput (walk + sprint + sneak)
	moveFlags := protocol.NewInputFlags(packet.InputFlagCount)
	moveFlags.Set(packet.InputFlagUp)
	moveFlags.Set(packet.InputFlagSprinting)
	moveFlags.Set(packet.InputFlagStartSprinting)

	// 2. PlayerAuthInput with PerformBlockActions
	blockFlags := protocol.NewInputFlags(packet.InputFlagCount)
	blockFlags.Set(packet.InputFlagPerformBlockActions)

	// 3. ItemStackRequest (Swap + Take + Place + Drop + CraftRecipe)
	takeAct := &protocol.TakeStackRequestAction{}
	takeAct.Count = 1
	takeAct.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:      0,
	}
	takeAct.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}

	placeAct := &protocol.PlaceStackRequestAction{}
	placeAct.Count = 1
	placeAct.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	placeAct.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:      2,
	}

	return []WirePacketCase{
		marshalC2SPacket("RequestNetworkSettings", &packet.RequestNetworkSettings{
			ClientProtocol: protocol.CurrentProtocol,
		}),
		marshalC2SPacket("ResourcePackClientResponse", &packet.ResourcePackClientResponse{
			Response: packet.PackResponseCompleted,
		}),
		marshalC2SPacket("PlayerAuthInput_MoveSprint", &packet.PlayerAuthInput{
			Pitch:             5.0,
			Yaw:               90.0,
			HeadYaw:           90.0,
			Position:          mgl32.Vec3{10.5, 65.62, -3.5},
			MoveVector:        mgl32.Vec2{0, 1},
			InputData:         moveFlags,
			InputMode:         packet.InputModeMouse,
			PlayMode:          packet.PlayModeScreen,
			InteractionModel:  packet.InteractionModelCrosshair,
			Tick:              42,
			Delta:             mgl32.Vec3{0, 0, 0.28},
			AnalogueMoveVector: mgl32.Vec2{0, 1},
			CameraOrientation: mgl32.Vec3{0, 0, 1},
			RawMoveVector:     mgl32.Vec2{0, 1},
		}),
		marshalC2SPacket("PlayerAuthInput_BlockActions", &packet.PlayerAuthInput{
			Position:         mgl32.Vec3{10.5, 65.62, -3.5},
			InputData:        blockFlags,
			InputMode:        packet.InputModeMouse,
			PlayMode:         packet.PlayModeScreen,
			InteractionModel: packet.InteractionModelCrosshair,
			Tick:             43,
			BlockActions: protocol.Option([]protocol.PlayerBlockAction{
				{
					Action:   protocol.PlayerActionStartBreak,
					BlockPos: protocol.BlockPos{10, 63, -3},
					Face:     1,
				},
			}),
		}),
		marshalC2SPacket("ItemStackRequest", &packet.ItemStackRequest{
			Requests: []protocol.ItemStackRequest{
				{
					RequestID: 1,
					Actions: []protocol.StackRequestAction{
						&protocol.SwapStackRequestAction{
							Source: protocol.StackRequestSlotInfo{
								Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
								Slot:      0,
							},
							Destination: protocol.StackRequestSlotInfo{
								Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
								Slot:      1,
							},
						},
					},
				},
				{
					RequestID: 3,
					Actions:   []protocol.StackRequestAction{takeAct, placeAct},
				},
				{
					RequestID: 5,
					Actions: []protocol.StackRequestAction{
						&protocol.DropStackRequestAction{
							Count: 1,
							Source: protocol.StackRequestSlotInfo{
								Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
								Slot:      0,
							},
						},
					},
				},
				{
					RequestID: 7,
					Actions: []protocol.StackRequestAction{
						&protocol.CraftRecipeStackRequestAction{
							RecipeNetworkID: 1,
							NumberOfCrafts:  1,
						},
					},
				},
			},
		}),
		marshalC2SPacket("Text_Chat", &packet.Text{
			TextType:   packet.TextTypeChat,
			SourceName: "BeichenBot",
			Message:    "hello from bedrock 2225",
		}),
		marshalC2SPacket("CommandRequest", &packet.CommandRequest{
			CommandLine: "/list",
			CommandOrigin: protocol.CommandOrigin{
				Origin: protocol.CommandOriginPlayer,
			},
			Internal: false,
			Version:  "latest",
		}),
		marshalC2SPacket("PlayerAction_StartBreak", &packet.PlayerAction{
			EntityRuntimeID: 1,
			ActionType:      protocol.PlayerActionStartBreak,
			BlockPosition:   protocol.BlockPos{10, 63, -3},
			ResultPosition:  protocol.BlockPos{10, 63, -3},
			BlockFace:       1,
		}),
		marshalC2SPacket("PlayerAction_DimensionChangeDone", &packet.PlayerAction{
			EntityRuntimeID: 1,
			ActionType:      protocol.PlayerActionDimensionChangeDone,
		}),
		marshalC2SPacket("InventoryTransaction_Attack", &packet.InventoryTransaction{
			TransactionData: &protocol.UseItemOnEntityTransactionData{
				TargetEntityRuntimeID: 11,
				ActionType:            protocol.UseItemOnEntityActionAttack,
				HotBarSlot:            0,
				Position:              mgl32.Vec3{10.5, 64.0, -3.5},
				ClickedPosition:       mgl32.Vec3{12.0, 64.5, -3.5},
			},
		}),
		marshalC2SPacket("InventoryTransaction_UseItemOn", &packet.InventoryTransaction{
			TransactionData: &protocol.UseItemTransactionData{
				ActionType:       protocol.UseItemActionClickBlock,
				TriggerType:      protocol.TriggerTypePlayerInput,
				BlockPosition:    protocol.BlockPos{10, 63, -3},
				BlockFace:        1,
				HotBarSlot:       0,
				Position:         mgl32.Vec3{10.5, 64.0, -3.5},
				ClickedPosition:  mgl32.Vec3{0.5, 1.0, 0.5},
				ClientPrediction: protocol.ClientPredictionSuccess,
			},
		}),
		marshalC2SPacket("MobEquipment", &packet.MobEquipment{
			EntityRuntimeID: 1,
			InventorySlot:   0,
			HotBarSlot:      0,
			WindowID:        0,
		}),
		marshalC2SPacket("ContainerClose", &packet.ContainerClose{
			WindowID:      1,
			ContainerType: 0,
			ServerSide:    false,
		}),
		marshalC2SPacket("RequestChunkRadius", &packet.RequestChunkRadius{
			ChunkRadius: 8,
		}),
		marshalC2SPacket("SubChunkRequest", &packet.SubChunkRequest{
			Dimension: 0,
			Position:  protocol.SubChunkPos{0, 4, 0},
			Offsets:   []protocol.SubChunkOffset{{0, 0, 0}, {0, -1, 0}},
		}),
		marshalC2SPacket("ModalFormResponse_Submit", &packet.ModalFormResponse{
			FormID:       1,
			ResponseData: protocol.Option([]byte("0")),
		}),
		marshalC2SPacket("ModalFormResponse_Cancel", &packet.ModalFormResponse{
			FormID:       2,
			CancelReason: protocol.Option(uint8(packet.ModalFormCancelReasonUserClosed)),
		}),
		marshalC2SPacket("SetLocalPlayerAsInitialized", &packet.SetLocalPlayerAsInitialised{
			EntityRuntimeID: 1,
		}),
		marshalC2SPacket("NetworkStackLatency", &packet.NetworkStackLatency{
			Timestamp:     123456789,
			NeedsResponse: false,
		}),
	}
}
