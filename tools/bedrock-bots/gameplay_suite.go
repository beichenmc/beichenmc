package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/login"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

const (
	standingEyeHeight = float32(1.62)
	crouchEyeHeight   = float32(1.27)
)

// GameplaySuiteConfig controls `--gameplay-suite` execution.
type GameplaySuiteConfig struct {
	Host       string
	Port       int
	Transport  string
	Version    string
	ProtocolID int32
	Username   string
	Timeout    time.Duration
	RCONHost   string
	RCONPort   int
	RCONPass   string
	JavaCtrl   string
	PeerName   string
	Tests      []string // empty => T1..T7 (T7 skipped if JavaCtrl == "")
}

// GameplaySuiteReport is the structured JSON output of `--gameplay-suite`.
type GameplaySuiteReport struct {
	Target     string           `json:"target"`
	Transport  string           `json:"transport"`
	Protocol   int32            `json:"protocol"`
	Version    string           `json:"version"`
	Timestamp  string           `json:"timestamp"`
	DurationMs int64            `json:"duration_ms"`
	Tests      []ScenarioResult `json:"tests"`
	AllPassed  bool             `json:"all_passed"`
}

type localMetaSnapshot struct {
	Flags     int64
	HasFlags  bool
	Air       int16
	HasAir    bool
	AirMax    int16
	HasAirMax bool
}

type recipeInfo struct {
	RecipeID        string
	RecipeNetworkID uint32
	Block           string
	OutputName      string
	OutputNetID     int32
	OutputBlockRID  int32
	OutputCount     uint16
	Shaped          bool
	InputNames      []string
}

type gameplaySession struct {
	cfg  GameplaySuiteConfig
	conn *minecraft.Conn
	rcon *RCONClient

	localRID       uint64
	localUID       int64
	serverUsername string

	itemNameByID map[int32]string
	itemIDByName map[string]int32

	mu               sync.Mutex
	notifyCh         chan struct{}
	closedCh         chan struct{}
	readErr          error
	rawPacketCounts  map[uint32]int
	pos              mgl32.Vec3
	tick             uint64
	nextReqID        int32
	lastStackNetID   int32
	airBlockRID      uint32
	airBlockKnown    bool
	arenaReady       bool
	arenaX           int32
	arenaY           int32
	arenaZ           int32
	localHealth      float32
	localMeta        localMetaSnapshot
	localMetaHistory []localMetaSnapshot
	recipes          []recipeInfo
	craftingPackets  []*packet.CraftingData
	corrects         []*packet.CorrectPlayerMovePrediction
	disconnects      []*packet.Disconnect
	updateBlocks           []*packet.UpdateBlock
	updateBlocksLayer1     []*packet.UpdateBlock
	updateSubChunkBlocks   []*packet.UpdateSubChunkBlocks
	trimDataSeen           bool
	setActorMotions        []*packet.SetActorMotion
	updatePlayerGameTypes  []*packet.UpdatePlayerGameType
	itemCooldowns          []*packet.ClientStartItemCooldown
	startGameRewindHistory int32
	levelEvents      []*packet.LevelEvent
	levelSounds      []*packet.LevelSoundEvent
	playSounds       []*packet.PlaySound
	addItemActors    []*packet.AddItemActor
	takeItemActors   []*packet.TakeItemActor
	invSlots         []*packet.InventorySlot
	invContents      []*packet.InventoryContent
	mainInv          [36]protocol.ItemInstance
	containerOpens   []*packet.ContainerOpen
	containerCloses  []*packet.ContainerClose
	containerSetData []*packet.ContainerSetData
	stackResponses   []protocol.ItemStackResponse
	addActors        []*packet.AddActor
	moveActors       []*packet.MoveActorAbsolute
	moveActorDeltas  []*packet.MoveActorDelta
	actorEvents      []*packet.ActorEvent
	respawns         []*packet.Respawn
	movePlayers      []*packet.MovePlayer
	playStatuses     []*packet.PlayStatus
	updateAttributes []*packet.UpdateAttributes
	addPlayers       []*packet.AddPlayer
	mobEquipments    []*packet.MobEquipment
	mobArmors        []*packet.MobArmourEquipment
	texts            []*packet.Text
	blockActorData   []*packet.BlockActorData
	gameTypes        []*packet.SetPlayerGameType
}

func newGameplaySession(cfg GameplaySuiteConfig) (*gameplaySession, error) {
	s := &gameplaySession{
		cfg:             cfg,
		itemNameByID:    map[int32]string{},
		itemIDByName:    map[string]int32{},
		notifyCh:        make(chan struct{}, 1),
		closedCh:        make(chan struct{}),
		rawPacketCounts: map[uint32]int{},
		nextReqID:       1,
		localHealth:     20.0,
		localMeta: localMetaSnapshot{
			Air:    -1,
			AirMax: -1,
		},
	}

	if cfg.RCONPort > 0 {
		rconHost := cfg.RCONHost
		if rconHost == "" {
			rconHost = cfg.Host
		}
		rc, err := DialRCON(fmt.Sprintf("%s:%d", rconHost, cfg.RCONPort), cfg.RCONPass, 6*time.Second)
		if err != nil {
			return nil, fmt.Errorf("connect RCON: %w", err)
		}
		s.rcon = rc
	}

	d := minecraft.Dialer{
		IdentityData: login.IdentityData{
			DisplayName: cfg.Username,
			Identity:    "22222222-3333-4444-5555-666666666666",
			XUID:        "2535412345678902",
		},
		DisconnectOnUnknownPackets: false,
		DisconnectOnInvalidPackets: false,
		DisablePortFollowing:       true,
		KeepXBLIdentityData:        false,
		PacketFunc: func(header packet.Header, _ []byte, _, _ net.Addr) {
			s.mu.Lock()
			s.rawPacketCounts[header.PacketID]++
			if header.PacketID == packet.IDTrimData {
				s.trimDataSeen = true
			}
			s.mu.Unlock()
		},
	}
	if cfg.ProtocolID > 0 || cfg.Version != "" {
		d.Protocol = NewOverrideProtocol(cfg.ProtocolID, cfg.Version)
	}

	timeout := cfg.Timeout
	if timeout <= 0 {
		timeout = 25 * time.Second
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()

	addr := fmt.Sprintf("%s:%d", cfg.Host, cfg.Port)
	var conn *minecraft.Conn
	var err error
	if strings.EqualFold(cfg.Transport, "nethernet") {
		conn, err = d.DialContextNetwork(ctx, BuiltinNetherNetNetwork{}, addr)
	} else {
		conn, err = d.DialContext(ctx, "raknet", addr)
	}
	if err != nil {
		if s.rcon != nil {
			_ = s.rcon.Close()
		}
		return nil, fmt.Errorf("dial %s (%s): %w", addr, cfg.Transport, err)
	}
	if err := conn.DoSpawnContext(ctx); err != nil {
		_ = conn.Close()
		if s.rcon != nil {
			_ = s.rcon.Close()
		}
		return nil, fmt.Errorf("spawn: %w", err)
	}

	gd := conn.GameData()
	s.conn = conn
	s.localRID = gd.EntityRuntimeID
	s.localUID = gd.EntityUniqueID
	s.serverUsername = cfg.Username
	s.pos = gd.PlayerPosition
	s.startGameRewindHistory = gd.PlayerMovementSettings.RewindHistorySize
	for _, it := range gd.Items {
		s.itemNameByID[int32(it.RuntimeID)] = it.Name
		s.itemIDByName[it.Name] = int32(it.RuntimeID)
	}

	go s.readLoop()
	s.resolveServerUsername()
	return s, nil
}

// resolveServerUsername queries RCON `list` to discover the server-side Java
// player name (e.g. `B_<name>` when the server applies a Bedrock prefix and
// 16-char Java truncation).
func (s *gameplaySession) resolveServerUsername() {
	if s.rcon == nil {
		return
	}
	reply, err := s.rcon.Cmd("list")
	if err != nil {
		return
	}
	if resolved := matchServerPlayerName(reply, s.cfg.Username); resolved != "" {
		s.serverUsername = resolved
	}
}

func matchServerPlayerName(listReply, bedrockName string) string {
	idx := strings.Index(listReply, ":")
	if idx < 0 {
		return ""
	}
	rawNames := strings.Split(listReply[idx+1:], ",")
	var names []string
	for _, n := range rawNames {
		t := strings.TrimSpace(n)
		if t != "" {
			names = append(names, t)
		}
	}
	// 1. Exact match (no prefix)
	for _, n := range names {
		if strings.EqualFold(n, bedrockName) {
			return n
		}
	}
	// 2. Prefixed + 16-char Java truncated match (e.g. "B_" or "." + bedrockName)
	prefixed := "B_" + bedrockName
	if len(prefixed) > 16 {
		prefixed = prefixed[:16]
	}
	for _, n := range names {
		if strings.EqualFold(n, prefixed) {
			return n
		}
	}
	// 3. Substring match on first 8+ chars of bedrockName
	needle := bedrockName
	if len(needle) > 10 {
		needle = needle[:10]
	}
	for _, n := range names {
		if strings.Contains(strings.ToLower(n), strings.ToLower(needle)) {
			return n
		}
	}
	return ""
}

func (s *gameplaySession) close() {
	if s.conn != nil {
		_ = s.conn.Close()
	}
	if s.rcon != nil {
		_ = s.rcon.Close()
	}
}

func (s *gameplaySession) signal() {
	select {
	case s.notifyCh <- struct{}{}:
	default:
	}
}

func (s *gameplaySession) readLoop() {
	defer close(s.closedCh)
	for {
		pk, err := s.conn.ReadPacket()
		if err != nil {
			s.mu.Lock()
			s.readErr = err
			s.mu.Unlock()
			s.signal()
			return
		}
		s.handlePacket(pk)
		s.signal()
	}
}

func (s *gameplaySession) handlePacket(pk packet.Packet) {
	s.mu.Lock()
	defer s.mu.Unlock()

	switch p := pk.(type) {
	case *packet.CraftingData:
		s.craftingPackets = append(s.craftingPackets, p)
		s.indexRecipesLocked(p)
	case *packet.SetActorData:
		if p.EntityRuntimeID == s.localRID {
			if v, ok := p.EntityMetadata[protocol.EntityDataKeyFlags].(int64); ok {
				s.localMeta.Flags = v
				s.localMeta.HasFlags = true
			}
			if v, ok := p.EntityMetadata[protocol.EntityDataKeyAirSupply].(int16); ok {
				s.localMeta.Air = v
				s.localMeta.HasAir = true
			}
			if v, ok := p.EntityMetadata[protocol.EntityDataKeyAirSupplyMax].(int16); ok {
				s.localMeta.AirMax = v
				s.localMeta.HasAirMax = true
			}
			s.localMetaHistory = append(s.localMetaHistory, s.localMeta)
		}
	case *packet.CorrectPlayerMovePrediction:
		s.corrects = append(s.corrects, p)
	case *packet.Disconnect:
		s.disconnects = append(s.disconnects, p)
	case *packet.UpdateBlock:
		if p.Layer == 0 {
			s.updateBlocks = append(s.updateBlocks, p)
		} else if p.Layer == 1 {
			s.updateBlocksLayer1 = append(s.updateBlocksLayer1, p)
		}
	case *packet.UpdateSubChunkBlocks:
		s.updateSubChunkBlocks = append(s.updateSubChunkBlocks, p)
		for _, b := range p.Blocks {
			s.updateBlocks = append(s.updateBlocks, &packet.UpdateBlock{
				Position:          b.BlockPos,
				NewBlockRuntimeID: b.BlockRuntimeID,
				Flags:             b.Flags,
				Layer:             0,
			})
		}
		for _, b := range p.Extra {
			s.updateBlocksLayer1 = append(s.updateBlocksLayer1, &packet.UpdateBlock{
				Position:          b.BlockPos,
				NewBlockRuntimeID: b.BlockRuntimeID,
				Flags:             b.Flags,
				Layer:             1,
			})
		}
	case *packet.TrimData:
		s.trimDataSeen = true
	case *packet.SetActorMotion:
		s.setActorMotions = append(s.setActorMotions, p)
	case *packet.UpdatePlayerGameType:
		s.updatePlayerGameTypes = append(s.updatePlayerGameTypes, p)
	case *packet.ClientStartItemCooldown:
		s.itemCooldowns = append(s.itemCooldowns, p)
	case *packet.LevelEvent:
		s.levelEvents = append(s.levelEvents, p)
	case *packet.LevelSoundEvent:
		s.levelSounds = append(s.levelSounds, p)
	case *packet.PlaySound:
		s.playSounds = append(s.playSounds, p)
	case *packet.AddItemActor:
		s.addItemActors = append(s.addItemActors, p)
	case *packet.TakeItemActor:
		s.takeItemActors = append(s.takeItemActors, p)
	case *packet.InventorySlot:
		s.invSlots = append(s.invSlots, p)
		if p.WindowID == 0 && int(p.Slot) < len(s.mainInv) {
			s.mainInv[p.Slot] = p.NewItem
		}
	case *packet.InventoryContent:
		s.invContents = append(s.invContents, p)
		if p.WindowID == 0 {
			for i := 0; i < len(p.Content) && i < len(s.mainInv); i++ {
				s.mainInv[i] = p.Content[i]
			}
		}
	case *packet.ContainerOpen:
		s.containerOpens = append(s.containerOpens, p)
	case *packet.ContainerClose:
		s.containerCloses = append(s.containerCloses, p)
	case *packet.ContainerSetData:
		s.containerSetData = append(s.containerSetData, p)
	case *packet.ItemStackResponse:
		for _, r := range p.Responses {
			s.stackResponses = append(s.stackResponses, r)
			if r.Status == protocol.ItemStackResponseStatusOK {
				for _, ci := range r.ContainerInfo {
					cid := ci.Container.ContainerID
					if cid == protocol.ContainerHotBar || cid == protocol.ContainerInventory || cid == protocol.ContainerCombinedHotBarAndInventory {
						for _, si := range ci.SlotInfo {
							if int(si.Slot) < len(s.mainInv) {
								s.mainInv[si.Slot].StackNetworkID = si.StackNetworkID
								s.mainInv[si.Slot].Stack.Count = uint16(si.Count)
								if si.Count == 0 {
									s.mainInv[si.Slot] = protocol.ItemInstance{}
								}
							}
						}
					}
				}
			}
		}
	case *packet.AddActor:
		s.addActors = append(s.addActors, p)
	case *packet.MoveActorAbsolute:
		s.moveActors = append(s.moveActors, p)
	case *packet.MoveActorDelta:
		s.moveActorDeltas = append(s.moveActorDeltas, p)
	case *packet.ActorEvent:
		s.actorEvents = append(s.actorEvents, p)
	case *packet.Respawn:
		s.respawns = append(s.respawns, p)
	case *packet.MovePlayer:
		s.movePlayers = append(s.movePlayers, p)
		if p.EntityRuntimeID == s.localRID {
			s.pos = p.Position
		}
	case *packet.PlayStatus:
		s.playStatuses = append(s.playStatuses, p)
	case *packet.UpdateAttributes:
		s.updateAttributes = append(s.updateAttributes, p)
		if p.EntityRuntimeID == s.localRID {
			for _, a := range p.Attributes {
				if a.Name == "minecraft:health" {
					s.localHealth = a.Value
				}
			}
		}
	case *packet.AddPlayer:
		s.addPlayers = append(s.addPlayers, p)
	case *packet.MobEquipment:
		s.mobEquipments = append(s.mobEquipments, p)
	case *packet.MobArmourEquipment:
		s.mobArmors = append(s.mobArmors, p)
	case *packet.Text:
		s.texts = append(s.texts, p)
	case *packet.BlockActorData:
		s.blockActorData = append(s.blockActorData, p)
	case *packet.SetPlayerGameType:
		s.gameTypes = append(s.gameTypes, p)
	}
}

func (s *gameplaySession) indexRecipesLocked(cd *packet.CraftingData) {
	if cd.ClearRecipes {
		s.recipes = s.recipes[:0]
	}
	extractInputs := func(descs []protocol.ItemDescriptorCount) []string {
		var names []string
		for _, d := range descs {
			switch desc := d.Descriptor.(type) {
			case *protocol.DefaultItemDescriptor:
				if desc.Name != "" {
					names = append(names, desc.Name)
				}
			case *protocol.ItemTagItemDescriptor:
				if desc.Tag != "" {
					names = append(names, "#"+desc.Tag)
				}
			}
		}
		return names
	}
	for _, r := range cd.ShapedRecipes {
		if len(r.Output) == 0 {
			continue
		}
		out := r.Output[0]
		s.recipes = append(s.recipes, recipeInfo{
			RecipeID:        r.RecipeID,
			RecipeNetworkID: r.RecipeNetworkID,
			Block:           r.Block,
			OutputName:      s.itemNameByID[out.NetworkID],
			OutputNetID:     out.NetworkID,
			OutputBlockRID:  out.BlockRuntimeID,
			OutputCount:     out.Count,
			Shaped:          true,
			InputNames:      extractInputs(r.Input),
		})
	}
	for _, r := range cd.ShapelessRecipes {
		if len(r.Output) == 0 {
			continue
		}
		out := r.Output[0]
		s.recipes = append(s.recipes, recipeInfo{
			RecipeID:        r.RecipeID,
			RecipeNetworkID: r.RecipeNetworkID,
			Block:           r.Block,
			OutputName:      s.itemNameByID[out.NetworkID],
			OutputNetID:     out.NetworkID,
			OutputBlockRID:  out.BlockRuntimeID,
			OutputCount:     out.Count,
			Shaped:          false,
			InputNames:      extractInputs(r.Input),
		})
	}
}

func (s *gameplaySession) waitFor(timeout time.Duration, pred func() bool) bool {
	deadline := time.Now().Add(timeout)
	for {
		s.mu.Lock()
		ok := pred()
		s.mu.Unlock()
		if ok {
			return true
		}
		rem := time.Until(deadline)
		if rem <= 0 {
			return false
		}
		timer := time.NewTimer(minDuration(rem, 40*time.Millisecond))
		select {
		case <-s.notifyCh:
			timer.Stop()
		case <-s.closedCh:
			timer.Stop()
			s.mu.Lock()
			ok = pred()
			s.mu.Unlock()
			return ok
		case <-timer.C:
		}
	}
}

func minDuration(a, b time.Duration) time.Duration {
	if a < b {
		return a
	}
	return b
}

func (s *gameplaySession) allocReqID() int32 {
	s.mu.Lock()
	defer s.mu.Unlock()
	id := s.nextReqID
	s.nextReqID += 2
	return id
}

func (s *gameplaySession) currentPos() mgl32.Vec3 {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.pos
}

func (s *gameplaySession) sendAuthInput(pos mgl32.Vec3, delta mgl32.Vec3, moveVec mgl32.Vec2, flags protocol.InputFlags, blockActions []protocol.PlayerBlockAction) error {
	s.mu.Lock()
	s.tick++
	tk := s.tick
	s.pos = pos
	s.mu.Unlock()

	pk := &packet.PlayerAuthInput{
		Pitch:              0,
		Yaw:                0,
		HeadYaw:            0,
		Position:           pos,
		MoveVector:         moveVec,
		InputData:          flags,
		InputMode:          packet.InputModeMouse,
		PlayMode:           packet.PlayModeScreen,
		InteractionModel:   packet.InteractionModelCrosshair,
		Tick:               tk,
		Delta:              delta,
		AnalogueMoveVector: moveVec,
		CameraOrientation:  mgl32.Vec3{0, 0, 1},
		RawMoveVector:      moveVec,
	}
	if len(blockActions) > 0 {
		pk.BlockActions = protocol.Option(blockActions)
	}
	return s.conn.WritePacket(pk)
}

func (s *gameplaySession) pumpStandingTicks(n int) {
	flags := protocol.NewInputFlags(packet.InputFlagCount)
	flags.Set(packet.InputFlagVerticalCollision)
	for i := 0; i < n; i++ {
		_ = s.sendAuthInput(s.currentPos(), mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, flags, nil)
		time.Sleep(50 * time.Millisecond)
	}
}

func (s *gameplaySession) rconCmd(cmd string) (string, error) {
	if s.rcon == nil {
		return "", errors.New("rcon not configured (pass --rcon-port and --rcon-pass)")
	}
	return s.rcon.Cmd(cmd)
}

// ensureArena creates a deterministic flat 17x17 stone platform with 7 blocks of air
// above it near spawn so random world terrain never introduces flaky collisions.
func (s *gameplaySession) ensureArena() error {
	s.mu.Lock()
	if s.arenaReady {
		s.mu.Unlock()
		return nil
	}
	cur := s.pos
	s.mu.Unlock()

	ax := int32(math.Floor(float64(cur.X())))
	az := int32(math.Floor(float64(cur.Z())))
	ay := int32(math.Floor(float64(cur.Y() - standingEyeHeight)))
	if ay < 64 {
		ay = 100
	} else if ay < 120 {
		// Elevate slightly above surface trees/hills for a clean open sky platform.
		ay += 12
	}

	setupCmds := []string{
		"gamerule doDaylightCycle false",
		"gamerule doMobSpawning false",
		"time set 6000",
		"difficulty normal",
		fmt.Sprintf("fill %d %d %d %d %d %d minecraft:stone", ax-8, ay-1, az-8, ax+8, ay-1, az+8),
		fmt.Sprintf("fill %d %d %d %d %d %d minecraft:air", ax-8, ay, az-8, ax+8, ay+6, az+8),
		fmt.Sprintf("gamemode survival %s", s.serverUsername),
	}
	for _, cmd := range setupCmds {
		if _, err := s.rconCmd(cmd); err != nil {
			return fmt.Errorf("arena setup %q: %w", cmd, err)
		}
	}

	s.mu.Lock()
	s.arenaX = ax
	s.arenaY = ay
	s.arenaZ = az
	s.arenaReady = true
	s.mu.Unlock()

	return s.teleportBotToArena(0.5, 0.5)
}

func (s *gameplaySession) teleportBotToArena(offX, offZ float64) error {
	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	moveCur := len(s.movePlayers)
	s.mu.Unlock()

	tx := float64(ax) + offX
	ty := float64(ay)
	tz := float64(az) + offZ
	if _, err := s.rconCmd(fmt.Sprintf("tp %s %.2f %.2f %.2f", s.serverUsername, tx, ty, tz)); err != nil {
		return err
	}
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := moveCur; i < len(s.movePlayers); i++ {
			if s.movePlayers[i].EntityRuntimeID == s.localRID {
				return true
			}
		}
		return false
	})
	// Align position to exact standing eye height above stone floor and send settle ticks.
	s.mu.Lock()
	s.pos = mgl32.Vec3{float32(tx), float32(ay) + standingEyeHeight, float32(tz)}
	s.mu.Unlock()
	s.pumpStandingTicks(3)
	return nil
}

