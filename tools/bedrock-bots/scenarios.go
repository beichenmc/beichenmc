package main

import (
	"context"
	"fmt"
	"net"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/go-raknet"
	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/login"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

type ScenarioResult struct {
	Name       string         `json:"name"`
	Passed     bool           `json:"passed"`
	DurationMs int64          `json:"duration_ms"`
	Details    map[string]any `json:"details,omitempty"`
	Error      string         `json:"error,omitempty"`
}

type RunConfig struct {
	Host       string
	Port       int
	Transport  string
	Version    string
	ProtocolID int32
	Username   string
	Timeout    time.Duration
	DiffPath   string
	Bots       int
	Duration   time.Duration
}

func (c RunConfig) Addr() string {
	return fmt.Sprintf("%s:%d", c.Host, c.Port)
}

func (c RunConfig) dialer(onPacket func(packet.Header, []byte, net.Addr, net.Addr)) minecraft.Dialer {
	d := minecraft.Dialer{
		IdentityData: login.IdentityData{
			DisplayName: c.Username,
		},
		DisconnectOnUnknownPackets: false,
		DisconnectOnInvalidPackets: false,
		DisablePortFollowing:       true,
		KeepXBLIdentityData:        false,
		PacketFunc:                 onPacket,
	}
	if c.ProtocolID > 0 || c.Version != "" {
		d.Protocol = NewOverrideProtocol(c.ProtocolID, c.Version)
	}
	return d
}

// runPing executes RakNet UnconnectedPing or NetherNet HTTP /status ping and
// parses the MCPE;... MOTD string.
func runPing(cfg RunConfig) (ScenarioResult, string, int, string) {
	start := time.Now()
	res := ScenarioResult{Name: "ping", Details: map[string]any{}}
	var raw []byte
	var err error
	if cfg.Transport == "nethernet" {
		ctx, cancel := context.WithTimeout(context.Background(), cfg.Timeout)
		defer cancel()
		raw, err = (BuiltinNetherNetNetwork{}).PingContext(ctx, cfg.Addr())
	} else {
		raw, err = raknet.Ping(cfg.Addr())
	}
	res.DurationMs = time.Since(start).Milliseconds()
	if err != nil {
		res.Error = err.Error()
		return res, "", 0, ""
	}
	motd := string(raw)
	parts := strings.Split(motd, ";")
	protoNum := 0
	verStr := ""
	if len(parts) >= 4 {
		protoNum, _ = strconv.Atoi(parts[2])
		verStr = parts[3]
	}
	res.Passed = len(parts) >= 4 && (parts[0] == "MCPE" || parts[0] == "MCEE")
	res.Details["motd"] = motd
	res.Details["edition"] = safeIdx(parts, 0)
	res.Details["motd_line1"] = safeIdx(parts, 1)
	res.Details["protocol"] = protoNum
	res.Details["version"] = verStr
	res.Details["players_online"] = safeIdx(parts, 4)
	res.Details["players_max"] = safeIdx(parts, 5)
	if !res.Passed {
		res.Error = "unexpected MOTD format: " + motd
	}
	return res, motd, protoNum, verStr
}

func safeIdx(s []string, i int) string {
	if i < len(s) {
		return s[i]
	}
	return ""
}

// connectAndSpawn connects with gophertunnel and records all packets observed
// during the handshake + spawn sequence.
func connectAndSpawn(cfg RunConfig) (*minecraft.Conn, *WireSummary, error) {
	summary := &WireSummary{
		TargetHost:     cfg.Host,
		TargetPort:     cfg.Port,
		Transport:      cfg.Transport,
		ClientProtocol: protocol.CurrentProtocol,
		ClientVersion:  protocol.CurrentVersion,
		PacketsSeen:    map[string]int{},
	}
	if cfg.ProtocolID > 0 {
		summary.ClientProtocol = cfg.ProtocolID
	}
	if cfg.Version != "" {
		summary.ClientVersion = cfg.Version
	}

	var mu sync.Mutex
	subChunkVerSet := map[int]struct{}{}

	d := cfg.dialer(func(header packet.Header, payload []byte, src, dst net.Addr) {
		mu.Lock()
		defer mu.Unlock()
		key := fmt.Sprintf("0x%02X", header.PacketID)
		summary.PacketsSeen[key]++
		switch header.PacketID {
		case packet.IDServerToClientHandshake:
			summary.EncryptionHandshake = true
		case packet.IDBiomeDefinitionList:
			summary.BiomeDefBytes = len(payload)
		}
	})

	ctx, cancel := context.WithTimeout(context.Background(), cfg.Timeout)
	defer cancel()

	var conn *minecraft.Conn
	var err error
	if cfg.Transport == "nethernet" {
		conn, err = d.DialContextNetwork(ctx, BuiltinNetherNetNetwork{}, cfg.Addr())
	} else {
		conn, err = d.DialContext(ctx, "raknet", cfg.Addr())
	}
	if err != nil {
		summary.FirstError = fmt.Sprintf("dial: %v", err)
		return nil, summary, err
	}

	if err := conn.DoSpawnContext(ctx); err != nil {
		summary.FirstError = fmt.Sprintf("spawn: %v", err)
		_ = conn.Close()
		return nil, summary, err
	}

	gd := conn.GameData()
	summary.LoginSucceeded = true
	summary.ResourcePacksCount = len(conn.ResourcePacks())
	summary.ItemRegistryCount = len(gd.Items)
	summary.StartGame = &StartGameSummary{
		WorldName:               gd.WorldName,
		WorldSeed:               gd.WorldSeed,
		BaseGameVersion:         gd.BaseGameVersion,
		PlayerGameMode:          gd.PlayerGameMode,
		Difficulty:              gd.Difficulty,
		Dimension:               gd.Dimension,
		SpawnX:                  gd.PlayerPosition.X(),
		SpawnY:                  gd.PlayerPosition.Y(),
		SpawnZ:                  gd.PlayerPosition.Z(),
		BlockNetworkIDsHashed:   gd.UseBlockNetworkIDHashes,
		UseBlockNetworkIDHashes: gd.UseBlockNetworkIDHashes,
		ServerAuthoritativeMove: true,
		ServerAuthoritativeInv:  gd.ServerAuthoritativeInventory,
		ClientSideGeneration:    gd.ClientSideGeneration,
		GameRulesCount:          len(gd.GameRules),
		CustomBlocksCount:       len(gd.CustomBlocks),
		ExperimentsCount:        len(gd.Experiments),
	}

	// Drain initial chunks/creative/world packets briefly to populate chunk summary.
	_ = conn.SetReadDeadline(time.Now().Add(2500 * time.Millisecond))
	for i := 0; i < 64; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.LevelChunk:
			summary.ChunksReceived++
			if len(p.RawPayload) > 0 {
				subChunkVerSet[int(p.RawPayload[0])] = struct{}{}
			}
		case *packet.SubChunk:
			for _, ent := range p.SubChunkEntries {
				if raw, ok := ent.RawPayload.Value(); ok && len(raw) > 0 {
					subChunkVerSet[int(raw[0])] = struct{}{}
				}
			}
		case *packet.CreativeContent:
			summary.CreativeItemsCount = len(p.Items)
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	for v := range subChunkVerSet {
		summary.SubChunkVersions = append(summary.SubChunkVersions, v)
	}
	sort.Ints(summary.SubChunkVersions)

	return conn, summary, nil
}

func runJoin(conn *minecraft.Conn, summary *WireSummary) ScenarioResult {
	res := ScenarioResult{
		Name:   "join",
		Passed: summary != nil && summary.LoginSucceeded && summary.StartGame != nil,
		Details: map[string]any{
			"login_succeeded":       summary.LoginSucceeded,
			"encryption_handshake":  summary.EncryptionHandshake,
			"resource_packs_count":  summary.ResourcePacksCount,
			"item_registry_count":   summary.ItemRegistryCount,
			"biome_def_bytes":       summary.BiomeDefBytes,
			"creative_items_count":  summary.CreativeItemsCount,
			"base_game_version":     "",
			"block_ids_hashed":      false,
		},
	}
	if summary.StartGame != nil {
		res.Details["base_game_version"] = summary.StartGame.BaseGameVersion
		res.Details["block_ids_hashed"] = summary.StartGame.BlockNetworkIDsHashed
		res.Details["spawn"] = []float32{summary.StartGame.SpawnX, summary.StartGame.SpawnY, summary.StartGame.SpawnZ}
	}
	if !res.Passed {
		res.Error = summary.FirstError
	}
	return res
}

func runChunks(conn *minecraft.Conn, summary *WireSummary) ScenarioResult {
	start := time.Now()
	gd := conn.GameData()
	chunks := summary.ChunksReceived
	nonEmpty := 0
	v9Decoded := 0
	waterloggedLayers := 0
	maxDistinctBlocks := 0
	versions := map[int]struct{}{}
	for _, v := range summary.SubChunkVersions {
		versions[v] = struct{}{}
	}

	// Issue a SubChunkRequest around spawn chunk so servers using BDS subchunk-request
	// mode also stream v9 subchunks we can decode and inspect.
	spawnCX := int32(gd.PlayerPosition.X()) >> 4
	spawnCZ := int32(gd.PlayerPosition.Z()) >> 4
	_ = conn.WritePacket(&packet.SubChunkRequest{
		Dimension: gd.Dimension,
		Position:  protocol.SubChunkPos{spawnCX, 4, spawnCZ},
		Offsets: []protocol.SubChunkOffset{
			{0, 0, 0},
			{0, -1, 0},
			{0, 1, 0},
		},
	})

	_ = conn.SetReadDeadline(time.Now().Add(1500 * time.Millisecond))
	for i := 0; i < 64; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.LevelChunk:
			chunks++
			if len(p.RawPayload) > 0 {
				nonEmpty++
				versions[int(p.RawPayload[0])] = struct{}{}
				if p.RawPayload[0] == 8 || p.RawPayload[0] == 9 {
					if dec, derr := DecodeBedrockSubChunk(p.RawPayload); derr == nil {
						v9Decoded++
						if dec.HasWaterlogging {
							waterloggedLayers++
						}
						if dec.DistinctBlocks > maxDistinctBlocks {
							maxDistinctBlocks = dec.DistinctBlocks
						}
					}
				}
			}
		case *packet.SubChunk:
			for _, ent := range p.SubChunkEntries {
				if raw, ok := ent.RawPayload.Value(); ok && len(raw) > 0 {
					versions[int(raw[0])] = struct{}{}
					if dec, derr := DecodeBedrockSubChunk(raw); derr == nil {
						v9Decoded++
						if dec.HasWaterlogging {
							waterloggedLayers++
						}
						if dec.DistinctBlocks > maxDistinctBlocks {
							maxDistinctBlocks = dec.DistinctBlocks
						}
					}
				}
			}
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	if chunks > 0 && nonEmpty == 0 {
		nonEmpty = chunks
	}
	var verList []int
	for v := range versions {
		verList = append(verList, v)
	}
	sort.Ints(verList)
	res := ScenarioResult{
		Name:       "chunks",
		Passed:     chunks > 0,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"chunks_received":     chunks,
			"non_empty_chunks":    nonEmpty,
			"subchunk_versions":   verList,
			"v9_subchunks_parsed": v9Decoded,
			"waterlogged_layers":  waterloggedLayers,
			"max_distinct_blocks": maxDistinctBlocks,
		},
	}
	if !res.Passed {
		res.Error = "no LevelChunk packets received"
	}
	return res
}

