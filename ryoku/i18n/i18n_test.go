package i18n

import "testing"

// English is the only language: a lookup returns its string and a format fills
// in place, so a wrapped string reads exactly as it was written.
func TestTAndTfAreEnglish(t *testing.T) {
	if got := T("Power limit"); got != "Power limit" {
		t.Errorf("T(Power limit) = %q", got)
	}
	if got := Tf("formatting %s as %s", "/dev/sda1", "btrfs"); got != "formatting /dev/sda1 as btrfs" {
		t.Errorf("Tf = %q", got)
	}
	if got := Tf("%d stream(s) on the default sink %s", 2, "alsa"); got != "2 stream(s) on the default sink alsa" {
		t.Errorf("Tf with a number = %q", got)
	}
}

// Selecting a language leaves English in force and says so, so a caller that
// still passes a code gets a truthful answer rather than a silent switch.
func TestUseKeepsEnglish(t *testing.T) {
	for _, code := range []string{"", "auto", "Auto", "en", "pl", "Español"} {
		if got := Use(code); got != "en" {
			t.Errorf("Use(%q) = %q, want en", code, got)
		}
	}
	if got := Lang(); got != "en" {
		t.Errorf("Lang = %q, want en", got)
	}
	if RTL() {
		t.Error("English is left to right, so RTL must be false")
	}
}
