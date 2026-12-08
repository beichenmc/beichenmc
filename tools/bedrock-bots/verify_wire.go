package main

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"sort"
	"strings"

	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// WirePacketCase is one encoded Bedrock packet body to validate against
// gophertunnel's official protocol 2225 Unmarshal/Marshal reader.
type WirePacketCase struct {
	Name      string         `json:"name"`
	PacketID  uint32         `json:"packet_id"`
	Direction string         `json:"direction"` // "s2c" (default) or "c2s"
	HexBody   string         `json:"hex_body"`
	Expect    map[string]any `json:"expect,omitempty"`
}

// WirePacketCheckResult reports whether gophertunnel decoded the packet with
// zero panic/error, zero trailing unread bytes, and optional decoded field values.
type WirePacketCheckResult struct {
	Name          string         `json:"name"`
	PacketID      uint32         `json:"packet_id"`
	Direction     string         `json:"direction"`
	BodyBytes     int            `json:"body_bytes"`
	TrailingBytes int            `json:"trailing_bytes"`
	Passed        bool           `json:"passed"`
	Decoded       map[string]any `json:"decoded,omitempty"`
	Error         string         `json:"error,omitempty"`
}

type WireVerifyReport struct {
	Protocol  int32                   `json:"protocol"`
	Version   string                  `json:"version"`
	Total     int                     `json:"total"`
	Passed    int                     `json:"passed"`
	Failed    int                     `json:"failed"`
	AllPassed bool                    `json:"all_passed"`
	Results   []WirePacketCheckResult `json:"results"`
}

func VerifyWirePacket(tc WirePacketCase) (res WirePacketCheckResult) {
	dir := tc.Direction
	if dir == "" {
		dir = "s2c"
	}
	res = WirePacketCheckResult{
		Name:      tc.Name,
		PacketID:  tc.PacketID,
		Direction: dir,
	}

	raw, err := hex.DecodeString(tc.HexBody)
	if err != nil {
		res.Error = fmt.Sprintf("invalid hex: %v", err)
		return res
	}
	res.BodyBytes = len(raw)

	var pool packet.Pool
	if dir == "c2s" {
		pool = packet.NewClientPool()
	} else {
		pool = packet.NewServerPool()
	}
	ctor, ok := pool[tc.PacketID]
	if !ok {
		res.Error = fmt.Sprintf("packet ID 0x%02X not found in %s pool", tc.PacketID, dir)
		return res
	}
	pk := ctor()

	buf := bytes.NewBuffer(raw)
	reader := protocol.NewReader(buf, 0, false)

	defer func() {
		if r := recover(); r != nil {
			res.Passed = false
			res.TrailingBytes = buf.Len()
			res.Error = fmt.Sprintf("gophertunnel decode panic: %v (consumed %d/%d bytes)",
				r, len(raw)-buf.Len(), len(raw))
		}
	}()

	pk.Marshal(reader)
	res.TrailingBytes = buf.Len()
	if res.TrailingBytes != 0 {
		res.Passed = false
		res.Error = fmt.Sprintf("trailing unread bytes: %d/%d left", res.TrailingBytes, len(raw))
		return res
	}

	res.Decoded = extractDecodedFields(pk)
	if len(tc.Expect) > 0 {
		if mismatch := verifyExpectedDecoded(res.Decoded, tc.Expect); mismatch != "" {
			res.Passed = false
			res.Error = mismatch
			return res
		}
	}
	res.Passed = true
	return res
}

