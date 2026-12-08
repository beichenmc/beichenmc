package main

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"math"
)

// DecodedSubChunk summarizes a parsed Bedrock v9 (or v8) subchunk payload.
type DecodedSubChunk struct {
	Version          byte
	StorageLayers    int
	SubChunkIndex    int8
	Layer0PaletteLen int
	Layer1PaletteLen int
	HasWaterlogging  bool
	DistinctBlocks   int
	SampleRuntimeIDs []int32
	BytesConsumed    int
}

// DecodeBedrockSubChunk parses a single Bedrock v8/v9 subchunk binary payload
// (Layer 0 blocks + optional Layer 1 waterlogging paletted storages).
func DecodeBedrockSubChunk(data []byte) (DecodedSubChunk, error) {
	if len(data) < 3 {
		return DecodedSubChunk{}, errors.New("subchunk too short")
	}
	pos := 0
	ver := data[pos]
	pos++
	if ver != 8 && ver != 9 {
		return DecodedSubChunk{}, fmt.Errorf("unsupported subchunk version %d", ver)
	}
	layers := int(data[pos])
	pos++
	var subIdx int8
	if ver == 9 {
		subIdx = int8(data[pos])
		pos++
	}

	out := DecodedSubChunk{
		Version:       ver,
		StorageLayers: layers,
		SubChunkIndex: subIdx,
	}
	distinct := map[int32]struct{}{}

	for layer := 0; layer < layers; layer++ {
		palette, nextPos, err := decodePalettedStorage(data, pos)
		if err != nil {
			return out, fmt.Errorf("layer %d: %w", layer, err)
		}
		pos = nextPos
		if layer == 0 {
			out.Layer0PaletteLen = len(palette)
		} else if layer == 1 {
			out.Layer1PaletteLen = len(palette)
			if len(palette) > 0 {
				out.HasWaterlogging = true
			}
		}
		for _, id := range palette {
			distinct[id] = struct{}{}
			if len(out.SampleRuntimeIDs) < 8 {
				out.SampleRuntimeIDs = append(out.SampleRuntimeIDs, id)
			}
		}
	}

	out.DistinctBlocks = len(distinct)
	out.BytesConsumed = pos
	return out, nil
}

func decodePalettedStorage(data []byte, pos int) ([]int32, int, error) {
	if pos >= len(data) {
		return nil, pos, errors.New("truncated paletted storage header")
	}
	header := data[pos]
	pos++
	isRuntime := (header & 1) != 0
	bpe := int(header >> 1)

	if !isRuntime {
		return nil, pos, errors.New("persistent (NBT) palette not supported in network subchunk")
	}

	// Single-valued palette (bpe == 0): no word array, just 1 ZigZag VarInt32 runtime ID.
	if bpe == 0 {
		val, nextPos, err := readZigZagVarInt32(data, pos)
		if err != nil {
			return nil, pos, err
		}
		return []int32{val}, nextPos, nil
	}
	if bpe > 16 {
		return nil, pos, fmt.Errorf("invalid bits-per-entry %d", bpe)
	}

	blocksPerWord := 32 / bpe
	wordCount := int(math.Ceil(4096.0 / float64(blocksPerWord)))
	wordBytes := wordCount * 4
	if pos+wordBytes > len(data) {
		return nil, pos, fmt.Errorf("truncated word array: need %d bytes, have %d", wordBytes, len(data)-pos)
	}
	pos += wordBytes

	paletteLen, nextPos, err := readZigZagVarInt32(data, pos)
	if err != nil {
		return nil, pos, err
	}
	pos = nextPos
	if paletteLen < 0 || paletteLen > 4096 {
		return nil, pos, fmt.Errorf("invalid palette length %d", paletteLen)
	}

	palette := make([]int32, 0, paletteLen)
	for i := int32(0); i < paletteLen; i++ {
		val, np, err := readZigZagVarInt32(data, pos)
		if err != nil {
			return nil, pos, err
		}
		pos = np
		palette = append(palette, val)
	}
	return palette, pos, nil
}

func readZigZagVarInt32(data []byte, pos int) (int32, int, error) {
	u, n := binary.Uvarint(data[pos:])
	if n <= 0 {
		return 0, pos, errors.New("invalid varint32")
	}
	v := int32((u >> 1) ^ -(u & 1))
	return v, pos + n, nil
}

// ValidateModalFormJSON checks that a Bedrock ModalFormRequest payload is a
// valid Bedrock form JSON (`form`, `modal`, or `custom_form`) and returns a
// valid typed JSON response string.
func ValidateModalFormJSON(raw []byte) (formType string, responseJSON string, err error) {
	var doc map[string]any
	if err := json.Unmarshal(raw, &doc); err != nil {
		return "", "", fmt.Errorf("invalid JSON: %w", err)
	}
	t, _ := doc["type"].(string)
	if _, ok := doc["title"].(string); !ok {
		return t, "", errors.New("missing string field 'title'")
	}
	switch t {
	case "form":
		if _, ok := doc["buttons"].([]any); !ok {
			return t, "", errors.New("simple form missing 'buttons' array")
		}
		return t, "0", nil
	case "modal":
		if _, ok := doc["button1"].(string); !ok {
			return t, "", errors.New("modal form missing 'button1'")
		}
		if _, ok := doc["button2"].(string); !ok {
			return t, "", errors.New("modal form missing 'button2'")
		}
		return t, "true", nil
	case "custom_form":
		content, ok := doc["content"].([]any)
		if !ok {
			return t, "", errors.New("custom_form missing 'content' array")
		}
		// Build a typed default response array matching content length.
		vals := make([]any, len(content))
		for i, elem := range content {
			m, _ := elem.(map[string]any)
			switch m["type"] {
			case "toggle":
				vals[i] = false
			case "slider", "step_slider", "dropdown":
				vals[i] = 0
			case "input":
				vals[i] = ""
			default:
				vals[i] = nil
			}
		}
		enc, _ := json.Marshal(vals)
		return t, string(enc), nil
	default:
		return t, "", fmt.Errorf("unknown Bedrock form type %q", t)
	}
}
