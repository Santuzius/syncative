package drive

import (
	"context"
	"encoding/base64"

	"syncative/go/proton/extras"
)

// StartBrowserSignIn begins a sign-in the user finishes on Proton's account page, at the URL it returns.
func StartBrowserSignIn(ctx context.Context) (*extras.BrowserSignIn, error) {
	return extras.StartBrowserSignIn(ctx, extras.Auth{AppVersion: AppVersion})
}

// PollBrowserSignIn asks once whether the user has finished the sign-in, and then opens the session; nil without an error means not yet.
func PollBrowserSignIn(ctx context.Context, signIn extras.BrowserSignIn) (*Session, error) {
	auth := extras.Auth{AppVersion: AppVersion}
	given, err := extras.PollBrowserSignIn(ctx, auth, signIn)
	if err != nil || given == nil {
		return nil, err
	}
	sess, err := Resume(ctx, ReusableCredential{
		UID:           given.UID,
		AccessToken:   given.AccessToken,
		RefreshToken:  given.RefreshToken,
		SaltedKeyPass: base64.StdEncoding.EncodeToString(given.KeyPassword),
	}, nil)
	if err != nil {
		extras.RevokeBrowserSession(auth, given)
		return nil, err
	}
	return sess, nil
}
