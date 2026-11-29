package dav

// product.go tells from a server's status.php which product runs there, so the Add remote form picks rclone's WebDAV vendor for it: ownCloud Classic (owncloud) and Infinite Scale (infinitescale) upload differently, and only Classic keeps MD5 checksums.

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"

	"github.com/rclone/rclone/fs/rc"
)

func init() {
	rc.Add(rc.Call{
		Path:  "syncative/server-product",
		Fn:    rcServerProduct,
		Title: "Read which product a Nextcloud or ownCloud server runs.",
		Help:  `Parameters: url, the server's address. Returns vendor ("nextcloud", "owncloud" or "infinitescale", rclone's WebDAV vendors) and name, the product name the server reports.`,
	})
}

// serverStatus is what status.php reports; Nextcloud, ownCloud 10 and Infinite Scale all answer it (Infinite Scale for the desktop clients).
type serverStatus struct {
	Installed      bool   `json:"installed"`
	Product        string `json:"product"`
	ProductName    string `json:"productname"`
	ProductVersion string `json:"productversion"`
}

// vendor is rclone's WebDAV vendor for the server: Infinite Scale alone reports a productversion besides its ownCloud-compatible version; a product name may be rebranded by the server's theme, so an unknown one counts as ownCloud Classic.
func (s serverStatus) vendor() string {
	switch {
	case s.Product == "Infinite Scale" || s.ProductName == "Infinite Scale" || s.ProductVersion != "":
		return "infinitescale"
	case s.ProductName == "Nextcloud":
		return "nextcloud"
	default:
		return "owncloud"
	}
}

func rcServerProduct(ctx context.Context, in rc.Params) (rc.Params, error) {
	address, err := in.GetString("url")
	if err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, strings.TrimRight(address, "/")+"/status.php", nil)
	if err != nil {
		return nil, err
	}
	resp, err := davHTTP().Do(req)
	if err != nil {
		return nil, fmt.Errorf("couldn't reach the server: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()
	var status serverStatus
	if resp.StatusCode != http.StatusOK || json.NewDecoder(resp.Body).Decode(&status) != nil || !status.Installed {
		return nil, fmt.Errorf("no Nextcloud or ownCloud server at this address (status.php: %s)", resp.Status)
	}
	name := status.ProductName
	if name == "" {
		name = status.Product
	}
	return rc.Params{"vendor": status.vendor(), "name": name}, nil
}
