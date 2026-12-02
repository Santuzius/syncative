package trash

import (
	"errors"
	"testing"

	"github.com/rclone/rclone/fs/rc"
)

func setOffline(t *testing.T, value bool) {
	t.Helper()
	if _, err := rcMountOffline(t.Context(), rc.Params{"offline": value}); err != nil {
		t.Fatal(err)
	}
}

func TestOfflineFailsAtOnceAndKeepsStorage(t *testing.T) {
	tt := newTrashTest(t)
	tt.write("a.txt", "a")
	t.Cleanup(func() { offline.Store(false) })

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
	t.Cleanup(func() { offline.Store(false) })

	setOffline(t, true)
	if _, err := tt.f.List(tt.ctx, tt.prefix); err != nil {
		t.Fatalf("listing the trash folder offline: %v", err)
	}
}