// findRecipe searches CraftingData recipes by output name and optional required input substring.
func (s *gameplaySession) findRecipe(outputName, requiredInputSubstr string) (recipeInfo, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, r := range s.recipes {
		if r.OutputName != outputName {
			continue
		}
		if requiredInputSubstr == "" {
			return r, true
		}
		for _, in := range r.InputNames {
			if strings.Contains(in, requiredInputSubstr) {
				return r, true
			}
		}
	}
	// Fallback: match by output name alone.
	for _, r := range s.recipes {
		if r.OutputName == outputName {
			return r, true
		}
	}
	return recipeInfo{}, false
}

func (s *gameplaySession) sendStackRequestAndWait(actions []protocol.StackRequestAction, timeout time.Duration) (protocol.ItemStackResponse, bool, error) {
	reqID := s.allocReqID()
	s.mu.Lock()
	startIdx := len(s.stackResponses)
	s.mu.Unlock()

	err := s.conn.WritePacket(&packet.ItemStackRequest{
		Requests: []protocol.ItemStackRequest{{
			RequestID: reqID,
			Actions:   actions,
		}},
	})
	if err != nil {
		return protocol.ItemStackResponse{}, false, err
	}

	var got protocol.ItemStackResponse
	found := s.waitFor(timeout, func() bool {
		for i := startIdx; i < len(s.stackResponses); i++ {
			if s.stackResponses[i].RequestID == reqID {
				got = s.stackResponses[i]
				return true
			}
		}
		return false
	})
	return got, found, nil
}

func findResponseSlot(resp protocol.ItemStackResponse, containerID byte, slot byte) (protocol.StackResponseSlotInfo, bool) {
	for _, ci := range resp.ContainerInfo {
		if ci.Container.ContainerID == containerID {
			for _, si := range ci.SlotInfo {
				if si.Slot == slot {
					return si, true
				}
			}
		}
	}
	return protocol.StackResponseSlotInfo{}, false
}

func (s *gameplaySession) findHotbarItem(itemName string) (byte, protocol.ItemInstance, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	targetID, ok := s.itemIDByName[itemName]
	if !ok {
		return 0, protocol.ItemInstance{}, false
	}
	for slot := 0; slot < 9; slot++ {
		inst := s.mainInv[slot]
		if inst.Stack.NetworkID == targetID && inst.Stack.Count > 0 {
			return byte(slot), inst, true
		}
	}
	return 0, protocol.ItemInstance{}, false
}

func metaFlagsValid(m localMetaSnapshot) (breathing, collision, gravity bool) {
	if !m.HasFlags {
		return false, false, false
	}
	breathing = (m.Flags & (1 << protocol.EntityDataFlagBreathing)) != 0
	collision = (m.Flags & (1 << protocol.EntityDataFlagHasCollision)) != 0
	gravity = (m.Flags & (1 << protocol.EntityDataFlagHasGravity)) != 0
	return
}

// RunGameplaySuite executes the full T1..T7 semantic E2E suite against a live server.
func RunGameplaySuite(cfg GameplaySuiteConfig) GameplaySuiteReport {
	start := time.Now()
	rep := GameplaySuiteReport{
		Target:    fmt.Sprintf("%s:%d", cfg.Host, cfg.Port),
		Transport: strings.ToLower(cfg.Transport),
		Protocol:  protocol.CurrentProtocol,
		Version:   protocol.CurrentVersion,
		Timestamp: time.Now().UTC().Format(time.RFC3339),
		AllPassed: true,
	}
	if cfg.ProtocolID > 0 {
		rep.Protocol = cfg.ProtocolID
	}
	if cfg.Version != "" {
		rep.Version = cfg.Version
	}

	selected := parseGameplayTests(cfg.Tests, cfg.JavaCtrl != "")
	if len(cfg.Tests) == 0 {
		selected = append(selected, "T9", "T10", "T11")
	}
	sess, err := newGameplaySession(cfg)
	if err != nil {
		rep.AllPassed = false
		rep.Tests = append(rep.Tests, ScenarioResult{
			Name:   "T0_connect_spawn",
			Passed: false,
			Error:  err.Error(),
		})
		rep.DurationMs = time.Since(start).Milliseconds()
		return rep
	}
	defer sess.close()

	for _, tname := range selected {
		var res ScenarioResult
		switch tname {
		case "T1":
			res = sess.runT1HandshakeRegistryRecipes()
		case "T2":
			res = sess.runT2MovementPhysics()
		case "T3":
			res = sess.runT3MiningDropsWorldEvents()
		case "T4":
			res = sess.runT4Inventory2x2CraftingCloseReopen()
		case "T5":
			res = sess.runT5BlockContainers()
		case "T6":
			res = sess.runT6CombatMobsExplosionRespawn()
		case "T7":
			res = sess.runT7DualJavaBedrockCrossplay()
		case "T9":
			res = sess.runT9MiningCracksAndLayer1Sync()
		case "T10":
			res = sess.runT10InventoryLatencyAndBundleAntidupe()
		case "T11":
			res = sess.runT11MovementRewindAndAnticheatSoak()
		default:
			res = ScenarioResult{
				Name:   tname,
				Passed: false,
				Error:  "unknown gameplay test: " + tname,
			}
		}
		rep.Tests = append(rep.Tests, res)
		if !res.Passed {
			rep.AllPassed = false
		}
	}
	rep.DurationMs = time.Since(start).Milliseconds()
	return rep
}

func parseGameplayTests(raw []string, hasJavaCtrl bool) []string {
	if len(raw) == 0 {
		if hasJavaCtrl {
			return []string{"T1", "T2", "T3", "T4", "T5", "T6", "T7"}
		}
		return []string{"T1", "T2", "T3", "T4", "T5", "T6"}
	}
	var out []string
	seen := map[string]struct{}{}
	for _, r := range raw {
		for _, part := range strings.Split(r, ",") {
			p := strings.ToUpper(strings.TrimSpace(part))
			if p == "" {
				continue
			}
			if _, ok := seen[p]; !ok {
				seen[p] = struct{}{}
				out = append(out, p)
			}
		}
	}
	return out
}

// =============================================================================
// T1: Handshake, Registry & Recipes
// =============================================================================

