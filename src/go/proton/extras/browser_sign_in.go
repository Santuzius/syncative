package extras

// Sign-in through the browser, the way Proton's own Drive CLI does it (ProtonDriveApps/sdk, incubating/account/js/src/auth.ts and authWeb.ts): the user signs in on Proton's account page, which hands a session of its own to the app waiting for it. See doc/providers/proton.md.

import (
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"time"

	"github.com/ProtonMail/go-proton-api"
)

// CodeBanned is Proton's answer to a sign-in its abuse protection refuses (BANNED in ProtonCore's ResponseCodes.kt). The message that comes with it may ask to update the app, whatever its version.
const CodeBanned proton.Code = 2028

const (
	accountURL = "https://account.proton.me/desktop/login?app=drive&pv=3#payload="
	// browserClientID is the client ID the SDK's CLI uses in builds that aren't Proton's own.
	browserClientID = "external-drive"
	forksPath       = "/auth/v4/sessions/forks"
)

// BrowserSignIn is a sign-in waiting for the user to finish it at URL.
type BrowserSignIn struct {
	URL      string `json:"url"`
	Selector string `json:"selector"`
	// Key decrypts the key password in Proton's answer. It reaches the account page behind the `#` of URL, which browsers don't send to the server.
	Key []byte `json:"key"`
}

// BrowserSession is the session a finished BrowserSignIn gives.
type BrowserSession struct {
	UID          string
	AccessToken  string
	RefreshToken string
	// KeyPassword is the salted key password, as Salts.SaltForKey makes it from the account's password.
	KeyPassword []byte
}

// StartBrowserSignIn asks Proton for a new sign-in. `auth` needs only the app version.
func StartBrowserSignIn(ctx context.Context, auth Auth) (*BrowserSignIn, error) {
	var res struct{ Selector, UserCode string }
	if err := do(ctx, auth, http.MethodGet, forksPath, nil, &res); err != nil {
		return nil, err
	}
	if res.Selector == "" || res.UserCode == "" {
		return nil, errors.New("Proton's answer names no browser sign-in")
	}
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		return nil, err
	}
	payload := fmt.Sprintf("0:%s:%s:%s", res.UserCode, base64.StdEncoding.EncodeToString(key), browserClientID)
	return &BrowserSignIn{URL: accountURL + url.QueryEscape(payload), Selector: res.Selector, Key: key}, nil
}

// PollBrowserSignIn asks once whether the user has finished the sign-in; nil without an error means not yet, or that Proton couldn't be reached this time. Proton hands the session out only once.
func PollBrowserSignIn(ctx context.Context, auth Auth, signIn BrowserSignIn) (*BrowserSession, error) {
	var res struct{ UID, AccessToken, RefreshToken, Payload string }
	err := do(ctx, auth, http.MethodGet, forksPath+"/"+url.PathEscape(signIn.Selector), nil, &res)
	var apiErr *proton.APIError
	var netErr *url.Error
	switch {
	case errors.As(err, &apiErr) && apiErr.Status == http.StatusUnprocessableEntity && apiErr.Code != CodeBanned:
		return nil, nil
	case errors.As(err, &netErr):
		return nil, nil
	case err != nil:
		return nil, err
	}
	session := &BrowserSession{UID: res.UID, AccessToken: res.AccessToken, RefreshToken: res.RefreshToken}
	if session.KeyPassword, err = openKeyPassword(signIn.Key, res.Payload); err != nil {
		RevokeBrowserSession(auth, session)
		return nil, err
	}
	return session, nil
}

// RevokeBrowserSession ends a session that can't be used, so it doesn't stay in the account's list of sessions. Best effort.
func RevokeBrowserSession(auth Auth, session *BrowserSession) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	auth.UID, auth.AccessToken = session.UID, session.AccessToken
	_ = do(ctx, auth, http.MethodDelete, "/auth/v4", nil, nil)
}

// openKeyPassword decrypts the payload of a finished sign-in: AES-256-GCM with the nonce in front and "fork" as additional data, around `{"keyPassword": "…"}`.
func openKeyPassword(key []byte, payload string) ([]byte, error) {
	fail := func(err error) ([]byte, error) {
		return nil, fmt.Errorf("reading the key password from Proton's sign-in: %w", err)
	}
	sealed, err := base64.StdEncoding.DecodeString(payload)
	if err != nil {
		return fail(err)
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return fail(err)
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return fail(err)
	}
	if len(sealed) < gcm.NonceSize() {
		return fail(errors.New("it is too short"))
	}
	plain, err := gcm.Open(nil, sealed[:gcm.NonceSize()], sealed[gcm.NonceSize():], []byte("fork"))
	if err != nil {
		return fail(err)
	}
	var content struct {
		KeyPassword string `json:"keyPassword"`
	}
	if err := json.Unmarshal(plain, &content); err != nil {
		return fail(err)
	}
	if content.KeyPassword == "" {
		return fail(errors.New("it is missing"))
	}
	return []byte(content.KeyPassword), nil
}
