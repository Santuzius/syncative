package rclonefs

import (
	"context"
	"encoding/json"
	"errors"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"syncative/go/proton/drive"

	"github.com/rclone/rclone/fs/config"
	"github.com/rclone/rclone/fs/config/configfile"
)

// resumed is one call of the fake drive.Resume.
type resumed struct {
	cred      drive.ReusableCredential
	onRenewal func(drive.ReusableCredential)
}

// proton stands in for Proton: it records what is resumed and can refuse it.
type proton struct {
	mu    sync.Mutex
	calls []resumed
	err   error
}

// fakeProton replaces drive.Resume and gives the test a config file of its own.
func fakeProton(t *testing.T) *proton {
	t.Helper()
	p := &proton{}
	resume = func(_ context.Context, cred drive.ReusableCredential, onRenewal func(drive.ReusableCredential)) (*drive.Session, error) {
		p.mu.Lock()
		defer p.mu.Unlock()
		p.calls = append(p.calls, resumed{cred, onRenewal})
		if p.err != nil {
			return nil, p.err
		}
		return &drive.Session{UID: cred.UID}, nil
	}
	before := config.GetConfigPath()
	if err := config.SetConfigPath(filepath.Join(t.TempDir(), "rclone.conf")); err != nil {
		t.Fatal(err)
	}
	configfile.Install()
	t.Cleanup(func() {
		resume = drive.Resume
		Forget("P")
		_ = config.SetConfigPath(before)
	})
	return p
}

func credential(uid, refresh string) drive.ReusableCredential {
	return drive.ReusableCredential{UID: uid, AccessToken: "access", RefreshToken: refresh, SaltedKeyPass: "a2V5"}
}

// signIn puts a session into the config, as Syncative does after a sign-in.
func signIn(t *testing.T, remote, uid, refresh string) {
	t.Helper()
	text, err := json.Marshal(credential(uid, refresh))
	if err != nil {
		t.Fatal(err)
	}
	config.FileSetValue(remote, "type", TypeName)
	if err := config.SetValueAndSave(remote, SessionOption, string(text)); err != nil {
		t.Fatal(err)
	}
	Forget(remote)
}

// saved is the session in the config file as the next start of Syncative reads it.
func saved(t *testing.T, remote string) drive.ReusableCredential {
	t.Helper()
	configfile.Install()
	text, _ := config.FileGetValue(remote, SessionOption)
	cred, err := drive.ParseCredential(text)
	if err != nil {
		t.Fatalf("%q: %v", text, err)
	}
	return cred
}

func TestCallersShareOneSession(t *testing.T) {
	p := fakeProton(t)
	signIn(t, "P", "uid-1", "refresh-1")
	var wg sync.WaitGroup
	got := make([]*drive.Session, 8)
	for i := range got {
		wg.Go(func() { got[i], _ = ForRemote("P") })
	}
	wg.Wait()
	for _, s := range got {
		if s == nil || s != got[0] {
			t.Fatalf("different sessions: %v", got)
		}
	}
	if len(p.calls) != 1 {
		t.Fatalf("resumed %d times", len(p.calls))
	}
}

func TestARenewedTokenIsInTheConfigAtOnce(t *testing.T) {
	p := fakeProton(t)
	signIn(t, "P", "uid-1", "refresh-1")
	if _, err := ForRemote("P"); err != nil {
		t.Fatal(err)
	}
	p.calls[0].onRenewal(credential("uid-1", "refresh-2"))
	if got := saved(t, "P"); got != credential("uid-1", "refresh-2") {
		t.Fatalf("saved %+v", got)
	}
}

// TestAReplacedSessionLeavesTheConfigAlone: a call still running on the old session renews its tokens after the user signed in anew or removed the remote.
func TestAReplacedSessionLeavesTheConfigAlone(t *testing.T) {
	p := fakeProton(t)
	signIn(t, "P", "uid-1", "refresh-1")
	if _, err := ForRemote("P"); err != nil {
		t.Fatal(err)
	}
	signIn(t, "P", "uid-2", "refresh-a")
	p.calls[0].onRenewal(credential("uid-1", "refresh-2"))
	if got := saved(t, "P"); got.UID != "uid-2" {
		t.Fatalf("saved %+v", got)
	}
	if s, err := ForRemote("P"); err != nil || s.UID != "uid-2" {
		t.Fatalf("got %v, %v", s, err)
	}

	config.DeleteRemote("P")
	p.calls[1].onRenewal(credential("uid-2", "refresh-b"))
	if config.LoadedData().HasSection("P") {
		t.Fatal("the renewal brought the deleted remote back")
	}
}

func TestAFailedResumeIsTriedAgainAfterAWhile(t *testing.T) {
	p := fakeProton(t)
	if _, err := ForRemote("P"); !errors.Is(err, ErrNotSignedIn) {
		t.Fatalf("without a session: %v", err)
	}
	signIn(t, "P", "uid-1", "refresh-1")
	p.err = errors.New("dial tcp: no such host")
	for range 3 {
		if _, err := ForRemote("P"); !errors.Is(err, p.err) {
			t.Fatalf("offline: %v", err)
		}
	}
	if len(p.calls) != 1 {
		t.Fatalf("dialled Proton %d times in a row", len(p.calls))
	}
	p.err = nil
	sessions.of["P"].failedAt = time.Now().Add(-resumeRetryCooldown)
	if _, err := ForRemote("P"); err != nil {
		t.Fatalf("back online: %v", err)
	}
}