func (s *gameplaySession) runT1HandshakeRegistryRecipes() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T1_handshake_registry_recipes", Details: map[string]any{}}

	// Wait up to 3s for deferred post-spawn packets (CraftingData, SetActorData, Jigsaw, VoxelShapes).
	s.waitFor(3000*time.Millisecond, func() bool {
		return len(s.craftingPackets) > 0 && s.localMeta.HasFlags && s.localMeta.HasAir && s.localMeta.HasAirMax
	})

	s.mu.Lock()
	startGameSeen := s.rawPacketCounts[packet.IDStartGame] > 0
	itemRegSeen := s.rawPacketCounts[packet.IDItemRegistry] > 0
	jigsawSeen := s.rawPacketCounts[packet.IDJigsawStructureData] > 0
	voxelSeen := s.rawPacketCounts[packet.IDVoxelShapes] > 0
	meta := s.localMeta
	recipesCopy := append([]recipeInfo(nil), s.recipes...)
	totalRecipes := 0
	shapedCount := 0
	shapelessCount := 0
	for _, cd := range s.craftingPackets {
		if cd.ClearRecipes {
			totalRecipes = 0
			shapedCount = 0
			shapelessCount = 0
		}
		shapedCount += len(cd.ShapedRecipes)
		shapelessCount += len(cd.ShapelessRecipes)
		totalRecipes += len(cd.ShapedRecipes) + len(cd.ShapelessRecipes) +
			len(cd.MultiRecipes) + len(cd.UserDataShapelessRecipes) +
			len(cd.SmithingTransformRecipes) + len(cd.SmithingTrimRecipes)
	}
	s.mu.Unlock()

	gd := s.conn.GameData()
	breathing, collision, gravity := metaFlagsValid(meta)

	requiredBlocks := []string{
		"minecraft:crafting_table",
		"minecraft:oak_planks",
		"minecraft:chest",
		"minecraft:furnace",
		"minecraft:torch",
		"minecraft:stone_stairs",
		"minecraft:normal_stone_stairs",
	}
	blockCheck := map[string]map[string]any{}
	var errs []string

	// Verify StartGame.WorldSpawn.Y is positive and coherent with PlayerPosition.Y
	// (catches UBlockPos encoding bug where y=64 -> 32 or y=65 -> -33).
	expectedFeetY := float64(gd.PlayerPosition.Y() - standingEyeHeight)
	worldSpawnY := gd.WorldSpawn.Y()
	worldSpawnValid := worldSpawnY > 0 && math.Abs(float64(worldSpawnY)-expectedFeetY) <= 20.0
	if !worldSpawnValid {
		errs = append(errs, fmt.Sprintf("StartGame.WorldSpawn.Y=%d invalid vs PlayerPosition.Y=%.2f (possible UBlockPos corruption)", worldSpawnY, gd.PlayerPosition.Y()))
	}

	for _, name := range requiredBlocks {
		found := 0
		nonZero := 0
		zero := 0
		var sampleRID int32
		for _, r := range recipesCopy {
			if r.OutputName == name {
				found++
				if r.OutputBlockRID != 0 {
					nonZero++
					if sampleRID == 0 {
						sampleRID = r.OutputBlockRID
					}
				} else {
					zero++
				}
			}
		}
		blockCheck[name] = map[string]any{
			"recipes_found":     found,
			"nonzero_block_rid": nonZero,
			"zero_block_rid":    zero,
			"sample_block_rid":  sampleRID,
		}
		if found == 0 {
			errs = append(errs, fmt.Sprintf("CraftingData missing recipe for %s", name))
		} else if zero > 0 {
			errs = append(errs, fmt.Sprintf("CraftingData recipe for %s has BlockRuntimeID==0 (%d/%d recipes)", name, zero, found))
		}
	}

	if !startGameSeen || gd.EntityRuntimeID == 0 {
		errs = append(errs, "StartGame missing or EntityRuntimeID==0")
	}
	if !itemRegSeen || len(gd.Items) == 0 {
		errs = append(errs, fmt.Sprintf("ItemRegistry missing or empty (count=%d)", len(gd.Items)))
	}
	if !jigsawSeen {
		errs = append(errs, "JigsawStructureData (0x139) not observed")
	}
	if !voxelSeen {
		errs = append(errs, "VoxelShapes not observed")
	}
	if !meta.HasFlags || !breathing || !collision || !gravity {
		errs = append(errs, fmt.Sprintf("SetActorData flags invalid (has=%v flags=0x%x breathing=%v collision=%v gravity=%v)",
			meta.HasFlags, uint64(meta.Flags), breathing, collision, gravity))
	}
	if !meta.HasAir || meta.Air != 300 || !meta.HasAirMax || meta.AirMax != 300 {
		errs = append(errs, fmt.Sprintf("SetActorData air invalid (air=%d/%d want 300/300)", meta.Air, meta.AirMax))
	}
	if totalRecipes < 200 {
		errs = append(errs, fmt.Sprintf("CraftingData recipe count %d < 200", totalRecipes))
	}

	res.Details = map[string]any{
		"start_game_seen":     startGameSeen,
		"item_registry_seen":  itemRegSeen,
		"item_registry_count": len(gd.Items),
		"jigsaw_seen":         jigsawSeen,
		"voxel_shapes_seen":   voxelSeen,
		"entity_runtime_id":   gd.EntityRuntimeID,
		"world_spawn":         []int32{gd.WorldSpawn.X(), gd.WorldSpawn.Y(), gd.WorldSpawn.Z()},
		"world_spawn_y_valid": worldSpawnValid,
		"player_start_pos":    []float32{gd.PlayerPosition.X(), gd.PlayerPosition.Y(), gd.PlayerPosition.Z()},
		"flags_hex":           fmt.Sprintf("0x%x", uint64(meta.Flags)),
		"breathing":           breathing,
		"has_collision":       collision,
		"has_gravity":         gravity,
		"air_supply":          meta.Air,
		"air_supply_max":      meta.AirMax,
		"total_recipes":       totalRecipes,
		"shaped_recipes":      shapedCount,
		"shapeless_recipes":   shapelessCount,
		"block_item_outputs":  blockCheck,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T2: Movement & Physics
// =============================================================================

func (s *gameplaySession) runT2MovementPhysics() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T2_movement_physics", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	s.mu.Lock()
	correctsBefore := len(s.corrects)
	disconnectsBefore := len(s.disconnects)
	metaHistBefore := len(s.localMetaHistory)
	groundY := float32(s.arenaY)
	pos := s.pos
	s.mu.Unlock()

	ticksSent := 0
	var writeErr error
	step := func(nextPos, delta mgl32.Vec3, moveVec mgl32.Vec2, flags protocol.InputFlags) bool {
		if err := s.sendAuthInput(nextPos, delta, moveVec, flags, nil); err != nil {
			writeErr = err
			return false
		}
		pos = nextPos
		ticksSent++
		time.Sleep(50 * time.Millisecond)
		return true
	}

	// 1) Stand grounded (4 ticks)
	for i := 0; i < 4; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagVerticalCollision)
		if !step(mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z()}, mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, f) {
			break
		}
	}

	// 2) Walk forward +Z (6 ticks, 0.215 blocks/tick)
	for i := 0; i < 6 && writeErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.215}
		step(next, mgl32.Vec3{0, -0.0784, 0.215}, mgl32.Vec2{0, 1}, f)
	}

	// 3) Sprint forward +Z (6 ticks, 0.28 blocks/tick)
	for i := 0; i < 6 && writeErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		if i == 0 {
			f.Set(packet.InputFlagStartSprinting)
		}
		if i < 5 {
			f.Set(packet.InputFlagSprinting)
		} else {
			f.Set(packet.InputFlagStopSprinting)
		}
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.28}
		step(next, mgl32.Vec3{0, -0.0784, 0.28}, mgl32.Vec2{0, 1}, f)
	}

	// 4) Jump arc (vanilla gravity: vy0=0.42, then (vy-0.08)*0.98)
	feetY := groundY
	vy := float32(0.42)
	for i := 0; i < 12 && writeErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		if i == 0 {
			f.Set(packet.InputFlagStartJumping)
			f.Set(packet.InputFlagJumping)
		}
		nextFeet := feetY + vy
		onGround := false
		if nextFeet <= groundY {
			nextFeet = groundY
			onGround = true
			f.Set(packet.InputFlagVerticalCollision)
		}
		dy := nextFeet - feetY
		feetY = nextFeet
		next := mgl32.Vec3{pos.X(), feetY + standingEyeHeight, pos.Z()}
		step(next, mgl32.Vec3{0, dy, 0}, mgl32.Vec2{0, 0}, f)
		if onGround {
			break
		}
		vy = (vy - 0.08) * 0.98
	}

	// 5) Sneak forward +Z (6 ticks; real Bedrock always sends feet_y + 1.62 even while crouching)
	for i := 0; i < 6 && writeErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		if i == 0 {
			f.Set(packet.InputFlagStartSneaking)
		}
		f.Set(packet.InputFlagSneaking)
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.065}
		step(next, mgl32.Vec3{0, -0.0784, 0.065}, mgl32.Vec2{0, 1}, f)
	}
	if writeErr == nil {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagStopSneaking)
		f.Set(packet.InputFlagVerticalCollision)
		step(mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z()}, mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, f)
	}

	time.Sleep(300 * time.Millisecond)

	s.mu.Lock()
	correctsDelta := len(s.corrects) - correctsBefore
	disconnectsDelta := len(s.disconnects) - disconnectsBefore
	underwaterBubbles := false
	for i := metaHistBefore; i < len(s.localMetaHistory); i++ {
		m := s.localMetaHistory[i]
		b, _, _ := metaFlagsValid(m)
		if (m.HasAir && m.Air < 300) || (m.HasFlags && !b) {
			underwaterBubbles = true
		}
	}
	latestMeta := s.localMeta
	s.mu.Unlock()

	breathing, _, _ := metaFlagsValid(latestMeta)
	if latestMeta.Air < 300 || !breathing {
		underwaterBubbles = true
	}

	var errs []string
	if writeErr != nil {
		errs = append(errs, fmt.Sprintf("write error: %v", writeErr))
	}
	if ticksSent < 20 {
		errs = append(errs, fmt.Sprintf("sent %d ticks < 20", ticksSent))
	}
	if correctsDelta != 0 {
		errs = append(errs, fmt.Sprintf("received %d CorrectPlayerMovePrediction rollbacks (want 0)", correctsDelta))
	}
	if underwaterBubbles {
		errs = append(errs, fmt.Sprintf("underwater/air regression detected (air=%d breathing=%v)", latestMeta.Air, breathing))
	}
	if disconnectsDelta != 0 {
		errs = append(errs, fmt.Sprintf("received %d Disconnect packets", disconnectsDelta))
	}

	res.Details = map[string]any{
		"ticks_sent":         ticksSent,
		"corrects":           correctsDelta,
		"disconnects":        disconnectsDelta,
		"underwater_bubbles": underwaterBubbles,
		"final_air":          latestMeta.Air,
		"final_pos":          []float32{pos.X(), pos.Y(), pos.Z()},
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T3: Mining, Drops & World Events
// =============================================================================

func (s *gameplaySession) mineBlock(pos protocol.BlockPos, face int32, holdTicks int) error {
	startFlags := protocol.NewInputFlags(packet.InputFlagCount)
	startFlags.Set(packet.InputFlagVerticalCollision)
	startFlags.Set(packet.InputFlagPerformBlockActions)
	if err := s.sendAuthInput(s.currentPos(), mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, startFlags, []protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStartBreak, BlockPos: pos, Face: face},
	}); err != nil {
		return err
	}
	time.Sleep(50 * time.Millisecond)

	standFlags := protocol.NewInputFlags(packet.InputFlagCount)
	standFlags.Set(packet.InputFlagVerticalCollision)
	for i := 0; i < holdTicks; i++ {
		if err := s.sendAuthInput(s.currentPos(), mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, standFlags, nil); err != nil {
			return err
		}
		time.Sleep(50 * time.Millisecond)
	}

	endFlags := protocol.NewInputFlags(packet.InputFlagCount)
	endFlags.Set(packet.InputFlagVerticalCollision)
	endFlags.Set(packet.InputFlagPerformBlockActions)
	return s.sendAuthInput(s.currentPos(), mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, endFlags, []protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionAbortBreak, BlockPos: pos, Face: face},
		{Action: protocol.PlayerActionPredictDestroyBlock, BlockPos: pos, Face: face},
	})
}

