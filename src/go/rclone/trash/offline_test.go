package trash

import (
	"context"
	"errors"
	"io"
	"os"
	"strings"
	"sync/atomic"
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

// slowObject is a file whose download stalls once `allowed` bytes went through, until `release` closes.
type slowObject struct {
	fs.Object
	allowed int64
	stalled chan struct{}
	release chan struct{}
	closed  chan struct{}
}

func (o *slowObject) Open(ctx context.Context, options ...fs.OpenOption) (io.ReadCloser, error) {
	in, err := o.Object.Open(ctx, options...)
	if err != nil {
		return nil, err
	}
	return &slowReader{o: o, in: in, left: o.allowed}, nil
}

type slowReader struct {
	o    *slowObject
	in   io.ReadCloser
	left int64
}

func (r *slowReader) Read(p []byte) (int, error) {
	if r.left == 0 {
		r.o.stalled <- struct{}{}
		<-r.o.release
		return 0, errors.New("connection lost")
	}
	n, err := r.in.Read(p[:min(int64(len(p)), r.left)])
	r.left -= int64(n)
	return n, err
}

func (r *slowReader) Close() error {
	close(r.o.closed)
	return r.in.Close()
}

// slowFs hands out `slow` instead of the remote's file of that name, as long as it is set.
type slowFs struct {
	fs.Fs
	slow atomic.Pointer[slowObject]
}

func (f *slowFs) List(ctx context.Context, dir string) (fs.DirEntries, error) {
	entries, err := f.Fs.List(ctx, dir)
	for i, entry := range entries {
		if o, ok := entry.(fs.Object); ok {
			entries[i] = &switchingObject{Object: o, f: f}
		}
	}
	return entries, err
}

// switchingObject downloads through slowFs.slow while that is set.
type switchingObject struct {
	fs.Object
	f *slowFs
}

func (o *switchingObject) Open(ctx context.Context, options ...fs.OpenOption) (io.ReadCloser, error) {
	if slow := o.f.slow.Load(); slow != nil {
		slow.Object = o.Object
		return slow.Open(ctx, options...)
	}
	return o.Object.Open(ctx, options...)
}

// A program reading a file of the drive, such as a video player, gets an error at once when the network goes, and reads on through the same open file once it is back.
func TestGoingOfflineGivesUpRunningDownloads(t *testing.T) {
	for name, allowed := range map[string]int64{"before the first byte": 0, "midway": 64 * 1024} {
		t.Run(name, func(t *testing.T) {
			tt := newTrashTest(t)
			goOnlineAfter(t)
			content := strings.Repeat("0123456789abcdef", 256*1024)
			tt.write("video.mkv", content)
			inner := tt.f.inner
			slow := &slowObject{allowed: allowed, stalled: make(chan struct{}, 1), release: make(chan struct{}), closed: make(chan struct{})}
			remote := &slowFs{Fs: inner}
			remote.slow.Store(slow)
			tt.f.inner = remote
			t.Cleanup(func() { tt.f.inner = inner })

			file, err := tt.vfs.OpenFile("video.mkv", os.O_RDONLY, 0)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = file.Close() }()
			failed := make(chan error, 1)
			go func() {
				_, err := file.ReadAt(make([]byte, 256*1024), 0)
				failed <- err
			}()
			<-slow.stalled
			setOffline(t, true)
			select {
			case err := <-failed:
				if !errors.Is(err, errOffline) {
					t.Errorf("got %v, want errOffline", err)
				}
			case <-time.After(3 * time.Second):
				t.Error("still waiting for the dead connection")
			}
			close(slow.release)
			select {
			case <-slow.closed:
			case <-time.After(3 * time.Second):
				t.Error("the abandoned download stays open")
			}

			remote.slow.Store(nil)
			setOffline(t, false)
			got := make([]byte, 256*1024)
			// rclone counts the failures of an open file and fails its first reads with the old one until a download of it ended well, which takes up to its idle time of 5 seconds.
			deadline := time.Now().Add(10 * time.Second)
			for _, err = file.ReadAt(got, 0); err != nil && time.Now().Before(deadline); _, err = file.ReadAt(got, 0) {
				time.Sleep(100 * time.Millisecond)
			}
			for off := 0; off < len(content); off += len(got) {
				if _, err := file.ReadAt(got, int64(off)); err != nil {
					t.Fatalf("back online, at %d: %v", off, err)
				}
				if string(got) != content[off:off+len(got)] {
					t.Fatalf("back online, at %d: other content", off)
				}
			}
		})
	}
}
