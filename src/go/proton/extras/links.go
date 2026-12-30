package extras

// Link endpoints upstream go-proton-api doesn't expose: a children listing that keeps each file's extended attributes, and rename, move and restore from the trash. Shapes follow Proton's Drive SDK (github.com/ProtonDriveApps/sdk, client/js/src/internal/nodes/apiService.ts).

import (
	"context"
	"fmt"
	"strconv"

	"github.com/ProtonMail/go-proton-api"
)

// childrenPageSize is the largest page the children endpoint returns, as upstream's ListChildren uses it.
const childrenPageSize = 150

// lastPageBelow: a page with fewer links is a folder's last one. Proton's web client asks for pages of 50 and takes a shorter one as the last (useLinksListingHelpers.tsx in github.com/ProtonMail/WebClients), so the server fills pages at least that far. A page between that and childrenPageSize could also be one the server cut to a lower limit; ending there would make the sync take the rest of the folder for deleted.
const lastPageBelow = 50

// Child is a link of a folder listing with its active revision's encrypted extended attributes ("" when it has none), which upstream's Link drops. The listing gives them on the link, not in the revision, as Proton's web client reads them (packages/shared/lib/interfaces/drive/link.ts in github.com/ProtonMail/WebClients).
type Child struct {
	Link
	XAttr string
}

// ListChildren lists every child of folder `linkID`, all states included, like upstream's ListChildren with showAll. Upstream always asks for pages until an empty one, which nearly doubles the time of a small folder's listing.
func ListChildren(ctx context.Context, auth Auth, shareID, linkID string) ([]Child, error) {
	var out []Child
	for page := 0; ; page++ {
		var res struct {
			Links []Child
		}
		path := "/drive/shares/" + shareID + "/folders/" + linkID + "/children?ShowAll=1&PageSize=" + strconv.Itoa(childrenPageSize) + "&Page=" + strconv.Itoa(page)
		if err := do(ctx, auth, "GET", path, nil, &res); err != nil {
			return nil, err
		}
		out = append(out, res.Links...)
		if len(res.Links) < lastPageBelow {
			return out, nil
		}
	}
}

// RenameLinkReq renames a link in its folder: the new name encrypted to the folder's node key and its hash with the folder's hash key, and the hash of the current name.
type RenameLinkReq struct {
	Name               string
	NameSignatureEmail string
	Hash               string
	OriginalHash       string
}

// RenameLink renames link `linkID` on volume `volumeID`.
func RenameLink(ctx context.Context, auth Auth, volumeID, linkID string, req RenameLinkReq) error {
	return do(ctx, auth, "PUT", "/drive/v2/volumes/"+volumeID+"/links/"+linkID+"/rename", req, nil)
}

// MoveLinkReq moves a link to another folder: its node passphrase re-encrypted to the new folder's node key, and its name (possibly a new one) encrypted to that key and hashed with that folder's hash key.
type MoveLinkReq struct {
	ParentLinkID       string
	NodePassphrase     string
	Name               string
	NameSignatureEmail string
	Hash               string
	OriginalHash       string
}

// MoveLink moves link `linkID` on volume `volumeID`.
func MoveLink(ctx context.Context, auth Auth, volumeID, linkID string, req MoveLinkReq) error {
	return do(ctx, auth, "PUT", "/drive/v2/volumes/"+volumeID+"/links/"+linkID+"/move", req, nil)
}

// RestoreLinks moves links of volume `volumeID` out of the trash, back where they were. A link the server refused fails the call with that link's error.
func RestoreLinks(ctx context.Context, auth Auth, volumeID string, linkIDs []string) error {
	var res struct {
		Responses []struct {
			LinkID   string
			Response proton.APIError
		}
	}
	body := struct{ LinkIDs []string }{linkIDs}
	if err := do(ctx, auth, "PUT", "/drive/v2/volumes/"+volumeID+"/trash/restore_multiple", body, &res); err != nil {
		return err
	}
	for _, r := range res.Responses {
		if r.Response.Code != proton.SuccessCode {
			return fmt.Errorf("restore %s: %w", r.LinkID, &r.Response)
		}
	}
	return nil
}
