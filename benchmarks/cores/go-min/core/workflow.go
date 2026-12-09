// Package core is go-min: a minimal Blok workflow core in Go that mirrors
// blok-rs (~/Projects/blok-core-rs) design-for-design, so the core benchmark
// (benchmarks/cores/SPEC.md) can separate the language from the design.
//
// This file is the parser for the subset of Blok's JSON workflow format that
// echo-K needs (mirror of blok-rs src/workflow.rs). Supported shape (Blok
// "v2" inline steps):
//
//	{
//	  "name": "echo-2",
//	  "version": "1.0.0",
//	  "trigger": { "http": { "method": "POST", "path": "/echo" } },
//	  "steps": [
//	    { "id": "echo-1", "use": "echo", "type": "runtime.rust",
//	      "inputs": { "value": { "$ref": { "step": "@trigger", "path": ["body", "value"] } } } },
//	    { "id": "echo-2", "use": "echo", "type": "runtime.rust",
//	      "inputs": { "value": { "$ref": { "step": "echo-1", "path": ["value"] } } } }
//	  ]
//	}
//
// Anything outside the subset is rejected with an error instead of being
// silently ignored.
//
// JSON values are what encoding/json produces for `any`: map[string]any,
// []any, string, float64, bool and nil. The workflow DOCUMENT is decoded with
// UseNumber, so its numeric literals are json.Number (this keeps the integer
// check on $ref path indices exact, like serde_json's as_u64).
package core

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"sort"
	"strconv"
	"strings"
)

// WorkflowError is raised while parsing a workflow document.
type WorkflowError struct {
	// JSON is set when the document is not valid JSON; Msg is the decoder error.
	JSON bool
	At   string
	Msg  string
}

func (e *WorkflowError) Error() string {
	if e.JSON {
		return "workflow JSON is not valid JSON: " + e.Msg
	}
	return e.At + ": " + e.Msg
}

func invalid(at, msg string) *WorkflowError { return &WorkflowError{At: at, Msg: msg} }

// NodeKind says where a step's node runs.
type NodeKind int

const (
	// KindModule is `"type": "module"`: a node registered in the core's own
	// language (a Go function).
	KindModule NodeKind = iota
	// KindRuntime is `"type": "runtime.<kind>"`: a node served by a runtime
	// adapter registered for <kind> (here: a gRPC SDK worker).
	KindRuntime
)

// NodeType is a parsed step `type`.
type NodeType struct {
	Kind    NodeKind
	Runtime string // <kind> for KindRuntime
}

// ParseNodeType parses "module" or "runtime.<kind>".
func ParseNodeType(s string) (NodeType, bool) {
	if s == "module" {
		return NodeType{Kind: KindModule}, true
	}
	if kind, ok := strings.CutPrefix(s, "runtime."); ok && kind != "" {
		return NodeType{Kind: KindRuntime, Runtime: kind}, true
	}
	return NodeType{}, false
}

// TypeString is the string Blok puts on the wire as NodeRef.type.
func (t NodeType) TypeString() string {
	if t.Kind == KindModule {
		return "module"
	}
	return "runtime." + t.Runtime
}

// PathSeg is one segment of a $ref path: an object key or an array index.
type PathSeg struct {
	IsIndex bool
	Key     string
	Index   uint64
}

// RefRoot is what a $ref reads from.
type RefRoot int

const (
	// RootTriggerBody is {"step": "@trigger", "path": ["body", ...]}: the run input.
	RootTriggerBody RefRoot = iota
	// RootTriggerEmpty is {"step": "@trigger", "path": ["params"|"query"|"headers", ...]}.
	// Runs start from the core's own API, so these are always {}.
	RootTriggerEmpty
	// RootStep is {"step": "<id>", ...}: the output of an earlier step (by index).
	RootStep
)

// InputExpr is a step's input mapping, compiled at load time. blok-rs uses an
// enum and a match; the Go equivalent is an interface with one type per case.
type InputExpr interface {
	// Resolve builds the node's inputs for one run. input is the run input
	// (trigger body); outputs[i] is the output of step i. A path that does
	// not exist resolves to nil.
	Resolve(input any, outputs []any) any
}

// Literal is a subtree with no references; copied as a whole at run time.
type Literal struct{ Value any }

// Ref is a structural reference.
type Ref struct {
	Root RefRoot
	Step int // for RootStep
	Path []PathSeg
}

