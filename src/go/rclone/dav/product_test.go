package dav

import (
	"encoding/json"
	"testing"
)

// The status.php answers of Nextcloud 34, ownCloud 10.16 and Infinite Scale 8.2.
func TestVendorFromStatus(t *testing.T) {
	for want, body := range map[string]string{
		"nextcloud":     `{"installed":true,"maintenance":false,"needsDbUpgrade":false,"version":"34.0.5.1","versionstring":"34.0.5","edition":"","productname":"Nextcloud","extendedSupport":false}`,
		"owncloud":      `{"installed":true,"maintenance":false,"needsDbUpgrade":false,"version":"10.16.8.0","versionstring":"10.16.8","edition":"Community","productname":"ownCloud","product":"ownCloud"}`,
		"infinitescale": `{"installed":true,"maintenance":false,"needsDbUpgrade":false,"version":"10.11.0.0","versionstring":"10.11.0","edition":"Community","productname":"Infinite Scale","product":"Infinite Scale","productversion":"8.2.4"}`,
	} {
		var s serverStatus
		if err := json.Unmarshal([]byte(body), &s); err != nil {
			t.Fatal(err)
		}
		if got := s.vendor(); got != want {
			t.Errorf("%s: got %s", want, got)
		}
	}
}
