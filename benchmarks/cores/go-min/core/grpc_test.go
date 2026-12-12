package core

import (
	"bytes"
	"context"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	runtimev1 "github.com/nickincloud/blok-go/genpb/blok/runtime/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/encoding"
	_ "google.golang.org/grpc/encoding/proto" // registers the "proto" codec
	"google.golang.org/grpc/mem"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
)

// captureCodec is the standard proto codec that also keeps the raw bytes of
// every ExecuteRequest the server receives, in arrival order.
type captureCodec struct {
	inner     encoding.CodecV2
	mu        sync.Mutex
	raw       [][]byte
	deadlines []time.Duration
}

func (c *captureCodec) Name() string { return "proto" }

func (c *captureCodec) Marshal(v any) (mem.BufferSlice, error) { return c.inner.Marshal(v) }

func (c *captureCodec) Unmarshal(data mem.BufferSlice, v any) error {
	if _, ok := v.(*runtimev1.ExecuteRequest); ok {
		b := data.Materialize()
		c.mu.Lock()
		c.raw = append(c.raw, b)
		c.mu.Unlock()
	}
	return c.inner.Unmarshal(data, v)
}

func (c *captureCodec) requests() [][]byte {
	c.mu.Lock()
	defer c.mu.Unlock()
	return append([][]byte(nil), c.raw...)
}

// echoServer is a minimal NodeRuntime that serves `echo` by returning the
// inputs bytes as data (exactly what the SDK echo workers do). It records the
// time left before each call's deadline (from the grpc-timeout header).
type echoServer struct {
	runtimev1.UnimplementedNodeRuntimeServer
	codec *captureCodec
}

func (s echoServer) Execute(ctx context.Context, req *runtimev1.ExecuteRequest) (*runtimev1.ExecuteResponse, error) {
	left := time.Duration(-1)
	if d, ok := ctx.Deadline(); ok {
		left = time.Until(d)
	}
	s.codec.mu.Lock()
	s.codec.deadlines = append(s.codec.deadlines, left)
	s.codec.mu.Unlock()
	return &runtimev1.ExecuteResponse{Success: true, Data: req.GetInputs()}, nil
}

func (echoServer) Health(context.Context, *runtimev1.HealthRequest) (*runtimev1.HealthResponse, error) {
	return &runtimev1.HealthResponse{Status: runtimev1.HealthResponse_SERVING, SdkVersion: "capture", RegisteredNodes: []string{"echo"}}, nil
}

// startCapture starts a capture server on a free 127.0.0.1 port (never the
// shared worker ports).
func startCapture(t *testing.T) (*captureCodec, int) {
	t.Helper()
	codec := &captureCodec{inner: encoding.GetCodecV2("proto")}
	lis, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	srv := grpc.NewServer(grpc.ForceServerCodecV2(codec))
	runtimev1.RegisterNodeRuntimeServer(srv, echoServer{codec: codec})
	go func() { _ = srv.Serve(lis) }()
	t.Cleanup(srv.Stop)
	return codec, lis.Addr().(*net.TCPAddr).Port
}

// populated lists the names of the fields set on m (proto3: non-default), in
// field-number order (Range itself has no defined order).
func populated(m protoreflect.Message) []string {
	var fds []protoreflect.FieldDescriptor
	m.Range(func(fd protoreflect.FieldDescriptor, _ protoreflect.Value) bool {
		fds = append(fds, fd)
		return true
	})
	sort.Slice(fds, func(i, j int) bool { return fds[i].Number() < fds[j].Number() })
	names := make([]string, len(fds))
	for i, fd := range fds {
		names[i] = string(fd.Name())
	}
	return names
}

func runEchoOverGrpc(t *testing.T, port, k int, value string) {
	t.Helper()
	rt, err := Connect("127.0.0.1", port, DefaultDeadlineMs)
	if err != nil {
		t.Fatal(err)
	}
	defer rt.Close()
	e := NewEngine().RegisterRuntime("rust", rt)
	wf, err := e.LoadJSON([]byte(EchoKWorkflowJSON(k, "runtime.rust")))
	if err != nil {
		t.Fatal(err)
	}
	res, err := wf.Run(context.Background(), map[string]any{"value": value})
	if err != nil {
		t.Fatal(err)
	}
	if got := res.(map[string]any)["value"]; got != value {
		t.Fatalf("result value = %v", got)
	}
}

