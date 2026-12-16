package trash

// offline.go: while the computer has no network, the mount answers from what its VFS holds and fails the rest at once. Without this, every lookup the VFS can't answer from its directory cache waits about 20 seconds for rclone's ten low-level retries, even though each connection fails at once. A process stuck in such a lookup can't be frozen, so hibernation fails on a computer that unloads its Wi-Fi driver before sleep when a process such as KDE's kded6 looks up a path on a network drive in that moment. A request already running when the network goes is given up as well: its connection is dead without knowing it, so it would wait until the pings notice, and they stop once Syncative itself is frozen.

import (
	"context"
	"errors"
	"sync"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/fserrors"
	"github.com/rclone/rclone/fs/rc"
)

var (
	// networkMu guards network and dropNetwork.
	networkMu sync.Mutex
	// network is canceled while Rust reports no network, see rcMountOffline; coming back online replaces it.
	network, dropNetwork = context.WithCancel(context.Background())
)

// errOffline is the answer to what would need the remote while offline; no retry, as the network is known to be gone.
var errOffline = fserrors.NoRetryError(errors.New("offline: the network drive shows only what it holds"))

func init() {
	rc.Add(rc.Call{
		Path:  "syncative/mount-offline",
		Fn:    rcMountOffline,
		Title: "Tell the network drives whether the computer has a network.",
		Help:  `Parameters: offline (bool). While true, the network drives list and look up only what their VFS holds and fail the rest at once instead of retrying, including the requests already running, and report the storage last read.`,
	})
}

func rcMountOffline(ctx context.Context, in rc.Params) (rc.Params, error) {
	value, err := in.GetBool("offline")
	if err != nil {
		return nil, err
	}
	networkMu.Lock()
	defer networkMu.Unlock()
	if (network.Err() != nil) == value {
		return rc.Params{}, nil
	}
	if value {
		dropNetwork()
	} else {
		network, dropNetwork = context.WithCancel(context.Background())
	}
	fs.Infof(nil, "network drives: offline %v", value)
	return rc.Params{}, nil
}

// whileOnline returns what `request` gets from the remote, or errOffline at once when there is no network or it goes while the request runs. The request's context is canceled then; a backend that doesn't heed it finishes in the background, and its result is dropped.
func whileOnline[T any](ctx context.Context, request func(context.Context) (T, error)) (T, error) {
	networkMu.Lock()
	online := network
	networkMu.Unlock()

	var none T
	if online.Err() != nil {
		return none, errOffline
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()

	type answer struct {
		value T
		err   error
	}
	answers := make(chan answer, 1)
	go func() {
		value, err := request(ctx)
		answers <- answer{value, err}
	}()

	select {
	case a := <-answers:
		return a.value, a.err
	case <-online.Done():
		return none, errOffline
	}
}
