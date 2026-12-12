// `go-min bench`: the SPEC.md matrix (benchmarks/cores/SPEC.md). Mirror of
// blok-rs src/bench.rs: same scenarios (minus the embed ones), cells, counts,
// warmups, drivers, checks and output fields.

package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	runtimev1 "github.com/nickincloud/blok-go/genpb/blok/runtime/v1"
	"github.com/well-prado/blok/benchmarks/cores/go-min/core"
)

// Scenario is one SPEC scenario go-min runs.
type Scenario string

const (
	Inproc      Scenario = "inproc"
	GrpcGo      Scenario = "grpc-go"
	GrpcPython3 Scenario = "grpc-python3"
	GrpcRust    Scenario = "grpc-rust"
)

// allScenarios is `--scenario all`. No embed-python / embed-js: go-min has no
// embedded runtimes (SPEC lists those for blok-rs only).
var allScenarios = []Scenario{Inproc, GrpcGo, GrpcPython3, GrpcRust}

func parseScenario(s string) (Scenario, bool) {
	for _, x := range allScenarios {
		if string(x) == s {
			return x, true
		}
	}
	return "", false
}

// nodeType is the step `type` used in the generated echo-K workflow.
func (s Scenario) nodeType() string {
	switch s {
	case GrpcGo:
		return "runtime.go"
	case GrpcPython3:
		return "runtime.python3"
	case GrpcRust:
		return "runtime.rust"
	default:
		return "module"
	}
}

// hasLargePayloadCell: SPEC runs the P = 65536 cell only for inproc and
// grpc-rust (and grpc-node, which go-min does not run).
func (s Scenario) hasLargePayloadCell() bool { return s == Inproc || s == GrpcRust }

// Mode is seq (one run in flight) or c64 (64 in flight).
type Mode string

const (
	Seq Mode = "seq"
	C64 Mode = "c64"
)

func (m Mode) concurrency() int {
	if m == C64 {
		return 64
	}
	return 1
}

// Cell is one row of the matrix.
type Cell struct {
	Steps   int
	Payload int
	Mode    Mode
}

// cellsFor is the SPEC matrix for one scenario.
func cellsFor(s Scenario) []Cell {
	cells := []Cell{
		{Steps: 1, Payload: 1024, Mode: Seq},
		{Steps: 1, Payload: 1024, Mode: C64},
		{Steps: 10, Payload: 1024, Mode: Seq},
		{Steps: 10, Payload: 1024, Mode: C64},
	}
	if s.hasLargePayloadCell() {
		cells = append(cells, Cell{Steps: 10, Payload: 65536, Mode: Seq})
	}
	return cells
}

// counts is (warmup, measured). --quick divides both by 10.
func counts(c Cell, quick bool) (int, int) {
	var warmup, runs int
	switch {
	case c.Mode == Seq && c.Payload == 65536:
		warmup, runs = 200, 500
	case c.Mode == Seq:
		warmup, runs = 200, 2000
	default:
		warmup, runs = 200, 5000
	}
	if quick {
		return warmup / 10, runs / 10
	}
	return warmup, runs
}

// BenchOptions are the parsed `bench` flags.
type BenchOptions struct {
	Scenarios   []Scenario
	Quick       bool
	Out         string
	Host        string
	GoPort      int
	Python3Port int
	RustPort    int
	DeadlineMs  int64
	ExtraNotes  []string
}

// ResultRow is one SPEC result row (same fields and order as blok-rs).
type ResultRow struct {
	Scenario      string  `json:"scenario"`
	Env           string  `json:"env"`
	Steps         int     `json:"steps"`
	PayloadBytes  int     `json:"payload_bytes"`
	Mode          string  `json:"mode"`
	Runs          int     `json:"runs"`
	Errors        int     `json:"errors"`
	P50Us         float64 `json:"p50_us"`
	P90Us         float64 `json:"p90_us"`
	P99Us         float64 `json:"p99_us"`
	MaxUs         float64 `json:"max_us"`
	MeanUs        float64 `json:"mean_us"`
	ThroughputRps float64 `json:"throughput_rps"`
	RssMb         float64 `json:"rss_mb"`
}