func runMovement(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	gd := conn.GameData()
	pos := gd.PlayerPosition
	kicked := false
	sent := 0

	// Send 10 ticks of PlayerAuthInput: walk forward, sprint, then sneak.
	for tick := uint64(1); tick <= 10; tick++ {
		flags := protocol.NewInputFlags(packet.InputFlagCount)
		flags.Set(packet.InputFlagUp)
		if tick >= 3 && tick <= 6 {
			flags.Set(packet.InputFlagStartSprinting)
			flags.Set(packet.InputFlagSprinting)
			pos[2] += 0.28
		} else if tick >= 7 {
			flags.Set(packet.InputFlagStartSneaking)
			flags.Set(packet.InputFlagSneaking)
			pos[2] += 0.08
		} else {
			pos[2] += 0.21
		}
		pk := &packet.PlayerAuthInput{
			Pitch:            0,
			Yaw:              0,
			HeadYaw:          0,
			Position:         pos,
			MoveVector:       mgl32.Vec2{0, 1},
			InputData:        flags,
			InputMode:        packet.InputModeMouse,
			PlayMode:         packet.PlayModeScreen,
			InteractionModel: packet.InteractionModelCrosshair,
			Tick:             tick,
			Delta:            mgl32.Vec3{0, 0, 0.21},
		}
		if err := conn.WritePacket(pk); err != nil {
			kicked = true
			break
		}
		sent++
		time.Sleep(50 * time.Millisecond)
	}

	// Check we weren't disconnected or kicked.
	_ = conn.SetReadDeadline(time.Now().Add(400 * time.Millisecond))
	for i := 0; i < 16; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		if _, ok := pk.(*packet.Disconnect); ok {
			kicked = true
			break
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "movement",
		Passed:     sent == 10 && !kicked,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"auth_inputs_sent": sent,
			"kicked":           kicked,
			"final_pos":        []float32{pos.X(), pos.Y(), pos.Z()},
		},
	}
	if !res.Passed {
		res.Error = "movement rejected or client disconnected"
	}
	return res
}