// The same assertions as blok-rs's
// request_carries_only_node_step_workflow_inputs_and_deadline, on a request
// that went over the wire.
func TestRequestCarriesOnlyNodeStepWorkflowInputsAndDeadline(t *testing.T) {
	codec, port := startCapture(t)
	runEchoOverGrpc(t, port, 3, "xx")

	raw := codec.requests()
	if len(raw) != 3 {
		t.Fatalf("captured %d requests, want 3", len(raw))
	}
	checkDeadlines(t, "go-min", codec)
	for i, b := range raw {
		var req runtimev1.ExecuteRequest
		if err := proto.Unmarshal(b, &req); err != nil {
			t.Fatal(err)
		}
		if u := req.ProtoReflect().GetUnknown(); len(u) != 0 {
			t.Fatalf("request %d has unknown fields", i)
		}
		top := strings.Join(populated(req.ProtoReflect()), ",")
		if top != "node,inputs,step,workflow,options" {
			t.Fatalf("request %d top-level fields = %s", i, top)
		}
		n := req.GetNode()
		if n.GetName() != "echo" || n.GetType() != "runtime.rust" || n.GetVersion() != "" {
			t.Fatalf("node = %v", n)
		}
		if string(req.GetInputs()) != `{"value":"xx"}` {
			t.Fatalf("inputs = %s", req.GetInputs())
		}
		s := req.GetStep()
		if s.GetName() != "echo-"+strconv.Itoa(i+1) || s.GetIndex() != int32(i) || s.GetTotal() != 3 || s.GetDepth() != 0 {
			t.Fatalf("step = %v", s)
		}
		w := req.GetWorkflow()
		if !strings.HasPrefix(w.GetRunId(), "run-") || w.GetName() != "echo-3" || w.GetPath() != "" || w.GetVersion() != "" || w.GetStartedAt() != nil {
			t.Fatalf("workflow = %v", w)
		}
		o := req.GetOptions()
		if o.GetDeadlineMs() != 30_000 || !o.GetCaptureMetrics() || o.GetStreamLogs() || len(o.GetHints()) != 0 {
			t.Fatalf("options = %v", o)
		}
		if req.GetTrigger() != nil || req.GetState() != nil {
			t.Fatal("trigger/state must not be sent")
		}
	}
}

// TestWireBytesMatchBlokRs sends the same echo-3 run (P = 1024) from go-min
// and from the blok-rs binary (`blok-rs run`) to capture servers and checks
// that every ExecuteRequest is byte-identical once go-min's run_id is
// replaced by blok-rs's. Opt-in: BLOK_RS_BIN=/path/to/blok-rs.
func TestWireBytesMatchBlokRs(t *testing.T) {
	bin := os.Getenv("BLOK_RS_BIN")
	if bin == "" {
		t.Skip("set BLOK_RS_BIN to the blok-rs binary to compare wire bytes")
	}
	value := strings.Repeat("x", 1024)
	const k = 3

	goCodec, goPort := startCapture(t)
	runEchoOverGrpc(t, goPort, k, value)

	rsCodec, rsPort := startCapture(t)
	wfPath := filepath.Join(t.TempDir(), "echo-3.json")
	if err := os.WriteFile(wfPath, []byte(EchoKWorkflowJSON(k, "runtime.rust")), 0o644); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(bin, "run", wfPath, "--input", `{"value":"`+value+`"}`,
		"--host", "127.0.0.1", "--rust-port", strconv.Itoa(rsPort))
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("blok-rs run: %v\n%s", err, out)
	}

	checkDeadlines(t, "go-min", goCodec)
	checkDeadlines(t, "blok-rs", rsCodec)
	goRaw, rsRaw := goCodec.requests(), rsCodec.requests()
	if len(goRaw) != k || len(rsRaw) != k {
		t.Fatalf("captured go-min %d / blok-rs %d requests, want %d each", len(goRaw), len(rsRaw), k)
	}
	for i := range k {
		var g, r runtimev1.ExecuteRequest
		if err := proto.Unmarshal(goRaw[i], &g); err != nil {
			t.Fatal(err)
		}
		if err := proto.Unmarshal(rsRaw[i], &r); err != nil {
			t.Fatal(err)
		}
		if pg, pr := strings.Join(populated(g.ProtoReflect()), ","), strings.Join(populated(r.ProtoReflect()), ","); pg != pr {
			t.Fatalf("request %d: go-min fields %s, blok-rs fields %s", i, pg, pr)
		}
		// Re-encoding go-min's decoded request must give back its exact wire
		// bytes, so the byte comparison below is about go-min's real bytes.
		same, err := proto.MarshalOptions{Deterministic: true}.Marshal(&g)
		if err != nil || !bytes.Equal(same, goRaw[i]) {
			t.Fatalf("request %d: go-min bytes do not round-trip (%v)", i, err)
		}
		g.Workflow.RunId = r.GetWorkflow().GetRunId()
		if !proto.Equal(&g, &r) {
			t.Fatalf("request %d differs:\n go-min:  %v\n blok-rs: %v", i, &g, &r)
		}
		regen, err := proto.MarshalOptions{Deterministic: true}.Marshal(&g)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(regen, rsRaw[i]) {
			t.Fatalf("request %d: wire bytes differ (go-min with blok-rs run_id %d bytes, blok-rs %d bytes)", i, len(regen), len(rsRaw[i]))
		}
		t.Logf("request %d: identical apart from run_id (go-min %d bytes, blok-rs %d bytes, run_id %q vs %q)",
			i, len(goRaw[i]), len(rsRaw[i]), getRunID(goRaw[i]), r.GetWorkflow().GetRunId())
	}
}

func getRunID(b []byte) string {
	var req runtimev1.ExecuteRequest
	_ = proto.Unmarshal(b, &req)
	return req.GetWorkflow().GetRunId()
}

// checkDeadlines: every call carried a ~30 s gRPC deadline (grpc-timeout).
func checkDeadlines(t *testing.T, who string, c *captureCodec) {
	t.Helper()
	c.mu.Lock()
	defer c.mu.Unlock()
	for i, left := range c.deadlines {
		if left <= 29*time.Second || left > 30*time.Second {
			t.Fatalf("%s call %d: deadline %v, want about 30s", who, i, left)
		}
	}
}