// Report is the SPEC output file.
type Report struct {
	Core    string      `json:"core"`
	Runtime string      `json:"runtime"`
	Machine string      `json:"machine"`
	Date    string      `json:"date"`
	Commit  string      `json:"commit"`
	Notes   []string    `json:"notes"`
	Results []ResultRow `json:"results"`
}

func r3(x float64) float64 { return math.Round(x*1000) / 1000 }
func r1(x float64) float64 { return math.Round(x*10) / 10 }

// nearestRank is the nearest-rank percentile on ascending-sorted samples.
func nearestRank(sorted []int64, p float64) int64 {
	if len(sorted) == 0 {
		return 0
	}
	rank := int(math.Ceil(p / 100 * float64(len(sorted))))
	rank = min(max(rank, 1), len(sorted))
	return sorted[rank-1]
}

type phase struct {
	samplesNs  []int64
	errors     int
	firstError string
	wall       time.Duration
}

func check(res any, err error, expected string) string {
	if err != nil {
		return err.Error()
	}
	m, _ := res.(map[string]any)
	if s, ok := m["value"].(string); ok {
		if s == expected {
			return ""
		}
		return fmt.Sprintf("wrong `value`: %d chars, expected %d", len(s), len(expected))
	}
	shown, _ := json.Marshal(res)
	if len(shown) > 200 {
		shown = shown[:200]
	}
	return "result has no string `value`: " + string(shown)
}

type taskResult struct {
	samples    []int64
	errors     int
	firstError string
}

// runPhase runs `total` runs with `conc` runs in flight: each in-flight slot
// is a goroutine running runs back to back, taking run numbers from a shared
// atomic counter (blok-rs: tokio tasks + AtomicUsize).
func runPhase(wf *core.Workflow, input map[string]any, expected string, total, conc int) phase {
	var next atomic.Int64
	tasks := min(conc, max(total, 1))
	results := make([]taskResult, tasks)
	ctx := context.Background()
	var wg sync.WaitGroup
	start := time.Now()
	for t := range tasks {
		wg.Add(1)
		go func(r *taskResult) {
			defer wg.Done()
			defer func() {
				if p := recover(); p != nil {
					r.errors++
					if r.firstError == "" {
						r.firstError = fmt.Sprintf("bench goroutine panicked: %v", p)
					}
				}
			}()
			r.samples = make([]int64, 0, total/tasks+1)
			for next.Add(1)-1 < int64(total) {
				runInput := core.CloneValue(input)
				t0 := time.Now()
				res, err := wf.Run(ctx, runInput)
				ns := time.Since(t0).Nanoseconds()
				if e := check(res, err, expected); e == "" {
					r.samples = append(r.samples, ns)
				} else {
					r.errors++
					if r.firstError == "" {
						r.firstError = e
					}
				}
			}
		}(&results[t])
	}
	wg.Wait()
	ph := phase{samplesNs: make([]int64, 0, total), wall: time.Since(start)}
	for _, r := range results {
		ph.samplesNs = append(ph.samplesNs, r.samples...)
		ph.errors += r.errors
		if ph.firstError == "" {
			ph.firstError = r.firstError
		}
	}
	return ph
}

