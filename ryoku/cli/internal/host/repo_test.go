package host

import "testing"

// Redku publishes no package repository, so the probe the dev deploy runs
// always reports absent, and the upstream channel verbs are gone.
func TestRepoChannelReportsAbsent(t *testing.T) {
	app, _, _ := testApp(&fakeRunner{}, map[string]string{})
	if code := app.Repo([]string{"channel"}); code != ExitAbsent {
		t.Fatalf("repo channel = %d, want %d", code, ExitAbsent)
	}
	for _, args := range [][]string{{}, {"sync"}, {"set-channel", "stable"}, {"channel", "extra"}} {
		if code := app.Repo(args); code != ExitUsage {
			t.Fatalf("repo %v = %d, want %d", args, code, ExitUsage)
		}
	}
}
