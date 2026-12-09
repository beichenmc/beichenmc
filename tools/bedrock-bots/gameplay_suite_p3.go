package main

import (
	"fmt"
	"math"
	"strings"
	"time"

	"github.com/go-gl/mathgl/mgl32"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

func levelEventMatchesBlock(ev *packet.LevelEvent, pos protocol.BlockPos) bool {
	dx := math.Abs(float64(ev.Position.X()) - float64(pos.X()))
	dy := math.Abs(float64(ev.Position.Y()) - float64(pos.Y()))
	dz := math.Abs(float64(ev.Position.Z()) - float64(pos.Z()))
	return dx <= 0.6 && dy <= 0.6 && dz <= 0.6
}

func (s *gameplaySession) sendBlockActions(actions []protocol.PlayerBlockAction) error {
	flags := protocol.NewInputFlags(packet.InputFlagCount)
	flags.Set(packet.InputFlagVerticalCollision)
	flags.Set(packet.InputFlagPerformBlockActions)
	return s.sendAuthInput(s.currentPos(), mgl32.Vec3{0, -0.0784, 0}, mgl32.Vec2{0, 0}, flags, actions)
}

func (s *gameplaySession) countMainInvItem(networkID int32) int {
	s.mu.Lock()
	defer s.mu.Unlock()
	total := 0
	for i := range s.mainInv {
		if s.mainInv[i].Stack.NetworkID == networkID && s.mainInv[i].Stack.Count > 0 {
			total += int(s.mainInv[i].Stack.Count)
		}
	}
	return total
}

func (s *gameplaySession) totalMainInvItems() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	total := 0
	for i := range s.mainInv {
		if s.mainInv[i].Stack.NetworkID != 0 && s.mainInv[i].Stack.Count > 0 {
			total += int(s.mainInv[i].Stack.Count)
		}
	}
	return total
}

func (s *gameplaySession) findEmptyHotbarSlots(count int) []byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []byte
	for i := 0; i < 9 && len(out) < count; i++ {
		if s.mainInv[i].Stack.NetworkID == 0 || s.mainInv[i].Stack.Count == 0 {
			out = append(out, byte(i))
		}
	}
	return out
}

func (s *gameplaySession) syncLocalMoveMeta(dstSlot byte, networkID int32, blockRID int32, count uint16, stackNetID int32) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if int(dstSlot) < len(s.mainInv) {
		s.mainInv[dstSlot].Stack.NetworkID = networkID
		s.mainInv[dstSlot].Stack.BlockRuntimeID = blockRID
		s.mainInv[dstSlot].Stack.Count = count
		if stackNetID > 0 {
			s.mainInv[dstSlot].StackNetworkID = stackNetID
		}
	}
}

// =============================================================================
// T9: Java-Paced Mining Cracks, Creative Weapon Guard & Layer-1 Waterlog Sync
// =============================================================================

