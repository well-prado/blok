// `type: "module"` nodes: Go functions in the core's own process (mirror of
// blok-rs src/adapters/native.rs).

package core

import "context"

// NativeNode is a node implemented in Go. It receives its resolved inputs
// (owned: the engine built them for this call). blok-rs's NativeNode returns
// a boxed future (one allocation per call); the Go equivalent is a plain
// synchronous call, since concurrency comes from goroutines.
type NativeNode interface {
	Run(ctx context.Context, inputs any) (any, error)
}

// NativeFunc adapts a function to NativeNode.
type NativeFunc func(ctx context.Context, inputs any) (any, error)

// Run calls f.
func (f NativeFunc) Run(ctx context.Context, inputs any) (any, error) { return f(ctx, inputs) }

// Echo is the SPEC `echo` node: {"value": s} -> {"value": s}. Like blok-rs
// (which moves the value out with take()), it never copies the string.
func Echo() NativeNode {
	return NativeFunc(func(_ context.Context, inputs any) (any, error) {
		m, _ := inputs.(map[string]any)
		value, ok := m["value"]
		if !ok {
			return nil, NewNodeError("ECHO_MISSING_VALUE", "echo: input `value` is required")
		}
		return map[string]any{"value": value}, nil
	})
}