// Field is one key of an Object expression.
type Field struct {
	Key  string
	Expr InputExpr
}

// Object is an object with at least one reference inside.
type Object struct{ Fields []Field }

// Array is an array with at least one reference inside.
type Array struct{ Items []InputExpr }

// Resolve returns a deep copy of the literal (blok-rs clones it).
func (l Literal) Resolve(_ any, _ []any) any { return CloneValue(l.Value) }

// Resolve reads the referenced value.
func (r Ref) Resolve(input any, outputs []any) any {
	var base any
	switch r.Root {
	case RootTriggerBody:
		base = input
	case RootTriggerEmpty:
		return walk(map[string]any{}, r.Path)
	case RootStep:
		if r.Step >= len(outputs) {
			return nil
		}
		base = outputs[r.Step]
	}
	return walk(base, r.Path)
}

// Resolve builds a new map.
func (o Object) Resolve(input any, outputs []any) any {
	m := make(map[string]any, len(o.Fields))
	for _, f := range o.Fields {
		m[f.Key] = f.Expr.Resolve(input, outputs)
	}
	return m
}

// Resolve builds a new slice.
func (a Array) Resolve(input any, outputs []any) any {
	out := make([]any, len(a.Items))
	for i, e := range a.Items {
		out[i] = e.Resolve(input, outputs)
	}
	return out
}

func walk(base any, path []PathSeg) any {
	cur := base
	for _, seg := range path {
		switch v := cur.(type) {
		case map[string]any:
			if seg.IsIndex {
				return nil
			}
			next, ok := v[seg.Key]
			if !ok {
				return nil
			}
			cur = next
		case []any:
			if !seg.IsIndex || seg.Index >= uint64(len(v)) {
				return nil
			}
			cur = v[seg.Index]
		default:
			return nil
		}
	}
	return CloneValue(cur)
}

// CloneValue is go-min's equivalent of serde_json's Value::clone: maps and
// slices are deep-copied, so a node owns its inputs and step outputs are never
// mutated through them. Scalars are returned as they are: Go strings are
// immutable, so sharing one is semantically a copy, and NO string bytes are
// copied (blok-rs copies the P bytes of the referenced string on every step).
func CloneValue(v any) any {
	switch x := v.(type) {
	case map[string]any:
		m := make(map[string]any, len(x))
		for k, e := range x {
			m[k] = CloneValue(e)
		}
		return m
	case []any:
		a := make([]any, len(x))
		for i, e := range x {
			a[i] = CloneValue(e)
		}
		return a
	default:
		return v
	}
}

// StepDef is a parsed step.
type StepDef struct {
	ID       string // `id`; sent as StepInfo.name
	Node     string // `use`; sent as NodeRef.name
	NodeType NodeType
	Inputs   InputExpr
}

// WorkflowDef is a parsed workflow.
type WorkflowDef struct {
	Name    string
	Version string
	Steps   []StepDef
}

var (
	topLevelKeys = map[string]bool{"$schema": true, "name": true, "version": true, "description": true, "trigger": true, "steps": true}
	stepKeys     = map[string]bool{"id": true, "use": true, "type": true, "inputs": true, "description": true}
)

// sortedKeys returns m's keys in byte order. serde_json (without
// preserve_order) keeps object keys in a BTreeMap, so blok-rs visits them
// sorted; sorting here reports the same first error.
func sortedKeys(m map[string]any) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

// ParseWorkflow parses a Blok JSON workflow (supported subset only).
func ParseWorkflow(data []byte) (*WorkflowDef, error) {
	dec := json.NewDecoder(bytes.NewReader(data))
	dec.UseNumber()
	var doc any
	if err := dec.Decode(&doc); err != nil {
		return nil, &WorkflowError{JSON: true, Msg: err.Error()}
	}
	// serde_json::from_str rejects trailing characters; so does go-min.
	if _, err := dec.Token(); !errors.Is(err, io.EOF) {
		return nil, &WorkflowError{JSON: true, Msg: "trailing characters after the JSON value"}
	}
	return ParseWorkflowValue(doc)
}

func nonEmptyString(m map[string]any, key string) (string, bool) {
	s, ok := m[key].(string)
	return s, ok && s != ""
}

