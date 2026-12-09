// `type: "runtime.<kind>"` nodes served by a Blok SDK worker over
// blok.runtime.v1.NodeRuntime/Execute (unary). Mirror of blok-rs
// src/adapters/grpc.rs, with grpc-go and Blok's own generated Go stubs
// (sdks/go/genpb).
//
// | field    | Blok (blok-ts)                                   | blok-rs / go-min                 |
// |----------|--------------------------------------------------|----------------------------------|
// | node     | {name: <use>, type: <step type>, version: ""}    | same                             |
// | inputs   | JSON.stringify(resolvedInputs), UNWRAPPED        | JSON bytes, unwrapped            |
// | step     | {name: <step id>, index, total, depth: 0}        | same                             |
// | trigger  | request body/headers/params/...                  | not sent                         |
// | state    | previous_output empty, vars "{}", env            | not sent                         |
// | workflow | {run_id, name, path, version: "", started_at}    | {run_id, name}                   |
// | options  | {deadline_ms: 30000, capture_metrics: true}      | same, plus a 30 s call deadline  |
//
// Response: success -> data JSON-decoded (empty bytes -> nil); !success ->
// the structured NodeError becomes an ErrNode NodeError.

package core

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"strconv"
	"time"

	runtimev1 "github.com/nickincloud/blok-go/genpb/blok/runtime/v1"
	"google.golang.org/grpc"
	"google.golang.org/grpc/backoff"
	"google.golang.org/grpc/connectivity"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
)

const (
	// DefaultDeadlineMs is Blok's default per-call deadline (GRPC_DEFAULTS.DEFAULT_DEADLINE_MS).
	DefaultDeadlineMs = 30_000
	// MaxMessageBytes is Blok's default max message size (GRPC_DEFAULTS.MAX_MESSAGE_BYTES).
	MaxMessageBytes = 16 * 1024 * 1024
	// connectTimeout matches blok-rs's Endpoint::connect_timeout(2 s).
	connectTimeout = 2 * time.Second
)

// GrpcRuntime is one worker endpoint. It holds ONE *grpc.ClientConn (one
// HTTP/2 connection, multiplexed), created once and shared by every call.
type GrpcRuntime struct {
	conn     *grpc.ClientConn
	client   runtimev1.NodeRuntimeClient
	target   string
	deadline time.Duration
}

// Connect dials host:port and waits (up to 2 s) until the connection is
// READY, so a worker that is not listening fails fast (blok-rs: eager
// Endpoint::connect).
func Connect(host string, port int, deadlineMs int64) (*GrpcRuntime, error) {
	g, err := ConnectLazy(host, port, deadlineMs)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(context.Background(), connectTimeout)
	defer cancel()
	g.conn.Connect()
	for s := g.conn.GetState(); s != connectivity.Ready; s = g.conn.GetState() {
		if !g.conn.WaitForStateChange(ctx, s) {
			_ = g.conn.Close()
			return nil, fmt.Errorf("connect %s: not READY after %s (state %s)", g.target, connectTimeout, s)
		}
	}
	return g, nil
}

// ConnectLazy creates the client without connecting (first call connects).
func ConnectLazy(host string, port int, deadlineMs int64) (*GrpcRuntime, error) {
	target := net.JoinHostPort(host, strconv.Itoa(port))
	conn, err := grpc.NewClient(target,
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithDefaultCallOptions(
			grpc.MaxCallRecvMsgSize(MaxMessageBytes),
			grpc.MaxCallSendMsgSize(MaxMessageBytes),
		),
		grpc.WithConnectParams(grpc.ConnectParams{Backoff: backoff.DefaultConfig, MinConnectTimeout: connectTimeout}),
	)
	if err != nil {
		return nil, fmt.Errorf("client %s: %w", target, err)
	}
	return &GrpcRuntime{
		conn:     conn,
		client:   runtimev1.NewNodeRuntimeClient(conn),
		target:   target,
		deadline: time.Duration(deadlineMs) * time.Millisecond,
	}, nil
}

// Target is "host:port".
func (g *GrpcRuntime) Target() string { return g.target }

// Close closes the connection.
func (g *GrpcRuntime) Close() error { return g.conn.Close() }

// Health calls NodeRuntime/Health with a 2 s deadline.
func (g *GrpcRuntime) Health(ctx context.Context) (*runtimev1.HealthResponse, error) {
	ctx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	resp, err := g.client.Health(ctx, &runtimev1.HealthRequest{Service: "blok.runtime.v1.NodeRuntime"})
	if err != nil {
		st := status.Convert(err)
		return nil, fmt.Errorf("%s: %s", st.Code(), st.Message())
	}
	return resp, nil
}

// BuildRequest builds the wire request for one step (pure; exposed for tests).
// Exactly the fields blok-rs sets: node {name, type}, inputs, step, workflow
// {run_id, name}, options {deadline_ms, capture_metrics}. No trigger, no state.
func (g *GrpcRuntime) BuildRequest(node, typeStr string, call *StepCall, inputs any) (*runtimev1.ExecuteRequest, error) {
	data, err := json.Marshal(inputs)
	if err != nil {
		return nil, &NodeError{Kind: ErrCodec, Message: "encode inputs: " + err.Error()}
	}
	return &runtimev1.ExecuteRequest{
		Node:   &runtimev1.NodeRef{Name: node, Type: typeStr},
		Inputs: data,
		Step: &runtimev1.StepInfo{
			Name:  call.StepName,
			Index: int32(call.Index),
			Total: int32(call.Total),
			Depth: 0,
		},
		Workflow: &runtimev1.WorkflowInfo{RunId: call.RunID, Name: call.WorkflowName},
		Options: &runtimev1.ExecuteOptions{
			DeadlineMs:     g.deadline.Milliseconds(),
			CaptureMetrics: true,
		},
	}, nil
}

// Execute runs one step on the worker. The per-call deadline is a context
// deadline: grpc-go sends it as the grpc-timeout header and enforces it on
// the client (blok-rs: tonic Request::set_timeout, header + client timer).
func (g *GrpcRuntime) Execute(ctx context.Context, node, typeStr string, call *StepCall, inputs any) (any, error) {
	req, err := g.BuildRequest(node, typeStr, call, inputs)
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithTimeout(ctx, g.deadline)
	resp, err := g.client.Execute(ctx, req)
	cancel()
	if err != nil {
		st := status.Convert(err)
		return nil, &NodeError{Kind: ErrTransport, Message: fmt.Sprintf("%s (%s): %s", g.target, st.Code(), st.Message())}
	}
	if !resp.GetSuccess() {
		code, message := "NODE_ERROR", "worker returned success=false without an error"
		if e := resp.GetError(); e != nil {
			code, message = e.GetCode(), e.GetMessage()
		}
		return nil, &NodeError{Kind: ErrNode, Code: code, Message: message}
	}
	if len(resp.GetData()) == 0 {
		return nil, nil
	}
	var v any
	if err := json.Unmarshal(resp.GetData(), &v); err != nil {
		return nil, &NodeError{Kind: ErrCodec, Message: "decode data: " + err.Error()}
	}
	return v, nil
}