func (s *gameplaySession) runT9MiningCracksAndLayer1Sync() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T9_mining_cracks_and_layer1_sync", Details: map[string]any{}}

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
	if _, err := s.rconCmd("gamemode survival " + s.serverUsername); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	_, _ = s.rconCmd("effect clear " + s.serverUsername)
	_, _ = s.rconCmd("clear " + s.serverUsername)
	_ = s.conn.WritePacket(&packet.MobEquipment{
		EntityRuntimeID: s.localRID,
		NewItem:         protocol.ItemInstance{},
		InventorySlot:   0,
		HotBarSlot:      0,
		WindowID:        0,
	})
	s.pumpStandingTicks(3)

	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	s.mu.Unlock()

	stonePos1 := protocol.BlockPos{ax, ay, az + 2}
	stonePos2 := protocol.BlockPos{ax + 1, ay, az + 2}
	waterPos := protocol.BlockPos{ax - 1, ay, az + 2}

	defer func() {
		_, _ = s.rconCmd("effect clear " + s.serverUsername)
		_, _ = s.rconCmd("gamemode survival " + s.serverUsername)
		_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:air", stonePos1.X(), stonePos1.Y(), stonePos1.Z()))
		_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:air", stonePos2.X(), stonePos2.Y(), stonePos2.Z()))
		_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:air", waterPos.X(), waterPos.Y(), waterPos.Z()))
	}()

	var errs []string

	// 1. Place stone and verify Survival StartBreak -> LevelEvent(3600) & StopBreak -> LevelEvent(3601).
	s.mu.Lock()
	ubBeforeStone := len(s.updateBlocks)
	s.mu.Unlock()
	if _, err := s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:stone", stonePos1.X(), stonePos1.Y(), stonePos1.Z())); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	var stoneRID uint32
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := ubBeforeStone; i < len(s.updateBlocks); i++ {
			u := s.updateBlocks[i]
			if u.Position == stonePos1 && u.NewBlockRuntimeID != 0 && (!s.airBlockKnown || u.NewBlockRuntimeID != s.airBlockRID) {
				stoneRID = u.NewBlockRuntimeID
				return true
			}
		}
		return false
	})
	if stoneRID == 0 {
		errs = append(errs, "failed to observe Layer-0 UpdateBlock for placed stone block")
	}

	s.mu.Lock()
	leStartCur := len(s.levelEvents)
	s.mu.Unlock()
	if err := s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStartBreak, BlockPos: stonePos1, Face: 1},
	}); err != nil {
		errs = append(errs, fmt.Sprintf("send StartBreak baseline: %v", err))
	}
	var baseCrackData int32
	sawStartCrack := s.waitFor(1500*time.Millisecond, func() bool {
		for i := leStartCur; i < len(s.levelEvents); i++ {
			ev := s.levelEvents[i]
			if ev.EventType == packet.LevelEventStartBlockCracking && levelEventMatchesBlock(ev, stonePos1) {
				baseCrackData = ev.EventData
				return true
			}
		}
		return false
	})
	if !sawStartCrack || baseCrackData <= 0 {
		errs = append(errs, fmt.Sprintf("expected LevelEvent(3600) StartBlockCracking with EventData > 0 (seen=%v data=%d)", sawStartCrack, baseCrackData))
	}

	s.mu.Lock()
	leStopCur := len(s.levelEvents)
	s.mu.Unlock()
	if err := s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStopBreak},
	}); err != nil {
		errs = append(errs, fmt.Sprintf("send StopBreak baseline: %v", err))
	}
	sawStopCrack := s.waitFor(1500*time.Millisecond, func() bool {
		for i := leStopCur; i < len(s.levelEvents); i++ {
			ev := s.levelEvents[i]
			if ev.EventType == packet.LevelEventStopBlockCracking && levelEventMatchesBlock(ev, stonePos1) {
				return true
			}
		}
		return false
	})
	if !sawStopCrack {
		errs = append(errs, "StopBreak did not emit LevelEvent(3601) StopBlockCracking")
	}

	// 2. Haste II -> strictly higher crack speed; Mining Fatigue I -> strictly lower crack speed.
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:stone", stonePos2.X(), stonePos2.Y(), stonePos2.Z()))
	time.Sleep(150 * time.Millisecond)

	_, _ = s.rconCmd(fmt.Sprintf("effect give %s minecraft:haste 30 1", s.serverUsername))
	s.pumpStandingTicks(3)

	s.mu.Lock()
	leHasteCur := len(s.levelEvents)
	s.mu.Unlock()
	_ = s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStartBreak, BlockPos: stonePos2, Face: 1},
	})
	var hasteCrackData int32
	sawHasteCrack := s.waitFor(1500*time.Millisecond, func() bool {
		for i := leHasteCur; i < len(s.levelEvents); i++ {
			ev := s.levelEvents[i]
			if ev.EventType == packet.LevelEventStartBlockCracking && levelEventMatchesBlock(ev, stonePos2) {
				hasteCrackData = ev.EventData
				return true
			}
		}
		return false
	})
	_ = s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStopBreak},
	})
	time.Sleep(100 * time.Millisecond)

	_, _ = s.rconCmd("effect clear " + s.serverUsername)
	_, _ = s.rconCmd(fmt.Sprintf("effect give %s minecraft:mining_fatigue 30 0", s.serverUsername))
	s.pumpStandingTicks(3)

	s.mu.Lock()
	leFatigueCur := len(s.levelEvents)
	s.mu.Unlock()
	_ = s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStartBreak, BlockPos: stonePos2, Face: 1},
	})
	var fatigueCrackData int32
	sawFatigueCrack := s.waitFor(1500*time.Millisecond, func() bool {
		for i := leFatigueCur; i < len(s.levelEvents); i++ {
			ev := s.levelEvents[i]
			if ev.EventType == packet.LevelEventStartBlockCracking && levelEventMatchesBlock(ev, stonePos2) {
				fatigueCrackData = ev.EventData
				return true
			}
		}
		return false
	})
	_ = s.sendBlockActions([]protocol.PlayerBlockAction{
		{Action: protocol.PlayerActionStopBreak},
	})
	_, _ = s.rconCmd("effect clear " + s.serverUsername)
	s.pumpStandingTicks(2)

	if !sawHasteCrack || hasteCrackData <= baseCrackData {
		errs = append(errs, fmt.Sprintf("Haste II crack EventData (%d) not strictly > baseline (%d) (seen=%v)", hasteCrackData, baseCrackData, sawHasteCrack))
	}
	if !sawFatigueCrack || fatigueCrackData <= 0 || fatigueCrackData >= baseCrackData {
		errs = append(errs, fmt.Sprintf("Mining Fatigue I crack EventData (%d) not strictly < baseline (%d) (seen=%v)", fatigueCrackData, baseCrackData, sawFatigueCrack))
	}

	// 3. Creative diamond_sword break rejection -> restorative UpdateBlock keeps stone intact.
	_, _ = s.rconCmd("gamemode creative " + s.serverUsername)
	_, _ = s.rconCmd("clear " + s.serverUsername)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:diamond_sword 1", s.serverUsername))
	var swordSlot byte
	var swordInst protocol.ItemInstance
	gotSword := s.waitFor(2000*time.Millisecond, func() bool {
		id := s.itemIDByName["minecraft:diamond_sword"]
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == id && s.mainInv[i].Stack.Count > 0 {
				swordSlot = byte(i)
				swordInst = s.mainInv[i]
				return true
			}
		}
		return false
	})
	if !gotSword {
		errs = append(errs, "failed to receive diamond_sword for Creative weapon guard test")
	} else {
		_ = s.conn.WritePacket(&packet.MobEquipment{
			EntityRuntimeID: s.localRID,
			NewItem:         swordInst,
			InventorySlot:   swordSlot,
			HotBarSlot:      swordSlot,
			WindowID:        0,
		})
		s.pumpStandingTicks(3)

		s.mu.Lock()
		ubBeforeCreative := len(s.updateBlocks)
		s.mu.Unlock()

		_ = s.sendBlockActions([]protocol.PlayerBlockAction{
			{Action: protocol.PlayerActionStartBreak, BlockPos: stonePos1, Face: 1},
			{Action: protocol.PlayerActionPredictDestroyBlock, BlockPos: stonePos1, Face: 1},
		})
		var restoredRID uint32
		creativeRestored := s.waitFor(1500*time.Millisecond, func() bool {
			for i := ubBeforeCreative; i < len(s.updateBlocks); i++ {
				u := s.updateBlocks[i]
				if u.Position == stonePos1 {
					restoredRID = u.NewBlockRuntimeID
					if stoneRID != 0 && u.NewBlockRuntimeID == stoneRID {
						return true
					}
					if stoneRID == 0 && u.NewBlockRuntimeID != 0 && (!s.airBlockKnown || u.NewBlockRuntimeID != s.airBlockRID) {
						return true
					}
				}
			}
			return false
		})
		res.Details["creative_restored_rid"] = restoredRID
		if !creativeRestored {
			errs = append(errs, fmt.Sprintf("Creative diamond_sword break did not emit restorative stone UpdateBlock (want rid=%d got=%d)", stoneRID, restoredRID))
		}
	}

	_, _ = s.rconCmd("gamemode survival " + s.serverUsername)
	_, _ = s.rconCmd("clear " + s.serverUsername)
	s.pumpStandingTicks(2)

	// 4. Waterlogged Layer-1 sync: place waterlogged oak_slab -> Layer-1 water, then replace with stone -> Layer-1 air.
	_, _ = s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:air", waterPos.X(), waterPos.Y(), waterPos.Z()))
	time.Sleep(150 * time.Millisecond)

	s.mu.Lock()
	l1BeforeWater := len(s.updateBlocksLayer1)
	s.mu.Unlock()
	if _, err := s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:oak_slab[waterlogged=true]", waterPos.X(), waterPos.Y(), waterPos.Z())); err != nil {
		errs = append(errs, fmt.Sprintf("setblock waterlogged oak_slab: %v", err))
	}
	var waterL1RID uint32
	sawWaterL1 := s.waitFor(1500*time.Millisecond, func() bool {
		for i := l1BeforeWater; i < len(s.updateBlocksLayer1); i++ {
			u := s.updateBlocksLayer1[i]
			if u.Position == waterPos && u.NewBlockRuntimeID != 0 && (!s.airBlockKnown || u.NewBlockRuntimeID != s.airBlockRID) {
				waterL1RID = u.NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	s.mu.Lock()
	l1BeforeDry := len(s.updateBlocksLayer1)
	s.mu.Unlock()
	if _, err := s.rconCmd(fmt.Sprintf("setblock %d %d %d minecraft:stone", waterPos.X(), waterPos.Y(), waterPos.Z())); err != nil {
		errs = append(errs, fmt.Sprintf("setblock dry stone over waterlogged slab: %v", err))
	}
	var dryL1RID uint32
	sawDryL1 := s.waitFor(1500*time.Millisecond, func() bool {
		for i := l1BeforeDry; i < len(s.updateBlocksLayer1); i++ {
			u := s.updateBlocksLayer1[i]
			if u.Position == waterPos && u.NewBlockRuntimeID != waterL1RID {
				dryL1RID = u.NewBlockRuntimeID
				return true
			}
		}
		return false
	})

	if !sawWaterL1 {
		errs = append(errs, "waterlogged oak_slab did not emit Layer-1 UpdateBlock with water runtime ID")
	}
	if !sawDryL1 {
		errs = append(errs, "replacing waterlogged oak_slab with dry stone did not emit Layer-1 UpdateBlock clearing water")
	}
	if sawWaterL1 && sawDryL1 && s.airBlockKnown && dryL1RID != s.airBlockRID {
		errs = append(errs, fmt.Sprintf("Layer-1 clear runtime ID (%d) != air runtime ID (%d)", dryL1RID, s.airBlockRID))
	}

	res.Details["stone_rid"] = stoneRID
	res.Details["base_crack_data"] = baseCrackData
	res.Details["stop_crack_seen"] = sawStopCrack
	res.Details["haste_crack_data"] = hasteCrackData
	res.Details["fatigue_crack_data"] = fatigueCrackData
	res.Details["water_layer1_seen"] = sawWaterL1
	res.Details["water_layer1_rid"] = waterL1RID
	res.Details["dry_layer1_seen"] = sawDryL1
	res.Details["dry_layer1_rid"] = dryL1RID

	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T10: Inventory Latency Recovery & Bundle / Anti-Dupe Conservation
// =============================================================================

func (s *gameplaySession) runT10InventoryLatencyAndBundleAntidupe() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T10_inventory_latency_and_bundle_antidupe", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	_, _ = s.rconCmd("gamemode survival " + s.serverUsername)
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)

	var errs []string

	// 1. Give 8 oak_planks in hotbar and capture authoritative StackNetworkID (id1).
	if _, err := s.rconCmd(fmt.Sprintf("give %s minecraft:oak_planks 8", s.serverUsername)); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	planksID := s.itemIDByName["minecraft:oak_planks"]
	var slot0 byte
	var id1 int32
	var planksBlockRID int32
	gotPlanks := s.waitFor(2000*time.Millisecond, func() bool {
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == planksID && s.mainInv[i].Stack.Count == 8 && s.mainInv[i].StackNetworkID > 0 {
				slot0 = byte(i)
				id1 = s.mainInv[i].StackNetworkID
				planksBlockRID = s.mainInv[i].Stack.BlockRuntimeID
				return true
			}
		}
		return false
	})
	if !gotPlanks {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = "failed to receive 8 minecraft:oak_planks with positive StackNetworkID"
		return res
	}

	slot1 := (slot0 + 1) % 9
	slot2 := (slot0 + 2) % 9

	// 2. Valid Take/Place move (slot0 -> slot1), updating stack network ID.
	take1 := &protocol.TakeStackRequestAction{}
	take1.Count = 8
	take1.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           slot0,
		StackNetworkID: id1,
	}
	take1.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	place1 := &protocol.PlaceStackRequestAction{}
	place1.Count = 8
	place1.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	place1.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:      slot1,
	}

	resp1, ok1, err := s.sendStackRequestAndWait([]protocol.StackRequestAction{take1, place1}, 2*time.Second)
	var id2 int32
	if err != nil || !ok1 || resp1.Status != protocol.ItemStackResponseStatusOK {
		errs = append(errs, fmt.Sprintf("valid hotbar %d->%d move failed (err=%v ok=%v status=%d)", slot0, slot1, err, ok1, resp1.Status))
	} else {
		if si, found := findResponseSlot(resp1, protocol.ContainerHotBar, slot1); found {
			id2 = si.StackNetworkID
			s.syncLocalMoveMeta(slot1, planksID, planksBlockRID, uint16(si.Count), si.StackNetworkID)
		} else {
			s.mu.Lock()
			id2 = s.mainInv[slot1].StackNetworkID
			s.mu.Unlock()
			s.syncLocalMoveMeta(slot1, planksID, planksBlockRID, 8, id2)
		}
		if id2 <= 0 || id2 == id1 {
			errs = append(errs, fmt.Sprintf("expected fresh StackNetworkID after move (id1=%d id2=%d)", id1, id2))
		}
	}

	// 3. Send invalid/stale bogus StackNetworkID (999999) -> expect Error + targeted InventorySlot recovery
	//    (including WindowIDUI=124 cursor slot 0) + immediate recovery move succeeding (no soft-lock!).
	s.mu.Lock()
	invSlotBeforeBogus := len(s.invSlots)
	s.mu.Unlock()

	bogusTake := &protocol.TakeStackRequestAction{}
	bogusTake.Count = 8
	bogusTake.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           slot1,
		StackNetworkID: 999999,
	}
	bogusTake.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	bogusPlace := &protocol.PlaceStackRequestAction{}
	bogusPlace.Count = 8
	bogusPlace.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	bogusPlace.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:      slot2,
	}

	respBogus, okBogus, err := s.sendStackRequestAndWait([]protocol.StackRequestAction{bogusTake, bogusPlace}, 2*time.Second)
	if err != nil || !okBogus {
		errs = append(errs, fmt.Sprintf("bogus StackNetworkID request did not receive response (err=%v ok=%v)", err, okBogus))
	} else if respBogus.Status == protocol.ItemStackResponseStatusOK {
		errs = append(errs, "bogus StackNetworkID (999999) was accepted with StatusOK (expected Error)")
	}

	var sawCursorRecovery, sawSlotRecovery bool
	var recoveredID int32
	s.waitFor(1500*time.Millisecond, func() bool {
		for i := invSlotBeforeBogus; i < len(s.invSlots); i++ {
			sl := s.invSlots[i]
			if sl.WindowID == protocol.WindowIDUI && sl.Slot == 0 {
				sawCursorRecovery = true
			}
			if sl.WindowID == protocol.WindowIDInventory && sl.Slot == uint32(slot1) && sl.NewItem.Stack.Count == 8 && sl.NewItem.StackNetworkID > 0 {
				sawSlotRecovery = true
				recoveredID = sl.NewItem.StackNetworkID
			}
		}
		return sawCursorRecovery && sawSlotRecovery
	})
	if !sawCursorRecovery {
		errs = append(errs, "server did not emit WindowIDUI(124) cursor slot 0 recovery InventorySlot on Error")
	}
	if !sawSlotRecovery {
		errs = append(errs, fmt.Sprintf("server did not emit WindowIDInventory(0) slot %d recovery InventorySlot on Error", slot1))
	}

	// Execute immediate valid follow-up move (slot1 -> slot2) using recovered ID to prove zero soft-lock.
	if recoveredID <= 0 {
		s.mu.Lock()
		recoveredID = s.mainInv[slot1].StackNetworkID
		s.mu.Unlock()
	}
	recTake := &protocol.TakeStackRequestAction{}
	recTake.Count = 8
	recTake.Source = protocol.StackRequestSlotInfo{
		Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:           slot1,
		StackNetworkID: recoveredID,
	}
	recTake.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	recPlace := &protocol.PlaceStackRequestAction{}
	recPlace.Count = 8
	recPlace.Source = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
		Slot:      0,
	}
	recPlace.Destination = protocol.StackRequestSlotInfo{
		Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
		Slot:      slot2,
	}
	respRecover, okRecover, err := s.sendStackRequestAndWait([]protocol.StackRequestAction{recTake, recPlace}, 2*time.Second)
	var planksRespCount uint8
	if err != nil || !okRecover || respRecover.Status != protocol.ItemStackResponseStatusOK {
		errs = append(errs, fmt.Sprintf("post-error recovery move %d->%d failed (soft-lock! err=%v ok=%v status=%d)", slot1, slot2, err, okRecover, respRecover.Status))
	} else if si, found := findResponseSlot(respRecover, protocol.ContainerHotBar, slot2); found {
		planksRespCount = si.Count
		s.syncLocalMoveMeta(slot2, planksID, planksBlockRID, uint16(si.Count), si.StackNetworkID)
	}
	planksAfterRecover := s.countMainInvItem(planksID)
	if planksAfterRecover != 8 || planksRespCount != 8 {
		errs = append(errs, fmt.Sprintf("oak_planks count after recovery move = %d (resp=%d, want 8)", planksAfterRecover, planksRespCount))
	}

	// 4. Bundle (ContainerDynamic = 63) & anti-dupe strict conservation check.
	_, _ = s.rconCmd("clear " + s.serverUsername)
	time.Sleep(150 * time.Millisecond)
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:bundle 1", s.serverUsername))
	_, _ = s.rconCmd(fmt.Sprintf("give %s minecraft:stick 4", s.serverUsername))

	bundleID := s.itemIDByName["minecraft:bundle"]
	stickID := s.itemIDByName["minecraft:stick"]
	diamondID := s.itemIDByName["minecraft:diamond"]

	gotBundleAndSticks := s.waitFor(2000*time.Millisecond, func() bool {
		bCount := 0
		stCount := 0
		for i := 0; i < 9; i++ {
			if s.mainInv[i].Stack.NetworkID == bundleID {
				bCount += int(s.mainInv[i].Stack.Count)
			}
			if s.mainInv[i].Stack.NetworkID == stickID {
				stCount += int(s.mainInv[i].Stack.Count)
			}
		}
		return bCount == 1 && stCount == 4
	})
	if !gotBundleAndSticks {
		errs = append(errs, "failed to receive 1 bundle + 4 sticks for conservation test")
	}

	var dynRejected, dupSecondRejected, forgedCraftRejected bool
	var overTakeRejected, exactMoveBackOK, emptySlotVerifiedEmpty bool
	if gotBundleAndSticks {
		stickSlot, stickInst, _ := s.findHotbarItem("minecraft:stick")
		emptySlots := s.findEmptyHotbarSlots(3)
		if len(emptySlots) < 2 {
			errs = append(errs, "need at least 2 empty hotbar slots for anti-dupe conservation test")
		} else {
			// 4a. Unbound ContainerDynamic (63) bundle transfer attempt -> must reject with Error & resync.
			s.mu.Lock()
			invBeforeDyn := len(s.invSlots)
			s.mu.Unlock()
			dynTake := &protocol.TakeStackRequestAction{}
			dynTake.Count = 2
			dynTake.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           stickSlot,
				StackNetworkID: stickInst.StackNetworkID,
			}
			dynTake.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			dynPlace := &protocol.PlaceStackRequestAction{}
			dynPlace.Count = 2
			dynPlace.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			dynPlace.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{
					ContainerID:        protocol.ContainerDynamic,
					DynamicContainerID: protocol.Option(uint32(7777)),
				},
				Slot: 0,
			}
			respDyn, okDyn, _ := s.sendStackRequestAndWait([]protocol.StackRequestAction{dynTake, dynPlace}, 2*time.Second)
			dynRejected = okDyn && respDyn.Status != protocol.ItemStackResponseStatusOK
			if !dynRejected {
				errs = append(errs, fmt.Sprintf("unbound ContainerDynamic(63) transfer was not rejected (ok=%v status=%d)", okDyn, respDyn.Status))
			}
			// Wait for resync slot on stickSlot so fresh StackNetworkID is available for 4b.
			s.waitFor(1000*time.Millisecond, func() bool {
				for i := invBeforeDyn; i < len(s.invSlots); i++ {
					sl := s.invSlots[i]
					if sl.WindowID == protocol.WindowIDInventory && sl.Slot == uint32(stickSlot) && sl.NewItem.Stack.Count == 4 {
						return true
					}
				}
				return false
			})

			// 4b. Back-to-back duplicate-click race in ONE ItemStackRequest packet moving the exact same 4 sticks
			//     into two different empty hotbar slots -> first succeeds, second MUST return Error!
			stickSlot, stickInst, _ = s.findHotbarItem("minecraft:stick")
			reqA := s.allocReqID()
			reqB := s.allocReqID()
			mkMove := func(dst byte) []protocol.StackRequestAction {
				t := &protocol.TakeStackRequestAction{}
				t.Count = 4
				t.Source = protocol.StackRequestSlotInfo{
					Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
					Slot:           stickSlot,
					StackNetworkID: stickInst.StackNetworkID,
				}
				t.Destination = protocol.StackRequestSlotInfo{
					Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
					Slot:      0,
				}
				p := &protocol.PlaceStackRequestAction{}
				p.Count = 4
				p.Source = protocol.StackRequestSlotInfo{
					Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
					Slot:      0,
				}
				p.Destination = protocol.StackRequestSlotInfo{
					Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
					Slot:      dst,
				}
				return []protocol.StackRequestAction{t, p}
			}

			s.mu.Lock()
			respStart := len(s.stackResponses)
			s.mu.Unlock()
			_ = s.conn.WritePacket(&packet.ItemStackRequest{
				Requests: []protocol.ItemStackRequest{
					{RequestID: reqA, Actions: mkMove(emptySlots[0])},
					{RequestID: reqB, Actions: mkMove(emptySlots[1])},
				},
			})

			var gotA, gotB protocol.ItemStackResponse
			var foundA, foundB bool
			s.waitFor(2000*time.Millisecond, func() bool {
				for i := respStart; i < len(s.stackResponses); i++ {
					r := s.stackResponses[i]
					if r.RequestID == reqA {
						gotA = r
						foundA = true
					}
					if r.RequestID == reqB {
						gotB = r
						foundB = true
					}
				}
				return foundA && foundB
			})
			var movedStickNetID int32
			if !foundA || gotA.Status != protocol.ItemStackResponseStatusOK {
				errs = append(errs, fmt.Sprintf("duplicate-race first request failed (found=%v status=%d)", foundA, gotA.Status))
			} else if si, found := findResponseSlot(gotA, protocol.ContainerHotBar, emptySlots[0]); found {
				movedStickNetID = si.StackNetworkID
				s.syncLocalMoveMeta(emptySlots[0], stickID, stickInst.Stack.BlockRuntimeID, uint16(si.Count), si.StackNetworkID)
			}
			dupSecondRejected = foundB && gotB.Status != protocol.ItemStackResponseStatusOK
			if !dupSecondRejected {
				errs = append(errs, fmt.Sprintf("duplicate-race second request was NOT rejected (found=%v status=%d)", foundB, gotB.Status))
			}
			time.Sleep(150 * time.Millisecond)

			// 4c. Forged CraftResultsDeprecated claiming 64 diamonds MUST be rejected!
			forgedPlace := &protocol.PlaceStackRequestAction{}
			forgedPlace.Count = 64
			forgedPlace.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCreatedOutput},
				Slot:      50,
			}
			forgedPlace.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:      emptySlots[1],
			}
			respForged, okForged, _ := s.sendStackRequestAndWait([]protocol.StackRequestAction{
				&protocol.CraftResultsDeprecatedStackRequestAction{
					ResultItems: []protocol.StackRequestItem{{
						Identifier: "minecraft:diamond",
						Count:      64,
					}},
					TimesCrafted: 1,
				},
				forgedPlace,
			}, 2*time.Second)
			forgedCraftRejected = okForged && respForged.Status != protocol.ItemStackResponseStatusOK
			if !forgedCraftRejected {
				errs = append(errs, fmt.Sprintf("forged CraftResultsDeprecated was NOT rejected (ok=%v status=%d)", okForged, respForged.Status))
			}
			time.Sleep(150 * time.Millisecond)

			// 4d. Server-authoritative conservation probes:
			//     - Attempting to take 5 sticks from emptySlots[0] MUST fail (count is strictly 4).
			//     - Attempting to take 1 item from emptySlots[1] MUST fail (forged/dupe target is truly empty).
			//     - Moving exact 4 sticks from emptySlots[0] back to stickSlot MUST succeed!
			s.mu.Lock()
			invBeforeProbe := len(s.invSlots)
			s.mu.Unlock()
			overTake := &protocol.TakeStackRequestAction{}
			overTake.Count = 5
			overTake.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           emptySlots[0],
				StackNetworkID: movedStickNetID,
			}
			overTake.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			respOver, okOver, _ := s.sendStackRequestAndWait([]protocol.StackRequestAction{overTake}, 2*time.Second)
			overTakeRejected = okOver && respOver.Status != protocol.ItemStackResponseStatusOK
			if !overTakeRejected {
				errs = append(errs, fmt.Sprintf("server allowed taking 5 sticks from 4-stick stack (ok=%v status=%d)", okOver, respOver.Status))
			}
			// Wait for recovery InventorySlot on emptySlots[0] to capture authoritative server state & StackNetworkID.
			var freshMovedStickID int32
			s.waitFor(1000*time.Millisecond, func() bool {
				for i := invBeforeProbe; i < len(s.invSlots); i++ {
					sl := s.invSlots[i]
					if sl.WindowID == protocol.WindowIDInventory && sl.Slot == uint32(emptySlots[0]) && sl.NewItem.Stack.NetworkID == stickID && sl.NewItem.Stack.Count == 4 {
						freshMovedStickID = sl.NewItem.StackNetworkID
						return true
					}
				}
				return false
			})

			emptyProbe := &protocol.TakeStackRequestAction{}
			emptyProbe.Count = 1
			emptyProbe.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           emptySlots[1],
				StackNetworkID: 0,
			}
			emptyProbe.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			respEmpty, okEmpty, _ := s.sendStackRequestAndWait([]protocol.StackRequestAction{emptyProbe}, 2*time.Second)
			emptySlotVerifiedEmpty = okEmpty && respEmpty.Status != protocol.ItemStackResponseStatusOK
			if !emptySlotVerifiedEmpty {
				errs = append(errs, fmt.Sprintf("target slot %d of rejected dupe/craft was NOT empty on server", emptySlots[1]))
			}

			if freshMovedStickID <= 0 {
				s.mu.Lock()
				freshMovedStickID = s.mainInv[emptySlots[0]].StackNetworkID
				s.mu.Unlock()
			}
			backTake := &protocol.TakeStackRequestAction{}
			backTake.Count = 4
			backTake.Source = protocol.StackRequestSlotInfo{
				Container:      protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:           emptySlots[0],
				StackNetworkID: freshMovedStickID,
			}
			backTake.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			backPlace := &protocol.PlaceStackRequestAction{}
			backPlace.Count = 4
			backPlace.Source = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerCursor},
				Slot:      0,
			}
			backPlace.Destination = protocol.StackRequestSlotInfo{
				Container: protocol.FullContainerName{ContainerID: protocol.ContainerHotBar},
				Slot:      stickSlot,
			}
			respBack, okBack, _ := s.sendStackRequestAndWait([]protocol.StackRequestAction{backTake, backPlace}, 2*time.Second)
			exactMoveBackOK = okBack && respBack.Status == protocol.ItemStackResponseStatusOK
			if exactMoveBackOK {
				if si, found := findResponseSlot(respBack, protocol.ContainerHotBar, stickSlot); found {
					s.syncLocalMoveMeta(stickSlot, stickID, stickInst.Stack.BlockRuntimeID, uint16(si.Count), si.StackNetworkID)
				}
			} else {
				errs = append(errs, fmt.Sprintf("exact 4-stick conservation move back failed (ok=%v status=%d)", okBack, respBack.Status))
			}
		}
	}

	finalBundles := s.countMainInvItem(bundleID)
	finalSticks := s.countMainInvItem(stickID)
	finalDiamonds := s.countMainInvItem(diamondID)
	finalTotal := s.totalMainInvItems()

	if finalBundles != 1 {
		errs = append(errs, fmt.Sprintf("bundle count conservation failed: got %d want 1", finalBundles))
	}
	if finalSticks != 4 {
		errs = append(errs, fmt.Sprintf("stick count conservation failed: got %d want 4", finalSticks))
	}
	if finalDiamonds != 0 {
		errs = append(errs, fmt.Sprintf("forged CraftResultsDeprecated conjured %d diamonds (want 0)", finalDiamonds))
	}
	if finalTotal != 5 {
		errs = append(errs, fmt.Sprintf("total inventory item conservation failed: got %d want 5", finalTotal))
	}

	res.Details = map[string]any{
		"id1":                       id1,
		"id2":                       id2,
		"recovered_id":              recoveredID,
		"cursor_recovery_seen":      sawCursorRecovery,
		"slot_recovery_seen":        sawSlotRecovery,
		"planks_after_recover":      planksAfterRecover,
		"dynamic_63_rejected":       dynRejected,
		"dup_second_rejected":       dupSecondRejected,
		"forged_craft_rejected":     forgedCraftRejected,
		"over_take_rejected":        overTakeRejected,
		"empty_slot_verified_empty": emptySlotVerifiedEmpty,
		"exact_move_back_ok":        exactMoveBackOK,
		"final_bundles":             finalBundles,
		"final_sticks":              finalSticks,
		"final_diamonds":            finalDiamonds,
		"final_total_items":         finalTotal,
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}

