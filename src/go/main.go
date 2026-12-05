// Syncative's combined Go archive. Exposes both rclone's librclone RPC surface (rclone.go, replacing the upstream librclone-sys crate) and the C entry points of the native Proton Drive client (proton.go).
//
// Built as:
//
//	go build --buildmode=c-archive -o libsyncative_go.a .
//
// One Go runtime, both feature sets: two independent Go archives can't coexist in the Syncative binary.
package main

// Turns on the HTTP/2 pings for rclone's transports.
import _ "syncative/go/nethealth"

// Removes identical copies on Google Drive.
import _ "syncative/go/rclone/duplicates"

// Renames on a remote, also when only the case changes.
import _ "syncative/go/rclone/rename"

// main is required by cgo for c-archive builds; body intentionally empty.
func main() {}
