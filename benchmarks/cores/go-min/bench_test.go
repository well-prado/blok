package main

import "testing"

func TestNearestRank(t *testing.T) {
	s := make([]int64, 100)
	for i := range s {
		s[i] = int64(i + 1)
	}
	for _, c := range []struct {
		p    float64
		want int64
	}{{50, 50}, {90, 90}, {99, 99}, {100, 100}} {
		if got := nearestRank(s, c.p); got != c.want {
			t.Errorf("p%.0f = %d", c.p, got)
		}
	}
	if nearestRank([]int64{7}, 50) != 7 || nearestRank(nil, 50) != 0 {
		t.Error("edge cases")
	}
}

func TestMatrixAndCountsFollowSpec(t *testing.T) {
	if len(cellsFor(Inproc)) != 5 || len(cellsFor(GrpcRust)) != 5 || len(cellsFor(GrpcGo)) != 4 || len(cellsFor(GrpcPython3)) != 4 {
		t.Fatal("matrix")
	}
	big := Cell{Steps: 10, Payload: 65536, Mode: Seq}
	if w, r := counts(big, false); w != 200 || r != 500 {
		t.Fatal("big")
	}
	if w, r := counts(Cell{1, 1024, Seq}, false); w != 200 || r != 2000 {
		t.Fatal("seq")
	}
	if w, r := counts(Cell{1, 1024, C64}, false); w != 200 || r != 5000 {
		t.Fatal("c64")
	}
	if w, r := counts(Cell{1, 1024, C64}, true); w != 20 || r != 500 {
		t.Fatal("quick")
	}
}
