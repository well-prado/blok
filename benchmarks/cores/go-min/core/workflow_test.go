package core

import (
	"strconv"
	"strings"
	"testing"
)

func TestEchoKParses(t *testing.T) {
	for _, k := range []int{1, 2, 10} {
		def, err := ParseWorkflow([]byte(EchoKWorkflowJSON(k, "runtime.rust")))
		if err != nil {
			t.Fatal(err)
		}
		if len(def.Steps) != k || def.Name != "echo-"+strconv.Itoa(k) || def.Version != "1.0.0" {
			t.Fatalf("def = %+v", def)
		}
		first := def.Steps[0].Inputs.(Object).Fields[0].Expr.(Ref)
		if first.Root != RootTriggerBody || len(first.Path) != 1 || first.Path[0].Key != "value" {
			t.Fatalf("step 1 ref = %+v", first)
		}
		if k > 1 {
			r := def.Steps[k-1].Inputs.(Object).Fields[0].Expr.(Ref)
			if r.Root != RootStep || r.Step != k-2 {
				t.Fatalf("step K ref = %+v", r)
			}
		}
		if def.Steps[0].NodeType.TypeString() != "runtime.rust" {
			t.Fatal(def.Steps[0].NodeType)
		}
	}
}

func TestRejections(t *testing.T) {
	step := func(extra string) string {
		return `{"name":"w","steps":[{"id":"a","use":"echo","type":"module"` + extra + `}]}`
	}
	cases := map[string]string{
		`[]`:                                  "$: workflow must be a JSON object",
		`{"name":"w","steps":[],"nodes":{}}`:  "$.nodes: the v1",
		`{"name":"w","steps":[],"zzz":1}`:     "$.zzz: unsupported top-level key",
		`{"steps":[]}`:                        "$.name: required non-empty string",
		`{"name":"w","version":1,"steps":[]}`: "$.version: must be a string",
		`{"name":"w","steps":[]}`:             "$.steps: must contain at least one step",
		step(`,"if":true`):                    "$.steps[0].if: unsupported step key",
		step(`,"inputs":[]`):                  "$.steps[0].inputs: must be an object",
		`{"name":"w","steps":[{"id":"@a","use":"echo","type":"module"}]}`:  "reserved",
		`{"name":"w","steps":[{"id":"a","use":"echo","type":"python3"}]}`:  "unsupported type `python3`",
		step(`,"inputs":{"v":"js/1"}`):                                     "legacy expression strings",
		step(`,"inputs":{"v":{"$tpl":"x"}}`):                               "$tpl",
		step(`,"inputs":{"v":{"$ref":{"step":"a"}}}`):                      "unknown step `a`",
		step(`,"inputs":{"v":{"$ref":{"step":"@trigger","path":["x"]}}}`):  "unsupported @trigger field `x`",
		step(`,"inputs":{"v":{"$ref":{"step":"@trigger","path":[1.0]}}}`):  "path segments must be strings or non-negative integers",
		step(`,"inputs":{"v":{"$ref":{"step":"@error"}}}`):                 "@error refs",
		step(`,"inputs":{"v":{"$ref":{"step":"@trigger"},"x":1}}`):         "must have no other keys",
		`{"name":"w","steps":[{"id":"a","use":"echo","type":"module"}]} x`: "not valid JSON",
	}
	for doc, want := range cases {
		_, err := ParseWorkflow([]byte(doc))
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Errorf("%s: err = %v, want %q", doc, err, want)
		}
	}
}

func TestResolve(t *testing.T) {
	doc := `{"name":"w","steps":[
		{"id":"a","use":"echo","type":"module","inputs":{"value":{"$ref":{"step":"@trigger","path":["body","value"]}}}},
		{"id":"b","use":"echo","type":"module","inputs":{
			"lit":{"n":[1,2]},
			"whole":{"$ref":{"step":"a","path":[]}},
			"missing":{"$ref":{"step":"a","path":["nope",3]}},
			"q":{"$ref":{"step":"@trigger","path":["query"]}},
			"arr":[{"$ref":{"step":"@trigger","path":["body","list",1]}}]}}]}`
	def, err := ParseWorkflow([]byte(doc))
	if err != nil {
		t.Fatal(err)
	}
	input := map[string]any{"value": "v", "list": []any{"x", "y"}}
	out0 := map[string]any{"value": "v"}
	got := def.Steps[1].Inputs.Resolve(input, []any{out0}).(map[string]any)
	if got["missing"] != nil || len(got["q"].(map[string]any)) != 0 || got["arr"].([]any)[0] != "y" {
		t.Fatalf("resolved = %v", got)
	}
	whole := got["whole"].(map[string]any)
	whole["value"] = "changed" // a node owns its inputs: the step output must not change
	if out0["value"] != "v" {
		t.Fatal("resolve must copy maps")
	}
	lit := got["lit"].(map[string]any)
	lit["n"].([]any)[0] = "changed"
	again := def.Steps[1].Inputs.Resolve(input, []any{out0}).(map[string]any)
	if again["lit"].(map[string]any)["n"].([]any)[0] == "changed" {
		t.Fatal("literals must be copied per run")
	}
}
