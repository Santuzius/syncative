package drive

// Which keys a signature is checked with. The API names the signer of every name, node key and revision, and it isn't always the address that owns the drive: another address of the account, someone the folder is shared with, or nobody for an upload through a public link. The rules follow Proton's Drive SDK (client/js/src/internal/nodes/cryptoService.ts); see doc/providers/proton.md.

import (
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"time"

	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/constants"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// How long another account's keys, and a failed lookup of them, are kept.
const (
	signerKeysTTL    = time.Hour
	signerFailureTTL = time.Minute
)

var errNoOwnKeys = errors.New("the session has no address keys")

// signerKeys are the public keys of an address of another account, or why they couldn't be fetched.
type signerKeys struct {
	keys *crypto.KeyRing
	err  error
	at   time.Time
}

// signerLookupError says that a signer's keys couldn't be fetched, so nothing is known about the signature.
type signerLookupError struct{ cause error }

func (e *signerLookupError) Error() string {
	return fmt.Sprintf("could not fetch the keys of who signed it: %v", e.cause)
}

func (e *signerLookupError) Unwrap() error { return e.cause }

// publicKeysOf returns the public halves of the account's address keys, to check signatures of any of its addresses.
func publicKeysOf(addrKRs map[string]*crypto.KeyRing) (*crypto.KeyRing, error) {
	out, err := crypto.NewKeyRing(nil)
	if err != nil {
		return nil, err
	}
	for _, kr := range addrKRs {
		for _, key := range kr.GetKeys() {
			public, err := key.ToPublic()
			if err != nil {
				return nil, err
			}
			if err := out.AddKey(public); err != nil {
				return nil, err
			}
		}
	}
	return out, nil
}

// checkSigned runs `check` with the keys that may have signed something: `signer`'s, then the account's own, then `anonymous`, the key for uploads without a signer. It returns the first result that isn't a failed signature check, and the last failure when none fits. `check` never gets a nil keyring, which gopenpgp takes as "don't check".
func (s *Session) checkSigned(ctx context.Context, signer string, anonymous *crypto.KeyRing, check func(keys *crypto.KeyRing) error) error {
	if s.ownKeys == nil {
		return errNoOwnKeys
	}
	if _, own := s.addrs[signer]; signer != "" && !own {
		keys, err := s.keysOf(ctx, signer)
		if err != nil {
			return &signerLookupError{cause: err}
		}
		if err := check(keys); !isSignatureError(err) {
			return err
		}
	}
	err := check(s.ownKeys)
	if signer == "" && anonymous != nil && isSignatureError(err) {
		return check(anonymous)
	}
	return err
}

// keysOf returns the public keys of an address of another account, looked up once in signerKeysTTL.
func (s *Session) keysOf(ctx context.Context, email string) (*crypto.KeyRing, error) {
	s.cacheMu.Lock()
	known, ok := s.signerCache[email]
	s.cacheMu.Unlock()
	if ok {
		ttl := signerKeysTTL
		if known.err != nil {
			ttl = signerFailureTTL
		}
		if time.Since(known.at) < ttl {
			return known.keys, known.err
		}
	}
	keys, err := extras.PublicKeys(ctx, s.protonextAuth(), email)
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	if err != nil {
		logf("drive: could not fetch the keys of another account that signed items here: %v", err)
	} else {
		logf("drive: another account signed items here; Proton has %d key(s) for it.", keys.CountEntities())
	}
	s.cacheMu.Lock()
	if s.signerCache == nil {
		s.signerCache = make(map[string]signerKeys)
	}
	s.signerCache[email] = signerKeys{keys: keys, err: err, at: time.Now()}
	s.cacheMu.Unlock()
	return keys, err
}

func isSignatureError(err error) bool {
	var sigErr crypto.SignatureVerificationError
	return errors.As(err, &sigErr)
}

// signerUnknown tells a signature nobody can check (no key for it, or none at all) from one that is wrong.
func signerUnknown(err error) bool {
	var lookup *signerLookupError
	if errors.As(err, &lookup) {
		return true
	}
	var sigErr crypto.SignatureVerificationError
	return errors.As(err, &sigErr) && (sigErr.Status == constants.SIGNATURE_NO_VERIFIER || sigErr.Status == constants.SIGNATURE_NOT_SIGNED)
}

// signedBy names the signer in an error about `what`.
func signedBy(what, signer string, err error) error {
	if !isSignatureError(err) {
		return err
	}
	if signer == "" {
		signer = "an anonymous upload"
	}
	return fmt.Errorf("can't verify who made %s (%s): %w", what, signer, err)
}

// linkName decrypts the name of `link` with its folder's node keyring. A name whose signer can't be checked, e.g. as their account is gone, is used all the same, like in Proton's own apps: refusing it would fail the listing of the whole folder, and leaving the item out would look like a deletion. A wrong signature is an error.
func (s *Session) linkName(ctx context.Context, link *extras.Link, parentKR *crypto.KeyRing) (string, error) {
	var name string
	err := s.checkSigned(ctx, link.NameSignatureEmail, parentKR, func(keys *crypto.KeyRing) (err error) {
		name, err = link.GetName(parentKR, keys)
		return err
	})
	if err == nil {
		return name, nil
	}
	if ctx.Err() != nil || !signerUnknown(err) {
		return "", signedBy("a name", link.NameSignatureEmail, err)
	}
	if name, err2 := link.GetName(parentKR, nil); err2 == nil {
		s.noteUnverifiedName(link.NameSignatureEmail, err)
		return name, nil
	}
	return "", err
}

// noteUnverifiedName logs once per signer and session that names are used unverified.
func (s *Session) noteUnverifiedName(signer string, why error) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if _, noted := s.unverifiedNames[signer]; noted {
		return
	}
	if s.unverifiedNames == nil {
		s.unverifiedNames = make(map[string]struct{})
	}
	s.unverifiedNames[signer] = struct{}{}
	logf("drive: using names although their signer can't be verified (anonymous: %t): %v", signer == "", why)
}

