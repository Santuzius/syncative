package extras

import (
	"context"
	"crypto/aes"
	"crypto/cipher"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"
)

// accountPage stands in for Proton: it gives out one sign-in and, once `finish` was called with its link, the session.
type accountPage struct {
	t       *testing.T
	server  *httptest.Server
	answer  string // the finished sign-in's body
	refusal string // sent with 422 until then
	revoked string // the access token of a revoked session
}

func newAccountPage(t *testing.T) *accountPage {
	page := &accountPage{t: t, refusal: `{"Code":2001,"Error":"Invalid selector"}`}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /auth/v4/sessions/forks", func(w http.ResponseWriter, r *http.Request) {
		if got := r.Header.Get("x-pm-appversion"); got != "external-drive-test@1.0.0-stable" {
			t.Errorf("app version %q", got)
		}
		_, _ = w.Write([]byte(`{"Code":1000,"Selector":"sel","UserCode":"CODE"}`))
	})
	mux.HandleFunc("GET /auth/v4/sessions/forks/sel", func(w http.ResponseWriter, _ *http.Request) {
		if page.answer == "" {
			w.WriteHeader(http.StatusUnprocessableEntity)
			_, _ = w.Write([]byte(page.refusal))
			return
		}
		_, _ = w.Write([]byte(page.answer))
	})
	mux.HandleFunc("DELETE /auth/v4", func(w http.ResponseWriter, r *http.Request) {
		page.revoked = strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
		_, _ = w.Write([]byte(`{"Code":1000}`))
	})
	page.server = httptest.NewServer(mux)
	t.Cleanup(page.server.Close)
	return page
}

func (p *accountPage) auth() Auth {
	return Auth{AppVersion: "external-drive-test@1.0.0-stable", HostURL: p.server.URL}
}

// finish does what the account page does with the link: it takes the key from it and seals `content` with that.
func (p *accountPage) finish(link, content string) {
	p.t.Helper()
	_, escaped, _ := strings.Cut(link, "#payload=")
	payload, err := url.PathUnescape(escaped)
	if err != nil {
		p.t.Fatal(err)
	}
	parts := strings.Split(payload, ":")
	if len(parts) != 4 || parts[0] != "0" || parts[1] != "CODE" || parts[3] != "external-drive" {
		p.t.Fatalf("payload %q", payload)
	}
	key, err := base64.StdEncoding.DecodeString(parts[2])
	if err != nil || len(key) != 32 {
		p.t.Fatalf("key %q: %v", parts[2], err)
	}
	block, _ := aes.NewCipher(key)
	gcm, _ := cipher.NewGCM(block)
	nonce := []byte("twelve bytes")
	sealed := gcm.Seal(nonce, nonce, []byte(content), []byte("fork"))
	answer, _ := json.Marshal(map[string]any{
		"Code": 1000, "UID": "uid", "AccessToken": "acc", "RefreshToken": "ref",
		"Payload": base64.StdEncoding.EncodeToString(sealed),
	})
	p.answer = string(answer)
}

func TestBrowserSignIn(t *testing.T) {
	page := newAccountPage(t)
	started, err := StartBrowserSignIn(context.Background(), page.auth())
	if err != nil {
		t.Fatal(err)
	}
	// Rust keeps it as JSON between the polls.
	kept, _ := json.Marshal(started)
	var signIn BrowserSignIn
	if err := json.Unmarshal(kept, &signIn); err != nil {
		t.Fatal(err)
	}

	if session, err := PollBrowserSignIn(context.Background(), page.auth(), signIn); session != nil || err != nil {
		t.Fatalf("before the sign-in: %v, %v", session, err)
	}
	page.finish(signIn.URL, `{"type":"default","keyPassword":"abc./XYZ"}`)
	session, err := PollBrowserSignIn(context.Background(), page.auth(), signIn)
	if err != nil {
		t.Fatal(err)
	}
	if session.UID != "uid" || session.AccessToken != "acc" || session.RefreshToken != "ref" || string(session.KeyPassword) != "abc./XYZ" {
		t.Fatalf("got %+v", session)
	}
	if page.revoked != "" {
		t.Fatal("a good session was revoked")
	}
}

// Without the key password the session can't open any file, so it must not stay in the account's list.
func TestBrowserSignInWithoutKeyPasswordIsRevoked(t *testing.T) {
	page := newAccountPage(t)
	signIn, err := StartBrowserSignIn(context.Background(), page.auth())
	if err != nil {
		t.Fatal(err)
	}
	page.finish(signIn.URL, `{"type":"default"}`)
	if session, err := PollBrowserSignIn(context.Background(), page.auth(), *signIn); session != nil || err == nil {
		t.Fatalf("got %v, %v; want an error", session, err)
	}
	if page.revoked != "acc" {
		t.Fatalf("revoked %q, want acc", page.revoked)
	}
}

func TestBrowserSignInRefusedAndOffline(t *testing.T) {
	page := newAccountPage(t)
	signIn, err := StartBrowserSignIn(context.Background(), page.auth())
	if err != nil {
		t.Fatal(err)
	}
	page.refusal = `{"Code":2028,"Error":"This version of the app is no longer supported"}`
	if _, err := PollBrowserSignIn(context.Background(), page.auth(), *signIn); err == nil {
		t.Fatal("a refused sign-in must end the wait")
	}
	// A lost connection doesn't: the user may be in the middle of signing in.
	page.server.Close()
	if session, err := PollBrowserSignIn(context.Background(), page.auth(), *signIn); session != nil || err != nil {
		t.Fatalf("offline: %v, %v", session, err)
	}
}