func (s *gameplaySession) runT3MiningDropsWorldEvents() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T3_mining_drops_world_events", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if err := s.teleportBotToArena(0.5, 0.5); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if _, err := s.rconCmd("clear " + s.serverUsername); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	time.Sleep(150 * time.Millisecond)

	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	ubBeforePlace := len(s.updateBlocks)
	s.mu.Unlock()

	logPos := protocol.BlockPos{ax, ay, az + 2}
	leavesPos := protocol.BlockPos{ax + 1, ay, az + 2}

	if _, err := s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:oak_log", logPos.X(), logPos.Y(), logPos.Z())); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if _, err := s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:oak_leaves[persistent=true]", leavesPos.X(), leavesPos.Y(), leavesPos.Z())); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	var logInitialRID, leavesInitialRID uint32
	s.waitFor(1500*time.Millisecond, func() bool {
		logInitialRID = 0
		leavesInitialRID = 0
		for i := ubBeforePlace; i < len(s.updateBlocks); i++ {
			u := s.updateBlocks[i]
			if u.NewBlockRuntimeID == 0 || (s.airBlockKnown && u.NewBlockRuntimeID == s.airBlockRID) {
				continue
			}
			if u.Position == logPos {
				logInitialRID = u.NewBlockRuntimeID
			}
			if u.Position == leavesPos {
				leavesInitialRID = u.NewBlockRuntimeID
			}
		}
		// oak_log and oak_leaves have distinct non-zero runtime IDs; rejecting equal RIDs
		// also prevents two stale air updates from ensureArena's `fill ... air` from matching.
		return logInitialRID != 0 && leavesInitialRID != 0 && logInitialRID != leavesInitialRID
	})

	s.mu.Lock()
	ubBeforeMine := len(s.updateBlocks)
	leBeforeMine := len(s.levelEvents)
	itemActorBeforeMine := len(s.addItemActors)
	invSlotBeforeMine := len(s.invSlots)
	invContentBeforeMine := len(s.invContents)
	oakLogNetID := s.itemIDByName["minecraft:oak_log"]
	s.mu.Unlock()

	// 1. Mine oak_leaves (fast bare-hand break ~0.3s -> 10 ticks).
	if err := s.mineBlock(leavesPos, 1, 10); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = fmt.Sprintf("mine oak_leaves: %v", err)
		return res
	}
	var leavesBrokenRID uint32
	leavesBroke := s.waitFor(1500*time.Millisecond, func() bool {
		for i := ubBeforeMine; i < len(s.updateBlocks); i++ {
			u := s.updateBlocks[i]
			if u.Position == leavesPos && u.NewBlockRuntimeID != leavesInitialRID {
				leavesBrokenRID = u.NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	// 2. Mine oak_log (bare-hand hardness 2.0 * 1.5s = 3.0s -> 65 ticks).
	if err := s.mineBlock(logPos, 1, 65); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = fmt.Sprintf("mine oak_log: %v", err)
		return res
	}
	var logBrokenRID uint32
	logBroke := s.waitFor(2000*time.Millisecond, func() bool {
		for i := ubBeforeMine; i < len(s.updateBlocks); i++ {
			u := s.updateBlocks[i]
			if u.Position == logPos && u.NewBlockRuntimeID != logInitialRID {
				logBrokenRID = u.NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	if logBroke {
		s.mu.Lock()
		s.airBlockRID = logBrokenRID
		s.airBlockKnown = true
		s.mu.Unlock()
	}

	// Wait briefly for AddItemActor (and metadata update) of dropped oak_log.
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := itemActorBeforeMine; i < len(s.addItemActors); i++ {
			a := s.addItemActors[i]
			if a.Item.Stack.NetworkID == oakLogNetID && a.Item.Stack.BlockRuntimeID != 0 {
				return true
			}
		}
		return false
	})

	// Walk directly onto the broken oak_log position to pick it up.
	cur := s.currentPos()
	targetZ := float32(logPos.Z()) + 0.5
	steps := 12
	dz := (targetZ - cur.Z()) / float32(steps)
	for i := 0; i < steps; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		cur[2] += dz
		_ = s.sendAuthInput(cur, mgl32.Vec3{0, -0.0784, dz}, mgl32.Vec2{0, 1}, f, nil)
		time.Sleep(50 * time.Millisecond)
	}

	// Wait for pickup HUD update (InventorySlot or InventoryContent) with oak_log.
	var pickedUpItem protocol.ItemInstance
	pickedUp := s.waitFor(2000*time.Millisecond, func() bool {
		for i := invSlotBeforeMine; i < len(s.invSlots); i++ {
			sl := s.invSlots[i]
			if sl.WindowID == 0 && sl.NewItem.Stack.NetworkID == oakLogNetID && sl.NewItem.Stack.Count > 0 {
				pickedUpItem = sl.NewItem
				return true
			}
		}
		for i := invContentBeforeMine; i < len(s.invContents); i++ {
			ic := s.invContents[i]
			if ic.WindowID == 0 {
				for _, inst := range ic.Content {
					if inst.Stack.NetworkID == oakLogNetID && inst.Stack.Count > 0 {
						pickedUpItem = inst
						return true
					}
				}
			}
		}
		return false
	})

	s.mu.Lock()
	le2001Count := 0
	le2001NonZero := 0
	le2020Count := 0
	for i := leBeforeMine; i < len(s.levelEvents); i++ {
		ev := s.levelEvents[i]
		if ev.EventType == packet.LevelEventParticlesDestroyBlock { // 2001
			le2001Count++
			if ev.EventData != 0 {
				le2001NonZero++
			}
		}
		if ev.EventType == packet.LevelEventParticlesEvaporateWater { // 2020
			le2020Count++
		}
	}

	sawOakLogDrop := false
	oakLogDropBlockRID := int32(0)
	for i := itemActorBeforeMine; i < len(s.addItemActors); i++ {
		a := s.addItemActors[i]
		if a.Item.Stack.NetworkID == oakLogNetID {
			sawOakLogDrop = true
			if a.Item.Stack.BlockRuntimeID != 0 {
				oakLogDropBlockRID = a.Item.Stack.BlockRuntimeID
			}
		}
	}
	s.mu.Unlock()

	var errs []string
	if !leavesBroke {
		errs = append(errs, "oak_leaves UpdateBlock to air not received")
	}
	if !logBroke {
		errs = append(errs, "oak_log UpdateBlock to air not received")
	}
	if leavesBroke && logBroke && leavesBrokenRID != logBrokenRID {
		errs = append(errs, fmt.Sprintf("broken leaves RID (%d) != broken log RID (%d) (expected common air RID)", leavesBrokenRID, logBrokenRID))
	}
	if le2001NonZero == 0 {
		errs = append(errs, fmt.Sprintf("expected LevelEvent 2001 with non-zero block RID (saw total=%d nonzero=%d)", le2001Count, le2001NonZero))
	}
	if le2020Count != 0 {
		errs = append(errs, fmt.Sprintf("received %d forbidden LevelEvent 2020 smoke packets (want 0)", le2020Count))
	}
	if !sawOakLogDrop {
		errs = append(errs, "AddItemActor for oak_log drop not received")
	} else if oakLogDropBlockRID == 0 {
		errs = append(errs, "AddItemActor for oak_log drop has BlockRuntimeID == 0")
	}
	if !pickedUp {
		errs = append(errs, "pickup did not update HUD InventorySlot/InventoryContent with oak_log")
	} else {
		if pickedUpItem.Stack.BlockRuntimeID == 0 {
			errs = append(errs, "picked-up oak_log in HUD has BlockRuntimeID == 0")
		}
		if pickedUpItem.StackNetworkID <= 0 {
			errs = append(errs, fmt.Sprintf("picked-up oak_log in HUD has StackNetworkID == %d (want > 0)", pickedUpItem.StackNetworkID))
		}
	}

	res.Details = map[string]any{
		"leaves_initial_rid":     leavesInitialRID,
		"leaves_broken_rid":      leavesBrokenRID,
		"log_initial_rid":        logInitialRID,
		"log_broken_rid":         logBrokenRID,
		"level_event_2001":       le2001Count,
		"level_event_2001_nz":    le2001NonZero,
		"level_event_2020":       le2020Count,
		"oak_log_drop_seen":      sawOakLogDrop,
		"oak_log_drop_block_rid": oakLogDropBlockRID,
		"picked_up":              pickedUp,
		"pickup_block_rid":       pickedUpItem.Stack.BlockRuntimeID,
		"pickup_stack_net_id":    pickedUpItem.StackNetworkID,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T4: Inventory, 2x2 Crafting, Close & Reopen
// =============================================================================

func (s *gameplaySession) runT4Inventory2x2CraftingCloseReopen() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T4_inventory_2x2_crafting_close_reopen", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	// Ensure deterministic inventory: clear & give 2 oak_log (1 for manual 2x2 craft, 1 for CraftRecipeAuto).
	if _, err := s.rconCmd("clear " + s.serverUsername); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	time.Sleep(150 * time.Millisecond)
	if _, err := s.rconCmd(fmt.Sprintf("give %s minecraft:oak_log 2", s.serverUsername)); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	var logSlot byte
	var logInst protocol.ItemInstance
	haveLog := s.waitFor(2000*time.Millisecond, func() bool {
		targetID := s.itemIDByName["minecraft:oak_log"]
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == targetID && s.mainInv[i].Stack.Count >= 2 {
				logSlot = byte(i)
				logInst = s.mainInv[i]
				return true
			}
		}
		return false
	})
	if !haveLog {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = "failed to receive 2 oak_log in hotbar via RCON give"
		return res
	}

	planksRecipe, hasPlanksRecipe := s.findRecipe("minecraft:oak_planks", "oak_log")
	tableRecipe, hasTableRecipe := s.findRecipe("minecraft:crafting_table", "")

	var errs []string
	if !hasPlanksRecipe {
		errs = append(errs, "no CraftingData recipe found for minecraft:oak_planks")
	}
	if !hasTableRecipe {
		errs = append(errs, "no CraftingData recipe found for minecraft:crafting_table")
	}

	// 1. Press E -> Interact(OpenInventory = 6) -> expect ContainerOpen(win=0, type=-1).
	s.mu.Lock()
	openCur := len(s.containerOpens)
	s.mu.Unlock()
	if err := s.conn.WritePacket(&packet.Interact{
		ActionType:            packet.InteractActionOpenInventory,
		TargetEntityRuntimeID: s.localRID,
	}); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = fmt.Sprintf("write Interact(OpenInventory): %v", err)
		return res
	}
	var open1 *packet.ContainerOpen
	opened1 := s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur; i < len(s.containerOpens); i++ {
			co := s.containerOpens[i]
			if co.WindowID == 0 && int8(co.ContainerType) == -1 {
				open1 = co
				return true
			}
		}
		return false
	})
	if !opened1 {
		errs = append(errs, "Interact(6) did not produce ContainerOpen(win=0, type=-1)")
	}

	prevStackNetID := int32(0)
	checkMonotonic := func(label string, id int32) {
		if id <= 0 {
			errs = append(errs, fmt.Sprintf("%s returned non-positive StackNetworkID %d", label, id))
		} else if prevStackNetID > 0 && id <= prevStackNetID {
			errs = append(errs, fmt.Sprintf("%s StackNetworkID %d not monotonic (> %d)", label, id, prevStackNetID))
		} else {
			prevStackNetID = id
		}
	}

	// 2. Drag 1 oak_log to CraftingInput(28).
	takeLog := &protocol.TakeStackRequestAction{}
	takeLog.Count = 1
	takeLog.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           logSlot,
		StackNetworkID: logInst.StackNetworkID,
	}
	takeLog.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	placeGrid28 := &protocol.PlaceStackRequestAction{}
	placeGrid28.Count = 1
	placeGrid28.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	placeGrid28.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput},
		Slot:      28,
	}

	respDrag, okDrag, err := s.sendStackRequestAndWait([]protocol.StackRequestAction{takeLog, placeGrid28}, 2*time.Second)
	var grid28NetID int32
	if err != nil || !okDrag || respDrag.Status != protocol.ItemStackResponseStatusOK {
		errs = append(errs, fmt.Sprintf("drag oak_log to CraftingInput(28) failed (err=%v ok=%v status=%d)", err, okDrag, respDrag.Status))
	} else if si, ok := findResponseSlot(respDrag, protocol.ContainerCraftingInput, 28); ok {
		grid28NetID = si.StackNetworkID
		checkMonotonic("drag_grid28", grid28NetID)
	}

	// 3. Craft oak_planks (CraftRecipe + CraftResultsDeprecated + Consume + Place -> Hotbar[1]).
	var planksSlot byte = 1
	if logSlot == 1 {
		planksSlot = 2
	}
	var planksNetID int32
	if hasPlanksRecipe && okDrag && respDrag.Status == protocol.ItemStackResponseStatusOK {
		consume28 := &protocol.ConsumeStackRequestAction{}
		consume28.Count = 1
		consume28.Source = protocol.StackRequestSlotInfo{
			Container:      protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput},
			Slot:           28,
			StackNetworkID: grid28NetID,
		}
		placePlanks := &protocol.PlaceStackRequestAction{}
		placePlanks.Count = 4
		placePlanks.Source = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
			Slot:      50,
		}
		placePlanks.Destination = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
			Slot:      planksSlot,
		}
		craftPlanksActs := []protocol.StackRequestAction{
			&protocol.CraftRecipeStackRequestAction{
				RecipeNetworkID: planksRecipe.RecipeNetworkID,
				NumberOfCrafts:  1,
			},
			&protocol.CraftResultsDeprecatedStackRequestAction{
				ResultItems: []protocol.StackRequestItem{{
					Identifier:     "minecraft:oak_planks",
					BlockRuntimeID: planksRecipe.OutputBlockRID,
					Count:          4,
				}},
				TimesCrafted: 1,
			},
			consume28,
			placePlanks,
		}
		respPlanks, okPlanks, cerr := s.sendStackRequestAndWait(craftPlanksActs, 2*time.Second)
		if cerr != nil || !okPlanks || respPlanks.Status != protocol.ItemStackResponseStatusOK {
			errs = append(errs, fmt.Sprintf("craft oak_planks failed (err=%v ok=%v status=%d)", cerr, okPlanks, respPlanks.Status))
		} else if si, ok := findResponseSlot(respPlanks, protocol.ContainerHotBar, planksSlot); ok {
			planksNetID = si.StackNetworkID
			checkMonotonic("craft_oak_planks", planksNetID)
			if si.Count != 4 {
				errs = append(errs, fmt.Sprintf("craft oak_planks count=%d want 4", si.Count))
			}
		} else {
			errs = append(errs, "craft oak_planks response missing hotbar destination slot")
		}
	}

	// 4. Craft crafting_table in 2x2 grid (slots 28, 29, 30, 31) -> Hotbar[2].
	var tableSlot byte = 2
	if tableSlot == logSlot || tableSlot == planksSlot {
		tableSlot = 3
	}
	var tableNetID int32
	var tableInvBlockRID int32
	if hasTableRecipe && planksNetID > 0 {
		// Move 4 oak_planks into CraftingInput 28,29,30,31.
		takeAll := &protocol.TakeStackRequestAction{}
		takeAll.Count = 4
		takeAll.Source = protocol.StackRequestSlotInfo{
			Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
			Slot:           planksSlot,
			StackNetworkID: planksNetID,
		}
		takeAll.Destination = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
			Slot:      0,
		}
		fillGridActs := []protocol.StackRequestAction{takeAll}
		for _, gs := range []byte{28, 29, 30, 31} {
			p := &protocol.PlaceStackRequestAction{}
			p.Count = 1
			p.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			p.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput},
				Slot:      gs,
			}
			fillGridActs = append(fillGridActs, p)
		}
		respFill, okFill, ferr := s.sendStackRequestAndWait(fillGridActs, 2*time.Second)
		if ferr != nil || !okFill || respFill.Status != protocol.ItemStackResponseStatusOK {
			errs = append(errs, fmt.Sprintf("fill 2x2 grid for crafting_table failed (err=%v ok=%v status=%d)", ferr, okFill, respFill.Status))
		} else {
			s.mu.Lock()
			slotCur := len(s.invSlots)
			contentCur := len(s.invContents)
			tableItemID := s.itemIDByName["minecraft:crafting_table"]
			s.mu.Unlock()

			craftTableActs := []protocol.StackRequestAction{
				&protocol.CraftRecipeStackRequestAction{
					RecipeNetworkID: tableRecipe.RecipeNetworkID,
					NumberOfCrafts:  1,
				},
				&protocol.CraftResultsDeprecatedStackRequestAction{
					ResultItems: []protocol.StackRequestItem{{
						Identifier:     "minecraft:crafting_table",
						BlockRuntimeID: tableRecipe.OutputBlockRID,
						Count:          1,
					}},
					TimesCrafted: 1,
				},
			}
			for _, gs := range []byte{28, 29, 30, 31} {
				si, _ := findResponseSlot(respFill, protocol.ContainerCraftingInput, gs)
				c := &protocol.ConsumeStackRequestAction{}
				c.Count = 1
				c.Source = protocol.StackRequestSlotInfo{
					Container:      protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput},
					Slot:           gs,
					StackNetworkID: si.StackNetworkID,
				}
				craftTableActs = append(craftTableActs, c)
			}
			placeTable := &protocol.PlaceStackRequestAction{}
			placeTable.Count = 1
			placeTable.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
				Slot:      50,
			}
			placeTable.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:      tableSlot,
			}
			craftTableActs = append(craftTableActs, placeTable)

			respTable, okTable, terr := s.sendStackRequestAndWait(craftTableActs, 2*time.Second)
			if terr != nil || !okTable || respTable.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("craft crafting_table failed (err=%v ok=%v status=%d)", terr, okTable, respTable.Status))
			} else if si, ok := findResponseSlot(respTable, protocol.ContainerHotBar, tableSlot); ok {
				tableNetID = si.StackNetworkID
				checkMonotonic("craft_crafting_table", tableNetID)
				// Verify the crafted crafting_table end-to-end on the wire: drop it via
				// DropStackRequestAction (since Wave B S1 keeps remote mirrors synced without
				// emitting a redundant InventorySlot) and assert the server-spawned AddItemActor
				// has NetworkID == tableItemID AND BlockRuntimeID != 0!
				s.mu.Lock()
				dropCur := len(s.addItemActors)
				s.mu.Unlock()
				dropTable := &protocol.DropStackRequestAction{
					Count: 1,
					Source: protocol.StackRequestSlotInfo{
						Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
						Slot:           tableSlot,
						StackNetworkID: tableNetID,
					},
					Randomly: false,
				}
				respDrop, okDrop, derr := s.sendStackRequestAndWait([]protocol.StackRequestAction{dropTable}, 2*time.Second)
				if derr != nil || !okDrop || respDrop.Status != protocol.ItemStackResponseStatusOK {
					errs = append(errs, fmt.Sprintf("drop crafted crafting_table failed (err=%v ok=%v status=%d)", derr, okDrop, respDrop.Status))
				} else {
					s.pumpStandingTicks(2)
					s.waitFor(1500*time.Millisecond, func() bool {
						for i := dropCur; i < len(s.addItemActors); i++ {
							a := s.addItemActors[i]
							if a.Item.Stack.NetworkID == tableItemID {
								tableInvBlockRID = a.Item.Stack.BlockRuntimeID
								return true
							}
						}
						// Also accept InventorySlot/InventoryContent if server sent one.
						for i := slotCur; i < len(s.invSlots); i++ {
							sl := s.invSlots[i]
							if sl.WindowID == 0 && sl.NewItem.Stack.NetworkID == tableItemID && sl.NewItem.Stack.BlockRuntimeID != 0 {
								tableInvBlockRID = sl.NewItem.Stack.BlockRuntimeID
								return true
							}
						}
						for i := contentCur; i < len(s.invContents); i++ {
							ic := s.invContents[i]
							if ic.WindowID == 0 {
								for _, it := range ic.Content {
									if it.Stack.NetworkID == tableItemID && it.Stack.BlockRuntimeID != 0 {
										tableInvBlockRID = it.Stack.BlockRuntimeID
										return true
									}
								}
							}
						}
						return false
					})
				}
				if tableInvBlockRID == 0 {
					errs = append(errs, "crafted crafting_table AddItemActor/inventory has BlockRuntimeID == 0 (or was not spawned on drop)")
				}
			} else {
				errs = append(errs, "craft crafting_table response missing hotbar destination slot")
			}
		}
	}

	// 5. Close inventory -> assert server echoes ContainerClose(0, -1, false) -> reopen with Interact(6).
	s.mu.Lock()
	closeCur := len(s.containerCloses)
	s.mu.Unlock()
	if err := s.conn.WritePacket(&packet.ContainerClose{
		WindowID:      0,
		ContainerType: 0xFF,
		ServerSide:    false,
	}); err != nil {
		errs = append(errs, fmt.Sprintf("write ContainerClose(0): %v", err))
	}
	closeEchoed := s.waitFor(1500*time.Millisecond, func() bool {
		for i := closeCur; i < len(s.containerCloses); i++ {
			cc := s.containerCloses[i]
			if cc.WindowID == 0 && int8(cc.ContainerType) == -1 && !cc.ServerSide {
				return true
			}
		}
		return false
	})
	if !closeEchoed {
		errs = append(errs, "server did not echo ContainerClose(0, -1, false)")
	}

	s.mu.Lock()
	openCur2 := len(s.containerOpens)
	s.mu.Unlock()
	if err := s.conn.WritePacket(&packet.Interact{
		ActionType:            packet.InteractActionOpenInventory,
		TargetEntityRuntimeID: s.localRID,
	}); err != nil {
		errs = append(errs, fmt.Sprintf("write reopen Interact(6): %v", err))
	}
	reopened := s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur2; i < len(s.containerOpens); i++ {
			co := s.containerOpens[i]
			if co.WindowID == 0 && int8(co.ContainerType) == -1 {
				return true
			}
		}
		return false
	})
	if !reopened {
		errs = append(errs, "reopen Interact(6) did not receive ContainerOpen(0, -1)")
	}

	// 6. Legitimate CraftRecipeAuto (recipe book) with matching Consume.
	autoCraftOK := false
	var autoPlanksNetID int32
	if hasPlanksRecipe {
		var autoDest byte = 4
		s.mu.Lock()
		remLogNetID := s.mainInv[logSlot].StackNetworkID
		s.mu.Unlock()
		consumeAuto := &protocol.ConsumeStackRequestAction{}
		consumeAuto.Count = 1
		consumeAuto.Source = protocol.StackRequestSlotInfo{
			Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
			Slot:           logSlot,
			StackNetworkID: remLogNetID,
		}
		placeAuto := &protocol.PlaceStackRequestAction{}
		placeAuto.Count = 4
		placeAuto.Source = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
			Slot:      50,
		}
		placeAuto.Destination = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
			Slot:      autoDest,
		}
		autoActs := []protocol.StackRequestAction{
			&protocol.AutoCraftRecipeStackRequestAction{
				RecipeNetworkID: planksRecipe.RecipeNetworkID,
				NumberOfCrafts:  1,
				Ingredients: []protocol.ItemDescriptorCount{{
					Descriptor: &protocol.DefaultItemDescriptor{Name: "minecraft:oak_log", MetadataValue: 0},
					Count:      1,
				}},
			},
			&protocol.CraftResultsDeprecatedStackRequestAction{
				ResultItems: []protocol.StackRequestItem{{
					Identifier:     "minecraft:oak_planks",
					BlockRuntimeID: planksRecipe.OutputBlockRID,
					Count:          4,
				}},
				TimesCrafted: 1,
			},
			consumeAuto,
			placeAuto,
		}
		respAuto, okAuto, aerr := s.sendStackRequestAndWait(autoActs, 2*time.Second)
		if aerr != nil || !okAuto || respAuto.Status != protocol.ItemStackResponseStatusOK {
			errs = append(errs, fmt.Sprintf("legitimate CraftRecipeAuto failed (err=%v ok=%v status=%d)", aerr, okAuto, respAuto.Status))
		} else {
			autoCraftOK = true
			if si, ok := findResponseSlot(respAuto, protocol.ContainerHotBar, autoDest); ok {
				autoPlanksNetID = si.StackNetworkID
				checkMonotonic("auto_craft_planks", autoPlanksNetID)
			}
		}
	}

	// 7. Forged/Cheating CraftRecipeAuto WITHOUT Consume -> MUST return ItemStackResponse(Error)!
	forgedRejected := false
	forgedStatus := uint8(0)
	if hasPlanksRecipe {
		placeCheat := &protocol.PlaceStackRequestAction{}
		placeCheat.Count = 4
		placeCheat.Source = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
			Slot:      50,
		}
		placeCheat.Destination = protocol.StackRequestSlotInfo{
			Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
			Slot:      5,
		}
		forgedActs := []protocol.StackRequestAction{
			&protocol.AutoCraftRecipeStackRequestAction{
				RecipeNetworkID: planksRecipe.RecipeNetworkID,
				NumberOfCrafts:  1,
				Ingredients: []protocol.ItemDescriptorCount{{
					Descriptor: &protocol.DefaultItemDescriptor{Name: "minecraft:oak_log", MetadataValue: 0},
					Count:      1,
				}},
			},
			placeCheat,
		}
		respCheat, okCheat, cerr := s.sendStackRequestAndWait(forgedActs, 2*time.Second)
		if cerr != nil || !okCheat {
			errs = append(errs, fmt.Sprintf("forged CraftRecipeAuto got no response (err=%v ok=%v)", cerr, okCheat))
		} else {
			forgedStatus = respCheat.Status
			if respCheat.Status != protocol.ItemStackResponseStatusOK {
				forgedRejected = true
			} else {
				errs = append(errs, "SECURITY BUG: forged CraftRecipeAuto without Consume returned Status=OK instead of Error!")
			}
		}
	}

	// 8. 3x3 CraftRecipeAuto (chest/furnace) MUST be rejected when only 2x2 inventory is open!
	grid3x3Rejected := false
	grid3x3Status := uint8(0)
	stationRecipe, hasStationRecipe := s.findRecipe("minecraft:chest", "")
	if !hasStationRecipe {
		stationRecipe, hasStationRecipe = s.findRecipe("minecraft:furnace", "")
	}
	if hasStationRecipe {
		// Give 8 oak_planks (or cobblestone for furnace) so rejection is genuinely due to 2x2 vs 3x3 station check.
		matItem := "minecraft:oak_planks"
		if stationRecipe.OutputName == "minecraft:furnace" {
			matItem = "minecraft:cobblestone"
		}
		_, _ = s.rconCmd(fmt.Sprintf("give %s %s 8", s.serverUsername, matItem))
		var matSlot byte
		var matInst protocol.ItemInstance
		hasMat := s.waitFor(1800*time.Millisecond, func() bool {
			id := s.itemIDByName[matItem]
			for i := 0; i < 9; i++ {
				if s.mainInv[i].Stack.NetworkID == id && s.mainInv[i].Stack.Count >= 8 {
					matSlot = byte(i)
					matInst = s.mainInv[i]
					return true
				}
			}
			return false
		})
		if hasMat {
			consume3x3 := &protocol.ConsumeStackRequestAction{}
			consume3x3.Count = 8
			consume3x3.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           matSlot,
				StackNetworkID: matInst.StackNetworkID,
			}
			place3x3 := &protocol.PlaceStackRequestAction{}
			place3x3.Count = 1
			place3x3.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
				Slot:      50,
			}
			place3x3.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:      6,
			}
			acts3x3 := []protocol.StackRequestAction{
				&protocol.AutoCraftRecipeStackRequestAction{
					RecipeNetworkID: stationRecipe.RecipeNetworkID,
					NumberOfCrafts:  1,
					Ingredients: []protocol.ItemDescriptorCount{{
						Descriptor: &protocol.DefaultItemDescriptor{Name: matItem, MetadataValue: 0},
						Count:      8,
					}},
				},
				consume3x3,
				place3x3,
			}
			resp3x3, ok3x3, err3x3 := s.sendStackRequestAndWait(acts3x3, 2*time.Second)
			if err3x3 != nil || !ok3x3 {
				errs = append(errs, fmt.Sprintf("3x3 CraftRecipeAuto in 2x2 inventory got no response (err=%v ok=%v)", err3x3, ok3x3))
			} else {
				grid3x3Status = resp3x3.Status
				if resp3x3.Status != protocol.ItemStackResponseStatusOK {
					grid3x3Rejected = true
				} else {
					errs = append(errs, fmt.Sprintf("SECURITY BUG: 3x3 recipe %s succeeded via CraftRecipeAuto inside 2x2 inventory!", stationRecipe.OutputName))
				}
			}
		}
	}

	// Cleanly close inventory before hotbar Q drop & T5.
	s.closeContainer(0, 0xFF)

	// 9. Hotbar Q drop via InventoryTransactionTypeNormal (SourceType=2 World + SourceType=0 Container).
	qDropSpawned := false
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:cobblestone 2", s.serverUsername))
	var qSlot byte
	var qInst protocol.ItemInstance
	haveQItem := s.waitFor(2000*time.Millisecond, func() bool {
		cid := s.itemIDByName["minecraft:cobblestone"]
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == cid && s.mainInv[i].Stack.Count >= 2 {
				qSlot = byte(i)
				qInst = s.mainInv[i]
				return true
			}
		}
		return false
	})
	if !haveQItem {
		errs = append(errs, "failed to receive cobblestone for hotbar Q drop test")
	} else {
		dropOne := qInst
		dropOne.Stack.Count = 1
		remOne := qInst
		remOne.Stack.Count = qInst.Stack.Count - 1

		s.mu.Lock()
		itemActorCur := len(s.addItemActors)
		cobbleNetID := s.itemIDByName["minecraft:cobblestone"]
		s.mu.Unlock()

		qDropErr := s.conn.WritePacket(&packet.InventoryTransaction{
			TransactionData: &protocol.NormalTransactionData{},
			Actions: []protocol.InventoryAction{
				{
					SourceType:    protocol.InventoryActionSourceWorld,
					SourceFlags:   protocol.Option(uint32(0)),
					InventorySlot: 0,
					OldItem:       protocol.ItemInstance{},
					NewItem:       dropOne,
				},
				{
					SourceType:    protocol.InventoryActionSourceContainer,
					WindowID:      protocol.Option(int8(protocol.WindowIDInventory)),
					InventorySlot: uint32(qSlot),
					OldItem:       qInst,
					NewItem:       remOne,
				},
			},
		})
		if qDropErr != nil {
			errs = append(errs, fmt.Sprintf("write hotbar Q drop InventoryTransaction: %v", qDropErr))
		} else {
			s.pumpStandingTicks(3)
			qDropSpawned = s.waitFor(1500*time.Millisecond, func() bool {
				for i := itemActorCur; i < len(s.addItemActors); i++ {
					if s.addItemActors[i].Item.Stack.NetworkID == cobbleNetID {
						return true
					}
				}
				return false
			})
			if !qDropSpawned {
				errs = append(errs, "hotbar Q drop (InventoryTransaction Normal SourceType=2 World) did not spawn AddItemActor")
			}
		}
	}

	res.Details = map[string]any{
		"open1_received":           open1 != nil,
		"planks_stack_net_id":      planksNetID,
		"table_stack_net_id":       tableNetID,
		"table_inv_block_rid":      tableInvBlockRID,
		"close_echoed":             closeEchoed,
		"reopen_received":          reopened,
		"auto_craft_ok":            autoCraftOK,
		"auto_craft_stack_net_id":  autoPlanksNetID,
		"forged_auto_rejected":     forgedRejected,
		"forged_auto_status":       forgedStatus,
		"grid_3x3_rejected_in_2x2": grid3x3Rejected,
		"grid_3x3_status":          grid3x3Status,
		"hotbar_q_drop_spawned":    qDropSpawned,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T5: Block Containers (Crafting Table, Chest, Furnace)
// =============================================================================

func (s *gameplaySession) rightClickBlock(bpos protocol.BlockPos, face int32, hotbarSlot int32) error {
	return s.conn.WritePacket(&packet.InventoryTransaction{
		TransactionData: &protocol.UseItemTransactionData{
			ActionType:       protocol.UseItemActionClickBlock,
			TriggerType:      protocol.TriggerTypePlayerInput,
			BlockPosition:    bpos,
			BlockFace:        face,
			HotBarSlot:       hotbarSlot,
			Position:         s.currentPos(),
			ClickedPosition:  mgl32.Vec3{0.5, 1.0, 0.5},
			ClientPrediction: protocol.ClientPredictionSuccess,
		},
	})
}

func (s *gameplaySession) closeContainer(winID, ctype byte) {
	s.mu.Lock()
	cur := len(s.containerCloses)
	s.mu.Unlock()
	_ = s.conn.WritePacket(&packet.ContainerClose{
		WindowID:      winID,
		ContainerType: ctype,
		ServerSide:    false,
	})
	s.waitFor(800*time.Millisecond, func() bool {
		for i := cur; i < len(s.containerCloses); i++ {
			if s.containerCloses[i].WindowID == winID {
				return true
			}
		}
		return false
	})
	// Allow the server tick thread to commit ContainerClose before subsequent RCON/container actions.
	s.pumpStandingTicks(3)
}

func (s *gameplaySession) runT5BlockContainers() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T5_block_containers", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if err := s.teleportBotToArena(0.5, 0.5); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	s.mu.Unlock()

	var errs []string

	// ---- 5a. Crafting Table (3x3) ----
	tablePos := protocol.BlockPos{ax + 2, ay, az}
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:air", tablePos.X(), tablePos.Y(), tablePos.Z()))
	if _, _, ok := s.findHotbarItem("minecraft:crafting_table"); !ok {
		_, _ = s.rconCmd("clear " + s.serverUsername)
		time.Sleep(150 * time.Millisecond)
		_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:crafting_table 1", s.serverUsername))
		s.waitFor(2000*time.Millisecond, func() bool {
			tid := s.itemIDByName["minecraft:crafting_table"]
			for i := 0; i < 9; i++ {
				if s.mainInv[i].Stack.NetworkID == tid && s.mainInv[i].Stack.Count >= 1 {
					return true
				}
			}
			return false
		})
	}
	placedViaUseItemOn := false
	if slot, inst, ok := s.findHotbarItem("minecraft:crafting_table"); ok {
		_ = s.conn.WritePacket(&packet.MobEquipment{
			EntityRuntimeID: s.localRID,
			NewItem:         inst,
			InventorySlot:   slot,
			HotBarSlot:      slot,
			WindowID:        0,
		})
		time.Sleep(100 * time.Millisecond)
		s.mu.Lock()
		ubCur := len(s.updateBlocks)
		s.mu.Unlock()
		_ = s.rightClickBlock(protocol.BlockPos{tablePos.X(), tablePos.Y() - 1, tablePos.Z()}, 1, int32(slot))
		placedViaUseItemOn = s.waitFor(1200*time.Millisecond, func() bool {
			for i := ubCur; i < len(s.updateBlocks); i++ {
				if s.updateBlocks[i].Position == tablePos && (!s.airBlockKnown || s.updateBlocks[i].NewBlockRuntimeID != s.airBlockRID) {
					return true
				}
			}
			return false
		})
	}
	if !placedViaUseItemOn {
		errs = append(errs, "placing crafting_table via Bedrock UseItemOn failed (no UpdateBlock at tablePos)")
		_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:crafting_table", tablePos.X(), tablePos.Y(), tablePos.Z()))
		time.Sleep(150 * time.Millisecond)
	}

	// Ensure bot has >= 2 oak_planks in hotbar and select empty slot 8 for right-click.
	if _, _, ok := s.findHotbarItem("minecraft:oak_planks"); !ok {
		_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:oak_planks 4", s.serverUsername))
		s.waitFor(2000*time.Millisecond, func() bool {
			planksID := s.itemIDByName["minecraft:oak_planks"]
			for i := 0; i < 9; i++ {
				if s.mainInv[i].Stack.NetworkID == planksID && s.mainInv[i].Stack.Count >= 2 {
					return true
				}
			}
			return false
		})
	}
	_ = s.conn.WritePacket(&packet.MobEquipment{
		EntityRuntimeID: s.localRID,
		InventorySlot:   8,
		HotBarSlot:      8,
		WindowID:        0,
	})
	time.Sleep(100 * time.Millisecond)

	s.mu.Lock()
	openCur := len(s.containerOpens)
	closeCur := len(s.containerCloses)
	s.mu.Unlock()
	_ = s.rightClickBlock(tablePos, 1, 8)

	var tableOpen *packet.ContainerOpen
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur; i < len(s.containerOpens); i++ {
			if s.containerOpens[i].WindowID > 0 {
				tableOpen = s.containerOpens[i]
				return true
			}
		}
		return false
	})

	tablePrematureClose := false
	sticksCrafted := false
	if tableOpen == nil {
		errs = append(errs, "right-clicking crafting_table did not produce ContainerOpen(WindowID > 0)")
	} else {
		if tableOpen.ContainerType != protocol.ContainerTypeWorkbench {
			errs = append(errs, fmt.Sprintf("crafting_table ContainerType=%d want %d (Workbench)", tableOpen.ContainerType, protocol.ContainerTypeWorkbench))
		}
		if tableOpen.ContainerPosition != tablePos {
			errs = append(errs, fmt.Sprintf("crafting_table ContainerPosition=%v want exact %v", tableOpen.ContainerPosition, tablePos))
		}
		s.pumpStandingTicks(8)
		s.mu.Lock()
		for i := closeCur; i < len(s.containerCloses); i++ {
			if s.containerCloses[i].WindowID == tableOpen.WindowID {
				tablePrematureClose = true
			}
		}
		s.mu.Unlock()
		if tablePrematureClose {
			errs = append(errs, "crafting_table received immediate premature ContainerClose")
		}

		// Craft sticks in 3x3 grid (slots 32 and 35).
		stickRecipe, hasStick := s.findRecipe("minecraft:stick", "planks")
		if !hasStick {
			stickRecipe, hasStick = s.findRecipe("minecraft:stick", "")
		}
		pSlot, pInst, hasPlanks := s.findHotbarItem("minecraft:oak_planks")
		if hasStick && hasPlanks && !tablePrematureClose {
			take2 := &protocol.TakeStackRequestAction{}
			take2.Count = 2
			take2.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           pSlot,
				StackNetworkID: pInst.StackNetworkID,
			}
			take2.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			place32 := &protocol.PlaceStackRequestAction{}
			place32.Count = 1
			place32.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			place32.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput}, Slot: 32}
			place35 := &protocol.PlaceStackRequestAction{}
			place35.Count = 1
			place35.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			place35.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput}, Slot: 35}

			respGrid, okGrid, gerr := s.sendStackRequestAndWait([]protocol.StackRequestAction{take2, place32, place35}, 2*time.Second)
			if gerr != nil || !okGrid || respGrid.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("place planks in 3x3 grid (32,35) failed (err=%v ok=%v status=%d)", gerr, okGrid, respGrid.Status))
			} else {
				si32, _ := findResponseSlot(respGrid, protocol.ContainerCraftingInput, 32)
				si35, _ := findResponseSlot(respGrid, protocol.ContainerCraftingInput, 35)
				c32 := &protocol.ConsumeStackRequestAction{}
				c32.Count = 1
				c32.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput}, Slot: 32, StackNetworkID: si32.StackNetworkID}
				c35 := &protocol.ConsumeStackRequestAction{}
				c35.Count = 1
				c35.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCraftingInput}, Slot: 35, StackNetworkID: si35.StackNetworkID}
				pStick := &protocol.PlaceStackRequestAction{}
				pStick.Count = 4
				pStick.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput}, Slot: 50}
				pStick.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: 6}

				respStick, okStick, serr := s.sendStackRequestAndWait([]protocol.StackRequestAction{
					&protocol.CraftRecipeStackRequestAction{RecipeNetworkID: stickRecipe.RecipeNetworkID, NumberOfCrafts: 1},
					&protocol.CraftResultsDeprecatedStackRequestAction{
						ResultItems:  []protocol.StackRequestItem{{Identifier: "minecraft:stick", Count: 4}},
						TimesCrafted: 1,
					},
					c32, c35, pStick,
				}, 2*time.Second)
				if serr != nil || !okStick || respStick.Status != protocol.ItemStackResponseStatusOK {
					errs = append(errs, fmt.Sprintf("3x3 craft sticks failed (err=%v ok=%v status=%d)", serr, okStick, respStick.Status))
				} else {
					sticksCrafted = true
				}
			}
		} else if !hasStick {
			errs = append(errs, "no CraftingData recipe found for minecraft:stick")
		}
		s.closeContainer(tableOpen.WindowID, tableOpen.ContainerType)
	}

	// ---- 5b. Chest ----
	chestPos := protocol.BlockPos{ax - 2, ay, az}
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:chest", chestPos.X(), chestPos.Y(), chestPos.Z()))
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:cobblestone 4", s.serverUsername))
	s.waitFor(2000*time.Millisecond, func() bool {
		cobbleID := s.itemIDByName["minecraft:cobblestone"]
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == cobbleID && s.mainInv[i].Stack.Count >= 2 {
				return true
			}
		}
		return false
	})

	s.mu.Lock()
	openCur = len(s.containerOpens)
	closeCur = len(s.containerCloses)
	s.mu.Unlock()
	_ = s.rightClickBlock(chestPos, 1, 8)

	var chestOpen *packet.ContainerOpen
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur; i < len(s.containerOpens); i++ {
			if s.containerOpens[i].WindowID > 0 {
				chestOpen = s.containerOpens[i]
				return true
			}
		}
		return false
	})

	chestPrematureClose := false
	chestDepositOK := false
	chestWithdrawOK := false
	if chestOpen == nil {
		errs = append(errs, "right-clicking chest did not produce ContainerOpen(WindowID > 0)")
	} else {
		if chestOpen.ContainerType != protocol.ContainerTypeContainer {
			errs = append(errs, fmt.Sprintf("chest ContainerType=%d want %d (Container)", chestOpen.ContainerType, protocol.ContainerTypeContainer))
		}
		if chestOpen.ContainerPosition != chestPos {
			errs = append(errs, fmt.Sprintf("chest ContainerPosition=%v want exact %v", chestOpen.ContainerPosition, chestPos))
		}
		s.pumpStandingTicks(6)
		s.mu.Lock()
		for i := closeCur; i < len(s.containerCloses); i++ {
			if s.containerCloses[i].WindowID == chestOpen.WindowID {
				chestPrematureClose = true
			}
		}
		s.mu.Unlock()
		if chestPrematureClose {
			errs = append(errs, "chest received immediate premature ContainerClose")
		}

		cSlot, cInst, hasCobble := s.findHotbarItem("minecraft:cobblestone")
		if hasCobble && !chestPrematureClose {
			tk := &protocol.TakeStackRequestAction{}
			tk.Count = 2
			tk.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: cSlot, StackNetworkID: cInst.StackNetworkID}
			tk.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			pl := &protocol.PlaceStackRequestAction{}
			pl.Count = 2
			pl.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			pl.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerLevelEntity}, Slot: 0}
			respDep, okDep, derr := s.sendStackRequestAndWait([]protocol.StackRequestAction{tk, pl}, 2*time.Second)
			if derr != nil || !okDep || respDep.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("chest deposit failed (err=%v ok=%v status=%d)", derr, okDep, respDep.Status))
			} else {
				chestDepositOK = true
				chestSi, _ := findResponseSlot(respDep, protocol.ContainerLevelEntity, 0)
				hbSi, _ := findResponseSlot(respDep, protocol.ContainerHotBar, cSlot)
				wtk := &protocol.TakeStackRequestAction{}
				wtk.Count = 2
				wtk.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerLevelEntity}, Slot: 0, StackNetworkID: chestSi.StackNetworkID}
				wtk.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
				wpl := &protocol.PlaceStackRequestAction{}
				wpl.Count = 2
				wpl.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
				wpl.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: cSlot, StackNetworkID: hbSi.StackNetworkID}
				respWith, okWith, werr := s.sendStackRequestAndWait([]protocol.StackRequestAction{wtk, wpl}, 2*time.Second)
				if werr != nil || !okWith || respWith.Status != protocol.ItemStackResponseStatusOK {
					errs = append(errs, fmt.Sprintf("chest withdraw failed (err=%v ok=%v status=%d)", werr, okWith, respWith.Status))
				} else {
					chestWithdrawOK = true
				}
			}
		} else if !hasCobble {
			errs = append(errs, "missing cobblestone in hotbar for chest deposit test")
		}
		s.closeContainer(chestOpen.WindowID, chestOpen.ContainerType)
	}

	// ---- 5c. Furnace ----
	furnacePos := protocol.BlockPos{ax, ay, az - 2}
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:furnace", furnacePos.X(), furnacePos.Y(), furnacePos.Z()))
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:raw_iron 2", s.serverUsername))
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:coal 2", s.serverUsername))

	var ironSlot, coalSlot byte
	var ironInst, coalInst protocol.ItemInstance
	hasFurnaceItems := s.waitFor(2000*time.Millisecond, func() bool {
		ironID := s.itemIDByName["minecraft:raw_iron"]
		coalID := s.itemIDByName["minecraft:coal"]
		gotIron, gotCoal := false, false
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == ironID && s.mainInv[i].Stack.Count > 0 {
				ironSlot = byte(i)
				ironInst = s.mainInv[i]
				gotIron = true
			}
			if s.mainInv[i].Stack.NetworkID == coalID && s.mainInv[i].Stack.Count > 0 {
				coalSlot = byte(i)
				coalInst = s.mainInv[i]
				gotCoal = true
			}
		}
		return gotIron && gotCoal
	})

	s.mu.Lock()
	openCur = len(s.containerOpens)
	closeCur = len(s.containerCloses)
	setDataCur := len(s.containerSetData)
	s.mu.Unlock()
	_ = s.rightClickBlock(furnacePos, 1, 8)

	var furnaceOpen *packet.ContainerOpen
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur; i < len(s.containerOpens); i++ {
			if s.containerOpens[i].WindowID > 0 {
				furnaceOpen = s.containerOpens[i]
				return true
			}
		}
		return false
	})

	furnacePrematureClose := false
	furnaceInserted := false
	furnaceProgressTicks := 0
	var furnaceDataKeys []int32
	if furnaceOpen == nil {
		errs = append(errs, "right-clicking furnace did not produce ContainerOpen(WindowID > 0)")
	} else {
		if furnaceOpen.ContainerType != protocol.ContainerTypeFurnace {
			errs = append(errs, fmt.Sprintf("furnace ContainerType=%d want %d (Furnace)", furnaceOpen.ContainerType, protocol.ContainerTypeFurnace))
		}
		if furnaceOpen.ContainerPosition != furnacePos {
			errs = append(errs, fmt.Sprintf("furnace ContainerPosition=%v want exact %v", furnaceOpen.ContainerPosition, furnacePos))
		}
		s.pumpStandingTicks(6)
		s.mu.Lock()
		for i := closeCur; i < len(s.containerCloses); i++ {
			if s.containerCloses[i].WindowID == furnaceOpen.WindowID {
				furnacePrematureClose = true
			}
		}
		s.mu.Unlock()
		if furnacePrematureClose {
			errs = append(errs, "furnace received immediate premature ContainerClose")
		}

		if hasFurnaceItems && !furnacePrematureClose {
			tkIron := &protocol.TakeStackRequestAction{}
			tkIron.Count = 1
			tkIron.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: ironSlot, StackNetworkID: ironInst.StackNetworkID}
			tkIron.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			plIron := &protocol.PlaceStackRequestAction{}
			plIron.Count = 1
			plIron.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			plIron.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerFurnaceIngredient}, Slot: 0}

			tkCoal := &protocol.TakeStackRequestAction{}
			tkCoal.Count = 1
			tkCoal.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: coalSlot, StackNetworkID: coalInst.StackNetworkID}
			tkCoal.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			plCoal := &protocol.PlaceStackRequestAction{}
			plCoal.Count = 1
			plCoal.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			plCoal.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerFurnaceFuel}, Slot: 1}

			r1, ok1, e1 := s.sendStackRequestAndWait([]protocol.StackRequestAction{tkIron, plIron}, 2*time.Second)
			r2, ok2, e2 := s.sendStackRequestAndWait([]protocol.StackRequestAction{tkCoal, plCoal}, 2*time.Second)
			if e1 != nil || !ok1 || r1.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("insert raw_iron into furnace failed (err=%v ok=%v status=%d)", e1, ok1, r1.Status))
			} else if e2 != nil || !ok2 || r2.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("insert coal into furnace failed (err=%v ok=%v status=%d)", e2, ok2, r2.Status))
			} else {
				furnaceInserted = true
				// Pump ticks and wait for ContainerSetData verifying Bedrock furnace property IDs:
				// 0 = cookTime (ContainerDataFurnaceTickCount), 1 = litTime (ContainerDataFurnaceLitTime),
				// 2 = litDur (ContainerDataFurnaceLitDuration).
				deadline := time.Now().Add(3000 * time.Millisecond)
				var maxCookTime, maxLitTime, maxLitDur int32
				for time.Now().Before(deadline) {
					s.pumpStandingTicks(2)
					s.mu.Lock()
					for i := setDataCur; i < len(s.containerSetData); i++ {
						d := s.containerSetData[i]
						if d.WindowID != furnaceOpen.WindowID {
							continue
						}
						switch d.Key {
						case packet.ContainerDataFurnaceTickCount:
							if d.Value > maxCookTime {
								maxCookTime = d.Value
							}
						case packet.ContainerDataFurnaceLitTime:
							if d.Value > maxLitTime {
								maxLitTime = d.Value
							}
						case packet.ContainerDataFurnaceLitDuration:
							if d.Value > maxLitDur {
								maxLitDur = d.Value
							}
						}
					}
					s.mu.Unlock()
					if maxCookTime > 0 && maxLitTime > 0 {
						break
					}
				}
				s.mu.Lock()
				for i := setDataCur; i < len(s.containerSetData); i++ {
					d := s.containerSetData[i]
					if d.WindowID == furnaceOpen.WindowID {
						furnaceDataKeys = append(furnaceDataKeys, d.Key)
						if d.Value > 0 && (d.Key == packet.ContainerDataFurnaceTickCount || d.Key == packet.ContainerDataFurnaceLitTime) {
							furnaceProgressTicks++
						}
					}
				}
				s.mu.Unlock()
				if maxLitTime <= 0 {
					errs = append(errs, fmt.Sprintf("furnace ContainerSetData key=1 (litTime) not > 0 (got %d)", maxLitTime))
				}
				if maxCookTime <= 0 {
					errs = append(errs, fmt.Sprintf("furnace ContainerSetData key=0 (cookTime) not > 0 (got %d)", maxCookTime))
				}
				res.Details["furnace_max_cook_time_key0"] = maxCookTime
				res.Details["furnace_max_lit_time_key1"] = maxLitTime
				res.Details["furnace_max_lit_dur_key2"] = maxLitDur
			}
		} else if !hasFurnaceItems {
			errs = append(errs, "missing raw_iron/coal in hotbar for furnace test")
		}
		s.closeContainer(furnaceOpen.WindowID, furnaceOpen.ContainerType)
	}

	// ---- 5d. Double Chest (BlockActorData pairx/pairz) ----
	dChestL := protocol.BlockPos{ax - 3, ay, az + 2}
	dChestR := protocol.BlockPos{ax - 2, ay, az + 2}
	s.mu.Lock()
	beCur := len(s.blockActorData)
	s.mu.Unlock()
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:chest[facing=north,type=left]", dChestL.X(), dChestL.Y(), dChestL.Z()))
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:chest[facing=north,type=right]", dChestR.X(), dChestR.Y(), dChestR.Z()))
	var doubleChestBE *packet.BlockActorData
	doubleChestPaired := s.waitFor(1500*time.Millisecond, func() bool {
		for i := beCur; i < len(s.blockActorData); i++ {
			b := s.blockActorData[i]
			if b.Position == dChestL || b.Position == dChestR {
				_, hasPX := b.NBTData["pairx"]
				_, hasPZ := b.NBTData["pairz"]
				if hasPX && hasPZ {
					doubleChestBE = b
					return true
				}
			}
		}
		return false
	})
	if !doubleChestPaired {
		errs = append(errs, "double chest did not emit BlockActorData with pairx/pairz")
	}

	// ---- 5e. Barrel open + deposit/withdraw via ContainerBarrel (58) ----
	barrelPos := protocol.BlockPos{ax + 2, ay, az + 2}
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:barrel", barrelPos.X(), barrelPos.Y(), barrelPos.Z()))
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:cobblestone 4", s.serverUsername))
	s.waitFor(2000*time.Millisecond, func() bool {
		cobbleID := s.itemIDByName["minecraft:cobblestone"]
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == cobbleID && s.mainInv[i].Stack.Count >= 2 {
				return true
			}
		}
		return false
	})
	s.mu.Lock()
	openCur = len(s.containerOpens)
	closeCur = len(s.containerCloses)
	s.mu.Unlock()
	_ = s.rightClickBlock(barrelPos, 1, 8)
	var barrelOpen *packet.ContainerOpen
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := openCur; i < len(s.containerOpens); i++ {
			if s.containerOpens[i].WindowID > 0 {
				barrelOpen = s.containerOpens[i]
				return true
			}
		}
		return false
	})
	barrelPrematureClose := false
	barrelTransferOK := false
	if barrelOpen == nil {
		errs = append(errs, "right-clicking barrel did not produce ContainerOpen(WindowID > 0)")
	} else {
		if barrelOpen.ContainerType != protocol.ContainerTypeContainer {
			errs = append(errs, fmt.Sprintf("barrel ContainerType=%d want %d", barrelOpen.ContainerType, protocol.ContainerTypeContainer))
		}
		if barrelOpen.ContainerPosition != barrelPos {
			errs = append(errs, fmt.Sprintf("barrel ContainerPosition=%v want exact %v", barrelOpen.ContainerPosition, barrelPos))
		}
		s.pumpStandingTicks(4)
		s.mu.Lock()
		for i := closeCur; i < len(s.containerCloses); i++ {
			if s.containerCloses[i].WindowID == barrelOpen.WindowID {
				barrelPrematureClose = true
			}
		}
		s.mu.Unlock()
		if barrelPrematureClose {
			errs = append(errs, "barrel received immediate premature ContainerClose")
		}
		bSlot, bInst, hasCobble := s.findHotbarItem("minecraft:cobblestone")
		if hasCobble && !barrelPrematureClose {
			tk := &protocol.TakeStackRequestAction{}
			tk.Count = 2
			tk.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: bSlot, StackNetworkID: bInst.StackNetworkID}
			tk.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			pl := &protocol.PlaceStackRequestAction{}
			pl.Count = 2
			pl.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
			pl.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerBarrel}, Slot: 0}
			rDep, okDep, eDep := s.sendStackRequestAndWait([]protocol.StackRequestAction{tk, pl}, 2*time.Second)
			if eDep != nil || !okDep || rDep.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("barrel deposit (ContainerBarrel=58) failed (err=%v ok=%v status=%d)", eDep, okDep, rDep.Status))
			} else {
				bsi, _ := findResponseSlot(rDep, protocol.ContainerBarrel, 0)
				bhbSi, _ := findResponseSlot(rDep, protocol.ContainerHotBar, bSlot)
				wtk := &protocol.TakeStackRequestAction{}
				wtk.Count = 2
				wtk.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerBarrel}, Slot: 0, StackNetworkID: bsi.StackNetworkID}
				wtk.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
				wpl := &protocol.PlaceStackRequestAction{}
				wpl.Count = 2
				wpl.Source = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor}, Slot: 0}
				wpl.Destination = protocol.StackRequestSlotInfo{Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar}, Slot: bSlot, StackNetworkID: bhbSi.StackNetworkID}
				rWith, okWith, eWith := s.sendStackRequestAndWait([]protocol.StackRequestAction{wtk, wpl}, 2*time.Second)
				if eWith != nil || !okWith || rWith.Status != protocol.ItemStackResponseStatusOK {
					errs = append(errs, fmt.Sprintf("barrel withdraw failed (err=%v ok=%v status=%d)", eWith, okWith, rWith.Status))
				} else {
					barrelTransferOK = true
				}
			}
		}
		s.closeContainer(barrelOpen.WindowID, barrelOpen.ContainerType)
	}

	// ---- 5f. Placed Sign BlockActorData at y=65 (assert exact Y==65, not UBlockPos -33!) ----
	signPos := protocol.BlockPos{ax, 65, az}
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d 64 %d minecraft:stone", ax, az))
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d 65 %d minecraft:air", ax, az))
	s.mu.Lock()
	signBeCur := len(s.blockActorData)
	s.mu.Unlock()
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d 65 %d minecraft:oak_sign", ax, az))
	_, _ = s.rconCmd(fmt.Sprintf(`data merge block %d 65 %d {front_text:{messages:["Hello","Bedrock","",""]}}`, ax, az))
	var signBE *packet.BlockActorData
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := signBeCur; i < len(s.blockActorData); i++ {
			b := s.blockActorData[i]
			if b.Position.X() == ax && b.Position.Z() == az {
				signBE = b
				return true
			}
		}
		return false
	})
	signPosYOK := false
	signGotY := int32(-999)
	if signBE == nil {
		errs = append(errs, fmt.Sprintf("placed sign at %v did not emit BlockActorData", signPos))
	} else {
		signGotY = signBE.Position.Y()
		if signGotY == 65 {
			signPosYOK = true
		} else {
			errs = append(errs, fmt.Sprintf("sign BlockActorData Position.Y=%d want 65 (possible UBlockPos corruption)", signGotY))
		}
	}

	res.Details["table_placed_via_use_item_on"] = placedViaUseItemOn
	res.Details["table_open"] = containerOpenSummary(tableOpen)
	res.Details["table_premature_close"] = tablePrematureClose
	res.Details["sticks_crafted_3x3"] = sticksCrafted
	res.Details["chest_open"] = containerOpenSummary(chestOpen)
	res.Details["chest_premature_close"] = chestPrematureClose
	res.Details["chest_deposit_ok"] = chestDepositOK
	res.Details["chest_withdraw_ok"] = chestWithdrawOK
	res.Details["furnace_open"] = containerOpenSummary(furnaceOpen)
	res.Details["furnace_premature_close"] = furnacePrematureClose
	res.Details["furnace_inserted"] = furnaceInserted
	res.Details["furnace_progress_packets"] = furnaceProgressTicks
	res.Details["furnace_data_keys_count"] = len(furnaceDataKeys)
	res.Details["double_chest_paired"] = doubleChestPaired
	if doubleChestBE != nil {
		res.Details["double_chest_pairx"] = doubleChestBE.NBTData["pairx"]
		res.Details["double_chest_pairz"] = doubleChestBE.NBTData["pairz"]
	}
	res.Details["barrel_open"] = containerOpenSummary(barrelOpen)
	res.Details["barrel_premature_close"] = barrelPrematureClose
	res.Details["barrel_transfer_ok"] = barrelTransferOK
	res.Details["sign_be_received"] = signBE != nil
	res.Details["sign_be_y"] = signGotY
	res.Details["sign_pos_y_ok"] = signPosYOK
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