func runCell(engine *core.Engine, s Scenario, c Cell, quick bool) (ResultRow, string, error) {
	doc := core.EchoKWorkflowJSON(c.Steps, s.nodeType())
	// Load once per cell: parse Blok JSON + bind every step (as Blok loads
	// workflows at startup). Runs then execute the loaded workflow.
	wf, err := engine.LoadJSON([]byte(doc))
	if err != nil {
		return ResultRow{}, "", fmt.Errorf("load echo-%d: %w", c.Steps, err)
	}
	expected := strings.Repeat("x", c.Payload)
	input := map[string]any{"value": expected}
	warmup, runs := counts(c, quick)
	conc := c.Mode.concurrency()

	warm := runPhase(wf, input, expected, warmup, conc)
	ph := runPhase(wf, input, expected, runs, conc)
	rss := rssMB()

	slices.Sort(ph.samplesNs)
	smp := ph.samplesNs
	us := func(ns int64) float64 { return r3(float64(ns) / 1000) }
	mean := 0.0
	if len(smp) > 0 {
		sum := 0.0
		for _, x := range smp {
			sum += float64(x)
		}
		mean = sum / float64(len(smp)) / 1000
	}
	maxNs := int64(0)
	if len(smp) > 0 {
		maxNs = smp[len(smp)-1]
	}
	row := ResultRow{
		Scenario:      string(s),
		Env:           "none",
		Steps:         c.Steps,
		PayloadBytes:  c.Payload,
		Mode:          string(c.Mode),
		Runs:          runs,
		Errors:        ph.errors,
		P50Us:         us(nearestRank(smp, 50)),
		P90Us:         us(nearestRank(smp, 90)),
		P99Us:         us(nearestRank(smp, 99)),
		MaxUs:         us(maxNs),
		MeanUs:        r3(mean),
		ThroughputRps: r1(float64(runs) / ph.wall.Seconds()),
		RssMb:         r1(rss),
	}
	errNote := ""
	if warm.errors != 0 || ph.errors != 0 {
		first := ph.firstError
		if first == "" {
			first = warm.firstError
		}
		errNote = fmt.Sprintf("%s K=%d P=%d %s: %d warmup / %d measured errors; first: %s",
			s, c.Steps, c.Payload, c.Mode, warm.errors, ph.errors, first)
	}
	return row, errNote, nil
}

// buildEngine builds the engine for one scenario and returns a note
// describing the binding, plus the gRPC runtime to close afterwards (or nil).
func buildEngine(s Scenario, o *BenchOptions) (*core.Engine, string, *core.GrpcRuntime, error) {
	engine := core.NewEngine()
	engine.RegisterNative("echo", core.Echo())
	if s == Inproc {
		return engine, "inproc -> native Go func `echo` (type: module), called through the core.NativeNode interface", nil, nil
	}
	var kind string
	var port int
	switch s {
	case GrpcGo:
		kind, port = "go", o.GoPort
	case GrpcPython3:
		kind, port = "python3", o.Python3Port
	case GrpcRust:
		kind, port = "rust", o.RustPort
	}
	rt, err := core.Connect(o.Host, port, o.DeadlineMs)
	if err != nil {
		return nil, "", nil, err
	}
	h, err := rt.Health(context.Background())
	if err != nil {
		_ = rt.Close()
		return nil, "", nil, fmt.Errorf("Health on %s: %v", rt.Target(), err)
	}
	if h.GetStatus() != runtimev1.HealthResponse_SERVING {
		_ = rt.Close()
		return nil, "", nil, fmt.Errorf("Health on %s is not SERVING (status %d)", rt.Target(), h.GetStatus())
	}
	engine.RegisterRuntime(kind, rt)
	nodes := slices.Clone(h.GetRegisteredNodes())
	slices.Sort(nodes)
	for i, n := range nodes {
		nodes[i] = strconv.Quote(n)
	}
	note := fmt.Sprintf("%s -> runtime.%s at %s (Health SERVING, sdk_version %q, nodes [%s])",
		s, kind, rt.Target(), h.GetSdkVersion(), strings.Join(nodes, ", "))
	return engine, note, rt, nil
}

// buildFacts reads the toolchain facts that change what a number means.
func buildFacts() (grpcVersion, settings string) {
	grpcVersion = "unknown"
	info, ok := debug.ReadBuildInfo()
	if !ok {
		return grpcVersion, "build info unavailable"
	}
	for _, d := range info.Deps {
		if d.Path == "google.golang.org/grpc" {
			grpcVersion = d.Version
		}
	}
	var parts []string
	for _, st := range info.Settings {
		switch st.Key {
		case "-compiler", "-gcflags", "-ldflags", "-trimpath", "-race", "-pgo", "CGO_ENABLED", "GOARCH", "GOOS", "GOARM64", "GOAMD64", "GOEXPERIMENT":
			parts = append(parts, st.Key+"="+st.Value)
		}
	}
	return grpcVersion, strings.Join(parts, " ")
}

