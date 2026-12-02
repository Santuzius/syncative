package trash

// offline.go: while the computer has no network, the mount answers from what its VFS holds and fails the rest at once. Without this, every lookup the VFS can't answer from its directory cache waits about 20 seconds for rclone's ten low-level retries, even though each connection fails at once. A process stuck in such a lookup can't be frozen, so hibernation fails on a computer that unloads its Wi-Fi driver before sleep when a process such as KDE's kded6 looks up a path on a network drive in that moment.

import (
	"context"
	"errors"
	"sync/atomic"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/fserrors"
	"github.com/rclone/rclone/fs/rc"
)

// offline: whether Rust reported no network, see rcMountOffline.
var offline atomic.Bool

// errOffline is the answer to what would need the remote while offline; no retry, as the network is known to be gone.
var errOffline = fserrors.NoRetryError(errors.New("offline: the network drive shows only what it holds"))

func init() {
	rc.Add(rc.Call{
		Path:  "syncative/mount-offline",
		Fn:    rcMountOffline,
		Title: "Tell the network drives whether the computer has a network.",
		Help:  `Parameters: offline (bool). While true, the network drives list and look up only what their VFS holds and fail the rest at once instead of retrying, and report the storage last read.`,
	})
}

func rcMountOffline(ctx context.Context, in rc.Params) (rc.Params, error) {
	value, err := in.GetBool("offline")
	if err != nil {
		return nil, err
	}
	if offline.Swap(value) != value {
		fs.Infof(nil, "network drives: offline %v", value)
	}
	return rc.Params{}, nil
}
