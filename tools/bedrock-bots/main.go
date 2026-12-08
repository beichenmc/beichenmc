package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"strings"
	"time"
)

type SuiteOutput struct {
	Target      string           `json:"target"`
	Transport   string           `json:"transport"`
	Timestamp   string           `json:"timestamp"`
	WireSummary *WireSummary     `json:"wire_summary,omitempty"`
	DiffReport  *DiffReport      `json:"diff_report,omitempty"`
	Scenarios   []ScenarioResult `json:"scenarios"`
	AllPassed   bool             `json:"all_passed"`
}

func main() {
	host := flag.String("host", "127.0.0.1", "Target Bedrock server host")
	port := flag.Int("port", 19132, "Target Bedrock server UDP/signaling port")
	transport := flag.String("transport", "raknet", "Transport: raknet or nethernet")
	version := flag.String("version", "", "Optional Bedrock version override (e.g. 1.26.66)")
	protoID := flag.Int("protocol", 0, "Optional Bedrock protocol integer override")
	name := flag.String("name", "BeichenBot", "Bot display name")
	scenario := flag.String("scenario", "all", "Scenario(s): all,ping,join,chunks,movement,chat_cmd,blocks,inventory,combat,forms,skins,hud,dimension,worldborder,bds_diff,bench")
	outPath := flag.String("out", "", "Optional JSON output file path")
	diffPath := flag.String("diff", "", "Optional BDS baseline WireSummary JSON path for bds_diff comparison")
	timeoutSec := flag.Int("timeout", 20, "Connection timeout in seconds")
	bots := flag.Int("bots", 25, "Bot count for bench scenario")
	durationSec := flag.Int("duration", 15, "Duration in seconds for bench scenario")
	verifyPackets := flag.String("verify-packets", "", "Path to JSON array of WirePacketCase to verify against gophertunnel decoders")
	emitC2SVectors := flag.Bool("emit-c2s-vectors", false, "Emit protocol 2225 C2S wire vectors JSON using gophertunnel Marshal")
	gameplaySuite := flag.Bool("gameplay-suite", false, "Run semantic E2E gameplay suite (T1..T7) against a live server")
	testsFilter := flag.String("tests", "", "Optional comma-separated gameplay suite test IDs (e.g. T1,T2,T3,T4,T5,T6,T7)")
	rconHost := flag.String("rcon-host", "", "RCON host for --gameplay-suite (defaults to --host)")
	rconPort := flag.Int("rcon-port", 0, "RCON port for --gameplay-suite")
	rconPass := flag.String("rcon-pass", "", "RCON password for --gameplay-suite")
	javaCtrl := flag.String("java-ctrl", "", "Optional local Java 26.3 bot control HTTP URL for T7 crossplay")
	peerName := flag.String("peer-name", "DualJava", "Expected Java 26.3 peer username for T7 crossplay")
	flag.Parse()

	if *gameplaySuite {
		var testList []string
		if strings.TrimSpace(*testsFilter) != "" {
			testList = []string{*testsFilter}
		}
		gcfg := GameplaySuiteConfig{
			Host:       *host,
			Port:       *port,
			Transport:  strings.ToLower(*transport),
			Version:    *version,
			ProtocolID: int32(*protoID),
			Username:   *name,
			Timeout:    time.Duration(*timeoutSec) * time.Second,
			RCONHost:   *rconHost,
			RCONPort:   *rconPort,
			RCONPass:   *rconPass,
			JavaCtrl:   *javaCtrl,
			PeerName:   *peerName,
			Tests:      testList,
		}
		rep := RunGameplaySuite(gcfg)
		enc, _ := json.MarshalIndent(rep, "", "  ")
		fmt.Println(string(enc))
		if *outPath != "" {
			_ = os.WriteFile(*outPath, enc, 0o644)
		}
		if !rep.AllPassed {
			os.Exit(1)
		}
		return
	}

	if *emitC2SVectors {
		vecs := EmitC2SVectors()
		enc, _ := json.MarshalIndent(vecs, "", "  ")
		if *outPath != "" {
			_ = os.WriteFile(*outPath, enc, 0o644)
		} else {
			fmt.Println(string(enc))
		}
		return
	}

	if *verifyPackets != "" {
		rep, err := runVerifyPacketsFile(*verifyPackets)
		if err != nil {
			fmt.Fprintf(os.Stderr, "verify-packets error: %v\n", err)
			os.Exit(1)
		}
		enc, _ := json.MarshalIndent(rep, "", "  ")
		fmt.Println(string(enc))
		if !rep.AllPassed {
			os.Exit(1)
		}
		return
	}

	cfg := RunConfig{
		Host:       *host,
		Port:       *port,
		Transport:  strings.ToLower(*transport),
		Version:    *version,
		ProtocolID: int32(*protoID),
		Username:   *name,
		Timeout:    time.Duration(*timeoutSec) * time.Second,
		DiffPath:   *diffPath,
		Bots:       *bots,
		Duration:   time.Duration(*durationSec) * time.Second,
	}

	requested := parseScenarios(*scenario)
	out := SuiteOutput{
		Target:    cfg.Addr(),
		Transport: cfg.Transport,
		Timestamp: time.Now().UTC().Format(time.RFC3339),
		AllPassed: true,
	}

	// Standalone bench mode.
	if len(requested) == 1 && requested[0] == "bench" {
		res := runBench(cfg)
		out.Scenarios = append(out.Scenarios, res)
		out.AllPassed = res.Passed
		emitOutput(out, *outPath)
		if !out.AllPassed {
			os.Exit(1)
		}
		return
	}

	var pingMOTD string
	var pingProto int
	var pingVer string

	if contains(requested, "ping") || contains(requested, "bds_diff") {
		res, motd, pNum, pVer := runPing(cfg)
		pingMOTD, pingProto, pingVer = motd, pNum, pVer
		if contains(requested, "ping") {
			out.Scenarios = append(out.Scenarios, res)
			if !res.Passed {
				out.AllPassed = false
			}
		}
	}

	needsConn := false
	for _, s := range requested {
		if s != "ping" {
			needsConn = true
			break
		}
	}

	if needsConn {
		conn, summary, err := connectAndSpawn(cfg)
		if summary != nil {
			summary.PingMOTD = pingMOTD
			summary.PingProtocol = pingProto
			summary.PingVersion = pingVer
			out.WireSummary = summary
		}
		if err != nil {
			out.AllPassed = false
			out.Scenarios = append(out.Scenarios, ScenarioResult{
				Name:   "join",
				Passed: false,
				Error:  err.Error(),
			})
		} else {
			defer conn.Close()
			for _, s := range requested {
				var res ScenarioResult
				switch s {
				case "ping":
					continue
				case "join":
					res = runJoin(conn, summary)
				case "chunks":
					res = runChunks(conn, summary)
				case "movement":
					res = runMovement(conn)
				case "chat_cmd":
					res = runChatCmd(conn)
				case "blocks":
					res = runBlocks(conn)
				case "inventory":
					res = runInventory(conn)
				case "combat":
					res = runCombat(conn)
				case "forms":
					res = runForms(conn)
				case "skins":
					res = runSkins(conn)
				case "hud":
					res = runHud(conn)
				case "dimension":
					res = runDimension(conn)
				case "worldborder":
					res = runWorldBorder(conn)
				case "bds_diff":
					res = ScenarioResult{
						Name:   "bds_diff",
						Passed: summary.LoginSucceeded && summary.StartGame != nil,
						Details: map[string]any{
							"ping_protocol": summary.PingProtocol,
							"ping_version":  summary.PingVersion,
							"item_count":    summary.ItemRegistryCount,
							"biome_bytes":   summary.BiomeDefBytes,
							"chunks":        summary.ChunksReceived,
							"subchunk_vers": summary.SubChunkVersions,
						},
					}
					if cfg.DiffPath != "" {
						base, berr := loadWireSummary(cfg.DiffPath)
						if berr != nil {
							res.Passed = false
							res.Error = fmt.Sprintf("load baseline: %v", berr)
						} else {
							rep := CompareWireSummary(base, *summary)
							out.DiffReport = &rep
							res.Passed = rep.Passed
							res.Details["deltas"] = rep.Deltas
							if !rep.Passed {
								res.Error = fmt.Sprintf("%d wire deltas vs BDS baseline", len(rep.Deltas))
							}
						}
					}
				default:
					res = ScenarioResult{
						Name:   s,
						Passed: false,
						Error:  "unknown scenario",
					}
				}
				out.Scenarios = append(out.Scenarios, res)
				if !res.Passed {
					out.AllPassed = false
				}
			}
		}
	}

	emitOutput(out, *outPath)
	if !out.AllPassed {
		os.Exit(1)
	}
}

