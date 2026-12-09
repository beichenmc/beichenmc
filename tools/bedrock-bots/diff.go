package main

import (
	"encoding/json"
	"fmt"
	"os"
	"sort"
	"strings"

	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// WireSummary captures the ground-truth Bedrock wire handshake, StartGame,
// registry counts, and chunk subchunk layout observed from a live server
// (either official BDS or beichenmc).
type WireSummary struct {
	TargetHost          string            `json:"target_host"`
	TargetPort          int               `json:"target_port"`
	Transport           string            `json:"transport"`
	PingMOTD            string            `json:"ping_motd,omitempty"`
	PingProtocol        int               `json:"ping_protocol,omitempty"`
	PingVersion         string            `json:"ping_version,omitempty"`
	ClientProtocol      int32             `json:"client_protocol"`
	ClientVersion       string            `json:"client_version"`
	LoginSucceeded      bool              `json:"login_succeeded"`
	EncryptionHandshake bool              `json:"encryption_handshake"`
	ResourcePacksCount  int               `json:"resource_packs_count"`
	StartGame           *StartGameSummary `json:"start_game,omitempty"`
	ItemRegistryCount   int               `json:"item_registry_count"`
	BiomeDefBytes       int               `json:"biome_definition_list_bytes"`
	CreativeItemsCount  int               `json:"creative_content_items"`
	ChunksReceived      int               `json:"chunks_received"`
	SubChunkVersions    []int             `json:"subchunk_versions,omitempty"`
	PacketsSeen         map[string]int    `json:"packets_seen"`
	TrimDataSeen        bool              `json:"trim_data_seen,omitempty"`
	Phase2Packets       map[string]int    `json:"phase2_packets,omitempty"`
	FirstError          string            `json:"first_error,omitempty"`
}

// StartGameSummary records the key wire-level invariants from StartGame / GameData.
type StartGameSummary struct {
	WorldName                 string  `json:"world_name"`
	WorldSeed                 int64   `json:"world_seed"`
	BaseGameVersion           string  `json:"base_game_version"`
	PlayerGameMode            int32   `json:"player_game_mode"`
	Difficulty                int32   `json:"difficulty"`
	Dimension                 int32   `json:"dimension"`
	Generator                 int32   `json:"generator"`
	SpawnX                    float32 `json:"spawn_x"`
	SpawnY                    float32 `json:"spawn_y"`
	SpawnZ                    float32 `json:"spawn_z"`
	BlockNetworkIDsHashed     bool    `json:"block_network_ids_hashed"`
	ServerAuthoritativeMove   bool    `json:"server_authoritative_movement"`
	ServerAuthoritativeInv    bool    `json:"server_authoritative_inventory"`
	ClientSideGeneration      bool    `json:"client_side_generation"`
	GameRulesCount            int     `json:"game_rules_count"`
	CustomBlocksCount         int     `json:"custom_blocks_count"`
	UseBlockNetworkIDHashes   bool    `json:"use_block_network_id_hashes"`
	ExperimentsCount          int     `json:"experiments_count"`
	RewindHistorySize         int32   `json:"rewind_history_size,omitempty"`
}

// DiffReport compares a target server's WireSummary against a BDS baseline.
type DiffReport struct {
	BaselineVersion string   `json:"baseline_version"`
	TargetVersion   string   `json:"target_version"`
	Matches         []string `json:"matches"`
	Deltas          []string `json:"deltas"`
	Passed          bool     `json:"passed"`
}

func CompareWireSummary(bds, target WireSummary) DiffReport {
	rep := DiffReport{
		BaselineVersion: bds.PingVersion,
		TargetVersion:   target.PingVersion,
	}

	check := func(name string, ok bool, detail string) {
		if ok {
			rep.Matches = append(rep.Matches, fmt.Sprintf("%s: %s", name, detail))
		} else {
			rep.Deltas = append(rep.Deltas, fmt.Sprintf("%s: %s", name, detail))
		}
	}

	check("ping_protocol", bds.PingProtocol == target.PingProtocol,
		fmt.Sprintf("bds=%d target=%d", bds.PingProtocol, target.PingProtocol))
	check("login_succeeded", bds.LoginSucceeded && target.LoginSucceeded,
		fmt.Sprintf("bds=%v target=%v", bds.LoginSucceeded, target.LoginSucceeded))

	if bds.StartGame != nil && target.StartGame != nil {
		check("block_network_ids_hashed",
			bds.StartGame.BlockNetworkIDsHashed == target.StartGame.BlockNetworkIDsHashed,
			fmt.Sprintf("bds=%v target=%v", bds.StartGame.BlockNetworkIDsHashed, target.StartGame.BlockNetworkIDsHashed))
		check("server_authoritative_inventory",
			bds.StartGame.ServerAuthoritativeInv == target.StartGame.ServerAuthoritativeInv,
			fmt.Sprintf("bds=%v target=%v", bds.StartGame.ServerAuthoritativeInv, target.StartGame.ServerAuthoritativeInv))
		if bds.StartGame.RewindHistorySize > 0 {
			check("start_game_rewind_history_size",
				bds.StartGame.RewindHistorySize == target.StartGame.RewindHistorySize,
				fmt.Sprintf("bds=%d target=%d", bds.StartGame.RewindHistorySize, target.StartGame.RewindHistorySize))
		} else if target.StartGame.RewindHistorySize > 0 {
			check("start_game_rewind_history_size",
				target.StartGame.RewindHistorySize == 40,
				fmt.Sprintf("bds=%d target=%d", bds.StartGame.RewindHistorySize, target.StartGame.RewindHistorySize))
		}
	} else {
		rep.Deltas = append(rep.Deltas, "start_game: missing on baseline or target")
	}

	// Phase 2 packet presence parity checks (TrimData + runtime Phase 2 packets).
	bdsTrim := bds.TrimDataSeen || packetSeenCount(bds, packet.IDTrimData, "TrimData") > 0
	tgtTrim := target.TrimDataSeen || packetSeenCount(target, packet.IDTrimData, "TrimData") > 0
	if bdsTrim {
		check("phase2_trim_data", tgtTrim, fmt.Sprintf("bds=%v target=%v", bdsTrim, tgtTrim))
	} else {
		check("phase2_trim_data", true, fmt.Sprintf("bds=%v target=%v", bdsTrim, tgtTrim))
	}

	phase2Checks := []struct {
		key  string
		name string
		id   uint32
	}{
		{"client_bound_map_item_data", "ClientBoundMapItemData", packet.IDClientBoundMapItemData},
		{"position_tracking_db_broadcast", "PositionTrackingDBServerBroadcast", packet.IDPositionTrackingDBServerBroadcast},
		{"update_trade", "UpdateTrade", packet.IDUpdateTrade},
		{"lectern_update", "LecternUpdate", packet.IDLecternUpdate},
		{"client_camera_aim_assist", "ClientCameraAimAssist", packet.IDClientCameraAimAssist},
	}
	for _, spec := range phase2Checks {
		bc := packetSeenCount(bds, spec.id, spec.name)
		tc := packetSeenCount(target, spec.id, spec.name)
		if bc > 0 {
			check("phase2_"+spec.key, tc > 0, fmt.Sprintf("bds=%d target=%d", bc, tc))
		} else {
			check("phase2_"+spec.key, true, fmt.Sprintf("bds=%d target=%d", bc, tc))
		}
	}

	check("item_registry_nonempty", target.ItemRegistryCount > 0,
		fmt.Sprintf("bds=%d target=%d", bds.ItemRegistryCount, target.ItemRegistryCount))
	check("biome_definition_list_nonempty", target.BiomeDefBytes > 0,
		fmt.Sprintf("bds=%dB target=%dB", bds.BiomeDefBytes, target.BiomeDefBytes))
	check("chunks_received", target.ChunksReceived > 0,
		fmt.Sprintf("bds=%d target=%d", bds.ChunksReceived, target.ChunksReceived))

	// Compare subchunk version sets.
	bdsVers := sortedInts(bds.SubChunkVersions)
	tgtVers := sortedInts(target.SubChunkVersions)
	check("subchunk_versions", fmt.Sprint(bdsVers) == fmt.Sprint(tgtVers) && len(tgtVers) > 0,
		fmt.Sprintf("bds=%v target=%v", bdsVers, tgtVers))

	rep.Passed = len(rep.Deltas) == 0
	return rep
}

func sortedInts(in []int) []int {
	out := append([]int(nil), in...)
	sort.Ints(out)
	return out
}

func packetSeenCount(ws WireSummary, id uint32, name string) int {
	if c, ok := ws.Phase2Packets[name]; ok && c > 0 {
		return c
	}
	hexUpper := fmt.Sprintf("0x%02X", id)
	if c, ok := ws.PacketsSeen[hexUpper]; ok && c > 0 {
		return c
	}
	hexLower := strings.ToLower(hexUpper)
	if c, ok := ws.PacketsSeen[hexLower]; ok && c > 0 {
		return c
	}
	if c, ok := ws.PacketsSeen[name]; ok && c > 0 {
		return c
	}
	return 0
}

func populatePhase2Summary(ws *WireSummary) {
	if ws == nil {
		return
	}
	if !ws.TrimDataSeen && packetSeenCount(*ws, packet.IDTrimData, "TrimData") > 0 {
		ws.TrimDataSeen = true
	}
	specs := []struct {
		name string
		id   uint32
	}{
		{"TrimData", packet.IDTrimData},
		{"ClientBoundMapItemData", packet.IDClientBoundMapItemData},
		{"PositionTrackingDBServerBroadcast", packet.IDPositionTrackingDBServerBroadcast},
		{"UpdateTrade", packet.IDUpdateTrade},
		{"LecternUpdate", packet.IDLecternUpdate},
		{"ClientCameraAimAssist", packet.IDClientCameraAimAssist},
	}
	for _, s := range specs {
		if c := packetSeenCount(*ws, s.id, s.name); c > 0 {
			if ws.Phase2Packets == nil {
				ws.Phase2Packets = map[string]int{}
			}
			ws.Phase2Packets[s.name] = c
		}
	}
}

func loadWireSummary(path string) (WireSummary, error) {
	raw, err := os.ReadFile(path)
	if err != nil {
		return WireSummary{}, err
	}
	// Support both SuiteOutput (`{ "wire_summary": { ... } }`) and bare WireSummary JSON.
	var wrapped struct {
		WireSummary *WireSummary `json:"wire_summary"`
	}
	if err := json.Unmarshal(raw, &wrapped); err == nil && wrapped.WireSummary != nil {
		populatePhase2Summary(wrapped.WireSummary)
		return *wrapped.WireSummary, nil
	}
	var s WireSummary
	if err := json.Unmarshal(raw, &s); err != nil {
		return WireSummary{}, err
	}
	populatePhase2Summary(&s)
	return s, nil
}