func runChatCmd(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	chatErr := conn.WritePacket(&packet.Text{
		TextType:   packet.TextTypeChat,
		SourceName: conn.IdentityData().DisplayName,
		Message:    "beichen crossplay qa ping",
	})
	cmdErr := conn.WritePacket(&packet.CommandRequest{
		CommandLine: "/list",
		CommandOrigin: protocol.CommandOrigin{
			Origin: protocol.CommandOriginPlayer,
		},
		Internal: false,
		Version:  "latest",
	})

	texts := 0
	titles := 0
	scoreboards := 0
	bossbars := 0

	_ = conn.SetReadDeadline(time.Now().Add(1200 * time.Millisecond))
	for i := 0; i < 32; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch pk.(type) {
		case *packet.Text:
			texts++
		case *packet.SetTitle:
			titles++
		case *packet.SetDisplayObjective, *packet.SetScore:
			scoreboards++
		case *packet.BossEvent:
			bossbars++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "chat_cmd",
		Passed:     chatErr == nil && cmdErr == nil,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"texts_received":       texts,
			"titles_received":      titles,
			"scoreboards_received": scoreboards,
			"bossbars_received":    bossbars,
		},
	}
	if chatErr != nil {
		res.Error = chatErr.Error()
	} else if cmdErr != nil {
		res.Error = cmdErr.Error()
	}
	return res
}

