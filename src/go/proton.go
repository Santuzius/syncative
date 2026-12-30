package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"encoding/json"
	"reflect"
	"time"

	"syncative/go/proton/drive"
	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-proton-api"
)

// Calls are shaped as "takes one JSON string, returns one JSON string".
// The Rust side marshals arguments into a small request struct and
// reads the return value as a result envelope — see
// `src/go/src/lib.rs`. Caller is responsible for freeing every
// returned *C.char with RcloneFreeString (same Go allocator).
//
// Error handling: any result that's not an outright success returns
// a JSON object with an `error` field describing what went wrong.
// A panic becomes such an error too (recoverEnvelope, guard.go).

// result is the envelope every ProtonDrive_* export returns as JSON.
type result struct {
	OK    bool            `json:"ok"`
	Data  json.RawMessage `json:"data,omitempty"`
	Error string          `json:"error,omitempty"`
}

// okResult returns a JSON success envelope; `data` can be nil.
//
// Typed-nil collections (a Go gotcha: a non-nil interface{} wrapping a
// nil slice/map) are normalised to "[]" / "{}" before marshalling. The
// Rust side parses Envelope.data as Option<serde_json::Value>, where a
// JSON `null` deserialises to None — same as a missing field — and
// any caller using `call_json::<_, Vec<T>>` then bails with "shim
// returned OK but no data to deserialise". Emitting an empty
// collection instead keeps that path honest.
func okResult(data any) *C.char {
	envelope := result{OK: true}
	if data != nil {
		b, err := json.Marshal(data)
		if err != nil {
			return errResult(err)
		}
		switch v := reflect.ValueOf(data); {
		case v.Kind() == reflect.Slice && v.IsNil():
			b = []byte("[]")
		case v.Kind() == reflect.Map && v.IsNil():
			b = []byte("{}")
		}
		envelope.Data = b
	}
	b, _ := json.Marshal(envelope)
	return C.CString(string(b))
}

// errResult converts a Go error into the JSON error envelope the Rust
// side consumes.
func errResult(err error) *C.char {
	envelope := result{OK: false, Error: err.Error()}
	b, _ := json.Marshal(envelope)
	return C.CString(string(b))
}

// ProtonDrive_Version returns a short identity string proving the
// go-proton-api dependency linked into our archive. Caller must free
// the result with RcloneFreeString (same allocator).
//
//export ProtonDrive_Version
func ProtonDrive_Version() (out *C.char) {
	defer recoverEnvelope(&out)
	// Build a fresh Manager just to exercise the symbol path; we throw
	// it away immediately. No network traffic.
	_ = proton.New(proton.WithAppVersion(drive.AppVersion))
	return C.CString("syncative-go proton-api bound")
}

// ProtonDrive_SetAppVersion sets the `x-pm-appversion` header sent by every later session. Input `{"version":"..."}`; call once at startup, before any login or resume.
//
//export ProtonDrive_SetAppVersion
func ProtonDrive_SetAppVersion(paramsJSON *C.char) (out *C.char) {
	defer recoverEnvelope(&out)
	var p struct {
		Version string `json:"version"`
	}
	if err := json.Unmarshal([]byte(C.GoString(paramsJSON)), &p); err != nil {
		return errResult(err)
	}
	drive.SetAppVersion(p.Version)
	return okResult(nil)
}

// ProtonDrive_ResetConnections closes every connection to Proton after a network change, so cut-off requests fail at once and retry over the new network.
//
//export ProtonDrive_ResetConnections
func ProtonDrive_ResetConnections() {
	defer recoverLogged()
	drive.ResetConnections()
}

// ProtonDrive_Login performs a full username+password (+ optional
// TOTP / mailbox password) login. Input JSON follows
// `drive.LoginParams`; on success the result data is the
// `drive.ReusableCredential` for the remote's config option `session`
// (rclonefs), like the token of rclone's `authorize`.
//
//export ProtonDrive_Login
func ProtonDrive_Login(paramsJSON *C.char) (out *C.char) {
	defer recoverEnvelope(&out)
	var p drive.LoginParams
	if err := json.Unmarshal([]byte(C.GoString(paramsJSON)), &p); err != nil {
		return errResult(err)
	}
	sess, err := drive.Login(context.Background(), p)
	if err != nil {
		return errResult(err)
	}
	defer sess.Close()
	return okResult(sess.AsCredential())
}

// ProtonDrive_StartBrowserSignIn begins a sign-in the user finishes on Proton's account page. The result data is an `extras.BrowserSignIn`: the page's `url` to open, and what ProtonDrive_PollBrowserSignIn needs. The input is ignored.
//
//export ProtonDrive_StartBrowserSignIn
func ProtonDrive_StartBrowserSignIn(_ *C.char) (out *C.char) {
	defer recoverEnvelope(&out)
	signIn, err := drive.StartBrowserSignIn(context.Background())
	if err != nil {
		return errResult(err)
	}
	return okResult(signIn)
}

// ProtonDrive_PollBrowserSignIn asks once whether the user has finished the sign-in given as input, the data of ProtonDrive_StartBrowserSignIn. Success without data means not yet; otherwise the data is the `drive.ReusableCredential`, as from ProtonDrive_Login.
//
//export ProtonDrive_PollBrowserSignIn
func ProtonDrive_PollBrowserSignIn(paramsJSON *C.char) (out *C.char) {
	defer recoverEnvelope(&out)
	var signIn extras.BrowserSignIn
	if err := json.Unmarshal([]byte(C.GoString(paramsJSON)), &signIn); err != nil {
		return errResult(err)
	}
	sess, err := drive.PollBrowserSignIn(context.Background(), signIn)
	if err != nil {
		return errResult(err)
	}
	if sess == nil {
		return okResult(nil)
	}
	defer sess.Close()
	return okResult(sess.AsCredential())
}

// revokeTimeout bounds ending a session on Proton's side; offline, it stays valid there until it expires.
const revokeTimeout = 15 * time.Second

// ProtonDrive_Revoke ends the session of a credential on Proton's side: one a remote no longer uses, or a sign-in nobody waits for any more. Input is the `drive.ReusableCredential`.
//
//export ProtonDrive_Revoke
func ProtonDrive_Revoke(paramsJSON *C.char) (out *C.char) {
	defer recoverEnvelope(&out)
	cred, err := drive.ParseCredential(C.GoString(paramsJSON))
	if err != nil {
		return errResult(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), revokeTimeout)
	defer cancel()
	if err := drive.Revoke(ctx, cred); err != nil {
		return errResult(err)
	}
	return okResult(nil)
}