// =============================================================================
// T11: Movement Rewind, TrimData, UpdatePlayerGameType & Anticheat Soak
// =============================================================================

func (s *gameplaySession) runT11MovementRewindAndAnticheatSoak() ScenarioResult {
	start := time.Now()
	res := ScenarioResult{Name: "T11_movement_rewind_and_anticheat_soak", Details: map[string]any{}}

	if err := s.ensureArena(); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}
	_, _ = s.rconCmd("gamemode survival " + s.serverUsername)
	_, _ = s.rconCmd("effect clear " + s.serverUsername)
	if err := s.teleportBotToArena(0.5, -5.5); err != nil {
		res.DurationMs = time.Since(start).Milliseconds()
		res.Error = err.Error()
		return res
	}

	var errs []string

	// 1. Assert StartGame delivered RewindHistorySize == 40.
	s.mu.Lock()
	rewindHistory := s.startGameRewindHistory
	trimSeen := s.trimDataSeen || s.rawPacketCounts[packet.IDTrimData] > 0
	s.mu.Unlock()
	if rewindHistory != 40 {
		errs = append(errs, fmt.Sprintf("StartGame RewindHistorySize=%d (want 40)", rewindHistory))
	}

	// 2. Assert TrimData (302) received during join handshake.
	if !trimSeen {
		errs = append(errs, "TrimData (302) packet was not observed during join handshake")
	}

	// 3. Gamemode switch (creative -> survival) -> UpdatePlayerGameType (151) with Tick > 0.
	s.pumpStandingTicks(2)
	s.mu.Lock()
	upgtBeforeCreative := len(s.updatePlayerGameTypes)
	s.mu.Unlock()

	if _, err := s.rconCmd("gamemode creative " + s.serverUsername); err != nil {
		errs = append(errs, fmt.Sprintf("gamemode creative: %v", err))
	}
	var creativeTick uint64
	sawCreativeUPGT := s.waitFor(1500*time.Millisecond, func() bool {
		for i := upgtBeforeCreative; i < len(s.updatePlayerGameTypes); i++ {
			u := s.updatePlayerGameTypes[i]
			if u.GameType == packet.GameTypeCreative && u.Tick > 0 {
				creativeTick = u.Tick
				return true
			}
		}
		return false
	})

	s.pumpStandingTicks(1)
	s.mu.Lock()
	upgtBeforeSurvival := len(s.updatePlayerGameTypes)
	s.mu.Unlock()

	if _, err := s.rconCmd("gamemode survival " + s.serverUsername); err != nil {
		errs = append(errs, fmt.Sprintf("gamemode survival: %v", err))
	}
	var survivalTick uint64
	sawSurvivalUPGT := s.waitFor(1500*time.Millisecond, func() bool {
		for i := upgtBeforeSurvival; i < len(s.updatePlayerGameTypes); i++ {
			u := s.updatePlayerGameTypes[i]
			if u.GameType == packet.GameTypeSurvival && u.Tick > 0 {
				survivalTick = u.Tick
				return true
			}
		}
		return false
	})

	if !sawCreativeUPGT || creativeTick == 0 {
		errs = append(errs, fmt.Sprintf("UpdatePlayerGameType(creative) with Tick > 0 not received (seen=%v tick=%d)", sawCreativeUPGT, creativeTick))
	}
	if !sawSurvivalUPGT || survivalTick == 0 {
		errs = append(errs, fmt.Sprintf("UpdatePlayerGameType(survival) with Tick > 0 not received (seen=%v tick=%d)", sawSurvivalUPGT, survivalTick))
	}

	// 4. 40-tick clean movement soak (sprinting + jumping on flat ground in arena) -> 0 disconnects, 0 rollbacks.
	// Reset arena floor and clear any blocks left behind by earlier container/crossplay tests (e.g. T5 furnace/chests).
	s.mu.Lock()
	ax, ay, az := s.arenaX, s.arenaY, s.arenaZ
	s.mu.Unlock()
	_, _ = s.rconCmd(fmt.Sprintf("fill %d %d %d %d %d %d minecraft:stone", ax-8, ay-1, az-8, ax+8, ay-1, az+8))
	_, _ = s.rconCmd(fmt.Sprintf("fill %d %d %d %d %d %d minecraft:air", ax-8, ay, az-8, ax+8, ay+6, az+8))
	time.Sleep(150 * time.Millisecond)

	if err := s.teleportBotToArena(0.5, -5.5); err != nil {
		errs = append(errs, fmt.Sprintf("reposition for soak: %v", err))
	}
	s.mu.Lock()
	correctsBeforeSoak := len(s.corrects)
	disconnectsBeforeSoak := len(s.disconnects)
	groundY := float32(s.arenaY)
	pos := s.pos
	s.mu.Unlock()

	soakTicks := 0
	var soakWriteErr error
	step := func(nextPos, delta mgl32.Vec3, moveVec mgl32.Vec2, flags protocol.InputFlags) bool {
		if err := s.sendAuthInput(nextPos, delta, moveVec, flags, nil); err != nil {
			soakWriteErr = err
			return false
		}
		pos = nextPos
		soakTicks++
		time.Sleep(50 * time.Millisecond)
		return true
	}

	// 4a. Sprint forward +Z (10 ticks)
	for i := 0; i < 10 && soakWriteErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		if i == 0 {
			f.Set(packet.InputFlagStartSprinting)
		}
		if i < 9 {
			f.Set(packet.InputFlagSprinting)
		} else {
			f.Set(packet.InputFlagStopSprinting)
		}
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.28}
		step(next, mgl32.Vec3{0, -0.0784, 0.28}, mgl32.Vec2{0, 1}, f)
	}

	// 4b. Clean jump arc (~12 ticks)
	feetY := groundY
	vy := float32(0.42)
	for i := 0; i < 12 && soakWriteErr == nil; i++ {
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

	// 4c. Second sprint burst +Z (10 ticks)
	for i := 0; i < 10 && soakWriteErr == nil; i++ {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		if i == 0 {
			f.Set(packet.InputFlagStartSprinting)
		}
		if i < 9 {
			f.Set(packet.InputFlagSprinting)
		} else {
			f.Set(packet.InputFlagStopSprinting)
		}
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.28}
		step(next, mgl32.Vec3{0, -0.0784, 0.28}, mgl32.Vec2{0, 1}, f)
	}

	// 4d. Walk remaining ticks to guarantee >= 40 soak ticks total
	for soakTicks < 40 && soakWriteErr == nil {
		f := protocol.NewInputFlags(packet.InputFlagCount)
		f.Set(packet.InputFlagUp)
		f.Set(packet.InputFlagVerticalCollision)
		next := mgl32.Vec3{pos.X(), groundY + standingEyeHeight, pos.Z() + 0.215}
		step(next, mgl32.Vec3{0, -0.0784, 0.215}, mgl32.Vec2{0, 1}, f)
	}

	time.Sleep(250 * time.Millisecond)

	s.mu.Lock()
	soakCorrects := len(s.corrects) - correctsBeforeSoak
	soakDisconnects := len(s.disconnects) - disconnectsBeforeSoak
	s.mu.Unlock()

	if soakWriteErr != nil {
		errs = append(errs, fmt.Sprintf("movement soak write error: %v", soakWriteErr))
	}
	if soakTicks < 40 {
		errs = append(errs, fmt.Sprintf("movement soak sent %d ticks < 40", soakTicks))
	}
	if soakCorrects != 0 {
		errs = append(errs, fmt.Sprintf("40-tick clean movement soak triggered %d false anticheat rollbacks (want 0)", soakCorrects))
	}
	if soakDisconnects != 0 {
		errs = append(errs, fmt.Sprintf("40-tick clean movement soak triggered %d disconnects (want 0)", soakDisconnects))
	}

	// 5. Fly/Speed teleport cheat vector (+18 block instantaneous upward jump in Survival)
	//    -> assert CorrectPlayerMovePrediction with valid position, tick > 0, and finite non-zero delta.
	s.mu.Lock()
	corrBeforeCheat := len(s.corrects)
	preCheatPos := s.pos
	s.mu.Unlock()

	cheatPos := mgl32.Vec3{preCheatPos.X(), preCheatPos.Y() + 18.0, preCheatPos.Z()}
	cheatDelta := mgl32.Vec3{0, 18.0, 0}
	cheatFlags := protocol.NewInputFlags(packet.InputFlagCount)
	if err := s.sendAuthInput(cheatPos, cheatDelta, mgl32.Vec2{0, 0}, cheatFlags, nil); err != nil {
		errs = append(errs, fmt.Sprintf("send cheat vector: %v", err))
	}
	s.mu.Lock()
	cheatTick := s.tick
	s.mu.Unlock()

	var corrPkt *packet.CorrectPlayerMovePrediction
	caughtCheat := s.waitFor(2000*time.Millisecond, func() bool {
		if len(s.corrects) > corrBeforeCheat {
			corrPkt = s.corrects[len(s.corrects)-1]
			return true
		}
		return false
	})

	isFiniteVec3 := func(v mgl32.Vec3) bool {
		return !math.IsNaN(float64(v.X())) && !math.IsInf(float64(v.X()), 0) &&
			!math.IsNaN(float64(v.Y())) && !math.IsInf(float64(v.Y()), 0) &&
			!math.IsNaN(float64(v.Z())) && !math.IsInf(float64(v.Z()), 0)
	}

	var corrDeltaMag float64
	if !caughtCheat || corrPkt == nil {
		errs = append(errs, "+18 block fly/teleport cheat did NOT trigger CorrectPlayerMovePrediction")
	} else {
		if !isFiniteVec3(corrPkt.Position) || corrPkt.Position.Y() >= cheatPos.Y()-10.0 {
			errs = append(errs, fmt.Sprintf("CorrectPlayerMovePrediction position %v did not roll back +18 fly hack (cheatY=%.2f)", corrPkt.Position, cheatPos.Y()))
		}
		if corrPkt.Tick == 0 {
			errs = append(errs, "CorrectPlayerMovePrediction returned Tick == 0")
		}
		corrDeltaMag = math.Sqrt(float64(corrPkt.Delta.X()*corrPkt.Delta.X() + corrPkt.Delta.Y()*corrPkt.Delta.Y() + corrPkt.Delta.Z()*corrPkt.Delta.Z()))
		if !isFiniteVec3(corrPkt.Delta) || corrDeltaMag <= 0 {
			errs = append(errs, fmt.Sprintf("CorrectPlayerMovePrediction delta %v must be finite and non-zero", corrPkt.Delta))
		}
	}

	// Restore bot cleanly in arena so subsequent tests/cleanup stay healthy.
	_ = s.teleportBotToArena(0.5, 0.5)

	res.Details = map[string]any{
		"rewind_history_size":     rewindHistory,
		"trim_data_seen":          trimSeen,
		"upgt_creative_seen":      sawCreativeUPGT,
		"upgt_creative_tick":      creativeTick,
		"upgt_survival_seen":      sawSurvivalUPGT,
		"upgt_survival_tick":      survivalTick,
		"soak_ticks":              soakTicks,
		"soak_corrects":           soakCorrects,
		"soak_disconnects":        soakDisconnects,
		"cheat_tick":              cheatTick,
		"cheat_caught":            caughtCheat,
		"cheat_correct_delta_mag": corrDeltaMag,
	}
	if corrPkt != nil {
		res.Details["cheat_correct_pos"] = []float32{corrPkt.Position.X(), corrPkt.Position.Y(), corrPkt.Position.Z()}
		res.Details["cheat_correct_delta"] = []float32{corrPkt.Delta.X(), corrPkt.Delta.Y(), corrPkt.Delta.Z()}
		res.Details["cheat_correct_tick"] = corrPkt.Tick
	}
	res.DurationMs = time.Since(start).Milliseconds()
	res.Passed = len(errs) == 0
	if !res.Passed {
		res.Error = strings.Join(errs, "; ")
	}
	return res
}