func runBlocks(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	gd := conn.GameData()
	bx := int32(gd.PlayerPosition.X())
	by := int32(gd.PlayerPosition.Y()) - 2
	bz := int32(gd.PlayerPosition.Z())

	err1 := conn.WritePacket(&packet.PlayerAction{
		EntityRuntimeID: gd.EntityRuntimeID,
		ActionType:      protocol.PlayerActionStartBreak,
		BlockPosition:   protocol.BlockPos{bx, by, bz},
		ResultPosition:  protocol.BlockPos{bx, by, bz},
		BlockFace:       1,
	})
	err2 := conn.WritePacket(&packet.PlayerAction{
		EntityRuntimeID: gd.EntityRuntimeID,
		ActionType:      protocol.PlayerActionAbortBreak,
		BlockPosition:   protocol.BlockPos{bx, by, bz},
		ResultPosition:  protocol.BlockPos{bx, by, bz},
		BlockFace:       1,
	})

	updates := 0
	_ = conn.SetReadDeadline(time.Now().Add(600 * time.Millisecond))
	for i := 0; i < 16; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		if _, ok := pk.(*packet.UpdateBlock); ok {
			updates++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "blocks",
		Passed:     err1 == nil && err2 == nil,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"target_block":           []int32{bx, by, bz},
			"update_blocks_received": updates,
		},
	}
	if err1 != nil {
		res.Error = err1.Error()
	} else if err2 != nil {
		res.Error = err2.Error()
	}
	return res
}

