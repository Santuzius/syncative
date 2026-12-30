package drive

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

const (
	driveAddress = "drive@example.com"
	otherAddress = "other@example.com"
	colleague    = "colleague@example.com"
	gone         = "gone@example.com"
)

func newKeyRing(t *testing.T, email string) *crypto.KeyRing {
	t.Helper()
	key, err := crypto.GenerateKey(email, email, "x25519", 0)
	if err != nil {
		t.Fatal(err)
	}
	kr, err := crypto.NewKeyRing(key)
	if err != nil {
		t.Fatal(err)
	}
	return kr
}

// sharedFolder is a session whose drive's root holds one item per signer in `signers`: the item is named after the signer.
type sharedFolder struct {
	*Session
	rootKR  *crypto.KeyRing
	keys    map[string]*crypto.KeyRing
	lookups atomic.Int32
	// lookupStatus, when set, is what the server answers to every key lookup.
	lookupStatus atomic.Int32
}

func newSharedFolder(t *testing.T, signers ...string) *sharedFolder {
	t.Helper()
	f := &sharedFolder{rootKR: newKeyRing(t, "root"), keys: map[string]*crypto.KeyRing{}}
	for _, email := range []string{driveAddress, otherAddress, colleague, gone} {
		f.keys[email] = newKeyRing(t, email)
	}
	addrKRs := map[string]*crypto.KeyRing{"1": f.keys[driveAddress], "2": f.keys[otherAddress]}
	ownKeys, err := publicKeysOf(addrKRs)
	if err != nil {
		t.Fatal(err)
	}
	root := extras.Link{Link: proton.Link{LinkID: "root", Type: proton.LinkTypeFolder, State: proton.LinkStateActive}}
	f.Session = &Session{
		addrKRs:       addrKRs,
		addrs:         map[string]proton.Address{driveAddress: {}, otherAddress: {}},
		ownKeys:       ownKeys,
		defaultAddrKR: f.keys[driveAddress],
		mainShare:     &proton.Share{ShareMetadata: proton.ShareMetadata{ShareID: "share"}},
		rootLink:      &root,
		linkCache:     map[string]extras.Link{"root": root},
		krCache:       map[string]*crypto.KeyRing{"root": f.rootKR},
		attrCache:     map[string]*FileAttrs{},
	}

	var links []any
	for _, signer := range signers {
		links = append(links, f.fileJSON(t, signer))
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/drive/shares/share/folders/root/children":
			page := links
			if r.URL.Query().Get("Page") != "0" {
				page = nil
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"Code": 1000, "Links": page})
		case "/drive/shares/share/links/id " + colleague:
			_ = json.NewEncoder(w).Encode(map[string]any{"Code": 1000, "Link": links[0]})
		case "/core/v4/keys/all":
			f.lookups.Add(1)
			if status := f.lookupStatus.Load(); status != 0 {
				w.WriteHeader(int(status))
				_, _ = w.Write([]byte(`{"Code":2000,"Error":"no"}`))
				return
			}
			if r.URL.Query().Get("Email") != colleague {
				w.WriteHeader(http.StatusUnprocessableEntity)
				_, _ = w.Write([]byte(`{"Code":33102,"Error":"This address does not exist"}`))
				return
			}
			key, _ := f.keys[colleague].GetKey(0)
			public, _ := key.GetArmoredPublicKey()
			_ = json.NewEncoder(w).Encode(map[string]any{"Code": 1000, "Address": map[string]any{"Keys": []any{map[string]any{"PublicKey": public, "Primary": 1}}}})
		default:
			t.Errorf("unexpected request %s", r.URL)
		}
	}))
	t.Cleanup(server.Close)
	f.hostURL = server.URL
	return f
}

// signerKR is what `signer` signs with; an anonymous upload is signed with the folder's key.
func (f *sharedFolder) signerKR(signer string) *crypto.KeyRing {
	if signer == "" {
		return f.rootKR
	}
	return f.keys[signer]
}

