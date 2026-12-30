package rclonefs

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"time"

	"syncative/go/proton/drive"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/config"
)

// SessionOption is the config option holding the remote's session, a drive.ReusableCredential as JSON, like the token of rclone's OAuth backends.
const SessionOption = "session"

// ErrNotSignedIn is the error of a remote whose config holds no session, e.g. one imported from a settings file.
var ErrNotSignedIn = errors.New("not signed in to Proton Drive")

// resumeRetryCooldown is the least time between two attempts to resume a session: a failing sync calls into the backend repeatedly, and without it each call would dial Proton again.
const resumeRetryCooldown = 30 * time.Second

// resume is drive.Resume; tests set their own.
var resume = drive.Resume

// sessions holds the session of each remote by its name. Every backend made for a remote, one per root path and one per mount, shares it, because Proton's refresh tokens work only once: a second session on the same credential would sign the first one out.
var sessions = struct {
	sync.Mutex
	of map[string]*remoteSession
}{of: map[string]*remoteSession{}}

// remoteSession is the session of one remote, resumed on first use.
type remoteSession struct {
	remote string

	// mu is held while resuming, so concurrent callers wait for the one session.
	mu       sync.Mutex
	sess     *drive.Session
	err      error
	failedAt time.Time
}

// ForRemote returns the session of `remote`, resuming it from the config first if there is none yet.
func ForRemote(remote string) (*drive.Session, error) {
	sessions.Lock()
	r, ok := sessions.of[remote]
	if !ok {
		r = &remoteSession{remote: remote}
		sessions.of[remote] = r
	}
	sessions.Unlock()
	return r.get()
}

// Forget drops the session kept for `remote`, after its config was replaced or deleted; the next call resumes the one the config holds then. The dropped one stays open, as calls may still run on it, and valid on Proton's side, see drive.Revoke.
func Forget(remote string) {
	sessions.Lock()
	defer sessions.Unlock()
	delete(sessions.of, remote)
}

func (r *remoteSession) get() (*drive.Session, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.sess != nil {
		return r.sess, nil
	}
	if r.err != nil && time.Since(r.failedAt) < resumeRetryCooldown {
		return nil, r.err
	}
	text, _ := config.FileGetValue(r.remote, SessionOption)
	if text == "" {
		return nil, fmt.Errorf("%w: %s", ErrNotSignedIn, r.remote)
	}
	cred, err := drive.ParseCredential(text)
	if err != nil {
		return nil, fmt.Errorf("%w: %s: %w", ErrNotSignedIn, r.remote, err)
	}
	// Not cut off when a caller gives up: a renewal whose answer is lost on the way costs the sign-in.
	r.sess, r.err = resume(context.Background(), cred, r.store)
	if r.err != nil {
		r.err = fmt.Errorf("couldn't resume the Proton Drive session of '%s': %w", r.remote, r.err)
		r.failedAt = time.Now()
		return nil, r.err
	}
	fs.Logf(nil, "Proton Drive session of '%s' resumed", r.remote)
	return r.sess, nil
}

// store writes the renewed credential into the config, unless the remote was signed in anew or removed meanwhile: the old session must not overwrite the new one or bring a deleted section back.
func (r *remoteSession) store(cred drive.ReusableCredential) {
	sessions.Lock()
	defer sessions.Unlock()
	if sessions.of[r.remote] != r {
		return
	}
	text, _ := config.FileGetValue(r.remote, SessionOption)
	if saved, err := drive.ParseCredential(text); err != nil || saved.UID != cred.UID {
		return
	}
	renewed, err := json.Marshal(cred)
	if err == nil {
		err = config.SetValueAndSave(r.remote, SessionOption, string(renewed))
	}
	if err != nil {
		fs.Errorf(nil, "couldn't store the renewed Proton Drive session of '%s': %v", r.remote, err)
	}
}
