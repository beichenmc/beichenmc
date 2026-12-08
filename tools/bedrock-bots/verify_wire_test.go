package main

import (
	"bytes"
	"encoding/hex"
	"os"
	"path/filepath"
	"testing"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

func TestVerifyWirePacketRoundtrip(t *testing.T) {
	// Encode a valid PlayStatus packet with gophertunnel and verify VerifyWirePacket accepts it.
	buf := bytes.NewBuffer(nil)
	w := protocol.NewWriter(buf, 0)
	(&packet.PlayStatus{Status: packet.PlayStatusLoginSuccess}).Marshal(w)

	okRes := VerifyWirePacket(WirePacketCase{
		Name:      "PlayStatus",
		PacketID:  packet.IDPlayStatus,
		Direction: "s2c",
		HexBody:   hex.EncodeToString(buf.Bytes()),
	})
	if !okRes.Passed {
		t.Fatalf("expected PlayStatus to pass, got: %+v", okRes)
	}

	// Trailing extra byte MUST be rejected!
	extra := append(buf.Bytes(), 0xFF)
	badRes := VerifyWirePacket(WirePacketCase{
		Name:      "PlayStatusTrailing",
		PacketID:  packet.IDPlayStatus,
		Direction: "s2c",
		HexBody:   hex.EncodeToString(extra),
	})
	if badRes.Passed || badRes.TrailingBytes != 1 {
		t.Fatalf("expected 1 trailing byte failure, got: %+v", badRes)
	}

	// Truncated packet MUST be rejected!
	truncRes := VerifyWirePacket(WirePacketCase{
		Name:      "PlayStatusTruncated",
		PacketID:  packet.IDPlayStatus,
		Direction: "s2c",
		HexBody:   "00",
	})
	if truncRes.Passed {
		t.Fatalf("expected truncated packet failure, got: %+v", truncRes)
	}
}

func TestEmitC2SVectorsSelfVerify(t *testing.T) {
	vecs := EmitC2SVectors()
	if len(vecs) < 15 {
		t.Fatalf("expected >=15 C2S vectors, got %d", len(vecs))
	}
	for _, tc := range vecs {
		res := VerifyWirePacket(tc)
		if !res.Passed {
			t.Fatalf("C2S vector %s (0x%02X) failed self-verify: %+v", tc.Name, tc.PacketID, res)
		}
	}
}

func TestLoadWireSummaryUnwrapsSuiteOutput(t *testing.T) {
	dir := t.TempDir()
	wrappedPath := filepath.Join(dir, "suite.json")
	wrappedJSON := `{"all_passed":true,"wire_summary":{"ping_protocol":2225,"ping_version":"1.26.66","login_succeeded":true,"item_registry_count":2080}}`
	if err := os.WriteFile(wrappedPath, []byte(wrappedJSON), 0o644); err != nil {
		t.Fatal(err)
	}
	ws, err := loadWireSummary(wrappedPath)
	if err != nil {
		t.Fatalf("loadWireSummary wrapped failed: %v", err)
	}
	if ws.PingProtocol != 2225 || ws.ItemRegistryCount != 2080 || !ws.LoginSucceeded {
		t.Fatalf("unexpected unwrapped summary: %+v", ws)
	}

	barePath := filepath.Join(dir, "bare.json")
	bareJSON := `{"ping_protocol":2225,"ping_version":"1.26.66","login_succeeded":true,"item_registry_count":2080}`
	if err := os.WriteFile(barePath, []byte(bareJSON), 0o644); err != nil {
		t.Fatal(err)
	}
	ws2, err := loadWireSummary(barePath)
	if err != nil {
		t.Fatalf("loadWireSummary bare failed: %v", err)
	}
	if ws2.PingProtocol != 2225 || ws2.ItemRegistryCount != 2080 {
		t.Fatalf("unexpected bare summary: %+v", ws2)
	}
}

func encodeTestPacket(pk packet.Packet) string {
	buf := bytes.NewBuffer(nil)
	w := protocol.NewWriter(buf, 0)
	pk.Marshal(w)
	return hex.EncodeToString(buf.Bytes())
}

func TestVerifyWirePacketDecodedFieldsAndExpect(t *testing.T) {
	// 1. BlockActorData at odd Y=65 (catches UBlockPos -33 bug) + double-chest pairx/pairz.
	bePkt := &packet.BlockActorData{
		Position: protocol.BlockPos{10, 65, -4},
		NBTData: map[string]any{
			"id":    "Chest",
			"pairx": int32(11),
			"pairz": int32(-4),
		},
	}
	resBE := VerifyWirePacket(WirePacketCase{
		Name:      "BlockEntityData_Y65",
		PacketID:  packet.IDBlockActorData,
		Direction: "s2c",
		HexBody:   encodeTestPacket(bePkt),
		Expect:    map[string]any{"y": 65, "nbt_id": "Chest", "pairx": 11, "pairz": -4},
	})
	if !resBE.Passed {
		t.Fatalf("BlockEntityData_Y65 failed: %+v", resBE)
	}
	resBEBad := VerifyWirePacket(WirePacketCase{
		Name:      "BlockEntityData_WrongY",
		PacketID:  packet.IDBlockActorData,
		Direction: "s2c",
		HexBody:   encodeTestPacket(bePkt),
		Expect:    map[string]any{"y": -33},
	})
	if resBEBad.Passed {
		t.Fatalf("expected BlockEntityData mismatch on y=-33 to fail, got pass")
	}

	// 2. MoveActorAbsolute with yaw ~ 270 deg (catches ByteFloat i8 saturation to 178.6 deg).
	movePkt := &packet.MoveActorAbsolute{
		EntityRuntimeID: 11,
		Flags:           packet.MoveFlagOnGround,
		Position:        mgl32.Vec3{1.5, 65.0, -2.5},
		Rotation:        mgl32.Vec3{0.0, 270.0, 270.0},
	}
	resMove := VerifyWirePacket(WirePacketCase{
		Name:      "MoveActorAbsolute_Yaw270",
		PacketID:  packet.IDMoveActorAbsolute,
		Direction: "s2c",
		HexBody:   encodeTestPacket(movePkt),
		Expect:    map[string]any{"yaw": 270.0, "head_yaw": 270.0},
	})
	if !resMove.Passed {
		t.Fatalf("MoveActorAbsolute_Yaw270 failed: %+v", resMove)
	}

	// 3. BossEvent Hide/Remove carries all 7 mandatory fields in 2225.
	bossPkt := &packet.BossEvent{
		BossEntityUniqueID: 99,
		EventType:          packet.BossEventHide,
		BossBarTitle:       "",
		HealthPercentage:   0.0,
		Colour:             packet.BossEventColourPurple,
		Overlay:            packet.BossEventOverlayProgress,
	}
	resBoss := VerifyWirePacket(WirePacketCase{
		Name:      "BossEventRemove",
		PacketID:  packet.IDBossEvent,
		Direction: "s2c",
		HexBody:   encodeTestPacket(bossPkt),
		Expect:    map[string]any{"event_type": packet.BossEventHide, "boss_entity_unique_id": 99},
	})
	if !resBoss.Passed {
		t.Fatalf("BossEventRemove failed: %+v", resBoss)
	}

	// 4. SubChunk multi-entry count == 2.
	subPkt := &packet.SubChunk{
		CacheEnabled: false,
		Dimension:    0,
		Position:     protocol.SubChunkPos{0, 4, 0},
		SubChunkEntries: []protocol.SubChunkEntry{
			{Offset: protocol.SubChunkOffset{0, 0, 0}, Result: protocol.SubChunkResultSuccessAllAir},
			{Offset: protocol.SubChunkOffset{0, 1, 0}, Result: protocol.SubChunkResultSuccessAllAir},
		},
	}
	resSub := VerifyWirePacket(WirePacketCase{
		Name:      "SubChunk_MultiEntry",
		PacketID:  packet.IDSubChunk,
		Direction: "s2c",
		HexBody:   encodeTestPacket(subPkt),
		Expect:    map[string]any{"entries": 2},
	})
	if !resSub.Passed {
		t.Fatalf("SubChunk_MultiEntry failed: %+v", resSub)
	}

	// 5. PlaySound Y=101 and loop_count=-1.
	sndPkt := &packet.PlaySound{
		SoundName: "random.orb",
		Position:  mgl32.Vec3{1.0, 101.0, -2.0},
		Volume:    1.0,
		Pitch:     1.0,
		LoopCount: -1,
	}
	resSnd := VerifyWirePacket(WirePacketCase{
		Name:      "PlaySound_Y101",
		PacketID:  packet.IDPlaySound,
		Direction: "s2c",
		HexBody:   encodeTestPacket(sndPkt),
		Expect:    map[string]any{"y": 101.0, "loop_count": -1, "sound_name": "random.orb"},
	})
	if !resSnd.Passed {
		t.Fatalf("PlaySound_Y101 failed: %+v", resSnd)
	}

	// 6. UpdateSubChunkBlocks at Y=65.
	usbPkt := &packet.UpdateSubChunkBlocks{
		Position: protocol.BlockPos{0, 65, 0},
		Blocks: []protocol.BlockChangeEntry{{
			BlockPos:       protocol.BlockPos{1, 65, 2},
			BlockRuntimeID: 42,
			Flags:          3,
		}},
	}
	resUSB := VerifyWirePacket(WirePacketCase{
		Name:      "UpdateSubChunkBlocks_Y65",
		PacketID:  packet.IDUpdateSubChunkBlocks,
		Direction: "s2c",
		HexBody:   encodeTestPacket(usbPkt),
		Expect:    map[string]any{"y": 65, "blocks_count": 1, "first_block_y": 65, "first_block_rid": 42},
	})
	if !resUSB.Passed {
		t.Fatalf("UpdateSubChunkBlocks_Y65 failed: %+v", resUSB)
	}

	// 7. StartGame WorldSpawn Y=65.
	sgPkt := &packet.StartGame{
		EntityUniqueID:  1,
		EntityRuntimeID: 1,
		WorldSpawn:      protocol.BlockPos{0, 65, 0},
		BaseGameVersion: "1.26.66",
		PlayerMovementSettings: protocol.PlayerMovementSettings{
			ServerAuthoritativeBlockBreaking: true,
		},
	}
	resSG := VerifyWirePacket(WirePacketCase{
		Name:      "StartGame_SpawnY65",
		PacketID:  packet.IDStartGame,
		Direction: "s2c",
		HexBody:   encodeTestPacket(sgPkt),
		Expect:    map[string]any{"world_spawn_y": 65, "base_game_version": "1.26.66"},
	})
	if !resSG.Passed {
		t.Fatalf("StartGame_SpawnY65 failed: %+v", resSG)
	}
}
