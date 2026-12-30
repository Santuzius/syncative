package extras

// Who signed a link, and with which keys. Upstream's Link drops both signers, and its GetPublicKeys asks an endpoint Proton has replaced.

import (
	"context"
	"errors"
	"net/url"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// Codes of the key lookup for an address that has no keys at Proton.
const (
	codeAddressMissing = 33102
	codeDomainExternal = 33103
)

// Link is upstream's Link with who signed it. An empty signer is an anonymous upload through a public link, signed with the key of the folder it went into.
type Link struct {
	proton.Link
	// SignatureEmail signed the passphrase of the node key.
	SignatureEmail string
	// NameSignatureEmail signed the name: whoever renamed or moved the link last.
	NameSignatureEmail string
}

// ContentSigner signed the active revision's blocks and extended attributes; "" for a folder and an anonymous upload.
func (l *Link) ContentSigner() string {
	if l.FileProperties == nil {
		return ""
	}
	return l.FileProperties.ActiveRevision.SignatureEmail
}

// GetLink returns link `linkID` like upstream's GetLink, with its signers.
func GetLink(ctx context.Context, auth Auth, shareID, linkID string) (Link, error) {
	var res struct {
		Link Link
	}
	if err := do(ctx, auth, "GET", "/drive/shares/"+shareID+"/links/"+linkID, nil, &res); err != nil {
		return Link{}, err
	}
	return res.Link, nil
}

// PublicKeys returns the public keys of the Proton address `email`; an empty keyring when Proton has none for it. A key this build can't read is left out, as the others may do.
func PublicKeys(ctx context.Context, auth Auth, email string) (*crypto.KeyRing, error) {
	keys, err := crypto.NewKeyRing(nil)
	if err != nil {
		return nil, err
	}
	var res struct {
		Address struct {
			Keys []struct {
				PublicKey string
			}
		}
	}
	if err := do(ctx, auth, "GET", "/core/v4/keys/all?InternalOnly=1&Email="+url.QueryEscape(email), nil, &res); err != nil {
		var apiErr *proton.APIError
		if errors.As(err, &apiErr) && (apiErr.Code == codeAddressMissing || apiErr.Code == codeDomainExternal) {
			return keys, nil
		}
		return nil, err
	}
	for _, k := range res.Address.Keys {
		if key, err := crypto.NewKeyFromArmored(k.PublicKey); err == nil && !key.IsPrivate() {
			if err := keys.AddKey(key); err != nil {
				return nil, err
			}
		}
	}
	return keys, nil
}
