// Package driveactivity tells whoever waits that a network drive starts moving a file, so Syncative asks for the drives' transfers (syncative/drive-transfers) only while something moves instead of on a timer.
package driveactivity

import "context"

// started holds at most one wake-up: starts while nobody waits fold into one.
var started = make(chan struct{}, 1)

// Started records that a network drive opens a file of the remote to download it or starts an upload.
func Started() {
	select {
	case started <- struct{}{}:
	default:
	}
}

// Wait returns once a drive started moving a file since the last call returned, or when ctx ends.
func Wait(ctx context.Context) error {
	select {
	case <-started:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}
