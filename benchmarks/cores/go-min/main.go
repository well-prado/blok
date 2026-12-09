// go-min CLI (mirror of blok-rs src/main.rs).
//
//	go-min bench --scenario <name|all|a,b> [--quick] --out <path> [options]
//	go-min run [options] <workflow.json> [--input '<json>']
//	go-min gen-echo --steps K [--type module|runtime.<kind>]
package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/well-prado/blok/benchmarks/cores/go-min/core"
)

const usage = `go-min: minimal Blok workflow core in Go (mirror of blok-rs, for the core benchmark)

USAGE:
  go-min bench --scenario <name|all|a,b,...> [--quick] --out <path> [--note <text>]... [options]
  go-min run [options] [--input '<json>'] <workflow.json>
  go-min gen-echo --steps <K> [--type <module|runtime.KIND>]

SCENARIOS: inproc, grpc-go, grpc-python3, grpc-rust

OPTIONS (flag, else env var, else default):
  --host <h>           GO_MIN_GRPC_HOST      127.0.0.1
  --go-port <n>        GO_MIN_GO_PORT        50101
  --python3-port <n>   GO_MIN_PYTHON3_PORT   50102
  --rust-port <n>      GO_MIN_RUST_PORT      50103
  --deadline-ms <n>    GO_MIN_DEADLINE_MS    30000
Go runtime: GOMAXPROCS and GOGC are left at their defaults unless set in the environment.
`

type notesFlag []string

func (n *notesFlag) String() string     { return strings.Join(*n, "; ") }
func (n *notesFlag) Set(v string) error { *n = append(*n, v); return nil }

type common struct {
	host                          string
	goPort, python3Port, rustPort int
	deadlineMs                    int64
}

func envDefault(env, def string) string {
	if v := os.Getenv(env); v != "" {
		return v
	}
	return def
}

func envInt(env string, def int) int {
	v, err := strconv.Atoi(envDefault(env, strconv.Itoa(def)))
	if err != nil {
		return def
	}
	return v
}

func commonFlags(fs *flag.FlagSet) *common {
	c := &common{}
	fs.StringVar(&c.host, "host", envDefault("GO_MIN_GRPC_HOST", "127.0.0.1"), "worker host")
	fs.IntVar(&c.goPort, "go-port", envInt("GO_MIN_GO_PORT", 50101), "Go SDK worker port")
	fs.IntVar(&c.python3Port, "python3-port", envInt("GO_MIN_PYTHON3_PORT", 50102), "Python SDK worker port")
	fs.IntVar(&c.rustPort, "rust-port", envInt("GO_MIN_RUST_PORT", 50103), "Rust SDK worker port")
	fs.Int64Var(&c.deadlineMs, "deadline-ms", int64(envInt("GO_MIN_DEADLINE_MS", core.DefaultDeadlineMs)), "per-call deadline (ms)")
	return c
}

func cmdBench(args []string) error {
	fs := flag.NewFlagSet("bench", flag.ContinueOnError)
	scenario := fs.String("scenario", "", "scenario name, comma list or all")
	out := fs.String("out", "", "output JSON path")
	quick := fs.Bool("quick", false, "divide every count by 10 (smoke run)")
	var notes notesFlag
	fs.Var(&notes, "note", "extra note (repeatable)")
	c := commonFlags(fs)
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 0 {
		return fmt.Errorf("unexpected arguments: %q", fs.Args())
	}
	if *scenario == "" {
		return errors.New("--scenario is required")
	}
	if *out == "" {
		return errors.New("--out is required")
	}
	var scenarios []Scenario
	if *scenario == "all" {
		scenarios = allScenarios
	} else {
		for _, s := range strings.Split(*scenario, ",") {
			sc, ok := parseScenario(strings.TrimSpace(s))
			if !ok {
				return fmt.Errorf("unknown scenario `%s`", s)
			}
			scenarios = append(scenarios, sc)
		}
	}
	o := &BenchOptions{
		Scenarios:   scenarios,
		Quick:       *quick,
		Out:         *out,
		Host:        c.host,
		GoPort:      c.goPort,
		Python3Port: c.python3Port,
		RustPort:    c.rustPort,
		DeadlineMs:  c.deadlineMs,
		ExtraNotes:  notes,
	}
	report, err := runBench(o)
	if err != nil {
		return err
	}
	fmt.Printf("wrote %s (%d rows)\n", o.Out, len(report.Results))
	return nil
}

func cmdRun(args []string) error {
	fs := flag.NewFlagSet("run", flag.ContinueOnError)
	inputJSON := fs.String("input", "{}", "run input (JSON)")
	c := commonFlags(fs)
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() != 1 {
		return errors.New("run needs exactly one workflow file")
	}
	file := fs.Arg(0)
	doc, err := os.ReadFile(file)
	if err != nil {
		return fmt.Errorf("read %s: %w", file, err)
	}
	var input any
	if err := json.Unmarshal([]byte(*inputJSON), &input); err != nil {
		return fmt.Errorf("--input: %w", err)
	}
	engine := core.NewEngine()
	engine.RegisterNative("echo", core.Echo())
	for kind, port := range map[string]int{"go": c.goPort, "python3": c.python3Port, "rust": c.rustPort} {
		rt, err := core.ConnectLazy(c.host, port, c.deadlineMs)
		if err != nil {
			return err
		}
		defer rt.Close()
		engine.RegisterRuntime(kind, rt)
	}
	wf, err := engine.LoadJSON(doc)
	if err != nil {
		return err
	}
	res, err := wf.Run(context.Background(), input)
	if err != nil {
		return err
	}
	b, _ := json.MarshalIndent(res, "", "  ")
	fmt.Println(string(b))
	return nil
}

func cmdGenEcho(args []string) error {
	fs := flag.NewFlagSet("gen-echo", flag.ContinueOnError)
	steps := fs.Int("steps", 0, "K")
	typ := fs.String("type", "module", "step type")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *steps < 1 {
		return errors.New("--steps must be >= 1")
	}
	fmt.Println(core.EchoKWorkflowJSON(*steps, *typ))
	return nil
}

func main() {
	argv := os.Args[1:]
	if len(argv) == 0 || argv[0] == "-h" || argv[0] == "--help" {
		fmt.Print(usage)
		return
	}
	var err error
	switch argv[0] {
	case "bench":
		err = cmdBench(argv[1:])
	case "run":
		err = cmdRun(argv[1:])
	case "gen-echo":
		err = cmdGenEcho(argv[1:])
	default:
		err = fmt.Errorf("unknown command `%s`\n\n%s", argv[0], usage)
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "go-min: %v\n", err)
		os.Exit(1)
	}
}