// nodeKR unlocks `link`'s node key with its parent's keyring. Unlike a name it needs a verified signer: whoever made the key can read what is uploaded with it.
func (s *Session) nodeKR(ctx context.Context, link *extras.Link, parentKR *crypto.KeyRing) (*crypto.KeyRing, error) {
	var kr *crypto.KeyRing
	err := s.checkSigned(ctx, link.SignatureEmail, parentKR, func(keys *crypto.KeyRing) (err error) {
		kr, err = link.GetKeyRing(parentKR, keys)
		return err
	})
	if err != nil {
		return nil, signedBy("a file's or folder's key", link.SignatureEmail, err)
	}
	return kr, nil
}

// hashKey decrypts the key that the names in `folder` are hashed with. It is signed with the folder's node key, by some of Proton's apps with an address key.
func (s *Session) hashKey(ctx context.Context, folder *extras.Link, folderKR *crypto.KeyRing) ([]byte, error) {
	key, err := folder.GetHashKey(folderKR)
	if !isSignatureError(err) {
		return key, err
	}
	enc, err := crypto.NewPGPMessageFromArmored(folder.FolderProperties.NodeHashKey)
	if err != nil {
		return nil, err
	}
	err = s.checkSigned(ctx, folder.SignatureEmail, nil, func(keys *crypto.KeyRing) error {
		dec, err := folderKR.Decrypt(enc, keys, crypto.GetUnixTime())
		if err == nil {
			key = dec.GetBinary()
		}
		return err
	})
	if err != nil {
		return nil, signedBy("a folder's hash key", folder.SignatureEmail, err)
	}
	return key, nil
}

// contentKey decrypts the session key of file `link`'s blocks. It is signed with the file's node key, by older apps with an address key.
func (s *Session) contentKey(ctx context.Context, link *extras.Link, nodeKR *crypto.KeyRing) (*crypto.SessionKey, error) {
	key, err := link.GetSessionKey(nodeKR)
	if !isSignatureError(err) {
		return key, err
	}
	packet, err := base64.StdEncoding.DecodeString(link.FileProperties.ContentKeyPacket)
	if err != nil {
		return nil, err
	}
	if key, err = nodeKR.DecryptSessionKey(packet); err != nil {
		return nil, err
	}
	sig, err := crypto.NewPGPSignatureFromArmored(link.FileProperties.ContentKeyPacketSignature)
	if err != nil {
		return nil, err
	}
	err = s.checkSigned(ctx, link.SignatureEmail, nil, func(keys *crypto.KeyRing) error {
		return keys.VerifyDetached(crypto.NewPlainMessage(key.Key), sig, crypto.GetUnixTime())
	})
	if err != nil {
		return nil, signedBy("a file's content key", link.SignatureEmail, err)
	}
	return key, nil
}

// revisionXAttr decrypts the extended attributes of a revision that `signer` uploaded.
func (s *Session) revisionXAttr(ctx context.Context, armored, signer string, nodeKR *crypto.KeyRing) (*extras.RevisionXAttrCommon, error) {
	var xa *extras.RevisionXAttrCommon
	err := s.checkSigned(ctx, signer, nodeKR, func(keys *crypto.KeyRing) (err error) {
		xa, err = extras.DecryptRevisionXAttr(armored, keys, nodeKR)
		return err
	})
	if err != nil {
		return nil, err
	}
	return xa, nil
}

// checkBlock checks the encrypted signature of a block's plaintext; content nobody can vouch for doesn't reach the disk.
func (s *Session) checkBlock(ctx context.Context, block *proton.Block, plain *crypto.PlainMessage, nodeKR *crypto.KeyRing) error {
	sig, err := crypto.NewPGPMessageFromArmored(block.EncSignature)
	if err != nil {
		return err
	}
	err = s.checkSigned(ctx, block.SignatureEmail, nodeKR, func(keys *crypto.KeyRing) error {
		return keys.VerifyDetachedEncrypted(plain, sig, nodeKR, crypto.GetUnixTime())
	})
	return signedBy("a file's content", block.SignatureEmail, err)
}