func parseScenarios(raw string) []string {
	allList := []string{"ping", "join", "chunks", "movement", "chat_cmd", "blocks", "inventory", "combat", "forms", "skins", "hud", "dimension", "worldborder"}
	raw = strings.TrimSpace(strings.ToLower(raw))
	if raw == "" || raw == "all" {
		return allList
	}
	parts := strings.Split(raw, ",")
	seen := map[string]struct{}{}
	var out []string
	add := func(name string) {
		if _, ok := seen[name]; !ok {
			seen[name] = struct{}{}
			out = append(out, name)
		}
	}
	for _, p := range parts {
		t := strings.TrimSpace(p)
		if t == "" {
			continue
		}
		if t == "all" {
			for _, a := range allList {
				add(a)
			}
		} else {
			add(t)
		}
	}
	return out
}

func contains(list []string, target string) bool {
	for _, s := range list {
		if s == target {
			return true
		}
	}
	return false
}

func emitOutput(out SuiteOutput, outPath string) {
	enc, _ := json.MarshalIndent(out, "", "  ")
	fmt.Println(string(enc))
	if outPath != "" {
		if out.WireSummary != nil && strings.HasSuffix(outPath, ".wire.json") {
			wenc, _ := json.MarshalIndent(out.WireSummary, "", "  ")
			_ = os.WriteFile(outPath, wenc, 0o644)
		} else {
			_ = os.WriteFile(outPath, enc, 0o644)
		}
	}
}
