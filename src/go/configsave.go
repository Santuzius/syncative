package main

import (
	"github.com/rclone/rclone/fs/config"
	"github.com/rclone/rclone/fs/config/configfile"
)

// configSaved holds a signal once rclone wrote its config file, until SyncativeNextConfigSave takes it.
var configSaved = make(chan struct{}, 1)

// savingStorage is rclone's config file, which also signals each save.
type savingStorage struct {
	configfile.Storage
}

// Save writes the config file, then signals it.
func (s *savingStorage) Save() error {
	if err := s.Storage.Save(); err != nil {
		return err
	}
	select {
	case configSaved <- struct{}{}:
	default:
	}
	return nil
}

// watchConfigSaves makes rclone keep its config in a savingStorage. Call it after librclone.Initialize, which installs rclone's own, and before anything reads the config.
func watchConfigSaves() {
	config.SetData(&savingStorage{})
}