func envOr(name, unset string) string {
	if v := os.Getenv(name); v != "" {
		return name + "=" + v
	}
	return name + " " + unset
}

func baseNotes(o *BenchOptions) []string {
	var notes []string
	if o.Quick {
		notes = append(notes, "SMOKE RUN (--quick): every warmup/measured count divided by 10; not a measurement")
	}
	grpcVersion, settings := buildFacts()
	notes = append(notes,
		fmt.Sprintf("go-min is a minimal Go core written for this benchmark (benchmarks/cores/go-min) that mirrors blok-rs "+
			"(~/Projects/blok-core-rs) design-for-design, so blok-rs vs go-min isolates the language; %s, plain `go build` "+
			"(build settings: %s); GOMAXPROCS=%d (default = CPUs), %s, %s",
			runtime.Version(), settings, runtime.GOMAXPROCS(0), envOr("GOGC", "unset (default 100)"), envOr("GOMEMLIMIT", "unset (no limit)")),
		"memory: Go runtime allocator and concurrent garbage collector at default settings; GC cycles run during the "+
			"measured phases and garbage from earlier cells is not force-collected between cells (blok-rs: mimalloc, no GC)",
		"echo-K is generated as Blok v2 JSON byte-identical to `blok-rs gen-echo` (inline steps, {\"$ref\"} inputs: step 1 "+
			"from @trigger body.value, step i from step i-1 value) and parsed + bound ONCE per cell; a measured run is "+
			"Workflow.Run(ctx, input) until the result is available (workflow load not timed)",
		"JSON values are encoding/json's `any` (map[string]any, []any, string, float64, bool, nil); the workflow document "+
			"is decoded with UseNumber so a $ref path index must be an integer literal (as serde's as_u64); run input, node "+
			"outputs and gRPC response data use plain json.Unmarshal (numbers become float64). blok-rs uses serde_json::Value",
		"the run input map is copied before the timer starts; each step's inputs are a new map built from the $ref. "+
			"DIFFERENCE: Go strings are immutable, so the referenced P-char string is shared, not copied (blok-rs clones P "+
			"bytes per step); maps and slices are still deep-copied, so a node owns its inputs; step outputs are kept for "+
			"the run's lifetime. This shows most in the inproc K=10 P=65536 cell (blok-rs copies 10 x 64 KiB per run, "+
			"go-min copies none); over gRPC both cores still encode and decode every byte",
		"input expressions are a Go interface (Literal / Ref / Object / Array types, one dynamic call per node) where "+
			"blok-rs matches on an enum; a native node is a synchronous Go interface call returning (any, error), with no "+
			"per-call boxed future (blok-rs boxes one); Workflow.Run takes a context.Context (blok-rs's run takes none)",
		"latency: time.Now / time.Since (monotonic clock reading), recorded in ns, reported in us with 3 decimals; "+
			"percentiles nearest-rank over successful runs; throughput = measured runs / wall time of the measured phase; "+
			"on Apple silicon the monotonic counter ticks every 41.667 ns (24 MHz), so sub-microsecond inproc values are "+
			"quantized to that step",
		"every warmup and measured run is checked (result.value == the P-char string); failures are errors, not samples",
		"seq = one goroutine running runs back-to-back; c64 = 64 goroutines each running runs back-to-back until the "+
			"count is reached (64 in flight except the final tail), scheduled by the Go runtime on GOMAXPROCS threads; the "+
			"bench driver runs in the same process (blok-rs: tokio tasks on 10 worker threads)",
		fmt.Sprintf("env=none on every row: go-min has no environment forwarding. A gRPC ExecuteRequest carries exactly "+
			"what blok-rs's carries: node {name, type}, inputs (JSON bytes, unwrapped), step {name, index, total, depth 0}, "+
			"workflow {run_id, name}, options {deadline_ms %d, capture_metrics true}; NO trigger and NO state message "+
			"(checked by decoding both cores' requests on one capture server: identical bytes apart from run_id)", o.DeadlineMs),
		"inputs are encoded with json.Marshal, which escapes <, >, & and U+2028/U+2029 inside strings (serde_json does "+
			"not); the echo payload is all 'x', so the wire bytes are the same as blok-rs's",
		fmt.Sprintf("gRPC client: grpc-go %s (the same grpc-go the Go SDK worker uses) with Blok's generated Go stubs "+
			"(sdks/go/genpb); one *grpc.ClientConn per worker (grpc.NewClient, insecure, connected eagerly with a 2 s "+
			"limit, pick_first = one HTTP/2 connection), created once and shared by all goroutines (multiplexed), 16 MiB max "+
			"message both ways, TCP_NODELAY (Go's default), grpc-go default flow control (BDP-based dynamic windows); per call "+
			"a context.WithTimeout(%d ms) = grpc-timeout header + client-side timer (blok-rs: tonic set_timeout, also header + "+
			"timer); no retry policy (grpc-go's built-in transparent retry, only for RPCs that never reached the server, is "+
			"left at its default), no health polling/circuit breaker, no OTEL spans or trace metadata, no blob claim-check",
			grpcVersion, o.DeadlineMs),
		"no persistence (runs are never journaled), no telemetry export, no per-step logging",
		"rss_mb = `ps -o rss= -p <pid>` (KiB; on macOS the same mach resident_size blok-rs reads) / 1024, right after each "+
			"cell; process-wide and cumulative, and it includes Go heap garbage not yet collected",
		"run ids are 'run-<pid>-<counter>' strings, like blok-rs (Blok uses UUIDs)",
		"scenarios: inproc, grpc-go, grpc-python3, grpc-rust; no embed-python / embed-js (go-min has no embedded "+
			"runtimes); the P = 65536 cell runs for inproc and grpc-rust only, as for blok-rs",
	)
	return append(notes, o.ExtraNotes...)
}