func extractDecodedFields(pk packet.Packet) map[string]any {
	switch p := pk.(type) {
	case *packet.StartGame:
		return map[string]any{
			"world_spawn":                 []int32{p.WorldSpawn.X(), p.WorldSpawn.Y(), p.WorldSpawn.Z()},
			"world_spawn_y":               p.WorldSpawn.Y(),
			"entity_runtime_id":           p.EntityRuntimeID,
			"player_game_mode":            p.PlayerGameMode,
			"base_game_version":           p.BaseGameVersion,
			"use_block_network_id_hashes": p.UseBlockNetworkIDHashes,
		}
	case *packet.BlockActorData:
		m := map[string]any{
			"position": []int32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"x":        p.Position.X(),
			"y":        p.Position.Y(),
			"z":        p.Position.Z(),
		}
		if len(p.NBTData) > 0 {
			keys := make([]string, 0, len(p.NBTData))
			for k := range p.NBTData {
				keys = append(keys, k)
			}
			sort.Strings(keys)
			m["nbt_keys"] = keys
			if id, ok := p.NBTData["id"].(string); ok {
				m["nbt_id"] = id
			}
			if px, ok := p.NBTData["pairx"]; ok {
				m["pairx"] = px
			}
			if pz, ok := p.NBTData["pairz"]; ok {
				m["pairz"] = pz
			}
		}
		return m
	case *packet.UpdateSubChunkBlocks:
		m := map[string]any{
			"position":     []int32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"x":            p.Position.X(),
			"y":            p.Position.Y(),
			"z":            p.Position.Z(),
			"blocks_count": len(p.Blocks),
			"extra_count":  len(p.Extra),
		}
		if len(p.Blocks) > 0 {
			b0 := p.Blocks[0]
			m["first_block_pos"] = []int32{b0.BlockPos.X(), b0.BlockPos.Y(), b0.BlockPos.Z()}
			m["first_block_y"] = b0.BlockPos.Y()
			m["first_block_rid"] = b0.BlockRuntimeID
		}
		return m
	case *packet.PlaySound:
		return map[string]any{
			"sound_name": p.SoundName,
			"position":   []float32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"x":          p.Position.X(),
			"y":          p.Position.Y(),
			"z":          p.Position.Z(),
			"volume":     p.Volume,
			"pitch":      p.Pitch,
			"loop_count": p.LoopCount,
		}
	case *packet.MoveActorAbsolute:
		return map[string]any{
			"entity_runtime_id": p.EntityRuntimeID,
			"flags":             p.Flags,
			"position":          []float32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"rotation":          []float32{p.Rotation.X(), p.Rotation.Y(), p.Rotation.Z()},
			"pitch":             p.Rotation.X(),
			"yaw":               p.Rotation.Y(),
			"head_yaw":          p.Rotation.Z(),
		}
	case *packet.MoveActorDelta:
		m := map[string]any{
			"entity_runtime_id": p.EntityRuntimeID,
			"on_ground":         p.OnGround,
			"ticks":             p.Ticks,
		}
		if x, ok := p.PositionX.Value(); ok {
			m["x"] = x
		}
		if y, ok := p.PositionY.Value(); ok {
			m["y"] = y
		}
		if z, ok := p.PositionZ.Value(); ok {
			m["z"] = z
		}
		if rx, ok := p.RotationX.Value(); ok {
			m["pitch"] = rx
		}
		if ry, ok := p.RotationY.Value(); ok {
			m["yaw"] = ry
		}
		if rh, ok := p.RotationYHead.Value(); ok {
			m["head_yaw"] = rh
		}
		return m
	case *packet.BossEvent:
		return map[string]any{
			"boss_entity_unique_id":   p.BossEntityUniqueID,
			"event_type":              p.EventType,
			"boss_bar_title":          p.BossBarTitle,
			"filtered_boss_bar_title": p.FilteredBossBarTitle,
			"health_percentage":       p.HealthPercentage,
			"colour":                  p.Colour,
			"overlay":                 p.Overlay,
		}
	case *packet.SubChunk:
		results := make([]byte, 0, len(p.SubChunkEntries))
		for _, ent := range p.SubChunkEntries {
			results = append(results, ent.Result)
		}
		return map[string]any{
			"cache_enabled": p.CacheEnabled,
			"dimension":     p.Dimension,
			"position":      []int32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"entries":       len(p.SubChunkEntries),
			"entry_results": results,
		}
	case *packet.SetPlayerGameType:
		return map[string]any{
			"game_type": p.GameType,
		}
	case *packet.MobEquipment:
		return map[string]any{
			"entity_runtime_id": p.EntityRuntimeID,
			"window_id":         p.WindowID,
			"inventory_slot":    p.InventorySlot,
			"hotbar_slot":       p.HotBarSlot,
			"item_network_id":   p.NewItem.Stack.NetworkID,
			"item_block_rid":    p.NewItem.Stack.BlockRuntimeID,
		}
	case *packet.ContainerOpen:
		return map[string]any{
			"window_id":        p.WindowID,
			"container_type":   p.ContainerType,
			"position":         []int32{p.ContainerPosition.X(), p.ContainerPosition.Y(), p.ContainerPosition.Z()},
			"y":                p.ContainerPosition.Y(),
			"entity_unique_id": p.ContainerEntityUniqueID,
		}
	case *packet.ContainerSetData:
		return map[string]any{
			"window_id": p.WindowID,
			"key":       p.Key,
			"value":     p.Value,
		}
	case *packet.LevelEvent:
		return map[string]any{
			"event_type": p.EventType,
			"position":   []float32{p.Position.X(), p.Position.Y(), p.Position.Z()},
			"event_data": p.EventData,
		}
	case *packet.Text:
		return map[string]any{
			"text_type":   p.TextType,
			"source_name": p.SourceName,
			"message":     p.Message,
		}
	default:
		return nil
	}
}

