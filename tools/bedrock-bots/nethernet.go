package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/pion/webrtc/v4"
	"github.com/sandertv/gophertunnel/minecraft"
)

const maxNetherNetSegmentPayload = 10_000

// BuiltinNetherNetNetwork implements minecraft.Network over WebRTC DataChannels
// negotiated via BeichenMC's built-in HTTP signaling endpoints (`GET /status`
// and `POST /signal` with `CONNECTREQUEST` / `CONNECTRESPONSE`).
type BuiltinNetherNetNetwork struct {
	HTTPClient *http.Client
}

func (n BuiltinNetherNetNetwork) httpClient() *http.Client {
	if n.HTTPClient != nil {
		return n.HTTPClient
	}
	return &http.Client{Timeout: 10 * time.Second}
}

func (n BuiltinNetherNetNetwork) PingContext(ctx context.Context, address string) ([]byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, "http://"+address+"/status", nil)
	if err != nil {
		return nil, err
	}
	resp, err := n.httpClient().Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	body, err := io.ReadAll(io.LimitReader(resp.Body, 64*1024))
	if err != nil {
		return nil, err
	}
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("nethernet /status HTTP %d: %s", resp.StatusCode, string(body))
	}
	// If JSON with "motd" field, extract it; otherwise return raw body.
	var meta struct {
		MOTD string `json:"motd"`
	}
	if json.Unmarshal(body, &meta) == nil && meta.MOTD != "" {
		return []byte(meta.MOTD), nil
	}
	return bytes.TrimSpace(body), nil
}

func (n BuiltinNetherNetNetwork) DialContext(ctx context.Context, address string) (net.Conn, error) {
	se := webrtc.SettingEngine{}
	se.SetIncludeLoopbackCandidate(true)
	pc, err := webrtc.NewAPI(webrtc.WithSettingEngine(se)).NewPeerConnection(webrtc.Configuration{})
	if err != nil {
		return nil, fmt.Errorf("create webrtc peer connection: %w", err)
	}

	ordered := true
	reliableDC, err := pc.CreateDataChannel("ReliableDataChannel", &webrtc.DataChannelInit{
		Ordered: &ordered,
	})
	if err != nil {
		_ = pc.Close()
		return nil, fmt.Errorf("create ReliableDataChannel: %w", err)
	}

	unordered := false
	zeroRetransmits := uint16(0)
	_, _ = pc.CreateDataChannel("UnreliableDataChannel", &webrtc.DataChannelInit{
		Ordered:        &unordered,
		MaxRetransmits: &zeroRetransmits,
	})

	conn := newNetherNetConn(pc, reliableDC, address)

	offer, err := pc.CreateOffer(nil)
	if err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("create SDP offer: %w", err)
	}
	gatherComplete := webrtc.GatheringCompletePromise(pc)
	if err := pc.SetLocalDescription(offer); err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("set local description: %w", err)
	}
	select {
	case <-gatherComplete:
	case <-ctx.Done():
		_ = conn.Close()
		return nil, ctx.Err()
	}

	localSDP := pc.LocalDescription().SDP
	connID := randomUint64()
	signalBody := fmt.Sprintf("CONNECTREQUEST %d %s", connID, localSDP)

	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://"+address+"/signal", strings.NewReader(signalBody))
	if err != nil {
		_ = conn.Close()
		return nil, err
	}
	req.Header.Set("Content-Type", "text/plain; charset=utf-8")

	resp, err := n.httpClient().Do(req)
	if err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("POST /signal: %w", err)
	}
	respBytes, readErr := io.ReadAll(io.LimitReader(resp.Body, 128*1024))
	_ = resp.Body.Close()
	if readErr != nil {
		_ = conn.Close()
		return nil, readErr
	}
	if resp.StatusCode != http.StatusOK {
		_ = conn.Close()
		return nil, fmt.Errorf("POST /signal HTTP %d: %s", resp.StatusCode, string(respBytes))
	}

	answerSDP, err := parseConnectResponse(string(respBytes), connID)
	if err != nil {
		_ = conn.Close()
		return nil, err
	}

	if err := pc.SetRemoteDescription(webrtc.SessionDescription{
		Type: webrtc.SDPTypeAnswer,
		SDP:  answerSDP,
	}); err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("set remote SDP answer: %w (len=%d sdp=%q)", err, len(answerSDP), answerSDP)
	}

	select {
	case <-conn.openCh:
		return conn, nil
	case <-conn.closedCh:
		return nil, errors.New("nethernet datachannel closed before opening")
	case <-ctx.Done():
		_ = conn.Close()
		return nil, ctx.Err()
	}
}

func (n BuiltinNetherNetNetwork) Listen(_ string) (minecraft.NetworkListener, error) {
	return nil, errors.New("BuiltinNetherNetNetwork is client-only")
}

func parseConnectResponse(raw string, expectedConnID uint64) (string, error) {
	trimmed := strings.TrimSpace(raw)
	parts := strings.SplitN(trimmed, " ", 3)
	if len(parts) < 3 || parts[0] != "CONNECTRESPONSE" {
		return "", fmt.Errorf("unexpected signaling response: %q", trimmed)
	}
	if parts[1] != fmt.Sprintf("%d", expectedConnID) {
		return "", fmt.Errorf("signaling conn_id mismatch: got %s want %d", parts[1], expectedConnID)
	}
	sdp := strings.ReplaceAll(strings.ReplaceAll(parts[2], "\r\n", "\n"), "\n", "\r\n")
	if !strings.HasSuffix(sdp, "\r\n") {
		sdp += "\r\n"
	}
	return sdp, nil
}