// runBench runs the whole matrix for the selected scenarios and writes the JSON report.
func runBench(o *BenchOptions) (*Report, error) {
	notes := baseNotes(o)
	results := []ResultRow{}
	for _, s := range o.Scenarios {
		engine, note, rt, err := buildEngine(s, o)
		if err != nil {
			fmt.Fprintf(os.Stderr, "[go-min] %s: SKIPPED: %v\n", s, err)
			notes = append(notes, fmt.Sprintf("%s: not run: %v", s, err))
			continue
		}
		notes = append(notes, note)
		for _, c := range cellsFor(s) {
			row, errNote, err := runCell(engine, s, c, o.Quick)
			if err != nil {
				if rt != nil {
					_ = rt.Close()
				}
				return nil, err
			}
			fmt.Fprintf(os.Stderr, "[go-min] %-13s K=%-2d P=%-5d %-3s runs=%-5d err=%d p50=%9.3fus p99=%9.3fus mean=%9.3fus %10.1f rps rss=%.1fMB\n",
				row.Scenario, row.Steps, row.PayloadBytes, row.Mode, row.Runs, row.Errors, row.P50Us, row.P99Us,
				row.MeanUs, row.ThroughputRps, row.RssMb)
			if errNote != "" {
				fmt.Fprintf(os.Stderr, "[go-min]   %s\n", errNote)
				notes = append(notes, errNote)
			}
			results = append(results, row)
		}
		if rt != nil {
			_ = rt.Close()
		}
	}

	report := &Report{
		Core:    "go-min",
		Runtime: goVersion(),
		Machine: machine(),
		Date:    utcNow(),
		Commit:  repoCommit(),
		Notes:   notes,
		Results: results,
	}
	if dir := filepath.Dir(o.Out); dir != "" {
		if err := os.MkdirAll(dir, 0o755); err != nil {
			return nil, fmt.Errorf("create %s: %w", dir, err)
		}
	}
	// Tab-indented, like every JSON file the repo's Biome config formats.
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "\t")
	if err := enc.Encode(report); err != nil {
		return nil, err
	}
	if err := os.WriteFile(o.Out, buf.Bytes(), 0o644); err != nil {
		return nil, fmt.Errorf("write %s: %w", o.Out, err)
	}
	return report, nil
}