func verifyExpectedDecoded(decoded map[string]any, expect map[string]any) string {
	if len(expect) == 0 {
		return ""
	}
	if decoded == nil {
		return "expected decoded fields, but extractor returned nil for packet type"
	}
	// Normalize decoded via JSON round-trip so numeric types match json.Unmarshal float64.
	raw, _ := json.Marshal(decoded)
	var norm map[string]any
	_ = json.Unmarshal(raw, &norm)

	var mismatches []string
	keys := make([]string, 0, len(expect))
	for k := range expect {
		keys = append(keys, k)
	}
	sort.Strings(keys)

	for _, k := range keys {
		want := expect[k]
		got, ok := norm[k]
		if !ok {
			mismatches = append(mismatches, fmt.Sprintf("missing decoded field %q (want %v)", k, want))
			continue
		}
		if wf, okW := toFloat64(want); okW {
			if gf, okG := toFloat64(got); okG {
				tol := 1e-3
				lk := strings.ToLower(k)
				if lk == "yaw" || lk == "pitch" || lk == "head_yaw" {
					tol = 2.0 // ByteFloat 360/256 ~= 1.40625 deg step
				}
				if math.Abs(gf-wf) > tol {
					mismatches = append(mismatches, fmt.Sprintf("field %q=%v want %v (tol=%.3f)", k, gf, wf, tol))
				}
				continue
			}
		}
		if fmt.Sprint(got) != fmt.Sprint(want) {
			mismatches = append(mismatches, fmt.Sprintf("field %q=%v want %v", k, got, want))
		}
	}
	return strings.Join(mismatches, "; ")
}

func toFloat64(v any) (float64, bool) {
	switch n := v.(type) {
	case float64:
		return n, true
	case float32:
		return float64(n), true
	case int:
		return float64(n), true
	case int32:
		return float64(n), true
	case int64:
		return float64(n), true
	case uint8:
		return float64(n), true
	case uint16:
		return float64(n), true
	case uint32:
		return float64(n), true
	case uint64:
		return float64(n), true
	default:
		return 0, false
	}
}

func runVerifyPacketsFile(path string) (WireVerifyReport, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return WireVerifyReport{}, err
	}
	var cases []WirePacketCase
	if err := json.Unmarshal(data, &cases); err != nil {
		return WireVerifyReport{}, err
	}
	rep := WireVerifyReport{
		Protocol:  protocol.CurrentProtocol,
		Version:   protocol.CurrentVersion,
		Total:     len(cases),
		AllPassed: true,
	}
	for _, tc := range cases {
		r := VerifyWirePacket(tc)
		if r.Passed {
			rep.Passed++
		} else {
			rep.Failed++
			rep.AllPassed = false
		}
		rep.Results = append(rep.Results, r)
	}
	return rep, nil
}