// fileJSON is a file of `signer` in the root, as the API sends it.
func (f *sharedFolder) fileJSON(t *testing.T, signer string) map[string]any {
	t.Helper()
	signerKR := f.signerKR(signer)
	name, err := extras.EncryptName("by "+signer, signerKR, f.rootKR)
	if err != nil {
		t.Fatal(err)
	}
	nodeKey, passphrase, signature, err := generateNodeKeys(f.rootKR, signerKR)
	if err != nil {
		t.Fatal(err)
	}
	var email any
	if signer != "" {
		email = signer
	}
	node := proton.Link{NodeKey: nodeKey, NodePassphrase: passphrase, NodePassphraseSignature: signature}
	nodeKR, err := node.GetKeyRing(f.rootKR, signerKR)
	if err != nil {
		t.Fatal(err)
	}
	var revision extras.CommitRevisionReq
	if err := extras.SetCommitRevisionXAttr(&revision, signerKR, nodeKR, &extras.RevisionXAttrCommon{Size: 42}); err != nil {
		t.Fatal(err)
	}
	return map[string]any{
		"LinkID": "id " + signer, "ParentLinkID": "root", "Type": proton.LinkTypeFile, "State": proton.LinkStateActive,
		"Name": name, "NameSignatureEmail": email,
		"NodeKey": nodeKey, "NodePassphrase": passphrase, "NodePassphraseSignature": signature, "SignatureEmail": email, "XAttr": revision.XAttr,
		"FileProperties": map[string]any{"ActiveRevision": map[string]any{"ID": "rev " + signer, "SignatureEmail": email}},
	}
}

func (f *sharedFolder) item(t *testing.T, signer string) *Item {
	t.Helper()
	items, err := f.Children(context.Background(), "")
	if err != nil {
		t.Fatal(err)
	}
	item := ChildNamed(items, "by "+signer, false)
	if item == nil {
		t.Fatalf("no item by %q in the listing", signer)
	}
	return item
}