// ParseWorkflowValue parses an already-decoded workflow document.
func ParseWorkflowValue(doc any) (*WorkflowDef, error) {
	obj, ok := doc.(map[string]any)
	if !ok {
		return nil, invalid("$", "workflow must be a JSON object")
	}
	for _, key := range sortedKeys(obj) {
		if key == "nodes" {
			return nil, invalid("$.nodes", "the v1 {steps, nodes} shape is not supported; use inline steps[].inputs (Blok v2)")
		}
		if !topLevelKeys[key] {
			return nil, invalid("$."+key, "unsupported top-level key")
		}
	}
	name, ok := nonEmptyString(obj, "name")
	if !ok {
		return nil, invalid("$.name", "required non-empty string")
	}
	version := ""
	if v, present := obj["version"]; present {
		s, isStr := v.(string)
		if !isStr {
			return nil, invalid("$.version", "must be a string")
		}
		version = s
	}
	stepsJSON, ok := obj["steps"].([]any)
	if !ok {
		return nil, invalid("$.steps", "required array")
	}
	if len(stepsJSON) == 0 {
		return nil, invalid("$.steps", "must contain at least one step")
	}

	ids := make(map[string]int, len(stepsJSON))
	steps := make([]StepDef, 0, len(stepsJSON))
	for i, step := range stepsJSON {
		at := fmt.Sprintf("$.steps[%d]", i)
		s, ok := step.(map[string]any)
		if !ok {
			return nil, invalid(at, "step must be an object")
		}
		for _, key := range sortedKeys(s) {
			if !stepKeys[key] {
				return nil, invalid(at+"."+key, "unsupported step key (go-min supports only sequential steps: id, use, type, inputs)")
			}
		}
		id, ok := nonEmptyString(s, "id")
		if !ok {
			return nil, invalid(at+".id", "required non-empty string")
		}
		if strings.HasPrefix(id, "@") {
			return nil, invalid(at+".id", "step ids starting with '@' are reserved")
		}
		if _, dup := ids[id]; dup {
			return nil, invalid(at+".id", fmt.Sprintf("duplicate step id `%s`", id))
		}
		node, ok := nonEmptyString(s, "use")
		if !ok {
			return nil, invalid(at+".use", "required non-empty string")
		}
		typeStr, ok := s["type"].(string)
		if !ok {
			return nil, invalid(at+".type", `required string ("module" or "runtime.<kind>")`)
		}
		nodeType, ok := ParseNodeType(typeStr)
		if !ok {
			return nil, invalid(at+".type", fmt.Sprintf("unsupported type `%s` (expected \"module\" or \"runtime.<kind>\")", typeStr))
		}
		var inputs InputExpr
		switch v, present := s["inputs"]; {
		case !present:
			inputs = Literal{Value: map[string]any{}}
		default:
			if _, isObj := v.(map[string]any); !isObj {
				return nil, invalid(at+".inputs", "must be an object")
			}
			e, err := compileInput(v, ids, at+".inputs")
			if err != nil {
				return nil, err
			}
			inputs = e
		}
		ids[id] = i
		steps = append(steps, StepDef{ID: id, Node: node, NodeType: nodeType, Inputs: inputs})
	}
	return &WorkflowDef{Name: name, Version: version, Steps: steps}, nil
}

// compileInput compiles one input value. ids holds only the steps BEFORE the
// current one, so forward and self references fail here.
func compileInput(v any, ids map[string]int, at string) (InputExpr, error) {
	switch x := v.(type) {
	case map[string]any:
		if r, ok := x["$ref"]; ok {
			if len(x) != 1 {
				return nil, invalid(at, `a {"$ref"} node must have no other keys`)
			}
			return compileRef(r, ids, at+".$ref")
		}
		if _, ok := x["$tpl"]; ok {
			return nil, invalid(at, `{"$tpl"} string templates are not supported by go-min`)
		}
		fields := make([]Field, 0, len(x))
		allLiteral := true
		for _, k := range sortedKeys(x) {
			e, err := compileInput(x[k], ids, at+"."+k)
			if err != nil {
				return nil, err
			}
			_, lit := e.(Literal)
			allLiteral = allLiteral && lit
			fields = append(fields, Field{Key: k, Expr: e})
		}
		if allLiteral {
			return Literal{Value: v}, nil
		}
		return Object{Fields: fields}, nil
	case []any:
		items := make([]InputExpr, 0, len(x))
		allLiteral := true
		for i, child := range x {
			e, err := compileInput(child, ids, fmt.Sprintf("%s[%d]", at, i))
			if err != nil {
				return nil, err
			}
			_, lit := e.(Literal)
			allLiteral = allLiteral && lit
			items = append(items, e)
		}
		if allLiteral {
			return Literal{Value: v}, nil
		}
		return Array{Items: items}, nil
	case string:
		if strings.HasPrefix(x, "js/") || strings.Contains(x, "${") {
			return nil, invalid(at, `legacy expression strings (js/..., ${...}) are not supported; use {"$ref"}`)
		}
		return Literal{Value: v}, nil
	default:
		return Literal{Value: v}, nil
	}
}

