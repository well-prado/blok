// Upstream apps for the edge parity suite (CLOUD-47) and the edge benchmark (CLOUD-48).
//
// One binary, one app per process, standard library only:
//
//	upstream -mode app -addr 127.0.0.1:9101   # echoes host/path as JSON; /big is 8 KiB of text; /hello is 13 bytes
//	upstream -mode ws  -addr 127.0.0.1:9102   # WebSocket echo on any path (RFC 6455, text and binary frames)
//	upstream -mode sse -addr 127.0.0.1:9103   # /events: 3 server-sent events 1.5 s apart, flushed one by one
//
// Every non-special path answers {"app","host","path","proto"} so the suite can tell which app a
// Host reached.
package main

import (
	"bufio"
	"crypto/sha1"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net/http"
	"strings"
	"time"
)

const wsGUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

// BigBody is the same deterministic text the suite rebuilds to check decoded bodies.
func bigBody() []byte {
	var b strings.Builder
	for i := 0; b.Len() < 8192; i++ {
		fmt.Fprintf(&b, "line %05d: the quick brown fox jumps over the lazy dog\n", i)
	}
	return []byte(b.String())
}

func echo(app string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]string{
			"app": app, "host": r.Host, "path": r.URL.Path, "proto": r.Proto,
		})
	}
}

func appHandler() http.Handler {
	big := bigBody()
	hello := []byte("Hello, edge!\n")
	mux := http.NewServeMux()
	mux.HandleFunc("/big", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = w.Write(big)
	})
	mux.HandleFunc("/hello", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = w.Write(hello)
	})
	mux.HandleFunc("/", echo("app"))
	return mux
}

func sseHandler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/events", func(w http.ResponseWriter, r *http.Request) {
		flusher, ok := w.(http.Flusher)
		if !ok {
			http.Error(w, "no flush", http.StatusInternalServerError)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		w.Header().Set("Cache-Control", "no-cache")
		for i := 1; i <= 3; i++ {
			fmt.Fprintf(w, "id: %d\nevent: tick\ndata: {\"n\":%d,\"at\":%d}\n\n", i, i, time.Now().UnixMilli())
			flusher.Flush()
			if i < 3 {
				select {
				case <-time.After(1500 * time.Millisecond):
				case <-r.Context().Done():
					return
				}
			}
		}
	})
	mux.HandleFunc("/", echo("sse"))
	return mux
}

func wsHandler() http.Handler {
	plain := echo("ws")
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.EqualFold(r.Header.Get("Upgrade"), "websocket") {
			plain(w, r)
			return
		}
		key := r.Header.Get("Sec-WebSocket-Key")
		hj, ok := w.(http.Hijacker)
		if key == "" || !ok {
			http.Error(w, "bad upgrade", http.StatusBadRequest)
			return
		}
		conn, rw, err := hj.Hijack()
		if err != nil {
			return
		}
		defer conn.Close()
		sum := sha1.Sum([]byte(key + wsGUID))
		fmt.Fprintf(rw, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: %s\r\n\r\n",
			base64.StdEncoding.EncodeToString(sum[:]))
		if rw.Flush() != nil {
			return
		}
		for {
			op, payload, err := readFrame(rw.Reader)
			if err != nil {
				return
			}
			switch op {
			case 0x8: // close: answer with a close
				_ = writeFrame(rw.Writer, 0x8, payload)
				_ = rw.Flush()
				return
			case 0x9: // ping
				_ = writeFrame(rw.Writer, 0xA, payload)
			case 0x1, 0x2:
				_ = writeFrame(rw.Writer, op, payload)
			}
			if rw.Flush() != nil {
				return
			}
		}
	})
}

// readFrame reads one unfragmented frame (the suite never fragments).
func readFrame(r *bufio.Reader) (byte, []byte, error) {
	var h [2]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		return 0, nil, err
	}
	op := h[0] & 0x0f
	masked := h[1]&0x80 != 0
	n := uint64(h[1] & 0x7f)
	switch n {
	case 126:
		var ext [2]byte
		if _, err := io.ReadFull(r, ext[:]); err != nil {
			return 0, nil, err
		}
		n = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err := io.ReadFull(r, ext[:]); err != nil {
			return 0, nil, err
		}
		n = binary.BigEndian.Uint64(ext[:])
	}
	if n > 1<<20 {
		return 0, nil, errors.New("frame too large")
	}
	var mask [4]byte
	if masked {
		if _, err := io.ReadFull(r, mask[:]); err != nil {
			return 0, nil, err
		}
	}
	payload := make([]byte, n)
	if _, err := io.ReadFull(r, payload); err != nil {
		return 0, nil, err
	}
	if masked {
		for i := range payload {
			payload[i] ^= mask[i%4]
		}
	}
	return op, payload, nil
}

func writeFrame(w *bufio.Writer, op byte, payload []byte) error {
	_ = w.WriteByte(0x80 | op)
	switch n := len(payload); {
	case n < 126:
		_ = w.WriteByte(byte(n))
	case n < 1<<16:
		_ = w.WriteByte(126)
		_ = binary.Write(w, binary.BigEndian, uint16(n))
	default:
		_ = w.WriteByte(127)
		_ = binary.Write(w, binary.BigEndian, uint64(n))
	}
	_, err := w.Write(payload)
	return err
}

func main() {
	mode := flag.String("mode", "app", "app | ws | sse")
	addr := flag.String("addr", "127.0.0.1:9101", "listen address")
	flag.Parse()
	var h http.Handler
	switch *mode {
	case "app":
		h = appHandler()
	case "ws":
		h = wsHandler()
	case "sse":
		h = sseHandler()
	default:
		log.Fatalf("unknown mode %q", *mode)
	}
	srv := &http.Server{Addr: *addr, Handler: h, ReadHeaderTimeout: 10 * time.Second}
	log.Fatal(srv.ListenAndServe())
}
