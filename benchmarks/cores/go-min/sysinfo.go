// Process and machine facts for the bench report (mirror of blok-rs src/sysinfo.rs).

package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"
)

// rssMB is the current resident set size of this process in MiB, from
// `ps -o rss= -p <pid>` (KiB). On macOS ps reads the same mach task_info
// resident_size that blok-rs reads through the memory-stats crate.
func rssMB() float64 {
	out, err := exec.Command("ps", "-o", "rss=", "-p", strconv.Itoa(os.Getpid())).Output()
	if err != nil {
		return 0
	}
	kib, err := strconv.ParseFloat(strings.TrimSpace(string(out)), 64)
	if err != nil {
		return 0
	}
	return kib / 1024
}

func sysctl(name string) string {
	out, err := exec.Command("sysctl", "-n", name).Output()
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

// machine is e.g. "Apple M4, 10 cores, 24 GB".
func machine() string {
	cpu := sysctl("machdep.cpu.brand_string")
	if cpu == "" {
		cpu = runtime.GOARCH
	}
	cores := sysctl("hw.ncpu")
	if cores == "" {
		cores = strconv.Itoa(runtime.NumCPU())
	}
	mem := "? GB"
	if b, err := strconv.ParseUint(sysctl("hw.memsize"), 10, 64); err == nil {
		mem = strconv.FormatUint(b/(1024*1024*1024), 10) + " GB"
	}
	return cpu + ", " + cores + " cores, " + mem
}

// utcNow is an RFC 3339 UTC timestamp, second precision.
func utcNow() string { return time.Now().UTC().Format("2006-01-02T15:04:05Z") }

// goVersion is e.g. "go 1.27.1" (same shape as the newblok-go report).
func goVersion() string { return "go " + strings.TrimPrefix(runtime.Version(), "go") }

// repoCommit is the blok-bench HEAD short sha (8 chars, like blok-ts). The
// repo is found from the executable's directory (bin/ inside go-min), then
// the working directory.
func repoCommit() string {
	var dirs []string
	if exe, err := os.Executable(); err == nil {
		dirs = append(dirs, filepath.Dir(exe))
	}
	if wd, err := os.Getwd(); err == nil {
		dirs = append(dirs, wd)
	}
	for _, d := range dirs {
		out, err := exec.Command("git", "-C", d, "rev-parse", "--short=8", "HEAD").Output()
		if err == nil {
			if s := strings.TrimSpace(string(out)); s != "" {
				return s
			}
		}
	}
	return "unknown"
}
