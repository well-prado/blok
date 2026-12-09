// Benchmark worker for the cross-core benchmark (benchmarks/cores/SPEC.md).
//
// Serves one node, `echo`: input {value} -> output {value}. Built against this
// repo's own Go SDK (go.mod `replace` points at sdks/go) and started through
// the SDK's normal entry point, blok.ListenAndServe, which reads its config
// from the environment exactly as `blokctl dev` sets it:
//
//	BLOK_TRANSPORT=grpc GRPC_PORT=50101 HOST=127.0.0.1 ./echo-worker
package main

import (
	"log"

	blok "github.com/nickincloud/blok-go"
)

// EchoIO is both the input and the output of the echo node.
type EchoIO struct {
	Value string `json:"value"`
}

func main() {
	registry := blok.NewNodeRegistry()
	registry.Register("echo", blok.DefineNode("echo", "Returns its input unchanged (benchmark node)",
		func(_ *blok.Context, in EchoIO) (EchoIO, error) {
			return EchoIO{Value: in.Value}, nil
		}))

	if err := blok.ListenAndServe(registry); err != nil {
		log.Fatalf("echo worker: %v", err)
	}
}
