// The engine (mirror of blok-rs src/engine.rs): binds a parsed workflow to
// node implementations once (at load), then executes runs. A run executes its
// steps strictly in order; many runs may execute concurrently, each on its own
// goroutine.

package core

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strconv"
	"sync/atomic"
)

// ErrKind classifies a NodeError.
type ErrKind int

const (
	// ErrNode: the node itself reported a failure (SDK NodeError, native error).
	ErrNode ErrKind = iota
	// ErrTransport: gRPC transport/status failure (no response was produced).
	ErrTransport
	// ErrCodec: JSON encode/decode failure at a boundary.
	ErrCodec
)

// NodeError is why a node call failed.
type NodeError struct {
	Kind    ErrKind
	Code    string // ErrNode only
	Message string
}

// NewNodeError builds an ErrNode error.
func NewNodeError(code, message string) *NodeError {
	return &NodeError{Kind: ErrNode, Code: code, Message: message}
}

func (e *NodeError) Error() string {
	switch e.Kind {
	case ErrTransport:
		return "transport error: " + e.Message
	case ErrCodec:
		return "codec error: " + e.Message
	default:
		return "node error " + e.Code + ": " + e.Message
	}
}

// LoadError is why a workflow could not be loaded.
type LoadError struct {
	Workflow *WorkflowError // parse error, or nil for a bind error
	Step     string
	Msg      string
}

func (e *LoadError) Error() string {
	if e.Workflow != nil {
		return e.Workflow.Error()
	}
	return fmt.Sprintf("step `%s`: %s", e.Step, e.Msg)
}

func (e *LoadError) Unwrap() error {
	if e.Workflow != nil {
		return e.Workflow
	}
	return nil
}

// RunError is why a run failed.
type RunError struct {
	Step  string
	Index int
	Err   *NodeError
}

func (e *RunError) Error() string {
	return fmt.Sprintf("step `%s` (#%d) failed: %s", e.Step, e.Index, e.Err)
}

func (e *RunError) Unwrap() error { return e.Err }

// StepCall is the per-call identity passed to runtime adapters (what Blok
// puts in StepInfo and WorkflowInfo).
type StepCall struct {
	RunID        string
	WorkflowName string
	StepName     string
	Index        int
	Total        int
}

// boundStep is a step resolved to what it calls, once, at load time. Exactly
// one of native / grpc is set (blok-rs: enum Target { Native, Grpc }).
type boundStep struct {
	id      string
	node    string
	inputs  InputExpr
	native  NativeNode
	grpc    *GrpcRuntime
	typeStr string
}

// Workflow is a loaded workflow, ready to run. Safe for concurrent Run calls.
type Workflow struct {
	name    string
	version string
	steps   []boundStep
}

// Engine is the node registry plus the runtime registry. Register everything
// before loading workflows; it is not safe to register concurrently with loads.
type Engine struct {
	natives  map[string]NativeNode
	runtimes map[string]*GrpcRuntime
}

// NewEngine returns an empty engine.
func NewEngine() *Engine {
	return &Engine{natives: map[string]NativeNode{}, runtimes: map[string]*GrpcRuntime{}}
}

// RegisterNative registers a `type: "module"` node implemented in Go.
func (e *Engine) RegisterNative(name string, node NativeNode) *Engine {
	e.natives[name] = node
	return e
}

// RegisterRuntime serves `type: "runtime.<kind>"` steps with a gRPC worker.
// (go-min has only the gRPC binding; blok-rs also has embedded Python and JS.)
func (e *Engine) RegisterRuntime(kind string, rt *GrpcRuntime) *Engine {
	e.runtimes[kind] = rt
	return e
}

// LoadJSON parses a Blok JSON workflow and binds every step to its implementation.
func (e *Engine) LoadJSON(data []byte) (*Workflow, error) {
	def, err := ParseWorkflow(data)
	if err != nil {
		var we *WorkflowError
		if errors.As(err, &we) {
			return nil, &LoadError{Workflow: we}
		}
		return nil, err
	}
	return e.Bind(def)
}

// Bind binds an already-parsed workflow.
func (e *Engine) Bind(def *WorkflowDef) (*Workflow, error) {
	steps := make([]boundStep, 0, len(def.Steps))
	for _, step := range def.Steps {
		b := boundStep{id: step.ID, node: step.Node, inputs: step.Inputs}
		switch step.NodeType.Kind {
		case KindModule:
			n, ok := e.natives[step.Node]
			if !ok {
				return nil, &LoadError{Step: step.ID, Msg: fmt.Sprintf("no module node named `%s` is registered", step.Node)}
			}
			b.native = n
		case KindRuntime:
			rt, ok := e.runtimes[step.NodeType.Runtime]
			if !ok {
				return nil, &LoadError{Step: step.ID, Msg: fmt.Sprintf("no runtime adapter is registered for `runtime.%s`", step.NodeType.Runtime)}
			}
			b.grpc = rt
			b.typeStr = step.NodeType.TypeString()
		}
		steps = append(steps, b)
	}
	return &Workflow{name: def.Name, version: def.Version, steps: steps}, nil
}

var (
	runSeq      atomic.Uint64
	runIDPrefix = "run-" + strconv.Itoa(os.Getpid()) + "-"
)

// nextRunID is unique per process: "run-<pid>-<counter>" like blok-rs (Blok
// uses a UUID). One allocation.
func nextRunID() string {
	n := runSeq.Add(1)
	var buf [48]byte
	b := append(buf[:0], runIDPrefix...)
	b = strconv.AppendUint(b, n, 10)
	return string(b)
}

// Name is the workflow name.
func (w *Workflow) Name() string { return w.name }

// Version is the workflow version.
func (w *Workflow) Version() string { return w.version }

// Len is the number of steps.
func (w *Workflow) Len() int { return len(w.steps) }

// Run executes one run. input is the run input (the @trigger body). The
// result is the last step's output. ctx is the idiomatic Go carrier for
// cancellation; the bench passes context.Background() (blok-rs's run takes
// no context).
func (w *Workflow) Run(ctx context.Context, input any) (any, error) {
	runID := nextRunID()
	total := len(w.steps)
	outputs := make([]any, 0, total)
	for index := range w.steps {
		step := &w.steps[index]
		inputs := step.inputs.Resolve(input, outputs)
		var (
			out any
			err error
		)
		if step.native != nil {
			out, err = step.native.Run(ctx, inputs)
		} else {
			call := StepCall{RunID: runID, WorkflowName: w.name, StepName: step.id, Index: index, Total: total}
			out, err = step.grpc.Execute(ctx, step.node, step.typeStr, &call, inputs)
		}
		if err != nil {
			return nil, &RunError{Step: step.id, Index: index, Err: asNodeError(err)}
		}
		outputs = append(outputs, out)
	}
	if len(outputs) == 0 {
		return nil, nil
	}
	return outputs[len(outputs)-1], nil
}

func asNodeError(err error) *NodeError {
	var ne *NodeError
	if errors.As(err, &ne) {
		return ne
	}
	return &NodeError{Kind: ErrNode, Code: "NODE_ERROR", Message: err.Error()}
}
