package main

import (
	"encoding/binary"
	"io"
	"net"
	"testing"
	"time"

	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

func startMockRCONServer(t *testing.T, wantPass string) (string, func()) {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen mock rcon: %v", err)
	}
	done := make(chan struct{})
	go func() {
		defer close(done)
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			go func(c net.Conn) {
				defer c.Close()
				writePkt := func(id, ptype int32, body string) {
					b := []byte(body)
					length := int32(10 + len(b))
					frame := make([]byte, 4+length)
					binary.LittleEndian.PutUint32(frame[0:4], uint32(length))
					binary.LittleEndian.PutUint32(frame[4:8], uint32(id))
					binary.LittleEndian.PutUint32(frame[8:12], uint32(ptype))
					copy(frame[12:], b)
					_, _ = c.Write(frame)
				}
				for {
					var lenBuf [4]byte
					if _, err := io.ReadFull(c, lenBuf[:]); err != nil {
						return
					}
					length := int32(binary.LittleEndian.Uint32(lenBuf[:]))
					payload := make([]byte, length)
					if _, err := io.ReadFull(c, payload); err != nil {
						return
					}
					id := int32(binary.LittleEndian.Uint32(payload[0:4]))
					ptype := int32(binary.LittleEndian.Uint32(payload[4:8]))
					body := string(payload[8 : len(payload)-2])

					if ptype == rconPacketAuth {
						if body == wantPass {
							writePkt(id, rconPacketResponse, "") // Vanilla empty type-0 echo
							writePkt(id, rconPacketExecCmd, "")
						} else {
							writePkt(-1, rconPacketExecCmd, "")
							return
						}
					} else if ptype == rconPacketExecCmd {
						writePkt(id, rconPacketResponse, "OK: "+body)
					}
				}
			}(conn)
		}
	}()
	return ln.Addr().String(), func() {
		_ = ln.Close()
		<-done
	}
}

func TestRCONClientAuthAndCmd(t *testing.T) {
	addr, stop := startMockRCONServer(t, "secret123")
	defer stop()

	if _, err := DialRCON(addr, "wrongpass", 2*time.Second); err == nil {
		t.Fatalf("expected auth failure for wrong password")
	}

	rc, err := DialRCON(addr, "secret123", 2*time.Second)
	if err != nil {
		t.Fatalf("DialRCON failed: %v", err)
	}
	defer rc.Close()

	resp, err := rc.Cmd("list")
	if err != nil {
		t.Fatalf("Cmd(list) failed: %v", err)
	}
	if resp != "OK: list" {
		t.Fatalf("unexpected reply: %q", resp)
	}

	resp2, err := rc.Cmd("setblock 0 64 0 minecraft:oak_log")
	if err != nil || resp2 != "OK: setblock 0 64 0 minecraft:oak_log" {
		t.Fatalf("unexpected second reply: %q err=%v", resp2, err)
	}
}

func TestMetaFlagsValid(t *testing.T) {
	all := int64(1<<protocol.EntityDataFlagBreathing) |
		int64(1<<protocol.EntityDataFlagHasCollision) |
		int64(1<<protocol.EntityDataFlagHasGravity)
	b, c, g := metaFlagsValid(localMetaSnapshot{Flags: all, HasFlags: true})
	if !b || !c || !g {
		t.Fatalf("expected all 3 flags true, got b=%v c=%v g=%v", b, c, g)
	}

	missingBreath := all &^ int64(1<<protocol.EntityDataFlagBreathing)
	b2, c2, g2 := metaFlagsValid(localMetaSnapshot{Flags: missingBreath, HasFlags: true})
	if b2 || !c2 || !g2 {
		t.Fatalf("expected breathing=false, collision=true, gravity=true; got %v %v %v", b2, c2, g2)
	}
}

