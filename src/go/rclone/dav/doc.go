// Package dav reaches what rclone's WebDAV backend doesn't on a Nextcloud or ownCloud server: the folder ETags that tell what changed (tags.go), and on Nextcloud the trash bin (trash.go). The requests use the remote's own options and rclone's HTTP client.
package dav
