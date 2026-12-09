package core

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"
)

func TestInprocEchoK(t *testing.T) {
	e := NewEngine().RegisterNative("echo", Echo())
	for _, k := range []int{1, 10} {
		for _, p := range []int{1024, 65536} {
			wf, err := e.LoadJSON([]byte(EchoKWorkflowJSON(k, "module")))
			if err != nil {
				t.Fatal(err)
			}
			want := strings.Repeat("x", p)
			var wg sync.WaitGroup
			errs := make(chan error, 64)
			for range 64 {
				wg.Add(1)
				go func() {
					defer wg.Done()
					res, err := wf.Run(context.Background(), map[string]any{"value": want})
					if err != nil {
						errs <- err
						return
					}
					if res.(map[string]any)["value"] != want {
						errs <- errors.New("wrong value")
					}
				}()
			}
			wg.Wait()
			close(errs)
			for err := range errs {
				t.Fatalf("K=%d P=%d: %v", k, p, err)
			}
		}
	}
}

func TestRunAndBindErrors(t *testing.T) {
	e := NewEngine().RegisterNative("echo", Echo())
	wf, err := e.LoadJSON([]byte(`{"name":"w","steps":[{"id":"a","use":"echo","type":"module","inputs":{"other":1}}]}`))
	if err != nil {
		t.Fatal(err)
	}
	_, err = wf.Run(context.Background(), map[string]any{})
	var re *RunError
	if !errors.As(err, &re) || re.Step != "a" || re.Index != 0 || re.Err.Code != "ECHO_MISSING_VALUE" {
		t.Fatalf("err = %v", err)
	}
	if _, err := e.LoadJSON([]byte(EchoKWorkflowJSON(1, "runtime.go"))); err == nil || !strings.Contains(err.Error(), "no runtime adapter is registered for `runtime.go`") {
		t.Fatalf("err = %v", err)
	}
	if _, err := NewEngine().LoadJSON([]byte(EchoKWorkflowJSON(1, "module"))); err == nil || !strings.Contains(err.Error(), "no module node named `echo`") {
		t.Fatalf("err = %v", err)
	}
}