func randomUint64() uint64 {
	var b [8]byte
	_, _ = rand.Read(b[:])
	return binary.LittleEndian.Uint64(b[:]) | 1
}

// SegmentNetherNetMessage splits a Bedrock payload into NetherNet frames
// prefixed with [remaining_segments: u8].
func SegmentNetherNetMessage(payload []byte) [][]byte {
	if len(payload) == 0 {
		return [][]byte{{0}}
	}
	count := (len(payload) + maxNetherNetSegmentPayload - 1) / maxNetherNetSegmentPayload
	segs := make([][]byte, 0, count)
	for i := 0; i < count; i++ {
		start := i * maxNetherNetSegmentPayload
		end := start + maxNetherNetSegmentPayload
		if end > len(payload) {
			end = len(payload)
		}
		rem := byte(count - 1 - i)
		frame := make([]byte, 1+(end-start))
		frame[0] = rem
		copy(frame[1:], payload[start:end])
		segs = append(segs, frame)
	}
	return segs
}

// NetherNetReassembler reassembles incoming segmented NetherNet DataChannel frames.
type NetherNetReassembler struct {
	buf      []byte
	expected int
}

func (r *NetherNetReassembler) Push(frame []byte) ([]byte, error) {
	if len(frame) == 0 {
		return nil, errors.New("empty nethernet segment")
	}
	rem := int(frame[0])
	if len(r.buf) == 0 {
		r.expected = rem
	} else if rem != r.expected-1 {
		r.buf = r.buf[:0]
		return nil, fmt.Errorf("out-of-order nethernet segment: got rem=%d want %d", rem, r.expected-1)
	} else {
		r.expected = rem
	}
	r.buf = append(r.buf, frame[1:]...)
	if rem == 0 {
		out := append([]byte(nil), r.buf...)
		r.buf = r.buf[:0]
		r.expected = 0
		return out, nil
	}
	return nil, nil
}

type netherNetConn struct {
	pc       *webrtc.PeerConnection
	dc       *webrtc.DataChannel
	remote   string
	openCh   chan struct{}
	closedCh chan struct{}
	recvCh   chan []byte

	closeOnce sync.Once
	reasm     NetherNetReassembler
	readDead  time.Time
	mu        sync.Mutex
}

func newNetherNetConn(pc *webrtc.PeerConnection, dc *webrtc.DataChannel, remote string) *netherNetConn {
	c := &netherNetConn{
		pc:       pc,
		dc:       dc,
		remote:   remote,
		openCh:   make(chan struct{}),
		closedCh: make(chan struct{}),
		recvCh:   make(chan []byte, 256),
	}
	dc.OnOpen(func() {
		select {
		case <-c.openCh:
		default:
			close(c.openCh)
		}
	})
	dc.OnClose(func() {
		_ = c.Close()
	})
	dc.OnMessage(func(msg webrtc.DataChannelMessage) {
		full, err := c.reasm.Push(msg.Data)
		if err != nil || full == nil {
			return
		}
		select {
		case c.recvCh <- full:
		case <-c.closedCh:
		}
	})
	return c
}

func (c *netherNetConn) Read(b []byte) (int, error) {
	c.mu.Lock()
	dl := c.readDead
	c.mu.Unlock()

	var timer *time.Timer
	var timeoutCh <-chan time.Time
	if !dl.IsZero() {
		d := time.Until(dl)
		if d <= 0 {
			return 0, osTimeoutError{}
		}
		timer = time.NewTimer(d)
		defer timer.Stop()
		timeoutCh = timer.C
	}

	select {
	case msg := <-c.recvCh:
		n := copy(b, msg)
		return n, nil
	case <-timeoutCh:
		return 0, osTimeoutError{}
	case <-c.closedCh:
		return 0, io.EOF
	}
}

func (c *netherNetConn) Write(b []byte) (int, error) {
	select {
	case <-c.closedCh:
		return 0, net.ErrClosed
	default:
	}
	for _, seg := range SegmentNetherNetMessage(b) {
		if err := c.dc.Send(seg); err != nil {
			return 0, err
		}
	}
	return len(b), nil
}

func (c *netherNetConn) Close() error {
	c.closeOnce.Do(func() {
		close(c.closedCh)
		_ = c.dc.Close()
		_ = c.pc.Close()
	})
	return nil
}

func (c *netherNetConn) LocalAddr() net.Addr  { return dummyAddr("nethernet-local") }
func (c *netherNetConn) RemoteAddr() net.Addr { return dummyAddr(c.remote) }

func (c *netherNetConn) SetDeadline(t time.Time) error {
	return c.SetReadDeadline(t)
}
func (c *netherNetConn) SetReadDeadline(t time.Time) error {
	c.mu.Lock()
	c.readDead = t
	c.mu.Unlock()
	return nil
}
func (c *netherNetConn) SetWriteDeadline(_ time.Time) error { return nil }

type dummyAddr string

func (d dummyAddr) Network() string { return "nethernet" }
func (d dummyAddr) String() string  { return string(d) }

type osTimeoutError struct{}

func (osTimeoutError) Error() string   { return "i/o timeout" }
func (osTimeoutError) Timeout() bool   { return true }
func (osTimeoutError) Temporary() bool { return true }