func runInventory(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	takeAct := &protocol.TakeStackRequestAction{}
	takeAct.Count = 1
	takeAct.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           0,
		StackNetworkID: 0,
	}
	takeAct.Destination = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:           0,
		StackNetworkID: 0,
	}

	placeAct := &protocol.PlaceStackRequestAction{}
	placeAct.Count = 1
	placeAct.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:           0,
		StackNetworkID: 0,
	}
	placeAct.Destination = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           2,
		StackNetworkID: 0,
	}

	// Exercise Swap, Take/Place, and Drop ItemStackRequest actions.
	req := &packet.ItemStackRequest{
		Requests: []protocol.ItemStackRequest{
			{
				RequestID: 1,
				Actions: []protocol.StackRequestAction{
					&protocol.SwapStackRequestAction{
						Source: protocol.StackRequestSlotInfo{
							Container: protocol.FullContainerName{
								ContainerID: protocol.ContainerHotBar,
							},
							Slot:           0,
							StackNetworkID: 0,
						},
						Destination: protocol.StackRequestSlotInfo{
							Container: protocol.FullContainerName{
								ContainerID: protocol.ContainerHotBar,
							},
							Slot:           1,
							StackNetworkID: 0,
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
							Container: protocol.FullContainerName{
								ContainerID: protocol.ContainerHotBar,
							},
							Slot:           0,
							StackNetworkID: 0,
						},
						Randomly: false,
					},
				},
			},
		},
	}
	err := conn.WritePacket(req)
	_ = conn.WritePacket(&packet.ContainerClose{WindowID: 0, ServerSide: false})

	responses := 0
	containersOpened := 0
	statuses := []uint8{}
	_ = conn.SetReadDeadline(time.Now().Add(800 * time.Millisecond))
	for i := 0; i < 16; i++ {
		pk, rerr := conn.ReadPacket()
		if rerr != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.ItemStackResponse:
			for _, r := range p.Responses {
				responses++
				statuses = append(statuses, r.Status)
			}
		case *packet.ContainerOpen:
			containersOpened++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "inventory",
		Passed:     err == nil,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"requests_sent":        len(req.Requests),
			"item_stack_responses": responses,
			"containers_opened":    containersOpened,
			"statuses":             statuses,
		},
	}
	if err != nil {
		res.Error = err.Error()
	}
	return res
}

