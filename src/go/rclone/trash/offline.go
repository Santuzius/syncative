package trash

// offline.go: while the computer has no network, the mount answers from what its VFS holds and fails the rest at once. Without this, every lookup the VFS can't answer from its directory cache waits about 20 seconds for rclone's ten low-level retries, even though each connection fails at once. A process stuck in such a lookup can't be frozen, so hibernation fails on a computer that unloads its Wi-Fi driver before sleep when a process such as KDE's kded6 looks up a path on a network drive in that moment. A request already running when the network goes is given up as well: its connection is dead without knowing it, so it would wait until the pings notice, and they stop once Syncative itself is frozen. That goes for reading a file as well, which waits for the next piece of its download.

import (
	"context"
	"errors"
	"io"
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
		Help:  `Parameters: offline (bool). While true, the network drives list and look up only what their VFS holds and fail the rest at once instead of retrying, including the requests and downloads already running, and report the storage last read.`,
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

// currentNetwork is canceled once the network goes, or already when there is none.
func currentNetwork() context.Context {
	networkMu.Lock()
	defer networkMu.Unlock()
	return network
}

// whileOnline returns what `request` gets from the remote, or errOffline at once when there is no network or it goes while the request runs. The request's context is canceled then; a backend that doesn't heed it finishes in the background, and its result is dropped.
func whileOnline[T any](ctx context.Context, request func(context.Context) (T, error)) (T, error) {
	online := currentNetwork()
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

// openOnline opens a file of the remote with `open`, or returns errOffline at once as whileOnline does. Reading it ends with errOffline too when the network goes. The context stays valid until the file is closed, as its download runs under it.
func openOnline(ctx context.Context, open func(context.Context) (io.ReadCloser, error)) (io.ReadCloser, error) {
	online := currentNetwork()
	if online.Err() != nil {
		return nil, errOffline
	}
	ctx, cancel := context.WithCancel(ctx)

	type answer struct {
		in  io.ReadCloser
		err error
	}
	answers := make(chan answer, 1)
	go func() {
		in, err := open(ctx)
		answers <- answer{in, err}
	}()

	select {
	case a := <-answers:
		if a.err != nil {
			cancel()
			return nil, a.err
		}
		return &onlineReader{in: a.in, online: online, cancel: cancel}, nil
	case <-online.Done():
		cancel()
		go func() {
			if a := <-answers; a.err == nil {
				_ = a.in.Close()
			}
		}()
		return nil, errOffline
	}
}

// onlineReader reads `in` until `online` is canceled. As io.Reader demands, it is used by one goroutine at a time.
type onlineReader struct {
	in     io.ReadCloser
	online context.Context
	cancel context.CancelFunc
	// buf takes what `in` reads, as a read that was given up may still write to it when the caller uses its own buffer for something else.
	buf []byte
	// abandoned is set once a read was given up, and closes when that read returns; `in` can be closed only then.
	abandoned chan struct{}
}

func (r *onlineReader) Read(p []byte) (int, error) {
	if r.abandoned != nil || r.online.Err() != nil {
		return 0, errOffline
	}
	if len(r.buf) < len(p) {
		r.buf = make([]byte, len(p))
	}
	buf := r.buf[:len(p)]
	var n int
	var err error
	done := make(chan struct{})
	go func() {
		defer close(done)
		n, err = r.in.Read(buf)
	}()

	select {
	case <-done:
		return copy(p, buf[:n]), err
	case <-r.online.Done():
		r.cancel()
		r.abandoned = done
		return 0, errOffline
	}
}

// Close closes the file, in the background if a read was given up and still hangs.
func (r *onlineReader) Close() error {
	r.cancel()
	if r.abandoned == nil {
		return r.in.Close()
	}
	go func() {
		<-r.abandoned
		_ = r.in.Close()
	}()
	return nil
}
