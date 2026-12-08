package main

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"sync"
	"time"
)

const (
	rconPacketAuth     int32 = 3
	rconPacketExecCmd  int32 = 2
	rconPacketResponse int32 = 0
)

// RCONClient is a minimal synchronous Source-RCON TCP client for deterministic
// E2E harness setup (setblock, fill, give, summon, kill, tp, item replace).
type RCONClient struct {
	conn    net.Conn
	timeout time.Duration
	mu      sync.Mutex
	nextID  int32
}

// DialRCON connects and authenticates against a Source-RCON endpoint.
func DialRCON(addr, password string, timeout time.Duration) (*RCONClient, error) {
	if timeout <= 0 {
		timeout = 5 * time.Second
	}
	conn, err := net.DialTimeout("tcp", addr, timeout)
	if err != nil {
		return nil, fmt.Errorf("rcon dial %s: %w", addr, err)
	}
	c := &RCONClient{
		conn:    conn,
		timeout: timeout,
		nextID:  1,
	}
	if err := c.auth(password); err != nil {
		_ = conn.Close()
		return nil, err
	}
	return c, nil
}

func (c *RCONClient) auth(password string) error {
	if err := c.conn.SetDeadline(time.Now().Add(c.timeout)); err != nil {
		return err
	}
	defer func() { _ = c.conn.SetDeadline(time.Time{}) }()

	authID := int32(0)
	if err := c.writeFrame(authID, rconPacketAuth, password); err != nil {
		return fmt.Errorf("rcon auth write: %w", err)
	}
	// Vanilla/Paper/BeichenMC may send a type-0 response before the type-2 auth response.
	for i := 0; i < 4; i++ {
		id, ptype, _, err := c.readFrame()
		if err != nil {
			return fmt.Errorf("rcon auth read: %w", err)
		}
		if id == -1 {
			return errors.New("rcon auth failed: bad password")
		}
		if ptype == rconPacketExecCmd || id == authID {
			return nil
		}
	}
	return errors.New("rcon auth: no auth response received")
}

// Cmd executes a single RCON command and returns its response body.
func (c *RCONClient) Cmd(command string) (string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()

	if c.conn == nil {
		return "", errors.New("rcon connection closed")
	}
	if err := c.conn.SetDeadline(time.Now().Add(c.timeout)); err != nil {
		return "", err
	}
	defer func() { _ = c.conn.SetDeadline(time.Time{}) }()

	reqID := c.nextID
	c.nextID++
	if err := c.writeFrame(reqID, rconPacketExecCmd, command); err != nil {
		return "", fmt.Errorf("rcon cmd write %q: %w", command, err)
	}
	for i := 0; i < 8; i++ {
		id, ptype, body, err := c.readFrame()
		if err != nil {
			return "", fmt.Errorf("rcon cmd read %q: %w", command, err)
		}
		if id == reqID && (ptype == rconPacketResponse || ptype == rconPacketExecCmd) {
			return body, nil
		}
	}
	return "", fmt.Errorf("rcon cmd %q: matching response id %d not received", command, reqID)
}

func (c *RCONClient) writeFrame(id, ptype int32, body string) error {
	payload := []byte(body)
	length := int32(10 + len(payload))
	buf := make([]byte, 4+length)
	binary.LittleEndian.PutUint32(buf[0:4], uint32(length))
	binary.LittleEndian.PutUint32(buf[4:8], uint32(id))
	binary.LittleEndian.PutUint32(buf[8:12], uint32(ptype))
	copy(buf[12:], payload)
	// Trailing two null bytes already zeroed.
	_, err := c.conn.Write(buf)
	return err
}

func (c *RCONClient) readFrame() (int32, int32, string, error) {
	var lenBuf [4]byte
	if _, err := io.ReadFull(c.conn, lenBuf[:]); err != nil {
		return 0, 0, "", err
	}
	length := int32(binary.LittleEndian.Uint32(lenBuf[:]))
	if length < 10 || length > 1024*1024 {
		return 0, 0, "", fmt.Errorf("invalid rcon frame length: %d", length)
	}
	frame := make([]byte, length)
	if _, err := io.ReadFull(c.conn, frame); err != nil {
		return 0, 0, "", err
	}
	id := int32(binary.LittleEndian.Uint32(frame[0:4]))
	ptype := int32(binary.LittleEndian.Uint32(frame[4:8]))
	bodyEnd := len(frame)
	if bodyEnd >= 10 {
		bodyEnd -= 2
	}
	body := string(frame[8:bodyEnd])
	return id, ptype, body, nil
}

// Close closes the underlying TCP connection.
func (c *RCONClient) Close() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.conn == nil {
		return nil
	}
	err := c.conn.Close()
	c.conn = nil
	return err
}
