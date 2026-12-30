package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"errors"

	"github.com/rclone/rclone/fs"
	"github.com/rclone/rclone/fs/config"
)

// rclone's own config encryption (NaCl secretbox), with a password Syncative keeps among its credentials: the rclone config file then holds the OAuth tokens only in encrypted form.

// SyncativeSetConfigPassword makes rclone decrypt the config file with `password` and encrypt it on every save. Call it before anything reads the config. Returns NULL or an error message; free that with RcloneFreeString.
//
//export SyncativeSetConfigPassword
func SyncativeSetConfigPassword(password *C.char) (out *C.char) {
	defer recoverMessage(&out)
	// A wrong password must not make rclone ask on the terminal.
	fs.GetConfig(context.Background()).AskPassword = false
	if err := config.SetConfigPassword(C.GoString(password)); err != nil {
		return C.CString(err.Error())
	}
	return nil
}

// SyncativeSaveConfig loads the config file and writes it back, encrypted once a password is set. Leaves a file it cannot read untouched. Returns NULL or an error message; free that with RcloneFreeString.
//
//export SyncativeSaveConfig
func SyncativeSaveConfig() (out *C.char) {
	defer recoverMessage(&out)
	data := config.Data()
	if err := data.Load(); err != nil && !errors.Is(err, config.ErrorConfigFileNotFound) {
		return C.CString(err.Error())
	}
	if err := data.Save(); err != nil {
		return C.CString(err.Error())
	}
	return nil
}

// SyncativeNextConfigSave blocks until rclone wrote its config file, by whatever call: besides new and deleted remotes, a backend writes the tokens it renewed (a sync, a mounted network drive, Android's document provider). Some work only once (Proton, Jottacloud), so Syncative waits here from a thread of its own and stores the file in the keyring each time. Several saves before the call return it once.
//
//export SyncativeNextConfigSave
func SyncativeNextConfigSave() {
	defer recoverLogged()
	<-configSaved
}
