package trash

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/rc"
)

func setOffline(t *testing.T, value bool) {
	t.Helper()
	if _, err := rcMountOffline(t.Context(), rc.Params{"offline": value}); err != nil {
		t.Fatal(err)
	}
}

// goOnlineAfter ends the test online, as the others expect it.
func goOnlineAfter(t *testing.T) {
	t.Helper()
	t.Cleanup(func() { _, _ = rcMountOffline(context.Background(), rc.Params{"offline": false}) })
}

// deadFs is a remote whose connection died: requests report on `started`, then hang until `release` closes, whatever becomes of their context. `canceled` gets their context's error.
type deadFs struct {
	fs.Fs
	started  chan struct{}
	release  chan struct{}
	canceled chan error
}

func (f *deadFs) hang(ctx context.Context) error {
	f.started <- struct{}{}
	<-f.release
	f.canceled <- ctx.Err()
	return errors.New("connection lost")
}

func (f *deadFs) List(ctx context.Context, _ string) (fs.DirEntries, error) {
	return nil, f.hang(ctx)
}

func (f *deadFs) NewObject(ctx context.Context, _ string) (fs.Object, error) {
	return nil, f.hang(ctx)
}

func (f *deadFs) Features() *fs.Features {
	features := *f.Fs.Features()
	features.About = func(ctx context.Context) (*fs.Usage, error) { return nil, f.hang(ctx) }
	return &features
}

func TestGoingOfflineGivesUpRunningRequests(t *testing.T) {
	requests := map[string]func(*trashTest) error{
		"List":      func(tt *trashTest) error { _, err := tt.f.List(tt.ctx, ""); return err },
		"NewObject": func(tt *trashTest) error { _, err := tt.f.NewObject(tt.ctx, "a.txt"); return err },
		"About":     func(tt *trashTest) error { _, err := tt.f.About(tt.ctx); return err },
		"ReadDir":   func(tt *trashTest) error { _, err := tt.vfs.ReadDir(""); return err },
	}
	for name, request := range requests {
		t.Run(name, func(t *testing.T) {
			tt := newTrashTest(t)
			goOnlineAfter(t)
			inner := tt.f.inner
			dead := &deadFs{Fs: inner, started: make(chan struct{}, 1), release: make(chan struct{}), canceled: make(chan error, 1)}
			tt.f.inner = dead
			t.Cleanup(func() { tt.f.inner = inner })

			failed := make(chan error, 1)
			go func() { failed <- request(tt) }()
			<-dead.started
			setOffline(t, true)
			select {
			case err := <-failed:
				if !errors.Is(err, errOffline) {
					t.Errorf("got %v, want errOffline", err)
				}
			case <-time.After(5 * time.Second):
				t.Error("still waiting for the dead connection")
			}
			close(dead.release)
			if err := <-dead.canceled; !errors.Is(err, context.Canceled) {
				t.Errorf("the request's context: %v, want it canceled", err)
			}
		})
	}
}

func TestOfflineFailsAtOnceAndKeepsStorage(t *testing.T) {
	tt := newTrashTest(t)
	tt.write("a.txt", "a")
	goOnlineAfter(t)

	usage, err := tt.f.About(tt.ctx)
	if err != nil {
		t.Fatal(err)
	}

	setOffline(t, true)
	if _, err := tt.f.List(tt.ctx, ""); !errors.Is(err, errOffline) {
		t.Fatalf("List offline: %v, want errOffline", err)
	}
	if _, err := tt.f.NewObject(tt.ctx, "a.txt"); !errors.Is(err, errOffline) {
		t.Fatalf("NewObject offline: %v, want errOffline", err)
	}
	offlineUsage, err := tt.f.About(tt.ctx)
	if err != nil || offlineUsage != usage {
		t.Fatalf("About offline: %v, %v; want the usage last read", offlineUsage, err)
	}

	setOffline(t, false)
	if _, err := tt.f.NewObject(tt.ctx, "a.txt"); err != nil {
		t.Fatalf("NewObject online: %v", err)
	}
}

func TestOfflineKeepsTheLocalTrash(t *testing.T) {
	tt := newTrashTest(t)
	tt.write("a.txt", "a")
	tt.cache("a.txt")
	tt.trash("a.txt")
	goOnlineAfter(t)

	setOffline(t, true)
	if _, err := tt.f.List(tt.ctx, tt.prefix); err != nil {
		t.Fatalf("listing the trash folder offline: %v", err)
	}
}
