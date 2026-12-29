package drive

// Drive bootstrap: finds the user's active volume + primary share,
// decrypts the main share keyring, fetches the root link. Attached
// to Session at Login/Resume time so every later Drive call has the
// state it needs without re-querying Proton.
//
// Ported and trimmed from Proton-API-Bridge/drive.go + shares.go +
// volumes.go. Link metadata and keyring resolution results are cached
// on the Session (linkCache / krCache) to avoid redundant API
// round-trips during recursive listings.

import (
	"context"
	"errors"

	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// Errors surfaced during Drive bootstrap.
var (
	ErrNoActiveVolume            = errors.New("account has no active Proton Drive volume")
	ErrMainSharePreconditionFail = errors.New("main share integrity check failed (unexpected share layout)")
	ErrAddressKeyringMissing     = errors.New("address keyring for main share not present")
)

// bootstrapDrive populates the Drive-state fields on a Session: main
// share, root link, and the decrypted main-share keyring. Called
// once from Login() and Resume(); failure here tears the session
// back down.
func (s *Session) bootstrapDrive(ctx context.Context) error {
	volumes, err := s.c.ListVolumes(ctx)
	if err != nil {
		return err
	}
	var mainShareID, volumeID string
	for i := range volumes {
		if volumes[i].State == proton.VolumeStateActive {
			mainShareID = volumes[i].Share.ShareID
			volumeID = volumes[i].VolumeID
			break
		}
	}
	if mainShareID == "" {
		return ErrNoActiveVolume
	}

	mainShare, err := s.c.GetShare(ctx, mainShareID)
	if err != nil {
		return err
	}

	// Mirror Bridge's integrity check: the main share must be the
	// primary share of type "main" for our assumptions to hold.
	shares, err := s.c.ListShares(ctx, true)
	if err != nil {
		return err
	}
	mainShareOK := false
	for _, m := range shares {
		if m.ShareID == mainShare.ShareID &&
			m.LinkID == mainShare.LinkID &&
			m.Flags == proton.PrimaryShare &&
			m.Type == proton.ShareTypeMain {
			mainShareOK = true
			break
		}
	}
	if !mainShareOK {
		return ErrMainSharePreconditionFail
	}

	addrKR, ok := s.addrKRs[mainShare.AddressID]
	if !ok {
		return ErrAddressKeyringMissing
	}
	mainShareKR, err := mainShare.GetKeyRing(addrKR)
	if err != nil {
		return err
	}

	ownKeys, err := publicKeysOf(s.addrKRs)
	if err != nil {
		return err
	}

	rootLink, err := extras.GetLink(ctx, s.protonextAuth(), mainShare.ShareID, mainShare.LinkID)
	if err != nil {
		return err
	}

	if rootLink.SignatureEmail == "" {
		// The owner always signs it: the API no longer names signers where Link expects them, and every item looks like an anonymous upload.
		logf("drive: Proton doesn't say who signed the drive's root; items signed by others can't be verified.")
	}

	s.mainShare = &mainShare
	s.mainShareKR = mainShareKR
	s.defaultAddrKR = addrKR
	s.ownKeys = ownKeys
	s.rootLink = &rootLink
	s.signatureAddress = mainShare.Creator
	s.volumeID = volumeID
	// Seed the caches with the root link so the first listing
	// doesn't need to re-fetch it.
	s.cacheLink(rootLink)
	return nil
}

// linkKR returns `link`'s own unlocked node keyring, caching the
// result. For the root link the parent KR is the main share KR;
// otherwise we walk the parent chain (also cached).
func (s *Session) linkKR(ctx context.Context, link *extras.Link) (*crypto.KeyRing, error) {
	if cached, ok := s.cachedKR(link.LinkID); ok {
		return cached, nil
	}
	var parentKR *crypto.KeyRing
	if link.ParentLinkID == "" {
		parentKR = s.mainShareKR
	} else {
		pkr, err := s.linkKRByID(ctx, link.ParentLinkID)
		if err != nil {
			return nil, err
		}
		parentKR = pkr
	}
	kr, err := s.nodeKR(ctx, link, parentKR)
	if err != nil {
		return nil, err
	}
	s.cacheKR(link.LinkID, kr)
	return kr, nil
}

// linkKRByID is linkKR's "I only have the ID" variant. Checks the
// keyring cache first; on miss fetches the link (also cached) and
// delegates to linkKR.
func (s *Session) linkKRByID(ctx context.Context, linkID string) (*crypto.KeyRing, error) {
	if linkID == "" {
		return s.mainShareKR, nil
	}
	if cached, ok := s.cachedKR(linkID); ok {
		return cached, nil
	}
	link, err := s.getLink(ctx, linkID)
	if err != nil {
		return nil, err
	}
	return s.linkKR(ctx, &link)
}

// getLink returns link metadata by ID, using the session cache when
// available. Every link fetched from the API is cached so subsequent
// keyring-chain walks don't re-fetch the same link.
func (s *Session) getLink(ctx context.Context, linkID string) (extras.Link, error) {
	if cached, ok := s.cachedLink(linkID); ok {
		return cached, nil
	}
	link, err := extras.GetLink(ctx, s.protonextAuth(), s.mainShare.ShareID, linkID)
	if err != nil {
		return link, err
	}
	s.cacheLink(link)
	return link, nil
}

// cachedLink returns the cached metadata of `linkID`.
func (s *Session) cachedLink(linkID string) (extras.Link, bool) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	link, ok := s.linkCache[linkID]
	return link, ok
}

// cacheLink stores `link`'s metadata.
func (s *Session) cacheLink(link extras.Link) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if s.linkCache != nil {
		s.linkCache[link.LinkID] = link
	}
}

// cachedKR returns the cached node keyring of `linkID`.
func (s *Session) cachedKR(linkID string) (*crypto.KeyRing, bool) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	kr, ok := s.krCache[linkID]
	return kr, ok
}

// cacheKR stores the node keyring of `linkID`.
func (s *Session) cacheKR(linkID string, kr *crypto.KeyRing) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if s.krCache != nil {
		s.krCache[linkID] = kr
	}
}

// forgetLink drops what the caches hold for `linkID`, so it is fetched anew when next needed.
func (s *Session) forgetLink(linkID string) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	delete(s.linkCache, linkID)
	delete(s.krCache, linkID)
}