// One item signed with another key than the drive address's failed the listing of its whole folder: "Signature Verification Error: No matching signature".
func TestListingHoldsItemsOfEverySigner(t *testing.T) {
	signers := []string{driveAddress, otherAddress, colleague, "", gone}
	f := newSharedFolder(t, signers...)
	items, err := f.Children(context.Background(), "")
	if err != nil {
		t.Fatal(err)
	}
	if len(items) != len(signers) {
		t.Fatalf("got %d items of %d", len(items), len(signers))
	}
	for i, signer := range signers {
		if items[i].Name != "by "+signer {
			t.Errorf("got name %q for signer %q", items[i].Name, signer)
		}
		_, err := items[i].Link.GetName(f.rootKR, f.defaultAddrKR)
		if signer != driveAddress && (err == nil || err.Error() != "Signature Verification Error: No matching signature") {
			t.Errorf("signer %q doesn't reproduce the failure: %v", signer, err)
		}
	}
	if _, err := f.Children(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	if n := f.lookups.Load(); n != 2 {
		t.Errorf("%d key lookups for two other accounts and two listings", n)
	}
}

// Reading the sizes of a listed folder's files costs no request per file: the listing has their attributes. The test server refuses the revision requests.
func TestListingHoldsTheAttributes(t *testing.T) {
	f := newSharedFolder(t, driveAddress, colleague)
	for _, signer := range []string{driveAddress, colleague} {
		attrs, err := f.Attrs(context.Background(), f.item(t, signer))
		if err != nil {
			t.Fatal(err)
		}
		if attrs.Size != 42 {
			t.Errorf("size %d of the file by %q", attrs.Size, signer)
		}
	}
}

// A single link is read with its signers too, as at the start of every session.
func TestSingleLinkNamesItsSigner(t *testing.T) {
	f := newSharedFolder(t, colleague)
	item, err := f.ItemByID(context.Background(), "id "+colleague)
	if err != nil || item == nil {
		t.Fatalf("got %v, %v", item, err)
	}
	if item.Name != "by "+colleague || item.Link.SignatureEmail != colleague || item.Link.NameSignatureEmail != colleague || item.Link.ContentSigner() != colleague {
		t.Errorf("got %q signed by %q, %q, %q", item.Name, item.Link.SignatureEmail, item.Link.NameSignatureEmail, item.Link.ContentSigner())
	}
	if _, err := f.fileKR(context.Background(), &item.Link); err != nil {
		t.Error(err)
	}
}

func TestNodeKeyNeedsAVerifiedSigner(t *testing.T) {
	f := newSharedFolder(t, driveAddress, otherAddress, colleague, "", gone)
	for _, signer := range []string{driveAddress, otherAddress, colleague, ""} {
		if _, err := f.fileKR(context.Background(), &f.item(t, signer).Link); err != nil {
			t.Errorf("signer %q: %v", signer, err)
		}
	}
	if _, err := f.fileKR(context.Background(), &f.item(t, gone).Link); err == nil || !strings.Contains(err.Error(), gone) {
		t.Errorf("a key of an unknown signer: %v", err)
	}

	// A colleague's key passed off as the account's own.
	forged := f.item(t, colleague).Link
	forged.SignatureEmail = driveAddress
	if _, err := f.fileKR(context.Background(), &forged); err == nil {
		t.Error("a key signed by somebody else than it says was accepted")
	}
}

func TestContentNeedsAVerifiedSigner(t *testing.T) {
	f := newSharedFolder(t, otherAddress, colleague, "", gone)
	nodeKR := newKeyRing(t, "node")
	sessionKey, err := crypto.GenerateSessionKey()
	if err != nil {
		t.Fatal(err)
	}
	read := func(signer string, signerKR *crypto.KeyRing) (string, error) {
		plain := crypto.NewPlainMessage([]byte("content"))
		data, err := sessionKey.Encrypt(plain)
		if err != nil {
			t.Fatal(err)
		}
		signature, err := signerKR.SignDetachedEncrypted(plain, nodeKR)
		if err != nil {
			t.Fatal(err)
		}
		armored, err := signature.GetArmored()
		if err != nil {
			t.Fatal(err)
		}
		sum := sha256.Sum256(data)
		block := &proton.Block{Hash: base64.StdEncoding.EncodeToString(sum[:]), EncSignature: armored, SignatureEmail: signer}
		var buf bytes.Buffer
		err = f.decryptBlockIntoBuffer(context.Background(), sessionKey, nodeKR, block, &buf, data)
		return buf.String(), err
	}
	for signer, kr := range map[string]*crypto.KeyRing{otherAddress: f.keys[otherAddress], colleague: f.keys[colleague], "": nodeKR} {
		if got, err := read(signer, kr); err != nil || got != "content" {
			t.Errorf("signer %q: %q, %v", signer, got, err)
		}
	}
	if got, err := read(gone, f.keys[gone]); err == nil || got != "" {
		t.Errorf("content of an unknown signer: %q, %v", got, err)
	}
	if got, err := read(driveAddress, f.keys[colleague]); err == nil || got != "" {
		t.Errorf("content signed by somebody else than it says: %q, %v", got, err)
	}
}

// A failed key lookup must not hide items from the sync, nor be asked again for each of them.
func TestFailedKeyLookupKeepsTheListing(t *testing.T) {
	f := newSharedFolder(t, colleague, driveAddress)
	f.lookupStatus.Store(http.StatusForbidden)
	for range 2 {
		if items, err := f.Children(context.Background(), ""); err != nil || len(items) != 2 {
			t.Fatalf("%d items, %v", len(items), err)
		}
	}
	if n := f.lookups.Load(); n != 1 {
		t.Errorf("%d key lookups", n)
	}
	if _, err := f.fileKR(context.Background(), &f.item(t, colleague).Link); err == nil {
		t.Error("a key was accepted without its signer's keys")
	}
}

// A folder's hash key and a file's content key are signed with the node key, or by some apps with an address key.
func TestFolderAndContentKeysSignedWithAnAddressKey(t *testing.T) {
	f := newSharedFolder(t)
	nodeKR := newKeyRing(t, "node")
	for _, signerKR := range []*crypto.KeyRing{nodeKR, f.keys[otherAddress]} {
		enc, err := nodeKR.Encrypt(crypto.NewPlainMessage([]byte("hash key")), signerKR)
		if err != nil {
			t.Fatal(err)
		}
		armored, err := enc.GetArmored()
		if err != nil {
			t.Fatal(err)
		}
		folder := &extras.Link{Link: proton.Link{Type: proton.LinkTypeFolder, FolderProperties: &proton.FolderProperties{NodeHashKey: armored}}, SignatureEmail: otherAddress}
		if key, err := f.hashKey(context.Background(), folder, nodeKR); err != nil || string(key) != "hash key" {
			t.Errorf("hash key: %q, %v", key, err)
		}

		sessionKey, packet, _, err := extras.GenerateFileSessionKey(nodeKR)
		if err != nil {
			t.Fatal(err)
		}
		signature, err := signerKR.SignDetached(crypto.NewPlainMessage(sessionKey.Key))
		if err != nil {
			t.Fatal(err)
		}
		if armored, err = signature.GetArmored(); err != nil {
			t.Fatal(err)
		}
		file := &extras.Link{Link: proton.Link{Type: proton.LinkTypeFile, FileProperties: &proton.FileProperties{ContentKeyPacket: packet, ContentKeyPacketSignature: armored}}, SignatureEmail: otherAddress}
		if key, err := f.contentKey(context.Background(), file, nodeKR); err != nil || !bytes.Equal(key.Key, sessionKey.Key) {
			t.Errorf("content key: %v", err)
		}
	}
}
