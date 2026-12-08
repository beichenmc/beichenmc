package main

import (
	"github.com/sandertv/gophertunnel/minecraft"
	"github.com/sandertv/gophertunnel/minecraft/protocol"
	"github.com/sandertv/gophertunnel/minecraft/protocol/packet"
)

// OverrideProtocol wraps minecraft.DefaultProtocol so we can target a specific
// protocol version integer or game version string when probing servers.
type OverrideProtocol struct {
	base    minecraft.Protocol
	protoID int32
	ver     string
}

func NewOverrideProtocol(protoID int32, ver string) minecraft.Protocol {
	base := minecraft.DefaultProtocol
	if protoID <= 0 {
		protoID = base.ID()
	}
	if ver == "" {
		ver = base.Ver()
	}
	return OverrideProtocol{
		base:    base,
		protoID: protoID,
		ver:     ver,
	}
}

func (p OverrideProtocol) ID() int32 {
	return p.protoID
}

func (p OverrideProtocol) Ver() string {
	return p.ver
}

func (p OverrideProtocol) Packets(listener bool) packet.Pool {
	return p.base.Packets(listener)
}

func (p OverrideProtocol) NewReader(r minecraft.ByteReader, shieldID int32, enableLimits bool) protocol.IO {
	return p.base.NewReader(r, shieldID, enableLimits)
}

func (p OverrideProtocol) NewWriter(w minecraft.ByteWriter, shieldID int32) protocol.IO {
	return p.base.NewWriter(w, shieldID)
}

func (p OverrideProtocol) ConvertToLatest(pk packet.Packet, conn *minecraft.Conn) []packet.Packet {
	return p.base.ConvertToLatest(pk, conn)
}

func (p OverrideProtocol) ConvertFromLatest(pk packet.Packet, conn *minecraft.Conn) []packet.Packet {
	return p.base.ConvertFromLatest(pk, conn)
}
