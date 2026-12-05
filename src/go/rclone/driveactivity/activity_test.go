package driveactivity

import (
	"context"
	"testing"
	"time"
)

// TestStartsFoldIntoOneWakeUp: starts while nobody waits wake the next Wait once, and a Wait after that blocks until the next start.
func TestStartsFoldIntoOneWakeUp(t *testing.T) {
	Started()
	Started()
	if err := Wait(context.Background()); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	if err := Wait(ctx); err == nil {
		t.Fatal("a second Wait returned without a start")
	}
	go func() {
		time.Sleep(5 * time.Millisecond)
		Started()
	}()
	if err := Wait(context.Background()); err != nil {
		t.Fatal(err)
	}
}
