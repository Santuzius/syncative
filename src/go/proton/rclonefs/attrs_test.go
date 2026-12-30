package rclonefs

import (
	"context"
	"testing"
)

// TestAttributesAreFetchedAgainAfterAnError: a file whose attributes couldn't be fetched (here: not signed in yet) gets them on a later call instead of keeping the error.
func TestAttributesAreFetchedAgainAfterAnError(t *testing.T) {
	fakeProton(t)
	o := &Object{fs: &Fs{name: "P"}}
	if _, err := o.fileAttrs(context.Background()); err == nil {
		t.Fatal("no session, yet attributes")
	}

	signIn(t, "P", "uid-1", "refresh-1")
	attrs, err := o.fileAttrs(context.Background())
	if err != nil || attrs == nil {
		t.Fatalf("after signing in: %v, %v", attrs, err)
	}
}
