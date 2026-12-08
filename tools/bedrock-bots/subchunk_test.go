package main

import (
	"encoding/binary"
	"testing"

	"github.com/sandertv/gophertunnel/minecraft/protocol"
)

func encodeZigZag32(v int32) []byte {
	u := uint64((uint32(v) << 1) ^ uint32(v>>31))
	var buf [binary.MaxVarintLen32]byte
	n := binary.PutUvarint(buf[:], u)
	return buf[:n]
}

func TestDecodeBedrockSubChunkV9Waterlogged(t *testing.T) {
	// Build a v9 subchunk with 2 layers:
	// Layer 0: single-valued oak_stairs runtime ID 42
	// Layer 1: single-valued water runtime ID 77 (waterlogging!)
	var buf []byte
	buf = append(buf, 9)         // version 9
	buf = append(buf, 2)         // 2 storage layers
	buf = append(buf, byte(252)) // subchunk y = -4
	// Layer 0: bpe=0, runtime=1 -> 0x01
	buf = append(buf, 0x01)
	buf = append(buf, encodeZigZag32(42)...)
	// Layer 1: bpe=0, runtime=1 -> 0x01
	buf = append(buf, 0x01)
	buf = append(buf, encodeZigZag32(77)...)

	dec, err := DecodeBedrockSubChunk(buf)
	if err != nil {
		t.Fatalf("DecodeBedrockSubChunk failed: %v", err)
	}
	if dec.Version != 9 || dec.StorageLayers != 2 || dec.SubChunkIndex != -4 {
		t.Fatalf("unexpected header: %+v", dec)
	}
	if !dec.HasWaterlogging || dec.Layer0PaletteLen != 1 || dec.Layer1PaletteLen != 1 {
		t.Fatalf("expected 2-layer waterlogged subchunk: %+v", dec)
	}
	if dec.DistinctBlocks != 2 {
		t.Fatalf("expected 2 distinct blocks, got %d", dec.DistinctBlocks)
	}
}

func TestNetherNetSegmentationRoundtrip(t *testing.T) {
	big := make([]byte, 25_432)
	for i := range big {
		big[i] = byte(i % 251)
	}
	segs := SegmentNetherNetMessage(big)
	if len(segs) != 3 {
		t.Fatalf("expected 3 segments, got %d", len(segs))
	}
	var r NetherNetReassembler
	for i, seg := range segs {
		out, err := r.Push(seg)
		if err != nil {
			t.Fatalf("segment %d error: %v", i, err)
		}
		if i < len(segs)-1 && out != nil {
			t.Fatalf("unexpected early reassembly at segment %d", i)
		}
		if i == len(segs)-1 {
			if len(out) != len(big) {
				t.Fatalf("length mismatch: got %d want %d", len(out), len(big))
			}
			for j := range big {
				if out[j] != big[j] {
					t.Fatalf("byte mismatch at %d", j)
				}
			}
		}
	}
}

func TestValidateModalFormJSON(t *testing.T) {
	cases := []struct {
		raw      string
		wantType string
		wantResp string
	}{
		{`{"type":"form","title":"Menu","content":"Pick","buttons":[{"text":"Play"}]}`, "form", "0"},
		{`{"type":"modal","title":"Confirm","content":"Go?","button1":"Yes","button2":"No"}`, "modal", "true"},
		{`{"type":"custom_form","title":"Opts","content":[{"type":"toggle","text":"PvP"},{"type":"input","text":"Name"}]}`, "custom_form", `[false,""]`},
	}
	for _, tc := range cases {
		ft, resp, err := ValidateModalFormJSON([]byte(tc.raw))
		if err != nil {
			t.Fatalf("ValidateModalFormJSON(%s) error: %v", tc.raw, err)
		}
		if ft != tc.wantType || resp != tc.wantResp {
			t.Fatalf("got (%q, %q), want (%q, %q)", ft, resp, tc.wantType, tc.wantResp)
		}
	}
}

func TestValidateBedrockSkin(t *testing.T) {
	valid := protocol.Skin{
		SkinID:            "beichen-steve-64",
		SkinImageWidth:    64,
		SkinImageHeight:   64,
		SkinData:          make([]byte, 64*64*4),
		SkinResourcePatch: []byte(`{"geometry":{"default":"geometry.humanoid.custom"}}`),
		SkinGeometry:      []byte(`{"format_version":"1.12.0"}`),
	}
	if err := ValidateBedrockSkin(valid); err != nil {
		t.Fatalf("expected valid skin, got error: %v", err)
	}

	badLen := valid
	badLen.SkinData = make([]byte, 100)
	if err := ValidateBedrockSkin(badLen); err == nil {
		t.Fatalf("expected error for wrong RGBA byte length")
	}

	badGeo := valid
	badGeo.SkinGeometry = []byte(`{not-json`)
	if err := ValidateBedrockSkin(badGeo); err == nil {
		t.Fatalf("expected error for invalid SkinGeometry JSON")
	}
}