func runCombat(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	gd := conn.GameData()
	err := conn.WritePacket(&packet.Animate{
		ActionType:      packet.AnimateActionSwingArm,
		EntityRuntimeID: gd.EntityRuntimeID,
	})

	animates := 0
	actorEvents := 0
	motions := 0
	attrs := 0
	_ = conn.SetReadDeadline(time.Now().Add(500 * time.Millisecond))
	for i := 0; i < 16; i++ {
		pk, rerr := conn.ReadPacket()
		if rerr != nil {
			break
		}
		switch pk.(type) {
		case *packet.Animate:
			animates++
		case *packet.ActorEvent:
			actorEvents++
		case *packet.SetActorMotion:
			motions++
		case *packet.UpdateAttributes:
			attrs++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "combat",
		Passed:     err == nil,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"animates":     animates,
			"actor_events": actorEvents,
			"motions":      motions,
			"attributes":   attrs,
		},
	}
	if err != nil {
		res.Error = err.Error()
	}
	return res
}

func runForms(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	formsReceived := 0
	validJSON := 0
	responsesSent := 0
	formTypes := []string{}
	var validationErrors []string

	_ = conn.SetReadDeadline(time.Now().Add(800 * time.Millisecond))
	for i := 0; i < 16; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		if mf, ok := pk.(*packet.ModalFormRequest); ok {
			formsReceived++
			ft, respJSON, verr := ValidateModalFormJSON(mf.FormData)
			if verr == nil {
				validJSON++
				formTypes = append(formTypes, ft)
				if werr := conn.WritePacket(&packet.ModalFormResponse{
					FormID:       mf.FormID,
					ResponseData: protocol.Option([]byte(respJSON)),
				}); werr == nil {
					responsesSent++
				}
			} else {
				validationErrors = append(validationErrors, verr.Error())
			}
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "forms",
		Passed:     formsReceived == 0 || validJSON == formsReceived,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"forms_received":    formsReceived,
			"valid_json":        validJSON,
			"form_types":        formTypes,
			"responses_sent":    responsesSent,
			"validation_errors": validationErrors,
		},
	}
	if !res.Passed {
		res.Error = strings.Join(validationErrors, "; ")
	}
	return res
}

func runBench(cfg RunConfig) ScenarioResult {
	start := time.Now()
	if cfg.Bots <= 0 {
		cfg.Bots = 25
	}
	if cfg.Duration <= 0 {
		cfg.Duration = 15 * time.Second
	}

	var connected atomic.Int32
	var failed atomic.Int32
	var movesSent atomic.Int64
	var wg sync.WaitGroup

	stopAt := time.Now().Add(cfg.Duration)
	for i := 0; i < cfg.Bots; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			botCfg := cfg
			botCfg.Username = fmt.Sprintf("%s_%02d", cfg.Username, idx+1)
			conn, _, err := connectAndSpawn(botCfg)
			if err != nil {
				failed.Add(1)
				return
			}
			defer conn.Close()
			connected.Add(1)

			gd := conn.GameData()
			pos := gd.PlayerPosition
			var tick uint64 = 1
			for time.Now().Before(stopAt) {
				flags := protocol.NewInputFlags(packet.InputFlagCount)
				flags.Set(packet.InputFlagUp)
				pos[0] += 0.05
				if err := conn.WritePacket(&packet.PlayerAuthInput{
					Position:         pos,
					MoveVector:       mgl32.Vec2{0, 1},
					InputData:        flags,
					InputMode:        packet.InputModeMouse,
					PlayMode:         packet.PlayModeScreen,
					InteractionModel: packet.InteractionModelCrosshair,
					Tick:             tick,
				}); err != nil {
					break
				}
				movesSent.Add(1)
				tick++
				time.Sleep(50 * time.Millisecond)
			}
		}(i)
		time.Sleep(80 * time.Millisecond)
	}
	wg.Wait()

	res := ScenarioResult{
		Name:       "bench",
		Passed:     connected.Load() > 0 && failed.Load() == 0,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"requested_bots": cfg.Bots,
			"connected_bots": connected.Load(),
			"failed_bots":    failed.Load(),
			"moves_sent":     movesSent.Load(),
		},
	}
	if !res.Passed {
		res.Error = fmt.Sprintf("%d/%d bots failed to connect", failed.Load(), cfg.Bots)
	}
	return res
}
