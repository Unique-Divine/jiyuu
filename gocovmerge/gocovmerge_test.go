package main

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestMergeCoverageProfiles(t *testing.T) {
	for _, tc := range []struct {
		mode  string
		count int
	}{
		{"set", 1},
		{"count", 2},
		{"atomic", 2},
	} {
		t.Run(tc.mode, func(t *testing.T) {
			first := writeProfile(t, tc.mode, "b.go:1.1,2.1 1 1\na.go:1.1,2.1 1 1\n")
			second := writeProfile(t, tc.mode, "a.go:1.1,2.1 1 1\na.go:3.1,4.1 1 1\n")

			profiles, mode, err := mergeAll([]string{first, second})
			if err != nil {
				t.Fatal(err)
			}
			var output bytes.Buffer
			if err := dumpProfiles(profiles, mode, &output); err != nil {
				t.Fatal(err)
			}
			want := fmt.Sprintf("mode: %s\na.go:1.1,2.1 1 %d\na.go:3.1,4.1 1 1\nb.go:1.1,2.1 1 1\n", tc.mode, tc.count)
			if output.String() != want {
				t.Errorf("merged profile:\n%s\nwant:\n%s", output.String(), want)
			}
		})
	}
}

func TestRejectMixedCoverageModes(t *testing.T) {
	first := writeProfile(t, "count", "a.go:1.1,2.1 1 1\n")
	second := writeProfile(t, "atomic", "b.go:1.1,2.1 1 1\n")
	if _, _, err := mergeAll([]string{first, second}); err == nil || !strings.Contains(err.Error(), "different modes") {
		t.Fatalf("expected a mixed-mode error, got %v", err)
	}
}

func writeProfile(t *testing.T, mode, blocks string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "profile.out")
	if err := os.WriteFile(path, []byte("mode: "+mode+"\n"+blocks), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}
