package drive

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"syncative/go/proton/extras"

	"github.com/ProtonMail/go-crypto/openpgp"
	"github.com/ProtonMail/go-crypto/openpgp/packet"
	"github.com/ProtonMail/go-proton-api"
	"github.com/ProtonMail/gopenpgp/v2/crypto"
)

// newFormatFile is the node key and the content key packet of a file as Proton's newer apps make them: the node key stays v4 but announces the new format, the key packet is v6.
func newFormatFile(t *testing.T) (*crypto.KeyRing, []byte) {
	t.Helper()
	entity, err := openpgp.NewEntity("Drive key", "", "noreply@protonmail.com", &packet.Config{Time: crypto.GetTime, Algorithm: packet.PubKeyAlgoEdDSA, DefaultCipher: packet.CipherAES256, AEADConfig: aeadConfig.AEADConfig})
	if err != nil {
		t.Fatal(err)
	}
	key, err := crypto.NewKeyFromEntity(entity)
	if err != nil {
		t.Fatal(err)
	}
	nodeKR, err := crypto.NewKeyRing(key)
	if err != nil {
		t.Fatal(err)
	}
	content, err := crypto.RandomToken(32)
	if err != nil {
		t.Fatal(err)
	}
	recipient, ok := entity.EncryptionKey(aeadConfig.Now())
	if !ok {
		t.Fatal("the node key can't encrypt")
	}
	var keyPacket bytes.Buffer
	if err := packet.SerializeEncryptedKeyAEAD(&keyPacket, recipient.PublicKey, packet.CipherAES256, true, content, aeadConfig); err != nil {
		t.Fatal(err)
	}
	return nodeKR, keyPacket.Bytes()
}

// oldFormatFile is the same for a file that Syncative or an older app made.
func oldFormatFile(t *testing.T) (*crypto.KeyRing, []byte) {
	t.Helper()
	nodeKR := newKeyRing(t, "node")
	key, err := crypto.GenerateSessionKey()
	if err != nil {
		t.Fatal(err)
	}
	keyPacket, err := nodeKR.EncryptSessionKey(key)
	if err != nil {
		t.Fatal(err)
	}
	return nodeKR, keyPacket
}

// blockServer takes the block uploads of a session and keeps what arrives.
type blockServer struct {
	mu     sync.Mutex
	infos  map[int]extras.BlockUploadInfo
	blocks map[int][]byte
}

func newBlockServer(t *testing.T, s *Session, keyPacket []byte) *blockServer {
	t.Helper()
	b := &blockServer{infos: map[int]extras.BlockUploadInfo{}, blocks: map[int][]byte{}}
	var server *httptest.Server
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b.mu.Lock()
		defer b.mu.Unlock()
		var index int
		switch {
		case strings.HasSuffix(r.URL.Path, "/verification"):
			_ = json.NewEncoder(w).Encode(map[string]any{
				"Code": 1000, "VerificationCode": base64.StdEncoding.EncodeToString(make([]byte, 32)), "ContentKeyPacket": base64.StdEncoding.EncodeToString(keyPacket),
			})
		case r.URL.Path == "/drive/blocks":
			var req extras.BlockUploadReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				t.Error(err)
			}
			var links []proton.BlockUploadLink
			for _, info := range req.BlockList {
				b.infos[info.Index] = info
				links = append(links, proton.BlockUploadLink{BareURL: fmt.Sprintf("%s/block/%d", server.URL, info.Index), Token: "token"})
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"Code": 1000, "UploadLinks": links})
		default:
			if _, err := fmt.Sscanf(r.URL.Path, "/block/%d", &index); err != nil {
				t.Errorf("unexpected request %s", r.URL)
				return
			}
			file, _, err := r.FormFile("Block")
			if err != nil {
				t.Error(err)
				return
			}
			if b.blocks[index], err = io.ReadAll(file); err != nil {
				t.Error(err)
			}
			_, _ = w.Write([]byte(`{"Code":1000}`))
		}
	}))
	t.Cleanup(server.Close)
	s.hostURL = server.URL
	manager := proton.New(proton.WithHostURL(server.URL))
	t.Cleanup(manager.Close)
	s.c = manager.NewClient("uid", "access", "refresh")
	return b
}

// A changed version of a file that one of Proton's newer apps made failed with "error in mdc serialization: bad key length" (issue #42).
func TestBlocksFollowTheFormatOfTheFile(t *testing.T) {
	content := make([]byte, uploadBlockSize+1000)
	if _, err := rand.Read(content); err != nil {
		t.Fatal(err)
	}
	for name, c := range map[string]struct {
		file    func(*testing.T) (*crypto.KeyRing, []byte)
		version int
	}{
		"old format": {oldFormatFile, 1},
		"new format": {newFormatFile, 2},
	} {
		t.Run(name, func(t *testing.T) {
			s := newSharedFolder(t).Session
			nodeKR, keyPacket := c.file(t)
			sessionKey, err := nodeKR.DecryptSessionKey(keyPacket)
			if err != nil {
				t.Fatal(err)
			}
			server := newBlockServer(t, s, keyPacket)

			_, size, _, _, err := s.uploadBlocks(context.Background(), sessionKey, nodeKR, bytes.NewReader(content), "link", "revision")
			if err != nil {
				t.Fatal(err)
			}
			if size != int64(len(content)) || len(server.blocks) != 2 {
				t.Fatalf("%d bytes in %d blocks", size, len(server.blocks))
			}

			var got bytes.Buffer
			for index := 1; index <= len(server.blocks); index++ {
				data, info := server.blocks[index], server.infos[index]
				p, err := packet.Read(bytes.NewReader(data))
				if err != nil {
					t.Fatal(err)
				}
				encrypted, ok := p.(*packet.SymmetricallyEncrypted)
				if !ok || encrypted.Version != c.version {
					t.Fatalf("block %d: %T, want version %d", index, p, c.version)
				}
				if c.version == 2 && (encrypted.Cipher != packet.CipherAES256 || encrypted.Mode != packet.AEADModeGCM || encrypted.ChunkSizeByte != 11) {
					t.Errorf("block %d: cipher %d, mode %d, chunk size byte %d", index, encrypted.Cipher, encrypted.Mode, encrypted.ChunkSizeByte)
				}
				// The signature stays in the old format, although the new node key announces the other one.
				signature, err := crypto.NewPGPMessageFromArmored(info.EncSignature)
				if err != nil {
					t.Fatal(err)
				}
				split, err := signature.SplitMessage()
				if err != nil {
					t.Fatal(err)
				}
				if p, err = packet.Read(bytes.NewReader(split.DataPacket)); err != nil {
					t.Fatal(err)
				}
				if encrypted, ok := p.(*packet.SymmetricallyEncrypted); !ok || encrypted.Version != 1 {
					t.Errorf("signature of block %d: %T isn't in the old format", index, p)
				}
				block := &proton.Block{Hash: info.Hash, EncSignature: info.EncSignature, SignatureEmail: driveAddress}
				if err := s.decryptBlockIntoBuffer(context.Background(), sessionKey, nodeKR, block, &got, data); err != nil {
					t.Fatal(err)
				}
			}
			if !bytes.Equal(got.Bytes(), content) {
				t.Error("the uploaded content differs from the file")
			}
		})
	}
}