func compileRef(r any, ids map[string]int, at string) (InputExpr, error) {
	obj, ok := r.(map[string]any)
	if !ok {
		return nil, invalid(at, "must be an object {step, path}")
	}
	for _, key := range sortedKeys(obj) {
		if key != "step" && key != "path" {
			return nil, invalid(at+"."+key, "unsupported $ref key")
		}
	}
	step, ok := obj["step"].(string)
	if !ok {
		return nil, invalid(at+".step", "required string")
	}
	var path []PathSeg
	if p, present := obj["path"]; present {
		segs, isArr := p.([]any)
		if !isArr {
			return nil, invalid(at+".path", "must be an array")
		}
		for i, seg := range segs {
			switch s := seg.(type) {
			case string:
				path = append(path, PathSeg{Key: s})
			case json.Number:
				n, err := strconv.ParseUint(s.String(), 10, 64)
				if err != nil {
					return nil, invalid(fmt.Sprintf("%s.path[%d]", at, i), "path segments must be strings or non-negative integers")
				}
				path = append(path, PathSeg{IsIndex: true, Index: n})
			default:
				return nil, invalid(fmt.Sprintf("%s.path[%d]", at, i), "path segments must be strings or non-negative integers")
			}
		}
	}

	switch step {
	case "@trigger":
		if len(path) == 0 || path[0].IsIndex {
			return nil, invalid(at+".path", `@trigger paths must start with "body", "params", "query" or "headers"`)
		}
		var root RefRoot
		switch path[0].Key {
		case "body":
			root = RootTriggerBody
		case "params", "query", "headers":
			root = RootTriggerEmpty
		default:
			return nil, invalid(at+".path[0]", fmt.Sprintf("unsupported @trigger field `%s`", path[0].Key))
		}
		return Ref{Root: root, Path: path[1:]}, nil
	case "@error":
		return nil, invalid(at+".step", "@error refs (tryCatch) are not supported")
	default:
		i, ok := ids[step]
		if !ok {
			return nil, invalid(at+".step", fmt.Sprintf("unknown step `%s` (a $ref must name an EARLIER step or @trigger)", step))
		}
		return Ref{Root: RootStep, Step: i, Path: path}, nil
	}
}

// EchoKWorkflowJSON generates the echo-K workflow from SPEC.md as Blok JSON:
// K sequential `echo` steps; step 1 reads `value` from the run input, step i
// from step i-1. The output is byte-identical to `blok-rs gen-echo` (sorted
// keys, 2-space indent, no trailing newline).
func EchoKWorkflowJSON(k int, nodeType string) string {
	if k < 1 {
		panic("echo-K needs at least one step")
	}
	steps := make([]any, 0, k)
	for i := 1; i <= k; i++ {
		var source map[string]any
		if i == 1 {
			source = map[string]any{"$ref": map[string]any{"step": "@trigger", "path": []any{"body", "value"}}}
		} else {
			source = map[string]any{"$ref": map[string]any{"step": fmt.Sprintf("echo-%d", i-1), "path": []any{"value"}}}
		}
		steps = append(steps, map[string]any{
			"id":     fmt.Sprintf("echo-%d", i),
			"use":    "echo",
			"type":   nodeType,
			"inputs": map[string]any{"value": source},
		})
	}
	doc := map[string]any{
		"name":        fmt.Sprintf("echo-%d", k),
		"version":     "1.0.0",
		"description": "SPEC.md echo-K: K sequential echo steps",
		"trigger":     map[string]any{"http": map[string]any{"method": "POST", "path": fmt.Sprintf("/echo-%d", k), "accept": "application/json"}},
		"steps":       steps,
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	enc.SetIndent("", "  ")
	if err := enc.Encode(doc); err != nil {
		panic(err)
	}
	return strings.TrimSuffix(buf.String(), "\n")
}