func TestParseGameplayTests(t *testing.T) {
	defNoJava := parseGameplayTests(nil, false)
	if len(defNoJava) != 6 || defNoJava[0] != "T1" || defNoJava[5] != "T6" {
		t.Fatalf("unexpected default tests without javaCtrl: %v", defNoJava)
	}
	defWithJava := parseGameplayTests(nil, true)
	if len(defWithJava) != 7 || defWithJava[6] != "T7" {
		t.Fatalf("unexpected default tests with javaCtrl: %v", defWithJava)
	}
	filtered := parseGameplayTests([]string{"t1, T4, t1, T5"}, true)
	if len(filtered) != 3 || filtered[0] != "T1" || filtered[1] != "T4" || filtered[2] != "T5" {
		t.Fatalf("unexpected filtered tests: %v", filtered)
	}
}

func TestRecipeIndexingAndLookup(t *testing.T) {
	s := &gameplaySession{
		itemNameByID: map[int32]string{
			10: "minecraft:oak_planks",
			11: "minecraft:crafting_table",
		},
		itemIDByName: map[string]int32{
			"minecraft:oak_planks":     10,
			"minecraft:crafting_table": 11,
		},
	}

	cd := &packet.CraftingData{
		ClearRecipes: true,
		ShapelessRecipes: []protocol.ShapelessRecipe{{
			RecipeID:        "oak_planks",
			RecipeNetworkID: 101,
			Block:           "crafting_table",
			Input: []protocol.ItemDescriptorCount{{
				Descriptor: &protocol.DefaultItemDescriptor{Name: "minecraft:oak_log"},
				Count:      1,
			}},
			Output: []protocol.ItemStack{{
				ItemType:       protocol.ItemType{NetworkID: 10},
				BlockRuntimeID: 555,
				Count:          4,
			}},
		}},
		ShapedRecipes: []protocol.ShapedRecipe{{
			RecipeID:        "crafting_table",
			RecipeNetworkID: 102,
			Block:           "crafting_table",
			Width:           2,
			Height:          2,
			Input: []protocol.ItemDescriptorCount{
				{Descriptor: &protocol.ItemTagItemDescriptor{Tag: "minecraft:planks"}, Count: 1},
				{Descriptor: &protocol.ItemTagItemDescriptor{Tag: "minecraft:planks"}, Count: 1},
				{Descriptor: &protocol.ItemTagItemDescriptor{Tag: "minecraft:planks"}, Count: 1},
				{Descriptor: &protocol.ItemTagItemDescriptor{Tag: "minecraft:planks"}, Count: 1},
			},
			Output: []protocol.ItemStack{{
				ItemType:       protocol.ItemType{NetworkID: 11},
				BlockRuntimeID: 777,
				Count:          1,
			}},
		}},
	}

	s.indexRecipesLocked(cd)
	planks, ok := s.findRecipe("minecraft:oak_planks", "oak_log")
	if !ok || planks.RecipeNetworkID != 101 || planks.OutputBlockRID != 555 {
		t.Fatalf("unexpected planks recipe: %+v ok=%v", planks, ok)
	}
	tbl, ok := s.findRecipe("minecraft:crafting_table", "")
	if !ok || tbl.RecipeNetworkID != 102 || tbl.OutputBlockRID != 777 {
		t.Fatalf("unexpected crafting_table recipe: %+v ok=%v", tbl, ok)
	}
}

func TestEmitC2SVectorsBackwardCompatCount(t *testing.T) {
	vecs := EmitC2SVectors()
	if len(vecs) != 19 {
		t.Fatalf("bds_2225_wire_parity.rs expects exact 19 C2S vectors, got %d", len(vecs))
	}
}

func TestMatchServerPlayerName(t *testing.T) {
	got := matchServerPlayerName("There are 2 of a max of 20 players online: DualJava, B_GameplayBedroc", "GameplayBedrock")
	if got != "B_GameplayBedroc" {
		t.Fatalf("expected B_GameplayBedroc, got %q", got)
	}
	got2 := matchServerPlayerName("There are 1 of a max of 20 players online: BedrockBot", "BedrockBot")
	if got2 != "BedrockBot" {
		t.Fatalf("expected BedrockBot, got %q", got2)
	}
}