func containerOpenSummary(co *packet.ContainerOpen) map[string]any {
	if co == nil {
		return nil
	}
	return map[string]any{
		"window_id":      co.WindowID,
		"container_type": co.ContainerType,
		"position":       []int32{co.ContainerPosition.X(), co.ContainerPosition.Y(), co.ContainerPosition.Z()},
	}
}

// =============================================================================
// T6: Combat, Mobs, Explosion & Respawn
// =============================================================================

func (s *gameplaySession) runT6CombatMobsExplosionRespawn() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T6_combat_mobs_explosion_respawn", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if err := s.teleportBotToArena(0.5, 0.5); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	addActorCur := len(s.addActors)
	moveActorCur := len(s.moveActors)
	actorEvCur := len(s.actorEvents)
	soundCur := len(s.levelSounds)
	playSoundCur := len(s.playSounds)
	s.mu.Unlock()

	var errs []string

	// 1. Summon a cow right next to Bedrock player and verify AddActor / MoveActorAbsolute Y is grounded!
	mobX := float64(ax) + 2.5
	mobY := float64(ay)
	mobZ := float64(az) + 0.5
	if _, err := s.rconCmd(fmt.Sprintf("summon minecraft:cow %.2f %.2f %.2f", mobX, mobY, mobZ)); err != nil {
		errs = append(errs, fmt.Sprintf("summon cow: %v", err))
	}

	var mob *packet.AddActor
	s.waitFor(2000*time.Millisecond, func() bool {
		for i := addActorCur; i < len(s.addActors); i++ {
			a := s.addActors[i]
			if strings.Contains(a.EntityType, "cow") {
				mob = a
				return true
			}
		}
		return false
	})

	mobGroundedAdd := false
	mobGroundedMove := true
	mobAddY := float32(-999)
	mobMaxMoveY := float32(-999)
	mobMoveCount := 0
	mobHurtEvent := false
	mobHurtSound := false

	if mob == nil {
		errs = append(errs, "AddActor for summoned minecraft:cow not received")
	} else {
		mobAddY = mob.Position.Y()
		mobGroundedAdd = math.Abs(float64(mobAddY-float32(ay))) < 0.35
		if !mobGroundedAdd {
			errs = append(errs, fmt.Sprintf("mob AddActor Y=%.3f not grounded at floor Y=%d (floating offset=%.3f)",
				mobAddY, ay, mobAddY-float32(ay)))
		}

		// Let mob tick while standing BEFORE attacking and verify pre-attack MoveActorAbsolute Y is grounded (abs(y - ay) < 0.35).
		s.pumpStandingTicks(5)
		s.mu.Lock()
		preAttackMoveEnd := len(s.moveActors)
		for i := moveActorCur; i < preAttackMoveEnd; i++ {
			m := s.moveActors[i]
			if m.EntityRuntimeID == mob.EntityRuntimeID {
				mobMoveCount++
				if m.Position.Y() > mobMaxMoveY {
					mobMaxMoveY = m.Position.Y()
				}
				if math.Abs(float64(m.Position.Y()-float32(ay))) >= 0.35 {
					mobGroundedMove = false
				}
			}
		}
		s.mu.Unlock()

		// Attack via InventoryTransaction(UseItemOnEntityActionAttack).
		_ = s.conn.WritePacket(&packet.Animate{
			ActionType:      packet.AnimateActionSwingArm,
			EntityRuntimeID: s.localRID,
		})
		if err := s.conn.WritePacket(&packet.InventoryTransaction{
			TransactionData: &protocol.UseItemOnEntityTransactionData{
				TargetEntityRuntimeID: mob.EntityRuntimeID,
				ActionType:            protocol.UseItemOnEntityActionAttack,
				HotBarSlot:            0,
				Position:              s.currentPos(),
				ClickedPosition:       mob.Position,
			},
		}); err != nil {
			errs = append(errs, fmt.Sprintf("write attack InventoryTransaction: %v", err))
		}

		s.waitFor(1500*time.Millisecond, func() bool {
			for i := actorEvCur; i < len(s.actorEvents); i++ {
				ev := s.actorEvents[i]
				if ev.EntityRuntimeID == mob.EntityRuntimeID && ev.EventType == packet.ActorEventHurt {
					mobHurtEvent = true
					return true
				}
			}
			return false
		})
		s.pumpStandingTicks(4)

		s.mu.Lock()
		for i := preAttackMoveEnd; i < len(s.moveActors); i++ {
			m := s.moveActors[i]
			if m.EntityRuntimeID == mob.EntityRuntimeID {
				mobMoveCount++
				if m.Position.Y() > mobMaxMoveY {
					mobMaxMoveY = m.Position.Y()
				}
				// Post-attack knockback hop (+0.4 vy) arcs up to ~ay+0.94; reject >= +1.15 floating.
				if m.Position.Y() > float32(ay)+1.15 || m.Position.Y() < float32(ay)-0.35 {
					mobGroundedMove = false
				}
			}
		}
		for i := soundCur; i < len(s.levelSounds); i++ {
			mobHurtSound = true
		}
		for i := playSoundCur; i < len(s.playSounds); i++ {
			mobHurtSound = true
		}
		s.mu.Unlock()

		if !mobGroundedMove {
			errs = append(errs, fmt.Sprintf("mob MoveActorAbsolute Y=%.3f floated out of grounded range around floor Y=%d", mobMaxMoveY, ay))
		}
		if !mobHurtEvent {
			errs = append(errs, "attacking mob did not produce ActorEvent(Hurt)")
		}
	}

	// 2. Kill Bedrock player via /kill and verify full Respawn state machine!
	s.mu.Lock()
	respawnCur := len(s.respawns)
	movePlayerCur := len(s.movePlayers)
	playStatusCur := len(s.playStatuses)
	metaHistCur := len(s.localMetaHistory)
	attrCur := len(s.updateAttributes)
	s.mu.Unlock()

	if _, err := s.rconCmd("kill " + s.serverUsername); err != nil {
		errs = append(errs, fmt.Sprintf("rcon kill: %v", err))
	}

	sawDeath := s.waitFor(1800*time.Millisecond, func() bool {
		for i := attrCur; i < len(s.updateAttributes); i++ {
			ua := s.updateAttributes[i]
			if ua.EntityRuntimeID == s.localRID {
				for _, a := range ua.Attributes {
					if a.Name == "minecraft:health" && a.Value <= 0.0 {
						return true
					}
				}
			}
		}
		return false
	})

	s.mu.Lock()
	respawnReadyPreClick := false
	for i := respawnCur; i < len(s.respawns); i++ {
		if s.respawns[i].State == packet.RespawnStateReadyToSpawn {
			respawnReadyPreClick = true
		}
	}
	s.mu.Unlock()

	// Client sends Respawn(state=2 ClientReadyToSpawn) to complete respawn.
	if err := s.conn.WritePacket(&packet.Respawn{
		Position:        s.currentPos(),
		State:           packet.RespawnStateClientReadyToSpawn,
		EntityRuntimeID: s.localRID,
	}); err != nil {
		errs = append(errs, fmt.Sprintf("write Respawn(state=2): %v", err))
	}

	sawRespawnReady := false
	sawTeleport := false
	sawPlayerSpawn := false
	restoredMetaOK := false
	restoredHealthOK := false

	s.waitFor(3000*time.Millisecond, func() bool {
		for i := respawnCur; i < len(s.respawns); i++ {
			if s.respawns[i].State == packet.RespawnStateReadyToSpawn {
				sawRespawnReady = true
			}
		}
		for i := movePlayerCur; i < len(s.movePlayers); i++ {
			mp := s.movePlayers[i]
			if mp.EntityRuntimeID == s.localRID && mp.Mode == packet.MoveModeTeleport {
				sawTeleport = true
			}
		}
		for i := playStatusCur; i < len(s.playStatuses); i++ {
			if s.playStatuses[i].Status == packet.PlayStatusPlayerSpawn {
				sawPlayerSpawn = true
			}
		}
		for i := metaHistCur; i < len(s.localMetaHistory); i++ {
			b, c, g := metaFlagsValid(s.localMetaHistory[i])
			if b && c && g && s.localMetaHistory[i].Air == 300 && s.localMetaHistory[i].AirMax == 300 {
				restoredMetaOK = true
			}
		}
		if s.localHealth > 0 {
			restoredHealthOK = true
		}
		return sawRespawnReady && sawTeleport && sawPlayerSpawn && restoredMetaOK && restoredHealthOK
	})

	if !sawDeath {
		errs = append(errs, "/kill did not drop player health to 0")
	}
	if !sawRespawnReady {
		errs = append(errs, "Respawn(state=1 ReadyToSpawn) not received")
	}
	if !sawTeleport {
		errs = append(errs, "MovePlayer(Mode=Teleport) not received after Respawn(state=2)")
	}
	if !sawPlayerSpawn {
		errs = append(errs, "PlayStatus(PlayerSpawn) not received after Respawn(state=2)")
	}
	if !restoredMetaOK {
		errs = append(errs, "SetActorData with BREATHING|HAS_COLLISION|HAS_GRAVITY and AIR_SUPPLY=300/300 not restored after respawn")
	}

	// 3. Weather rain -> LevelEvent 3001 (StartRaining, NOT inverted 3003 StopRaining).
	s.mu.Lock()
	weatherLeCur := len(s.levelEvents)
	s.mu.Unlock()
	_, _ = s.rconCmd("weather rain")
	sawStartRain := s.waitFor(1500*time.Millisecond, func() bool {
		for i := weatherLeCur; i < len(s.levelEvents); i++ {
			if s.levelEvents[i].EventType == packet.LevelEventStartRaining {
				return true
			}
		}
		return false
	})
	sawInvertedStopRain := false
	s.mu.Lock()
	for i := weatherLeCur; i < len(s.levelEvents); i++ {
		if s.levelEvents[i].EventType == packet.LevelEventStopRaining {
			sawInvertedStopRain = true
		}
	}
	s.mu.Unlock()
	_, _ = s.rconCmd("weather clear")
	if !sawStartRain || sawInvertedStopRain {
		errs = append(errs, fmt.Sprintf("/weather rain emitted StartRaining(3001)=%v StopRaining(3003)=%v (want 3001 only)", sawStartRain, sawInvertedStopRain))
	}

	// 4. /gamemode spectator -> SetPlayerGameType(6 Spectator, NOT Java 3!).
	s.mu.Lock()
	gtCur := len(s.gameTypes)
	s.mu.Unlock()
	_, _ = s.rconCmd("gamemode spectator " + s.serverUsername)
	var spectatorGameType int32 = -1
	sawSpectatorPkt := s.waitFor(1500*time.Millisecond, func() bool {
		for i := gtCur; i < len(s.gameTypes); i++ {
			spectatorGameType = s.gameTypes[i].GameType
			return true
		}
		return false
	})
	_, _ = s.rconCmd("gamemode survival " + s.serverUsername)
	if !sawSpectatorPkt || spectatorGameType != packet.GameTypeSpectator {
		errs = append(errs, fmt.Sprintf("/gamemode spectator emitted SetPlayerGameType(%d) (seen=%v, want %d)", spectatorGameType, sawSpectatorPkt, packet.GameTypeSpectator))
	}

	// 5. PlaySound Y-coordinate matches nearby player Y (not halved by UBlockPos!).
	_ = s.teleportBotToArena(0.5, 0.5)
	s.mu.Lock()
	psCur := len(s.playSounds)
	s.mu.Unlock()
	soundY := float64(ay) + 1.0
	_, _ = s.rconCmd(fmt.Sprintf("playsound minecraft:entity.experience_orb.pickup master %s %.1f %.1f %.1f 1 1",
		s.serverUsername, float64(ax)+0.5, soundY, float64(az)+0.5))
	var gotSound *packet.PlaySound
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := psCur; i < len(s.playSounds); i++ {
			gotSound = s.playSounds[i]
			return true
		}
		return false
	})
	playSoundYOK := false
	playSoundGotY := float32(-999)
	if gotSound == nil {
		errs = append(errs, "/playsound did not produce PlaySound packet")
	} else {
		playSoundGotY = gotSound.Position.Y()
		if math.Abs(float64(playSoundGotY)-soundY) <= 2.0 {
			playSoundYOK = true
		} else {
			errs = append(errs, fmt.Sprintf("PlaySound Position.Y=%.2f want ~%.2f (possible UBlockPos halving)", playSoundGotY, soundY))
		}
	}

	res.Details = map[string]any{
		"mob_spawned":             mob != nil,
		"mob_add_y":               mobAddY,
		"floor_y":                 ay,
		"mob_grounded_add":        mobGroundedAdd,
		"mob_move_count":          mobMoveCount,
		"mob_max_move_y":          mobMaxMoveY,
		"mob_grounded_move":       mobGroundedMove,
		"mob_hurt_event":          mobHurtEvent,
		"mob_hurt_sound":          mobHurtSound,
		"saw_death":               sawDeath,
		"respawn_ready_pre_click": respawnReadyPreClick,
		"saw_respawn_ready":       sawRespawnReady,
		"saw_respawn_teleport":    sawTeleport,
		"saw_player_spawn":        sawPlayerSpawn,
		"restored_meta_ok":        restoredMetaOK,
		"restored_health_ok":      restoredHealthOK,
		"weather_rain_3001":       sawStartRain,
		"weather_rain_inv_3003":   sawInvertedStopRain,
		"spectator_game_type":     spectatorGameType,
		"playsound_expected_y":    soundY,
		"playsound_got_y":         playSoundGotY,
		"playsound_y_ok":          playSoundYOK,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T7: Dual Java 26.3 <-> Bedrock 1.26.65 Crossplay
// =============================================================================

type javaCtrlState struct {
	Spawned          bool                  `json:"spawned"`
	Username         string                `json:"username"`
	EntityID         int                   `json:"entityId"`
	Pos              map[string]float64    `json:"pos"`
	Players          []javaCtrlPlayer      `json:"players"`
	BlockUpdates     int                   `json:"blockUpdates"`
	BlockUpdateList  []javaCtrlBlockUpdate `json:"blockUpdateList"`
	ChatMessages     []string              `json:"chatMessages"`
	HurtEvents       []map[string]any      `json:"hurtEvents"`
	EquipmentUpdates []map[string]any      `json:"equipmentUpdates"`
	Health           float64               `json:"health"`
	Errors           []string              `json:"errors"`
}

type javaCtrlPlayer struct {
	UUID     string  `json:"uuid"`
	Name     string  `json:"name"`
	EntityID *int    `json:"entityId"`
	X        float64 `json:"x"`
	Y        float64 `json:"y"`
	Z        float64 `json:"z"`
}

type javaCtrlBlockUpdate struct {
	X     int `json:"x"`
	Y     int `json:"y"`
	Z     int `json:"z"`
	State int `json:"state"`
}

func fetchJavaCtrlState(baseURL string) (javaCtrlState, error) {
	client := &http.Client{Timeout: 5 * time.Second}
	resp, err := client.Get(strings.TrimRight(baseURL, "/") + "/state")
	if err != nil {
		return javaCtrlState{}, err
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(resp.Body)
	if err != nil {
		return javaCtrlState{}, err
	}
	var st javaCtrlState
	if err := json.Unmarshal(body, &st); err != nil {
		return javaCtrlState{}, fmt.Errorf("parse java-ctrl state: %w (%s)", err, string(body))
	}
	return st, nil
}

func postJavaCtrl(baseURL, endpoint string, payload any) error {
	raw, _ := json.Marshal(payload)
	client := &http.Client{Timeout: 5 * time.Second}
	resp, err := client.Post(strings.TrimRight(baseURL, "/")+endpoint, "application/json", bytes.NewReader(raw))
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode >= 300 {
		b, _ := io.ReadAll(resp.Body)
		return fmt.Errorf("java-ctrl %s HTTP %d: %s", endpoint, resp.StatusCode, string(b))
	}
	return nil
}

func (s *gameplaySession) runT7DualJavaBedrockCrossplay() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T7_dual_java_bedrock_crossplay", Details: map[string]any{}}

	if s.cfg.JavaCtrl == "" {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = "T7 requires --java-ctrl endpoint (run via tools/bedrock-bots/run_gameplay_harness.mjs)"
		return res
	}
	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	if err := s.teleportBotToArena(0.5, 0.5); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	peerName := s.cfg.PeerName
	if peerName == "" {
		peerName = "DualJava"
	}

	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	s.mu.Unlock()

	var errs []string

	// Teleport Java peer right next to Bedrock bot so both are guaranteed in the same chunk.
	_, _ = s.rconCmd(fmt.Sprintf("tp %s %.2f %.2f %.2f", peerName, float64(ax)+2.5, float64(ay), float64(az)+0.5))
	_, _ = s.rconCmd(fmt.Sprintf("gamemode survival %s", peerName))
	s.pumpStandingTicks(6)

	// 1. Mutual AddPlayer / MovePlayer visibility.
	s.mu.Lock()
	moveCur := len(s.movePlayers)
	s.mu.Unlock()
	for i := 0; i < 3; i++ {
		_ = postJavaCtrl(s.cfg.JavaCtrl, "/move", map[string]any{"dx": 0.12, "dy": 0, "dz": 0})
		time.Sleep(120 * time.Millisecond)
	}
	// Also nudge Bedrock bot so Java sees Bedrock movement.
	curPos := s.currentPos()
	for i := 0; i < 3; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		curPos[2] += 0.15
		_ = s.sendAuthInput(curPos, mgl32.Vec3{0, -0.0784, 0.15}, mgl32.Vec2{0, 1}, f, nil)
		time.Sleep(50 * time.Millisecond)
	}

	var javaPeerRID uint64
	bedrockSawJavaAdd := s.waitFor(2000*time.Millisecond, func() bool {
		for _, ap := range s.addPlayers {
			if strings.EqualFold(ap.Username, peerName) {
				javaPeerRID = ap.EntityRuntimeID
				return true
			}
		}
		return false
	})
	bedrockSawJavaMove := false
	if bedrockSawJavaAdd {
		bedrockSawJavaMove = s.waitFor(1500*time.Millisecond, func() bool {
			for i := moveCur; i < len(s.movePlayers); i++ {
				if s.movePlayers[i].EntityRuntimeID == javaPeerRID {
					return true
				}
			}
			return false
		})
	}

	javaState, jerr := fetchJavaCtrlState(s.cfg.JavaCtrl)
	javaSawBedrock := false
	var bedrockEIDInJava int
	if jerr != nil {
		errs = append(errs, fmt.Sprintf("fetch java state: %v", jerr))
	} else {
		for _, p := range javaState.Players {
			if (strings.EqualFold(p.Name, s.serverUsername) || strings.EqualFold(p.Name, s.cfg.Username)) && p.EntityID != nil {
				javaSawBedrock = true
				bedrockEIDInJava = *p.EntityID
				break
			}
		}
	}
	if !bedrockSawJavaAdd {
		errs = append(errs, fmt.Sprintf("Bedrock did not receive AddPlayer for Java peer %q", peerName))
	}
	if !bedrockSawJavaMove {
		errs = append(errs, fmt.Sprintf("Bedrock did not receive MovePlayer for Java peer %q", peerName))
	}
	if !javaSawBedrock {
		errs = append(errs, fmt.Sprintf("Java did not see AddEntity/PlayerInfoUpdate for Bedrock player %q", s.cfg.Username))
	}

	// 2. MobEquipment + MobArmourEquipment visibility.
	// Reset peer equipment first so repeated runs against the same live Java peer (--transport both)
	// always trigger fresh SetEquipment packets.
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.mainhand with minecraft:air", peerName))
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s armor.chest with minecraft:air", peerName))
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.offhand with minecraft:air", peerName))
	time.Sleep(150 * time.Millisecond)

	s.mu.Lock()
	equipCur := len(s.mobEquipments)
	armorCur := len(s.mobArmors)
	diamondSwordID := s.itemIDByName["minecraft:diamond_sword"]
	diamondChestID := s.itemIDByName["minecraft:diamond_chestplate"]
	s.mu.Unlock()

	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.mainhand with minecraft:diamond_sword", peerName))
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s armor.chest with minecraft:diamond_chestplate", peerName))

	bedrockSawEquip := false
	bedrockSawArmor := false
	if bedrockSawJavaAdd {
		s.waitFor(2000*time.Millisecond, func() bool {
			for i := equipCur; i < len(s.mobEquipments); i++ {
				me := s.mobEquipments[i]
				if me.EntityRuntimeID == javaPeerRID && me.NewItem.Stack.NetworkID == diamondSwordID {
					bedrockSawEquip = true
				}
			}
			for i := armorCur; i < len(s.mobArmors); i++ {
				ma := s.mobArmors[i]
				if ma.EntityRuntimeID == javaPeerRID && ma.Chestplate.Stack.NetworkID == diamondChestID {
					bedrockSawArmor = true
				}
			}
			return bedrockSawEquip && bedrockSawArmor
		})
	}
	if !bedrockSawEquip {
		errs = append(errs, "Bedrock did not receive MobEquipment(diamond_sword) for Java peer")
	}
	if !bedrockSawArmor {
		errs = append(errs, "Bedrock did not receive MobArmourEquipment(diamond_chestplate) for Java peer")
	}

	// 2b. Remote Java peer OffHand (shield) -> MobEquipment(window_id=119) for Java peer
	// WITHOUT clobbering Bedrock local player's offhand via InventorySlot(119, 0)!
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.offhand with minecraft:air", peerName))
	time.Sleep(150 * time.Millisecond)

	s.mu.Lock()
	offEquipCur := len(s.mobEquipments)
	offSlotCur := len(s.invSlots)
	shieldID := s.itemIDByName["minecraft:shield"]
	s.mu.Unlock()

	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.offhand with minecraft:shield", peerName))
	bedrockSawPeerOffhand := false
	if bedrockSawJavaAdd {
		bedrockSawPeerOffhand = s.waitFor(1800*time.Millisecond, func() bool {
			for i := offEquipCur; i < len(s.mobEquipments); i++ {
				me := s.mobEquipments[i]
				if me.EntityRuntimeID == javaPeerRID && me.WindowID == protocol.WindowIDOffHand && me.NewItem.Stack.NetworkID == shieldID {
					return true
				}
			}
			return false
		})
	}
	s.pumpStandingTicks(3)
	localOffhandClobbered := false
	s.mu.Lock()
	for i := offSlotCur; i < len(s.invSlots); i++ {
		if s.invSlots[i].WindowID == protocol.WindowIDOffHand {
			localOffhandClobbered = true
		}
	}
	s.mu.Unlock()
	if !bedrockSawPeerOffhand {
		errs = append(errs, "Bedrock did not receive MobEquipment(WindowID=119, shield) for Java peer offhand")
	}
	if localOffhandClobbered {
		errs = append(errs, "Java peer offhand update clobbered local Bedrock player offhand via InventorySlot(119, 0)")
	}

	// 3. Block place & break visible to BOTH Java and Bedrock.
	testBlock := protocol.BlockPos{ax + 1, ay, az + 2}
	s.mu.Lock()
	ubCur := len(s.updateBlocks)
	s.mu.Unlock()
	javaStateBeforeBlock, _ := fetchJavaCtrlState(s.cfg.JavaCtrl)
	javaBlockCountBefore := len(javaStateBeforeBlock.BlockUpdateList)

	// Place oak_leaves via RCON, verify both see placement, then Bedrock breaks it and verify both see break!
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:oak_leaves[persistent=true]", testBlock.X(), testBlock.Y(), testBlock.Z()))
	var placedRID uint32
	bedrockSawPlace := s.waitFor(1500*time.Millisecond, func() bool {
		for i := ubCur; i < len(s.updateBlocks); i++ {
			if s.updateBlocks[i].Position == testBlock {
				placedRID = s.updateBlocks[i].NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	// Bedrock mines the block at testBlock.
	s.mu.Lock()
	ubBeforeBreak := len(s.updateBlocks)
	s.mu.Unlock()
	_ = s.mineBlock(testBlock, 1, 14)
	var breakRID uint32
	bedrockSawBreak := s.waitFor(2000*time.Millisecond, func() bool {
		for i := ubBeforeBreak; i < len(s.updateBlocks); i++ {
			if s.updateBlocks[i].Position == testBlock && s.updateBlocks[i].NewBlockRuntimeID != placedRID {
				breakRID = s.updateBlocks[i].NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	// Now Java places a cobblestone block at testBlock via RCON item replace + UseItemOn.
	_, _ = s.rconCmd(fmt.Sprintf("item replace entity %s weapon.mainhand with minecraft:cobblestone 4", peerName))
	time.Sleep(200 * time.Millisecond)
	s.mu.Lock()
	ubBeforeJavaPlace := len(s.updateBlocks)
	s.mu.Unlock()
	_ = postJavaCtrl(s.cfg.JavaCtrl, "/place", map[string]any{
		"x": testBlock.X(), "y": testBlock.Y() - 1, "z": testBlock.Z(), "face": 1,
	})
	var javaPlaceRID uint32
	bedrockSawJavaPlace := s.waitFor(1500*time.Millisecond, func() bool {
		for i := ubBeforeJavaPlace; i < len(s.updateBlocks); i++ {
			if s.updateBlocks[i].Position == testBlock && (!s.airBlockKnown || s.updateBlocks[i].NewBlockRuntimeID != s.airBlockRID) {
				javaPlaceRID = s.updateBlocks[i].NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	time.Sleep(200 * time.Millisecond)
	javaStateAfterBlock, _ := fetchJavaCtrlState(s.cfg.JavaCtrl)
	javaSawBlockUpdatesAtPos := 0
	var javaBlockStates []int
	for i := javaBlockCountBefore; i < len(javaStateAfterBlock.BlockUpdateList); i++ {
		bu := javaStateAfterBlock.BlockUpdateList[i]
		if bu.X == int(testBlock.X()) && bu.Y == int(testBlock.Y()) && bu.Z == int(testBlock.Z()) {
			javaSawBlockUpdatesAtPos++
			javaBlockStates = append(javaBlockStates, bu.State)
		}
	}
	if !bedrockSawPlace || !bedrockSawBreak {
		errs = append(errs, fmt.Sprintf("Bedrock block place/break visibility failed (place=%v break=%v)", bedrockSawPlace, bedrockSawBreak))
	}
	if !bedrockSawJavaPlace {
		errs = append(errs, "Bedrock did not see Java peer's block placement UpdateBlock")
	}
	if javaSawBlockUpdatesAtPos < 2 {
		errs = append(errs, fmt.Sprintf("Java saw only %d BlockUpdates at testBlock %v (expected >=2 for place+break)", javaSawBlockUpdatesAtPos, testBlock))
	}

	// 4. Bidirectional Chat (Java -> Bedrock and Bedrock -> Java).
	javaChatNonce := "java2bedrock_crossplay_777"
	bedrockChatNonce := "bedrock2java_crossplay_2225"

	s.mu.Lock()
	textCur := len(s.texts)
	s.mu.Unlock()
	_ = postJavaCtrl(s.cfg.JavaCtrl, "/chat", map[string]any{"message": javaChatNonce})
	bedrockSawJavaChat := s.waitFor(2000*time.Millisecond, func() bool {
		for i := textCur; i < len(s.texts); i++ {
			if strings.Contains(s.texts[i].Message, javaChatNonce) {
				return true
			}
		}
		return false
	})

	_ = s.conn.WritePacket(&packet.Text{
		TextType:   packet.TextTypeChat,
		SourceName: s.cfg.Username,
		Message:    bedrockChatNonce,
	})
	javaSawBedrockChat := false
	deadline := time.Now().Add(2000 * time.Millisecond)
	for time.Now().Before(deadline) {
		st, err := fetchJavaCtrlState(s.cfg.JavaCtrl)
		if err == nil {
			for _, m := range st.ChatMessages {
				if strings.Contains(m, bedrockChatNonce) {
					javaSawBedrockChat = true
					break
				}
			}
		}
		if javaSawBedrockChat {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	if !bedrockSawJavaChat {
		errs = append(errs, "Bedrock did not receive Java peer chat message")
	}
	if !javaSawBedrockChat {
		errs = append(errs, "Java peer did not receive Bedrock chat message")
	}

	// 5. PvP Hit Visibility (Bedrock -> Java AND Java -> Bedrock).
	// Re-position close (1.8 blocks apart) for guaranteed reach.
	_, _ = s.rconCmd(fmt.Sprintf("tp %s %.2f %.2f %.2f", peerName, float64(ax)+2.0, float64(ay), float64(az)+0.5))
	_ = s.teleportBotToArena(0.5, 0.5)
	time.Sleep(250 * time.Millisecond)

	s.mu.Lock()
	actorEvCur := len(s.actorEvents)
	attrCur := len(s.updateAttributes)
	s.mu.Unlock()
	stPrePvp, _ := fetchJavaCtrlState(s.cfg.JavaCtrl)
	javaHurtBefore := len(stPrePvp.HurtEvents)

	bedrockPvpHitVisible := false
	javaObservedHit := false
	if bedrockSawJavaAdd {
		_ = s.conn.WritePacket(&packet.InventoryTransaction{
			TransactionData: &protocol.UseItemOnEntityTransactionData{
				TargetEntityRuntimeID: javaPeerRID,
				ActionType:            protocol.UseItemOnEntityActionAttack,
				HotBarSlot:            0,
				Position:              s.currentPos(),
				ClickedPosition:       mgl32.Vec3{float32(ax) + 2.0, float32(ay) + 1.0, float32(az) + 0.5},
			},
		})
		bedrockPvpHitVisible = s.waitFor(1500*time.Millisecond, func() bool {
			for i := actorEvCur; i < len(s.actorEvents); i++ {
				if s.actorEvents[i].EntityRuntimeID == javaPeerRID && s.actorEvents[i].EventType == packet.ActorEventHurt {
					return true
				}
			}
			return false
		})
		time.Sleep(150 * time.Millisecond)
		stPostPvp, err := fetchJavaCtrlState(s.cfg.JavaCtrl)
		if err == nil && (len(stPostPvp.HurtEvents) > javaHurtBefore || stPostPvp.Health < stPrePvp.Health) {
			javaObservedHit = true
		}
	}

	// Java attacks Bedrock peer.
	if javaSawBedrock {
		_ = postJavaCtrl(s.cfg.JavaCtrl, "/attack", map[string]any{"entityId": bedrockEIDInJava})
	}
	bedrockObservedJavaAttack := s.waitFor(1500*time.Millisecond, func() bool {
		for i := actorEvCur; i < len(s.actorEvents); i++ {
			if s.actorEvents[i].EntityRuntimeID == s.localRID && s.actorEvents[i].EventType == packet.ActorEventHurt {
				return true
			}
		}
		for i := attrCur; i < len(s.updateAttributes); i++ {
			ua := s.updateAttributes[i]
			if ua.EntityRuntimeID == s.localRID {
				for _, a := range ua.Attributes {
					if a.Name == "minecraft:health" && a.Value < 20.0 {
						return true
					}
				}
			}
		}
		return false
	})

	if !bedrockPvpHitVisible {
		errs = append(errs, "Bedrock did not receive ActorEvent(Hurt) when hitting Java peer")
	}
	if !javaObservedHit {
		errs = append(errs, "Java peer did not observe hurt/damage from Bedrock PvP hit")
	}
	if !bedrockObservedJavaAttack {
		errs = append(errs, "Bedrock did not observe hurt/health change from Java PvP hit")
	}

	res.Details = map[string]any{
		"java_peer_name":               peerName,
		"java_peer_rid":                javaPeerRID,
		"bedrock_saw_java_add":         bedrockSawJavaAdd,
		"bedrock_saw_java_move":        bedrockSawJavaMove,
		"java_saw_bedrock":             javaSawBedrock,
		"bedrock_saw_mob_equipment":    bedrockSawEquip,
		"bedrock_saw_mob_armor":        bedrockSawArmor,
		"bedrock_saw_peer_offhand_119": bedrockSawPeerOffhand,
		"local_offhand_clobbered":      localOffhandClobbered,
		"bedrock_saw_block_place":      bedrockSawPlace,
		"bedrock_placed_rid":           placedRID,
		"bedrock_saw_block_break":      bedrockSawBreak,
		"bedrock_break_rid":            breakRID,
		"bedrock_saw_java_block_place": bedrockSawJavaPlace,
		"bedrock_java_place_rid":       javaPlaceRID,
		"java_block_updates_at_pos":    javaSawBlockUpdatesAtPos,
		"java_block_states_at_pos":     javaBlockStates,
		"bedrock_saw_java_chat":        bedrockSawJavaChat,
		"java_saw_bedrock_chat":        javaSawBedrockChat,
		"bedrock_pvp_hit_visible":      bedrockPvpHitVisible,
		"java_observed_pvp_hit":        javaObservedHit,
		"bedrock_observed_java_attack": bedrockObservedJavaAttack,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// SortedKeys returns sorted map keys (helper for deterministic test diagnostics).
func sortedRecipeOutputNames(m map[string]int) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}
