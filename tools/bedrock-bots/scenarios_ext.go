package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// ValidateBedrockSkin verifies that a Bedrock protocol.Skin entry carries valid
// RGBA dimensions, matching pixel buffer length, and valid JSON geometry/patch.
func ValidateBedrockSkin(s protocol.Skin) error {
	if strings.TrimSpace(s.SkinID) == "" {
		return errors.New("empty SkinID")
	}
	if s.SkinImageWidth == 0 || s.SkinImageHeight == 0 {
		return fmt.Errorf("zero skin dimensions %dx%d", s.SkinImageWidth, s.SkinImageHeight)
	}
	wantBytes := int(s.SkinImageWidth) * int(s.SkinImageHeight) * 4
	if len(s.SkinData) != wantBytes {
		return fmt.Errorf("skin RGBA byte length %d != %dx%dx4 (%d)",
			len(s.SkinData), s.SkinImageWidth, s.SkinImageHeight, wantBytes)
	}
	if len(s.SkinResourcePatch) > 0 {
		var tmp any
		if err := json.Unmarshal(s.SkinResourcePatch, &tmp); err != nil {
			return fmt.Errorf("invalid SkinResourcePatch JSON: %w", err)
		}
	}
	if len(s.SkinGeometry) > 0 {
		var tmp any
		if err := json.Unmarshal(s.SkinGeometry, &tmp); err != nil {
			return fmt.Errorf("invalid SkinGeometry JSON: %w", err)
		}
	}
	return nil
}

// runSkins observes PlayerList and AddPlayer packets and validates every added
// player's RGBA skin data and geometry JSON.
func runSkins(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	entriesSeen := 0
	validSkins := 0
	addPlayers := 0
	var skinErrors []string
	var usernames []string

	_ = conn.SetReadDeadline(time.Now().Add(1200 * time.Millisecond))
	for i := 0; i < 48; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.PlayerList:
			for _, ent := range p.Entries {
				if ent.ActionType != 0 { // 0 = Add, 1 = Remove
					continue
				}
				entriesSeen++
				usernames = append(usernames, ent.Username)
				if verr := ValidateBedrockSkin(ent.Skin); verr == nil {
					validSkins++
				} else {
					skinErrors = append(skinErrors, fmt.Sprintf("%s: %v", ent.Username, verr))
				}
			}
		case *packet.AddPlayer:
			addPlayers++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "skins",
		Passed:     len(skinErrors) == 0,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"player_list_entries": entriesSeen,
			"valid_skins":         validSkins,
			"add_players_seen":    addPlayers,
			"usernames":           usernames,
			"skin_errors":         skinErrors,
		},
	}
	if !res.Passed {
		res.Error = strings.Join(skinErrors, "; ")
	}
	return res
}

// runHud observes scoreboard, bossbar, title, and actionbar/system text packets.
func runHud(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	objectives := 0
	scores := 0
	bossEvents := 0
	titles := 0
	actionbars := 0
	systemTexts := 0
	lastObjective := ""
	lastTitle := ""

	_ = conn.SetReadDeadline(time.Now().Add(1200 * time.Millisecond))
	for i := 0; i < 48; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.SetDisplayObjective:
			objectives++
			lastObjective = p.ObjectiveName
		case *packet.SetScore:
			scores += len(p.Entries)
		case *packet.BossEvent:
			bossEvents++
		case *packet.SetTitle:
			titles++
			if p.Text != "" {
				lastTitle = p.Text
			}
		case *packet.Text:
			switch p.TextType {
			case packet.TextTypeJukeboxPopup, packet.TextTypeTip, packet.TextTypePopup:
				actionbars++
			case packet.TextTypeSystem, packet.TextTypeRaw, packet.TextTypeTranslation:
				systemTexts++
			}
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	return ScenarioResult{
		Name:       "hud",
		Passed:     true,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"objectives":     objectives,
			"scores":         scores,
			"boss_events":    bossEvents,
			"titles":         titles,
			"actionbars":     actionbars,
			"system_texts":   systemTexts,
			"last_objective": lastObjective,
			"last_title":     lastTitle,
		},
	}
}

// runDimension listens for ChangeDimension packets, replies with
// PlayerAction(PlayerActionDimensionChangeDone), and verifies clean transitions.
func runDimension(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	gd := conn.GameData()
	changes := 0
	acksSent := 0
	dimensions := []int32{}
	kicked := false

	_ = conn.SetReadDeadline(time.Now().Add(1200 * time.Millisecond))
	for i := 0; i < 32; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch p := pk.(type) {
		case *packet.ChangeDimension:
			changes++
			dimensions = append(dimensions, p.Dimension)
			ack := &packet.PlayerAction{
				EntityRuntimeID: gd.EntityRuntimeID,
				ActionType:      protocol.PlayerActionDimensionChangeDone,
			}
			if werr := conn.WritePacket(ack); werr == nil {
				acksSent++
			}
		case *packet.Disconnect:
			kicked = true
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	res := ScenarioResult{
		Name:       "dimension",
		Passed:     !kicked && acksSent == changes,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"dimension_changes": changes,
			"acks_sent":         acksSent,
			"dimensions":        dimensions,
			"kicked":            kicked,
		},
	}
	if !res.Passed {
		res.Error = "dimension transition failed or disconnected"
	}
	return res
}

// runWorldBorder observes border particle/event/warning packets near the worldborder.
func runWorldBorder(conn *minecraft.Conn) ScenarioResult {
	start := time.Now()
	particles := 0
	levelEvents := 0
	warnings := 0

	_ = conn.SetReadDeadline(time.Now().Add(1000 * time.Millisecond))
	for i := 0; i < 48; i++ {
		pk, err := conn.ReadPacket()
		if err != nil {
			break
		}
		switch pk.(type) {
		case *packet.SpawnParticleEffect:
			particles++
		case *packet.LevelEvent:
			levelEvents++
		case *packet.SetTitle, *packet.Text:
			warnings++
		}
	}
	_ = conn.SetReadDeadline(time.Time{})

	return ScenarioResult{
		Name:       "worldborder",
		Passed:     true,
		DurationMs: time.Since(start).Milliseconds(),
		Details: map[string]any{
			"particle_effects": particles,
			"level_events":     levelEvents,
			"warnings":         warnings,
		},
	}
}
